use crate::db::Database;
use crate::models::{Item, ItemWithTags};
use crate::services::{item_service, rename_service, watch_runtime};
use tauri::{AppHandle, Manager, State};

fn reload_watch_if_ready(app: &AppHandle) {
    if let Some(hub) = app.try_state::<watch_runtime::FolderWatchHub>() {
        hub.reload(app);
    }
}

fn has_any_watched_item(db: &Database, ids: &[i64]) -> bool {
    if ids.is_empty() {
        return false;
    }
    let Ok(ro) = db.query_conn() else {
        return false;
    };
    ids.iter().any(|id| {
        ro.conn()
            .prepare_cached("SELECT EXISTS(SELECT 1 FROM watch_roots WHERE item_id = ?1 AND enabled = 1)")
            .ok()
            .and_then(|mut s| s.query_row([id], |r| r.get::<_, bool>(0)).ok())
            .unwrap_or(false)
    })
}

// 单条与批量导入均在工作线程上先探测文件，再取写锁落库。
#[tauri::command(async)]
pub fn add_item(db: State<Database>, path: String) -> Result<Item, String> {
    item_service::add_item_with(|| db.get_conn(), &path)
}

// 批量拖入大量文件是重 IO 大头，同样用 (async) 放到工作线程；add_items 内部两段式：
// 锁外逐文件采集元数据（重 IO）→ 锁内单事务批量写库，重 IO 期间不持有全局 DB 锁。
#[tauri::command(async)]
pub fn add_items(
    app: AppHandle,
    db: State<Database>,
    paths: Vec<String>,
    context: Option<item_service::AddItemsContext>,
) -> item_service::AddItemsResult {
    let result = item_service::add_items_with_context(&db, paths, context.unwrap_or_default());
    // 若重拖了已移动的文件夹（created_count < items.len() 且命中文件夹对象），重载监视器同步新根路径
    if result.created_count < result.items.len()
        && result.items.iter().any(|i| i.item_type == "folder")
    {
        reload_watch_if_ready(&app);
    }
    result
}

#[tauri::command]
pub fn remove_item(app: AppHandle, db: State<Database>, id: i64) -> Result<(), String> {
    let watched = has_any_watched_item(&db, &[id]);
    {
        let conn = db.get_conn();
        item_service::remove_item(&conn, id)?;
    }
    if watched {
        reload_watch_if_ready(&app);
    }
    Ok(())
}

/// 批量删除项目（500 分块多条 IN 语句 + 单事务，整体原子）
#[tauri::command(async)]
pub fn remove_items(app: AppHandle, db: State<Database>, ids: Vec<i64>) -> Result<(), String> {
    let watched = has_any_watched_item(&db, &ids);
    {
        let conn = db.get_conn();
        item_service::remove_items(&conn, &ids)?;
    }
    if watched {
        reload_watch_if_ready(&app);
    }
    Ok(())
}

/// 将源文件移到回收站后再出库。文件系统 IO 放工作线程，避免卡住 UI。
#[tauri::command(async)]
pub fn remove_items_and_files(
    app: AppHandle,
    db: State<Database>,
    ids: Vec<i64>,
) -> Result<item_service::RemoveItemsAndFilesResult, String> {
    let watched = has_any_watched_item(&db, &ids);
    let result = item_service::remove_items_and_files_db(&db, &ids)?;
    if watched && !result.removed_ids.is_empty() {
        reload_watch_if_ready(&app);
    }
    Ok(result)
}

/// 导入前区分文件与文件夹，供「加文件夹本身 / 展开夹内文件」对话框使用。
#[tauri::command(async)]
pub fn classify_import_paths(paths: Vec<String>) -> crate::services::import_paths::ImportPathClass {
    crate::services::import_paths::classify_import_paths(paths)
}

/// 把文件夹递归展开为文件路径；已是文件的项原样保留。
#[tauri::command(async)]
pub fn expand_folder_import(
    paths: Vec<String>,
) -> crate::services::import_paths::ExpandFolderImportResult {
    crate::services::import_paths::expand_folder_import(paths)
}

