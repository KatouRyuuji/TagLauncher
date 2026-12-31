use std::collections::HashSet;
use std::path::Path;

use rusqlite::Connection;
use serde::Serialize;

use crate::services::item_service::{AddItemFailure, AddItemsContext, AddItemsResult};
use crate::services::settings_service;

pub const MASTER_KEY: &str = "folder_watch_master";

/// 单个监视根全量补扫的文件数上限（手动导入另有 FOLDER_IMPORT_FILE_CAP）。
pub const WATCH_SCAN_CAP: usize = 50_000;
/// 全量补扫每批交给 add_items 的路径数。
const SCAN_ADD_CHUNK: usize = 500;

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct FolderWatchStatus {
    pub master_enabled: bool,
    pub active_count: i64,
    pub watched_item_ids: Vec<i64>,
}

pub fn master_enabled(conn: &Connection) -> bool {
    !matches!(settings_service::get_setting(conn, MASTER_KEY).as_deref(), Some("0"))
}

pub fn set_master_enabled(conn: &Connection, enabled: bool) -> Result<(), String> {
    settings_service::set_setting(conn, MASTER_KEY, if enabled { "1" } else { "0" })
}

pub fn set_item_watch(conn: &Connection, item_id: i64, enabled: bool) -> Result<(), String> {
    crate::db::ensure_writes_allowed()?;
    let tx = crate::db::write_tx(conn).map_err(|e| e.to_string())?;
    if enabled {
        let (item_type, missing, path): (String, i64, String) = tx
            .query_row(
                "SELECT type, is_missing, path FROM items WHERE id = ?1",
                [item_id],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
            )
            .map_err(|_| "对象不存在".to_string())?;
        if item_type != "folder" {
            return Err("只能监视文件夹对象".to_string());
        }
        if missing != 0 {
            return Err("失效的文件夹不能打开监视".to_string());
        }
        tx.execute(
            "INSERT INTO watch_roots (item_id, enabled, recursive) VALUES (?1, 1, 1)
             ON CONFLICT(item_id) DO UPDATE SET enabled = 1",
            [item_id],
        )
        .map_err(|e| e.to_string())?;
        // 新开监视：该根之下已有散文件也藏出默认「全部」，与 v025 同一口径；根对象本身不改。
        crate::db::hide_from_all::backfill_under_folder(&tx, &path).map_err(|e| e.to_string())?;
    } else {
        tx.execute("UPDATE watch_roots SET enabled = 0 WHERE item_id = ?1", [item_id])
            .map_err(|e| e.to_string())?;
    }
    tx.commit().map_err(|e| e.to_string())?;
    Ok(())
}

/// 监视根：文件夹对象（只收文件）或关联了文件夹的文件柜（文件与子文件夹都收）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RootKey {
    Item(i64),
    Cabinet(i64),
}

impl RootKey {
    fn include_dirs(self) -> bool {
        matches!(self, RootKey::Cabinet(_))
    }
}

impl std::fmt::Display for RootKey {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            RootKey::Item(id) => write!(f, "对象 {id}"),
            RootKey::Cabinet(id) => write!(f, "文件柜 {id}"),
        }
    }
}

const ACTIVE_ITEM_ROOTS: &str = "SELECT i.id, i.path FROM watch_roots w
     JOIN items i ON i.id = w.item_id
     WHERE w.enabled = 1 AND i.type = 'folder' AND i.is_missing = 0";
const ACTIVE_CABINET_ROOTS: &str =
    "SELECT id, folder_path FROM cabinets WHERE folder_path IS NOT NULL";

/// 总闸开启时的全部监视根（总闸同时暂停文件夹对象与关联柜的同步）。
pub fn list_active_roots(conn: &Connection) -> Result<Vec<(RootKey, String)>, String> {
    if !master_enabled(conn) {
        return Ok(Vec::new());
    }
    let mut out = Vec::new();
    for (sql, make) in [
        (ACTIVE_ITEM_ROOTS, RootKey::Item as fn(i64) -> RootKey),
        (ACTIVE_CABINET_ROOTS, RootKey::Cabinet as fn(i64) -> RootKey),
    ] {
        let mut stmt = conn.prepare(sql).map_err(|e| e.to_string())?;
        let rows = stmt
            .query_map([], |r| Ok((r.get::<_, i64>(0)?, r.get::<_, String>(1)?)))
            .map_err(|e| e.to_string())?;
        for row in rows {
            let (id, path) = row.map_err(|e| e.to_string())?;
            out.push((make(id), path));
        }
    }
    Ok(out)
}

