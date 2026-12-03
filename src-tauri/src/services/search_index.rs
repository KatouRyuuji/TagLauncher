//! 内存搜索索引（主窗与快速搜索窗共用）。
//!
//! - 条目按 `get_items` 的默认排序（收藏 → 最近使用 → 名称）保存，与对象表一一对应；
//! - 新鲜度：每次查询前比对只读连接的 `PRAGMA data_version`（任何连接提交后都会变：
//!   本应用写入、tl CLI 等外部写入都覆盖），变了就重建；data_sync 检测到变化时也会在
//!   后台先重建（[`SearchIndex::refresh_if_built`]），让下一次按键不承担重建耗时；
//! - 重建是「重读行 + 复用派生字段」：名称/别名/标签名的拼音等字段按原文缓存，
//!   只有新出现或改过的文本才重新分词，所以改一个对象只为那一个对象付拼音代价；
//! - 同义词首次建索引时读取一次（与旧前端一样随应用启动生效）；
//! - 候选加速表（[`crate::search::accel::Accel`]）不在主窗浏览 / 取页 / 计数 / 后台刷新路径上构建，
//!   以免与启动阶段的多次重建和首屏渲染抢 CPU。搜索命令会在需要时后台构建；`search_warm`
//!   （首屏采样完成后再调用）会等到加速表建完，以免第一次按键承担构建耗时。加速未就绪时
//!   搜索退回线性扫描（结果等价）。

use std::collections::HashMap;
use std::sync::{Arc, Condvar, Mutex};
use std::time::Instant;

use rusqlite::Connection;
use serde::Serialize;

use crate::models::{Item, ItemWithTags, Tag};
use crate::search::accel::Accel;
use crate::search::engine::{self, js_trim, Entry, EntrySource, Mode, Synonyms, Text};
use crate::services::item_service::ITEM_ORDER;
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

#[derive(Default)]
struct Inner {
    version: Option<i64>,
    entries: Arc<Vec<Entry>>,
    /// 与 entries 一一对应的视图字段（主窗浏览的筛选与排序）
    views: Vec<ViewEntry>,
    /// 与 entries 一一对应的小写对象名（主窗 typeahead 用，与 TS `name.toLowerCase()` 同口径）
    names_lower: Vec<Box<str>>,
    /// 与 entries 一一对应的对象其余列：主窗取页直接从内存组装（不走 SQL、不争写连接）
    records: Vec<Record>,
    /// 标签 id → 标签（取页时按对象的标签 id 组装）
    tag_info: HashMap<i64, Tag>,
    pos: HashMap<i64, usize>,
    /// 显示名 → 排序名次；显示名集合不变时（只改了最近使用/收藏等）复用，不重排
    name_ranks: HashMap<String, u32>,
    /// 会话内冻结的最近使用时间（smart 排序用；前端在显式重排点要求重拍）
    frozen: Option<FrozenKeys>,
    texts: HashMap<String, Arc<Text>>,
    synonyms: Option<Synonyms>,
    accel: Option<Accel>,
    /// 正在为该 `data_version` 后台构建加速表。完成或被更新的重建取代时清掉。
    accel_building_for: Option<i64>,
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
    let mut stmt = conn.prepare(&sql).map_err(|e| e.to_string())?;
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
        .prepare(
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
        .prepare("SELECT id, name, color, sort_order FROM tags")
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
        self.views = rows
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
        self.names_lower = rows
            .iter()
            .map(|row| row.name.to_lowercase().into_boxed_str())
            .collect();
        let boxed = |o: &Option<String>| o.as_deref().map(Box::<str>::from);
        self.records = rows
            .iter()
            .map(|row| Record {
                name: row.name.as_str().into(),
                path: row.path.as_str().into(),
                icon_path: boxed(&row.icon_path),
                note: boxed(&row.note),
                alias: boxed(&row.alias),
            })
            .collect();
        self.tag_info = tag_info;
        self.pos = entries.iter().enumerate().map(|(i, e)| (e.id, i)).collect();
        self.entries = Arc::new(entries);
        // 加速表改到后台建：浏览/取页立刻可用，不把 Accel::build 算进首屏等待。
        self.accel = None;
        self.accel_building_for = None;
        self.texts = texts;
        self.version = Some(version);
        let approx = self
            .texts
            .iter()
            .map(|(k, t)| k.capacity() + text_bytes(t))
            .sum::<usize>()
            + self
                .entries
                .iter()
                .map(|e| e.heap_bytes() + std::mem::size_of::<Entry>())
                .sum::<usize>()
            + self
                .views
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
            + self
                .records
                .iter()
                .map(|r| r.heap_bytes() + std::mem::size_of::<Record>())
                .sum::<usize>()
            + self
                .names_lower
                .iter()
                .map(|n| n.len() + std::mem::size_of::<Box<str>>())
                .sum::<usize>()
            + self
                .name_ranks
                .keys()
                .map(|k| k.capacity() + 8)
                .sum::<usize>();
        self.stats = IndexStats {
            entries: self.entries.len(),
            builds: self.stats.builds + 1,
            last_build_ms: started.elapsed().as_secs_f64() * 1000.0,
            last_build_new_texts: new_texts,
            cached_texts: self.texts.len(),
            approx_bytes: approx,
        };
        Ok(())
    }