/// 批量设置多个对象的标签（整批一个事务，原子）
#[derive(serde::Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ItemTagsChange {
    pub item_id: i64,
    pub tag_ids: Vec<i64>,
}

#[tauri::command(async)]
pub fn set_many_item_tags(db: State<Database>, changes: Vec<ItemTagsChange>) -> Result<(), String> {
    let conn = db.get_conn();
    let pairs: Vec<(i64, Vec<i64>)> = changes
        .into_iter()
        .map(|c| (c.item_id, c.tag_ids))
        .collect();
    crate::services::tag_service::set_many_item_tags(&conn, &pairs)
}

#[tauri::command]
pub fn update_item_icon(
    db: State<Database>,
    item_id: i64,
    icon_path: Option<String>,
) -> Result<(), String> {
    let conn = db.get_conn();
    item_service::update_item_icon(&conn, item_id, icon_path)
}

// 首次加载会串行抽取图标（PowerShell/文件 IO），用 (async) 放到工作线程执行，不冻结主线程。
// 函数体全同步（无 await），DB 锁只在各短临界区内持有并随即释放，无跨 await 持锁。
// 对账已解耦到 reconcile_runtime（启动首跑 + 60s 节流 + 手动触发），本命令纯读库，
// 不再为每次读取付出全量 exists() 扫盘成本。
#[tauri::command(async)]
pub fn get_items(
    app: AppHandle,
    db: State<Database>,
    include_visuals: Option<bool>,
) -> Result<Vec<ItemWithTags>, String> {
    let mut items = {
        let ro = db.query_conn()?;
        item_service::get_items(ro.conn())?
    };
    if include_visuals.unwrap_or(true) {
        item_service::fill_visuals(&app, &mut items);
    }
    crate::services::asset_scope::allow_items(&app, &items);
    Ok(items)
}

/// 手动/测试触发的对账。wait=true 同步跑完返回摘要（perf 脚本测 reconcile_ms）；
/// wait=false（默认）经 reconcile_runtime 调度（60s 节流、in_flight 防重入），
/// 有写入时另行 emit items-reconciled。
#[tauri::command(async)]
pub fn reconcile_items(
    app: AppHandle,
    force: Option<bool>,
    wait: Option<bool>,
) -> Result<crate::services::reconcile_runtime::ReconcileSummary, String> {
    use crate::services::reconcile_runtime as runtime;
    if wait.unwrap_or(false) {
        let summary = runtime::run_sweep(&app)?;
        if summary.changed {
            use tauri::Emitter;
            let _ = app.emit("items-reconciled", summary.clone());
        }
        return Ok(summary);
    }
    let started = runtime::request_reconcile(&app, force.unwrap_or(false));
    Ok(crate::services::reconcile_runtime::ReconcileSummary {
        changed: started,
        marked_missing: 0,
        relocated: 0,
        cleared: 0,
        healed: 0,
        elapsed_ms: 0,
    })
}

/// 手动刷新时清除图标失败标记（.none），下一次取图立即重试而不等负缓存冷却。
#[tauri::command(async)]
pub fn clear_icon_none_markers(app: AppHandle) -> Result<(), String> {
    crate::services::icon_service::clear_none_markers(&app)
}

#[derive(serde::Serialize)]
pub struct ItemVisual {
    path: String,
    icon_path: Option<String>,
}

/// 根据库内对象读取图标，文件和 Shell 操作在数据库锁外执行。
#[tauri::command(async)]
pub fn get_item_visual(app: AppHandle, db: State<Database>, id: i64) -> Result<ItemVisual, String> {
    let mut item = {
        let ro = db.query_conn()?;
        item_service::select_item_by_id(ro.conn(), id)?
    };
    if !item.is_missing {
        crate::services::icon_service::fill_item_visual(&app, &mut item);
    }
    crate::services::asset_scope::allow_item_visual(
        &app,
        &item.path,
        item.is_missing,
        item.icon_path.as_deref(),
    );
    Ok(ItemVisual {
        path: item.path,
        icon_path: item.icon_path,
    })
}