/// 根仍处于监视中时返回其路径。
fn active_root_path_conn(conn: &Connection, key: RootKey) -> Option<String> {
    if !master_enabled(conn) {
        return None;
    }
    match key {
        RootKey::Item(id) => conn
            .query_row(&format!("{ACTIVE_ITEM_ROOTS} AND i.id = ?1"), [id], |r| r.get(1))
            .ok(),
        RootKey::Cabinet(id) => conn
            .query_row(&format!("{ACTIVE_CABINET_ROOTS} AND id = ?1"), [id], |r| r.get(1))
            .ok(),
    }
}

pub fn root_is_active(conn: &Connection, key: RootKey) -> bool {
    active_root_path_conn(conn, key).is_some()
}

pub fn status(conn: &Connection) -> Result<FolderWatchStatus, String> {
    let master = master_enabled(conn);
    let mut stmt = conn
        .prepare("SELECT item_id FROM watch_roots WHERE enabled = 1")
        .map_err(|e| e.to_string())?;
    let watched_item_ids = stmt
        .query_map([], |r| r.get(0))
        .map_err(|e| e.to_string())?
        .collect::<Result<Vec<i64>, _>>()
        .map_err(|e| e.to_string())?;
    let active_count = if master {
        list_active_roots(conn)?.len() as i64
    } else {
        0
    };
    Ok(FolderWatchStatus {
        master_enabled: master,
        active_count,
        watched_item_ids,
    })
}

fn mark_scanned(conn: &Connection, key: RootKey, truncated: bool) {
    let _ = match key {
        RootKey::Item(id) => conn.execute(
            "UPDATE watch_roots SET last_scan_at = CURRENT_TIMESTAMP WHERE item_id = ?1",
            [id],
        ),
        RootKey::Cabinet(id) => conn.execute(
            "UPDATE cabinets SET folder_truncated = ?2 WHERE id = ?1",
            rusqlite::params![id, truncated],
        ),
    };
}

fn empty_add_result() -> AddItemsResult {
    AddItemsResult {
        items: Vec::new(),
        failed: Vec::<AddItemFailure>::new(),
        created_count: 0,
    }
}

/// 与 item_service 的 hide_from_all 路径键同一口径（分隔符统一、去掉末尾 \、不区分大小写）。
fn same_item_path(a: &str, b: &str) -> bool {
    let key = |p: &str| p.replace('/', "\\").trim_end_matches('\\').to_lowercase();
    key(a) == key(b)
}

/// 监视/关联根之下新入库的路径默认藏出 All；根文件夹对象本身保持可见。
fn hide_from_all_context(root: &str, paths: &[String]) -> AddItemsContext {
    AddItemsContext {
        hide_from_all_paths: paths
            .iter()
            .filter(|path| !same_item_path(path, root))
            .cloned()
            .collect(),
        cabinet_id: None,
        tag_ids: Vec::new(),
    }
}

fn path_key(path: &str) -> String {
    let norm = crate::services::item_service::normalize_ingest_path(path);
    let sl = norm.replace('/', "\\").to_lowercase();
    let trimmed = sl.trim_end_matches('\\');
    if trimmed.is_empty() {
        return sl;
    }
    let b = trimmed.as_bytes();
    if b.len() == 2 && b[0].is_ascii_alphabetic() && b[1] == b':' {
        format!("{trimmed}\\")
    } else {
        trimmed.to_string()
    }
}

fn watch_like_pattern(root: &str) -> String {
    let mut pattern = String::new();
    for ch in crate::services::cabinet_service::folder_prefix(root).chars() {
        if matches!(ch, '%' | '_' | '^') {
            pattern.push('^');
        }
        pattern.push(ch);
    }
    pattern.push('%');
    pattern
}

/// 库里路径位于 root 下的对象（按 Windows 不区分大小写比较），用于补扫时只采集新文件。
/// `SELECT path` 走 `idx_items_path_nocase` 覆盖索引且与 `UNDER_FOLDER` 同口径，兼容混合斜杠子路径。
fn known_paths_under(conn: &Connection, root: &str) -> Result<HashSet<String>, String> {
    let mut prefix = path_key(root);
    if !prefix.ends_with('\\') {
        prefix.push('\\');
    }
    let norm = crate::services::item_service::normalize_ingest_path(root);
    let pat = watch_like_pattern(&norm);
    let mut stmt = conn
        .prepare_cached("SELECT path FROM items WHERE replace(path, '/', '\\') LIKE ?1 ESCAPE '^'")
        .map_err(|e| e.to_string())?;
    let rows = stmt
        .query_map([pat], |r| r.get::<_, String>(0))
        .map_err(|e| e.to_string())?;
    let mut out = HashSet::new();
    for row in rows {
        let key = path_key(&row.map_err(|e| e.to_string())?);
        if key.starts_with(&prefix) {
            out.insert(key);
        }
    }
    Ok(out)
}

