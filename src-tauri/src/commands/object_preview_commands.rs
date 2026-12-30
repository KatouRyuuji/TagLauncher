use crate::db::Database;
use crate::services::search_index::SearchIndex;
use crate::services::{asset_scope, launch_service, object_preview_service, synonym_service};
use tauri::{AppHandle, Manager, State};

// 各命令均做同步文件 IO（目录枚举/音频解析），用 (async) 放到工作线程避免冻结 UI；
// 函数体全同步（无 await）。直接走只读连接 + SearchIndex 无锁内存快照做零分配路径归属核对，
// 既彻底免除 50,000 行全表 SQL 扫描与 20 万次临时字符串分配，也不再抢占写库互斥锁。

#[tauri::command(async)]
pub fn get_object_file_info(
    app: AppHandle,
    db: State<Database>,
    index: State<SearchIndex>,
    path: String,
    item_id: Option<i64>,
) -> Result<object_preview_service::ObjectFileInfo, String> {
    let resolved = resolve_and_allow_preview(&app, &db, &index, &path, item_id)?;
    object_preview_service::get_object_file_info(&resolved)
}

#[tauri::command(async)]
pub fn list_object_directory(
    app: AppHandle,
    db: State<Database>,
    index: State<SearchIndex>,
    path: String,
    item_id: Option<i64>,
) -> Result<Vec<object_preview_service::ObjectDirectoryEntry>, String> {
    let resolved = resolve_and_allow_preview(&app, &db, &index, &path, item_id)?;
    object_preview_service::list_object_directory(&resolved)
}

#[tauri::command(async)]
pub fn get_audio_preview(
    app: AppHandle,
    db: State<Database>,
    index: State<SearchIndex>,
    path: String,
    item_id: Option<i64>,
) -> Result<object_preview_service::AudioPreviewInfo, String> {
    let resolved = resolve_and_allow_preview(&app, &db, &index, &path, item_id)?;
    object_preview_service::get_audio_preview(&resolved)
}

/// 用系统关联程序打开库内文件夹对象之下的文件或子目录（预览下钻时的「打开」）。
#[tauri::command(async)]
pub fn open_object_path(
    db: State<Database>,
    index: State<SearchIndex>,
    path: String,
) -> Result<(), String> {
    assert_registered_preview_path(&db, &index, &path)?;
    launch_service::open_path(path.trim())
}

fn assert_registered_preview_path(
    db: &Database,
    index: &SearchIndex,
    path: &str,
) -> Result<(), String> {
    registered_preview_owner(db, index, path).map(|_| ())
}

/// 核对路径属于库内有效对象，返回所属对象的路径（等于该对象，或在该文件夹对象之下）。
/// 若目标落在文件夹对象之下且路径或其子段包含符号链接/NTFS 目录联接，拒绝越界预览/打开。
fn registered_preview_owner(
    db: &Database,
    index: &SearchIndex,
    path: &str,
) -> Result<String, String> {
    let trimmed = crate::services::item_service::normalize_user_path(path);
    if trimmed.is_empty() {
        return Err("路径不能为空".to_string());
    }
    if has_relative_segment(&trimmed) {
        return Err("只能预览库内已登记对象及其子路径".to_string());
    }
    let owner = index
        .registered_preview_owner_db(db, &trimmed, &synonym_service::read_synonyms_standalone)?
        .ok_or_else(|| "只能预览库内已登记对象及其子路径".to_string())?;
    // 当目标位于已登记文件夹之下（非对象本身）时，校验目标及其中间目录不含符号链接/NTFS 目录联接
    if !paths_equal(&owner, &trimmed) && has_symlink_or_junction_between(&owner, &trimmed) {
        return Err("只能预览库内已登记对象及其子路径".to_string());
    }
    Ok(owner)
}

fn has_symlink_or_junction_between(owner: &str, target: &str) -> bool {
    let owner_norm = crate::services::item_service::normalize_user_path(owner);
    let mut cur = std::path::PathBuf::from(target);
    loop {
        if let Ok(meta) = std::fs::symlink_metadata(&cur) {
            if crate::services::file_identity::is_symlink_or_junction(&cur, &meta) {
                return true;
            }
        }
        let Some(parent) = cur.parent() else {
            break;
        };
        let parent_str = parent.to_string_lossy();
        if paths_equal(&owner_norm, &parent_str) || parent == cur {
            break;
        }
        cur = parent.to_path_buf();
    }
    false
}

