//! 内存搜索索引（主窗、快速搜索窗与钉住视图共用，支持双锁分离无阻塞读、双游标零分配流式归并与跨代增量复用）。
//!
//! - 条目按 `get_items` 的默认排序（`ITEM_ORDER`：收藏优先 → 最近使用 → 名称 → ID）保存，与对象表严格同序；
//! - 新鲜度：每次查询前比对只读连接的 `PRAGMA data_version`（任何连接提交后都会变：
//!   本应用写入、`tl` CLI 等外部写入都覆盖），变了就重建；`data_sync` 检测到变化时也会在
//!   广播事件前先行增量更新索引（[`SearchIndex::refresh_if_built_db`]），让窗口收到通知后的查询零等待命中；
//! - **双锁分离（`state` 快照锁 + `rebuild_lock` 重建锁）**：已发布快照读取与统计仅持微秒级 `state` 锁，
//!   SQLite 读取与增量组装全程在 `rebuild_lock` 内锁外执行，并从 4 路只读 `query_pool` 取数，不占 `read_conn`；
//! - **主键双游标零分配归并（Zero-HashMap Merge）**：`items` 按主键 `id ASC` 顺序直接流式扫描 SQLite mmap 页
//!   （免除 50,000 宽行临时 B-Tree 排序），同时与覆盖索引 `idx_item_tags_item_position`（`item_id ASC`）及上一代快照的
//!   `id_sorted_slots` 游标三路同步推进，零 `HashMap` 构建、零临时 `Vec` 分配；
//! - **全字段 `Arc` 跨代零拷贝复用 + 预排序自适应重排**：未改动对象直接复用 `Arc<Record>`、`Arc<str>`、`Entry`（含预计算
//!   `fp` 指纹）、`ViewEntry`（`Arc<str>` + `Arc<[i64]>`）、`Arc<PathLookup>` 与 `name_ranks`；元数据更新后利用上一代顺序
//!   引导自适应归并排序，O(N) 完成重排；
//! - **密集 `PosIndex`（O(1) 数组寻址）**：常规对象 ID 直接走连续 `u32` 数组寻址，免除 50,000 次 SipHash 插入与查询。

use std::cmp::Ordering;
use std::collections::HashMap;
use std::sync::{Arc, Condvar, Mutex};
use std::time::Instant;

use rusqlite::Connection;
use serde::Serialize;

use crate::db::Database;
use crate::models::{Item, ItemWithTags, Tag};
use crate::search::accel::{self, Accel};
use crate::search::engine::{
    self, empty_arc_i64, empty_arc_str, intern_item_type, js_trim, Entry, EntrySource, Mode,
    Synonyms, Text,
};
use crate::services::{cabinet_service, tag_service};
use crate::view::browse::{self, BrowseTarget, PathRef};
use crate::view::{
    self, collation, CompiledTagGroup, FrozenKeys, MemberSet, ViewEntry, ViewParams, ViewPlan,
};

/// 一次查询的参数（前端两个窗口共用）。
#[derive(Debug, Clone, Default)]
pub struct SearchParams {
    pub query: String,
    pub mode: String,
    /// 限定范围（主窗的文件柜/收藏/最近/标签筛选结果），按给定顺序作为结果的基础顺序；
    /// None = 全部对象（索引顺序）
    pub scope: Option<Vec<i64>>,
    pub type_filter: String,
    pub hide_missing: bool,
}

#[derive(Debug, Clone, Default, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct IndexStats {
    pub entries: usize,
    pub builds: u64,
    pub last_build_ms: f64,
    /// 最近一次重建里重新分词的文本数（其余复用缓存）
    pub last_build_new_texts: usize,
    pub cached_texts: usize,
    /// 索引派生字段的估算字节数（字符串与数组的堆容量之和，不含 HashMap 自身开销）
    pub approx_bytes: usize,
}

/// 取页所需、视图字段里没有的列（以 `Arc<Record>` 跨代共享，元数据写操作零字符串重分配）
struct Record {
    name: Box<str>,
    path: Box<str>,
    icon_path: Option<Box<str>>,
    note: Option<Box<str>>,
    alias: Option<Box<str>>,
}

impl Record {
    #[inline]
    fn heap_bytes(&self) -> usize {
        let opt = |o: &Option<Box<str>>| o.as_ref().map_or(0, |b| b.len());
        self.name.len()
            + self.path.len()
            + opt(&self.icon_path)
            + opt(&self.note)
            + opt(&self.alias)
    }
}

/// O(1) 对象 ID → 快照槽位索引：常规正整数 ID（`<= 524_288`）直接走连续数组寻址，超大稀疏 ID 落入 `overflow`。
#[derive(Default)]
struct PosIndex {
    dense: Box<[u32]>,
    overflow: HashMap<i64, usize>,
}

const POS_DENSE_MAX_ID: i64 = 524_288;

impl PosIndex {
    fn build(views: &[ViewEntry], max_dense_id: i64) -> Self {
        let dense_len = if max_dense_id >= 0 {
            (max_dense_id as usize) + 1
        } else {
            0
        };
        let mut dense = vec![u32::MAX; dense_len];
        let mut overflow = HashMap::new();
        for (slot, v) in views.iter().enumerate() {
            if v.id >= 0 && v.id <= POS_DENSE_MAX_ID && (v.id as usize) < dense.len() {
                dense[v.id as usize] = slot as u32;
            } else {
                overflow.insert(v.id, slot);
            }
        }
        Self {
            dense: dense.into_boxed_slice(),
            overflow,
        }
    }

    #[inline(always)]
    fn get(&self, id: i64) -> Option<usize> {
        if id >= 0 {
            let u = id as usize;
            if u < self.dense.len() {
                let s = self.dense[u];
                return (s != u32::MAX).then_some(s as usize);
            }
        }
        self.overflow.get(&id).copied()
    }
}

/// 归一化路径哈希索引：64 位 FNV-1a 映射对象 `id`（冲突或同路径多行落入 overflow）。
/// 存储对象 `id` 而非数组下标 `idx`，使其对收藏/启动热度等引发的顺序变化完全正交，
/// 只要全库 `(id, path)` 集合未变即可跨代零拷贝直接复用 `Arc<PathLookup>`！
#[derive(Default)]
struct PathLookup {
    primary: HashMap<u64, i64>,
    overflow: HashMap<u64, Vec<i64>>,
}

#[inline]
fn hash_norm_path_bytes(raw: &[u8]) -> u64 {
    let mut h: u64 = 0xcbf2_9ce4_8422_2325;
    for &b in raw {
        let nb = if b == b'/' {
            b'\\'
        } else {
            b.to_ascii_lowercase()
        };
        h ^= nb as u64;
        h = h.wrapping_mul(0x0100_0000_01b3);
    }
    h
}

impl PathLookup {
    fn build(views: &[ViewEntry], records: &[Arc<Record>]) -> Self {
        let mut primary = HashMap::with_capacity(records.len());
        let mut overflow: HashMap<u64, Vec<i64>> = HashMap::new();
        for (ve, rec) in views.iter().zip(records.iter()) {
            let trimmed = rec.path.trim().trim_end_matches(['\\', '/']).as_bytes();
            if trimmed.is_empty() {
                continue;
            }
            let h = hash_norm_path_bytes(trimmed);
            if let std::collections::hash_map::Entry::Vacant(v) = primary.entry(h) {
                v.insert(ve.id);
            } else {
                overflow.entry(h).or_default().push(ve.id);
            }
        }
        Self { primary, overflow }
    }

    #[inline]
    fn find_matching<F>(&self, hash: u64, pos: &PosIndex, mut pred: F) -> Option<usize>
    where
        F: FnMut(usize) -> bool,
    {
        let first_id = *self.primary.get(&hash)?;
        if let Some(first_idx) = pos.get(first_id) {
            if pred(first_idx) {
                return Some(first_idx);
            }
        }
        if let Some(rest) = self.overflow.get(&hash) {
            for &id in rest {
                if let Some(idx) = pos.get(id) {
                    if pred(idx) {
                        return Some(idx);
                    }
                }
            }
        }
        None
    }
}

/// 不可变只读快照：一旦构建完成即可在锁外跨线程无竞争并发读取。
struct Snapshot {
    entries: Arc<Vec<Entry>>,
    views: Arc<Vec<ViewEntry>>,
    names_lower: Arc<Vec<Arc<str>>>,
    records: Arc<Vec<Arc<Record>>>,
    /// 按 `id ASC` 升序排列的槽位下标（仅存 `u32`，不增加 `Arc<Text>` 引用计数，供下一代线性游标零哈希比对）
    id_sorted_slots: Arc<Box<[u32]>>,
    path_lookup: Arc<PathLookup>,
    tag_info: Arc<HashMap<i64, Tag>>,
    pos: Arc<PosIndex>,
    content_sig: u64,
    non_dict_bytes: usize,
    synonyms: Arc<Synonyms>,
    accel: Option<Arc<Accel>>,
    stats: IndexStats,
}

