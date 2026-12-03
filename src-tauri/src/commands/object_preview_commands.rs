use crate::db::Database;
use crate::services::search_index::SearchIndex;
use crate::services::{asset_scope, launch_service, object_preview_service, synonym_service};
use tauri::{AppHandle, State};

// 各命令均做同步文件 IO（目录枚举/音频解析），用 (async) 放到工作线程避免冻结 UI；
// 函数体全同步（无 await）。直接走只读连接 + SearchIndex 无锁内存快照做零分配路径归属核对，
// 既彻底免除 50,000 行全表 SQL 扫描与 20 万次临时字符串分配，也不再抢占写库互斥锁。

#[tauri::command(async)]
pub fn get_object_file_info(
    app: AppHandle,
    db: State<Database>,
    index: State<SearchIndex>,
    path: String,
) -> Result<object_preview_service::ObjectFileInfo, String> {
    allow_preview(&app, &db, &index, &path)?;
    object_preview_service::get_object_file_info(&path)
}

#[tauri::command(async)]
pub fn list_object_directory(
    app: AppHandle,
    db: State<Database>,
    index: State<SearchIndex>,
    path: String,
) -> Result<Vec<object_preview_service::ObjectDirectoryEntry>, String> {
    allow_preview(&app, &db, &index, &path)?;
    object_preview_service::list_object_directory(&path)
}

#[tauri::command(async)]
pub fn get_audio_preview(
    app: AppHandle,
    db: State<Database>,
    index: State<SearchIndex>,
    path: String,
) -> Result<object_preview_service::AudioPreviewInfo, String> {
    allow_preview(&app, &db, &index, &path)?;
    object_preview_service::get_audio_preview(&path)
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

/// 核对路径属于库内对象，返回所属对象的路径（等于该对象，或在该文件夹对象之下）
fn registered_preview_owner(
    db: &Database,
    index: &SearchIndex,
    path: &str,
) -> Result<String, String> {
    let trimmed = path.trim();
    if trimmed.is_empty() {
        return Err("路径不能为空".to_string());
    }
    if has_relative_segment(trimmed) {
        return Err("只能预览库内已登记对象及其子路径".to_string());
    }
    let owner = {
        let ro = db.read_conn()?;
        index.registered_preview_owner(
            ro.conn(),
            trimmed,
            &synonym_service::read_synonyms_standalone,
        )?
    };
    owner.ok_or_else(|| "只能预览库内已登记对象及其子路径".to_string())
}

/// 核对并放行所属对象的 asset 范围（已放行的集合去重，重复调用不再编译 glob）
fn allow_preview(
    app: &AppHandle,
    db: &Database,
    index: &SearchIndex,
    path: &str,
) -> Result<(), String> {
    let owner = registered_preview_owner(db, index, path)?;
    asset_scope::allow_item_visual(app, &owner, false, None);
    Ok(())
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
fn trim_path_bytes(path: &str) -> &[u8] {
    path.trim().trim_end_matches(['\\', '/']).as_bytes()
}

#[inline]
fn norm_path_byte(b: u8) -> u8 {
    if b == b'/' {
        b'\\'
    } else {
        b.to_ascii_lowercase()
    }
}

/// 零堆分配路径相等判定（斜杠不敏感、ASCII 大小写不敏感、忽略尾部斜杠）
pub(crate) fn paths_equal(left: &str, right: &str) -> bool {
    let lb = trim_path_bytes(left);
    let rb = trim_path_bytes(right);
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
    let db = trim_path_bytes(dir);
    let pb = trim_path_bytes(path);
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
