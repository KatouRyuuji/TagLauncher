use crate::db::Database;
use crate::services::{item_service, launch_service, watch_runtime};
use tauri::{AppHandle, Manager, State};

// 路径探测与 ShellExecute 均在工作线程的数据库锁外执行。

fn reload_watch_if_needed(app: &AppHandle, watch_affected: bool) {
    if watch_affected {
        if let Some(hub) = app.try_state::<watch_runtime::FolderWatchHub>() {
            hub.reload(app);
        }
    }
}

#[tauri::command(async)]
pub fn launch_item(app: AppHandle, db: State<Database>, id: i64) -> Result<(), String> {
    let prep = item_service::resolve_path_db(&db, id)?;
    match launch_service::open_prepared(&prep.path) {
        Ok(()) => {
            reload_watch_if_needed(&app, prep.watch_affected);
            if crate::db::writes_frozen() {
                return Ok(());
            }
            let conn = db.get_conn();
            launch_service::record_launch_success(&conn, prep.id)
        }
        Err(e) => {
            let _ = item_service::revert_launch_with(
                || db.get_conn(),
                prep.id,
                &prep.old_path,
                &prep.old_name,
                &prep.path,
            );
            Err(e)
        }
    }
}

#[tauri::command(async)]
pub fn open_in_explorer(path: String) -> Result<(), String> {
    launch_service::open_in_explorer(&path)
}

/// 先按文件 ID 定位，再打开所在文件夹。
#[tauri::command(async)]
pub fn open_in_explorer_by_id(app: AppHandle, db: State<Database>, id: i64) -> Result<(), String> {
    let target = item_service::resolve_path_db(&db, id)?;
    reload_watch_if_needed(&app, target.watch_affected);
    launch_service::open_in_explorer(&target.path)
}