/// 轻量级已发布状态（每次查询持锁 <100 ns，不承载 SQL 扫描与重建计算）
#[derive(Default)]
struct PublishedState {
    /// `(read_epoch, data_version)`：防止 `close_readers()` 后新只读连接 `data_version=1` 与覆盖前快照撞号
    version: Option<(u64, i64)>,
    content_sig: u64,
    snapshot: Option<Arc<Snapshot>>,
    frozen_views: Option<Arc<Vec<ViewEntry>>>,
    frozen_keys: Option<Arc<FrozenKeys>>,
    synonyms: Option<Arc<Synonyms>>,
    synonyms_epoch: u64,
    accel: Option<Arc<Accel>>,
    accel_building_sig: Option<u64>,
    stats: IndexStats,
}

/// 仅在发生数据变更重建时持有的增量字典缓存（与并发读路径彻底解耦）
#[derive(Default)]
struct RebuildCache {
    name_ranks: HashMap<String, u32>,
    name_ranks_bytes: usize,
    texts: HashMap<String, Arc<Text>>,
    texts_bytes: usize,
    prev_tag_names: HashMap<i64, String>,
    prev_tag_info: Option<Arc<HashMap<i64, Tag>>>,
}

pub struct SearchIndex {
    state: Arc<Mutex<PublishedState>>,
    rebuild_lock: Mutex<RebuildCache>,
    accel_cv: Arc<Condvar>,
}

impl Default for SearchIndex {
    fn default() -> Self {
        Self {
            state: Arc::new(Mutex::new(PublishedState::default())),
            rebuild_lock: Mutex::new(RebuildCache::default()),
            accel_cv: Arc::new(Condvar::new()),
        }
    }
}

fn data_version(conn: &Connection) -> Result<i64, String> {
    conn.query_row("PRAGMA data_version", [], |r| r.get(0))
        .map_err(|e| e.to_string())
}

fn text_bytes(t: &Text) -> usize {
    t.heap_bytes() + std::mem::size_of::<Text>()
}

#[inline]
fn view_entry_bytes(v: &ViewEntry) -> usize {
    std::mem::size_of::<ViewEntry>()
        + v.created_at.len()
        + v.last_used_at.as_ref().map_or(0, |s| s.len())
        + v.parent_key.len()
        + v.tag_ids.len() * std::mem::size_of::<i64>()
}

#[inline(always)]
fn cmp_item_order(
    va: &ViewEntry,
    ra: &Record,
    vb: &ViewEntry,
    rb: &Record,
) -> Ordering {
    vb.is_favorite
        .cmp(&va.is_favorite)
        .then_with(|| match (&va.last_used_at, &vb.last_used_at) {
            (Some(a), Some(b)) => b.as_bytes().cmp(a.as_bytes()),
            (Some(_), None) => Ordering::Less,
            (None, Some(_)) => Ordering::Greater,
            (None, None) => Ordering::Equal,
        })
        .then_with(|| ra.name.as_bytes().cmp(rb.name.as_bytes()))
        .then_with(|| va.id.cmp(&vb.id))
}

struct BuiltSnapshotArtifacts {
    entries: Arc<Vec<Entry>>,
    views: Arc<Vec<ViewEntry>>,
    names_lower: Arc<Vec<Arc<str>>>,
    records: Arc<Vec<Arc<Record>>>,
    id_sorted_slots: Arc<Box<[u32]>>,
    path_lookup: Arc<PathLookup>,
    tag_info: Arc<HashMap<i64, Tag>>,
    pos: Arc<PosIndex>,
    content_sig: u64,
    non_dict_bytes: usize,
    last_build_ms: f64,
    last_build_new_texts: usize,
    cached_texts: usize,
    approx_bytes: usize,
}