/// 已配置的监视目录（打开了监视的文件夹对象与关联柜的文件夹，不看总闸），用于判断移出库时是否记入忽略名单。
fn configured_root_keys(conn: &Connection) -> Result<Vec<String>, String> {
    let mut stmt = conn
        .prepare(
            "SELECT i.path FROM watch_roots w JOIN items i ON i.id = w.item_id WHERE w.enabled = 1 AND i.type = 'folder'
             UNION ALL
             SELECT folder_path FROM cabinets WHERE folder_path IS NOT NULL",
        )
        .map_err(|e| e.to_string())?;
    let rows = stmt
        .query_map([], |r| r.get::<_, String>(0))
        .map_err(|e| e.to_string())?;
    rows.map(|row| row.map(|path| path_key(&path)).map_err(|e| e.to_string()))
        .collect()
}

/// key 等于 prefix 或位于 prefix 之下。
fn key_within(key: &str, prefix: &str) -> bool {
    key == prefix
        || (key.starts_with(prefix)
            && (prefix.ends_with('\\') || key.as_bytes().get(prefix.len()) == Some(&b'\\')))
}

/// 把即将移出库的对象中位于监视目录之下（不含监视目录本身）的路径记入忽略名单；须与删除处于同一事务。
/// 返回被忽略文件夹之下其余已入库对象的 id，调用方一并移出库。
pub fn ignore_removed_items(conn: &Connection, ids: &[i64]) -> Result<Vec<i64>, String> {
    let roots = configured_root_keys(conn)?;
    if roots.is_empty() {
        return Ok(Vec::new());
    }
    let mut select = conn
        .prepare("SELECT path, type, is_missing FROM items WHERE id = ?1")
        .map_err(|e| e.to_string())?;
    let mut insert = conn
        .prepare("INSERT OR IGNORE INTO ignored_paths (path_key, path) VALUES (?1, ?2)")
        .map_err(|e| e.to_string())?;
    let mut folders = Vec::new();
    for id in ids {
        let Ok((path, item_type, is_missing)) = select.query_row([id], |r| {
            Ok((
                r.get::<_, String>(0)?,
                r.get::<_, String>(1)?,
                r.get::<_, i64>(2)?,
            ))
        }) else {
            continue;
        };
        // 磁盘上已不存在的失效条目只清理库记录，不写入忽略名单，避免同名新文件被静默忽略。
        if is_missing != 0 {
            continue;
        }
        let key = path_key(&path);
        if roots.iter().any(|root| key != *root && key_within(&key, root)) {
            insert
                .execute(rusqlite::params![key, path])
                .map_err(|e| e.to_string())?;
            if item_type == "folder" {
                folders.push(key);
            }
        }
    }
    if folders.is_empty() {
        return Ok(Vec::new());
    }
    let requested: HashSet<i64> = ids.iter().copied().collect();
    let mut seen_desc = HashSet::new();
    let mut descendants = Vec::new();
    let mut stmt = conn
        .prepare_cached(
            "SELECT id, path FROM items WHERE replace(path, '/', '\\') LIKE ?1 ESCAPE '^'",
        )
        .map_err(|e| e.to_string())?;
    for folder in &folders {
        let pat = watch_like_pattern(folder);
        let rows = stmt
            .query_map([pat], |r| Ok((r.get::<_, i64>(0)?, r.get::<_, String>(1)?)))
            .map_err(|e| e.to_string())?;
        for row in rows {
            let (id, path) = row.map_err(|e| e.to_string())?;
            let key = path_key(&path);
            if !requested.contains(&id)
                && key != *folder
                && key_within(&key, folder)
                && seen_desc.insert(id)
            {
                descendants.push(id);
            }
        }
    }
    Ok(descendants)
}

/// 手动加入库的路径不再被忽略：删除等于该路径或位于其下的忽略项。
pub fn unignore_path(conn: &Connection, path: &str) -> Result<(), String> {
    let key = path_key(path);
    let removed = ignored_keys(conn)?
        .into_iter()
        .filter(|ignored| key_within(ignored, &key));
    for ignored in removed {
        conn.execute("DELETE FROM ignored_paths WHERE path_key = ?1", [ignored])
            .map_err(|e| e.to_string())?;
    }
    Ok(())
}

/// 仅解除指定路径自身的忽略状态（不波及子路径），用于重绑文件夹及其已迁移子项，避免误清子项忽略名单。
pub fn unignore_exact_path(conn: &Connection, path: &str) -> Result<(), String> {
    let key = path_key(path);
    conn.execute("DELETE FROM ignored_paths WHERE path_key = ?1", [key])
        .map_err(|e| e.to_string())?;
    Ok(())
}