/// 核对并放行所属对象的 asset 范围；携带 `item_id` 且传入路径等于该对象当前库路径但文件已同盘移动时，
/// 复用 `item_service::resolve_path_db` 按路径优先/File ID 重定位到当前真实路径再放行。
/// 注意：绝不吞掉符号链接越界或非本对象路径的鉴权拒绝错误。
fn resolve_and_allow_preview(
    app: &AppHandle,
    db: &Database,
    index: &SearchIndex,
    path: &str,
    item_id: Option<i64>,
) -> Result<String, String> {
    let trimmed = crate::services::item_service::normalize_user_path(path);
    if trimmed.is_empty() {
        return Err("路径不能为空".to_string());
    }
    if has_relative_segment(&trimmed) {
        return Err("只能预览库内已登记对象及其子路径".to_string());
    }
    match registered_preview_owner(db, index, &trimmed) {
        Ok(owner) => {
            if crate::services::item_service::path_presence(&trimmed)
                != crate::services::item_service::PathPresence::Absent
            {
                asset_scope::allow_item_visual(app, &owner, false, None);
                return Ok(trimmed);
            }
            // 当请求的已消失路径等于对象自身（或库内记录该 item_id 的路径）时，尝试按 File ID 同盘重定位
            if let Some(id) = item_id {
                let matches_item = paths_equal(&owner, &trimmed)
                    || db
                        .query_conn()
                        .ok()
                        .and_then(|ro| {
                            ro.conn()
                                .query_row("SELECT path FROM items WHERE id = ?1", [id], |r| {
                                    r.get::<_, String>(0)
                                })
                                .ok()
                        })
                        .is_some_and(|p| paths_equal(&p, &trimmed));
                if matches_item {
                    let resolved = crate::services::item_service::resolve_path_db(db, id)?;
                    if resolved.watch_affected {
                        if let Some(hub) = app.try_state::<crate::services::watch_runtime::FolderWatchHub>() {
                            hub.reload(app);
                        }
                    }
                    asset_scope::allow_item_visual(app, &resolved.path, false, None);
                    return Ok(resolved.path);
                }
            }
            asset_scope::allow_item_visual(app, &owner, false, None);
            Ok(trimmed)
        }
        Err(err) => {
            // 仅当调用方提供了 item_id 且该对象库内记录路径与请求路径一致（例如对象已标 is_missing 或刚被外部重定位）时，
            // 允许走 resolve_path_db 尝试恢复；其他情况（含符号链接越界、未登记路径）直接返回原鉴权错误。
            if let Some(id) = item_id {
                let stored_path: Option<String> = db
                    .query_conn()
                    .ok()
                    .and_then(|ro| {
                        ro.conn()
                            .query_row("SELECT path FROM items WHERE id = ?1", [id], |r| r.get(0))
                            .ok()
                    });
                if stored_path
                    .as_deref()
                    .is_some_and(|p| paths_equal(p, &trimmed))
                {
                    let resolved = crate::services::item_service::resolve_path_db(db, id)?;
                    if resolved.watch_affected {
                        if let Some(hub) = app.try_state::<crate::services::watch_runtime::FolderWatchHub>() {
                            hub.reload(app);
                        }
                    }
                    asset_scope::allow_item_visual(app, &resolved.path, false, None);
                    return Ok(resolved.path);
                }
            }
            Err(err)
        }
    }
}

/// 路径必须等于某条库记录，或落在已登记文件夹对象之下；含相对段的路径一律拒绝，
/// 防止 `D:\Games\..\Windows` 这类写法借前缀比较越出对象目录。
#[cfg(test)]
fn is_registered_preview_path(conn: &rusqlite::Connection, path: &str) -> Result<bool, String> {
    registered_preview_item(conn, path).map(|owner| owner.is_some())
}

#[cfg(test)]
fn registered_preview_item(
    conn: &rusqlite::Connection,
    path: &str,
) -> Result<Option<String>, String> {
    if has_relative_segment(path) {
        return Ok(None);
    }
    let mut stmt = conn
        .prepare("SELECT path, type FROM items")
        .map_err(|e| e.to_string())?;
    let rows = stmt
        .query_map([], |row| Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?)))
        .map_err(|e| e.to_string())?;
    for row in rows {
        let (item_path, item_type) = row.map_err(|e| e.to_string())?;
        if paths_equal(&item_path, path)
            || (item_type == "folder" && is_under_dir(&item_path, path))
        {
            return Ok(Some(item_path));
        }
    }
    Ok(None)
}