impl RebuildCache {
    /// 在 `rebuild_lock` 内、已发布 `state` 锁外执行三路线性游标流式扫描与零分配跨代复用。
    fn build_artifacts(
        &mut self,
        conn: &Connection,
        prev_snap: Option<&Snapshot>,
    ) -> Result<BuiltSnapshotArtifacts, String> {
        let started = Instant::now();
        let tx = conn.unchecked_transaction().map_err(|e| e.to_string())?;

        // 1) 读取标签表（通常几十至数千行）并检测是否与上一代完全一致
        let raw_tag_info: HashMap<i64, Tag> = {
            let mut stmt = tx
                .prepare_cached("SELECT id, name, color, sort_order FROM tags")
                .map_err(|e| e.to_string())?;
            let rows = stmt
                .query_map([], |r| {
                    Ok(Tag {
                        id: r.get(0)?,
                        name: r.get(1)?,
                        color: r.get(2)?,
                        sort_order: r.get(3)?,
                    })
                })
                .map_err(|e| e.to_string())?;
            rows.flatten().map(|t| (t.id, t)).collect()
        };

        let tag_names_unchanged = raw_tag_info.len() == self.prev_tag_names.len()
            && raw_tag_info
                .iter()
                .all(|(id, t)| self.prev_tag_names.get(id).is_some_and(|n| n == &t.name));
        let tag_info_arc = if let Some(prev_ti) = &self.prev_tag_info {
            let full_eq = prev_ti.len() == raw_tag_info.len()
                && raw_tag_info.iter().all(|(id, t)| {
                    prev_ti.get(id).is_some_and(|pt| {
                        pt.name == t.name && pt.color == t.color && pt.sort_order == t.sort_order
                    })
                });
            if full_eq {
                Arc::clone(prev_ti)
            } else {
                Arc::new(raw_tag_info)
            }
        } else {
            Arc::new(raw_tag_info)
        };
        if !tag_names_unchanged {
            self.prev_tag_names = tag_info_arc
                .iter()
                .map(|(&id, t)| (id, t.name.clone()))
                .collect();
        }
        self.prev_tag_info = Some(Arc::clone(&tag_info_arc));

        let cap = prev_snap.map_or(256, |s| s.entries.len());
        let mut doc_entries: Vec<Entry> = Vec::with_capacity(cap);
        let mut doc_views: Vec<ViewEntry> = Vec::with_capacity(cap);
        let mut doc_names_lower: Vec<Arc<str>> = Vec::with_capacity(cap);
        let mut doc_records: Vec<Arc<Record>> = Vec::with_capacity(cap);
        // 若与上一代 ID 一一对应，则记录 `prev_slot -> doc_idx`，用于引导 O(N) 自适应排序
        let mut prev_slot_to_doc: Vec<u32> = match prev_snap {
            Some(ps) => vec![u32::MAX; ps.views.len()],
            None => Vec::new(),
        };

        let mut old_texts = std::mem::take(&mut self.texts);
        let mut next_texts: HashMap<String, Arc<Text>> = HashMap::new();
        let mut new_texts = 0usize;
        let mut all_ids_identical = prev_snap.is_some();
        let mut all_paths_unchanged = prev_snap.is_some();
        let mut all_display_names_unchanged = prev_snap.is_some() && !self.name_ranks.is_empty();
        let mut all_texts_unchanged = prev_snap.is_some() && tag_names_unchanged;
        let mut all_searchable_unchanged = prev_snap.is_some() && tag_names_unchanged;
        let mut all_order_keys_unchanged = prev_snap.is_some();
        let mut pending_rank_docs: Vec<usize> = Vec::new();
        let mut max_dense_id: i64 = -1;
        let mut non_dict_bytes: usize = 0;

        {
            let mut text_of = |s: &str| -> Arc<Text> {
                if let Some(t) = next_texts.get(s) {
                    return Arc::clone(t);
                }
                if let Some((owned_key, t)) = old_texts.remove_entry(s) {
                    let cloned = Arc::clone(&t);
                    next_texts.insert(owned_key, t);
                    return cloned;
                }
                new_texts += 1;
                let t = Arc::new(engine::build_text(s));
                next_texts.insert(s.to_string(), Arc::clone(&t));
                t
            };

            // 双游标同步扫描：`items` 主键 `id ASC`（零临时排序） + `idx_item_tags_item_position`（`item_id ASC`）
            let mut item_stmt = tx
                .prepare_cached(
                    "SELECT id, name, path, type, alias, note, is_favorite, is_missing, hide_from_all, \
                     created_at, last_used_at, fs_created_at, fs_modified_at, icon_path FROM items ORDER BY id ASC",
                )
                .map_err(|e| e.to_string())?;
            let mut it_stmt = tx
                .prepare_cached(
                    "SELECT item_id, tag_id, position FROM item_tags ORDER BY item_id, position",
                )
                .map_err(|e| e.to_string())?;

            let mut qrows = item_stmt.query([]).map_err(|e| e.to_string())?;
            let mut it_rows = it_stmt.query([]).map_err(|e| e.to_string())?;

            let next_tag_triple =
                |rows: &mut rusqlite::Rows<'_>| -> Result<Option<(i64, i64, i64)>, String> {
                    while let Some(r) = rows.next().map_err(|e| e.to_string())? {
                        if let (Ok(iid), Ok(tid), Ok(pos)) =
                            (r.get::<_, i64>(0), r.get::<_, i64>(1), r.get::<_, i64>(2))
                        {
                            return Ok(Some((iid, tid, pos)));
                        }
                    }
                    Ok(None)
                };

            let mut peek_it = next_tag_triple(&mut it_rows)?;
            let mut tag_ids_buf: Vec<i64> = Vec::with_capacity(8);
            let mut pos_tie_buf: Vec<(i64, i64)> = Vec::with_capacity(8);
            let mut pcursor: usize = 0;

            while let Some(r) = qrows.next().map_err(|e| e.to_string())? {
                let Ok(id) = r.get::<_, i64>(0) else { continue };
                let Some(name) = r.get_ref(1).ok().and_then(|v| v.as_str().ok()) else {
                    continue;
                };
                let Some(path) = r.get_ref(2).ok().and_then(|v| v.as_str().ok()) else {
                    continue;
                };
                let Some(item_type) = r.get_ref(3).ok().and_then(|v| v.as_str().ok()) else {
                    continue;
                };
                let Some(alias) = r.get_ref(4).ok().and_then(|v| v.as_str_or_null().ok()) else {
                    continue;
                };
                let Some(note) = r.get_ref(5).ok().and_then(|v| v.as_str_or_null().ok()) else {
                    continue;
                };
                let Ok(fav_i) = r.get::<_, i64>(6) else { continue };
                let Ok(miss_i) = r.get::<_, i64>(7) else { continue };
                let Ok(hide_i) = r.get::<_, i64>(8) else { continue };
                let Some(created_at) = r.get_ref(9).ok().and_then(|v| v.as_str().ok()) else {
                    continue;
                };
                let Some(last_used_at) = r.get_ref(10).ok().and_then(|v| v.as_str_or_null().ok())
                else {
                    continue;
                };
                let Ok(fs_created_at) = r.get::<_, Option<i64>>(11) else {
                    continue;
                };
                let Ok(fs_modified_at) = r.get::<_, Option<i64>>(12) else {
                    continue;
                };
                let Some(icon_path) = r.get_ref(13).ok().and_then(|v| v.as_str_or_null().ok())
                else {
                    continue;
                };

                if id >= 0 && id <= POS_DENSE_MAX_ID && id > max_dense_id {
                    max_dense_id = id;
                }

                // 推进 `item_tags` 游标读取本对象的全部标签（复用栈缓冲，零堆分配）
                while let Some((iid, _, _)) = peek_it {
                    if iid < id {
                        peek_it = next_tag_triple(&mut it_rows)?;
                    } else {
                        break;
                    }
                }
                tag_ids_buf.clear();
                pos_tie_buf.clear();
                let mut prev_pos = i64::MIN;
                let mut has_tie = false;
                while let Some((iid, tid, tpos)) = peek_it {
                    if iid != id {
                        break;
                    }
                    if tag_info_arc.contains_key(&tid) {
                        if !tag_ids_buf.is_empty() && tpos == prev_pos {
                            has_tie = true;
                        }
                        prev_pos = tpos;
                        tag_ids_buf.push(tid);
                        pos_tie_buf.push((tid, tpos));
                    }
                    peek_it = next_tag_triple(&mut it_rows)?;
                }
                if has_tie {
                    pos_tie_buf.sort_by(|a, b| {
                        a.1.cmp(&b.1).then_with(|| {
                            let na = tag_info_arc.get(&a.0).map_or("", |t| t.name.as_str());
                            let nb = tag_info_arc.get(&b.0).map_or("", |t| t.name.as_str());
                            na.cmp(nb)
                        })
                    });
                    tag_ids_buf.clear();
                    tag_ids_buf.extend(pos_tie_buf.iter().map(|&(tid, _)| tid));
                }

                let is_favorite = fav_i != 0;
                let is_missing = miss_i != 0;
                let hide_from_all = hide_i != 0;
                let doc_idx = doc_entries.len();

                // 推进上一代 `id_sorted_slots` 游标（O(1) 寄存器比较，零 HashMap 查找）
                let matched_prev = if let Some(ps) = prev_snap {
                    let pslots = ps.id_sorted_slots.as_ref();
                    while pcursor < pslots.len() {
                        let ps_slot = pslots[pcursor] as usize;
                        let pid = ps.views[ps_slot].id;
                        if pid < id {
                            all_ids_identical = false;
                            pcursor += 1;
                        } else {
                            break;
                        }
                    }
                    if pcursor < pslots.len() {
                        let ps_slot = pslots[pcursor] as usize;
                        if ps.views[ps_slot].id == id {
                            pcursor += 1;
                            Some((ps, ps_slot))
                        } else {
                            all_ids_identical = false;
                            None
                        }
                    } else {
                        all_ids_identical = false;
                        None
                    }
                } else {
                    None
                };

                if let Some((ps, pidx)) = matched_prev {
                    prev_slot_to_doc[pidx] = doc_idx as u32;
                    let prec = &ps.records[pidx];
                    let pentry = &ps.entries[pidx];
                    let pview = &ps.views[pidx];

                    let same_name = prec.name.as_ref() == name;
                    let same_path = prec.path.as_ref() == path;
                    let same_alias = prec.alias.as_deref() == alias;
                    let same_note = prec.note.as_deref() == note;
                    let same_icon = prec.icon_path.as_deref() == icon_path;
                    let same_type = pview.item_type.as_ref() == item_type;
                    let same_tags_ids = pview.tag_ids.as_ref() == tag_ids_buf.as_slice();
                    let same_tags = tag_names_unchanged && same_tags_ids;
                    let same_last_used = pview.last_used_at.as_deref() == last_used_at;

                    if !same_path {
                        all_paths_unchanged = false;
                    }
                    if !(same_name && same_alias) {
                        all_display_names_unchanged = false;
                    }
                    if !(same_name && same_alias && same_tags) {
                        all_texts_unchanged = false;
                    }
                    if !(same_name && same_path && same_alias && same_note && same_tags) {
                        all_searchable_unchanged = false;
                    }
                    if !(pview.is_favorite == is_favorite && same_last_used && same_name) {
                        all_order_keys_unchanged = false;
                    }

                    let rec = if same_name && same_path && same_alias && same_note && same_icon {
                        Arc::clone(prec)
                    } else {
                        Arc::new(Record {
                            name: name.into(),
                            path: path.into(),
                            icon_path: icon_path.map(Box::<str>::from),
                            note: note.map(Box::<str>::from),
                            alias: alias.map(Box::<str>::from),
                        })
                    };

                    let n_lower = if same_name && same_alias {
                        Arc::clone(&ps.names_lower[pidx])
                    } else {
                        let disp = match alias.map(js_trim) {
                            Some(a) if !a.is_empty() => a,
                            _ => name,
                        };
                        Arc::<str>::from(disp.to_lowercase())
                    };

                    let entry = if same_name
                        && same_path
                        && same_alias
                        && same_note
                        && same_type
                        && same_tags
                    {
                        pentry.with_flags(is_favorite, is_missing)
                    } else {
                        let tag_texts: Vec<Arc<Text>> = tag_ids_buf
                            .iter()
                            .filter_map(|tid| tag_info_arc.get(tid).map(|t| text_of(&t.name)))
                            .collect();
                        let src = EntrySource {
                            id,
                            name,
                            path,
                            alias,
                            note,
                            is_favorite,
                            is_missing,
                            item_type,
                        };
                        Entry::build(&src, tag_texts, &mut text_of)
                    };

                    let parent_key = if same_path {
                        Arc::clone(&pview.parent_key)
                    } else {
                        let pk = view::parent_key_of(path);
                        if pk.is_empty() {
                            empty_arc_str()
                        } else {
                            Arc::<str>::from(pk)
                        }
                    };

                    let name_rank = if same_name && same_alias {
                        pview.name_rank
                    } else {
                        let disp = match alias.map(js_trim) {
                            Some(a) if !a.is_empty() => a,
                            _ => name,
                        };
                        if let Some(&rk) = self.name_ranks.get(disp) {
                            rk
                        } else {
                            all_display_names_unchanged = false;
                            pending_rank_docs.push(doc_idx);
                            0
                        }
                    };

                    let tag_ids_arc = if same_tags_ids {
                        Arc::clone(&pview.tag_ids)
                    } else if tag_ids_buf.is_empty() {
                        empty_arc_i64()
                    } else {
                        Arc::<[i64]>::from(tag_ids_buf.as_slice())
                    };

                    let last_used_arc = if same_last_used {
                        pview.last_used_at.as_ref().map(Arc::clone)
                    } else {
                        last_used_at.map(Arc::<str>::from)
                    };

                    let created_arc = if pview.created_at.as_ref() == created_at {
                        Arc::clone(&pview.created_at)
                    } else {
                        Arc::<str>::from(created_at)
                    };

                    let itype_arc = if same_type {
                        Arc::clone(&pview.item_type)
                    } else {
                        intern_item_type(item_type)
                    };

                    let ve = ViewEntry {
                        id,
                        name_rank,
                        item_type: itype_arc,
                        is_favorite,
                        is_missing,
                        hide_from_all,
                        last_used_at: last_used_arc,
                        created_at: created_arc,
                        fs_created_at,
                        fs_modified_at,
                        parent_key,
                        tag_ids: tag_ids_arc,
                    };

                    non_dict_bytes += entry.heap_bytes()
                        + std::mem::size_of::<Entry>()
                        + view_entry_bytes(&ve)
                        + rec.heap_bytes()
                        + std::mem::size_of::<Record>()
                        + n_lower.len()
                        + std::mem::size_of::<Arc<str>>();

                    doc_records.push(rec);
                    doc_names_lower.push(n_lower);
                    doc_entries.push(entry);
                    doc_views.push(ve);
                } else {
                    all_ids_identical = false;
                    all_paths_unchanged = false;
                    all_display_names_unchanged = false;
                    all_texts_unchanged = false;
                    all_searchable_unchanged = false;
                    all_order_keys_unchanged = false;

                    let rec = Arc::new(Record {
                        name: name.into(),
                        path: path.into(),
                        icon_path: icon_path.map(Box::<str>::from),
                        note: note.map(Box::<str>::from),
                        alias: alias.map(Box::<str>::from),
                    });
                    let disp = match alias.map(js_trim) {
                        Some(a) if !a.is_empty() => a,
                        _ => name,
                    };
                    let n_lower = Arc::<str>::from(disp.to_lowercase());
                    let tag_texts: Vec<Arc<Text>> = tag_ids_buf
                        .iter()
                        .filter_map(|tid| tag_info_arc.get(tid).map(|t| text_of(&t.name)))
                        .collect();
                    let src = EntrySource {
                        id,
                        name,
                        path,
                        alias,
                        note,
                        is_favorite,
                        is_missing,
                        item_type,
                    };
                    let entry = Entry::build(&src, tag_texts, &mut text_of);
                    pending_rank_docs.push(doc_idx);
                    let pk = view::parent_key_of(path);
                    let parent_key = if pk.is_empty() {
                        empty_arc_str()
                    } else {
                        Arc::<str>::from(pk)
                    };
                    let tag_ids_arc = if tag_ids_buf.is_empty() {
                        empty_arc_i64()
                    } else {
                        Arc::<[i64]>::from(tag_ids_buf.as_slice())
                    };
                    let ve = ViewEntry {
                        id,
                        name_rank: 0,
                        item_type: intern_item_type(item_type),
                        is_favorite,
                        is_missing,
                        hide_from_all,
                        last_used_at: last_used_at.map(Arc::<str>::from),
                        created_at: Arc::<str>::from(created_at),
                        fs_created_at,
                        fs_modified_at,
                        parent_key,
                        tag_ids: tag_ids_arc,
                    };

                    non_dict_bytes += entry.heap_bytes()
                        + std::mem::size_of::<Entry>()
                        + view_entry_bytes(&ve)
                        + rec.heap_bytes()
                        + std::mem::size_of::<Record>()
                        + n_lower.len()
                        + std::mem::size_of::<Arc<str>>();

                    doc_records.push(rec);
                    doc_names_lower.push(n_lower);
                    doc_entries.push(entry);
                    doc_views.push(ve);
                }
            }

            if let Some(ps) = prev_snap {
                if pcursor < ps.id_sorted_slots.len() || ps.entries.len() != doc_entries.len() {
                    all_ids_identical = false;
                    all_paths_unchanged = false;
                    all_display_names_unchanged = false;
                    all_texts_unchanged = false;
                    all_searchable_unchanged = false;
                    all_order_keys_unchanged = false;
                }
            }
        }
        drop(tx);