/// 收集可作为 `hide_from_all` 入口的根目录键：开启的监视根、关联文件夹柜、以及「全部」中可见的文件夹对象。
fn covering_root_keys(conn: &Connection, exclude_item_id: Option<i64>) -> Result<Vec<String>, String> {
    let mut roots = configured_root_keys(conn)?;
    let mut stmt = conn
        .prepare("SELECT id, path FROM items WHERE type = 'folder' AND hide_from_all = 0")
        .map_err(|e| e.to_string())?;
    let rows = stmt
        .query_map([], |r| Ok((r.get::<_, i64>(0)?, r.get::<_, String>(1)?)))
        .map_err(|e| e.to_string())?;
    for row in rows {
        let (id, path) = row.map_err(|e| e.to_string())?;
        if exclude_item_id != Some(id) {
            roots.push(path_key(&path));
        }
    }
    Ok(roots)
}

/// 路径是否仍严格位于任一有效监视根、关联柜或「全部」中可见文件夹之下。
pub(crate) fn has_covering_root_or_folder(
    conn: &Connection,
    path: &str,
    exclude_item_id: Option<i64>,
) -> Result<bool, String> {
    let key = path_key(path);
    let roots = covering_root_keys(conn, exclude_item_id)?;
    Ok(roots.iter().any(|root| key != *root && key_within(&key, root)))
}

/// 解除或删除关联文件夹柜后，把其下不再归属任何监视根/关联柜/可见父文件夹的隐藏项恢复为在「全部」可见，
/// 避免这些对象变成无入口孤儿项。
pub(crate) fn unhide_orphaned_under_folder(
    conn: &Connection,
    folder: &str,
) -> Result<usize, String> {
    let pattern = crate::db::hide_from_all::like_pattern(folder);
    if pattern == "%" {
        return Ok(0);
    }
    let candidates: Vec<(i64, String)> = {
        let mut stmt = conn
            .prepare(&format!(
                "SELECT id, path FROM items WHERE hide_from_all = 1 AND {}",
                crate::db::hide_from_all::UNDER_FOLDER
            ))
            .map_err(|e| e.to_string())?;
        let rows = stmt
            .query_map([pattern], |r| Ok((r.get::<_, i64>(0)?, r.get::<_, String>(1)?)))
            .map_err(|e| e.to_string())?;
        rows.collect::<Result<Vec<_>, _>>()
            .map_err(|e| e.to_string())?
    };
    if candidates.is_empty() {
        return Ok(0);
    }
    let roots = covering_root_keys(conn, None)?;
    let mut updated = 0usize;
    let mut stmt = conn
        .prepare_cached("UPDATE items SET hide_from_all = 0 WHERE id = ?1")
        .map_err(|e| e.to_string())?;
    for (id, path) in candidates {
        let key = path_key(&path);
        if !roots.iter().any(|root| key != *root && key_within(&key, root)) {
            updated += stmt.execute([id]).map_err(|e| e.to_string())?;
        }
    }
    Ok(updated)
}

fn ignored_keys(conn: &Connection) -> Result<Vec<String>, String> {
    let mut stmt = conn
        .prepare("SELECT path_key FROM ignored_paths")
        .map_err(|e| e.to_string())?;
    let rows = stmt
        .query_map([], |r| r.get::<_, String>(0))
        .map_err(|e| e.to_string())?;
    rows.collect::<Result<Vec<_>, _>>().map_err(|e| e.to_string())
}

fn is_ignored(path: &str, ignored: &[String]) -> bool {
    let key = path_key(path);
    ignored.iter().any(|prefix| key_within(&key, prefix))
}

/// 忽略名单（按路径排序）；给定 under 时只列该目录之下的项。
pub fn list_ignored_paths(conn: &Connection, under: Option<&str>) -> Result<Vec<String>, String> {
    let mut stmt = conn
        .prepare("SELECT path_key, path FROM ignored_paths ORDER BY path COLLATE NOCASE")
        .map_err(|e| e.to_string())?;
    let rows = stmt
        .query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)))
        .map_err(|e| e.to_string())?;
    let under = under.map(path_key);
    let mut out = Vec::new();
    for row in rows {
        let (key, path) = row.map_err(|e| e.to_string())?;
        if under.as_deref().map_or(true, |root| key != root && key_within(&key, root)) {
            out.push(path);
        }
    }
    Ok(out)
}

