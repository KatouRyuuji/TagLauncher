use crate::db::Database;
use crate::models::ItemWithTags;
use crate::services::{icon_service, item_service, search_service};
use tauri::{AppHandle, State};

// fill_visuals 在图标未缓存时会跑原生 Shell / 文件 IO，同步命令会在主线程执行而冻结 UI，
// 与 get_items 一致用 (async) 放到工作线程。函数体全同步（无 await），无跨 await 持锁。
#[tauri::command(async)]
pub fn search_items(
    app: AppHandle,
    db: State<Database>,
    query: String,
    tag_ids: Vec<i64>,
    include_descendants: Option<bool>,
) -> Result<Vec<ItemWithTags>, String> {
    let mut items = {
        let ro = db.query_conn()?;
        search_service::search_items_filtered(
            ro.conn(),
            &query,
            &tag_ids,
            include_descendants.unwrap_or(true),
        )?
    };
    item_service::fill_visuals(&app, &mut items);
    crate::services::asset_scope::allow_items(&app, &items);
    Ok(items)
}

// ---------------------------------------------------------------- 内存索引搜索（主窗 + 快速窗）

use crate::services::search_index::{IndexStats, SearchIndex, SearchParams};
use crate::services::synonym_service;
use serde::Serialize;
use std::time::Instant;

fn sync_and_loader<'a>(app: &'a AppHandle, index: &SearchIndex) -> impl Fn() -> Vec<Vec<String>> + 'a {
    if let Ok((epoch, groups)) = synonym_service::read_synonyms_cached(app) {
        index.sync_synonyms_epoch(epoch, &groups);
    }
    move || {
        synonym_service::read_synonyms(app).unwrap_or_else(|e| {
            log::warn!("读取同义词失败，本次按无同义词搜索：{e}");
            Vec::new()
        })
    }
}

/// 快速窗列表首帧所需的字段（含自定义图标与已缓存自动图标直出路径，省去逐项 IPC 往返）。
#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct QuickHit {
    pub id: i64,
    pub name: String,
    pub path: String,
    #[serde(rename = "type")]
    pub item_type: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub icon_path: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub auto_icon_path: Option<String>,
    pub is_favorite: bool,
    pub is_missing: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub alias: Option<String>,
    pub tags: Vec<QuickHitTag>,
}

#[derive(Debug, Serialize)]
pub struct QuickHitTag {
    pub id: i64,
    pub name: String,
    pub color: String,
}

