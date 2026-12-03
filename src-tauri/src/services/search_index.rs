//! 内存搜索索引（主窗与快速搜索窗共用，支持无锁并发快照读与跨元数据更新保留加速表）。
//!
//! - 条目按 `get_items` 的默认排序（收藏 → 最近使用 → 名称）保存，与对象表一一对应；
//! - 新鲜度：每次查询前比对只读连接的 `PRAGMA data_version`（任何连接提交后都会变：
//!   本应用写入、tl CLI 等外部写入都覆盖），变了就重建；data_sync 检测到变化时也会在
//!   后台先重建（[`SearchIndex::refresh_if_built`]），让下一次按键不承担重建耗时；
//! - 重建是「重读行 + 复用派生字段」：名称/别名/标签名的拼音等字段按原文缓存，
//!   只有新出现或改过的文本才重新分词，所以改一个对象只为那一个对象付拼音代价；
//! - **加速表跨写复用**：当写入仅改变 `last_used_at` / `is_favorite` / `is_missing` / `hide_from_all`
//!   （可搜索文本签名 `content_sig` 不变）时，直接保留已建好的 `Arc<Accel>` 并按对象 ID 映射新顺序，
//!   彻底消除启动程序、切换收藏或后台对账清空加速表引发的重建风暴；
//! - **无锁并发查询快照（`Arc<Snapshot>`）**：新鲜度校验后克隆 `Arc<Snapshot>` 立即释放互斥锁，
//!   快速窗搜索、主窗视图排序、取页、目录浏览判定与统计完全并行执行、互不阻塞；
//! - **惰性冻结键（Lazy FrozenKeys）**：`refreeze` 时仅以 `Arc::clone(&snap.views)` 零分配锁存视图快照；
//!   只要库未发生后续写提交，`Arc::ptr_eq` 直接走无冻结表快速路径，仅在发生写入且需跨代保持冻结序时才按需实例化映射表；
//! - **同义词热重载**：配合 `synonym_service` 文件指纹 `epoch` 自动热更新内存同义词等价类。

use std::collections::HashMap;
use std::sync::{Arc, Condvar, Mutex};
use std::time::Instant;

use rusqlite::Connection;
use serde::Serialize;

use crate::models::{Item, ItemWithTags, Tag};
use crate::search::accel::{self, Accel};
use crate::search::engine::{self, js_trim, Entry, EntrySource, Mode, Synonyms, Text};
use crate::services::item_service::ITEM_ORDER;
use crate::view::browse::{self, BrowseTarget, PathRef};
use crate::view::{self, collation, FrozenKeys, ViewEntry, ViewParams, ViewPlan};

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

/// 取页所需、视图字段里没有的列（紧凑存放：Box<str> 比 String 少 8 字节）
struct Record {
    name: Box<str>,
    path: Box<str>,
    icon_path: Option<Box<str>>,
    note: Option<Box<str>>,
    alias: Option<Box<str>>,
}

impl Record {
    fn heap_bytes(&self) -> usize {
        let opt = |o: &Option<Box<str>>| o.as_ref().map_or(0, |b| b.len());
        self.name.len()
            + self.path.len()
            + opt(&self.icon_path)
            + opt(&self.note)
            + opt(&self.alias)
    }
}

/// 归一化路径哈希索引：64 位 FNV-1a 映射首个槽位（冲突或同路径多行落入 overflow），
/// 让预览路径归属核对在 O(路径深度) ~5 次常数哈希查找内完成。
#[derive(Default)]
struct PathLookup {
    primary: HashMap<u64, u32>,
    overflow: HashMap<u64, Vec<u32>>,
}

#[inline]
fn hash_norm_path_bytes(raw: &[u8]) -> u64 {
    let mut h: u64 = 0xcbf2_9ce4_8422_2325;
    for &b in raw {
        let nb = if b == b'/' { b'\\' } else { b.to_ascii_lowercase() };
        h ^= nb as u64;
        h = h.wrapping_mul(0x0100_0000_01b3);
    }
    h
}