/// 文件夹改名/重定位/重绑后，把位于 `old_path` 之下的忽略名单路径前缀一并迁移到 `new_path`，
/// 避免重载监视后立刻把原本已忽略的文件重新导入库中，也避免旧忽略路径长期滞留。
pub fn migrate_ignored_paths_prefix(
    conn: &Connection,
    old_path: &str,
    new_path: &str,
) -> Result<usize, String> {
    let old_key = path_key(old_path);
    let new_norm = crate::services::item_service::normalize_ingest_path(new_path);
    let new_trimmed = new_norm.trim_end_matches(['\\', '/']);
    let old_trimmed = crate::services::item_service::normalize_ingest_path(old_path);
    let old_trimmed = old_trimmed.trim_end_matches(['\\', '/']);
    if old_key.is_empty()
        || old_trimmed.is_empty()
        || old_trimmed.ends_with(':')
        || new_trimmed.is_empty()
        || old_key == path_key(new_path)
    {
        return Ok(0);
    }
    let old_chars = old_trimmed.chars().count();
    let rows: Vec<(String, String)> = {
        let mut stmt = conn
            .prepare("SELECT path_key, path FROM ignored_paths")
            .map_err(|e| e.to_string())?;
        let mapped = stmt
            .query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)))
            .map_err(|e| e.to_string())?;
        mapped
            .collect::<Result<Vec<_>, _>>()
            .map_err(|e| e.to_string())?
    };
    let mut moved = 0usize;
    for (key, orig_path) in rows {
        let norm_key = path_key(&orig_path);
        if norm_key == old_key || !key_within(&norm_key, &old_key) {
            continue;
        }
        let orig_norm = crate::services::item_service::normalize_ingest_path(&orig_path);
        let suffix: String = orig_norm.chars().skip(old_chars).collect();
        let next_path = format!("{new_trimmed}{suffix}");
        let next_key = path_key(&next_path);
        conn.execute("DELETE FROM ignored_paths WHERE path_key = ?1", [&key])
            .map_err(|e| e.to_string())?;
        conn.execute(
            "INSERT OR IGNORE INTO ignored_paths (path_key, path) VALUES (?1, ?2)",
            rusqlite::params![next_key, next_path],
        )
        .map_err(|e| e.to_string())?;
        moved += 1;
    }
    Ok(moved)
}

/// 恢复追踪：从忽略名单删除这些路径（整批一个事务）。
pub fn restore_ignored_paths(conn: &Connection, paths: &[String]) -> Result<(), String> {
    crate::db::ensure_writes_allowed()?;
    if crate::lifecycle::is_shutting_down() {
        return Ok(());
    }
    let tx = crate::db::write_tx(&conn).map_err(|e| e.to_string())?;
    for path in paths {
        tx.execute("DELETE FROM ignored_paths WHERE path_key = ?1", [path_key(path)])
            .map_err(|e| e.to_string())?;
    }
    tx.commit().map_err(|e| e.to_string())
}

/// 清理 root 之下磁盘上已不存在的忽略项（只在 root 在线时调用）。存在性检查在锁外进行。
fn prune_ignored_under(db: &crate::db::Database, root: &str) -> Result<(), String> {
    let candidates = {
        let ro = db.query_conn()?;
        list_ignored_paths(ro.conn(), Some(root))?
    };
    let gone: Vec<String> = candidates
        .into_iter()
        .filter(|path| !Path::new(path).exists())
        .collect();
    if gone.is_empty() || crate::lifecycle::is_shutting_down() {
        return Ok(());
    }
    let conn = db.get_conn();
    restore_ignored_paths(&conn, &gone)
}

fn active_root_path(db: &crate::db::Database, key: RootKey) -> Option<String> {
    match db.query_conn() {
        Ok(ro) => active_root_path_conn(ro.conn(), key),
        Err(_) => active_root_path_conn(&db.get_conn(), key),
    }
}

/// 对单个监视根做一次全量补扫：遍历（上限 WATCH_SCAN_CAP）后只把库里没有的路径交给 add_items。
/// 根目录不存在（盘离线）时直接返回空结果，不报错。
pub fn scan_root(db: &crate::db::Database, key: RootKey) -> Result<AddItemsResult, String> {
    scan_root_with_stop(db, key, None)
}