impl From<ItemWithTags> for QuickHit {
    fn from(row: ItemWithTags) -> Self {
        Self {
            id: row.item.id,
            name: row.item.name,
            path: row.item.path,
            item_type: row.item.item_type,
            icon_path: row.item.icon_path.filter(|p| !p.trim().is_empty()),
            auto_icon_path: row.item.auto_icon_path.filter(|p| !p.trim().is_empty()),
            is_favorite: row.item.is_favorite,
            is_missing: row.item.is_missing,
            alias: row.item.alias.filter(|a| !a.is_empty()),
            tags: row
                .tags
                .into_iter()
                .map(|t| QuickHitTag {
                    id: t.id,
                    name: t.name,
                    color: t.color,
                })
                .collect(),
        }
    }
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct QuickSearchResult {
    /// 命中总数（items 只含前 limit 条）
    pub total: usize,
    /// 索引里的对象总数（输入框占位提示用）
    pub indexed: usize,
    pub items: Vec<QuickHit>,
    /// 后端本命令耗时（毫秒）：开连接 + 搜索 + 从内存组装对象。始终采集，不作行为开关。
    pub rust_ms: f64,
    /// `search_unlocked`（打分与排序）耗时。
    pub rust_search_ms: f64,
    /// 从前 `limit` 条命中组装对象的耗时。
    pub rust_assemble_ms: f64,
}

/// 快速窗搜索：只返回前 `limit`（默认 50）条对象。空查询 = 默认排序（收藏 → 最近使用 → 名称）的前若干项。
/// 结果从无锁内存索引快照组装并直出已缓存图标，不再每次按键走 SQLite 或逐项发图标 IPC。
#[tauri::command(async)]
pub fn quick_search(
    app: AppHandle,
    db: State<Database>,
    index: State<SearchIndex>,
    query: String,
    mode: Option<String>,
    hide_missing: Option<bool>,
    limit: Option<usize>,
) -> Result<QuickSearchResult, String> {
    crate::quick::suspend_glass_for_query(&app);
    let _resume = crate::quick::ResumeGlassAfterQuery(&app);
    let t0 = Instant::now();
    let params = SearchParams {
        query,
        mode: mode.unwrap_or_default(),
        scope: None,
        type_filter: String::new(),
        hide_missing: hide_missing.unwrap_or(false),
    };
    let loader = sync_and_loader(&app, &index);
    let mut page = {
        let ro = db.read_conn()?;
        index.search_page(ro.conn(), &params, limit.unwrap_or(50), &loader)?
    };
    if !page.items.is_empty() {
        icon_service::fill_cached_auto_visuals_fast(&app, &mut page.items);
        crate::services::asset_scope::allow_items_for_cards(&app, &page.items);
    }
    Ok(QuickSearchResult {
        total: page.total,
        indexed: page.indexed,
        items: page.items.into_iter().map(QuickHit::from).collect(),
        rust_ms: t0.elapsed().as_secs_f64() * 1000.0,
        rust_search_ms: page.search_ms,
        rust_assemble_ms: page.assemble_ms,
    })
}

/// 预建索引（主窗首屏加载后、快速窗预创建时调用），让第一次搜索不承担建索引耗时。
#[tauri::command(async)]
pub fn search_warm(
    app: AppHandle,
    db: State<Database>,
    index: State<SearchIndex>,
) -> Result<IndexStats, String> {
    let loader = sync_and_loader(&app, &index);
    let ro = db.read_conn()?;
    index.warm(ro.conn(), &loader)?;
    Ok(index.stats())
}

/// 索引统计（条目数、重建次数与耗时、估算内存），供诊断与 E2E。
#[tauri::command]
pub fn search_index_stats(index: State<SearchIndex>) -> IndexStats {
    index.stats()
}

// ---------------------------------------------------------------- 主窗视图（分页：只传 ID，数据按页取）

use crate::services::cabinet_service;
use crate::services::search_index::{LibraryStats, ViewRequest, ViewResponse};
use crate::view::{Scope, ViewParams};
use serde::Deserialize;

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ViewQueryArgs {
    /// "all" | "favorites" | "recent" | "cabinet"
    pub scope: String,
    pub cabinet_id: Option<i64>,
    /// 父柜视图「仅本柜」；默认 false = 本柜 ∪ 全部子孙柜（F16）
    #[serde(default)]
    pub cabinet_only_self: bool,
    #[serde(default)]
    pub selected_groups: Vec<Vec<i64>>,
    #[serde(default)]
    pub excluded_groups: Vec<Vec<i64>>,
    #[serde(default)]
    pub type_filter: String,
    #[serde(default)]
    pub hide_missing: bool,
    #[serde(default)]
    pub sort_mode: String,
    #[serde(default)]
    pub show_nested_contents: bool,
    pub library_browse_root: Option<String>,
    pub library_browse_dir: Option<String>,
    pub cabinet_dir: Option<String>,
    #[serde(default)]
    pub cabinet_flat: bool,
    #[serde(default)]
    pub query: String,
    #[serde(default)]
    pub mode: String,
    /// 显式重排点（全量刷新 / 排序或视图域切换）：重拍 smart 排序的冻结键
    #[serde(default)]
    pub refreeze: bool,
}

const VIEW_FIRST_PAGE: usize = 50;

#[tauri::command(async)]
pub fn view_query(
    app: AppHandle,
    db: State<Database>,
    index: State<SearchIndex>,
    args: ViewQueryArgs,
) -> Result<ViewResponse, String> {
    let loader = sync_and_loader(&app, &index);
    let req = {
        let qc = db.query_conn()?;
        view_request(qc.conn(), args)?
    };
    let mut resp = {
        let ro = db.read_conn()?;
        index.view_with_first_page(ro.conn(), &req, &loader, VIEW_FIRST_PAGE)?
    };
    if !resp.items.is_empty() {
        icon_service::fill_cached_auto_visuals_fast(&app, &mut resp.items);
        crate::services::asset_scope::allow_items_for_cards(&app, &resp.items);
    }
    Ok(resp)
}

/// 主窗 typeahead：在与 `view_query` 同参数的视图里找名称（小写）前缀/子串命中的首项。
#[tauri::command(async)]
pub fn view_typeahead(
    app: AppHandle,
    db: State<Database>,
    index: State<SearchIndex>,
    args: ViewQueryArgs,
    text: String,
) -> Result<Option<i64>, String> {
    let loader = sync_and_loader(&app, &index);
    let req = {
        let qc = db.query_conn()?;
        view_request(qc.conn(), args)?
    };
    let ro = db.read_conn()?;
    index.typeahead(ro.conn(), &req, &text, &loader)
}

fn view_request(conn: &rusqlite::Connection, args: ViewQueryArgs) -> Result<ViewRequest, String> {
    let scope = match args.scope.as_str() {
        "favorites" => Scope::Favorites,
        "recent" => Scope::Recent,
        "cabinet" => {
            let id = args.cabinet_id.ok_or("cabinet 视图缺少 cabinetId")?;
            let (members, linked_folder) =
                cabinet_service::cabinet_member_ids(conn, id, !args.cabinet_only_self)?;
            Scope::Cabinet {
                members,
                linked_folder,
            }
        }
        _ => Scope::All,
    };
    Ok(ViewRequest {
        params: ViewParams {
            scope,
            selected_groups: args.selected_groups,
            excluded_groups: args.excluded_groups,
            type_filter: if args.type_filter.is_empty() {
                "all".into()
            } else {
                args.type_filter
            },
            hide_missing: args.hide_missing,
            sort_mode: args.sort_mode,
            show_nested_contents: args.show_nested_contents,
            library_browse_root: args.library_browse_root,
            library_browse_dir: args.library_browse_dir,
            cabinet_dir: args.cabinet_dir,
            cabinet_flat: args.cabinet_flat,
            has_search: false,
        },
        query: args.query,
        mode: args.mode,
        refreeze: args.refreeze,
    })
}

#[tauri::command(async)]
pub fn library_stats(
    app: AppHandle,
    db: State<Database>,
    index: State<SearchIndex>,
    tag_groups: Vec<(i64, Vec<i64>)>,
) -> Result<LibraryStats, String> {
    let loader = sync_and_loader(&app, &index);
    let ro = db.read_conn()?;
    index.library_stats(ro.conn(), &tag_groups, &loader)
}

#[tauri::command(async)]
pub fn browse_target(
    db: State<Database>,
    id: i64,
) -> Result<Option<crate::view::browse::BrowseTarget>, String> {
    use crate::view::browse::{browse_target, PathEntry};
    let ro = db.query_conn()?;
    let conn = ro.conn();
    let mut stmt = conn
        .prepare_cached("SELECT id, path, type, hide_from_all, is_missing FROM items")
        .map_err(|e| e.to_string())?;
    let mut target: Option<(PathEntry, bool)> = None;
    let mut items = Vec::new();
    let rows = stmt
        .query_map([], |r| {
            Ok((
                PathEntry {
                    id: r.get(0)?,
                    path: r.get(1)?,
                    is_folder: r.get::<_, String>(2)? == "folder",
                    hide_from_all: r.get::<_, i64>(3)? != 0,
                },
                r.get::<_, i64>(4)? != 0,
            ))
        })
        .map_err(|e| e.to_string())?;
    for row in rows {
        let (entry, missing) = row.map_err(|e| e.to_string())?;
        if entry.id == id {
            target = Some((entry.clone(), missing));
        }
        items.push(entry);
    }
    Ok(target.and_then(|(item, missing)| browse_target(&item, missing, &items)))
}

#[tauri::command(async)]
pub fn get_items_page(
    app: AppHandle,
    db: State<Database>,
    index: State<SearchIndex>,
    ids: Vec<i64>,
    warm: Option<bool>,
) -> Result<Vec<ItemWithTags>, String> {
    let loader = sync_and_loader(&app, &index);
    let mut items = {
        let ro = db.read_conn()?;
        index.items_page(ro.conn(), &ids, &loader)?
    };
    if !items.is_empty() {
        icon_service::fill_cached_auto_visuals_fast(&app, &mut items);
    }
    if warm.unwrap_or(false) {
        crate::services::asset_scope::allow_items_for_cards(&app, &items);
    } else {
        crate::services::asset_scope::allow_items(&app, &items);
    }
    Ok(items)
}