// fill_visuals 在图标未缓存时会跑 PowerShell/文件 IO，同步命令会在主线程执行而冻结 UI，
// 与 get_items 一致用 (async) 放到工作线程。函数体全同步（无 await），无跨 await 持锁。
#[tauri::command(async)]
pub fn get_item(app: AppHandle, db: State<Database>, id: i64) -> Result<ItemWithTags, String> {
    // 锁内只取数据，释放锁后再补图标（PowerShell/文件 IO），避免阻塞其它命令。
    let mut item = {
        let ro = db.query_conn()?;
        item_service::get_item(ro.conn(), id)?
    };
    item_service::fill_visuals(&app, std::slice::from_mut(&mut item));
    crate::services::asset_scope::allow_items(&app, std::slice::from_ref(&item));
    Ok(item)
}

// 同 get_item：锁外补图标的重 IO 不能跑在主线程，用 (async) 放到工作线程。
#[tauri::command(async)]
pub fn get_items_by_ids(
    app: AppHandle,
    db: State<Database>,
    ids: Vec<i64>,
    include_visuals: Option<bool>,
) -> Result<Vec<ItemWithTags>, String> {
    let mut items = {
        let ro = db.query_conn()?;
        item_service::get_items_by_ids(ro.conn(), &ids)?
    };
    if include_visuals.unwrap_or(true) {
        item_service::fill_visuals(&app, &mut items);
    }
    crate::services::asset_scope::allow_items(&app, &items);
    Ok(items)
}

#[tauri::command]
pub fn toggle_favorite(db: State<Database>, id: i64) -> Result<bool, String> {
    let conn = db.get_conn();
    item_service::toggle_favorite(&conn, id)
}

/// 设置对象备注（空白备注存 NULL，超长报错）
#[tauri::command]
pub fn set_item_note(db: State<Database>, id: i64, note: String) -> Result<(), String> {
    let conn = db.get_conn();
    item_service::set_item_note(&conn, id, &note)
}

/// 设置对象显示别名（只改显示，不改磁盘名；空白清除，超长报错）
#[tauri::command]
pub fn set_item_alias(db: State<Database>, id: i64, alias: String) -> Result<(), String> {
    let conn = db.get_conn();
    item_service::set_item_alias(&conn, id, &alias)
}

/// 重命名对象（磁盘真实名称与库内记录一起改）；dry_run 只校验不执行。
/// 校验含文件系统 IO，用 (async) 放到工作线程；每个对象只在改磁盘与写库这一小段持锁。
/// 若改名涉及已监视文件夹或关联柜目录，改完后重载 FolderWatchHub 使监视路径即时同步。
#[tauri::command(async)]
pub fn rename_items(
    app: AppHandle,
    db: State<Database>,
    renames: Vec<rename_service::RenameRequest>,
    dry_run: bool,
) -> Result<rename_service::RenameReport, String> {
    let report = rename_service::rename_items(&db, renames, dry_run)?;
    if !dry_run && !report.renamed.is_empty() {
        let renamed_ids: Vec<i64> = report.renamed.iter().map(|r| r.id).collect();
        let touches_folder = db
            .query_conn()
            .ok()
            .map(|ro| {
                renamed_ids.iter().any(|id| {
                    ro.conn()
                        .query_row("SELECT type = 'folder' FROM items WHERE id = ?1", [id], |r| {
                            r.get::<_, bool>(0)
                        })
                        .unwrap_or(false)
                })
            })
            .unwrap_or(false);
        if touches_folder {
            reload_watch_if_ready(&app);
        }
    }
    Ok(report)
}

/// 手动重新绑定对象到新文件/文件夹，完整保留原标签、文件柜、收藏、备注、别名、自定义图标；
/// 若目标文件/路径已在库中存在重复项，自动合并元数据并删除重复项。
#[tauri::command(async)]
pub fn rebind_item(
    app: AppHandle,
    db: State<Database>,
    id: i64,
    new_path: String,
) -> Result<item_service::RebindItemResult, String> {
    let mut result = item_service::rebind_item_db(&db, id, &new_path)?;
    crate::services::icon_service::fill_cached_auto_visuals_fast(
        &app,
        std::slice::from_mut(&mut result.item),
    );
    crate::services::asset_scope::allow_items(&app, std::slice::from_ref(&result.item));
    if result.watch_affected {
        reload_watch_if_ready(&app);
    }
    Ok(result)
}