/// 可响应重载取消信号（`stop`）的补扫变体，供 `FolderWatchHub` 工作线程使用。
pub fn scan_root_with_stop(
    db: &crate::db::Database,
    key: RootKey,
    stop: Option<&std::sync::atomic::AtomicBool>,
) -> Result<AddItemsResult, String> {
    let cancelled = || {
        crate::lifecycle::is_shutting_down()
            || stop.is_some_and(|s| s.load(std::sync::atomic::Ordering::Acquire))
    };
    crate::db::ensure_writes_allowed()?;
    if cancelled() {
        return Ok(empty_add_result());
    }
    let Some(root) = active_root_path(db, key) else {
        return Ok(empty_add_result());
    };
    if !Path::new(&root).is_dir() {
        return Ok(empty_add_result());
    }
    let (files, truncated) = crate::services::import_paths::walk_folder_entries(
        Path::new(&root),
        WATCH_SCAN_CAP,
        key.include_dirs(),
    );
    if truncated {
        log::warn!("[folder-watch] {key} 超过 {WATCH_SCAN_CAP} 项，超出部分未同步");
    }
    if cancelled() {
        return Ok(empty_add_result());
    }
    prune_ignored_under(db, &root)?;
    let (known, ignored) = {
        let ro = db.query_conn()?;
        (known_paths_under(ro.conn(), &root)?, ignored_keys(ro.conn())?)
    };
    let fresh: Vec<String> = files
        .into_iter()
        .filter(|path| !known.contains(&path_key(path)) && !is_ignored(path, &ignored))
        .collect();
    // 分批入库；每批前响应退出/重载取消，中止时不写 last_scan_at，下一轮重新补扫。
    let mut result = empty_add_result();
    for chunk in fresh.chunks(SCAN_ADD_CHUNK) {
        if cancelled() {
            return Ok(result);
        }
        let part = crate::services::item_service::add_items_with_context(
            db,
            chunk.to_vec(),
            hide_from_all_context(&root, chunk),
        );
        result.created_count += part.created_count;
        result.items.extend(part.items);
        result.failed.extend(part.failed);
    }
    if cancelled() {
        return Ok(result);
    }
    {
        let conn = db.get_conn();
        mark_scanned(&conn, key, truncated);
    }
    Ok(result)
}

/// 跨平台前缀剥离：兼容 Windows 大小写/分隔符差异及 macOS FSEvents 规范路径（如 `/private/var` vs `/var`）。
fn strip_root_prefix(path: &Path, root: &Path, canonical_root: Option<&Path>) -> Option<std::path::PathBuf> {
    if !root.as_os_str().is_empty() {
        if let Ok(rel) = path.strip_prefix(root) {
            return Some(rel.to_path_buf());
        }
    }
    if let Some(canon) = canonical_root.filter(|c| !c.as_os_str().is_empty()) {
        if let Ok(rel) = path.strip_prefix(canon) {
            return Some(rel.to_path_buf());
        }
    }
    let norm = |p: &Path| -> String {
        let raw = p.to_string_lossy();
        let stripped = if let Some(rest) = raw.strip_prefix(r"\\?\UNC\") {
            format!(r"\\{rest}")
        } else if let Some(rest) = raw.strip_prefix(r"\\?\") {
            rest.to_string()
        } else {
            raw.into_owned()
        };
        let s = stripped.replace('/', "\\");
        let trimmed = s.trim_end_matches('\\');
        if trimmed.ends_with(':') {
            format!("{trimmed}\\")
        } else if trimmed.is_empty() {
            if s.is_empty() {
                String::new()
            } else {
                "\\".to_string()
            }
        } else {
            trimmed.to_string()
        }
    };
    let check_ci = |base: &Path| -> Option<std::path::PathBuf> {
        let base_s = norm(base);
        let path_s = norm(path);
        if base_s.is_empty() || path_s.len() <= base_s.len() || !path_s.is_char_boundary(base_s.len()) {
            return None;
        }
        let bytes = path_s.as_bytes();
        let (prefix, rest) = if base_s.ends_with('\\') {
            (&path_s[..base_s.len()], &path_s[base_s.len()..])
        } else if bytes.get(base_s.len()) == Some(&b'\\') {
            (&path_s[..base_s.len()], &path_s[base_s.len() + 1..])
        } else {
            return None;
        };
        let eq = if cfg!(any(windows, target_os = "macos")) {
            prefix.eq_ignore_ascii_case(&base_s)
        } else {
            prefix == base_s
        };
        if !eq || rest.is_empty() {
            return None;
        }
        #[cfg(windows)]
        {
            Some(std::path::PathBuf::from(rest))
        }
        #[cfg(not(windows))]
        {
            Some(std::path::PathBuf::from(rest.replace('\\', "/")))
        }
    };
    check_ci(root).or_else(|| canonical_root.and_then(check_ci))
}

