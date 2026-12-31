//! CLI 共用核心：Tauri 无关的数据库定位与打开。
//!
//! tl.exe 与主程序同目录安装，因此 exe 旁 datapath.json 重定向与默认数据目录
//! （%LOCALAPPDATA%\TagLauncher\Save\）的解析结果与 GUI 完全一致。

use crate::db::Database;
use crate::services::path_service;
use std::path::PathBuf;

pub mod tui;

/// 解析实库路径：exe 同级重定向优先，其次默认数据目录。
pub fn resolve_db_path() -> Result<PathBuf, String> {
    let root_dir = path_service::resolve_writable_root_dir()
        .unwrap_or_else(|| PathBuf::from("."));
    let save_dir = match path_service::read_data_dir_redirect(&root_dir)? {
        Some(dir) => dir,
        None => path_service::default_save_dir(&root_dir),
    };
    Ok(save_dir.join("taglauncher.db"))
}

/// 以只读方式打开实库（供 `tl list / search / get / stats` 等只读命令使用）：
/// 零写库、不阻塞 GUI 写事务、不触发运行中 GUI 误判外部变更，也不破坏 `db.clean_shutdown` 哨兵；
/// 同时校验文件可读性与 `schema_version` 上限，损坏库与未来版本库均在不改写文件的前提下拒绝。
pub fn open_readonly_conn() -> Result<rusqlite::Connection, String> {
    let path = resolve_db_path()?;
    open_readonly_conn_at(&path)
}

pub(crate) fn open_readonly_conn_at(path: &std::path::Path) -> Result<rusqlite::Connection, String> {
    if !path.exists() {
        return Err(format!(
            "数据库不存在：{}\n请先运行一次 TagLauncher 主程序完成初始化（或在主程序中设置数据目录）。",
            path.display()
        ));
    }
    let conn = Database::open_readonly(path)
        .map_err(|e| format!("只读打开数据库失败（{}）: {}", path.display(), e))?;
    crate::db::migrations::check_schema_version_readonly(&conn)
        .map_err(|e| format!("只读打开数据库失败（{}）: {}", path.display(), e))?;
    Ok(conn)
}

/// 以可写方式打开实库（供 `tl add / remove / launch / tag / fav / tui` 等使用）。
/// 不改写 GUI 的 `db.clean_shutdown` 哨兵，库版本已最新时也不执行多余 DDL 写事务。
pub fn open_db() -> Result<Database, String> {
    let path = resolve_db_path()?;
    if !path.exists() {
        return Err(format!(
            "数据库不存在：{}\n请先运行一次 TagLauncher 主程序完成初始化（或在主程序中设置数据目录）。",
            path.display()
        ));
    }
    Database::open_for_cli(&path).map_err(|e| format!("打开数据库失败（{}）: {}", path.display(), e))
}

/// 库概览统计（`tl stats` 使用）。
#[derive(serde::Serialize)]
pub struct CliStats {
    pub items: i64,
    pub favorites: i64,
    pub tags: i64,
    pub cabinets: i64,
    pub by_type: Vec<(String, i64)>,
}

pub fn collect_stats(conn: &rusqlite::Connection) -> Result<CliStats, String> {
    let scalar = |sql: &str| -> Result<i64, String> {
        conn.query_row(sql, [], |r| r.get(0)).map_err(|e| e.to_string())
    };
    // 单趟扫描 items 表同时聚合各类型计数、总数与收藏数（替代原先 3 次全表扫描）
    let mut stmt = conn
        .prepare(
            "SELECT COALESCE(type, 'exe'), COUNT(*), \
             COALESCE(SUM(CASE WHEN is_favorite = 1 THEN 1 ELSE 0 END), 0) \
             FROM items GROUP BY type ORDER BY COUNT(*) DESC",
        )
        .map_err(|e| e.to_string())?;
    let mut total_items = 0i64;
    let mut total_favorites = 0i64;
    let mut by_type = Vec::new();
    let rows = stmt
        .query_map([], |r| {
            Ok((
                r.get::<_, String>(0)?,
                r.get::<_, i64>(1)?,
                r.get::<_, i64>(2)?,
            ))
        })
        .map_err(|e| e.to_string())?;
    for row in rows {
        if let Ok((t, cnt, fav)) = row {
            total_items += cnt;
            total_favorites += fav;
            by_type.push((t, cnt));
        }
    }
    Ok(CliStats {
        items: total_items,
        favorites: total_favorites,
        tags: scalar("SELECT COUNT(*) FROM tags")?,
        cabinets: scalar("SELECT COUNT(*) FROM cabinets")?,
        by_type,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn readonly_rejects_corrupt_and_future_schema_without_modifying_bytes() {
        let dir = std::env::temp_dir().join(format!("tl_cli_ro_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();

        let corrupt = dir.join("corrupt.db");
        let garbage = b"this is not a sqlite database".repeat(16);
        std::fs::write(&corrupt, &garbage).unwrap();
        assert!(open_readonly_conn_at(&corrupt).is_err(), "损坏库应拒绝");
        assert_eq!(std::fs::read(&corrupt).unwrap(), garbage, "损坏库不得被改写");

        let future = dir.join("future.db");
        {
            let conn = rusqlite::Connection::open(&future).unwrap();
            conn.execute_batch(
                "CREATE TABLE app_meta (key TEXT PRIMARY KEY, value TEXT);
                 INSERT INTO app_meta (key, value) VALUES ('schema_version', '999');",
            )
            .unwrap();
        }
        let before = std::fs::read(&future).unwrap();
        let err = open_readonly_conn_at(&future).unwrap_err();
        assert!(err.contains("高于本程序支持"), "未来版本库应返回明确版本报错，实际：{err}");
        assert_eq!(std::fs::read(&future).unwrap(), before, "只读拒绝未来库不得改动任何字节");

        let _ = std::fs::remove_dir_all(&dir);
    }
}