impl PathLookup {
    fn build(records: &[Record]) -> Self {
        let mut primary = HashMap::with_capacity(records.len());
        let mut overflow: HashMap<u64, Vec<u32>> = HashMap::new();
        for (idx, rec) in records.iter().enumerate() {
            let trimmed = rec.path.trim().trim_end_matches(['\\', '/']).as_bytes();
            if trimmed.is_empty() {
                continue;
            }
            let h = hash_norm_path_bytes(trimmed);
            let slot = idx as u32;
            if let std::collections::hash_map::Entry::Vacant(v) = primary.entry(h) {
                v.insert(slot);
            } else {
                overflow.entry(h).or_default().push(slot);
            }
        }
        Self { primary, overflow }
    }

    #[inline]
    fn find_matching<F>(&self, hash: u64, mut pred: F) -> Option<usize>
    where
        F: FnMut(usize) -> bool,
    {
        let first = *self.primary.get(&hash)? as usize;
        if pred(first) {
            return Some(first);
        }
        if let Some(rest) = self.overflow.get(&hash) {
            for &idx in rest {
                let i = idx as usize;
                if pred(i) {
                    return Some(i);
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
    names_lower: Arc<Vec<Box<str>>>,
    records: Arc<Vec<Record>>,
    path_lookup: Arc<PathLookup>,
    tag_info: Arc<HashMap<i64, Tag>>,
    pos: Arc<HashMap<i64, usize>>,
    synonyms: Arc<Synonyms>,
    accel: Option<Arc<Accel>>,
    stats: IndexStats,
}

#[derive(Default)]
struct Inner {
    version: Option<i64>,
    content_sig: u64,
    snapshot: Option<Arc<Snapshot>>,
    /// 显示名 → 排序名次；显示名集合不变时（只改了最近使用/收藏等）复用，不重排
    name_ranks: HashMap<String, u32>,
    /// 会话内冻结基准：先以零分配 `Arc` 引用锁存冻结时刻的 `views`；
    /// 仅当后续发生库写入使 `snap.views` 换代后，才按需物化 `frozen_keys`。
    frozen_views: Option<Arc<Vec<ViewEntry>>>,
    frozen_keys: Option<Arc<FrozenKeys>>,
    texts: HashMap<String, Arc<Text>>,
    synonyms: Option<Arc<Synonyms>>,
    synonyms_epoch: u64,
    accel: Option<Arc<Accel>>,
    /// 正在为该 `content_sig` 后台构建加速表。完成或被内容变更取代时清掉。
    accel_building_sig: Option<u64>,
    stats: IndexStats,
}

pub struct SearchIndex {
    inner: Arc<Mutex<Inner>>,
    accel_cv: Arc<Condvar>,
}

impl Default for SearchIndex {
    fn default() -> Self {
        Self {
            inner: Arc::new(Mutex::new(Inner::default())),
            accel_cv: Arc::new(Condvar::new()),
        }
    }
}

fn data_version(conn: &Connection) -> Result<i64, String> {
    conn.query_row("PRAGMA data_version", [], |r| r.get(0))
        .map_err(|e| e.to_string())
}

struct Row {
    id: i64,
    name: String,
    path: String,
    item_type: String,
    icon_path: Option<String>,
    alias: Option<String>,
    note: Option<String>,
    is_favorite: bool,
    is_missing: bool,
    hide_from_all: bool,
    created_at: String,
    last_used_at: Option<String>,
    fs_created_at: Option<i64>,
    fs_modified_at: Option<i64>,
}

/// 读取后的一行标签：(对象, 标签 id, 标签名)；每个对象内按 position、标签名排（与 get_items 一致）
type TagRows = HashMap<i64, Vec<(i64, String)>>;

fn read_rows(conn: &Connection) -> Result<(Vec<Row>, TagRows, HashMap<i64, Tag>), String> {
    let sql = format!(
        "SELECT id, name, path, type, alias, note, is_favorite, is_missing, hide_from_all, created_at, \
         last_used_at, fs_created_at, fs_modified_at, icon_path FROM items ORDER BY {ITEM_ORDER}"
    );
    let mut stmt = conn.prepare_cached(&sql).map_err(|e| e.to_string())?;
    let rows = stmt
        .query_map([], |r| {
            Ok(Row {
                id: r.get(0)?,
                name: r.get(1)?,
                path: r.get(2)?,
                item_type: r.get(3)?,
                alias: r.get(4)?,
                note: r.get(5)?,
                is_favorite: r.get::<_, i64>(6)? != 0,
                is_missing: r.get::<_, i64>(7)? != 0,
                hide_from_all: r.get::<_, i64>(8)? != 0,
                created_at: r.get(9)?,
                last_used_at: r.get(10)?,
                fs_created_at: r.get(11)?,
                fs_modified_at: r.get(12)?,
                icon_path: r.get(13)?,
            })
        })
        .map_err(|e| e.to_string())?
        .filter_map(Result::ok)
        .collect::<Vec<_>>();
    let mut stmt = conn
        .prepare_cached(
            "SELECT it.item_id, t.id, t.name FROM item_tags it JOIN tags t ON t.id = it.tag_id \
             ORDER BY it.item_id, it.position, t.name",
        )
        .map_err(|e| e.to_string())?;
    let mut tags: TagRows = HashMap::new();
    for (item, id, name) in stmt
        .query_map([], |r| {
            Ok((
                r.get::<_, i64>(0)?,
                r.get::<_, i64>(1)?,
                r.get::<_, String>(2)?,
            ))
        })
        .map_err(|e| e.to_string())?
        .flatten()
    {
        tags.entry(item).or_default().push((id, name));
    }
    let mut stmt = conn
        .prepare_cached("SELECT id, name, color, sort_order FROM tags")
        .map_err(|e| e.to_string())?;
    let tag_info = stmt
        .query_map([], |r| {
            Ok(Tag {
                id: r.get(0)?,
                name: r.get(1)?,
                color: r.get(2)?,
                sort_order: r.get(3)?,
            })
        })
        .map_err(|e| e.to_string())?
        .flatten()
        .map(|t| (t.id, t))
        .collect();
    Ok((rows, tags, tag_info))
}

fn text_bytes(t: &Text) -> usize {
    t.heap_bytes() + std::mem::size_of::<Text>()
}

impl Inner {
    fn publish_snapshot(&mut self) {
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
            path_lookup: Arc::clone(&prev.path_lookup),
            tag_info: Arc::clone(&prev.tag_info),
            pos: Arc::clone(&prev.pos),
            synonyms: Arc::clone(syn),
            accel: self.accel.as_ref().map(Arc::clone),
            stats: self.stats.clone(),
        }));
    }

    /// 解析当前请求应使用的冻结映射表：
    /// - `refreeze` 或首次初始化时仅做一次 `Arc::clone(&snap.views)`（零堆分配）；
    /// - 若当前 `snap.views` 与冻结时刻仍为同一份 `Arc`（期间无任何写入提交），直接返回 `None`，
    ///   由 `view::run_view` 直接读取条目自身的 `last_used_at`（结果 100% 等价且省去建表与查表）；
    /// - 仅当期间发生过写入提交使 `snap.views` 换代后，才按需物化一次 `FrozenKeys` 并缓存复用。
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

    fn rebuild(&mut self, conn: &Connection, version: i64) -> Result<(), String> {
        let started = Instant::now();
        // 同一读事务里取对象与标签，避免两次查询之间有提交导致对不上
        let tx = conn.unchecked_transaction().map_err(|e| e.to_string())?;
        let (rows, tags, tag_info) = read_rows(&tx)?;
        drop(tx);
        let mut old = std::mem::take(&mut self.texts);
        let mut texts: HashMap<String, Arc<Text>> =
            HashMap::with_capacity(old.len().max(rows.len()));
        let mut new_texts = 0usize;
        let mut text_of = |s: &str| -> Arc<Text> {
            if let Some(t) = texts.get(s) {
                return Arc::clone(t);
            }
            let t = old.remove(s).unwrap_or_else(|| {
                new_texts += 1;
                Arc::new(engine::build_text(s))
            });
            texts.insert(s.to_string(), Arc::clone(&t));
            t
        };
        let mut entries = Vec::with_capacity(rows.len());
        for row in &rows {
            let tag_texts = tags
                .get(&row.id)
                .map(|ts| ts.iter().map(|(_, n)| text_of(n)).collect())
                .unwrap_or_default();
            let src = EntrySource {
                id: row.id,
                name: &row.name,
                path: &row.path,
                alias: row.alias.as_deref(),
                note: row.note.as_deref(),
                is_favorite: row.is_favorite,
                is_missing: row.is_missing,
                item_type: &row.item_type,
            };
            entries.push(Entry::build(&src, tag_texts, &mut text_of));
        }
        let display = |row: &Row| -> String {
            match row.alias.as_deref().map(js_trim) {
                Some(a) if !a.is_empty() => a.to_string(),
                _ => row.name.clone(),
            }
        };
        let names: Vec<String> = rows.iter().map(display).collect();
        let reuse = !self.name_ranks.is_empty()
            && names.iter().all(|n| self.name_ranks.contains_key(n))
            && {
                let distinct: std::collections::HashSet<&str> =
                    names.iter().map(String::as_str).collect();
                distinct.len() == self.name_ranks.len()
            };
        if !reuse {
            self.name_ranks = collation::rank_names(names.iter().map(String::as_str));
        }
        let views: Vec<ViewEntry> = rows
            .iter()
            .zip(&names)
            .map(|(row, name)| ViewEntry {
                id: row.id,
                name_rank: self.name_ranks[name],
                item_type: row.item_type.clone(),
                is_favorite: row.is_favorite,
                is_missing: row.is_missing,
                hide_from_all: row.hide_from_all,
                last_used_at: row.last_used_at.clone(),
                created_at: row.created_at.clone(),
                fs_created_at: row.fs_created_at,
                fs_modified_at: row.fs_modified_at,
                parent_key: view::parent_key_of(&row.path),
                tag_ids: tags
                    .get(&row.id)
                    .map(|ts| ts.iter().map(|(id, _)| *id).collect())
                    .unwrap_or_default(),
            })
            .collect();
        let names_lower: Vec<Box<str>> = rows
            .iter()
            .map(|row| row.name.to_lowercase().into_boxed_str())
            .collect();
        let boxed = |o: &Option<String>| o.as_deref().map(Box::<str>::from);
        let records: Vec<Record> = rows
            .iter()
            .map(|row| Record {
                name: row.name.as_str().into(),
                path: row.path.as_str().into(),
                icon_path: boxed(&row.icon_path),
                note: boxed(&row.note),
                alias: boxed(&row.alias),
            })
            .collect();
        let pos: HashMap<i64, usize> = entries.iter().enumerate().map(|(i, e)| (e.id, i)).collect();
        let new_sig = accel::entries_content_signature(&entries);

        // 仅当可搜索内容实际改变时才失效加速表；启动程序/切换收藏/标记失效等纯元数据变更直接复用已有 `Arc<Accel>`！
        if self
            .accel
            .as_ref()
            .is_some_and(|a| a.content_signature() != new_sig)
        {
            self.accel = None;
        }
        if self.accel_building_sig.is_some_and(|sig| sig != new_sig) {
            self.accel_building_sig = None;
        }

        let path_lookup = Arc::new(PathLookup::build(&records));
        let entries = Arc::new(entries);
        let views = Arc::new(views);
        let names_lower = Arc::new(names_lower);
        let records = Arc::new(records);
        let tag_info = Arc::new(tag_info);
        let pos = Arc::new(pos);
        self.content_sig = new_sig;
        self.texts = texts;
        self.version = Some(version);

        let approx = self
            .texts
            .iter()
            .map(|(k, t)| k.capacity() + text_bytes(t))
            .sum::<usize>()
            + entries
                .iter()
                .map(|e| e.heap_bytes() + std::mem::size_of::<Entry>())
                .sum::<usize>()
            + views
                .iter()
                .map(|v| {
                    std::mem::size_of::<ViewEntry>()
                        + v.item_type.capacity()
                        + v.created_at.capacity()
                        + v.last_used_at.as_ref().map_or(0, String::capacity)
                        + v.parent_key.capacity()
                        + v.tag_ids.capacity() * 8
                })
                .sum::<usize>()
            + records
                .iter()
                .map(|r| r.heap_bytes() + std::mem::size_of::<Record>())
                .sum::<usize>()
            + names_lower
                .iter()
                .map(|n| n.len() + std::mem::size_of::<Box<str>>())
                .sum::<usize>()
            + self
                .name_ranks
                .keys()
                .map(|k| k.capacity() + 8)
                .sum::<usize>();
        self.stats = IndexStats {
            entries: entries.len(),
            builds: self.stats.builds + 1,
            last_build_ms: started.elapsed().as_secs_f64() * 1000.0,
            last_build_new_texts: new_texts,
            cached_texts: self.texts.len(),
            approx_bytes: approx,
        };

        let syn = self
            .synonyms
            .get_or_insert_with(|| Arc::new(Synonyms::default()));
        self.snapshot = Some(Arc::new(Snapshot {
            entries,
            views,
            names_lower,
            records,
            path_lookup,
            tag_info,
            pos,
            synonyms: Arc::clone(syn),
            accel: self.accel.as_ref().map(Arc::clone),
            stats: self.stats.clone(),
        }));
        Ok(())
    }

    fn ensure_fresh(
        &mut self,
        conn: &Connection,
        load_synonyms: &dyn Fn() -> Vec<Vec<String>>,
    ) -> Result<Arc<Snapshot>, String> {
        if self.synonyms.is_none() {
            self.synonyms = Some(Arc::new(Synonyms::from_groups(&load_synonyms())));
        }
        let v = data_version(conn)?;
        if self.version != Some(v) || self.snapshot.is_none() {
            self.rebuild(conn, v)?;
        }
        Ok(Arc::clone(
            self.snapshot.as_ref().expect("rebuild 已发布 snapshot"),
        ))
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
                item_type: v.item_type.clone(),
                icon_path: own(&r.icon_path),
                auto_icon_path: None,
                created_at: v.created_at.clone(),
                last_used_at: v.last_used_at.clone(),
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
            .and_then(|a| a.candidates_for_current_order(&query, &self.entries, &self.pos))
        {
            None => match &params.scope {
                None => engine::run(&query, self.entries.as_slice()),
                Some(ids) => engine::run(
                    &query,
                    ids.iter()
                        .filter_map(|id| self.pos.get(id).map(|&i| &self.entries[i])),
                ),
            },
            Some(cand) => match &params.scope {
                None => {
                    engine::run_candidates(&query, cand.iter().map(|&i| &self.entries[i as usize]))
                }
                Some(ids) => {
                    // `cand` 严格递增有序：使用紧凑位图实现 O(1) 范围过滤，免除每次分配 HashSet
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
                        ids.iter().filter_map(|id| {
                            let i = *self.pos.get(id)?;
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
    fn lock(&self) -> std::sync::MutexGuard<'_, Inner> {
        self.inner.lock().unwrap_or_else(|p| p.into_inner())
    }

    /// 当用户编辑了磁盘上的 `synonyms.json`（`epoch` 推进）时，热更新内存同义词并同步到只读快照。
    pub fn sync_synonyms_epoch(&self, epoch: u64, groups: &[Vec<String>]) {
        let mut inner = self.lock();
        if inner.synonyms_epoch == epoch && inner.synonyms.is_some() {
            return;
        }
        inner.synonyms = Some(Arc::new(Synonyms::from_groups(groups)));
        inner.synonyms_epoch = epoch;
        inner.publish_snapshot();
    }

    /// 若加速表尚未在建/未建好，取出一份 entries 快照供后台构建。调用方必须先放下锁再 [`Self::spawn_accel`]。
    fn take_accel_job(inner: &mut Inner) -> Option<(Arc<Vec<Entry>>, u64)> {
        inner.version?;
        let sig = inner.content_sig;
        if inner.accel.is_some() || inner.accel_building_sig == Some(sig) {
            return None;
        }
        let entries = Arc::clone(&inner.snapshot.as_ref()?.entries);
        inner.accel_building_sig = Some(sig);
        Some((entries, sig))
    }

    fn spawn_accel(&self, entries: Arc<Vec<Entry>>, sig: u64) {
        let inner = Arc::clone(&self.inner);
        let cv = Arc::clone(&self.accel_cv);
        let spawned = std::thread::Builder::new()
            .name("tl-search-accel".into())
            .spawn(move || {
                demote_accel_thread();
                let accel = Arc::new(Accel::build(&entries));
                let mut g = inner.lock().unwrap_or_else(|p| p.into_inner());
                if g.accel_building_sig == Some(sig) {
                    g.accel_building_sig = None;
                }
                // 只要当前可搜索内容签名一致（即便期间发生过启动热度/收藏等元数据写提交），即可直接挂载加速表！
                if g.content_sig == accel.content_signature() {
                    g.accel = Some(accel);
                    g.publish_snapshot();
                }
                cv.notify_all();
            });
        if spawned.is_err() {
            let mut g = self.lock();
            if g.accel_building_sig == Some(sig) {
                g.accel_building_sig = None;
            }
            self.accel_cv.notify_all();
        }
    }

    fn wait_accel(&self) {
        let mut g = self.lock();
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
        let job = {
            let mut inner = self.lock();
            let _ = inner.ensure_fresh(conn, load_synonyms)?;
            Self::take_accel_job(&mut inner)
        };
        if let Some((entries, sig)) = job {
            self.spawn_accel(entries, sig);
        }
        self.wait_accel();
        Ok(())
    }

    /// 已建过索引时按需重建（data_sync 检测到写入后调用）；从没建过则什么都不做。
    pub fn refresh_if_built(&self, conn: &Connection) -> Result<(), String> {
        let mut inner = self.lock();
        if inner.version.is_none() {
            return Ok(());
        }
        let v = data_version(conn)?;
        if inner.version != Some(v) {
            inner.rebuild(conn, v)?;
        }
        Ok(())
    }

    /// 按查询返回全部命中 ID（已排序、已应用类型与丢失筛选）。锁外并发执行打分。
    pub fn search(
        &self,
        conn: &Connection,
        params: &SearchParams,
        load_synonyms: &dyn Fn() -> Vec<Vec<String>>,
    ) -> Result<Vec<i64>, String> {
        let (snap, job) = {
            let mut inner = self.lock();
            let snap = inner.ensure_fresh(conn, load_synonyms)?;
            let job = if js_trim(&params.query).is_empty() {
                None
            } else {
                Self::take_accel_job(&mut inner)
            };
            (snap, job)
        };
        if let Some((entries, sig)) = job {
            self.spawn_accel(entries, sig);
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

    /// 与 [`Self::view`] 相同，并在无锁快照上直接完成筛选排序与首页对象组装。
    pub fn view_with_first_page(
        &self,
        conn: &Connection,
        req: &ViewRequest,
        load_synonyms: &dyn Fn() -> Vec<Vec<String>>,
        first_page: usize,
    ) -> Result<ViewResponse, String> {
        let has_search = !js_trim(&req.query).is_empty();
        let (snap, frozen, job) = {
            let mut inner = self.lock();
            let snap = inner.ensure_fresh(conn, load_synonyms)?;
            let frozen = inner.resolve_frozen(&snap, req.refreeze);
            let job = if has_search {
                Self::take_accel_job(&mut inner)
            } else {
                None
            };
            (snap, frozen, job)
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
                .filter_map(|id| snap.pos.get(id).copied().map(|i| snap.item_at(i)))
                .collect()
        };
        Ok(ViewResponse {
            ids,
            browse_dir,
            library_total: snap.views.len(),
            items,
        })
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
        let has_search = !js_trim(&req.query).is_empty();
        let (snap, frozen, job) = {
            let mut inner = self.lock();
            let snap = inner.ensure_fresh(conn, load_synonyms)?;
            let frozen = inner.resolve_frozen(&snap, false);
            let job = if has_search {
                Self::take_accel_job(&mut inner)
            } else {
                None
            };
            (snap, frozen, job)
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

        let mut substring = None;
        for id in ids {
            let Some(&i) = snap.pos.get(&id) else {
                continue;
            };
            let name = &snap.names_lower[i];
            if name.starts_with(text) {
                return Ok(Some(id));
            }
            if substring.is_none() && name.contains(text) {
                substring = Some(id);
            }
        }
        Ok(substring)
    }

    /// 侧栏与状态栏的计数（在无锁快照上以密集平坦数组统计，不阻塞并发搜索与取页）。
    pub fn library_stats(
        &self,
        conn: &Connection,
        tag_groups: &[(i64, Vec<i64>)],
        load_synonyms: &dyn Fn() -> Vec<Vec<String>>,
    ) -> Result<LibraryStats, String> {
        let snap = {
            let mut inner = self.lock();
            inner.ensure_fresh(conn, load_synonyms)?
        };
        let c = view::compute_library_stats(&snap.views, tag_groups);
        Ok(LibraryStats {
            total: c.total,
            favorites: c.favorites,
            recent: c.recent,
            untagged: c.untagged,
            missing_ids: c.missing_ids,
            tag_counts: c.tag_counts,
        })
    }

    /// 双击/回车打开文件夹或隐藏对象时的逐级浏览落点判定：直接在无锁内存快照上零分配扫描，免除全表 SQL 查询。
    pub fn browse_target(
        &self,
        conn: &Connection,
        id: i64,
        load_synonyms: &dyn Fn() -> Vec<Vec<String>>,
    ) -> Result<Option<BrowseTarget>, String> {
        let snap = {
            let mut inner = self.lock();
            inner.ensure_fresh(conn, load_synonyms)?
        };
        let Some(&idx) = snap.pos.get(&id) else {
            return Ok(None);
        };
        let v = &snap.views[idx];
        if v.is_missing {
            return Ok(None);
        }
        let is_folder = v.item_type == "folder";
        if !is_folder && !v.hide_from_all {
            return Ok(None);
        }
        let item_ref = PathRef {
            id: v.id,
            path: &snap.records[idx].path,
            is_folder,
            hide_from_all: v.hide_from_all,
        };
        let views = &snap.views;
        let records = &snap.records;
        Ok(browse::browse_target_ref(item_ref, false, || {
            views.iter().zip(records.iter()).map(|(ve, rec)| PathRef {
                id: ve.id,
                path: &rec.path,
                is_folder: ve.item_type == "folder",
                hide_from_all: ve.hide_from_all,
            })
        }))
    }

    /// 主窗取页：按请求顺序在无锁快照上返回对象（已不存在的略去）。
    pub fn items_page(
        &self,
        conn: &Connection,
        ids: &[i64],
        load_synonyms: &dyn Fn() -> Vec<Vec<String>>,
    ) -> Result<Vec<ItemWithTags>, String> {
        let snap = {
            let mut inner = self.lock();
            inner.ensure_fresh(conn, load_synonyms)?
        };
        Ok(ids
            .iter()
            .filter_map(|id| snap.pos.get(id).map(|&i| snap.item_at(i)))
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
        let (snap, job) = {
            let mut inner = self.lock();
            let snap = inner.ensure_fresh(conn, load_synonyms)?;
            let job = if js_trim(&params.query).is_empty() {
                None
            } else {
                Self::take_accel_job(&mut inner)
            };
            (snap, job)
        };
        if let Some((entries, sig)) = job {
            self.spawn_accel(entries, sig);
        }

        let t0 = Instant::now();
        let ids = snap.search_unlocked(params);
        let search_ms = t0.elapsed().as_secs_f64() * 1000.0;
        let total = ids.len();
        let t1 = Instant::now();
        let items: Vec<ItemWithTags> = ids
            .iter()
            .take(limit)
            .filter_map(|id| snap.pos.get(id).copied().map(|i| snap.item_at(i)))
            .collect();
        let assemble_ms = t1.elapsed().as_secs_f64() * 1000.0;

        Ok(SearchPage {
            total,
            indexed: snap.stats.entries,
            items,
            search_ms,
            assemble_ms,
        })
    }

    /// 核对预览或打开的目标路径是否属于库内已登记对象（等于某对象路径，或落在某已登记文件夹对象之下）。
    /// 直接在无锁内存快照上做零分配字节比对与 O(1) 分隔符剪枝，免除 50,000 行全表 SQL 扫描与写库锁竞争。
    pub fn registered_preview_owner(
        &self,
        conn: &Connection,
        path: &str,
        load_synonyms: &dyn Fn() -> Vec<Vec<String>>,
    ) -> Result<Option<String>, String> {
        if crate::commands::object_preview_commands::has_relative_segment(path) {
            return Ok(None);
        }
        let snap = {
            let mut inner = self.lock();
            inner.ensure_fresh(conn, load_synonyms)?
        };
        let trimmed = path.trim().trim_end_matches(['\\', '/']).as_bytes();
        if trimmed.is_empty() {
            return Ok(None);
        }
        let lookup = &snap.path_lookup;
        let records = &snap.records;
        let views = &snap.views;

        // 1) O(1) 精确对象路径命中
        let full_hash = hash_norm_path_bytes(trimmed);
        if let Some(idx) = lookup.find_matching(full_hash, |i| {
            crate::commands::object_preview_commands::paths_equal(&records[i].path, path)
        }) {
            return Ok(Some(records[idx].path.to_string()));
        }

        // 2) O(路径深度) 由浅入深检查所有祖先目录前缀是否命中已登记文件夹对象
        for pos in 1..trimmed.len() {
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
            if let Some(idx) = lookup.find_matching(p_hash, |i| {
                views[i].item_type == "folder"
                    && crate::commands::object_preview_commands::is_under_dir(&records[i].path, path)
            }) {
                return Ok(Some(records[idx].path.to_string()));
            }
        }
        Ok(None)
    }

    pub fn stats(&self) -> IndexStats {
        self.lock().stats.clone()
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