/// 把变更通知里的新增/移入路径展开为待入库条目：须位于 root 下，自 root 起每一级都不被跳过规则排除；
/// 文件夹整体移入时只遍历该文件夹（include_dirs 时文件夹本身与其子文件夹也入库）。
pub fn expand_event_paths(
    root: &Path,
    paths: &[std::path::PathBuf],
    include_dirs: bool,
) -> Vec<String> {
    let mut out = Vec::new();
    let mut seen = HashSet::new();
    let canonical_root = std::fs::canonicalize(root).ok();
    for path in paths {
        let Some(relative) = strip_root_prefix(path, root, canonical_root.as_deref()) else {
            continue;
        };
        if relative.as_os_str().is_empty() {
            continue;
        }
        // 使用规范化后的实际入库路径（保留库中 root 前缀风格），避免 macOS `/private/var` 造成路径双份
        let effective_path = root.join(&relative);
        let probe_path = if effective_path.exists() {
            effective_path.as_path()
        } else {
            path.as_path()
        };
        let mut current = root.to_path_buf();
        let mut skipped = false;
        let mut enclosing_app_bundle: Option<std::path::PathBuf> = None;
        for component in relative.components() {
            current.push(component);
            if crate::services::import_paths::is_skipped_entry(&current) {
                skipped = true;
                break;
            }
            if crate::services::item_service::is_app_bundle_name_or_path(&current)
                && current.is_dir()
            {
                enclosing_app_bundle = Some(current.clone());
                break;
            }
        }
        if skipped {
            continue;
        }
        let candidates = if let Some(app_dir) = enclosing_app_bundle {
            vec![app_dir.to_string_lossy().to_string()]
        } else if probe_path.is_dir() {
            let (mut entries, _) = crate::services::import_paths::walk_folder_entries(
                probe_path,
                WATCH_SCAN_CAP,
                include_dirs,
            );
            if include_dirs {
                entries.insert(0, probe_path.to_string_lossy().to_string());
            }
            entries
        } else if probe_path.is_file() {
            vec![probe_path.to_string_lossy().to_string()]
        } else {
            Vec::new()
        };
        for candidate in candidates {
            if seen.insert(path_key(&candidate)) {
                out.push(candidate);
            }
        }
    }
    out
}