        // 维护活跃文本字典 `self.texts`：若全库名称/别名/标签未变，直接保留 `old_texts`（零哈希表重整）
        if all_texts_unchanged && next_texts.is_empty() {
            self.texts = old_texts;
        } else {
            let mut transfer_existing = |s: &str| {
                if !next_texts.contains_key(s) {
                    if let Some((k, v)) = old_texts.remove_entry(s) {
                        next_texts.insert(k, v);
                    } else {
                        new_texts += 1;
                        next_texts.insert(s.to_string(), Arc::new(engine::build_text(s)));
                    }
                }
            };
            for (ve, rec) in doc_views.iter().zip(doc_records.iter()) {
                transfer_existing(&rec.name);
                if let Some(a) = rec.alias.as_deref().map(js_trim).filter(|a| !a.is_empty()) {
                    transfer_existing(a);
                }
                for tid in ve.tag_ids.iter() {
                    if let Some(t) = tag_info_arc.get(tid) {
                        transfer_existing(&t.name);
                    }
                }
            }
            self.texts_bytes = next_texts
                .iter()
                .map(|(k, t)| k.capacity() + text_bytes(t))
                .sum();
            self.texts = next_texts;
        }

        // 维护显示名排序名次表 `self.name_ranks`
        if !all_display_names_unchanged {
            fn display_of(rec: &Record) -> &str {
                match rec.alias.as_deref().map(js_trim) {
                    Some(a) if !a.is_empty() => a,
                    _ => &rec.name,
                }
            }
            let need_recompute = self.name_ranks.is_empty()
                || !pending_rank_docs.is_empty()
                || {
                    let mut distinct: std::collections::HashSet<&str> =
                        std::collections::HashSet::with_capacity(doc_records.len());
                    let mut all_present = true;
                    for rec in &doc_records {
                        let d = display_of(rec);
                        if !self.name_ranks.contains_key(d) {
                            all_present = false;
                            break;
                        }
                        distinct.insert(d);
                    }
                    !(all_present && distinct.len() == self.name_ranks.len())
                };
            if need_recompute {
                self.name_ranks =
                    collation::rank_names(doc_records.iter().map(|r| display_of(r)));
                self.name_ranks_bytes = self
                    .name_ranks
                    .keys()
                    .map(|k| k.capacity() + 8)
                    .sum();
            }
            for (ve, rec) in doc_views.iter_mut().zip(doc_records.iter()) {
                ve.name_rank = self.name_ranks[display_of(rec)];
            }
        }

        // 排成 `ITEM_ORDER`（收藏 DESC → 最近使用 DESC NULLS LAST → 名称 ASC → ID ASC）：
        // - 若排序键完全未变：直接沿用 `prev_slot_to_doc`，零比较；
        // - 若仅少数项变更（如 `launch_item` / `toggle_favorite`）：以 `prev_slot_to_doc` 作为预排种子，
        //   Rust 标准库自适应归并排序（driftsort）自动识别有序段并在 O(N) 内完成重排！
        let n = doc_entries.len();
        let order: Vec<u32> = if all_ids_identical && prev_slot_to_doc.len() == n {
            let mut ord = prev_slot_to_doc;
            if !all_order_keys_unchanged {
                ord.sort_by(|&a, &b| {
                    let ia = a as usize;
                    let ib = b as usize;
                    cmp_item_order(
                        &doc_views[ia],
                        &doc_records[ia],
                        &doc_views[ib],
                        &doc_records[ib],
                    )
                });
            }
            ord
        } else {
            let mut ord: Vec<u32> = (0..n as u32).collect();
            ord.sort_by(|&a, &b| {
                let ia = a as usize;
                let ib = b as usize;
                cmp_item_order(
                    &doc_views[ia],
                    &doc_records[ia],
                    &doc_views[ib],
                    &doc_records[ib],
                )
            });
            ord
        };

        // 按 `order` 重排到最终快照向量，同时一步生成 `id_sorted_slots`（因 `doc_idx` 天然按 `id ASC` 递增，
        // `id_sorted_slots[doc_idx] = slot` 即为严格升序槽位表，无需二次排序！）
        let (entries, views, names_lower, records, id_sorted_slots) = match prev_snap
            .filter(|_| all_ids_identical && all_order_keys_unchanged)
        {
            Some(ps) => {
            let mut entries_out = Vec::with_capacity(n);
            let mut views_out = Vec::with_capacity(n);
            let mut nl_out = Vec::with_capacity(n);
            let mut rec_out = Vec::with_capacity(n);
            let mut opt_e: Vec<Option<Entry>> = doc_entries.into_iter().map(Some).collect();
            let mut opt_v: Vec<Option<ViewEntry>> = doc_views.into_iter().map(Some).collect();
            let mut opt_n: Vec<Option<Arc<str>>> = doc_names_lower.into_iter().map(Some).collect();
            let mut opt_r: Vec<Option<Arc<Record>>> = doc_records.into_iter().map(Some).collect();
            for &d in &order {
                let di = d as usize;
                entries_out.push(opt_e[di].take().unwrap());
                views_out.push(opt_v[di].take().unwrap());
                nl_out.push(opt_n[di].take().unwrap());
                rec_out.push(opt_r[di].take().unwrap());
            }
            (
                entries_out,
                views_out,
                nl_out,
                rec_out,
                Arc::clone(&ps.id_sorted_slots),
            )
            }
            None => {
            let mut entries_out = Vec::with_capacity(n);
            let mut views_out = Vec::with_capacity(n);
            let mut nl_out = Vec::with_capacity(n);
            let mut rec_out = Vec::with_capacity(n);
            let mut id_slots = vec![0u32; n];
            let mut opt_e: Vec<Option<Entry>> = doc_entries.into_iter().map(Some).collect();
            let mut opt_v: Vec<Option<ViewEntry>> = doc_views.into_iter().map(Some).collect();
            let mut opt_n: Vec<Option<Arc<str>>> = doc_names_lower.into_iter().map(Some).collect();
            let mut opt_r: Vec<Option<Arc<Record>>> = doc_records.into_iter().map(Some).collect();
            for (slot, &d) in order.iter().enumerate() {
                let di = d as usize;
                id_slots[di] = slot as u32;
                entries_out.push(opt_e[di].take().unwrap());
                views_out.push(opt_v[di].take().unwrap());
                nl_out.push(opt_n[di].take().unwrap());
                rec_out.push(opt_r[di].take().unwrap());
            }
            (
                entries_out,
                views_out,
                nl_out,
                rec_out,
                Arc::new(id_slots.into_boxed_slice()),
            )
            }
        };