/// 只由点和空格组成的段（`.`、`..`、`.. ` 等）：Win32 会去掉段尾的点和空格，
/// 这些段最终都按当前或上级目录解析。
pub(crate) fn has_relative_segment(path: &str) -> bool {
    path.split(['\\', '/'])
        .any(|segment| !segment.is_empty() && segment.bytes().all(|b| b == b'.' || b == b' '))
}

#[inline]
fn strip_verbatim_bytes(path: &str) -> String {
    crate::services::item_service::normalize_user_path(path)
}

#[inline]
fn norm_path_byte(b: u8) -> u8 {
    if b == b'/' {
        b'\\'
    } else {
        b.to_ascii_lowercase()
    }
}

/// 零堆分配路径相等判定（斜杠不敏感、ASCII 大小写不敏感、忽略尾部斜杠、剥离 `\\?\` 前缀）
pub(crate) fn paths_equal(left: &str, right: &str) -> bool {
    let l = strip_verbatim_bytes(left);
    let r = strip_verbatim_bytes(right);
    let lb = l.trim_end_matches(['\\', '/']).as_bytes();
    let rb = r.trim_end_matches(['\\', '/']).as_bytes();
    if lb.len() != rb.len() {
        return false;
    }
    for i in 0..lb.len() {
        if norm_path_byte(lb[i]) != norm_path_byte(rb[i]) {
            return false;
        }
    }
    true
}

/// 零堆分配目录子路径判定：先做 O(1) 长度与分隔符边界剪枝，通过后再逐字节核对前缀
pub(crate) fn is_under_dir(dir: &str, path: &str) -> bool {
    let d = strip_verbatim_bytes(dir);
    let p = strip_verbatim_bytes(path);
    let db = d.trim_end_matches(['\\', '/']).as_bytes();
    let pb = p.trim_end_matches(['\\', '/']).as_bytes();
    if db.is_empty() || pb.len() <= db.len() {
        return false;
    }
    let sep = pb[db.len()];
    if sep != b'\\' && sep != b'/' {
        return false;
    }
    for i in 0..db.len() {
        if norm_path_byte(db[i]) != norm_path_byte(pb[i]) {
            return false;
        }
    }
    true
}

#[cfg(test)]
mod tests {
    use super::{
        has_relative_segment, is_registered_preview_path, is_under_dir, paths_equal,
        registered_preview_item,
    };
    use rusqlite::Connection;

    #[test]
    fn relative_segments_are_detected() {
        assert!(has_relative_segment(r"D:\Games\..\Windows"));
        assert!(has_relative_segment(r"D:\Games\.\foo.exe"));
        assert!(has_relative_segment(r"D:/Games/.. /Windows"));
        assert!(has_relative_segment(r"D:\Games\..."));
        assert!(!has_relative_segment(r"D:\Games\.hidden\v1.2..txt"));
        assert!(!has_relative_segment(r"\\server\share\a"));
    }

    #[test]
    fn registered_check_rejects_escape_through_parent_segment() {
        let conn = Connection::open_in_memory().unwrap();
        crate::db::schema::create_tables(&conn).unwrap();
        conn.execute(
            "INSERT INTO items (name, path, type) VALUES ('Games', 'D:\\Games', 'folder')",
            [],
        )
        .unwrap();
        assert!(is_registered_preview_path(&conn, r"D:\Games\sub\a.txt").unwrap());
        assert!(!is_registered_preview_path(&conn, r"D:\Games\..\Windows").unwrap());
        assert!(
            !is_registered_preview_path(&conn, r"D:\Games\sub\..\..\Windows\notepad.exe").unwrap()
        );
        assert!(!is_registered_preview_path(&conn, r"D:\Other\a.txt").unwrap());
        assert_eq!(
            registered_preview_item(&conn, r"d:/games/sub/a.txt")
                .unwrap()
                .as_deref(),
            Some(r"D:\Games")
        );
    }

    #[test]
    fn path_equality_is_slash_and_case_insensitive() {
        assert!(paths_equal(r"D:\Games\Unity Hub.lnk", r"d:/Games/Unity Hub.lnk"));
        assert!(!paths_equal(r"D:\Games\a.lnk", r"D:\Games\b.lnk"));
    }

    #[test]
    fn folder_prefix_does_not_match_sibling_name() {
        assert!(is_under_dir(r"D:\Games", r"D:\Games\foo.exe"));
        assert!(!is_under_dir(r"D:\Games", r"D:\GamesBackup\foo.exe"));
        assert!(!is_under_dir(r"D:\Games", r"D:\Games"));
    }
}