/// 批量设置收藏状态（单事务，批量收藏热路径）
#[tauri::command(async)]
pub fn set_favorites(db: State<Database>, ids: Vec<i64>, favorite: bool) -> Result<(), String> {
    let conn = db.get_conn();
    item_service::set_favorites(&conn, &ids, favorite)
}

/// 清除全部对象的最近使用时间，返回清除条数
#[tauri::command]
pub fn clear_recent_items(db: State<Database>) -> Result<usize, String> {
    let conn = db.get_conn();
    item_service::clear_recent(&conn)
}

/// 找回扫描进度事件（节流约 250ms 一次）与结束事件：任何窗口都能据此显示进度与「停止扫描」，
/// 不论扫描是用户点的还是失效后自动触发的。
pub const RELOCATE_PROGRESS_EVENT: &str = "relocate-progress";
pub const RELOCATE_FINISHED_EVENT: &str = "relocate-finished";

#[derive(serde::Serialize, Clone)]
#[serde(rename_all = "camelCase")]
pub struct RelocateProgress {
    pub scan_id: u64,
    pub scanned: u64,
    pub root: String,
    pub scoped: bool,
    pub elapsed_ms: u64,
    pub limit_ms: u64,
}

#[derive(serde::Serialize, Clone)]
#[serde(rename_all = "camelCase")]
pub struct RelocateFinished {
    pub scan_id: u64,
    /// done / cancelled / timed_out / failed
    pub status: &'static str,
    pub recovered: usize,
}

#[derive(serde::Serialize, Clone)]
#[serde(rename_all = "camelCase")]
pub struct RelocateCandidate {
    pub id: i64,
    pub missing_path: String,
    pub paths: Vec<String>,
}

#[derive(serde::Serialize, Clone)]
#[serde(rename_all = "camelCase")]
pub struct RelocateScanResult {
    pub candidates: Vec<RelocateCandidate>,
}

#[derive(serde::Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RelocateChoice {
    pub id: i64,
    pub path: String,
}

/// 在途扫描登记表：停止扫描时把所有在途扫描的取消标志置位。
struct ScanRegistry {
    next: std::sync::atomic::AtomicU64,
    active: std::sync::Mutex<Vec<(u64, std::sync::Arc<std::sync::atomic::AtomicBool>)>>,
}

static SCANS: ScanRegistry = ScanRegistry {
    next: std::sync::atomic::AtomicU64::new(1),
    active: std::sync::Mutex::new(Vec::new()),
};

struct ScanTicket {
    id: u64,
    cancel: std::sync::Arc<std::sync::atomic::AtomicBool>,
}

impl ScanTicket {
    fn register() -> Self {
        let id = SCANS
            .next
            .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let cancel = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
        SCANS
            .active
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .push((id, cancel.clone()));
        Self { id, cancel }
    }
}

impl Drop for ScanTicket {
    fn drop(&mut self) {
        SCANS
            .active
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .retain(|(id, _)| *id != self.id);
    }
}

/// 停止所有在途的找回扫描；返回被停止的扫描数。被停止的扫描不回写任何对象。
#[tauri::command]
pub fn cancel_relocate() -> usize {
    let active = SCANS.active.lock().unwrap_or_else(|p| p.into_inner());
    for (_, flag) in active.iter() {
        flag.store(true, std::sync::atomic::Ordering::Relaxed);
    }
    active.len()
}