    fn ensure_fresh(
        &mut self,
        conn: &Connection,
        load_synonyms: &dyn Fn() -> Vec<Vec<String>>,
    ) -> Result<(), String> {
        if self.synonyms.is_none() {
            self.synonyms = Some(Synonyms::from_groups(&load_synonyms()));
        }
        let v = data_version(conn)?;
        if self.version != Some(v) {
            self.rebuild(conn, v)?;
        }
        Ok(())
    }
}

impl Inner {
    /// 第 i 条对象的完整数据（与 get_items_by_ids 同形；include_visuals=false 口径）
    fn item_at(&self, i: usize) -> ItemWithTags {
        let v = &self.views[i];
        let r = &self.records[i];
        let own = |o: &Option<Box<str>>| o.as_deref().map(str::to_string);
        ItemWithTags {
            item: Item {
                id: v.id,
                name: r.name.to_string(),
                path: r.path.to_string(),
                item_type: v.item_type.clone(),
                icon_path: own(&r.icon_path),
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

    fn search_locked(&self, params: &SearchParams) -> Vec<i64> {
        let syn = self.synonyms.as_ref().expect("ensure_fresh 已加载同义词");
        let query = engine::compile(&params.query, Mode::parse(&params.mode), syn);
        let hits = match self
            .accel
            .as_ref()
            .and_then(|a| a.candidates(&query, self.entries.len()))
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
                    let set: std::collections::HashSet<u32> = cand.into_iter().collect();
                    engine::run_candidates(
                        &query,
                        ids.iter().filter_map(|id| {
                            let i = *self.pos.get(id)?;
                            set.contains(&(i as u32)).then_some(&self.entries[i])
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
    // 加速表构建很吃 CPU；降到低于普通优先级，避免和首屏渲染、滚动、重建抢核。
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

    /// 若加速表尚未在建/未建好，取出一份 entries 快照供后台构建。调用方必须先放下锁再 [`Self::spawn_accel`]。
    fn take_accel_job(inner: &mut Inner) -> Option<(Arc<Vec<Entry>>, i64)> {
        let version = inner.version?;
        if inner.accel.is_some() || inner.accel_building_for == Some(version) {
            return None;
        }
        inner.accel_building_for = Some(version);
        Some((Arc::clone(&inner.entries), version))
    }

    fn spawn_accel(&self, entries: Arc<Vec<Entry>>, version: i64) {
        let inner = Arc::clone(&self.inner);
        let cv = Arc::clone(&self.accel_cv);
        let spawned = std::thread::Builder::new()
            .name("tl-search-accel".into())
            .spawn(move || {
                demote_accel_thread();
                let accel = Accel::build(&entries);
                let mut g = inner.lock().unwrap_or_else(|p| p.into_inner());
                if g.accel_building_for == Some(version) {
                    g.accel_building_for = None;
                    if g.version == Some(version) {
                        g.accel = Some(accel);
                    }
                }
                cv.notify_all();
            });
        if spawned.is_err() {
            let mut g = self.lock();
            if g.accel_building_for == Some(version) {
                g.accel_building_for = None;
            }
            self.accel_cv.notify_all();
        }
    }

    fn wait_accel(&self) {
        let mut g = self.lock();
        while g.accel.is_none() && g.accel_building_for.is_some() {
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
            inner.ensure_fresh(conn, load_synonyms)?;
            Self::take_accel_job(&mut inner)
        };
        if let Some((entries, version)) = job {
            self.spawn_accel(entries, version);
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

    /// 按查询返回全部命中 ID（已排序、已应用类型与丢失筛选）。
    pub fn search(
        &self,
        conn: &Connection,
        params: &SearchParams,
        load_synonyms: &dyn Fn() -> Vec<Vec<String>>,
    ) -> Result<Vec<i64>, String> {
        let (ids, job) = {
            let mut inner = self.lock();
            inner.ensure_fresh(conn, load_synonyms)?;
            let ids = inner.search_locked(params);
            // 空查询是全量默认列表，加速表用不上；写入后重建会丢掉加速表，
            // 若这里再为默认列表重建，会把大表内存算进钉住视图等常驻增量。
            let job = if js_trim(&params.query).is_empty() {
                None
            } else {
                Self::take_accel_job(&mut inner)
            };
            (ids, job)
        };
        if let Some((entries, version)) = job {
            self.spawn_accel(entries, version);
        }
        Ok(ids)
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

    /// 与 [`Self::view`] 相同，并在同一把锁里组装首页对象，避免 `view` 与取页之间被
    /// `library_stats` 等长任务插队。`first_page == 0` 时不组装（typeahead 只用 ID）。
    pub fn view_with_first_page(
        &self,
        conn: &Connection,
        req: &ViewRequest,
        load_synonyms: &dyn Fn() -> Vec<Vec<String>>,
        first_page: usize,
    ) -> Result<ViewResponse, String> {
        let mut inner = self.lock();
        inner.ensure_fresh(conn, load_synonyms)?;
        if req.refreeze || inner.frozen.is_none() {
            let snapshot = inner
                .views
                .iter()
                .map(|v| (v.id, v.last_used_at.clone()))
                .collect();
            inner.frozen = Some(snapshot);
        }
        let mut params = req.params.clone();
        params.has_search = !js_trim(&req.query).is_empty();
        let out = view::run_view(&inner.views, &params, inner.frozen.as_ref());
        let browse_dir = out.browse_dir;
        let ids = match out.plan {
            ViewPlan::Browse(ids) => ids,
            ViewPlan::Search(scope) => inner.search_locked(&SearchParams {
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
                .filter_map(|id| inner.pos.get(id).copied().map(|i| inner.item_at(i)))
                .collect()
        };
        Ok(ViewResponse {
            ids,
            browse_dir,
            library_total: inner.views.len(),
            items,
        })
    }

    /// 主窗 typeahead：在当前视图（同一组视图参数，不重拍冻结键）里找名称匹配项。
    /// 首个前缀命中优先，否则首个子串命中（与迁移前 useWorkspaceHotkeys 的单趟扫描一致）。
    pub fn typeahead(
        &self,
        conn: &Connection,
        req: &ViewRequest,
        text: &str,
        load_synonyms: &dyn Fn() -> Vec<Vec<String>>,
    ) -> Result<Option<i64>, String> {
        let mut req = req.clone();
        req.refreeze = false;
        let ids = self.view(conn, &req, load_synonyms)?.ids;
        let inner = self.lock();
        let mut substring = None;
        for id in ids {
            let Some(&i) = inner.pos.get(&id) else {
                continue;
            };
            let name = &inner.names_lower[i];
            if name.starts_with(text) {
                return Ok(Some(id));
            }
            if substring.is_none() && name.contains(text) {
                substring = Some(id);
            }
        }
        Ok(substring)
    }

    /// 侧栏与状态栏的计数（不把全量对象交给前端）。
    /// `tag_groups`：(标签, 计入它的标签集合 = 自身 ∪ 后代)；对象拥有集合内任一标签即计一次。
    pub fn library_stats(
        &self,
        conn: &Connection,
        tag_groups: &[(i64, Vec<i64>)],
        load_synonyms: &dyn Fn() -> Vec<Vec<String>>,
    ) -> Result<LibraryStats, String> {
        let mut inner = self.lock();
        inner.ensure_fresh(conn, load_synonyms)?;
        let mut owners: HashMap<i64, Vec<i64>> = HashMap::new();
        for (tag, members) in tag_groups {
            for m in members {
                owners.entry(*m).or_default().push(*tag);
            }
        }
        let mut tag_counts: HashMap<i64, usize> = HashMap::new();
        let mut stats = LibraryStats::default();
        let mut credited: Vec<i64> = Vec::new();
        for v in &inner.views {
            stats.total += 1;
            stats.favorites += usize::from(v.is_favorite);
            stats.recent += usize::from(v.last_used_at.as_deref().is_some_and(|s| !s.is_empty()));
            stats.untagged += usize::from(v.tag_ids.is_empty());
            if v.is_missing {
                stats.missing_ids.push(v.id);
            }
            credited.clear();
            for t in &v.tag_ids {
                match owners.get(t) {
                    Some(os) => credited.extend(os),
                    None => credited.push(*t),
                }
            }
            credited.sort_unstable();
            credited.dedup();
            for t in &credited {
                *tag_counts.entry(*t).or_default() += 1;
            }
        }
        stats.tag_counts = tag_counts.into_iter().collect();
        stats.tag_counts.sort_unstable();
        Ok(stats)
    }

    /// 主窗取页：按请求顺序返回对象（已不存在的略去），数据来自内存索引。
    /// 与 SQL 取同一份已提交数据（data_version 变了先重建），且不经写连接，不被后台写入阻塞。
    pub fn items_page(
        &self,
        conn: &Connection,
        ids: &[i64],
        load_synonyms: &dyn Fn() -> Vec<Vec<String>>,
    ) -> Result<Vec<ItemWithTags>, String> {
        let mut inner = self.lock();
        inner.ensure_fresh(conn, load_synonyms)?;
        Ok(ids
            .iter()
            .filter_map(|id| inner.pos.get(id).map(|&i| inner.item_at(i)))
            .collect())
    }

    /// 快速窗一次持锁完成：搜索 + 按命中顺序组装前 `limit` 条对象。
    /// 数据来自内存索引（与 [`Self::items_page`] 同形、同序），不走每次按键的 SQLite 往返和标签 JOIN。
    pub fn search_page(
        &self,
        conn: &Connection,
        params: &SearchParams,
        limit: usize,
        load_synonyms: &dyn Fn() -> Vec<Vec<String>>,
    ) -> Result<SearchPage, String> {
        let (page, job) = {
            let mut inner = self.lock();
            inner.ensure_fresh(conn, load_synonyms)?;
            let t0 = Instant::now();
            let ids = inner.search_locked(params);
            let search_ms = t0.elapsed().as_secs_f64() * 1000.0;
            let total = ids.len();
            let t1 = Instant::now();
            let items: Vec<ItemWithTags> = ids
                .iter()
                .take(limit)
                .filter_map(|id| inner.pos.get(id).copied().map(|i| inner.item_at(i)))
                .collect();
            let assemble_ms = t1.elapsed().as_secs_f64() * 1000.0;
            let page = SearchPage {
                total,
                indexed: inner.stats.entries,
                items,
                search_ms,
                assemble_ms,
            };
            let job = if js_trim(&params.query).is_empty() {
                None
            } else {
                Self::take_accel_job(&mut inner)
            };
            (page, job)
        };
        if let Some((entries, version)) = job {
            self.spawn_accel(entries, version);
        }
        Ok(page)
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