        let pos = match prev_snap.filter(|_| all_ids_identical && all_order_keys_unchanged) {
            Some(ps) => Arc::clone(&ps.pos),
            None => Arc::new(PosIndex::build(&views, max_dense_id)),
        };

        let path_lookup = match prev_snap.filter(|_| all_paths_unchanged) {
            Some(ps) => Arc::clone(&ps.path_lookup),
            None => Arc::new(PathLookup::build(&views, &records)),
        };

        let content_sig = match prev_snap.filter(|_| all_searchable_unchanged) {
            Some(ps) => ps.content_sig,
            None => accel::entries_content_signature(&entries),
        };

        let approx_bytes = self.texts_bytes + non_dict_bytes + self.name_ranks_bytes;

        Ok(BuiltSnapshotArtifacts {
            entries: Arc::new(entries),
            views: Arc::new(views),
            names_lower: Arc::new(names_lower),
            records: Arc::new(records),
            id_sorted_slots,
            path_lookup,
            tag_info: tag_info_arc,
            pos,
            content_sig,
            non_dict_bytes,
            last_build_ms: started.elapsed().as_secs_f64() * 1000.0,
            last_build_new_texts: new_texts,
            cached_texts: self.texts.len(),
            approx_bytes,
        })
    }
}

impl PublishedState {
    fn republish_existing_snapshot(&mut self) {
        let Some(prev) = self.snapshot.as_ref() else {
            return;
        };
        let Some(syn) = self.synonyms.as_ref() else {
            return;
        };
        self.snapshot = Some(Arc::new(Snapshot {
            entries: Arc::clone(&prev.entries),
            views: Arc::clone(&prev.views),
            names_lower: Arc::clone(&prev.names_lower),
            records: Arc::clone(&prev.records),
            id_sorted_slots: Arc::clone(&prev.id_sorted_slots),
            path_lookup: Arc::clone(&prev.path_lookup),
            tag_info: Arc::clone(&prev.tag_info),
            pos: Arc::clone(&prev.pos),
            content_sig: prev.content_sig,
            non_dict_bytes: prev.non_dict_bytes,
            synonyms: Arc::clone(syn),
            accel: self.accel.as_ref().map(Arc::clone),
            stats: self.stats.clone(),
        }));
    }

    fn commit_artifacts(
        &mut self,
        art: BuiltSnapshotArtifacts,
        stamped_version: Option<(u64, i64)>,
        load_synonyms: Option<&dyn Fn() -> Vec<Vec<String>>>,
    ) -> Arc<Snapshot> {
        if self.synonyms.is_none() {
            let syn = match load_synonyms {
                Some(loader) => Synonyms::from_groups(&loader()),
                None => Synonyms::default(),
            };
            self.synonyms = Some(Arc::new(syn));
        }
        if self
            .accel
            .as_ref()
            .is_some_and(|a| a.content_signature() != art.content_sig)
        {
            self.accel = None;
        }
        if self
            .accel_building_sig
            .is_some_and(|sig| sig != art.content_sig)
        {
            self.accel_building_sig = None;
        }
        self.content_sig = art.content_sig;
        self.version = stamped_version;
        self.stats = IndexStats {
            entries: art.entries.len(),
            builds: self.stats.builds + 1,
            last_build_ms: art.last_build_ms,
            last_build_new_texts: art.last_build_new_texts,
            cached_texts: art.cached_texts,
            approx_bytes: art.approx_bytes,
        };
        let syn = Arc::clone(self.synonyms.as_ref().expect("synonyms initialized"));
        let snap = Arc::new(Snapshot {
            entries: art.entries,
            views: art.views,
            names_lower: art.names_lower,
            records: art.records,
            id_sorted_slots: art.id_sorted_slots,
            path_lookup: art.path_lookup,
            tag_info: art.tag_info,
            pos: art.pos,
            content_sig: art.content_sig,
            non_dict_bytes: art.non_dict_bytes,
            synonyms: syn,
            accel: self.accel.as_ref().map(Arc::clone),
            stats: self.stats.clone(),
        });
        self.snapshot = Some(Arc::clone(&snap));
        snap
    }

    fn resolve_frozen(&mut self, snap: &Snapshot, refreeze: bool) -> Option<Arc<FrozenKeys>> {
        if refreeze || self.frozen_views.is_none() {
            self.frozen_views = Some(Arc::clone(&snap.views));
            self.frozen_keys = None;
        }
        let fv = self.frozen_views.as_ref()?;
        if Arc::ptr_eq(fv, &snap.views) {
            return None;
        }
        if self.frozen_keys.is_none() {
            let map: FrozenKeys = fv.iter().map(|v| (v.id, v.last_used_at.clone())).collect();
            self.frozen_keys = Some(Arc::new(map));
        }
        self.frozen_keys.as_ref().map(Arc::clone)
    }

    fn take_accel_job(&mut self) -> Option<(Arc<Vec<Entry>>, u64)> {
        let snap = self.snapshot.as_ref()?;
        let sig = self.content_sig;
        if self.accel.is_some() || self.accel_building_sig == Some(sig) {
            return None;
        }
        let entries = Arc::clone(&snap.entries);
        self.accel_building_sig = Some(sig);
        Some((entries, sig))
    }
}

impl Snapshot {
    /// 第 i 条对象的完整数据（与 get_items_by_ids 同形；include_visuals=false 口径）
    fn item_at(&self, i: usize) -> ItemWithTags {
        let v = &self.views[i];
        let r = &self.records[i];
        let own = |o: &Option<Box<str>>| o.as_ref().map(|b| b.to_string());
        ItemWithTags {
            item: Item {
                id: v.id,
                name: r.name.to_string(),
                path: r.path.to_string(),
                item_type: v.item_type.to_string(),
                icon_path: own(&r.icon_path),
                auto_icon_path: None,
                created_at: v.created_at.to_string(),
                last_used_at: v.last_used_at.as_ref().map(|s| s.to_string()),
                is_favorite: v.is_favorite,
                is_missing: v.is_missing,
                note: own(&r.note),
                fs_created_at: v.fs_created_at,
                fs_modified_at: v.fs_modified_at,
                hide_from_all: v.hide_from_all,
                alias: own(&r.alias),
            },
            tags: v
                .tag_ids
                .iter()
                .filter_map(|t| self.tag_info.get(t).cloned())
                .collect(),
        }
    }

    fn search_unlocked(&self, params: &SearchParams) -> Vec<i64> {
        let query = engine::compile(&params.query, Mode::parse(&params.mode), &self.synonyms);
        let hits = match self
            .accel
            .as_ref()
            .and_then(|a| a.candidates_for_current_order(&query, &self.entries, |id| self.pos.get(id)))
        {
            None => match &params.scope {
                None => engine::run(&query, self.entries.as_slice()),
                Some(ids) => engine::run(
                    &query,
                    ids.iter()
                        .filter_map(|&id| self.pos.get(id).map(|i| &self.entries[i])),
                ),
            },
            Some(cand) => match &params.scope {
                None => {
                    engine::run_candidates(&query, cand.iter().map(|&i| &self.entries[i as usize]))
                }
                Some(ids) => {
                    let n = self.entries.len();
                    let mut mask = vec![0u64; n.div_ceil(64)];
                    for &c in &cand {
                        let ci = c as usize;
                        if ci < n {
                            mask[ci >> 6] |= 1u64 << (ci & 63);
                        }
                    }
                    engine::run_candidates(
                        &query,
                        ids.iter().filter_map(|&id| {
                            let i = self.pos.get(id)?;
                            ((mask[i >> 6] & (1u64 << (i & 63))) != 0).then_some(&self.entries[i])
                        }),
                    )
                }
            },
        };
        hits.into_iter()
            .filter(|e| {
                engine::type_matches(&e.item_type, &params.type_filter)
                    && !(params.hide_missing && e.is_missing)
            })
            .map(|e| e.id)
            .collect()
    }
}

/// 主窗视图请求：视图参数（文件柜成员已由调用方解析）+ 搜索词 + 是否重拍冻结键。
#[derive(Debug, Clone, Default)]
pub struct ViewRequest {
    pub params: ViewParams,
    pub query: String,
    pub mode: String,
    pub refreeze: bool,
}

#[derive(Debug, Default, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ViewResponse {
    pub ids: Vec<i64>,
    pub browse_dir: Option<String>,
    /// 库内对象总数（空库判定）
    pub library_total: usize,
    /// 首页对象（与 `get_items_page` 可视页同形）。由 `view_query` 命令填充；`view()` 本身不组装。
    #[serde(default)]
    pub items: Vec<ItemWithTags>,
}

#[derive(Debug, Clone, Default, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct LibraryStats {
    pub total: usize,
    pub favorites: usize,
    pub recent: usize,
    pub untagged: usize,
    pub missing_ids: Vec<i64>,
    /// (标签, 计数)，按标签 id 排序
    pub tag_counts: Vec<(i64, usize)>,
}

