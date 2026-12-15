use crate::db::Database;
use crate::services::{item_service, launch_service};
use tauri::State;

// 路径探测与 ShellExecute 均在工作线程的数据库锁外执行。

#[tauri::command(async)]
pub fn launch_item(db: State<Database>, id: i64) -> Result<(), String> {
    let prep = item_service::resolve_path_db(&db, id)?;
    match launch_service::open_prepared(&prep.path) {
        Ok(()) => {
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
pub fn open_in_explorer_by_id(db: State<Database>, id: i64) -> Result<(), String> {
    let target = item_service::resolve_path_db(&db, id)?;
    launch_service::open_in_explorer(&target.path)
}