/// 对失效对象按内容签名做跨盘符兜底找回，只返回候选，不自动回写。
/// `roots` 省略时扫描全部盘符；给定时只在这些文件夹内找回并核验唯一性。
/// 扫描可被 `cancel_relocate` 停止，超过 [`item_service::SCAN_TIME_LIMIT`] 自动停止；两者都**不回写**，
/// 以错误返回说明「未完成唯一性核验」（唯一性规则不变：只有完整扫完范围才可能回写）。
/// 扫描阶段在锁外执行：先取数据释放锁 → 扫描候选盘 → 再加锁回写，避免长扫描阻塞其它命令。
/// 全盘扫描是重 IO，用 (async) 放到工作线程；函数体无 await，DB 锁只在取数据/回写两小段内持有。
#[tauri::command(async)]
pub fn relocate_missing(
    app: AppHandle,
    db: State<Database>,
    roots: Option<Vec<String>>,
) -> Result<RelocateScanResult, String> {
    use tauri::Emitter;
    // 先校验范围：选错文件夹应立即报错，而不是在读库之后才失败
    let scoped = roots.is_some();
    let scan_roots = item_service::resolve_scan_roots(roots.as_deref())?;
    let rows = {
        let ro = db.query_conn()?;
        item_service::read_missing_signatures(ro.conn())?
    };
    if rows.is_empty() {
        return Ok(RelocateScanResult { candidates: Vec::new() });
    }
    let ticket = ScanTicket::register();
    let started = std::time::Instant::now();
    let limit_ms = item_service::SCAN_TIME_LIMIT.as_millis() as u64;
    let last_emit = std::sync::Mutex::new(None::<std::time::Instant>);
    let progress = |scanned: u64, root: &str| {
        let mut last = last_emit.lock().unwrap_or_else(|p| p.into_inner());
        let now = std::time::Instant::now();
        if last.is_some_and(|t| now.duration_since(t) < std::time::Duration::from_millis(250)) {
            return;
        }
        *last = Some(now);
        let _ = app.emit(
            RELOCATE_PROGRESS_EVENT,
            RelocateProgress {
                scan_id: ticket.id,
                scanned,
                root: root.to_string(),
                scoped,
                elapsed_ms: started.elapsed().as_millis() as u64,
                limit_ms,
            },
        );
    };
    let ctl = item_service::ScanControl {
        cancel: &ticket.cancel,
        deadline: Some(started + item_service::SCAN_TIME_LIMIT),
        progress: &progress,
    };
    let finish = |status: &'static str, recovered: usize| {
        let _ = app.emit(
            RELOCATE_FINISHED_EVENT,
            RelocateFinished {
                scan_id: ticket.id,
                status,
                recovered,
            },
        );
    };
    let found = match item_service::scan_for_signatures(&rows, &scan_roots, &ctl) {
        Ok(found) => found,
        Err(e) => {
            let status = if e == item_service::SCAN_CANCELLED_MSG {
                "cancelled"
            } else if e.starts_with(item_service::SCAN_TIMED_OUT_PREFIX) {
                "timed_out"
            } else {
                "failed"
            };
            finish(status, 0);
            return Err(e);
        }
    };
    // 弱签名只返回候选，不自动回写；对象保持 missing，等用户确认。
    let by_id: std::collections::HashMap<i64, &item_service::MissingSignatureRow> =
        rows.iter().map(|row| (row.id, row)).collect();
    let candidates = found
        .into_iter()
        .filter_map(|(id, paths)| {
            let row = by_id.get(&id)?;
            Some(RelocateCandidate {
                id,
                missing_path: row.path.clone(),
                paths,
            })
        })
        .collect();
    finish("done", 0);
    Ok(RelocateScanResult { candidates })
}

/// 用户确认弱签名候选后回写。复核签名与缺失状态在工作线程完成，不在 UI 线程重哈希。
#[tauri::command(async)]
pub fn confirm_signature_relocations(
    db: State<Database>,
    choices: Vec<RelocateChoice>,
) -> Result<usize, String> {
    crate::db::ensure_writes_allowed()?;
    if choices.is_empty() {
        return Ok(0);
    }
    let found: Vec<(i64, String)> = choices.into_iter().map(|c| (c.id, c.path)).collect();
    // 计划阶段含路径 metadata 与签名 IO：先放下 DB 连接，完成后再取连接做条件式回写。
    let rows = {
        let ro = db.query_conn()?;
        item_service::read_missing_signatures(ro.conn())?
    };
    let writes = item_service::plan_signature_relocations(&rows, &found);
    let conn = db.get_conn();
    item_service::apply_signature_relocations(&conn, &writes)
}