fn demote_accel_thread() {
    #[cfg(windows)]
    unsafe {
        use windows_sys::Win32::System::Threading::{
            GetCurrentThread, SetThreadPriority, THREAD_PRIORITY_BELOW_NORMAL,
        };
        let _ = SetThreadPriority(GetCurrentThread(), THREAD_PRIORITY_BELOW_NORMAL);
    }
}

impl SearchIndex {
    fn lock_state(&self) -> std::sync::MutexGuard<'_, PublishedState> {
        self.state.lock().unwrap_or_else(|p| p.into_inner())
    }

    fn lock_rebuild(&self) -> std::sync::MutexGuard<'_, RebuildCache> {
        self.rebuild_lock.lock().unwrap_or_else(|p| p.into_inner())
    }

    /// 当用户编辑了磁盘上的 `synonyms.json`（`epoch` 推进）时，热更新内存同义词并同步到只读快照。
    pub fn sync_synonyms_epoch(&self, epoch: u64, groups: &[Vec<String>]) {
        let mut st = self.lock_state();
        if st.synonyms_epoch == epoch && st.synonyms.is_some() {
            return;
        }
        st.synonyms = Some(Arc::new(Synonyms::from_groups(groups)));
        st.synonyms_epoch = epoch;
        st.republish_existing_snapshot();
    }

    fn ensure_synonyms_loaded(&self, load_synonyms: &dyn Fn() -> Vec<Vec<String>>) {
        let missing = self.lock_state().synonyms.is_none();
        if !missing {
            return;
        }
        let built = Arc::new(Synonyms::from_groups(&load_synonyms()));
        let mut st = self.lock_state();
        if st.synonyms.is_none() {
            st.synonyms = Some(built);
            st.republish_existing_snapshot();
        }
    }

    /// 单连接新鲜度核对与锁外增量构建（供单元测试、`tl tui` 及显式持连接调用方使用）。
    fn acquire_snapshot_conn(
        &self,
        conn: &Connection,
        load_synonyms: &dyn Fn() -> Vec<Vec<String>>,
    ) -> Result<Arc<Snapshot>, String> {
        self.ensure_synonyms_loaded(load_synonyms);
        let v0 = (0u64, data_version(conn)?);
        {
            let st = self.lock_state();
            if st.version == Some(v0) {
                if let Some(snap) = &st.snapshot {
                    return Ok(Arc::clone(snap));
                }
            }
        }
        let mut rb = self.lock_rebuild();
        let v1 = (0u64, data_version(conn)?);
        let prev_snap = {
            let st = self.lock_state();
            if st.version == Some(v1) {
                if let Some(snap) = &st.snapshot {
                    return Ok(Arc::clone(snap));
                }
            }
            st.snapshot.as_ref().map(Arc::clone)
        };
        let art = rb.build_artifacts(conn, prev_snap.as_deref())?;
        let v2 = (0u64, data_version(conn)?);
        let stamped = (v1 == v2).then_some(v2);
        let snap = {
            let mut st = self.lock_state();
            st.commit_artifacts(art, stamped, Some(load_synonyms))
        };
        drop(prev_snap);
        Ok(snap)
    }

    /// 多连接池无竞争新鲜度核对与锁外增量构建（GUI / IPC 主路径）：
    /// - 仅花 ~0.5µs 读取 `db.read_data_version_epoch()` 即释放 `read_conn`；
    /// - 若需重建，借用 4 路 `db.query_conn()`（256MB mmap）在锁外执行扫描，并以 `v1 == v2` 校验严格可线性化。
    fn acquire_snapshot_db(
        &self,
        db: &Database,
        load_synonyms: &dyn Fn() -> Vec<Vec<String>>,
    ) -> Result<Arc<Snapshot>, String> {
        self.ensure_synonyms_loaded(load_synonyms);
        let v0 = db.read_data_version_epoch()?;
        {
            let st = self.lock_state();
            if st.version == Some(v0) {
                if let Some(snap) = &st.snapshot {
                    return Ok(Arc::clone(snap));
                }
            }
        }
        let mut rb = self.lock_rebuild();
        let v1 = db.read_data_version_epoch()?;
        let prev_snap = {
            let st = self.lock_state();
            if st.version == Some(v1) {
                if let Some(snap) = &st.snapshot {
                    return Ok(Arc::clone(snap));
                }
            }
            st.snapshot.as_ref().map(Arc::clone)
        };
        let art = {
            let qc = db.query_conn()?;
            rb.build_artifacts(qc.conn(), prev_snap.as_deref())?
        };
        let v2 = db.read_data_version_epoch()?;
        let stamped = (v1 == v2).then_some(v2);
        let snap = {
            let mut st = self.lock_state();
            st.commit_artifacts(art, stamped, Some(load_synonyms))
        };
        drop(prev_snap);
        Ok(snap)
    }

    fn spawn_accel(&self, entries: Arc<Vec<Entry>>, sig: u64) {
        let state = Arc::clone(&self.state);
        let cv = Arc::clone(&self.accel_cv);
        let spawned = std::thread::Builder::new()
            .name("tl-search-accel".into())
            .spawn(move || {
                demote_accel_thread();
                let accel = Arc::new(Accel::build(&entries));
                let mut g = state.lock().unwrap_or_else(|p| p.into_inner());
                if g.accel_building_sig == Some(sig) {
                    g.accel_building_sig = None;
                }
                if g.content_sig == accel.content_signature() {
                    g.accel = Some(accel);
                    g.republish_existing_snapshot();
                }
                cv.notify_all();
            });
        if spawned.is_err() {
            let mut g = self.lock_state();
            if g.accel_building_sig == Some(sig) {
                g.accel_building_sig = None;
            }
            self.accel_cv.notify_all();
        }
    }

    fn maybe_trigger_accel(&self) {
        let job = self.lock_state().take_accel_job();
        if let Some((entries, sig)) = job {
            self.spawn_accel(entries, sig);
        }
    }

    fn wait_accel(&self) {
        let mut g = self.lock_state();
        while g.accel.is_none() && g.accel_building_sig.is_some() {
            g = self.accel_cv.wait(g).unwrap_or_else(|p| p.into_inner());
        }
    }

    /// 确保索引已建且是最新（首次调用即建）。会等到加速表就绪。
    pub fn warm(
        &self,
        conn: &Connection,
        load_synonyms: &dyn Fn() -> Vec<Vec<String>>,
    ) -> Result<(), String> {
        let _ = self.acquire_snapshot_conn(conn, load_synonyms)?;
        self.maybe_trigger_accel();
        self.wait_accel();
        Ok(())
    }

    pub fn warm_db(
        &self,
        db: &Database,
        load_synonyms: &dyn Fn() -> Vec<Vec<String>>,
    ) -> Result<(), String> {
        let _ = self.acquire_snapshot_db(db, load_synonyms)?;
        self.maybe_trigger_accel();
        self.wait_accel();
        Ok(())
    }

    /// 已建过索引时按需在锁外增量重建；从没建过则什么都不做。
    pub fn refresh_if_built(&self, conn: &Connection) -> Result<(), String> {
        let v0 = (0u64, data_version(conn)?);
        {
            let st = self.lock_state();
            if st.snapshot.is_none() || st.version == Some(v0) {
                return Ok(());
            }
        }
        let mut rb = self.lock_rebuild();
        let v1 = (0u64, data_version(conn)?);
        let prev_snap = {
            let st = self.lock_state();
            if st.snapshot.is_none() || st.version == Some(v1) {
                return Ok(());
            }
            st.snapshot.as_ref().map(Arc::clone)
        };
        let art = rb.build_artifacts(conn, prev_snap.as_deref())?;
        let v2 = (0u64, data_version(conn)?);
        let stamped = (v1 == v2).then_some(v2);
        {
            let mut st = self.lock_state();
            let _ = st.commit_artifacts(art, stamped, None);
        }
        drop(prev_snap);
        Ok(())
    }

    /// `data_sync` 专用：从 4 路 `query_pool` 在锁外增量重建并原子发布快照，期间不阻塞任何在途窗口读请求。
    pub fn refresh_if_built_db(&self, db: &Database) -> Result<(), String> {
        let v0 = db.read_data_version_epoch()?;
        {
            let st = self.lock_state();
            if st.snapshot.is_none() || st.version == Some(v0) {
                return Ok(());
            }
        }
        let mut rb = self.lock_rebuild();
        let v1 = db.read_data_version_epoch()?;
        let prev_snap = {
            let st = self.lock_state();
            if st.snapshot.is_none() || st.version == Some(v1) {
                return Ok(());
            }
            st.snapshot.as_ref().map(Arc::clone)
        };
        let art = {
            let qc = db.query_conn()?;
            rb.build_artifacts(qc.conn(), prev_snap.as_deref())?
        };
        let v2 = db.read_data_version_epoch()?;
        let stamped = (v1 == v2).then_some(v2);
        {
            let mut st = self.lock_state();
            let _ = st.commit_artifacts(art, stamped, None);
        }
        drop(prev_snap);
        Ok(())
    }

    /// 按查询返回全部命中 ID（已排序、已应用类型与丢失筛选）。锁外并发执行打分。
    pub fn search(
        &self,
        conn: &Connection,
        params: &SearchParams,
        load_synonyms: &dyn Fn() -> Vec<Vec<String>>,
    ) -> Result<Vec<i64>, String> {
        let snap = self.acquire_snapshot_conn(conn, load_synonyms)?;
        if !js_trim(&params.query).is_empty() {
            self.maybe_trigger_accel();
        }
        Ok(snap.search_unlocked(params))
    }

    /// 主窗视图：浏览时按视图管线筛选排序，搜索时把视图范围交给搜索。返回全部 ID（已排序）。
    pub fn view(
        &self,
        conn: &Connection,
        req: &ViewRequest,
        load_synonyms: &dyn Fn() -> Vec<Vec<String>>,
    ) -> Result<ViewResponse, String> {
        self.view_with_first_page(conn, req, load_synonyms, 0)
    }

    pub fn view_with_first_page(
        &self,
        conn: &Connection,
        req: &ViewRequest,
        load_synonyms: &dyn Fn() -> Vec<Vec<String>>,
        first_page: usize,
    ) -> Result<ViewResponse, String> {
        let snap = self.acquire_snapshot_conn(conn, load_synonyms)?;
        Ok(self.execute_view_on_snapshot(&snap, req, first_page))
    }

    pub fn view_with_first_page_db(
        &self,
        db: &Database,
        req: &ViewRequest,
        load_synonyms: &dyn Fn() -> Vec<Vec<String>>,
        first_page: usize,
    ) -> Result<ViewResponse, String> {
        let snap = self.acquire_snapshot_db(db, load_synonyms)?;
        Ok(self.execute_view_on_snapshot(&snap, req, first_page))
    }

    fn execute_view_on_snapshot(
        &self,
        snap: &Snapshot,
        req: &ViewRequest,
        first_page: usize,
    ) -> ViewResponse {
        let has_search = !js_trim(&req.query).is_empty();
        let (frozen, job) = {
            let mut st = self.lock_state();
            let frozen = st.resolve_frozen(snap, req.refreeze);
            let job = if has_search { st.take_accel_job() } else { None };
            (frozen, job)
        };
        if let Some((entries, sig)) = job {
            self.spawn_accel(entries, sig);
        }

        let mut params = req.params.clone();
        params.has_search = has_search;
        let out = view::run_view(&snap.views, &params, frozen.as_deref());
        let browse_dir = out.browse_dir;
        let ids = match out.plan {
            ViewPlan::Browse(ids) => ids,
            ViewPlan::Search(scope) => snap.search_unlocked(&SearchParams {
                query: req.query.clone(),
                mode: req.mode.clone(),
                scope,
                type_filter: params.type_filter.clone(),
                hide_missing: params.hide_missing,
            }),
        };
        let items = if first_page == 0 || ids.is_empty() {
            Vec::new()
        } else {
            ids.iter()
                .take(first_page)
                .filter_map(|&id| snap.pos.get(id).map(|i| snap.item_at(i)))
                .collect()
        };
        ViewResponse {
            ids,
            browse_dir,
            library_total: snap.views.len(),
            items,
        }
    }

    /// 主窗 typeahead：单次获取无锁快照后在同一组视图参数（不重拍冻结键）里查找首个前缀/子串命中项。
    pub fn typeahead(
        &self,
        conn: &Connection,
        req: &ViewRequest,
        text: &str,
        load_synonyms: &dyn Fn() -> Vec<Vec<String>>,
    ) -> Result<Option<i64>, String> {
        if text.is_empty() {
            return Ok(None);
        }
        let snap = self.acquire_snapshot_conn(conn, load_synonyms)?;
        Ok(self.execute_typeahead_on_snapshot(&snap, req, text))
    }

    pub fn typeahead_db(
        &self,
        db: &Database,
        req: &ViewRequest,
        text: &str,
        load_synonyms: &dyn Fn() -> Vec<Vec<String>>,
    ) -> Result<Option<i64>, String> {
        if text.is_empty() {
            return Ok(None);
        }
        let snap = self.acquire_snapshot_db(db, load_synonyms)?;
        Ok(self.execute_typeahead_on_snapshot(&snap, req, text))
    }

    fn execute_typeahead_on_snapshot(
        &self,
        snap: &Snapshot,
        req: &ViewRequest,
        text: &str,
    ) -> Option<i64> {
        let has_search = !js_trim(&req.query).is_empty();
        let (frozen, job) = {
            let mut st = self.lock_state();
            let frozen = st.resolve_frozen(snap, false);
            let job = if has_search { st.take_accel_job() } else { None };
            (frozen, job)
        };
        if let Some((entries, sig)) = job {
            self.spawn_accel(entries, sig);
        }

        let mut params = req.params.clone();
        params.has_search = has_search;
        let out = view::run_view(&snap.views, &params, frozen.as_deref());
        let ids = match out.plan {
            ViewPlan::Browse(ids) => ids,
            ViewPlan::Search(scope) => snap.search_unlocked(&SearchParams {
                query: req.query.clone(),
                mode: req.mode.clone(),
                scope,
                type_filter: params.type_filter.clone(),
                hide_missing: params.hide_missing,
            }),
        };

        let needle = text.to_lowercase();
        let mut substring = None;
        for id in ids {
            let Some(i) = snap.pos.get(id) else {
                continue;
            };
            let name = &snap.names_lower[i];
            if name.starts_with(&needle) {
                return Some(id);
            }
            if substring.is_none() && name.contains(&needle) {
                substring = Some(id);
            }
        }
        substring
    }

    /// 侧栏与状态栏的计数（在无锁快照上以密集平坦数组统计，不阻塞并发搜索与取页）。
    pub fn library_stats(
        &self,
        conn: &Connection,
        tag_groups: &[(i64, Vec<i64>)],
        load_synonyms: &dyn Fn() -> Vec<Vec<String>>,
    ) -> Result<LibraryStats, String> {
        let snap = self.acquire_snapshot_conn(conn, load_synonyms)?;
        Ok(Self::compute_stats_on_snapshot(&snap, tag_groups))
    }

    pub fn library_stats_db(
        &self,
        db: &Database,
        tag_groups: &[(i64, Vec<i64>)],
        load_synonyms: &dyn Fn() -> Vec<Vec<String>>,
    ) -> Result<LibraryStats, String> {
        let snap = self.acquire_snapshot_db(db, load_synonyms)?;
        Ok(Self::compute_stats_on_snapshot(&snap, tag_groups))
    }

    fn compute_stats_on_snapshot(snap: &Snapshot, tag_groups: &[(i64, Vec<i64>)]) -> LibraryStats {
        let c = view::compute_library_stats(&snap.views, tag_groups);
        LibraryStats {
            total: c.total,
            favorites: c.favorites,
            recent: c.recent,
            untagged: c.untagged,
            missing_ids: c.missing_ids,
            tag_counts: c.tag_counts,
        }
    }

    /// 钉住视图：直接在已按 `ITEM_ORDER` 排好的无锁快照上扫描标签（含后代闭包）并返回 `(标题, 总数, Top-N)`，
    /// 彻底免除 50k 行 SQL 排序与 `items_with_tags` 二次水合。
    pub fn pin_tag_items_db(
        &self,
        db: &Database,
        tag_id: i64,
        limit: usize,
        load_synonyms: &dyn Fn() -> Vec<Vec<String>>,
    ) -> Result<Option<(String, usize, Vec<ItemWithTags>)>, String> {
        let snap = self.acquire_snapshot_db(db, load_synonyms)?;
        let Some(tag) = snap.tag_info.get(&tag_id) else {
            return Ok(None);
        };
        let title = tag.name.clone();
        let expanded = {
            let qc = db.query_conn()?;
            tag_service::expand_with_descendants(qc.conn(), &[tag_id])?
        };
        let group = CompiledTagGroup::compile(&expanded);
        let mut total = 0usize;
        let mut items = Vec::with_capacity(limit.min(64));
        for (i, v) in snap.views.iter().enumerate() {
            if group.matches(&v.tag_ids) {
                total += 1;
                if items.len() < limit {
                    items.push(snap.item_at(i));
                }
            }
        }
        Ok(Some((title, total, items)))
    }

    /// 钉住视图：直接在已按 `ITEM_ORDER` 排好的无锁快照上扫描文件柜成员（含子孙柜/关联目录）并返回 `(路径标题, 总数, Top-N)`。
    pub fn pin_cabinet_items_db(
        &self,
        db: &Database,
        cabinet_id: i64,
        limit: usize,
        load_synonyms: &dyn Fn() -> Vec<Vec<String>>,
    ) -> Result<Option<(String, usize, Vec<ItemWithTags>)>, String> {
        let (title, members, linked_folder) = {
            let qc = db.query_conn()?;
            let cabinets = cabinet_service::get_cabinets(qc.conn())?;
            if !cabinets.iter().any(|c| c.id == cabinet_id) {
                return Ok(None);
            }
            let mut names = Vec::new();
            let mut seen = std::collections::HashSet::new();
            let mut cur = cabinets.iter().find(|c| c.id == cabinet_id);
            while let Some(c) = cur {
                if !seen.insert(c.id) {
                    break;
                }
                names.push(c.name.clone());
                cur = c.parent_id.and_then(|p| cabinets.iter().find(|x| x.id == p));
            }
            names.reverse();
            let title = names.join(" / ");
            if let Some(folder) = cabinets
                .iter()
                .find(|c| c.id == cabinet_id)
                .and_then(|c| c.folder_path.clone())
            {
                (title, Vec::new(), Some(folder))
            } else {
                let (ids, _) = cabinet_service::cabinet_member_ids(qc.conn(), cabinet_id, true)?;
                (title, ids, None)
            }
        };
        let snap = self.acquire_snapshot_db(db, load_synonyms)?;
        let mut total = 0usize;
        let mut items = Vec::with_capacity(limit.min(64));
        if let Some(folder) = linked_folder {
            for (i, rec) in snap.records.iter().enumerate() {
                if view::is_under_dir(&rec.path, &folder) {
                    total += 1;
                    if items.len() < limit {
                        items.push(snap.item_at(i));
                    }
                }
            }
        } else {
            let set = MemberSet::build(&members);
            for (i, v) in snap.views.iter().enumerate() {
                if set.contains(v.id) {
                    total += 1;
                    if items.len() < limit {
                        items.push(snap.item_at(i));
                    }
                }
            }
        }
        Ok(Some((title, total, items)))
    }

    /// 双击/回车打开文件夹或隐藏对象时的逐级浏览落点判定：直接在无锁内存快照上零分配扫描，免除全表 SQL 查询。
    pub fn browse_target(
        &self,
        conn: &Connection,
        id: i64,
        load_synonyms: &dyn Fn() -> Vec<Vec<String>>,
    ) -> Result<Option<BrowseTarget>, String> {
        let snap = self.acquire_snapshot_conn(conn, load_synonyms)?;
        Ok(Self::browse_target_on_snapshot(&snap, id))
    }

    pub fn browse_target_db(
        &self,
        db: &Database,
        id: i64,
        load_synonyms: &dyn Fn() -> Vec<Vec<String>>,
    ) -> Result<Option<BrowseTarget>, String> {
        let snap = self.acquire_snapshot_db(db, load_synonyms)?;
        Ok(Self::browse_target_on_snapshot(&snap, id))
    }

    fn browse_target_on_snapshot(snap: &Snapshot, id: i64) -> Option<BrowseTarget> {
        let idx = snap.pos.get(id)?;
        let v = &snap.views[idx];
        if v.is_missing {
            return None;
        }
        let is_folder = v.item_type.as_ref() == "folder";
        if !is_folder && !v.hide_from_all {
            return None;
        }
        let item_ref = PathRef {
            id: v.id,
            path: &snap.records[idx].path,
            is_folder,
            hide_from_all: v.hide_from_all,
        };
        let views = &snap.views;
        let records = &snap.records;
        browse::browse_target_ref(item_ref, false, || {
            views.iter().zip(records.iter()).map(|(ve, rec)| PathRef {
                id: ve.id,
                path: &rec.path,
                is_folder: ve.item_type.as_ref() == "folder",
                hide_from_all: ve.hide_from_all,
            })
        })
    }

    /// 主窗取页：按请求顺序在无锁快照上返回对象（已不存在的略去）。
    pub fn items_page(
        &self,
        conn: &Connection,
        ids: &[i64],
        load_synonyms: &dyn Fn() -> Vec<Vec<String>>,
    ) -> Result<Vec<ItemWithTags>, String> {
        let snap = self.acquire_snapshot_conn(conn, load_synonyms)?;
        Ok(ids
            .iter()
            .filter_map(|&id| snap.pos.get(id).map(|i| snap.item_at(i)))
            .collect())
    }

    pub fn items_page_db(
        &self,
        db: &Database,
        ids: &[i64],
        load_synonyms: &dyn Fn() -> Vec<Vec<String>>,
    ) -> Result<Vec<ItemWithTags>, String> {
        let snap = self.acquire_snapshot_db(db, load_synonyms)?;
        Ok(ids
            .iter()
            .filter_map(|&id| snap.pos.get(id).map(|i| snap.item_at(i)))
            .collect())
    }

    /// 快速窗无锁快照完成：搜索 + 按命中顺序组装前 `limit` 条对象。
    pub fn search_page(
        &self,
        conn: &Connection,
        params: &SearchParams,
        limit: usize,
        load_synonyms: &dyn Fn() -> Vec<Vec<String>>,
    ) -> Result<SearchPage, String> {
        let snap = self.acquire_snapshot_conn(conn, load_synonyms)?;
        Ok(self.execute_search_page_on_snapshot(&snap, params, limit))
    }

    pub fn search_page_db(
        &self,
        db: &Database,
        params: &SearchParams,
        limit: usize,
        load_synonyms: &dyn Fn() -> Vec<Vec<String>>,
    ) -> Result<SearchPage, String> {
        let snap = self.acquire_snapshot_db(db, load_synonyms)?;
        Ok(self.execute_search_page_on_snapshot(&snap, params, limit))
    }

    fn execute_search_page_on_snapshot(
        &self,
        snap: &Snapshot,
        params: &SearchParams,
        limit: usize,
    ) -> SearchPage {
        if !js_trim(&params.query).is_empty() {
            self.maybe_trigger_accel();
        }
        let t0 = Instant::now();
        let ids = snap.search_unlocked(params);
        let search_ms = t0.elapsed().as_secs_f64() * 1000.0;
        let total = ids.len();
        let t1 = Instant::now();
        let items: Vec<ItemWithTags> = ids
            .iter()
            .take(limit)
            .filter_map(|&id| snap.pos.get(id).map(|i| snap.item_at(i)))
            .collect();
        let assemble_ms = t1.elapsed().as_secs_f64() * 1000.0;

        SearchPage {
            total,
            indexed: snap.stats.entries,
            items,
            search_ms,
            assemble_ms,
        }
    }

    /// 核对预览或打开的目标路径是否属于库内已登记对象（等于某对象路径，或落在某已登记文件夹对象之下）。
    pub fn registered_preview_owner(
        &self,
        conn: &Connection,
        path: &str,
        load_synonyms: &dyn Fn() -> Vec<Vec<String>>,
    ) -> Result<Option<String>, String> {
        if crate::commands::object_preview_commands::has_relative_segment(path) {
            return Ok(None);
        }
        let snap = self.acquire_snapshot_conn(conn, load_synonyms)?;
        Ok(Self::preview_owner_on_snapshot(&snap, path))
    }

    pub fn registered_preview_owner_db(
        &self,
        db: &Database,
        path: &str,
        load_synonyms: &dyn Fn() -> Vec<Vec<String>>,
    ) -> Result<Option<String>, String> {
        if crate::commands::object_preview_commands::has_relative_segment(path) {
            return Ok(None);
        }
        let snap = self.acquire_snapshot_db(db, load_synonyms)?;
        Ok(Self::preview_owner_on_snapshot(&snap, path))
    }

    fn preview_owner_on_snapshot(snap: &Snapshot, path: &str) -> Option<String> {
        let norm = crate::services::item_service::normalize_user_path(path);
        let trimmed = norm.trim().trim_end_matches(['\\', '/']).as_bytes();
        if trimmed.is_empty() {
            return None;
        }
        let lookup = &snap.path_lookup;
        let pos_map = &snap.pos;
        let records = &snap.records;
        let views = &snap.views;

        // 1) O(1) 精确对象路径命中（失效对象不得通过预览鉴权与 asset 放行）
        let full_hash = hash_norm_path_bytes(trimmed);
        if let Some(idx) = lookup.find_matching(full_hash, pos_map, |i| {
            !views[i].is_missing
                && crate::commands::object_preview_commands::paths_equal(&records[i].path, &norm)
        }) {
            return Some(records[idx].path.to_string());
        }

        // 2) O(路径深度) 由深到浅检查所有祖先目录前缀，优先命中最近的已登记有效文件夹对象
        // （避免父目录已登记时误把显式登记的嵌套符号链接/联接目录判为越界，同时收窄 asset 授权面）
        for pos in (1..trimmed.len()).rev() {
            let b = trimmed[pos];
            if b != b'\\' && b != b'/' {
                continue;
            }
            let prefix = &trimmed[..pos];
            let end = prefix
                .iter()
                .rposition(|&c| c != b'\\' && c != b'/')
                .map_or(0, |p| p + 1);
            if end == 0 {
                continue;
            }
            let p_hash = hash_norm_path_bytes(&prefix[..end]);
            if let Some(idx) = lookup.find_matching(p_hash, pos_map, |i| {
                !views[i].is_missing
                    && views[i].item_type.as_ref() == "folder"
                    && crate::commands::object_preview_commands::is_under_dir(
                        &records[i].path,
                        &norm,
                    )
            }) {
                return Some(records[idx].path.to_string());
            }
        }
        None
    }

    pub fn stats(&self) -> IndexStats {
        self.lock_state().stats.clone()
    }
}

/// [`SearchIndex::search_page`] 的返回：命中总数、前若干条对象、本趟计时。
#[derive(Debug)]
pub struct SearchPage {
    pub total: usize,
    pub indexed: usize,
    pub items: Vec<ItemWithTags>,
    pub search_ms: f64,
    pub assemble_ms: f64,
}