/// 变更通知触发的增量入库：根须仍处于监视中，路径经 expand_event_paths 过滤。
pub fn import_event_paths(
    db: &crate::db::Database,
    key: RootKey,
    paths: &[std::path::PathBuf],
) -> Result<AddItemsResult, String> {
    crate::db::ensure_writes_allowed()?;
    if crate::lifecycle::is_shutting_down() {
        return Ok(empty_add_result());
    }
    let Some(root) = active_root_path(db, key) else {
        return Ok(empty_add_result());
    };
    let ignored = {
        let ro = db.query_conn()?;
        ignored_keys(ro.conn())?
    };
    let files: Vec<String> = expand_event_paths(Path::new(&root), paths, key.include_dirs())
        .into_iter()
        .filter(|path| !is_ignored(path, &ignored))
        .collect();
    if files.is_empty() {
        return Ok(empty_add_result());
    }
    Ok(crate::services::item_service::add_items_with_context(
        db,
        files.clone(),
        hide_from_all_context(&root, &files),
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::db::schema;
    use rusqlite::Connection;

    fn setup() -> Connection {
        let conn = Connection::open_in_memory().unwrap();
        conn.execute_batch("PRAGMA foreign_keys = ON;").unwrap();
        schema::create_tables(&conn).unwrap();
        conn
    }

    #[test]
    fn master_defaults_on_and_can_pause() {
        let conn = setup();
        assert!(master_enabled(&conn));
        set_master_enabled(&conn, false).unwrap();
        assert!(!master_enabled(&conn));
    }

    #[test]
    fn only_live_folder_can_enable_watch() {
        let conn = setup();
        conn.execute(
            "INSERT INTO items (id, name, path, type) VALUES (1, 'f', 'D:/f', 'folder')",
            [],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO items (id, name, path, type) VALUES (2, 'x', 'D:/x.exe', 'exe')",
            [],
        )
        .unwrap();
        assert!(set_item_watch(&conn, 2, true).is_err());
        set_item_watch(&conn, 1, true).unwrap();
        assert_eq!(list_active_roots(&conn).unwrap().len(), 1);
        conn.execute("UPDATE items SET is_missing = 1 WHERE id = 1", []).unwrap();
        assert!(list_active_roots(&conn).unwrap().is_empty());
    }

    #[test]
    fn removing_folder_cascades_watch_root() {
        let conn = setup();
        conn.execute(
            "INSERT INTO items (id, name, path, type) VALUES (1, 'f', 'D:/f', 'folder')",
            [],
        )
        .unwrap();
        set_item_watch(&conn, 1, true).unwrap();
        conn.execute("DELETE FROM items WHERE id = 1", []).unwrap();
        let n: i64 = conn
            .query_row("SELECT COUNT(*) FROM watch_roots", [], |r| r.get(0))
            .unwrap();
        assert_eq!(n, 0);
    }

    #[test]
    fn removing_missing_item_under_watch_root_does_not_pollute_ignored_paths() {
        let conn = setup();
        conn.execute(
            "INSERT INTO items (id, name, path, type, is_missing) VALUES
             (1, 'root', 'D:\\Watch', 'folder', 0),
             (2, 'dead.txt', 'D:\\Watch\\dead.txt', 'text', 1),
             (3, 'live.txt', 'D:\\Watch\\live.txt', 'text', 0)",
            [],
        )
        .unwrap();
        set_item_watch(&conn, 1, true).unwrap();
        ignore_removed_items(&conn, &[2, 3]).unwrap();
        let ignored = list_ignored_paths(&conn, None).unwrap();
        assert_eq!(ignored, vec![r"D:\Watch\live.txt".to_string()]);
    }

    #[test]
    fn migrate_ignored_paths_prefix_moves_children_only() {
        let conn = setup();
        conn.execute(
            "INSERT INTO ignored_paths (path_key, path) VALUES
             ('d:\\watch\\a.txt', 'D:\\Watch\\a.txt'),
             ('d:\\watch\\sub\\b.txt', 'D:\\Watch\\sub\\b.txt'),
             ('d:\\watch2\\c.txt', 'D:\\Watch2\\c.txt')",
            [],
        )
        .unwrap();
        let moved = migrate_ignored_paths_prefix(&conn, r"D:\Watch", r"E:\Archive").unwrap();
        assert_eq!(moved, 2);
        let ignored = list_ignored_paths(&conn, None).unwrap();
        assert_eq!(
            ignored,
            vec![
                r"D:\Watch2\c.txt".to_string(),
                r"E:\Archive\a.txt".to_string(),
                r"E:\Archive\sub\b.txt".to_string(),
            ]
        );

        // POSIX / macOS 斜杠路径（即便旧行 path_key 含正斜杠）也能正确迁移前缀
        conn.execute(
            "INSERT INTO ignored_paths (path_key, path) VALUES
             ('/var/folders/old/skip.tmp', '/var/folders/old/skip.tmp')",
            [],
        )
        .unwrap();
        let moved_posix =
            migrate_ignored_paths_prefix(&conn, "/var/folders/old", "/var/folders/new").unwrap();
        assert_eq!(moved_posix, 1);
        let ignored_after = list_ignored_paths(&conn, None).unwrap();
        assert!(
            ignored_after.contains(&"/var/folders/new/skip.tmp".to_string()),
            "POSIX 路径前缀应正确迁移：{ignored_after:?}"
        );
    }

    #[test]
    fn macos_app_bundle_events_collapse_to_single_app_entry() {
        let dir = std::env::temp_dir().join(format!("tl_watch_app_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let app = dir.join("Figma.app");
        let inner_bin = app.join("Contents").join("MacOS").join("Figma");
        let inner_plist = app.join("Contents").join("Info.plist");
        std::fs::create_dir_all(inner_bin.parent().unwrap()).unwrap();
        std::fs::write(&inner_bin, b"macho").unwrap();
        std::fs::write(&inner_plist, b"<plist/>").unwrap();

        let expanded = expand_event_paths(
            &dir,
            &[app.clone(), inner_bin, inner_plist],
            false,
        );
        assert_eq!(
            expanded,
            vec![app.to_string_lossy().to_string()],
            ".app 包及其内部 FSEvents 通知应折叠为单一 .app 应用条目"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn strip_root_prefix_handles_utf8_boundaries_and_verbatim_prefix() {
        // 多字节 UTF-8 落在 base_s.len() 字节边界中间时不得 panic
        assert_eq!(
            strip_root_prefix(Path::new(r"\\服务器\share\a.txt"), Path::new(r"C:\"), None),
            None
        );
        assert_eq!(
            strip_root_prefix(Path::new("中文/a.txt"), Path::new("/"), None),
            None
        );
        // Windows canonicalize 产生的 `\\?\` 扩展前缀应与普通通知路径正确匹配
        assert_eq!(
            strip_root_prefix(
                Path::new(r"D:\WatchDir\sub\item.txt"),
                Path::new(r"D:\LinkDir"),
                Some(Path::new(r"\\?\D:\WatchDir")),
            ),
            Some(std::path::PathBuf::from(if cfg!(windows) {
                r"sub\item.txt"
            } else {
                "sub/item.txt"
            }))
        );
        // 空根路径不得匹配任何绝对路径；多尾斜杠根路径（C:\\ / //）规范化后正常剥离
        assert_eq!(strip_root_prefix(Path::new("/a.txt"), Path::new(""), None), None);
        assert_eq!(
            strip_root_prefix(Path::new(r"c:\a.txt"), Path::new(r"C:\\"), None),
            Some(std::path::PathBuf::from("a.txt"))
        );
        assert_eq!(
            strip_root_prefix(Path::new("/a.txt"), Path::new("//"), None),
            Some(std::path::PathBuf::from("a.txt"))
        );
    }
}
