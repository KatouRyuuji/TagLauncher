use crate::models::{Item, ItemWithTags};
use crate::services::file_identity::{self, FileIdentity};
use crate::services::icon_service;
use crate::services::tag_service;
use rusqlite::{params, Connection, OptionalExtension};
use serde::{Deserialize, Serialize};
use std::collections::HashSet;
use std::ops::Deref;
use std::path::Path;
use tauri::AppHandle;

/// SELECT 查询中使用的列名常量
pub const ITEM_COLS: &str =
    "id, name, path, type, icon_path, created_at, last_used_at, is_favorite, is_missing, note, fs_created_at, fs_modified_at, hide_from_all, alias";

/// `items i` 别名前缀，供 JOIN 查询与 ITEM_COLS 对齐。
pub const ITEM_COLS_I: &str =
    "i.id, i.name, i.path, i.type, i.icon_path, i.created_at, i.last_used_at, i.is_favorite, i.is_missing, i.note, i.fs_created_at, i.fs_modified_at, i.hide_from_all, i.alias";

/// 默认排序：收藏优先 → 最近使用 → 名称
pub const ITEM_ORDER: &str = "is_favorite DESC, last_used_at DESC NULLS LAST, name";

/// 从数据库行映射为 Item
pub fn item_from_row(row: &rusqlite::Row) -> rusqlite::Result<Item> {
    let fav: i64 = row.get(7)?;
    let missing: i64 = row.get(8)?;
    Ok(Item {
        id: row.get(0)?,
        name: row.get(1)?,
        path: row.get(2)?,
        item_type: row.get(3)?,
        icon_path: row.get(4)?,
        auto_icon_path: None,
        created_at: row.get(5)?,
        last_used_at: row.get(6)?,
        is_favorite: fav != 0,
        is_missing: missing != 0,
        note: row.get(9)?,
        fs_created_at: row.get(10)?,
        fs_modified_at: row.get(11)?,
        hide_from_all: row.get::<_, i64>(12)? != 0,
        alias: row.get(13)?,
    })
}

/// 列表查询的行映射失败处理：不静默吞掉（对象会从列表悄悄消失且无从排查），
/// 记日志后跳过该行。供各列表/快照读取的 `.filter_map(...)` 统一使用。
pub(crate) fn skip_err_with_log<T>(ctx: &str) -> impl Fn(rusqlite::Result<T>) -> Option<T> + '_ {
    move |r| match r {
        Ok(v) => Some(v),
        Err(e) => {
            log::warn!("[{}] 行读取失败，已跳过: {}", ctx, e);
            None
        }
    }
}

/// 解析行中的文件身份（volume_serial + file_id 十六进制）。
fn row_identity(volume_serial: Option<i64>, file_id_hex: Option<String>) -> Option<FileIdentity> {
    let vs = volume_serial?;
    let fid = FileIdentity::parse_file_id_hex(&file_id_hex?)?;
    Some(FileIdentity {
        volume_serial: vs as u32,
        file_id: fid,
    })
}

/// 按 id 取回单个 Item。
pub(crate) fn select_item_by_id(conn: &Connection, id: i64) -> Result<Item, String> {
    let sql = format!("SELECT {} FROM items WHERE id = ?1", ITEM_COLS);
    conn.prepare_cached(&sql)
        .map_err(|e| e.to_string())?
        .query_row([id], item_from_row)
        .map_err(|e| e.to_string())
}

/// 图片扩展名（单一来源，供 detect_type 与 object_preview_service 共用）。
pub const IMAGE_EXTS: &[&str] = &[
    "png", "jpg", "jpeg", "webp", "bmp", "gif", "ico", "svg", "tif", "tiff", "avif", "heic", "heif",
];

/// 音频扩展名（单一来源，供 detect_type 与 object_preview_service 共用）。
pub const AUDIO_EXTS: &[&str] = &[
    "aac", "ape", "aiff", "aif", "afc", "aifc", "mp3", "mp2", "mp1", "wav", "wave", "wv", "opus",
    "flac", "ogg", "m4a", "m4b", "m4p", "m4r", "mpc", "mp+", "mpp", "spx",
];

/// 视频扩展名（单一来源，供 detect_type 与 object_preview_service 共用）。
/// 注意与音频的边界：m4a/m4b/m4p/m4r 归音频，m4v 归视频。
/// 不收 ".ts"：与 TypeScript 源文件同名，误判代价比漏判大（漏判仍可作为通用文件管理）。
pub const VIDEO_EXTS: &[&str] = &[
    "mp4", "m4v", "mkv", "avi", "mov", "wmv", "flv", "webm", "mpg", "mpeg", "mpe", "m2v",
    "3gp", "3g2", "mts", "m2ts", "vob", "rm", "rmvb", "asf", "divx", "ogv", "f4v", "mxf",
];

/// 文本扩展名（文档、配置与日志类纯文本；单一来源，供 detect_type 与 v020 迁移共用）。
/// 不收源代码扩展名。csv / json 留在文本，不归入 document。
pub const TEXT_EXTS: &[&str] = &[
    "txt", "md", "markdown", "json", "jsonc", "yaml", "yml", "toml", "ini", "cfg", "conf", "log",
    "csv", "tsv", "xml", "info", "nfo",
];

/// 办公/版式文档扩展名（单一来源，供 detect_type 与 v024 迁移共用）。
/// 与 TEXT_EXTS 互斥：纯文本不算文档。
pub const DOCUMENT_EXTS: &[&str] = &[
    "pdf", "doc", "docx", "xls", "xlsx", "ppt", "pptx",
    "odt", "ods", "odp", "rtf", "epub",
    "pages", "numbers", "key",
    "vsdx", "pub",
    "wps", "et", "dps",
];

/// 按（已小写的）扩展名归类为对象类型。不含目录判断——目录由调用方先行处理。
///
/// 未知扩展名归为 `"exe"`：启动统一走 ShellExecuteW("open")、**不依据 type 分支**，
/// 故这里 `"exe"` 的语义是「当作可用关联程序 shell 打开的通用文件」，而非"必为可执行程序"。
/// 该归类仅影响前端图标/分类展示，不影响启动正确性；新增类型需同步放宽 items.type
/// 的 CHECK 约束（见 v020、v024 迁移）。
/// 判断路径名称是否具有 macOS `.app` 应用程序包后缀（如 `/Applications/Safari.app`）。
/// `.app` 在磁盘上是目录结构，但在用户心智、启动（`open`）、图标提取与导入中都是单个可执行应用对象。
pub fn is_app_bundle_name_or_path(path: &Path) -> bool {
    path.extension()
        .and_then(|e| e.to_str())
        .is_some_and(|e| e.eq_ignore_ascii_case("app"))
}

pub fn classify_by_extension(ext: Option<&str>) -> &'static str {
    match ext {
        Some(e) if IMAGE_EXTS.contains(&e) => "image",
        Some(e) if AUDIO_EXTS.contains(&e) => "audio",
        Some(e) if VIDEO_EXTS.contains(&e) => "video",
        Some("exe") | Some("app") => "exe",
        Some("bat") | Some("cmd") | Some("sh") | Some("zsh") | Some("bash") | Some("command") => {
            "bat"
        }
        Some("ps1") => "ps1",
        Some(e) if TEXT_EXTS.contains(&e) => "text",
        Some(e) if DOCUMENT_EXTS.contains(&e) => "document",
        _ => "exe",
    }
}

/// 自动检测文件类型
pub fn detect_type(path: &str) -> &'static str {
    let p = Path::new(path);
    if p.is_dir() {
        if is_app_bundle_name_or_path(p) {
            return "exe";
        }
        return "folder";
    }
    classify_by_extension(
        p.extension()
            .and_then(|e| e.to_str())
            .map(|e| e.to_lowercase())
            .as_deref(),
    )
}

/// 从路径提取文件名
pub fn get_name(path: &str) -> String {
    Path::new(path)
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or(path)
        .to_string()
}

/// 领域边界规范化：先剥扩展前缀再做形态判别。
/// `\\?\C:\x` → `C:\x`，`\\?\UNC\srv\s` → `\\srv\s`（大小写不敏感），与 file_identity 口径一致。
pub fn normalize_user_path(path: &str) -> String {
    let p = path.trim();
    if let Some(rest) = strip_prefix_ci(p, r#"\\?\UNC\"#) {
        format!(r"\\{}", rest)
    } else if let Some(rest) = strip_prefix_ci(p, r#"\\?\"#) {
        rest.to_string()
    } else {
        p.to_string()
    }
}

/// 入库/重定位/重绑的统一路径规范化：
/// - 剥离 `\\?\` / `\\?\UNC\` 扩展前缀并去首尾空白；
/// - 去掉多余末尾分隔符（保留盘根 `X:\`、UNC 共享根 `\\srv\share\` 与 POSIX `/`），
///   保留内部既有分隔符形态以兼容既有子路径前缀替换契约；去重与比较层统一做斜杠与大小写无关匹配。
pub fn normalize_ingest_path(path: &str) -> String {
    let p = normalize_user_path(path);
    if p.is_empty() {
        return p;
    }
    let trimmed = p.trim_end_matches(['\\', '/']);
    if trimmed.is_empty() {
        return if p.starts_with('/') {
            "/".to_string()
        } else if p.starts_with('\\') {
            "\\".to_string()
        } else {
            String::new()
        };
    }
    let tb = trimmed.as_bytes();
    // 裸盘根 X:\ 或 X:/ 保留根分隔符；不带根分隔符的裸盘符 "X:" 按盘符相对路径保持原样由绝对路径校验拒绝
    if tb.len() == 2 && tb[0].is_ascii_alphabetic() && tb[1] == b':' {
        if let Some(&sep_byte) = p.as_bytes().get(2) {
            if sep_byte == b'/' || sep_byte == b'\\' {
                let sep = if sep_byte == b'/' { '/' } else { '\\' };
                return format!("{trimmed}{sep}");
            }
        }
        return trimmed.to_string();
    }
    // UNC 共享根 \\server\share\ 原带尾分隔符时保留
    if let Some(rest) = trimmed.strip_prefix(r"\\") {
        let segs = rest.split(['\\', '/']).filter(|s| !s.is_empty()).count();
        if segs <= 2 && p.ends_with(['\\', '/']) {
            return format!("{trimmed}\\");
        }
    }
    trimmed.to_string()
}

/// 磁盘条目在语义上是否为普通文件夹（macOS `.app` 应用包虽是目录但归属 `exe`）。
#[inline]
fn is_folder_on_disk(path: &str, is_dir: bool) -> bool {
    is_dir && !is_app_bundle_name_or_path(Path::new(path))
}

/// 既有记录类型与磁盘大类（普通文件夹 vs 文件/应用包）是否兼容：禁止跨大类静默自愈。
#[inline]
fn same_entry_kind(stored_type: &str, disk_is_folder: bool) -> bool {
    (stored_type == "folder") == disk_is_folder
}

/// 按路径查既有记录：优先命中未失效记录（`is_missing ASC, id ASC`），兼容大小写与历史库内混合正反斜杠写法差异。
fn find_existing_by_path(
    conn: &Connection,
    path: &str,
) -> Result<Option<(i64, String, Option<String>)>, String> {
    let sql = if cfg!(any(windows, target_os = "macos")) {
        "SELECT id, type, file_id FROM items WHERE path = ?1 COLLATE NOCASE ORDER BY is_missing ASC, id ASC LIMIT 1"
    } else {
        "SELECT id, type, file_id FROM items WHERE path = ?1 ORDER BY is_missing ASC, id ASC LIMIT 1"
    };
    let mut stmt = conn.prepare_cached(sql).map_err(|e| e.to_string())?;
    if let Some(hit) = stmt
        .query_row([path], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))
        .optional()
        .map_err(|e| e.to_string())?
    {
        return Ok(Some(hit));
    }
    // 兼容历史入库或混合正反斜杠路径（如 `C:\dir/sub\file.txt`）
    let unified = path.replace('/', "\\");
    let norm_sql = if cfg!(any(windows, target_os = "macos")) {
        "SELECT id, type, file_id FROM items WHERE replace(path, '/', '\\') = ?1 COLLATE NOCASE ORDER BY is_missing ASC, id ASC LIMIT 1"
    } else {
        "SELECT id, type, file_id FROM items WHERE replace(path, '/', '\\') = ?1 ORDER BY is_missing ASC, id ASC LIMIT 1"
    };
    let mut norm_stmt = conn.prepare_cached(norm_sql).map_err(|e| e.to_string())?;
    norm_stmt
        .query_row([unified.as_str()], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))
        .optional()
        .map_err(|e| e.to_string())
}

/// 检查 `(volume_serial, file_id)` 是否已归属库内其他对象（防止自愈/更新抢占另一条记录的身份）。
fn identity_owned_by_other(
    conn: &Connection,
    identity: FileIdentity,
    exclude_id: i64,
) -> Result<bool, String> {
    conn.prepare_cached(
        "SELECT EXISTS(SELECT 1 FROM items WHERE volume_serial = ?1 AND file_id = ?2 AND id != ?3)",
    )
    .map_err(|e| e.to_string())?
    .query_row(
        params![identity.volume_serial as i64, identity.file_id_hex(), exclude_id],
        |r| r.get(0),
    )
    .map_err(|e| e.to_string())
}

/// 文件夹重定位后同步指向旧路径或其子路径的关联文件柜 `folder_path`，避免外部改名/移动导致整柜变 missing。
/// 若目标路径已归属其他文件柜，跳过冲突行并记日志，避免整笔对账/重定位/改名因 UNIQUE 约束失败。
pub(crate) fn sync_linked_cabinets_for_moved_folder(
    conn: &Connection,
    old_path: &str,
    new_path: &str,
) -> Result<usize, String> {
    let old_norm = normalize_ingest_path(old_path).replace('/', "\\");
    let old_trimmed = old_norm.trim_end_matches('\\');
    if old_trimmed.is_empty() || old_trimmed.ends_with(':') {
        return Ok(0);
    }
    let new_norm = normalize_ingest_path(new_path);
    let new_trimmed = new_norm.trim_end_matches(['\\', '/']);
    let old_len = old_trimmed.chars().count() as i64;
    let targets: Vec<(i64, String)> = {
        let mut stmt = conn
            .prepare(
                "SELECT id, CASE \
                    WHEN lower(rtrim(replace(folder_path, '/', '\\'), '\\')) = lower(?3) THEN ?1 \
                    ELSE ?1 || substr(folder_path, ?2 + 1) \
                 END \
                 FROM cabinets \
                 WHERE folder_path IS NOT NULL AND ( \
                    lower(rtrim(replace(folder_path, '/', '\\'), '\\')) = lower(?3) OR \
                    (lower(substr(replace(folder_path, '/', '\\'), 1, ?2)) = lower(?3) \
                     AND substr(replace(folder_path, '/', '\\'), ?2 + 1, 1) = '\\') \
                 )",
            )
            .map_err(|e| e.to_string())?;
        let rows = stmt
            .query_map(params![new_trimmed, old_len, old_trimmed], |r| {
                Ok((r.get::<_, i64>(0)?, r.get::<_, String>(1)?))
            })
            .map_err(|e| e.to_string())?;
        rows.collect::<Result<Vec<_>, _>>()
            .map_err(|e| e.to_string())?
    };
    let mut updated = 0usize;
    for (cab_id, next_raw) in targets {
        let next_folder = crate::services::cabinet_service::normalize_folder(&next_raw);
        let conflict: bool = conn
            .query_row(
                "SELECT EXISTS(SELECT 1 FROM cabinets WHERE id != ?1 AND folder_path IS NOT NULL \
                 AND lower(replace(folder_path, '/', '\\')) = lower(replace(?2, '/', '\\')))",
                params![cab_id, &next_folder],
                |r| r.get(0),
            )
            .map_err(|e| e.to_string())?;
        if conflict {
            log::warn!(
                "[cabinets] 文件夹移动后目标路径 '{}' 已关联到其他文件柜，跳过同步文件柜 {}",
                next_folder,
                cab_id
            );
            continue;
        }
        updated += conn
            .execute(
                "UPDATE cabinets SET folder_path = ?1 WHERE id = ?2",
                params![next_folder, cab_id],
            )
            .map_err(|e| e.to_string())?;
    }
    Ok(updated)
}

fn strip_prefix_ci<'a>(s: &'a str, prefix: &str) -> Option<&'a str> {
    let plen = prefix.len();
    (s.len() >= plen && s.as_bytes()[..plen].eq_ignore_ascii_case(prefix.as_bytes())).then(|| &s[plen..])
}

/// 用户可见的普通文件系统路径形态（先规范化再判定，不依赖本机 Path::is_absolute）。
/// 拒绝 NT 设备路径、卷 GUID、回收站位置，避免把内部定位结果的 basename 写成显示名。
pub fn has_user_path_form(path: &str) -> bool {
    let p = normalize_user_path(path);
    if p.is_empty() || p.contains('\0') {
        return false;
    }
    let lower = p.to_ascii_lowercase();
    if lower.starts_with(r#"\device\"#) || lower.starts_with(r#"\\.\"#) {
        return false;
    }
    let sl = p.replace('/', "\\");
    let sl_lower = sl.to_ascii_lowercase();
    if sl_lower.starts_with("volume{") {
        return false;
    }
    if sl_lower.contains(r#"\$recycle.bin\"#)
        || sl_lower.ends_with(r#"\$recycle.bin"#)
        || sl_lower.contains(r#"\.trash\"#)
        || sl_lower.ends_with(r#"\.trash"#)
        || sl_lower.contains(r#"\.trashes\"#)
        || sl_lower.ends_with(r#"\.trashes"#)
        || sl_lower.contains(r#"\.local\share\trash\"#)
        || sl_lower.ends_with(r#"\.local\share\trash"#)
    {
        return false;
    }
    // 盘符路径：X:\...
    let b = sl.as_bytes();
    if b.len() >= 3 && b[0].is_ascii_alphabetic() && b[1] == b':' && b[2] == b'\\' {
        return true;
    }
    // UNC：\\server\share\...
    if sl.starts_with("\\\\") && !sl.starts_with("\\\\?") {
        let rest = &sl[2..];
        if !rest.is_empty() && !rest.starts_with('\\') && rest.contains('\\') {
            return true;
        }
    }
    // 非 Windows 单测用的 POSIX 绝对路径
    #[cfg(not(windows))]
    {
        if p.starts_with('/') && !p.starts_with("/proc/") {
            return true;
        }
    }
    false
}

/// 可持久化的重定位目标：规范化后形态合法且当前确实存在。返回应写入库的规范化路径。
pub fn accepted_relocate_path(path: &str) -> Option<String> {
    if !has_user_path_form(path) {
        return None;
    }
    let norm = normalize_ingest_path(path);
    if path_presence(&norm) == PathPresence::Present || path_presence(path) == PathPresence::Present {
        Some(norm)
    } else {
        None
    }
}

fn presence_of_candidate(path: &str) -> PathPresence {
    let a = path_presence(path);
    if a != PathPresence::Absent {
        return a;
    }
    let norm = normalize_user_path(path);
    if norm != path {
        path_presence(&norm)
    } else {
        a
    }
}

fn path_key_eq(a: &str, b: &str) -> bool {
    let n = |s: &str| {
        normalize_user_path(s)
            .replace('/', "\\")
            .trim_end_matches('\\')
            .to_ascii_lowercase()
    };
    n(a) == n(b)
}

/// 路径是否确定存在。`exists()` 会把权限/IO 错误也当成 false，不能用来标丢失。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PathPresence {
    Present,
    Absent,
    Indeterminate,
}

pub fn path_presence(path: &str) -> PathPresence {
    match std::fs::metadata(path).or_else(|_| std::fs::metadata(&normalize_user_path(path))) {
        Ok(_) => PathPresence::Present,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => PathPresence::Absent,
        Err(_) => PathPresence::Indeterminate,
    }
}

pub fn path_presence_from_io_kind(kind: std::io::ErrorKind) -> PathPresence {
    match kind {
        std::io::ErrorKind::NotFound => PathPresence::Absent,
        std::io::ErrorKind::PermissionDenied => PathPresence::Indeterminate,
        _ => PathPresence::Indeterminate,
    }
}

/// 单文件元数据（锁外预采集）：get_identity(FFI) / compute_signature(读文件) /
/// detect_type(文件系统) 是重 IO，与库写入分离后可在不持有全局 DB 锁时采集。
struct AddFileMeta {
    path: String,
    name: String,
    item_type: &'static str,
    identity: Option<FileIdentity>,
    sig: Option<file_identity::FileSignature>,
    times: FileTimes,
}

/// 文件系统（创建时间, 修改时间），Unix 秒；平台或文件系统不提供时为 None。
type FileTimes = (Option<i64>, Option<i64>);

fn unix_secs(time: std::io::Result<std::time::SystemTime>) -> Option<i64> {
    let secs = time.ok()?.duration_since(std::time::UNIX_EPOCH).ok()?.as_secs();
    i64::try_from(secs).ok()
}

fn file_times(meta: &std::fs::Metadata) -> FileTimes {
    (unix_secs(meta.created()), unix_secs(meta.modified()))
}

fn path_file_times(path: &str) -> FileTimes {
    std::fs::metadata(path).map(|m| file_times(&m)).unwrap_or((None, None))
}

/// 采集单文件元数据（优先走单句柄 `probe_path_fast`，把 6 次 stat/open 系统调用收敛为 1 次）。
fn collect_add_meta(path: &str) -> AddFileMeta {
    let norm = normalize_ingest_path(path);
    let path = norm.as_str();
    if let Some(probe) = file_identity::probe_path_fast(path) {
        let item_type = if probe.is_dir {
            if is_app_bundle_name_or_path(Path::new(path)) {
                "exe"
            } else {
                "folder"
            }
        } else {
            classify_by_extension(
                Path::new(path)
                    .extension()
                    .and_then(|e| e.to_str())
                    .map(|e| e.to_lowercase())
                    .as_deref(),
            )
        };
        let sig = if !probe.is_dir && !probe.is_cloud_placeholder && probe.size > 0 {
            file_identity::compute_signature(path)
        } else {
            None
        };
        return AddFileMeta {
            name: get_name(path),
            path: norm,
            item_type,
            identity: probe.identity,
            sig,
            times: (probe.fs_created_at, probe.fs_modified_at),
        };
    }
    AddFileMeta {
        name: get_name(path),
        item_type: detect_type(path),
        identity: file_identity::get_identity(path),
        sig: file_identity::compute_signature(path),
        times: path_file_times(path),
        path: norm,
    }
}

fn probe_import_entry(path: String) -> Result<AddFileMeta, AddItemFailure> {
    let norm = normalize_ingest_path(&path);
    if norm.is_empty() {
        return Err(AddItemFailure {
            path,
            error: "路径不能为空".to_string(),
        });
    }
    if !Path::new(&norm).is_absolute() {
        return Err(AddItemFailure {
            path,
            error: "路径必须是绝对路径".to_string(),
        });
    }
    if let Some(probe) = file_identity::probe_path_fast(&norm) {
        let item_type = if probe.is_dir {
            if is_app_bundle_name_or_path(Path::new(&norm)) {
                "exe"
            } else {
                "folder"
            }
        } else {
            classify_by_extension(
                Path::new(&norm)
                    .extension()
                    .and_then(|e| e.to_str())
                    .map(|e| e.to_lowercase())
                    .as_deref(),
            )
        };
        let sig = if !probe.is_dir && !probe.is_cloud_placeholder && probe.size > 0 {
            file_identity::compute_signature(&norm)
        } else {
            None
        };
        return Ok(AddFileMeta {
            name: get_name(&norm),
            path: norm,
            item_type,
            identity: probe.identity,
            sig,
            times: (probe.fs_created_at, probe.fs_modified_at),
        });
    }
    // 用 metadata（跟随符号链接）拒绝悬空符号链接，避免把失效链接误入库为存活对象
    if std::fs::metadata(&norm).is_err() {
        return Err(AddItemFailure {
            path,
            error: "路径不存在".to_string(),
        });
    }
    Ok(collect_add_meta(&norm))
}

/// 用预采集的元数据落库（单条与批量导入共用同一去重/冲突决策逻辑）。
/// 返回 (item, created)：created=false 表示命中既有记录的合并/重定位（导入反馈据此区分新旧）。
fn add_one_with_meta(conn: &Connection, meta: &AddFileMeta) -> Result<(Item, bool), String> {
    let path = meta.path.as_str();
    let identity = meta.identity;
    // 内容签名（仅文件有效）：用于跨盘兜底重定位，也用于身份命中时的二次校验。
    let sig = meta.sig;
    // 名称/类型已在锁外采集阶段算好（detect_type 含 FS IO），此处直接复用
    let name = meta.name.as_str();
    let item_type = meta.item_type;
    // 有效身份：默认取捕获到的身份；若另一路径仍有存活的同身份记录（硬链接或克隆盘卷号撞车），
    // 降级为无身份处理，避免劫持既有记录或撞上身份唯一索引。
    let mut effective_identity = identity;

    if let Some(idn) = identity {
        let existing: Option<(i64, String, String)> = conn
            .prepare_cached(
                "SELECT id, path, type FROM items WHERE volume_serial = ?1 AND file_id = ?2",
            )
            .map_err(|e| e.to_string())?
            .query_row(
                params![idn.volume_serial as i64, idn.file_id_hex()],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
            )
            .optional()
            .map_err(|e| e.to_string())?;

        if let Some((existing_id, existing_path, existing_type)) = existing {
            let same_path = path_key_eq(&existing_path, path);
            // 无论签名是否冲突，只要另一条物理路径仍在盘上存活（硬链接 / 同内容克隆盘 / 异内容克隆盘 / 目录或空文件撞车），
            // 均不得劫持既有记录的路径（避免监视目录内硬链接来回覆写乒乓）。
            if !same_path && path_presence(&existing_path) != PathPresence::Absent {
                effective_identity = None;
            } else {
                conn.execute(
                    "UPDATE items SET path = ?1, name = ?2, type = ?3, is_missing = 0, \
                     sig_size = ?4, sig_head = ?5, sig_tail = ?6, \
                     fs_created_at = COALESCE(?7, fs_created_at), \
                     fs_modified_at = COALESCE(?8, fs_modified_at) \
                     WHERE id = ?9",
                    params![
                        path,
                        name,
                        item_type,
                        sig.map(|s| s.size as i64),
                        sig.map(|s| s.head_hash as i64),
                        sig.map(|s| s.tail_hash as i64),
                        meta.times.0,
                        meta.times.1,
                        existing_id
                    ],
                )
                .map_err(|e| e.to_string())?;
                if !same_path && existing_type == "folder" && item_type == "folder" {
                    let _ = sync_linked_cabinets_for_moved_folder(conn, &existing_path, path);
                    let _ = crate::services::watch_service::migrate_ignored_paths_prefix(
                        conn,
                        &existing_path,
                        path,
                    );
                }
                return select_item_by_id(conn, existing_id).map(|item| (item, false));
            }
        }
    }

    // 身份查询未命中（含原地更新/原子保存换了 file_id、既有记录无身份、本次无身份或身份冲突降级）→ 按路径去重并自愈。
    if let Some((existing_id, existing_type, _efid)) = find_existing_by_path(conn, path)? {
        // 路径优先 + 身份自愈：同大类（文件对文件 / 文件夹对文件夹）时合并到既有记录，
        // 避免应用更新、原子保存或文件夹监视通知在同一路径造出无标签重复项。
        // 上方身份查询刚 miss，故写入 effective_identity 必不撞身份唯一索引。
        if same_entry_kind(&existing_type, item_type == "folder") {
            if let Some(idn) = effective_identity {
                conn.execute(
                    "UPDATE items SET path = ?1, name = ?2, type = ?3, is_missing = 0, \
                     volume_serial = ?4, file_id = ?5, \
                     sig_size = ?6, sig_head = ?7, sig_tail = ?8, \
                     fs_created_at = COALESCE(?9, fs_created_at), \
                     fs_modified_at = COALESCE(?10, fs_modified_at) \
                     WHERE id = ?11",
                    params![
                        path,
                        name,
                        item_type,
                        idn.volume_serial as i64,
                        idn.file_id_hex(),
                        sig.map(|s| s.size as i64),
                        sig.map(|s| s.head_hash as i64),
                        sig.map(|s| s.tail_hash as i64),
                        meta.times.0,
                        meta.times.1,
                        existing_id
                    ],
                )
                .map_err(|e| e.to_string())?;
            } else {
                conn.execute(
                    "UPDATE items SET path = ?1, name = ?2, type = ?3, is_missing = 0, \
                     sig_size = COALESCE(?4, sig_size), \
                     sig_head = COALESCE(?5, sig_head), \
                     sig_tail = COALESCE(?6, sig_tail), \
                     fs_created_at = COALESCE(?7, fs_created_at), \
                     fs_modified_at = COALESCE(?8, fs_modified_at) \
                     WHERE id = ?9",
                    params![
                        path,
                        name,
                        item_type,
                        sig.map(|s| s.size as i64),
                        sig.map(|s| s.head_hash as i64),
                        sig.map(|s| s.tail_hash as i64),
                        meta.times.0,
                        meta.times.1,
                        existing_id
                    ],
                )
                .map_err(|e| e.to_string())?;
            }
            return select_item_by_id(conn, existing_id).map(|item| (item, false));
        }
    }

    let (vol, fid) = match effective_identity {
        Some(i) => (Some(i.volume_serial as i64), Some(i.file_id_hex())),
        None => (None, None),
    };
    conn.prepare_cached(
        "INSERT INTO items (name, path, type, volume_serial, file_id, sig_size, sig_head, sig_tail, \
         fs_created_at, fs_modified_at) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10)",
    )
    .map_err(|e| e.to_string())?
    .execute(params![
            name,
            path,
            item_type,
            vol,
            fid,
            sig.map(|s| s.size as i64),
            sig.map(|s| s.head_hash as i64),
            sig.map(|s| s.tail_hash as i64),
            meta.times.0,
            meta.times.1
        ],
    )
    .map_err(|e| e.to_string())?;

    select_item_by_id(conn, conn.last_insert_rowid()).map(|item| (item, true))
}

/// 已持有独立连接时添加单个项目。
pub fn add_item(conn: &Connection, path: &str) -> Result<Item, String> {
    add_item_with(|| conn, path)
}

/// GUI 在文件探测和签名计算完成后才获取写锁。
pub(crate) fn add_item_with<C: Deref<Target = Connection>>(
    get_conn: impl FnOnce() -> C,
    path: &str,
) -> Result<Item, String> {
    crate::db::ensure_writes_allowed()?;
    if path.trim().is_empty() {
        return Err("路径不能为空".to_string());
    }
    let meta = collect_add_meta(path);
    let conn = get_conn();
    crate::db::ensure_writes_allowed()?;
    let (item, _) = add_one_with_meta(&conn, &meta)?;
    crate::services::watch_service::unignore_path(&conn, &meta.path)?;
    Ok(item)
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct AddItemsResult {
    pub items: Vec<Item>,
    pub failed: Vec<AddItemFailure>,
    /// 本批实际新建记录数（items 中其余为命中既有记录的合并/重定位），供导入反馈区分新旧
    pub created_count: usize,
}

#[derive(Serialize)]
pub struct AddItemFailure {
    pub path: String,
    pub error: String,
}

/// 导入落点：在同一事务里给新建项打 hide_from_all、入普通柜、追加直接标签。
/// 重复项不覆盖已有标签 / hide_from_all；新正选标签只追加；柜归属可叠加。
#[derive(Debug, Default, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AddItemsContext {
    #[serde(default)]
    pub hide_from_all_paths: Vec<String>,
    pub cabinet_id: Option<i64>,
    #[serde(default)]
    pub tag_ids: Vec<i64>,
}

fn path_key(path: &str) -> String {
    normalize_user_path(path)
        .replace('/', "\\")
        .trim_end_matches('\\')
        .to_lowercase()
}

fn fail_all_metas(metas: Vec<AddFileMeta>, failed: Vec<AddItemFailure>, error: String) -> AddItemsResult {
    AddItemsResult {
        items: Vec::new(),
        created_count: 0,
        failed: metas
            .into_iter()
            .map(|meta| AddItemFailure {
                path: meta.path,
                error: error.clone(),
            })
            .chain(failed)
            .collect(),
    }
}

/// 批量添加项目（逐条隔离失败，避免单条异常影响整批导入）。
/// 两段式与对账三段式同一取向：先在锁外逐文件采集元数据（get_identity FFI /
/// compute_signature 读文件 / detect_type 是重 IO），再进锁内单事务批量写库——
/// 重 IO 不再把全局 DB 锁持有整个导入过程。故入参是 &Database 而非连接。
pub fn add_items(db: &crate::db::Database, paths: Vec<String>) -> AddItemsResult {
    add_items_with_context(db, paths, AddItemsContext::default())
}

pub fn add_items_with_context(
    db: &crate::db::Database,
    paths: Vec<String>,
    context: AddItemsContext,
) -> AddItemsResult {
    // 写入冻结窗口：整批按失败返回，给出统一文案
    if let Err(error) = crate::db::ensure_writes_allowed() {
        return AddItemsResult {
            items: Vec::new(),
            created_count: 0,
            failed: paths
                .into_iter()
                .map(|path| AddItemFailure {
                    path,
                    error: error.clone(),
                })
                .collect(),
        };
    }

    // ① 锁外并行采集（批量导入 ≥ 8 条时启用最多 8 路工作线程并发采样文件身份与首尾哈希，严格保持输入顺序）
    let probed_results: Vec<Result<AddFileMeta, AddItemFailure>> = if paths.len() < 8 {
        paths.into_iter().map(probe_import_entry).collect()
    } else {
        let workers = std::thread::available_parallelism()
            .map(|n| n.get().clamp(2, 8))
            .unwrap_or(4)
            .min(paths.len());
        let chunk_size = paths.len().div_ceil(workers);
        std::thread::scope(|scope| {
            let mut handles = Vec::with_capacity(workers);
            for chunk in paths.chunks(chunk_size) {
                handles.push(scope.spawn(move || {
                    chunk
                        .iter()
                        .cloned()
                        .map(probe_import_entry)
                        .collect::<Vec<_>>()
                }));
            }
            let mut merged = Vec::with_capacity(paths.len());
            for h in handles {
                if let Ok(part) = h.join() {
                    merged.extend(part);
                }
            }
            merged
        })
    };
    let mut metas = Vec::with_capacity(probed_results.len());
    let mut failed = Vec::new();
    for res in probed_results {
        match res {
            Ok(m) => metas.push(m),
            Err(f) => failed.push(f),
        }
    }

    // ② 锁内单事务批量写库
    let conn = db.get_conn();
    let mut items = Vec::new();
    let tx = match crate::db::write_tx(&conn) {
        Ok(tx) => tx,
        Err(error) => {
            let error = error.to_string();
            return AddItemsResult {
                items,
                created_count: 0,
                failed: metas
                    .into_iter()
                    .map(|meta| AddItemFailure {
                        path: meta.path,
                        error: error.clone(),
                    })
                    .chain(failed)
                    .collect(),
            };
        }
    };

    if let Some(cabinet_id) = context.cabinet_id {
        match tx.query_row(
            "SELECT folder_path FROM cabinets WHERE id = ?1",
            [cabinet_id],
            |r| r.get::<_, Option<String>>(0),
        ) {
            Ok(Some(_)) => {
                return fail_all_metas(metas, failed, "关联文件夹的文件柜内容由文件夹决定".to_string());
            }
            Ok(None) => {}
            Err(rusqlite::Error::QueryReturnedNoRows) => {
                return fail_all_metas(
                    metas,
                    failed,
                    format!("文件柜不存在（id {cabinet_id}），可能已被删除"),
                );
            }
            Err(error) => {
                return fail_all_metas(metas, failed, error.to_string());
            }
        }
    }

    let tag_ids = match tag_service::existing_ids(&tx, "tags", &context.tag_ids) {
        Ok(ids) => ids,
        Err(error) => return fail_all_metas(metas, failed, error),
    };

    let hide_keys: HashSet<String> = context
        .hide_from_all_paths
        .iter()
        .map(|path| path_key(path))
        .collect();

    let mut created_count = 0usize;
    for meta in &metas {
        if let Err(error) = tx.execute_batch("SAVEPOINT item_add") {
            failed.push(AddItemFailure {
                path: meta.path.clone(),
                error: error.to_string(),
            });
            continue;
        }
        let placed = add_one_with_meta(&tx, meta)
            .and_then(|added| {
                crate::services::watch_service::unignore_path(&tx, &meta.path).map(|_| added)
            })
            .and_then(|(mut item, created)| {
                if created && hide_keys.contains(&path_key(&item.path)) {
                    tx.execute(
                        "UPDATE items SET hide_from_all = 1 WHERE id = ?1",
                        [item.id],
                    )
                    .map_err(|e| e.to_string())?;
                    item.hide_from_all = true;
                }
                if let Some(cabinet_id) = context.cabinet_id {
                    tx.execute(
                        "INSERT OR IGNORE INTO cabinet_items (cabinet_id, item_id) VALUES (?1, ?2)",
                        params![cabinet_id, item.id],
                    )
                    .map_err(|e| e.to_string())?;
                }
                if !tag_ids.is_empty() {
                    tag_service::add_item_tags_keep_existing(&tx, item.id, &tag_ids)?;
                }
                Ok((item, created))
            });
        match placed {
            Ok((item, created)) => {
                if let Err(error) = tx.execute_batch("RELEASE item_add") {
                    failed.push(AddItemFailure {
                        path: meta.path.clone(),
                        error: error.to_string(),
                    });
                    continue;
                }
                if created {
                    created_count += 1;
                }
                items.push(item);
            }
            Err(error) => {
                let _ = tx.execute_batch("ROLLBACK TO SAVEPOINT item_add");
                let _ = tx.execute_batch("RELEASE item_add");
                failed.push(AddItemFailure {
                    path: meta.path.clone(),
                    error,
                });
            }
        }
    }

    if let Err(error) = tx.commit() {
        // 整批回滚场景：之前逐项校验失败的（本就非法）保留原始错误，
        // 而原本成功却被回滚的项加上"批量回滚: "前缀，便于前端区分两类失败。
        return AddItemsResult {
            items: Vec::new(),
            created_count: 0,
            failed: failed
                .into_iter()
                .chain(items.into_iter().map(|item| AddItemFailure {
                    path: item.path,
                    error: format!("批量回滚: {}", error),
                }))
                .collect(),
        };
    }

    AddItemsResult {
        items,
        failed,
        created_count,
    }
}

/// SQL `IN (...)` 占位符分块大小（供各分块查询/写入复用，
/// 避免超过 SQLite 变量数上限；大批量选择/删除时按块执行）。
pub(crate) const IN_CHUNK: usize = 500;

/// 批量删除项目：按 IN_CHUNK 分块，多块包在单事务里保持整体原子。
/// 位于监视目录下的对象同时记入忽略名单，之后补扫不再把它导回库里；被忽略文件夹之下的已入库对象一并移出。
pub fn remove_items(conn: &Connection, ids: &[i64]) -> Result<(), String> {
    delete_items(conn, ids, true)
}

fn delete_items(conn: &Connection, ids: &[i64], ignore_watched: bool) -> Result<(), String> {
    crate::db::ensure_writes_allowed()?;
    if ids.is_empty() {
        return Ok(());
    }
    let tx = crate::db::write_tx(&conn).map_err(|e| e.to_string())?;
    let mut all_ids = ids.to_vec();
    if ignore_watched {
        all_ids.extend(crate::services::watch_service::ignore_removed_items(&tx, ids)?);
    }
    for chunk in all_ids.chunks(IN_CHUNK) {
        let placeholders = chunk.iter().map(|_| "?").collect::<Vec<_>>().join(",");
        let sql = format!("DELETE FROM items WHERE id IN ({})", placeholders);
        let params = chunk
            .iter()
            .map(|id| id as &dyn rusqlite::ToSql)
            .collect::<Vec<_>>();
        tx.execute(&sql, params.as_slice())
            .map_err(|e| e.to_string())?;
    }
    tx.commit().map_err(|e| e.to_string())?;
    Ok(())
}

/// 删除项目
pub fn remove_item(conn: &Connection, id: i64) -> Result<(), String> {
    remove_items(conn, &[id])
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct RemoveItemsAndFilesResult {
    pub removed_ids: Vec<i64>,
    pub failed: Vec<RemoveFileFailure>,
}

#[derive(Serialize)]
pub struct RemoveFileFailure {
    pub id: i64,
    pub path: String,
    pub error: String,
}

/// 先在短锁内读取待回收对象路径，锁外执行系统回收站操作，最后再持短锁删除已成功回收的记录，
/// 避免漫长的 COM / osascript 回收操作全程阻塞全局数据库写锁。
pub fn remove_items_and_files_db(
    db: &crate::db::Database,
    ids: &[i64],
) -> Result<RemoveItemsAndFilesResult, String> {
    crate::db::ensure_writes_allowed()?;
    if ids.is_empty() {
        return Ok(RemoveItemsAndFilesResult {
            removed_ids: Vec::new(),
            failed: Vec::new(),
        });
    }

    let targets = {
        let guard = db.query_conn()?;
        load_id_path_pairs(guard.conn(), ids)?
    };

    let mut recycled = Vec::new();
    let mut failed = Vec::new();
    for (id, path) in targets {
        crate::db::ensure_writes_allowed()?;
        if crate::lifecycle::is_shutting_down() {
            return Err("应用正在退出，已取消删除本地文件".to_string());
        }
        // 防止原路径已被库内另一对象占用时误把无关对象的本地文件送进回收站。
        if let Some(live_id) = file_identity::get_identity(&path) {
            let owned_by_other = db
                .query_conn()
                .ok()
                .and_then(|ro| identity_owned_by_other(ro.conn(), live_id, id).ok())
                .unwrap_or(false);
            if owned_by_other {
                failed.push(RemoveFileFailure {
                    id,
                    path,
                    error: "该路径当前指向库内另一个对象，已取消删除本地文件以免误删".to_string(),
                });
                continue;
            }
        }
        match crate::services::recycle_bin::move_to_recycle_bin(&path) {
            Ok(()) => recycled.push((id, path)),
            Err(error) => failed.push(RemoveFileFailure { id, path, error }),
        }
    }

    let mut removed_ids = Vec::new();
    if !recycled.is_empty() {
        let conn = db.get_conn();
        crate::db::ensure_writes_allowed()?;
        let tx = crate::db::write_tx(&conn).map_err(|e| e.to_string())?;
        // CAS 校验路径未在锁外回收期间被并发重命名/重定位改走，防止误删新路径对应的库记录。
        {
            let mut stmt = tx
                .prepare("DELETE FROM items WHERE id = ?1 AND path = ?2")
                .map_err(|e| e.to_string())?;
            for (id, path) in recycled {
                let affected = stmt
                    .execute(rusqlite::params![id, &path])
                    .map_err(|e| e.to_string())?;
                if affected == 1 {
                    removed_ids.push(id);
                } else {
                    let still_exists: bool = tx
                        .query_row("SELECT 1 FROM items WHERE id = ?1", [id], |_| Ok(()))
                        .is_ok();
                    if still_exists {
                        failed.push(RemoveFileFailure {
                            id,
                            path,
                            error: "对象在删除过程中路径已变更，已保留库记录".to_string(),
                        });
                    }
                }
            }
        }
        tx.commit().map_err(|e| e.to_string())?;
    }

    Ok(RemoveItemsAndFilesResult { removed_ids, failed })
}

fn load_id_path_pairs(conn: &Connection, ids: &[i64]) -> Result<Vec<(i64, String)>, String> {
    let mut seen = std::collections::HashSet::with_capacity(ids.len());
    let unique_ids: Vec<i64> = ids.iter().copied().filter(|id| seen.insert(*id)).collect();
    let mut targets = Vec::new();
    for chunk in unique_ids.chunks(IN_CHUNK) {
        let placeholders = chunk.iter().map(|_| "?").collect::<Vec<_>>().join(",");
        let sql = format!("SELECT id, path FROM items WHERE id IN ({placeholders})");
        let mut stmt = conn.prepare(&sql).map_err(|e| e.to_string())?;
        let params = chunk
            .iter()
            .map(|id| id as &dyn rusqlite::ToSql)
            .collect::<Vec<_>>();
        let rows = stmt
            .query_map(params.as_slice(), |row| {
                Ok((row.get::<_, i64>(0)?, row.get::<_, String>(1)?))
            })
            .map_err(|e| e.to_string())?;
        for row in rows {
            targets.push(row.map_err(|e| e.to_string())?);
        }
    }
    Ok(targets)
}

/// 先把仍存在的源文件/文件夹移到回收站，成功（或源已不在）后再出库。
/// 回收站失败的条目保留库记录，避免「盘上还在、库里没了」。
pub fn remove_items_and_files(conn: &Connection, ids: &[i64]) -> Result<RemoveItemsAndFilesResult, String> {
    crate::db::ensure_writes_allowed()?;
    if ids.is_empty() {
        return Ok(RemoveItemsAndFilesResult {
            removed_ids: Vec::new(),
            failed: Vec::new(),
        });
    }

    let targets = load_id_path_pairs(conn, ids)?;

    let mut removed_ids = Vec::new();
    let mut failed = Vec::new();
    for (id, path) in targets {
        if let Some(live_id) = file_identity::get_identity(&path) {
            if identity_owned_by_other(conn, live_id, id).unwrap_or(false) {
                failed.push(RemoveFileFailure {
                    id,
                    path,
                    error: "该路径当前指向库内另一个对象，已取消删除本地文件以免误删".to_string(),
                });
                continue;
            }
        }
        match crate::services::recycle_bin::move_to_recycle_bin(&path) {
            Ok(()) => removed_ids.push(id),
            Err(error) => failed.push(RemoveFileFailure { id, path, error }),
        }
    }

    if !removed_ids.is_empty() {
        delete_items(conn, &removed_ids, false)?;
    }

    Ok(RemoveItemsAndFilesResult { removed_ids, failed })
}

/// 更新项目缩略图
pub fn update_item_icon(
    conn: &Connection,
    item_id: i64,
    icon_path: Option<String>,
) -> Result<(), String> {
    crate::db::ensure_writes_allowed()?;
    let normalized = icon_path.and_then(|p| {
        let trimmed = p.trim();
        if trimmed.is_empty() {
            None
        } else {
            Some(trimmed.to_string())
        }
    });

    let affected = conn
        .execute(
            "UPDATE items SET icon_path = ?1 WHERE id = ?2",
            params![normalized, item_id],
        )
        .map_err(|e| e.to_string())?;

    if affected == 0 {
        return Err(format!("Item {} not found", item_id));
    }
    Ok(())
}

/// 获取所有项目（含标签，不含自动图标）。
/// 自动图标涉及文件系统/PowerShell IO，由调用方在释放 DB 锁后用 fill_visuals 补齐，
/// 避免在持有 DB 锁期间串行执行重 IO 阻塞其它命令。
pub fn get_items(conn: &Connection) -> Result<Vec<ItemWithTags>, String> {
    let sql = format!("SELECT {} FROM items ORDER BY {}", ITEM_COLS, ITEM_ORDER);
    let mut stmt = conn.prepare(&sql).map_err(|e| e.to_string())?;

    let items: Vec<Item> = stmt
        .query_map([], item_from_row)
        .map_err(|e| e.to_string())?
        .filter_map(skip_err_with_log("get_items"))
        .collect();

    tag_service::items_with_tags(conn, items)
}

/// 按默认顺序限量获取前 `limit` 个项目（供 `tl list --limit` 避免在 50k 对象库上全表水合后再截断）。
pub fn get_items_limited(conn: &Connection, limit: usize) -> Result<Vec<ItemWithTags>, String> {
    if limit == 0 {
        return Ok(Vec::new());
    }
    let sql = format!(
        "SELECT {} FROM items ORDER BY {} LIMIT ?1",
        ITEM_COLS, ITEM_ORDER
    );
    let mut stmt = conn.prepare(&sql).map_err(|e| e.to_string())?;
    let items: Vec<Item> = stmt
        .query_map([limit as i64], item_from_row)
        .map_err(|e| e.to_string())?
        .filter_map(skip_err_with_log("get_items_limited"))
        .collect();

    tag_service::items_with_tags(conn, items)
}

/// 在锁外为列表补齐自动可视路径（图标/封面）。
pub fn fill_visuals(app: &AppHandle, items: &mut [ItemWithTags]) {
    for iwt in items.iter_mut() {
        icon_service::fill_item_visual(app, &mut iwt.item);
    }
}

/// 获取单个项目（含标签，不含自动图标）。
/// 自动图标涉及文件系统/PowerShell IO，由调用方在释放 DB 锁后用 fill_visuals 补齐，
/// 避免在持有 DB 锁期间串行执行重 IO 阻塞其它命令（与 get_items 一致）。
pub fn get_item(conn: &Connection, id: i64) -> Result<ItemWithTags, String> {
    let sql = format!("SELECT {} FROM items WHERE id = ?1", ITEM_COLS);
    let mut stmt = conn.prepare(&sql).map_err(|e| e.to_string())?;
    let item = stmt.query_row([id], item_from_row).map_err(|e| match e {
        rusqlite::Error::QueryReturnedNoRows => format!("Item {} not found", id),
        other => other.to_string(),
    })?;

    // items_with_tags 输出与输入等长：单个输入必产出单个输出
    Ok(tag_service::items_with_tags(conn, vec![item])?
        .into_iter()
        .next()
        .expect("items_with_tags 输出与输入等长"))
}

/// 按默认排序（ITEM_ORDER：收藏优先 → 最近使用 DESC(NULLS LAST) → 名称）在内存中排序。
/// 分块查询后各块内部有序但整体无序，需在此统一重排以保持与单条 SQL ORDER BY 一致的顺序。
/// last_used_at 为 SQLite DATETIME 文本（ISO 格式），字节序比较与 SQLite 默认 BINARY 排序一致。
fn sort_items_by_default_order(items: &mut [Item]) {
    items.sort_by(|a, b| {
        // is_favorite DESC（true 在前）
        b.is_favorite
            .cmp(&a.is_favorite)
            // last_used_at DESC NULLS LAST
            .then_with(|| match (&a.last_used_at, &b.last_used_at) {
                (Some(x), Some(y)) => y.cmp(x),
                (Some(_), None) => std::cmp::Ordering::Less,
                (None, Some(_)) => std::cmp::Ordering::Greater,
                (None, None) => std::cmp::Ordering::Equal,
            })
            // name ASC
            .then_with(|| a.name.cmp(&b.name))
    });
}

/// 批量获取指定项目（含标签，不含自动图标）。图标由调用方在锁外用 fill_visuals 补齐。
/// id 列表按 IN_CHUNK 分块查询后在内存里按默认顺序重排。
pub fn get_items_by_ids(conn: &Connection, ids: &[i64]) -> Result<Vec<ItemWithTags>, String> {
    if ids.is_empty() {
        return Ok(Vec::new());
    }

    let mut unique_ids = ids.to_vec();
    unique_ids.sort_unstable();
    unique_ids.dedup();

    let mut items: Vec<Item> = Vec::with_capacity(unique_ids.len());
    for chunk in unique_ids.chunks(IN_CHUNK) {
        let placeholders = chunk.iter().map(|_| "?").collect::<Vec<_>>().join(",");
        let sql = format!("SELECT {} FROM items WHERE id IN ({})", ITEM_COLS, placeholders);
        let mut stmt = conn.prepare(&sql).map_err(|e| e.to_string())?;
        let params = chunk
            .iter()
            .map(|id| id as &dyn rusqlite::ToSql)
            .collect::<Vec<_>>();
        let chunk_items = stmt
            .query_map(params.as_slice(), item_from_row)
            .map_err(|e| e.to_string())?
            .filter_map(skip_err_with_log("get_items_by_ids"));
        items.extend(chunk_items);
    }
    sort_items_by_default_order(&mut items);

    tag_service::items_with_tags(conn, items)
}

/// 切换收藏状态
pub fn toggle_favorite(conn: &Connection, id: i64) -> Result<bool, String> {
    crate::db::ensure_writes_allowed()?;
    // UPDATE ... RETURNING 一次完成翻转并取回新值（省去二次 SELECT 往返）。
    // id 不存在时 RETURNING 无行返回：映射为友好文案，不把裸 rusqlite 错误抛给前端。
    let new_val: i64 = conn
        .query_row(
            "UPDATE items SET is_favorite = CASE WHEN is_favorite = 0 THEN 1 ELSE 0 END \
             WHERE id = ?1 RETURNING is_favorite",
            [id],
            |r| r.get(0),
        )
        .map_err(|e| match e {
            rusqlite::Error::QueryReturnedNoRows => format!("对象不存在（id {}），可能已被删除", id),
            other => other.to_string(),
        })?;

    Ok(new_val != 0)
}

/// 备注上限（按字符计）。
pub const NOTE_MAX_CHARS: usize = 2000;

/// 设置对象备注：首尾空白去除后为空则存 NULL；超过上限直接报错，不截断。
pub fn set_item_note(conn: &Connection, id: i64, note: &str) -> Result<(), String> {
    crate::db::ensure_writes_allowed()?;
    let trimmed = note.trim();
    let len = trimmed.chars().count();
    if len > NOTE_MAX_CHARS {
        return Err(format!("备注最多 {} 字，当前 {} 字", NOTE_MAX_CHARS, len));
    }
    let value = if trimmed.is_empty() { None } else { Some(trimmed) };
    let changed = conn
        .execute("UPDATE items SET note = ?1 WHERE id = ?2", params![value, id])
        .map_err(|e| e.to_string())?;
    if changed == 0 {
        return Err(format!("对象不存在（id {}），可能已被删除", id));
    }
    Ok(())
}

/// 显示别名上限（按字符计）。
pub const ALIAS_MAX_CHARS: usize = 120;

/// 设置对象显示别名（F07）：只写 `alias` 列，不改磁盘、不改 `name`/`path`。
/// 首尾空白去除后为空则清除（存 NULL）；超长或含换行等控制字符报错，不截断。
pub fn set_item_alias(conn: &Connection, id: i64, alias: &str) -> Result<(), String> {
    crate::db::ensure_writes_allowed()?;
    let trimmed = alias.trim();
    let len = trimmed.chars().count();
    if len > ALIAS_MAX_CHARS {
        return Err(format!("别名最多 {} 字，当前 {} 字", ALIAS_MAX_CHARS, len));
    }
    if trimmed.chars().any(char::is_control) {
        return Err("别名不能包含换行或控制字符".to_string());
    }
    let value = if trimmed.is_empty() { None } else { Some(trimmed) };
    let changed = conn
        .execute("UPDATE items SET alias = ?1 WHERE id = ?2", params![value, id])
        .map_err(|e| e.to_string())?;
    if changed == 0 {
        return Err(format!("对象不存在（id {}），可能已被删除", id));
    }
    Ok(())
}

/// 设置键：值为 "1" 时应用正常退出时清除最近使用。
pub const CLEAR_RECENT_ON_EXIT_KEY: &str = "recent.clear_on_exit";

/// 清除全部对象的最近使用时间，返回清除条数。
pub fn clear_recent(conn: &Connection) -> Result<usize, String> {
    crate::db::ensure_writes_allowed()?;
    conn.execute(
        "UPDATE items SET last_used_at = NULL WHERE last_used_at IS NOT NULL",
        [],
    )
    .map_err(|e| e.to_string())
}

/// 批量设置收藏状态（按 IN_CHUNK 分块多条 IN 语句 + 单事务，整体原子、幂等）。
/// 批量收藏的热路径：避免逐项 toggle 的 2M 次 IPC 往返。
pub fn set_favorites(conn: &Connection, ids: &[i64], favorite: bool) -> Result<(), String> {
    crate::db::ensure_writes_allowed()?;
    if ids.is_empty() {
        return Ok(());
    }
    let val = if favorite { 1 } else { 0 };
    let tx = crate::db::write_tx(&conn).map_err(|e| e.to_string())?;
    for chunk in ids.chunks(IN_CHUNK) {
        let placeholders = chunk.iter().map(|_| "?").collect::<Vec<_>>().join(",");
        let sql = format!(
            "UPDATE items SET is_favorite = {} WHERE id IN ({})",
            val, placeholders
        );
        let mut params: Vec<&dyn rusqlite::ToSql> = Vec::with_capacity(chunk.len());
        for id in chunk {
            params.push(id);
        }
        tx.execute(&sql, params.as_slice())
            .map_err(|e| e.to_string())?;
    }
    tx.commit().map_err(|e| e.to_string())?;
    Ok(())
}

/// 惰性对账：刷新时检测每个对象的文件是否仍在原路径，
/// - 在原路径 → 视为有效；缺身份则回填文件ID；曾失效则清除失效标记。
/// - 不在原路径但有文件ID → 用文件ID重定位（同盘移动/重命名），成功则更新 path/name，失败标记失效。
/// - 不在原路径且无文件ID → 标记失效。
/// 仅断裂的对象才走 FFI 重定位，常规刷新只做一次廉价的 exists() 检查。
///
/// 对账拆为三段以便把重 IO 移出全局 DB 锁（避免持锁期间逐对象串行执行文件系统/FFI IO
/// 阻塞其它命令）：① `read_reconcile_snapshot` 锁内取快照 → ② `plan_reconcile` 锁外做
/// exists()/FFI/签名等重 IO 生成写入计划 → ③ `apply_reconcile` 锁内批量回写。
/// 本函数按顺序串起三段，供测试与不需要锁外化的调用方使用；两个列表刷新热路径
/// （get_items / get_cabinet_items）均由命令层分段调用以在重 IO 期间释放锁。
/// 三段合并与内联版本对数据库的最终效果完全一致。
// 保留为便捷入口（当前仅对账回归测试直接调用；命令层已全部走分段），标 allow 避免 dead_code 告警。
#[allow(dead_code)]
pub fn reconcile_items(conn: &Connection) -> Result<(), String> {
    let rows = read_reconcile_snapshot(conn)?;
    let writes = plan_reconcile(rows);
    let _ = apply_reconcile(conn, &writes)?;
    Ok(())
}

/// 实际落库计数：以受影响行数而非计划长度为准，避免冲突回填或过期 CAS 触发虚假刷新风暴。
#[derive(Debug, Default, Clone, Copy)]
pub struct ApplyReconcileCounts {
    pub applied: usize,
    pub marked_missing: usize,
    pub relocated: usize,
    pub cleared: usize,
    pub healed: usize,
    /// 是否有监视根（watch_roots）在本次对账中重定位或恢复/失效，需要重载 FolderWatchHub。
    pub watch_affected: bool,
}

impl ApplyReconcileCounts {
    pub fn merge(&mut self, other: Self) {
        self.applied += other.applied;
        self.marked_missing += other.marked_missing;
        self.relocated += other.relocated;
        self.cleared += other.cleared;
        self.healed += other.healed;
        self.watch_affected |= other.watch_affected;
    }
}

/// 对账快照行（锁内一次性读出，随后据此在锁外做重 IO）。
pub struct ReconcileRow {
    id: i64,
    path: String,
    item_type: String,
    volume_serial: Option<i64>,
    file_id: Option<String>,
    is_missing: i64,
    sig_size: Option<i64>,
    fs_created_at: Option<i64>,
    fs_modified_at: Option<i64>,
}

impl ReconcileRow {
    pub fn path(&self) -> &str {
        &self.path
    }
}

/// 计划生成时的行快照（path + is_missing）：回写时与当前行比对，不一致说明
/// 用户在对账窗口内重新拖入/移动过该对象，跳过本条过期写入（防止旧计划覆盖新状态）。
#[derive(Clone)]
pub struct ReconcileGuard {
    path: String,
    is_missing: i64,
}

/// 对账写入项：锁外 IO 阶段生成的写入计划，锁内批量原子回写。
pub enum ReconcileWrite {
    /// 回填文件身份（卷序列号 + 文件ID）。
    BackfillIdentity { id: i64, volume_serial: i64, file_id: String, expected: ReconcileGuard },
    /// 路径优先 + 身份自愈：原路径文件被原地更新/原子保存换了 file_id，刷新身份、类型、签名与时间并清失效标记。
    HealIdentity {
        id: i64,
        volume_serial: i64,
        file_id: String,
        new_type: &'static str,
        new_sig: Option<(i64, i64, i64)>,
        new_times: FileTimes,
        expected: ReconcileGuard,
    },
    /// 惰性回填内容签名（大小 + 首/尾哈希）。
    BackfillSignature { id: i64, size: i64, head: i64, tail: i64, expected: ReconcileGuard },
    /// 文件在原路径且曾失效 → 清除失效标记。
    ClearMissing { id: i64, expected: ReconcileGuard },
    /// 按文件ID重定位到新路径并清除失效标记（new_type / new_sig / new_times 在锁外 IO 阶段预计算）。
    Relocate {
        id: i64,
        new_path: String,
        new_name: String,
        new_type: &'static str,
        new_sig: Option<(i64, i64, i64)>,
        new_times: FileTimes,
        expected: ReconcileGuard,
    },
    /// 文件系统创建 / 修改时间与快照不一致 → 回写当前值。
    FileTimes { id: i64, created: Option<i64>, modified: Option<i64>, expected: ReconcileGuard },
    /// 文件找不到 → 标记失效。
    MarkMissing { id: i64, expected: ReconcileGuard },
}

/// 【对账·第一段】锁内一次性读出对账所需快照（不做任何文件 IO）。
pub fn read_reconcile_snapshot(conn: &Connection) -> Result<Vec<ReconcileRow>, String> {
    read_reconcile_scope(conn, None)
}

/// 文件柜切换仅核对当前柜的对象（含全部子孙柜成员，与父柜默认视图一致）。
pub fn read_cabinet_reconcile_snapshot(conn: &Connection, cabinet_id: i64) -> Result<Vec<ReconcileRow>, String> {
    read_reconcile_scope(conn, Some(cabinet_id))
}

fn read_reconcile_scope(conn: &Connection, cabinet_id: Option<i64>) -> Result<Vec<ReconcileRow>, String> {
    if let Some(cid) = cabinet_id {
        let (member_ids, _) = crate::services::cabinet_service::cabinet_member_ids(conn, cid, true)?;
        if member_ids.is_empty() {
            return Ok(Vec::new());
        }
        let mut out = Vec::with_capacity(member_ids.len());
        for chunk in member_ids.chunks(IN_CHUNK) {
            let placeholders = chunk.iter().map(|_| "?").collect::<Vec<_>>().join(",");
            let sql = format!(
                "SELECT id, path, COALESCE(type, 'exe'), volume_serial, file_id, is_missing, sig_size, fs_created_at, fs_modified_at \
                 FROM items WHERE id IN ({placeholders})"
            );
            let mut stmt = conn.prepare(&sql).map_err(|e| e.to_string())?;
            let params: Vec<&dyn rusqlite::ToSql> =
                chunk.iter().map(|id| id as &dyn rusqlite::ToSql).collect();
            let mapped = stmt
                .query_map(params.as_slice(), |r| {
                    Ok(ReconcileRow {
                        id: r.get(0)?,
                        path: r.get(1)?,
                        item_type: r.get(2)?,
                        volume_serial: r.get(3)?,
                        file_id: r.get(4)?,
                        is_missing: r.get(5)?,
                        sig_size: r.get(6)?,
                        fs_created_at: r.get(7)?,
                        fs_modified_at: r.get(8)?,
                    })
                })
                .map_err(|e| e.to_string())?;
            out.extend(mapped.filter_map(skip_err_with_log("read_reconcile_snapshot")));
        }
        return Ok(out);
    }
    let mut stmt = conn
        .prepare("SELECT id, path, COALESCE(type, 'exe'), volume_serial, file_id, is_missing, sig_size, fs_created_at, fs_modified_at FROM items")
        .map_err(|e| e.to_string())?;
    let mapped = stmt
        .query_map([], |r| {
            Ok(ReconcileRow {
                id: r.get(0)?,
                path: r.get(1)?,
                item_type: r.get(2)?,
                volume_serial: r.get(3)?,
                file_id: r.get(4)?,
                is_missing: r.get(5)?,
                sig_size: r.get(6)?,
                fs_created_at: r.get(7)?,
                fs_modified_at: r.get(8)?,
            })
        })
        .map_err(|e| e.to_string())?;
    Ok(mapped
        .filter_map(skip_err_with_log("read_reconcile_snapshot"))
        .collect())
}

/// 【对账·第二段】不持 DB 锁：路径优先 + 身份自愈，仅路径消失/跨大类/身份被库内他项占用时走 File ID 重定位。
enum RowProbeOutcome {
    Present(Vec<ReconcileWrite>),
    Indeterminate,
    ResolveByIdentity(ReconcileRow),
}

type IdentityOwnerMap = std::collections::HashMap<(u32, u64), i64>;

fn probe_reconcile_row(
    row: ReconcileRow,
    owners: &IdentityOwnerMap,
    live_paths: &HashSet<String>,
) -> RowProbeOutcome {
    let expected = || ReconcileGuard {
        path: row.path.clone(),
        is_missing: row.is_missing,
    };
    // 同路径上若已存在存活记录，失效历史重复行不得走路径优先抢占存活项的新 file_id，只允许按自身旧身份重定位。
    if row.is_missing != 0 && live_paths.contains(&path_key(&row.path)) {
        return RowProbeOutcome::ResolveByIdentity(row);
    }
    let stored_id = row_identity(row.volume_serial, row.file_id.clone());

    // 快路径：优先单句柄 `probe_path_fast`（一次系统调用拿到时间戳、身份与云占位标记）
    if let Some(probe) = file_identity::probe_path_fast(&row.path) {
        let disk_is_folder = is_folder_on_disk(&row.path, probe.is_dir);
        if !same_entry_kind(&row.item_type, disk_is_folder) {
            return RowProbeOutcome::ResolveByIdentity(row);
        }
        let times = (probe.fs_created_at, probe.fs_modified_at);
        match (stored_id, probe.identity) {
            // 同路径但 file_id 已变（应用原地更新、原子保存、Scoop current 切换等）：
            // 若新 file_id 未被库内他项占用则自动愈合；若属于库内另一条对象则转按原 ID 重定位。
            (Some(stored), Some(newid)) if stored != newid => {
                let unix_vol_only = cfg!(unix) && stored.file_id == newid.file_id;
                let owned_by_other = owners
                    .get(&(newid.volume_serial, newid.file_id))
                    .is_some_and(|&owner| owner != row.id);
                if owned_by_other {
                    return RowProbeOutcome::ResolveByIdentity(row);
                }
                if unix_vol_only {
                    let mut local = Vec::new();
                    local.push(ReconcileWrite::BackfillIdentity {
                        id: row.id,
                        volume_serial: newid.volume_serial as i64,
                        file_id: newid.file_id_hex(),
                        expected: expected(),
                    });
                    if times != (row.fs_created_at, row.fs_modified_at) {
                        local.push(ReconcileWrite::FileTimes {
                            id: row.id,
                            created: times.0,
                            modified: times.1,
                            expected: expected(),
                        });
                    }
                    if row.is_missing != 0 {
                        local.push(ReconcileWrite::ClearMissing {
                            id: row.id,
                            expected: expected(),
                        });
                    }
                    return RowProbeOutcome::Present(local);
                }
                let new_type = if probe.is_dir {
                    if is_app_bundle_name_or_path(Path::new(&row.path)) {
                        "exe"
                    } else {
                        "folder"
                    }
                } else {
                    classify_by_extension(
                        Path::new(&row.path)
                            .extension()
                            .and_then(|e| e.to_str())
                            .map(|e| e.to_lowercase())
                            .as_deref(),
                    )
                };
                let new_sig = if !probe.is_dir && !probe.is_cloud_placeholder && probe.size > 0 {
                    file_identity::compute_signature(&row.path)
                        .map(|s| (s.size as i64, s.head_hash as i64, s.tail_hash as i64))
                } else {
                    None
                };
                return RowProbeOutcome::Present(vec![ReconcileWrite::HealIdentity {
                    id: row.id,
                    volume_serial: newid.volume_serial as i64,
                    file_id: newid.file_id_hex(),
                    new_type,
                    new_sig,
                    new_times: times,
                    expected: expected(),
                }]);
            }
            _ => {}
        }

        let mut local = Vec::new();
        if times != (row.fs_created_at, row.fs_modified_at) {
            local.push(ReconcileWrite::FileTimes {
                id: row.id,
                created: times.0,
                modified: times.1,
                expected: expected(),
            });
        }
        if stored_id.is_none() {
            if let Some(newid) = probe.identity {
                let owned_by_other = owners
                    .get(&(newid.volume_serial, newid.file_id))
                    .is_some_and(|&owner| owner != row.id);
                if !owned_by_other {
                    local.push(ReconcileWrite::BackfillIdentity {
                        id: row.id,
                        volume_serial: newid.volume_serial as i64,
                        file_id: newid.file_id_hex(),
                        expected: expected(),
                    });
                }
            }
        }
        if row.sig_size.is_none() && !probe.is_dir && !probe.is_cloud_placeholder && probe.size > 0
        {
            if let Some(sig) = file_identity::compute_signature(&row.path) {
                local.push(ReconcileWrite::BackfillSignature {
                    id: row.id,
                    size: sig.size as i64,
                    head: sig.head_hash as i64,
                    tail: sig.tail_hash as i64,
                    expected: expected(),
                });
            }
        }
        if row.is_missing != 0 {
            local.push(ReconcileWrite::ClearMissing {
                id: row.id,
                expected: expected(),
            });
        }
        return RowProbeOutcome::Present(local);
    }

    if let Ok(metadata) = std::fs::metadata(&row.path) {
        let disk_is_folder = is_folder_on_disk(&row.path, metadata.is_dir());
        if !same_entry_kind(&row.item_type, disk_is_folder) {
            return RowProbeOutcome::ResolveByIdentity(row);
        }
        let mut local = Vec::new();
        let (created, modified) = file_times(&metadata);
        let live_id = file_identity::get_identity(&row.path);
        if let (Some(stored), Some(newid)) = (stored_id, live_id) {
            if stored != newid {
                let owned_by_other = owners
                    .get(&(newid.volume_serial, newid.file_id))
                    .is_some_and(|&owner| owner != row.id);
                if owned_by_other {
                    return RowProbeOutcome::ResolveByIdentity(row);
                }
                let new_sig = file_identity::compute_signature(&row.path)
                    .map(|s| (s.size as i64, s.head_hash as i64, s.tail_hash as i64));
                return RowProbeOutcome::Present(vec![ReconcileWrite::HealIdentity {
                    id: row.id,
                    volume_serial: newid.volume_serial as i64,
                    file_id: newid.file_id_hex(),
                    new_type: detect_type(&row.path),
                    new_sig,
                    new_times: (created, modified),
                    expected: expected(),
                }]);
            }
        }
        if (created, modified) != (row.fs_created_at, row.fs_modified_at) {
            local.push(ReconcileWrite::FileTimes {
                id: row.id,
                created,
                modified,
                expected: expected(),
            });
        }
        if stored_id.is_none() {
            if let Some(newid) = live_id {
                let owned_by_other = owners
                    .get(&(newid.volume_serial, newid.file_id))
                    .is_some_and(|&owner| owner != row.id);
                if !owned_by_other {
                    local.push(ReconcileWrite::BackfillIdentity {
                        id: row.id,
                        volume_serial: newid.volume_serial as i64,
                        file_id: newid.file_id_hex(),
                        expected: expected(),
                    });
                }
            }
        }
        if row.sig_size.is_none() {
            if let Some(sig) = file_identity::compute_signature(&row.path) {
                local.push(ReconcileWrite::BackfillSignature {
                    id: row.id,
                    size: sig.size as i64,
                    head: sig.head_hash as i64,
                    tail: sig.tail_hash as i64,
                    expected: expected(),
                });
            }
        }
        if row.is_missing != 0 {
            local.push(ReconcileWrite::ClearMissing {
                id: row.id,
                expected: expected(),
            });
        }
        return RowProbeOutcome::Present(local);
    }

    // 区分「明确不存在」与「权限不足 / 瞬时 IO 异常」：后者不得误标失效。
    if path_presence(&row.path) == PathPresence::Indeterminate {
        return RowProbeOutcome::Indeterminate;
    }

    RowProbeOutcome::ResolveByIdentity(row)
}

pub fn plan_reconcile(rows: Vec<ReconcileRow>) -> Vec<ReconcileWrite> {
    let mut owners: IdentityOwnerMap = std::collections::HashMap::with_capacity(rows.len());
    let mut live_paths: HashSet<String> = HashSet::with_capacity(rows.len());
    for row in &rows {
        if let Some(idn) = row_identity(row.volume_serial, row.file_id.clone()) {
            owners.insert((idn.volume_serial, idn.file_id), row.id);
        }
        if row.is_missing == 0 {
            live_paths.insert(path_key(&row.path));
        }
    }
    let owners_ref = &owners;
    let live_paths_ref = &live_paths;

    let outcomes: Vec<RowProbeOutcome> = if rows.len() < 32 {
        rows.into_iter()
            .map(|row| probe_reconcile_row(row, owners_ref, live_paths_ref))
            .collect()
    } else {
        let total = rows.len();
        let workers = std::thread::available_parallelism()
            .map(|n| n.get().clamp(2, 8))
            .unwrap_or(4)
            .min(total);
        let chunk_size = total.div_ceil(workers);
        let mut iter = rows.into_iter();
        let mut chunks: Vec<Vec<ReconcileRow>> = Vec::with_capacity(workers);
        for _ in 0..workers {
            let part: Vec<ReconcileRow> = iter.by_ref().take(chunk_size).collect();
            if !part.is_empty() {
                chunks.push(part);
            }
        }
        std::thread::scope(|scope| {
            let handles: Vec<_> = chunks
                .into_iter()
                .map(|part| {
                    scope.spawn(move || {
                        part.into_iter()
                            .map(|row| probe_reconcile_row(row, owners_ref, live_paths_ref))
                            .collect::<Vec<_>>()
                    })
                })
                .collect();
            let mut merged = Vec::with_capacity(total);
            for h in handles {
                if let Ok(v) = h.join() {
                    merged.extend(v);
                }
            }
            merged
        })
    };

    let mut writes = Vec::new();
    let mut resolver = file_identity::FileResolver::default();
    for outcome in outcomes {
        let row = match outcome {
            RowProbeOutcome::Present(local) => {
                writes.extend(local);
                continue;
            }
            RowProbeOutcome::Indeterminate => continue,
            RowProbeOutcome::ResolveByIdentity(r) => r,
        };
        let identity = row_identity(row.volume_serial, row.file_id);
        let expected = || ReconcileGuard {
            path: row.path.clone(),
            is_missing: row.is_missing,
        };

        if let Some(idn) = identity {
            match resolver.resolve(idn, &row.path) {
                Some(raw_path) => {
                    if let Some(new_path) = accepted_relocate_path(&raw_path) {
                        let new_name = get_name(&new_path);
                        // 重定位后扩展名可能已变，锁外预计算 type（detect_type 含 FS IO，不进锁内回写段）
                        let new_type = detect_type(&new_path);
                        // 内容可能在移动前后被编辑：签名随路径一并刷新（与 add_one 冲突路径口径一致）
                        let new_sig = file_identity::compute_signature(&new_path)
                            .map(|s| (s.size as i64, s.head_hash as i64, s.tail_hash as i64));
                        let new_times = path_file_times(&new_path);
                        writes.push(ReconcileWrite::Relocate {
                            id: row.id,
                            new_path,
                            new_name,
                            new_type,
                            new_sig,
                            new_times,
                            expected: expected(),
                        });
                    } else if presence_of_candidate(&raw_path) == PathPresence::Indeterminate {
                        // 权限或其它 IO 不确定：不标丢失、也不覆盖路径/显示名
                    } else if row.is_missing == 0 {
                        // OpenFileById 给出异常/已不存在路径：当作没找到，避免用内部 basename 覆盖显示名
                        writes.push(ReconcileWrite::MarkMissing {
                            id: row.id,
                            expected: expected(),
                        });
                    }
                }
                None if row.is_missing == 0 => {
                    writes.push(ReconcileWrite::MarkMissing {
                        id: row.id,
                        expected: expected(),
                    });
                }
                None => {}
            }
        } else if row.is_missing == 0 {
            writes.push(ReconcileWrite::MarkMissing {
                id: row.id,
                expected: expected(),
            });
        }
    }
    writes
}

fn is_watched_item(conn: &Connection, id: i64) -> bool {
    conn.prepare_cached("SELECT EXISTS(SELECT 1 FROM watch_roots WHERE item_id = ?1 AND enabled = 1)")
        .ok()
        .and_then(|mut s| s.query_row([id], |r| r.get::<_, bool>(0)).ok())
        .unwrap_or(false)
}

/// 【对账·第三段】锁内批量回写：把写入计划包在单个事务里原子应用，并返回实际生效行数统计。
/// 每条写入带计划期快照守卫（WHERE path/is_missing 等于快照值）：不一致说明
/// 用户在对账窗口内重新拖入/移动过该对象，本条过期写入自然落空（0 行受影响）。
pub fn apply_reconcile(conn: &Connection, writes: &[ReconcileWrite]) -> Result<ApplyReconcileCounts, String> {
    let mut counts = ApplyReconcileCounts::default();
    if writes.is_empty() {
        return Ok(counts);
    }
    crate::db::ensure_writes_allowed()?;
    let tx = crate::db::write_tx(&conn).map_err(|e| e.to_string())?;
    for w in writes {
        match w {
            ReconcileWrite::BackfillIdentity { id, volume_serial, file_id, expected } => {
                match tx.execute(
                    "UPDATE items SET volume_serial = ?1, file_id = ?2 \
                     WHERE id = ?3 AND path = ?4 AND is_missing = ?5 \
                       AND NOT EXISTS (SELECT 1 FROM items WHERE volume_serial = ?1 AND file_id = ?2 AND id != ?3)",
                    params![volume_serial, file_id, id, expected.path, expected.is_missing],
                ) {
                    Ok(n) => counts.applied += n,
                    Err(e) => log::warn!("[reconcile] 回填 file_id 失败 (item {}): {}", id, e),
                }
            }
            ReconcileWrite::HealIdentity { id, volume_serial, file_id, new_type, new_sig, new_times, expected } => {
                let (created, modified) = new_times;
                let (sig_size, sig_head, sig_tail) = match new_sig {
                    Some((s, h, t)) => (Some(*s), Some(*h), Some(*t)),
                    None => (None, None, None),
                };
                match tx.execute(
                    "UPDATE items SET volume_serial = ?1, file_id = ?2, type = ?3, is_missing = 0, \
                     sig_size = ?4, sig_head = ?5, sig_tail = ?6, \
                     fs_created_at = COALESCE(?7, fs_created_at), fs_modified_at = COALESCE(?8, fs_modified_at) \
                     WHERE id = ?9 AND path = ?10 AND is_missing = ?11 \
                       AND NOT EXISTS (SELECT 1 FROM items WHERE volume_serial = ?1 AND file_id = ?2 AND id != ?9)",
                    params![
                        volume_serial, file_id, new_type, sig_size, sig_head, sig_tail,
                        created, modified, id, expected.path, expected.is_missing
                    ],
                ) {
                    Ok(n) if n > 0 => {
                        counts.applied += n;
                        counts.healed += n;
                        if expected.is_missing != 0 {
                            counts.cleared += n;
                            if is_watched_item(&tx, *id) {
                                counts.watch_affected = true;
                            }
                        }
                    }
                    Ok(_) => {}
                    Err(e) => log::warn!("[reconcile] 自愈 file_id 失败 (item {}): {}", id, e),
                }
            }
            ReconcileWrite::BackfillSignature { id, size, head, tail, expected } => {
                if let Ok(n) = tx.execute(
                    "UPDATE items SET sig_size = ?1, sig_head = ?2, sig_tail = ?3 \
                     WHERE id = ?4 AND path = ?5 AND is_missing = ?6",
                    params![size, head, tail, id, expected.path, expected.is_missing],
                ) {
                    counts.applied += n;
                }
            }
            ReconcileWrite::ClearMissing { id, expected } => {
                if let Ok(n) = tx.execute(
                    "UPDATE items SET is_missing = 0 WHERE id = ?1 AND path = ?2 AND is_missing = ?3",
                    params![id, expected.path, expected.is_missing],
                ) {
                    if n > 0 {
                        counts.applied += n;
                        counts.cleared += n;
                        if is_watched_item(&tx, *id) {
                            counts.watch_affected = true;
                        }
                    }
                }
            }
            ReconcileWrite::Relocate { id, new_path, new_name, new_type, new_sig, new_times, expected } => {
                // 回写时再校验一次：计划生成后目标可能已消失或形态不可用，避免覆盖原名
                let Some(accepted) = accepted_relocate_path(new_path) else {
                    if expected.is_missing == 0 && presence_of_candidate(new_path) != PathPresence::Indeterminate {
                        if let Ok(n) = tx.execute(
                            "UPDATE items SET is_missing = 1 WHERE id = ?1 AND path = ?2 AND is_missing = ?3",
                            params![id, expected.path, expected.is_missing],
                        ) {
                            if n > 0 {
                                counts.applied += n;
                                counts.marked_missing += n;
                                if is_watched_item(&tx, *id) {
                                    counts.watch_affected = true;
                                }
                            }
                        }
                    }
                    continue;
                };
                let new_path = &accepted;
                // 重定位时无论新签名是否为空都一并刷新（清空过期签名），文件时间随新路径更新
                let (created, modified) = new_times;
                let (sig_size, sig_head, sig_tail) = match new_sig {
                    Some((s, h, t)) => (Some(*s), Some(*h), Some(*t)),
                    None => (None, None, None),
                };
                if let Ok(n) = tx.execute(
                    "UPDATE items SET path = ?1, name = ?2, type = ?3, is_missing = 0, \
                     sig_size = ?4, sig_head = ?5, sig_tail = ?6, fs_created_at = ?7, fs_modified_at = ?8 \
                     WHERE id = ?9 AND path = ?10 AND is_missing = ?11",
                    params![
                        new_path, new_name, new_type, sig_size, sig_head, sig_tail,
                        created, modified, id, expected.path, expected.is_missing
                    ],
                ) {
                    if n > 0 {
                        counts.applied += n;
                        counts.relocated += n;
                        if *new_type == "folder" {
                            if sync_linked_cabinets_for_moved_folder(&tx, &expected.path, new_path).unwrap_or(0) > 0 {
                                counts.watch_affected = true;
                            }
                            let _ = crate::services::watch_service::migrate_ignored_paths_prefix(
                                &tx,
                                &expected.path,
                                new_path,
                            );
                        }
                        if is_watched_item(&tx, *id) {
                            counts.watch_affected = true;
                        }
                    }
                }
            }
            ReconcileWrite::FileTimes { id, created, modified, expected } => {
                if let Ok(n) = tx.execute(
                    "UPDATE items SET fs_created_at = ?1, fs_modified_at = ?2 \
                     WHERE id = ?3 AND path = ?4 AND is_missing = ?5",
                    params![created, modified, id, expected.path, expected.is_missing],
                ) {
                    counts.applied += n;
                }
            }
            ReconcileWrite::MarkMissing { id, expected } => {
                if let Ok(n) = tx.execute(
                    "UPDATE items SET is_missing = 1 WHERE id = ?1 AND path = ?2 AND is_missing = ?3",
                    params![id, expected.path, expected.is_missing],
                ) {
                    if n > 0 {
                        counts.applied += n;
                        counts.marked_missing += n;
                        if is_watched_item(&tx, *id) {
                            counts.watch_affected = true;
                        }
                    }
                }
            }
        }
    }
    tx.commit().map_err(|e| e.to_string())?;
    Ok(counts)
}

/// 批量取对象当前有效路径（供「复制文件」等大选集操作使用）：
/// 与 `resolve_path` 保持同一「路径优先 + 身份自愈，路径不在时按 ID 重定位」口径。
pub fn resolve_existing_paths_batch_with_watch(
    db: &crate::db::Database,
    ids: &[i64],
) -> Result<(Vec<String>, usize, bool), String> {
    if ids.is_empty() {
        return Ok((Vec::new(), 0, false));
    }
    let mut row_map: std::collections::HashMap<i64, (String, String, Option<i64>, Option<String>, i64)> =
        std::collections::HashMap::with_capacity(ids.len());
    {
        let ro = db.query_conn()?;
        let mut unique = ids.to_vec();
        unique.sort_unstable();
        unique.dedup();
        for chunk in unique.chunks(IN_CHUNK) {
            let ph = chunk.iter().map(|_| "?").collect::<Vec<_>>().join(",");
            let sql = format!(
                "SELECT id, path, COALESCE(type, 'exe'), volume_serial, file_id, is_missing FROM items WHERE id IN ({ph})"
            );
            let mut stmt = ro.conn().prepare(&sql).map_err(|e| e.to_string())?;
            let params: Vec<&dyn rusqlite::ToSql> =
                chunk.iter().map(|id| id as &dyn rusqlite::ToSql).collect();
            let rows = stmt
                .query_map(params.as_slice(), |r| {
                    Ok((
                        r.get::<_, i64>(0)?,
                        (
                            r.get::<_, String>(1)?,
                            r.get::<_, String>(2)?,
                            r.get::<_, Option<i64>>(3)?,
                            r.get::<_, Option<String>>(4)?,
                            r.get::<_, i64>(5)?,
                        ),
                    ))
                })
                .map_err(|e| e.to_string())?;
            for r in rows.flatten() {
                row_map.insert(r.0, r.1);
            }
        }
    }

    enum Patch {
        ClearMissing { id: i64, path: String },
        HealVolume { id: i64, path: String, volume_serial: i64 },
        HealIdentity {
            id: i64,
            path: String,
            identity: FileIdentity,
            new_type: &'static str,
            new_sig: Option<(i64, i64, i64)>,
            new_times: FileTimes,
        },
        Relocate {
            id: i64,
            old_path: String,
            new_path: String,
            new_name: String,
            new_type: &'static str,
            new_sig: Option<(i64, i64, i64)>,
            new_times: FileTimes,
        },
        MarkMissing { id: i64, path: String },
    }

    let mut paths = Vec::with_capacity(ids.len());
    let mut missing = 0usize;
    let mut patches: Vec<Patch> = Vec::new();
    let mut resolver = file_identity::FileResolver::default();

    for &id in ids {
        let Some((path, item_type, vol, fid, is_missing)) = row_map.get(&id).cloned() else {
            missing += 1;
            continue;
        };
        let identity = row_identity(vol, fid);

        if let Some(probe) = file_identity::probe_path_fast(&path) {
            let disk_is_folder = is_folder_on_disk(&path, probe.is_dir);
            if same_entry_kind(&item_type, disk_is_folder) {
                match (identity, probe.identity) {
                    (Some(idn), Some(found)) if found == idn => {
                        if is_missing != 0 {
                            patches.push(Patch::ClearMissing { id, path: path.clone() });
                        }
                        paths.push(path);
                        continue;
                    }
                    (Some(idn), Some(found)) if cfg!(unix) && found.file_id == idn.file_id => {
                        patches.push(Patch::HealVolume {
                            id,
                            path: path.clone(),
                            volume_serial: found.volume_serial as i64,
                        });
                        paths.push(path);
                        continue;
                    }
                    (_, Some(found)) => {
                        // 检查该新身份是否已归属库内他项；若属于他项则不抢占，改按旧身份定位
                        let owned_by_other = db
                            .query_conn()
                            .ok()
                            .and_then(|ro| identity_owned_by_other(ro.conn(), found, id).ok())
                            .unwrap_or(false);
                        if !(owned_by_other && identity.is_some()) {
                            if !owned_by_other {
                                let new_type = if probe.is_dir {
                                    if is_app_bundle_name_or_path(Path::new(&path)) { "exe" } else { "folder" }
                                } else {
                                    classify_by_extension(
                                        Path::new(&path).extension().and_then(|e| e.to_str()).map(|e| e.to_lowercase()).as_deref(),
                                    )
                                };
                                let new_sig = if !probe.is_dir && !probe.is_cloud_placeholder && probe.size > 0 {
                                    file_identity::compute_signature(&path)
                                        .map(|s| (s.size as i64, s.head_hash as i64, s.tail_hash as i64))
                                } else {
                                    None
                                };
                                patches.push(Patch::HealIdentity {
                                    id,
                                    path: path.clone(),
                                    identity: found,
                                    new_type,
                                    new_sig,
                                    new_times: (probe.fs_created_at, probe.fs_modified_at),
                                });
                            } else if is_missing != 0 {
                                patches.push(Patch::ClearMissing { id, path: path.clone() });
                            }
                            paths.push(path);
                            continue;
                        }
                    }
                    (_, None) => {
                        if is_missing != 0 {
                            patches.push(Patch::ClearMissing { id, path: path.clone() });
                        }
                        paths.push(path);
                        continue;
                    }
                }
            }
        } else {
            match path_presence(&path) {
                PathPresence::Present => {
                    if is_missing != 0 {
                        patches.push(Patch::ClearMissing { id, path: path.clone() });
                    }
                    paths.push(path);
                    continue;
                }
                PathPresence::Indeterminate => {
                    // 权限/瞬时 IO 不确定：与 launch 同口径，放行路径且不标失效
                    paths.push(path);
                    continue;
                }
                PathPresence::Absent => {}
            }
        }

        let mut relocated_ok = None;
        if let Some(idn) = identity {
            if let Some(found) = resolver.resolve(idn, &path) {
                if let Some(new_path) = accepted_relocate_path(&found) {
                    let new_type = detect_type(&new_path);
                    let new_sig = file_identity::compute_signature(&new_path)
                        .map(|s| (s.size as i64, s.head_hash as i64, s.tail_hash as i64));
                    let new_times = path_file_times(&new_path);
                    patches.push(Patch::Relocate {
                        id,
                        old_path: path.clone(),
                        new_name: get_name(&new_path),
                        new_path: new_path.clone(),
                        new_type,
                        new_sig,
                        new_times,
                    });
                    relocated_ok = Some(new_path);
                }
            }
        }
        if let Some(np) = relocated_ok {
            paths.push(np);
        } else {
            if is_missing == 0 && path_presence(&path) != PathPresence::Indeterminate {
                patches.push(Patch::MarkMissing { id, path });
            }
            missing += 1;
        }
    }

    let mut watch_affected = false;
    if !patches.is_empty() && crate::db::ensure_writes_allowed().is_ok() {
        let conn = db.get_conn();
        if let Ok(tx) = crate::db::write_tx(&conn) {
            for p in patches {
                match p {
                    Patch::ClearMissing { id, path } => {
                        let changed = tx.execute(
                            "UPDATE items SET is_missing = 0 WHERE id = ?1 AND path = ?2",
                            params![id, path],
                        ).unwrap_or(0);
                        if changed > 0 && is_watched_item(&tx, id) {
                            watch_affected = true;
                        }
                    }
                    Patch::HealVolume { id, path, volume_serial } => {
                        let _ = tx.execute(
                            "UPDATE items SET volume_serial = ?1, is_missing = 0 WHERE id = ?2 AND path = ?3 \
                             AND NOT EXISTS (SELECT 1 FROM items WHERE volume_serial = ?1 AND file_id = (SELECT file_id FROM items WHERE id = ?2) AND id != ?2)",
                            params![volume_serial, id, path],
                        );
                    }
                    Patch::HealIdentity { id, path, identity, new_type, new_sig, new_times } => {
                        let (sig_size, sig_head, sig_tail) = match new_sig {
                            Some((s, h, t)) => (Some(s), Some(h), Some(t)),
                            None => (None, None, None),
                        };
                        let _ = tx.execute(
                            "UPDATE items SET volume_serial = ?1, file_id = ?2, type = ?3, is_missing = 0, \
                             sig_size = ?4, sig_head = ?5, sig_tail = ?6, \
                             fs_created_at = COALESCE(?7, fs_created_at), fs_modified_at = COALESCE(?8, fs_modified_at) \
                             WHERE id = ?9 AND path = ?10 \
                               AND NOT EXISTS (SELECT 1 FROM items WHERE volume_serial = ?1 AND file_id = ?2 AND id != ?9)",
                            params![
                                identity.volume_serial as i64, identity.file_id_hex(), new_type,
                                sig_size, sig_head, sig_tail, new_times.0, new_times.1, id, path
                            ],
                        );
                    }
                    Patch::Relocate { id, old_path, new_path, new_name, new_type, new_sig, new_times } => {
                        let (sig_size, sig_head, sig_tail) = match new_sig {
                            Some((s, h, t)) => (Some(s), Some(h), Some(t)),
                            None => (None, None, None),
                        };
                        let changed = tx.execute(
                            "UPDATE items SET path = ?1, name = ?2, type = ?3, is_missing = 0, \
                             sig_size = ?4, sig_head = ?5, sig_tail = ?6, fs_created_at = ?7, fs_modified_at = ?8 \
                             WHERE id = ?9 AND path = ?10",
                            params![
                                new_path, new_name, new_type, sig_size, sig_head, sig_tail,
                                new_times.0, new_times.1, id, old_path
                            ],
                        ).unwrap_or(0);
                        if changed > 0 && new_type == "folder" {
                            if sync_linked_cabinets_for_moved_folder(&tx, &old_path, &new_path).unwrap_or(0) > 0 {
                                watch_affected = true;
                            }
                            let _ = crate::services::watch_service::migrate_ignored_paths_prefix(
                                &tx,
                                &old_path,
                                &new_path,
                            );
                            if is_watched_item(&tx, id) {
                                watch_affected = true;
                            }
                        }
                    }
                    Patch::MarkMissing { id, path } => {
                        let changed = tx.execute(
                            "UPDATE items SET is_missing = 1 WHERE id = ?1 AND path = ?2",
                            params![id, path],
                        ).unwrap_or(0);
                        if changed > 0 && is_watched_item(&tx, id) {
                            watch_affected = true;
                        }
                    }
                }
            }
            let _ = tx.commit();
        };
    }

    Ok((paths, missing, watch_affected))
}

/// 批量取对象当前有效路径（兼容测试与无监视重载需求的调用方）。
pub fn resolve_existing_paths_batch(
    db: &crate::db::Database,
    ids: &[i64],
) -> Result<(Vec<String>, usize), String> {
    let (paths, missing, _) = resolve_existing_paths_batch_with_watch(db, ids)?;
    Ok((paths, missing))
}

/// 启动前的路径和名称用于打开失败时回滚；`watch_affected` 提示命令层重载 `FolderWatchHub`。
pub struct ResolvedPath {
    pub id: i64,
    pub old_path: String,
    pub old_name: String,
    pub path: String,
    pub watch_affected: bool,
}

struct PathSnapshot {
    path: String,
    name: String,
    item_type: String,
    identity: Option<FileIdentity>,
    missing: bool,
}

fn read_path_snapshot(conn: &Connection, id: i64) -> Result<PathSnapshot, String> {
    conn.query_row(
        "SELECT path, name, COALESCE(type, 'exe'), volume_serial, file_id, is_missing FROM items WHERE id = ?1",
        [id],
        |row| {
            Ok(PathSnapshot {
                path: row.get(0)?,
                name: row.get(1)?,
                item_type: row.get(2)?,
                identity: row_identity(row.get(3)?, row.get(4)?),
                missing: row.get::<_, i64>(5)? != 0,
            })
        },
    )
    .map_err(|e| match e {
        rusqlite::Error::QueryReturnedNoRows => format!("对象不存在（id {id}），可能已被删除"),
        other => other.to_string(),
    })
}

enum PathProbe {
    Present,
    HealCandidate {
        identity: FileIdentity,
        volume_only: bool,
        new_type: &'static str,
        new_sig: Option<(i64, i64, i64)>,
        new_times: FileTimes,
    },
    Indeterminate,
    Relocated {
        new_path: String,
        new_name: String,
        new_type: &'static str,
        new_sig: Option<(i64, i64, i64)>,
        new_times: FileTimes,
    },
    Unresolved { mark_missing: bool },
}

fn resolve_by_identity(target: &PathSnapshot) -> PathProbe {
    let path = &target.path;
    if let Some(found) = target
        .identity
        .and_then(|id| file_identity::resolve_path(id, path))
    {
        if let Some(new_path) = accepted_relocate_path(&found) {
            let new_name = get_name(&new_path);
            let new_type = detect_type(&new_path);
            let new_sig = file_identity::compute_signature(&new_path)
                .map(|s| (s.size as i64, s.head_hash as i64, s.tail_hash as i64));
            let new_times = path_file_times(&new_path);
            return PathProbe::Relocated {
                new_path,
                new_name,
                new_type,
                new_sig,
                new_times,
            };
        }
    }
    PathProbe::Unresolved {
        mark_missing: path_presence(path) != PathPresence::Indeterminate,
    }
}

/// 查文件属性、路径优先核验、自愈签名采样与跨卷定位均在数据库锁外完成。
fn probe_current_path(target: &PathSnapshot, skip_path_heal: bool) -> PathProbe {
    let path = &target.path;
    if !skip_path_heal {
        if let Some(probe) = file_identity::probe_path_fast(path) {
            let disk_is_folder = is_folder_on_disk(path, probe.is_dir);
            if same_entry_kind(&target.item_type, disk_is_folder) {
                match (target.identity, probe.identity) {
                    (None, None) => return PathProbe::Present,
                    (Some(id), Some(found)) if found == id => return PathProbe::Present,
                    (Some(id), Some(found)) if cfg!(unix) && found.file_id == id.file_id => {
                        return PathProbe::HealCandidate {
                            identity: found,
                            volume_only: true,
                            new_type: detect_type(path),
                            new_sig: None,
                            new_times: (probe.fs_created_at, probe.fs_modified_at),
                        };
                    }
                    (_, Some(found)) => {
                        let new_type = if probe.is_dir {
                            if is_app_bundle_name_or_path(Path::new(path)) { "exe" } else { "folder" }
                        } else {
                            classify_by_extension(
                                Path::new(path).extension().and_then(|e| e.to_str()).map(|e| e.to_lowercase()).as_deref(),
                            )
                        };
                        let new_sig = if !probe.is_dir && !probe.is_cloud_placeholder && probe.size > 0 {
                            file_identity::compute_signature(path)
                                .map(|s| (s.size as i64, s.head_hash as i64, s.tail_hash as i64))
                        } else {
                            None
                        };
                        return PathProbe::HealCandidate {
                            identity: found,
                            volume_only: false,
                            new_type,
                            new_sig,
                            new_times: (probe.fs_created_at, probe.fs_modified_at),
                        };
                    }
                    (Some(_), None) => return PathProbe::Present,
                }
            }
        } else {
            match path_presence(path) {
                PathPresence::Present => {
                    if let Ok(meta) = std::fs::metadata(path) {
                        if same_entry_kind(&target.item_type, is_folder_on_disk(path, meta.is_dir())) {
                            if let Some(found) = file_identity::get_identity(path) {
                                if target.identity != Some(found) {
                                    let new_sig = file_identity::compute_signature(path)
                                        .map(|s| (s.size as i64, s.head_hash as i64, s.tail_hash as i64));
                                    return PathProbe::HealCandidate {
                                        identity: found,
                                        volume_only: false,
                                        new_type: detect_type(path),
                                        new_sig,
                                        new_times: file_times(&meta),
                                    };
                                }
                            }
                            return PathProbe::Present;
                        }
                    } else {
                        return PathProbe::Present;
                    }
                }
                PathPresence::Indeterminate => return PathProbe::Indeterminate,
                PathPresence::Absent => {}
            }
        }
    }
    resolve_by_identity(target)
}

enum ApplyProbeOutcome {
    Resolved(ResolvedPath),
    RetryFresh,
    RetryByIdentity,
}

/// 探测期间若路径或文件身份被其他任务更新，释放连接后按新记录重新定位；
/// 若原路径上的新 file_id 已被库内另一对象占用（如外部互换文件名），释放连接后转按旧身份定位。
fn resolve_from_snapshot<C: Deref<Target = Connection>>(
    id: i64,
    mut target: PathSnapshot,
    get_conn: impl Fn() -> C,
) -> Result<ResolvedPath, String> {
    let mut skip_path_heal = false;
    loop {
        let probe = probe_current_path(&target, skip_path_heal);
        let conn = get_conn();
        if crate::lifecycle::is_shutting_down() {
            return Err("应用正在退出".into());
        }
        crate::db::ensure_writes_allowed()?;
        let current = read_path_snapshot(&conn, id)?;
        if current.path != target.path || current.identity != target.identity {
            target = current;
            skip_path_heal = false;
            continue;
        }
        match apply_path_probe(&conn, id, current, probe, skip_path_heal)? {
            ApplyProbeOutcome::Resolved(result) => return Ok(result),
            ApplyProbeOutcome::RetryFresh => {
                target = read_path_snapshot(&conn, id)?;
                skip_path_heal = false;
            }
            ApplyProbeOutcome::RetryByIdentity => {
                skip_path_heal = true;
            }
        }
    }
}

/// 跨进程重定位竞争时返回 RetryFresh，身份被他项占用时返回 RetryByIdentity。
fn apply_path_probe(
    conn: &Connection,
    id: i64,
    current: PathSnapshot,
    probe: PathProbe,
    already_skipped_heal: bool,
) -> Result<ApplyProbeOutcome, String> {
    let old_path = current.path;
    let mut watch_affected = false;
    let path = match probe {
        PathProbe::Present => {
            if current.missing {
                let changed = conn.execute(
                    "UPDATE items SET is_missing = 0 WHERE id = ?1 AND path = ?2",
                    params![id, old_path],
                ).unwrap_or(0);
                if changed > 0 && is_watched_item(conn, id) {
                    watch_affected = true;
                }
            }
            old_path.clone()
        }
        PathProbe::HealCandidate { identity, volume_only, new_type, new_sig, new_times } => {
            let owned_by_other = identity_owned_by_other(conn, identity, id)?;
            if owned_by_other {
                if current.identity.is_some() && !already_skipped_heal {
                    return Ok(ApplyProbeOutcome::RetryByIdentity);
                }
                if current.missing {
                    let changed = conn.execute(
                        "UPDATE items SET is_missing = 0 WHERE id = ?1 AND path = ?2",
                        params![id, old_path],
                    ).unwrap_or(0);
                    if changed > 0 && is_watched_item(conn, id) {
                        watch_affected = true;
                    }
                }
                old_path.clone()
            } else if volume_only {
                let _ = conn.execute(
                    "UPDATE items SET volume_serial = ?1, is_missing = 0 WHERE id = ?2 AND path = ?3",
                    params![identity.volume_serial as i64, id, old_path],
                );
                if current.missing && is_watched_item(conn, id) {
                    watch_affected = true;
                }
                old_path.clone()
            } else {
                let (sig_size, sig_head, sig_tail) = match new_sig {
                    Some((s, h, t)) => (Some(s), Some(h), Some(t)),
                    None => (None, None, None),
                };
                let _ = conn.execute(
                    "UPDATE items SET volume_serial = ?1, file_id = ?2, type = ?3, is_missing = 0, \
                     sig_size = ?4, sig_head = ?5, sig_tail = ?6, \
                     fs_created_at = COALESCE(?7, fs_created_at), fs_modified_at = COALESCE(?8, fs_modified_at) \
                     WHERE id = ?9 AND path = ?10",
                    params![
                        identity.volume_serial as i64, identity.file_id_hex(), new_type,
                        sig_size, sig_head, sig_tail, new_times.0, new_times.1, id, old_path
                    ],
                );
                if current.missing && is_watched_item(conn, id) {
                    watch_affected = true;
                }
                old_path.clone()
            }
        }
        PathProbe::Indeterminate => old_path.clone(),
        PathProbe::Relocated { new_path, new_name, new_type, new_sig, new_times } => {
            let (sig_size, sig_head, sig_tail) = match new_sig {
                Some((s, h, t)) => (Some(s), Some(h), Some(t)),
                None => (None, None, None),
            };
            let changed = conn.execute(
                "UPDATE items SET path = ?1, name = ?2, type = ?3, is_missing = 0, \
                 sig_size = ?4, sig_head = ?5, sig_tail = ?6, fs_created_at = ?7, fs_modified_at = ?8 \
                 WHERE id = ?9 AND path = ?10",
                params![
                    new_path, new_name, new_type, sig_size, sig_head, sig_tail,
                    new_times.0, new_times.1, id, old_path
                ],
            ).map_err(|e| e.to_string())?;
            if changed == 0 {
                return Ok(ApplyProbeOutcome::RetryFresh);
            }
            if new_type == "folder" {
                if sync_linked_cabinets_for_moved_folder(conn, &old_path, &new_path).unwrap_or(0) > 0 {
                    watch_affected = true;
                }
                let _ = crate::services::watch_service::migrate_ignored_paths_prefix(
                    conn,
                    &old_path,
                    &new_path,
                );
                if is_watched_item(conn, id) {
                    watch_affected = true;
                }
            }
            new_path
        }
        PathProbe::Unresolved { mark_missing } => {
            if mark_missing {
                let _ = conn.execute(
                    "UPDATE items SET is_missing = 1 WHERE id = ?1 AND path = ?2",
                    params![id, old_path],
                );
            }
            return Err("对象已丢失，无法定位文件".to_string());
        }
    };
    Ok(ApplyProbeOutcome::Resolved(ResolvedPath {
        id,
        old_path,
        old_name: current.name,
        path,
        watch_affected,
    }))
}

/// GUI 只在读快照和确认回写时取连接，文件探测期间不占用连接池。
pub(crate) fn resolve_path_db(db: &crate::db::Database, id: i64) -> Result<ResolvedPath, String> {
    crate::db::ensure_writes_allowed()?;
    let target = read_path_snapshot(db.query_conn()?.conn(), id)?;
    resolve_from_snapshot(id, target, || db.get_conn())
}

pub(super) fn resolve_path(conn: &Connection, id: i64) -> Result<ResolvedPath, String> {
    crate::db::ensure_writes_allowed()?;
    let target = read_path_snapshot(conn, id)?;
    resolve_from_snapshot(id, target, || conn)
}

pub fn resolve_current_path(conn: &Connection, id: i64) -> Result<String, String> {
    resolve_path(conn, id).map(|resolved| resolved.path)
}

/// 启动失败后的领域收口：仅当启动目标已经不存在时才标 missing。
/// 权限不足、没有关联程序等失败时目标仍在，不得标丢失。
/// 若本次曾把路径/名称改到现已无效的位置，恢复启动前的 path/name，避免异常 basename 覆盖原显示名。
pub fn revert_launch_if_target_gone(
    conn: &Connection,
    id: i64,
    old_path: &str,
    old_name: &str,
    launched_path: &str,
) -> Result<(), String> {
    revert_launch_with(|| conn, id, old_path, old_name, launched_path)
}

pub(crate) fn revert_launch_with<C: Deref<Target = Connection>>(
    get_conn: impl FnOnce() -> C,
    id: i64,
    old_path: &str,
    old_name: &str,
    launched_path: &str,
) -> Result<(), String> {
    // 仅「确定不存在」才标丢失；权限拒绝或其它 IO 错误视为不确定，不得当成丢失。
    if path_presence(launched_path) != PathPresence::Absent {
        return Ok(());
    }
    let conn = get_conn();
    crate::db::ensure_writes_allowed()?;
    // CAS：只在当前 path 仍是本次启动所用路径时回写，避免跨进程覆盖已经完成的新重定位。
    if path_key_eq(launched_path, old_path) {
        let _ = conn.execute(
            "UPDATE items SET is_missing = 1 WHERE id = ?1 AND path = ?2",
            params![id, launched_path],
        );
    } else {
        conn.execute(
            "UPDATE items SET path = ?1, name = ?2, is_missing = 1 WHERE id = ?3 AND path = ?4",
            params![old_path, old_name, id, launched_path],
        )
        .map_err(|e| e.to_string())?;
    }
    Ok(())
}

// ─────────────────────────────────────────────────────────────────────────
// 跨盘符兜底找回：对失效对象按内容签名在候选盘扫描重定位。
// 扫描在 DB 锁外进行（命令层先取数据释放锁，扫描，再加锁回写），避免长扫描阻塞其它命令。
// ─────────────────────────────────────────────────────────────────────────

/// 待按签名找回的失效对象（已带内容签名）。
#[derive(Clone)]
pub struct MissingSignatureRow {
    pub id: i64,
    pub path: String,
    pub size: u64,
    pub head: u64,
    pub tail: u64,
}

/// 读取所有"失效且有内容签名"的对象，供锁外扫描使用。
pub fn read_missing_signatures(conn: &Connection) -> Result<Vec<MissingSignatureRow>, String> {
    let mut stmt = conn
        .prepare(
            "SELECT id, sig_size, sig_head, sig_tail, path FROM items \
             WHERE is_missing = 1 AND sig_size > 0 AND sig_head IS NOT NULL AND sig_tail IS NOT NULL",
        )
        .map_err(|e| e.to_string())?;
    let rows = stmt
        .query_map([], |r| {
            Ok(MissingSignatureRow {
                id: r.get(0)?,
                path: r.get(4)?,
                size: r.get::<_, i64>(1)? as u64,
                head: r.get::<_, i64>(2)? as u64,
                tail: r.get::<_, i64>(3)? as u64,
            })
        })
        .map_err(|e| e.to_string())?;
    Ok(rows
        .filter_map(skip_err_with_log("read_missing_signatures"))
        .collect())
}

/// 扫描时跳过的系统目录名与遍历上限（异常情况下防止无限扫描）。
const SCAN_SKIP_DIRS: &[&str] = &[
    "$Recycle.Bin",
    "System Volume Information",
    "$WinREAgent",
    "$SysReset",
    "Windows.old",
    // 工具链生成/缓存目录：内部条目动辄数十万，且不会是用户收纳的对象
    "node_modules",
    ".git",
    "__pycache__",
];
/// 仅在盘根一级跳过的系统目录（子目录里同名的用户文件夹照常扫描）。
const SCAN_SKIP_ROOT_DIRS: &[&str] = &["Windows", "System", "private", "dev", "cores", "Volumes", "proc", "sys"];
/// 全机唯一性扫描的条目上限。开发机常见 500 万以上条目（BUG-05：3M 上限在真实机器上必然触顶失败）。
const SCAN_MAX_ENTRIES: usize = 12_000_000;

/// Unity 工程的 Library/ 是可再生缓存（单个工程可达数百万条目）：仅当同级同时存在
/// Assets/ 与 ProjectSettings/ 时才视为 Unity 缓存跳过，普通名为 Library 的文件夹照常扫描。
fn is_regenerable_cache_dir(parent: &std::path::Path, name: &str) -> bool {
    name.eq_ignore_ascii_case("Library")
        && parent.join("Assets").is_dir()
        && parent.join("ProjectSettings").is_dir()
}
/// 每个失效对象最多保留的候选匹配数，供用户确认。达到 2 即可展示歧义并停止再找，避免浪费扫描预算。
const MAX_SIGNATURE_CANDIDATES: usize = 2;

/// 扫描候选范围的可读目录，完整遍历后返回弱签名候选（含唯一命中）。
/// 弱签名不能自动视为同一文件：扫描结果只用于展示/确认，确认前对象保持 missing。
/// 超过预算时明确报错，不返回部分候选。
/// `roots` 由 [`resolve_scan_roots`] 得出；`ctl` 提供取消、时间上限与进度回调。
pub fn scan_for_signatures(
    rows: &[MissingSignatureRow],
    roots: &[String],
    ctl: &ScanControl<'_>,
) -> Result<Vec<(i64, Vec<String>)>, String> {
    scan_signature_roots_ctl(rows, roots, SCAN_MAX_ENTRIES, ctl)
}

/// 找回扫描的时间上限：超过即停止并报「未完成唯一性核验」（不回写），引导用户限定文件夹。
pub const SCAN_TIME_LIMIT: std::time::Duration = std::time::Duration::from_secs(300);
/// 用户停止扫描时的结果说明（也是命令错误文本，前端据此区分）。
pub const SCAN_CANCELLED_MSG: &str = "已停止扫描：未完成唯一性核验，没有回写任何对象。";
/// 超时说明前缀（前端据此显示引导）。
pub const SCAN_TIMED_OUT_PREFIX: &str = "扫描超过时间上限";
/// 每扫描这么多条目检查一次取消/超时（检查本身是一个原子读 + 一次 Instant::now）。
const SCAN_CHECK_EVERY: usize = 512;
/// 每扫描这么多条目回调一次进度（回调方自行按时间节流）。
const SCAN_PROGRESS_EVERY: usize = 5_000;

/// 扫描控制：取消标志、截止时间、进度回调（已扫描条目数、当前扫描根）。
pub struct ScanControl<'a> {
    pub cancel: &'a std::sync::atomic::AtomicBool,
    pub deadline: Option<std::time::Instant>,
    pub progress: &'a dyn Fn(u64, &str),
}

fn scan_timed_out_message(limit: std::time::Duration, scanned: u64) -> String {
    format!(
        "{SCAN_TIMED_OUT_PREFIX}（{} 分钟，已扫描 {} 项）：未完成唯一性核验，没有回写任何对象。如果知道文件大概在哪里，请用「在选定文件夹中找回…」只扫描相关文件夹。",
        limit.as_secs() / 60,
        scanned
    )
}

impl ScanControl<'_> {
    /// 取消优先于超时；两者都不回写。
    fn check(&self, scanned: u64) -> Result<(), String> {
        if self.cancel.load(std::sync::atomic::Ordering::Relaxed) {
            return Err(SCAN_CANCELLED_MSG.to_string());
        }
        if let Some(deadline) = self.deadline {
            if std::time::Instant::now() >= deadline {
                return Err(scan_timed_out_message(SCAN_TIME_LIMIT, scanned));
            }
        }
        Ok(())
    }
}

/// 找回扫描范围：None → 全部盘符；Some → 校验并去重用户选定的文件夹。
pub fn resolve_scan_roots(roots: Option<&[String]>) -> Result<Vec<String>, String> {
    match roots {
        None => Ok(file_identity::candidate_roots()),
        Some(list) => normalize_scan_roots(list),
    }
}

/// 用户选定的找回范围：必须是存在的绝对路径文件夹；嵌套或重复的文件夹只保留最外层，
/// 否则同一文件会被枚举两次而误判为「多个候选」。
fn normalize_scan_roots(list: &[String]) -> Result<Vec<String>, String> {
    if list.is_empty() {
        return Err("请至少选择一个文件夹".to_string());
    }
    let mut picked: Vec<(String, String)> = Vec::new(); // (原路径, 比较键)
    for raw in list {
        let trimmed = raw.trim();
        let path = std::path::Path::new(trimmed);
        if trimmed.is_empty() || !path.is_absolute() {
            return Err(format!("找回范围必须是绝对路径：{raw}"));
        }
        if !path.is_dir() {
            return Err(format!("找回范围不是可访问的文件夹：{raw}"));
        }
        let key = scan_root_key(trimmed);
        picked.push((trimmed.to_string(), key));
    }
    picked.sort_by(|a, b| a.1.len().cmp(&b.1.len()).then_with(|| a.1.cmp(&b.1)));
    let mut kept: Vec<(String, String)> = Vec::new();
    for (path, key) in picked {
        if kept.iter().any(|(_, k)| key == *k || key.starts_with(k.as_str())) {
            continue;
        }
        kept.push((path, key));
    }
    Ok(kept.into_iter().map(|(p, _)| p).collect())
}

/// 路径比较键：统一分隔符、大小写，并以分隔符结尾（避免 D:\a 误包含 D:\ab）。
fn scan_root_key(path: &str) -> String {
    let mut key = path.replace('/', "\\").to_lowercase();
    if !key.ends_with('\\') {
        key.push('\\');
    }
    key
}

type SignatureGroups = std::collections::HashMap<u64, std::collections::HashMap<(u64, u64), Vec<usize>>>;

#[cfg(test)]
fn scan_signature_roots(rows: &[MissingSignatureRow], roots: &[String], budget: usize) -> Result<Vec<(i64, Vec<String>)>, String> {
    let never = std::sync::atomic::AtomicBool::new(false);
    let ctl = ScanControl { cancel: &never, deadline: None, progress: &|_, _| {} };
    scan_signature_roots_ctl(rows, roots, budget, &ctl)
}

fn scan_signature_roots_ctl(
    rows: &[MissingSignatureRow],
    roots: &[String],
    mut budget: usize,
    ctl: &ScanControl<'_>,
) -> Result<Vec<(i64, Vec<String>)>, String> {
    use std::collections::HashMap;
    if rows.is_empty() {
        return Ok(Vec::new());
    }
    let mut by_size: SignatureGroups = HashMap::new();
    for (i, r) in rows.iter().enumerate() {
        by_size.entry(r.size).or_default().entry((r.head, r.tail)).or_default().push(i);
    }
    let mut candidates: Vec<Vec<String>> = vec![Vec::new(); rows.len()];

    for root in roots {
        if by_size.is_empty() {
            break;
        }
        (ctl.progress)((SCAN_MAX_ENTRIES.saturating_sub(budget)) as u64, root);
        scan_dir_tree(root, &mut by_size, &mut candidates, &mut budget, ctl)?;
    }

    Ok(candidates
        .into_iter()
        .enumerate()
        .filter_map(|(idx, paths)| {
            if paths.is_empty() {
                None
            } else {
                Some((rows[idx].id, paths))
            }
        })
        .collect())
}

/// 扫描中可跳过的目录读取错误：仅限根以下子目录的“拒绝访问”。
fn skippable_read_dir_error(is_root: bool, kind: std::io::ErrorKind) -> bool {
    !is_root && kind == std::io::ErrorKind::PermissionDenied
}

fn scan_dir_tree(
    root: &str,
    by_size: &mut SignatureGroups,
    candidates: &mut [Vec<String>],
    budget: &mut usize,
    ctl: &ScanControl<'_>,
) -> Result<(), String> {
    let start_budget = *budget;
    let mut seen: usize = 0;
    let mut stack: Vec<std::path::PathBuf> = vec![std::path::PathBuf::from(root)];

    let root_path = std::path::PathBuf::from(root);
    while let Some(dir) = stack.pop() {
        let read_dir = match std::fs::read_dir(&dir) {
            Ok(rd) => rd,
            // 根以下的子目录无权列举（如 C:\Windows\WUModels）：当前用户本就无法在其中
            // 放置/启动对象，跳过不影响唯一性判定；根本身不可读（盘离线）仍整体报错。
            Err(e) if skippable_read_dir_error(dir == root_path, e.kind()) => continue,
            Err(_) => {
                return Err(
                    "扫描未能读完全部目录（权限不足、盘离线或枚举中断），本次未完成唯一性核验。请确认磁盘已连接后再试。"
                        .to_string(),
                )
            }
        };
        for entry in read_dir.flatten() {
            if by_size.is_empty() { return Ok(()); }
            if *budget == 0 {
                return Err("扫描达到条目上限，本次未完成唯一性核验。请缩小文件范围后重新导入失效对象。".to_string());
            }
            *budget -= 1;
            seen += 1;
            if seen % SCAN_CHECK_EVERY == 0 {
                ctl.check((start_budget - *budget) as u64)?;
            }
            if seen % SCAN_PROGRESS_EVERY == 0 {
                (ctl.progress)((SCAN_MAX_ENTRIES.saturating_sub(*budget)) as u64, root);
            }

            let entry_path = entry.path();
            let meta = match std::fs::symlink_metadata(&entry_path) {
                Ok(m) => m,
                Err(_) => continue,
            };
            // 仅跳过真正的符号链接与 NTFS 目录联接，保留 OneDrive/iCloud 已水合云目录（带 IO_REPARSE_TAG_CLOUD*）
            if file_identity::is_symlink_or_junction(&entry_path, &meta) {
                continue;
            }

            if meta.is_dir() {
                // 跳过 macOS .app 应用程序包内部（海量 Contents/Frameworks 资源并非用户散落文件）
                if is_app_bundle_name_or_path(&entry_path) {
                    continue;
                }
                let name = entry.file_name();
                let name = name.to_string_lossy();
                if name == ".Trash" || name == ".Trashes" {
                    continue;
                }
                if SCAN_SKIP_DIRS.iter().any(|s| name.eq_ignore_ascii_case(s)) {
                    continue;
                }
                // 盘根下的系统目录（Windows）只含系统文件，且条目数以百万计，会吃光扫描预算
                if dir == root_path && SCAN_SKIP_ROOT_DIRS.iter().any(|s| name.eq_ignore_ascii_case(s)) {
                    continue;
                }
                if is_regenerable_cache_dir(&dir, &name) {
                    continue;
                }
                stack.push(entry.path());
            } else if meta.is_file() {
                if !by_size.contains_key(&meta.len()) { continue; }
                let path = entry.path();
                let path_str = path.to_string_lossy().to_string();
                let sig = match file_identity::compute_signature(&path_str) {
                    Some(s) => s,
                    None => continue,
                };
                // 文件可能在枚举后被改写，以实际读取到的大小和签名匹配。
                let Some(signatures) = by_size.get_mut(&sig.size) else { continue; };
                let key = (sig.head_hash, sig.tail_hash);
                let Some(indices) = signatures.get(&key) else { continue; };
                for &idx in indices {
                    candidates[idx].push(path_str.clone());
                }
                // 已证明歧义的签名退出索引，后续同大小文件仅匹配仍待确认的签名。
                if candidates[indices[0]].len() >= MAX_SIGNATURE_CANDIDATES { signatures.remove(&key); }
                if signatures.is_empty() { by_size.remove(&sig.size); }
            }
        }
    }
    Ok(())
}

pub struct SignatureRelocation {
    expected: MissingSignatureRow,
    meta: AddFileMeta,
}

/// 锁外复核候选文件签名并采集落库字段，文件变化或路径不合规后的候选自然失效。
pub fn plan_signature_relocations(rows: &[MissingSignatureRow], found: &[(i64, String)]) -> Vec<SignatureRelocation> {
    let by_id = rows.iter().map(|row| (row.id, row)).collect::<std::collections::HashMap<_, _>>();
    found.iter().filter_map(|(id, path)| {
        let expected = by_id.get(id)?;
        let accepted = accepted_relocate_path(path)?;
        let meta = collect_add_meta(&accepted);
        let signature = meta.sig?;
        if (signature.size, signature.head_hash, signature.tail_hash) != (expected.size, expected.head, expected.tail) { return None; }
        Some(SignatureRelocation { expected: (*expected).clone(), meta })
    }).collect()
}

/// 单事务回写计划，原路径、失效标记和原签名均匹配时更新；所有文件 IO 已在计划阶段完成。
pub fn apply_signature_relocations(
    conn: &Connection,
    writes: &[SignatureRelocation],
) -> Result<usize, String> {
    crate::db::ensure_writes_allowed()?;
    let tx = crate::db::write_tx(&conn).map_err(|e| e.to_string())?;
    let mut count = 0usize;
    for write in writes {
        let meta = &write.meta;
        let expected = &write.expected;
        let (vol, fid) = match meta.identity {
            Some(i) => (Some(i.volume_serial as i64), Some(i.file_id_hex())),
            None => (None, None),
        };
        match tx.prepare_cached(
            "UPDATE items SET path = ?1, name = ?2, type = ?3, volume_serial = ?4, file_id = ?5, \
             sig_size = ?6, sig_head = ?7, sig_tail = ?8, \
             fs_created_at = COALESCE(?9, fs_created_at), fs_modified_at = COALESCE(?10, fs_modified_at), \
             is_missing = 0 \
             WHERE id = ?11 AND path = ?12 AND is_missing = 1 AND sig_size = ?6 AND sig_head = ?7 AND sig_tail = ?8",
        ).map_err(|e| e.to_string())?.execute(
            params![
                meta.path,
                meta.name,
                meta.item_type,
                vol,
                fid,
                expected.size as i64,
                expected.head as i64,
                expected.tail as i64,
                meta.times.0,
                meta.times.1,
                expected.id,
                expected.path
            ],
        ) {
            Ok(affected) => {
                if affected > 0 {
                    let _ = crate::services::watch_service::unignore_path(&tx, &meta.path);
                }
                count += affected;
            }
            Err(e) => log::warn!("[relocate] 回写对象 {} 失败(可能身份冲突): {}", expected.id, e),
        }
    }
    tx.commit().map_err(|e| e.to_string())?;
    Ok(count)
}

// ─────────────────────────────────────────────────────────────────────────
// 手动重新绑定目标：保留原对象 id 及全部标签、文件柜、收藏、备注、别名、自定义图标；
// 若目标文件/路径已在库中存在重复记录，则合并其元数据到当前对象并删除重复项。
// ─────────────────────────────────────────────────────────────────────────

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct RebindItemResult {
    pub item: ItemWithTags,
    /// 重绑前的旧路径（供前端同步浏览态路径，即使目标对象尚未缓存到内存视图）
    pub old_path: String,
    /// 被合并并删除的重复项数量（目标已在库中时为 >= 1，否则 0）
    pub merged_count: usize,
    /// 被合并并删除的重复项 ID（供前端清理选中集与 relocateCandidates）
    pub merged_ids: Vec<i64>,
    #[serde(skip)]
    pub watch_affected: bool,
}

struct PlannedChildMigration {
    child_id: i64,
    old_path: String,
    meta: AddFileMeta,
}

fn find_duplicate_item_ids(
    conn: &Connection,
    exclude_id: i64,
    path: &str,
    new_is_folder: bool,
    identity: Option<FileIdentity>,
) -> Result<(Vec<i64>, Option<FileIdentity>), String> {
    let mut ids = Vec::new();
    let mut seen = HashSet::new();
    let mut effective_identity = identity;

    // 1) 同路径重复项仅合并同大类（文件对文件 / 文件夹对文件夹），统一斜杠匹配兼容混合斜杠旧路径
    let path_sql = if cfg!(any(windows, target_os = "macos")) {
        "SELECT id, COALESCE(type, 'exe') FROM items WHERE replace(path, '/', '\\') = ?1 COLLATE NOCASE AND id != ?2"
    } else {
        "SELECT id, COALESCE(type, 'exe') FROM items WHERE replace(path, '/', '\\') = ?1 AND id != ?2"
    };
    let mut stmt = conn.prepare_cached(path_sql).map_err(|e| e.to_string())?;
    let unified = path.replace('/', "\\");
    let rows = stmt
        .query_map(params![unified, exclude_id], |r| {
            Ok((r.get::<_, i64>(0)?, r.get::<_, String>(1)?))
        })
        .map_err(|e| e.to_string())?;
    for (id, other_type) in rows.flatten() {
        if same_entry_kind(&other_type, new_is_folder) && seen.insert(id) {
            ids.push(id);
        }
    }

    // 2) 同 (volume_serial, file_id) 命中项：若其指向另一条非明确消失的路径（存活硬链接/克隆卷碰撞/权限不可判定），
    // 不得误删他项，改为当前对象降级为无身份（与 add_one_with_meta 保持一致）。
    if let Some(idn) = identity {
        let mut id_stmt = conn
            .prepare_cached(
                "SELECT id, path, COALESCE(type, 'exe') FROM items WHERE volume_serial = ?1 AND file_id = ?2 AND id != ?3",
            )
            .map_err(|e| e.to_string())?;
        let rows: Vec<(i64, String, String)> = id_stmt
            .query_map(
                params![idn.volume_serial as i64, idn.file_id_hex(), exclude_id],
                |r| Ok((r.get::<_, i64>(0)?, r.get::<_, String>(1)?, r.get::<_, String>(2)?)),
            )
            .map_err(|e| e.to_string())?
            .flatten()
            .collect();
        for (other_id, other_path, other_type) in rows {
            if seen.contains(&other_id) {
                continue;
            }
            if !same_entry_kind(&other_type, new_is_folder) {
                effective_identity = None;
                continue;
            }
            if !path_key_eq(&other_path, path)
                && path_presence(&other_path) != PathPresence::Absent
            {
                effective_identity = None;
            } else if seen.insert(other_id) {
                ids.push(other_id);
            }
        }
    }
    Ok((ids, effective_identity))
}

fn plan_folder_rebind_children_conn(
    conn: &Connection,
    folder_id: i64,
    old_folder: &str,
    new_folder: &str,
) -> Vec<PlannedChildMigration> {
    let old_norm = normalize_ingest_path(old_folder).replace('/', "\\");
    let old_trimmed = old_norm.trim_end_matches('\\');
    let new_norm = normalize_ingest_path(new_folder);
    let new_trimmed = new_norm.trim_end_matches(['\\', '/']);
    if old_trimmed.is_empty()
        || old_trimmed.ends_with(':')
        || new_trimmed.is_empty()
        || path_key_eq(old_trimmed, new_trimmed)
    {
        return Vec::new();
    }
    let sep = if new_trimmed.contains('/') && !new_trimmed.contains('\\') {
        '/'
    } else {
        '\\'
    };
    let old_chars = old_trimmed.chars().count();
    let old_len = old_chars as i64;
    let children: Vec<(i64, String, String)> = {
        let Ok(mut stmt) = conn.prepare(
            "SELECT id, path, COALESCE(type, 'exe') FROM items \
             WHERE id != ?1 AND lower(substr(replace(path, '/', '\\'), 1, ?2)) = lower(?3) \
               AND substr(replace(path, '/', '\\'), ?2 + 1, 1) = '\\'",
        ) else {
            return Vec::new();
        };
        stmt.query_map(params![folder_id, old_len, old_trimmed], |r| {
            Ok((
                r.get::<_, i64>(0)?,
                r.get::<_, String>(1)?,
                r.get::<_, String>(2)?,
            ))
        })
        .ok()
        .map(|rows| rows.flatten().collect())
        .unwrap_or_default()
    };
    let mut planned = Vec::new();
    for (child_id, child_path, child_type) in children {
        // 仅迁移原路径已消失的子项，避免把原目录仍存活的子项偷走
        if path_presence(&child_path) != PathPresence::Absent {
            continue;
        }
        let child_norm = normalize_ingest_path(&child_path);
        let suffix: String = child_norm.chars().skip(old_chars).collect();
        if suffix.is_empty() {
            continue;
        }
        let suffix = if sep == '\\' {
            suffix.replace('/', "\\")
        } else {
            suffix.replace('\\', "/")
        };
        let mapped = format!("{new_trimmed}{suffix}");
        let Ok(child_meta) = probe_import_entry(mapped) else {
            continue;
        };
        if same_entry_kind(&child_type, child_meta.item_type == "folder") {
            planned.push(PlannedChildMigration {
                child_id,
                old_path: child_path,
                meta: child_meta,
            });
        }
    }
    planned
}

fn plan_folder_rebind_children(
    db: &crate::db::Database,
    folder_id: i64,
    old_folder: &str,
    new_folder: &str,
) -> Vec<PlannedChildMigration> {
    let Ok(ro) = db.query_conn() else {
        return Vec::new();
    };
    plan_folder_rebind_children_conn(ro.conn(), folder_id, old_folder, new_folder)
}

/// 将重复项 `other_id` 的元数据（标签、文件柜、收藏、备注、别名、图标、隐藏态、最近使用、监视开关）
/// 合并到 `target_id` 后删除 `other_id`。返回重复项是否开启了文件夹监视。
fn absorb_duplicate_item(tx: &Connection, target_id: i64, other_id: i64) -> Result<bool, String> {
    let target_meta: Option<(bool, Option<String>, Option<String>, Option<String>, bool, Option<String>)> = tx
        .query_row(
            "SELECT is_favorite, note, alias, icon_path, hide_from_all, last_used_at FROM items WHERE id = ?1",
            [target_id],
            |r| {
                Ok((
                    r.get::<_, i64>(0)? != 0,
                    r.get(1)?,
                    r.get(2)?,
                    r.get(3)?,
                    r.get::<_, i64>(4)? != 0,
                    r.get(5)?,
                ))
            },
        )
        .optional()
        .map_err(|e| e.to_string())?;
    let other_meta: Option<(bool, Option<String>, Option<String>, Option<String>, bool, Option<String>)> = tx
        .query_row(
            "SELECT is_favorite, note, alias, icon_path, hide_from_all, last_used_at FROM items WHERE id = ?1",
            [other_id],
            |r| {
                Ok((
                    r.get::<_, i64>(0)? != 0,
                    r.get(1)?,
                    r.get(2)?,
                    r.get(3)?,
                    r.get::<_, i64>(4)? != 0,
                    r.get(5)?,
                ))
            },
        )
        .optional()
        .map_err(|e| e.to_string())?;
    let (Some((tfav, tnote, talias, ticon, thide, tlast)), Some((ofav, onote, oalias, oicon, ohide, olast))) =
        (target_meta, other_meta)
    else {
        return Ok(false);
    };

    let other_tags: Vec<i64> = {
        let mut stmt = tx
            .prepare("SELECT tag_id FROM item_tags WHERE item_id = ?1 ORDER BY position ASC, tag_id ASC")
            .map_err(|e| e.to_string())?;
        let rows = stmt
            .query_map([other_id], |r| r.get(0))
            .map_err(|e| e.to_string())?;
        rows.collect::<Result<Vec<_>, _>>().map_err(|e| e.to_string())?
    };
    if !other_tags.is_empty() {
        tag_service::add_item_tags_keep_existing(tx, target_id, &other_tags)?;
    }

    tx.execute(
        "INSERT OR IGNORE INTO cabinet_items (cabinet_id, item_id) \
         SELECT cabinet_id, ?1 FROM cabinet_items WHERE item_id = ?2",
        params![target_id, other_id],
    )
    .map_err(|e| e.to_string())?;

    let other_watched = is_watched_item(tx, other_id);
    tx.execute(
        "UPDATE items SET is_favorite = ?1, note = ?2, alias = ?3, icon_path = ?4, \
         hide_from_all = ?5, last_used_at = ?6 WHERE id = ?7",
        params![
            if tfav || ofav { 1i64 } else { 0i64 },
            merge_notes(tnote, onote),
            talias.filter(|s| !s.trim().is_empty()).or_else(|| oalias.filter(|s| !s.trim().is_empty())),
            ticon.filter(|s| !s.trim().is_empty()).or_else(|| oicon.filter(|s| !s.trim().is_empty())),
            if thide && ohide { 1i64 } else { 0i64 },
            merge_last_used(tlast, olast),
            target_id
        ],
    )
    .map_err(|e| e.to_string())?;

    tx.execute("DELETE FROM items WHERE id = ?1", [other_id])
        .map_err(|e| e.to_string())?;
    Ok(other_watched)
}

fn merge_notes(primary: Option<String>, secondary: Option<String>) -> Option<String> {
    let clean = |v: Option<String>| {
        v.and_then(|s| {
            let t = s.trim();
            (!t.is_empty()).then(|| t.to_string())
        })
    };
    match (clean(primary), clean(secondary)) {
        (None, other) => other,
        (Some(p), None) => Some(p),
        (Some(p), Some(o)) if p == o => Some(p),
        (Some(p), Some(o)) => {
            if p.chars().count() + 1 + o.chars().count() <= NOTE_MAX_CHARS {
                Some(format!("{p}\n{o}"))
            } else {
                Some(p)
            }
        }
    }
}

fn merge_last_used(a: Option<String>, b: Option<String>) -> Option<String> {
    match (a, b) {
        (Some(x), Some(y)) => Some(if x >= y { x } else { y }),
        (Some(x), None) => Some(x),
        (None, Some(y)) => Some(y),
        (None, None) => None,
    }
}

fn rebind_with_meta(
    conn: &Connection,
    id: i64,
    meta: &AddFileMeta,
    child_migrations: &[PlannedChildMigration],
) -> Result<RebindItemResult, String> {
    crate::db::ensure_writes_allowed()?;
    let tx = crate::db::write_tx(conn).map_err(|e| e.to_string())?;

    let (old_path, old_type, mut merged_fav, mut merged_note, mut merged_alias, mut merged_icon, mut merged_hide, mut merged_last_used): (
        String,
        String,
        bool,
        Option<String>,
        Option<String>,
        Option<String>,
        bool,
        Option<String>,
    ) = tx
        .query_row(
            "SELECT path, COALESCE(type, 'exe'), is_favorite, note, alias, icon_path, hide_from_all, last_used_at \
             FROM items WHERE id = ?1",
            [id],
            |r| {
                Ok((
                    r.get(0)?,
                    r.get(1)?,
                    r.get::<_, i64>(2)? != 0,
                    r.get(3)?,
                    r.get(4)?,
                    r.get(5)?,
                    r.get::<_, i64>(6)? != 0,
                    r.get(7)?,
                ))
            },
        )
        .map_err(|e| match e {
            rusqlite::Error::QueryReturnedNoRows => format!("对象不存在（id {id}），可能已被删除"),
            other => other.to_string(),
        })?;

    let old_is_folder = old_type == "folder";
    let new_is_folder = meta.item_type == "folder";
    if old_is_folder != new_is_folder {
        return Err(if old_is_folder {
            "文件夹对象只能重新绑定到文件夹".to_string()
        } else {
            "文件对象不能重新绑定到普通文件夹".to_string()
        });
    }

    let mut watch_enabled = is_watched_item(&tx, id);
    let mut watch_affected = watch_enabled;

    let (duplicates, effective_identity) =
        find_duplicate_item_ids(&tx, id, &meta.path, new_is_folder, meta.identity)?;
    let mut merged_ids = Vec::with_capacity(duplicates.len());
    for other_id in duplicates {
        let other: Option<(bool, Option<String>, Option<String>, Option<String>, bool, Option<String>)> = tx
            .query_row(
                "SELECT is_favorite, note, alias, icon_path, hide_from_all, last_used_at FROM items WHERE id = ?1",
                [other_id],
                |r| {
                    Ok((
                        r.get::<_, i64>(0)? != 0,
                        r.get(1)?,
                        r.get(2)?,
                        r.get(3)?,
                        r.get::<_, i64>(4)? != 0,
                        r.get(5)?,
                    ))
                },
            )
            .optional()
            .map_err(|e| e.to_string())?;
        let Some((ofav, onote, oalias, oicon, ohide, olast)) = other else {
            continue;
        };

        // 合并标签（保留当前对象的标签顺序，将重复项额外标签追加在后）
        let other_tags: Vec<i64> = {
            let mut stmt = tx
                .prepare("SELECT tag_id FROM item_tags WHERE item_id = ?1 ORDER BY position ASC, tag_id ASC")
                .map_err(|e| e.to_string())?;
            let rows = stmt
                .query_map([other_id], |r| r.get(0))
                .map_err(|e| e.to_string())?;
            rows.collect::<Result<Vec<_>, _>>().map_err(|e| e.to_string())?
        };
        if !other_tags.is_empty() {
            tag_service::add_item_tags_keep_existing(&tx, id, &other_tags)?;
        }

        // 合并普通文件柜归属
        tx.execute(
            "INSERT OR IGNORE INTO cabinet_items (cabinet_id, item_id) \
             SELECT cabinet_id, ?1 FROM cabinet_items WHERE item_id = ?2",
            params![id, other_id],
        )
        .map_err(|e| e.to_string())?;

        merged_fav = merged_fav || ofav;
        merged_note = merge_notes(merged_note, onote);
        merged_alias = merged_alias.or_else(|| oalias.filter(|s| !s.trim().is_empty()));
        merged_icon = merged_icon.or_else(|| oicon.filter(|s| !s.trim().is_empty()));
        merged_hide = merged_hide && ohide;
        merged_last_used = merge_last_used(merged_last_used, olast);

        if is_watched_item(&tx, other_id) {
            watch_enabled = true;
            watch_affected = true;
        }

        // 先删除重复项，释放 idx_items_identity 唯一索引
        tx.execute("DELETE FROM items WHERE id = ?1", [other_id])
            .map_err(|e| e.to_string())?;
        merged_ids.push(other_id);
    }

    if watch_enabled && new_is_folder {
        tx.execute(
            "INSERT INTO watch_roots (item_id, enabled, recursive) VALUES (?1, 1, 1) \
             ON CONFLICT(item_id) DO UPDATE SET enabled = 1",
            [id],
        )
        .map_err(|e| e.to_string())?;
    }

    // 若原为目录内隐藏项，重绑后已不在任何监视根/关联柜/可见父文件夹之下，则恢复为默认「全部」可见，避免重绑后消失。
    if merged_hide
        && !crate::services::watch_service::has_covering_root_or_folder(&tx, &meta.path, Some(id))?
    {
        merged_hide = false;
    }

    let (vol, fid) = match effective_identity {
        Some(i) => (Some(i.volume_serial as i64), Some(i.file_id_hex())),
        None => (None, None),
    };
    tx.execute(
        "UPDATE items SET path = ?1, name = ?2, type = ?3, volume_serial = ?4, file_id = ?5, \
         sig_size = ?6, sig_head = ?7, sig_tail = ?8, fs_created_at = ?9, fs_modified_at = ?10, \
         is_missing = 0, is_favorite = ?11, note = ?12, alias = ?13, icon_path = ?14, \
         hide_from_all = ?15, last_used_at = ?16 WHERE id = ?17",
        params![
            meta.path,
            meta.name,
            meta.item_type,
            vol,
            fid,
            meta.sig.map(|s| s.size as i64),
            meta.sig.map(|s| s.head_hash as i64),
            meta.sig.map(|s| s.tail_hash as i64),
            meta.times.0,
            meta.times.1,
            if merged_fav { 1i64 } else { 0i64 },
            merged_note,
            merged_alias,
            merged_icon,
            if merged_hide { 1i64 } else { 0i64 },
            merged_last_used,
            id
        ],
    )
    .map_err(|e| e.to_string())?;

    // 仅解除目标路径自身的忽略状态（不波及子路径），保留目标目录或旧目录迁入的子项忽略名单。
    crate::services::watch_service::unignore_exact_path(&tx, &meta.path)?;

    if new_is_folder && !path_key_eq(&old_path, &meta.path) {
        let cab_moved = sync_linked_cabinets_for_moved_folder(&tx, &old_path, &meta.path)?;
        if cab_moved > 0 {
            watch_affected = true;
        }
        let _ = crate::services::watch_service::migrate_ignored_paths_prefix(
            &tx,
            &old_path,
            &meta.path,
        );
        // 迁移原文件夹下已失效且在新位置存在的子对象，保留其原有标签与归类，防止重载监视后批量生成无标签重复项；
        // 若新位置已被预扫入无标签同大类重复项，一并合并元数据并删除重复项。
        for cm in child_migrations {
            if let Some((eid, etype, _)) = find_existing_by_path(&tx, &cm.meta.path)? {
                if eid != cm.child_id {
                    if !same_entry_kind(&etype, cm.meta.item_type == "folder") {
                        continue;
                    }
                    let dup_watched = absorb_duplicate_item(&tx, cm.child_id, eid)?;
                    if dup_watched {
                        if cm.meta.item_type == "folder" {
                            tx.execute(
                                "INSERT INTO watch_roots (item_id, enabled, recursive) VALUES (?1, 1, 1) \
                                 ON CONFLICT(item_id) DO UPDATE SET enabled = 1",
                                [cm.child_id],
                            )
                            .map_err(|e| e.to_string())?;
                        }
                        watch_affected = true;
                    }
                    merged_ids.push(eid);
                }
            }
            let child_identity = match cm.meta.identity {
                Some(idn) if !identity_owned_by_other(&tx, idn, cm.child_id)? => Some(idn),
                _ => None,
            };
            let (cvol, cfid) = match child_identity {
                Some(i) => (Some(i.volume_serial as i64), Some(i.file_id_hex())),
                None => (None, None),
            };
            let affected = tx
                .execute(
                    "UPDATE items SET path = ?1, name = ?2, type = ?3, volume_serial = ?4, file_id = ?5, \
                     sig_size = ?6, sig_head = ?7, sig_tail = ?8, \
                     fs_created_at = COALESCE(?9, fs_created_at), fs_modified_at = COALESCE(?10, fs_modified_at), \
                     is_missing = 0 WHERE id = ?11 AND path = ?12",
                    params![
                        cm.meta.path,
                        cm.meta.name,
                        cm.meta.item_type,
                        cvol,
                        cfid,
                        cm.meta.sig.map(|s| s.size as i64),
                        cm.meta.sig.map(|s| s.head_hash as i64),
                        cm.meta.sig.map(|s| s.tail_hash as i64),
                        cm.meta.times.0,
                        cm.meta.times.1,
                        cm.child_id,
                        cm.old_path,
                    ],
                )
                .unwrap_or(0);
            if affected > 0 {
                let _ = crate::services::watch_service::unignore_exact_path(&tx, &cm.meta.path);
                if is_watched_item(&tx, cm.child_id) {
                    watch_affected = true;
                }
            }
        }
        if watch_enabled || cab_moved > 0 {
            let _ = crate::db::hide_from_all::backfill_under_folder(&tx, &meta.path);
        }
    }

    let item = get_item(&tx, id)?;
    tx.commit().map_err(|e| e.to_string())?;

    Ok(RebindItemResult {
        item,
        old_path,
        merged_count: merged_ids.len(),
        merged_ids,
        watch_affected,
    })
}

/// 锁外探测目标路径元数据后，在单事务中完成重新绑定与重复项元数据合并。
pub fn rebind_item_db(
    db: &crate::db::Database,
    id: i64,
    new_path: &str,
) -> Result<RebindItemResult, String> {
    crate::db::ensure_writes_allowed()?;
    let norm = normalize_ingest_path(new_path);
    if norm.is_empty() || !has_user_path_form(&norm) {
        return Err("目标路径无效，请选择本机可访问的文件或文件夹".to_string());
    }
    let meta = probe_import_entry(norm).map_err(|f| f.error)?;
    let child_migrations = if meta.item_type == "folder" {
        let old_info: Option<(String, String)> = db.query_conn().ok().and_then(|ro| {
            ro.conn()
                .query_row(
                    "SELECT path, COALESCE(type, 'exe') FROM items WHERE id = ?1",
                    [id],
                    |r| Ok((r.get(0)?, r.get(1)?)),
                )
                .ok()
        });
        match old_info {
            Some((old_path, old_type)) if old_type == "folder" => {
                plan_folder_rebind_children(db, id, &old_path, &meta.path)
            }
            _ => Vec::new(),
        }
    } else {
        Vec::new()
    };
    let conn = db.get_conn();
    rebind_with_meta(&conn, id, &meta, &child_migrations)
}

/// 已持有独立连接时重新绑定对象（供测试 / CLI 使用，与 `rebind_item_db` 同一子项迁移口径）。
pub fn rebind_item(conn: &Connection, id: i64, new_path: &str) -> Result<RebindItemResult, String> {
    crate::db::ensure_writes_allowed()?;
    let norm = normalize_ingest_path(new_path);
    if norm.is_empty() || !has_user_path_form(&norm) {
        return Err("目标路径无效，请选择本机可访问的文件或文件夹".to_string());
    }
    let meta = probe_import_entry(norm).map_err(|f| f.error)?;
    let child_migrations = if meta.item_type == "folder" {
        let old_info: Option<(String, String)> = conn
            .query_row(
                "SELECT path, COALESCE(type, 'exe') FROM items WHERE id = ?1",
                [id],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .ok();
        match old_info {
            Some((old_path, old_type)) if old_type == "folder" => {
                plan_folder_rebind_children_conn(conn, id, &old_path, &meta.path)
            }
            _ => Vec::new(),
        }
    } else {
        Vec::new()
    };
    rebind_with_meta(conn, id, &meta, &child_migrations)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::db::schema;
    use rusqlite::Connection;

    fn setup() -> Connection {
        let conn = Connection::open_in_memory().expect("open in-memory db");
        conn.execute_batch("PRAGMA foreign_keys = ON;").expect("fk");
        schema::create_tables(&conn).expect("schema");
        conn
    }

    #[test]
    fn path_probe_cannot_overwrite_a_concurrent_rename() {
        let _guard = crate::lifecycle::test_serial()
            .lock()
            .unwrap_or_else(|p| p.into_inner());
        let conn = setup();
        let item = add_item(&conn, "before.txt").unwrap();
        let target = read_path_snapshot(&conn, item.id).unwrap();
        let renamed = std::env::current_exe()
            .unwrap()
            .to_string_lossy()
            .into_owned();
        conn.execute(
            "UPDATE items SET path = ?1, name = 'renamed', is_missing = 1 WHERE id = ?2",
            params![renamed, item.id],
        )
        .unwrap();
        let resolved = resolve_from_snapshot(item.id, target, || &conn).unwrap();
        assert_eq!(resolved.path, renamed);
        assert_eq!(resolved.old_name, "renamed");
        let current = read_path_snapshot(&conn, item.id).unwrap();
        assert_eq!(current.path, renamed);
        assert!(!current.missing);
    }

    #[test]
    fn add_item_dedupes_by_path_when_no_file_identity() {
        // 不存在的路径取不到文件ID，走"按 path 去重"分支
        let conn = setup();
        let p = r"D:\__tl_test_nonexistent__\a.exe";
        let a = add_item(&conn, p).expect("add 1");
        let b = add_item(&conn, p).expect("add 2");
        assert_eq!(a.id, b.id, "同一不存在路径应去重为同一条记录");
        let count: i64 = conn
            .query_row("SELECT COUNT(*) FROM items", [], |r| r.get(0))
            .unwrap();
        assert_eq!(count, 1);
    }

    #[test]
    fn in_queries_chunk_beyond_variable_limit() {
        // 插入 600 条（> IN_CHUNK=500）触发分块；验证 get_items_by_ids / remove_items
        // 在超过单条 IN 占位符规模时仍正确（不触发变量上限）、且排序跨块保持。
        let conn = setup();
        {
            let tx = conn.unchecked_transaction().unwrap();
            for i in 0..600i64 {
                tx.execute(
                    "INSERT INTO items (name, path, type, is_favorite) VALUES (?1, ?2, 'exe', ?3)",
                    rusqlite::params![
                        format!("item{:04}", i),
                        format!(r"D:\n\{}.exe", i),
                        if i == 599 { 1i64 } else { 0i64 }
                    ],
                )
                .unwrap();
            }
            tx.commit().unwrap();
        }
        let ids: Vec<i64> = {
            let mut stmt = conn.prepare("SELECT id FROM items").unwrap();
            stmt.query_map([], |r| r.get(0))
                .unwrap()
                .filter_map(|r| r.ok())
                .collect()
        };
        assert_eq!(ids.len(), 600);

        // 分块查询应返回全部对象，且收藏项排在最前（跨块排序生效）。
        let fetched = get_items_by_ids(&conn, &ids).expect("get_items_by_ids > chunk");
        assert_eq!(fetched.len(), 600, "分块查询应返回全部对象");
        assert!(fetched[0].item.is_favorite, "收藏项应排在最前（跨块排序）");
        assert_eq!(fetched[0].item.name, "item0599");

        // 分块删除应清空全部（整体原子）。
        remove_items(&conn, &ids).expect("remove_items > chunk");
        let remaining: i64 = conn
            .query_row("SELECT COUNT(*) FROM items", [], |r| r.get(0))
            .unwrap();
        assert_eq!(remaining, 0, "分块删除应清空");
    }

    #[test]
    fn remove_items_deletes_all_given_ids_atomically() {
        let conn = setup();
        let a = add_item(&conn, r"D:\__tl_test__\1.exe").unwrap();
        let b = add_item(&conn, r"D:\__tl_test__\2.exe").unwrap();
        let c = add_item(&conn, r"D:\__tl_test__\3.exe").unwrap();
        remove_items(&conn, &[a.id, c.id]).expect("batch remove");
        let remaining: Vec<i64> = {
            let mut stmt = conn.prepare("SELECT id FROM items ORDER BY id").unwrap();
            stmt.query_map([], |r| r.get(0))
                .unwrap()
                .filter_map(|r| r.ok())
                .collect()
        };
        assert_eq!(remaining, vec![b.id]);
    }

    #[test]
    fn remove_items_and_files_drops_already_missing_paths() {
        let conn = setup();
        let gone = add_item(&conn, r"D:\__tl_test_recycle_missing__\gone.exe").unwrap();
        let kept = add_item(&conn, r"D:\__tl_test_recycle_missing__\kept.exe").unwrap();
        let result = remove_items_and_files(&conn, &[gone.id]).expect("remove missing source");
        assert_eq!(result.removed_ids, vec![gone.id]);
        assert!(result.failed.is_empty());
        let remaining: Vec<i64> = {
            let mut stmt = conn.prepare("SELECT id FROM items ORDER BY id").unwrap();
            stmt.query_map([], |r| r.get(0))
                .unwrap()
                .filter_map(|r| r.ok())
                .collect()
        };
        assert_eq!(remaining, vec![kept.id]);
    }

    #[test]
    fn remove_items_and_files_keeps_record_when_recycle_fails() {
        let conn = setup();
        let dir = std::env::temp_dir().join(format!("tl_recycle_keep_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let keep = dir.join("keep.bin");
        let gone = dir.join("gone.bin");
        std::fs::write(&keep, b"keep").unwrap();
        std::fs::write(&gone, b"gone").unwrap();
        let keep_item = add_item(&conn, &keep.to_string_lossy()).unwrap();
        let gone_item = add_item(&conn, &gone.to_string_lossy()).unwrap();

        fn hook(path: &str) -> Result<(), String> {
            if path.to_ascii_lowercase().ends_with("keep.bin") {
                Err("无法移到回收站（测试注入）".to_string())
            } else {
                // 不真正回收：仅模拟成功并把夹具文件删掉（普通删除，非用户数据）。
                let _ = std::fs::remove_file(path);
                Ok(())
            }
        }

        let result = crate::services::recycle_bin::with_recycle_hook(hook, || {
            remove_items_and_files(&conn, &[keep_item.id, gone_item.id])
        })
        .expect("mixed recycle");
        assert_eq!(result.removed_ids, vec![gone_item.id]);
        assert_eq!(result.failed.len(), 1);
        assert_eq!(result.failed[0].id, keep_item.id);
        assert!(result.failed[0].error.contains("无法移到回收站"));
        assert!(keep.exists(), "回收失败不得删除源文件");
        assert!(!gone.exists());

        let remaining: Vec<i64> = {
            let mut stmt = conn.prepare("SELECT id FROM items ORDER BY id").unwrap();
            stmt.query_map([], |r| r.get(0))
                .unwrap()
                .filter_map(|r| r.ok())
                .collect()
        };
        assert_eq!(remaining, vec![keep_item.id], "失败项必须保留库记录");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn reconcile_marks_missing_for_nonexistent_path_without_identity() {
        let conn = setup();
        let a = add_item(&conn, r"D:\__tl_test_missing__\x.exe").unwrap();
        let before: i64 = conn
            .query_row("SELECT is_missing FROM items WHERE id=?1", [a.id], |r| r.get(0))
            .unwrap();
        assert_eq!(before, 0);
        reconcile_items(&conn).expect("reconcile");
        let after: i64 = conn
            .query_row("SELECT is_missing FROM items WHERE id=?1", [a.id], |r| r.get(0))
            .unwrap();
        assert_eq!(after, 1, "路径不存在且无文件ID应标记失效");
    }

    #[test]
    fn detect_type_supports_video_containers() {
        assert_eq!(detect_type(r"D:\Video\clip.mp4"), "video");
        assert_eq!(detect_type(r"D:\Video\clip.MKV"), "video");
        assert_eq!(detect_type(r"D:\Video\clip.m4v"), "video");
        assert_eq!(detect_type(r"D:\Video\clip.webm"), "video");
    }

    #[test]
    fn detect_type_supports_audio_and_keeps_audio_only_containers() {
        assert_eq!(detect_type(r"D:\Music\track.mp3"), "audio");
        assert_eq!(detect_type(r"D:\Music\track.FLAC"), "audio");
        assert_eq!(detect_type(r"D:\Music\track.m4a"), "audio");
        // wma 不在音频扩展名表内（无内嵌封面解析支持），保持通用文件归类
        assert_eq!(detect_type(r"D:\Music\track.wma"), "exe");
    }


    #[test]
    fn macos_app_bundle_and_shell_scripts_classify_and_trash_paths_rejected() {
        let dir = std::env::temp_dir().join(format!("tl_mac_app_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let app = dir.join("Keynote.app");
        std::fs::create_dir_all(&app).unwrap();
        assert_eq!(detect_type(&app.to_string_lossy()), "exe", ".app 目录包应识别为应用而非普通文件夹");
        assert_eq!(classify_by_extension(Some("app")), "exe");
        assert_eq!(classify_by_extension(Some("sh")), "bat");
        assert_eq!(classify_by_extension(Some("zsh")), "bat");
        assert_eq!(classify_by_extension(Some("command")), "bat");
        assert!(!has_user_path_form("/Users/alice/.Trash/Keynote.app"), "macOS 废纸篓路径不得作为合法用户重定位路径");
        assert!(!has_user_path_form("/Volumes/USB/.Trashes/501/doc.pdf"), "外置盘 .Trashes 路径不得作为合法用户重定位路径");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn detect_type_keeps_existing_file_types() {
        assert_eq!(detect_type(r"D:\Images\cover.png"), "image");
        assert_eq!(detect_type(r"D:\Apps\tool.exe"), "exe");
        assert_eq!(detect_type(r"D:\Scripts\build.cmd"), "bat");
        assert_eq!(detect_type(r"D:\Scripts\profile.ps1"), "ps1");
    }

    #[test]
    fn detect_type_supports_text_but_not_source_code() {
        assert_eq!(detect_type(r"D:\Docs\notes.txt"), "text");
        assert_eq!(detect_type(r"D:\Docs\README.MD"), "text");
        assert_eq!(detect_type(r"D:\Conf\app.json"), "text");
        assert_eq!(detect_type(r"D:\Game\mod.info"), "text");
        assert_eq!(detect_type(r"D:\Src\main.py"), "exe");
        assert_eq!(detect_type(r"D:\Docs\report.docx"), "document");
        assert_eq!(detect_type(r"D:\Docs\REPORT.PDF"), "document");
        assert_eq!(detect_type(r"D:\Docs\sheet.xlsx"), "document");
        assert_eq!(detect_type(r"D:\Docs\slides.pptx"), "document");
        assert_eq!(detect_type(r"D:\Misc\data.xyz"), "exe");
    }

    #[test]
    fn scan_dir_tree_finds_relocated_file_by_signature() {
        let base = std::env::temp_dir().join(format!("tl_relocate_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        let target = base.join("sub").join("moved.bin");
        std::fs::create_dir_all(target.parent().unwrap()).unwrap();
        let data: Vec<u8> = (0..50_000u32).map(|i| (i % 97) as u8).collect();
        std::fs::write(&target, &data).unwrap();

        let target_str = target.to_string_lossy().to_string();
        let sig = file_identity::compute_signature(&target_str).expect("sig");
        let rows = vec![MissingSignatureRow {
            id: 42,
            path: "D:/old/moved.bin".to_string(),
            size: sig.size,
            head: sig.head_hash,
            tail: sig.tail_hash,
        }];
        let found = scan_signature_roots(&rows, &[base.to_string_lossy().into_owned()], 1_000_000).unwrap();
        assert_eq!(found.len(), 1, "应按内容签名列出唯一候选");
        assert_eq!(found[0].1.len(), 1);
        assert!(found[0].1[0].to_lowercase().ends_with("moved.bin"));

        let _ = std::fs::remove_dir_all(&base);
    }

    static NEVER_CANCEL: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
    fn idle_ctl() -> ScanControl<'static> {
        ScanControl { cancel: &NEVER_CANCEL, deadline: None, progress: &|_, _| {} }
    }

    /// 造一个有足够条目的目录树（超过检查间隔），让取消/超时/进度在扫描中途生效。
    fn many_entries_tree(tag: &str) -> (std::path::PathBuf, Vec<MissingSignatureRow>) {
        let base = std::env::temp_dir().join(format!("tl_{tag}_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        for d in 0..12 {
            let dir = base.join(format!("d{d}"));
            std::fs::create_dir_all(&dir).unwrap();
            for f in 0..1000 {
                std::fs::write(dir.join(format!("f{f}.txt")), b"").unwrap();
            }
        }
        let target = base.join("d11").join("target.bin");
        std::fs::write(&target, b"cancel-timeout-progress-signature").unwrap();
        let sig = file_identity::compute_signature(&target.to_string_lossy()).unwrap();
        let rows = vec![MissingSignatureRow { id: 9, path: "D:/old.bin".into(), size: sig.size, head: sig.head_hash, tail: sig.tail_hash }];
        (base, rows)
    }

    #[test]
    fn cancelled_scan_stops_without_result() {
        let (base, rows) = many_entries_tree("scan_cancel");
        let cancel = std::sync::atomic::AtomicBool::new(true);
        let ctl = ScanControl { cancel: &cancel, deadline: None, progress: &|_, _| {} };
        let err = scan_for_signatures(&rows, &[base.to_string_lossy().into_owned()], &ctl).unwrap_err();
        assert_eq!(err, SCAN_CANCELLED_MSG, "取消 → 明确说明未完成核验，不返回任何候选");
        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn scan_past_deadline_reports_unverified_and_guides_to_folders() {
        let (base, rows) = many_entries_tree("scan_deadline");
        let ctl = ScanControl { cancel: &NEVER_CANCEL, deadline: Some(std::time::Instant::now()), progress: &|_, _| {} };
        let err = scan_for_signatures(&rows, &[base.to_string_lossy().into_owned()], &ctl).unwrap_err();
        assert!(err.starts_with(SCAN_TIMED_OUT_PREFIX), "{err}");
        assert!(err.contains("未完成唯一性核验") && err.contains("在选定文件夹中找回"), "{err}");
        // 没到截止时间则正常完成并找回唯一候选
        let ctl = ScanControl { cancel: &NEVER_CANCEL, deadline: Some(std::time::Instant::now() + std::time::Duration::from_secs(600)), progress: &|_, _| {} };
        assert_eq!(scan_for_signatures(&rows, &[base.to_string_lossy().into_owned()], &ctl).unwrap().len(), 1);
        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn scan_reports_progress_with_current_root() {
        let (base, rows) = many_entries_tree("scan_progress");
        let root = base.to_string_lossy().into_owned();
        let seen = std::sync::Mutex::new(Vec::<(u64, String)>::new());
        let progress = |n: u64, r: &str| seen.lock().unwrap().push((n, r.to_string()));
        let ctl = ScanControl { cancel: &NEVER_CANCEL, deadline: None, progress: &progress };
        scan_for_signatures(&rows, &[root.clone()], &ctl).unwrap();
        let seen = seen.into_inner().unwrap();
        assert!(seen.len() >= 2, "开始扫描根时与每 {SCAN_PROGRESS_EVERY} 项各回调一次：{}", seen.len());
        assert!(seen.iter().all(|(_, r)| *r == root));
        assert!(seen.windows(2).all(|w| w[0].0 <= w[1].0), "已扫描数单调不减");
        assert!(seen.last().unwrap().0 >= SCAN_PROGRESS_EVERY as u64);
        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn full_scan_without_roots_covers_every_logical_drive() {
        // 不传范围 = 原全盘行为：扫描根就是本机全部盘符，且包含临时目录所在盘
        let roots = resolve_scan_roots(None).unwrap();
        assert_eq!(roots, file_identity::candidate_roots());
        assert!(!roots.is_empty(), "全盘找回至少应有一个盘符");
        let temp = std::env::temp_dir().to_string_lossy().to_lowercase();
        assert!(roots.iter().any(|r| temp.starts_with(&r.to_lowercase())), "临时目录所在盘应在全盘范围内：{roots:?}");
    }

    #[test]
    fn chosen_roots_are_validated_and_nested_ones_collapsed() {
        let base = std::env::temp_dir().join(format!("tl_roots_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        std::fs::create_dir_all(base.join("inner")).unwrap();
        std::fs::create_dir_all(base.join("innerX")).unwrap();
        let outer = base.to_string_lossy().into_owned();
        let inner = base.join("inner").to_string_lossy().into_owned();
        let sibling = base.join("innerX").to_string_lossy().into_owned();
        let dup = if std::path::Path::new(&outer.to_uppercase()).is_dir() {
            outer.to_uppercase()
        } else {
            format!(" {outer} ")
        };
        let roots = resolve_scan_roots(Some(&[inner.clone(), dup, outer.clone()][..])).unwrap();
        assert_eq!(roots.len(), 1, "嵌套/重复只保留最外层：{roots:?}");
        assert_eq!(roots[0].to_lowercase(), outer.to_lowercase());
        let roots = resolve_scan_roots(Some(&[inner.clone(), sibling.clone()][..])).unwrap();
        assert_eq!(roots.len(), 2, "inner 不是 innerX 的父目录");
        assert!(resolve_scan_roots(Some(&[][..])).is_err());
        assert!(resolve_scan_roots(Some(&["relative\\dir".to_string()][..])).is_err());
        assert!(resolve_scan_roots(Some(&[base.join("nope").to_string_lossy().into_owned()][..])).is_err());
        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn chosen_root_limits_scan_and_uniqueness_scope() {
        // 范围外的同内容副本不参与：范围内唯一即回写；包含两份的范围仍判歧义
        let base = std::env::temp_dir().join(format!("tl_scope_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        let data: Vec<u8> = (0..40_000u32).map(|i| (i % 89) as u8).collect();
        let inside = base.join("pick").join("sub").join("moved.bin");
        let outside = base.join("other").join("copy.bin");
        std::fs::create_dir_all(inside.parent().unwrap()).unwrap();
        std::fs::create_dir_all(outside.parent().unwrap()).unwrap();
        std::fs::write(&inside, &data).unwrap();
        std::fs::write(&outside, &data).unwrap();
        let sig = file_identity::compute_signature(&inside.to_string_lossy()).unwrap();
        let rows = vec![MissingSignatureRow { id: 5, path: "D:/old/moved.bin".to_string(), size: sig.size, head: sig.head_hash, tail: sig.tail_hash }];
        let pick = base.join("pick").to_string_lossy().into_owned();
        let found = scan_for_signatures(&rows, &resolve_scan_roots(Some(&[pick][..])).unwrap(), &idle_ctl()).unwrap();
        assert_eq!(found.len(), 1, "选定文件夹内唯一候选");
        assert_eq!(found[0].1.len(), 1);
        assert!(found[0].1[0].to_lowercase().ends_with("moved.bin"));
        let whole = base.to_string_lossy().into_owned();
        let ambig = scan_for_signatures(&rows, &resolve_scan_roots(Some(&[whole][..])).unwrap(), &idle_ctl()).unwrap();
        assert_eq!(ambig.len(), 1);
        assert_eq!(ambig[0].1.len(), 2, "范围内两份 → 列出候选，不自动回写");
        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn scan_for_signatures_skips_ambiguous_multi_candidate() {
        // 同一签名（内容相同）复制到两个文件 → 命中多候选，应判为歧义、不自动回写。
        let base = std::env::temp_dir().join(format!("tl_ambig_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        std::fs::create_dir_all(&base).unwrap();
        let data: Vec<u8> = (0..60_000u32).map(|i| (i % 101) as u8).collect();
        let a = base.join("a.bin");
        let b = base.join("nested").join("b.bin");
        std::fs::create_dir_all(b.parent().unwrap()).unwrap();
        std::fs::write(&a, &data).unwrap();
        std::fs::write(&b, &data).unwrap();

        let sig = file_identity::compute_signature(&a.to_string_lossy()).expect("sig");
        let rows = vec![MissingSignatureRow {
            id: 7,
            path: "D:/old/a.bin".to_string(),
            size: sig.size,
            head: sig.head_hash,
            tail: sig.tail_hash,
        }];

        let found = scan_signature_roots(&rows, &[base.to_string_lossy().into_owned()], 1_000_000).unwrap();
        assert_eq!(found.len(), 1);
        assert_eq!(found[0].1.len(), 2, "歧义命中列出全部候选，不自动回写");

        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn unique_weak_signature_stays_missing_until_confirmed() {
        let base = std::env::temp_dir().join(format!(
            "tl_sig_confirm_{}_{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_nanos())
                .unwrap_or(0)
        ));
        let _ = std::fs::remove_dir_all(&base);
        std::fs::create_dir_all(&base).unwrap();
        let original = base.join("old.bin");
        let moved = base.join("moved.bin");
        let data: Vec<u8> = (0..40_000u32).map(|i| (i % 83) as u8).collect();
        std::fs::write(&original, &data).unwrap();
        let conn = setup();
        let item = add_item(&conn, &original.to_string_lossy()).unwrap();
        let sig = file_identity::compute_signature(&original.to_string_lossy()).unwrap();
        std::fs::rename(&original, &moved).unwrap();
        conn.execute(
            "UPDATE items SET path = ?1, is_missing = 1, sig_size = ?2, sig_head = ?3, sig_tail = ?4 WHERE id = ?5",
            rusqlite::params![
                original.to_string_lossy(),
                sig.size as i64,
                sig.head_hash as i64,
                sig.tail_hash as i64,
                item.id
            ],
        )
        .unwrap();

        let rows = read_missing_signatures(&conn).unwrap();
        let found = scan_signature_roots(&rows, &[base.to_string_lossy().into_owned()], 1_000_000).unwrap();
        assert_eq!(found.len(), 1);
        assert_eq!(found[0].1.len(), 1);
        assert!(found[0].1[0].to_lowercase().ends_with("moved.bin"));
        let missing: i64 = conn
            .query_row("SELECT is_missing FROM items WHERE id=?1", [item.id], |r| r.get(0))
            .unwrap();
        assert_eq!(missing, 1, "弱签名命中不得自动确认、对象保持 missing");

        let choice = vec![(item.id, found[0].1[0].clone())];
        let writes = plan_signature_relocations(&rows, &choice);
        assert_eq!(apply_signature_relocations(&conn, &writes).unwrap(), 1);
        let (path, missing): (String, i64) = conn
            .query_row("SELECT path, is_missing FROM items WHERE id=?1", [item.id], |r| {
                Ok((r.get(0)?, r.get(1)?))
            })
            .unwrap();
        assert!(path.to_lowercase().ends_with("moved.bin"));
        assert_eq!(missing, 0);

        // 确认前文件被改写：复核签名失败，不得回写。
        conn.execute(
            "UPDATE items SET path = ?1, is_missing = 1, sig_size = ?2, sig_head = ?3, sig_tail = ?4 WHERE id = ?5",
            rusqlite::params![
                original.to_string_lossy(),
                sig.size as i64,
                sig.head_hash as i64,
                sig.tail_hash as i64,
                item.id
            ],
        )
        .unwrap();
        std::fs::write(&moved, b"changed-after-scan-should-not-match").unwrap();
        let rows = read_missing_signatures(&conn).unwrap();
        let writes = plan_signature_relocations(&rows, &choice);
        assert!(writes.is_empty(), "签名已变则确认阶段不得回写");
        assert_eq!(apply_signature_relocations(&conn, &writes).unwrap(), 0);
        let missing: i64 = conn
            .query_row("SELECT is_missing FROM items WHERE id=?1", [item.id], |r| r.get(0))
            .unwrap();
        assert_eq!(missing, 1);
        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn unreadable_root_does_not_accept_a_single_candidate() {
        let base = std::env::temp_dir().join(format!("tl_unreadable_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        std::fs::create_dir_all(&base).unwrap();
        let target = base.join("candidate.bin");
        std::fs::write(&target, b"unique-scan-bytes").unwrap();
        let signature = file_identity::compute_signature(&target.to_string_lossy()).unwrap();
        let rows = [MissingSignatureRow {
            id: 1,
            path: "D:/old.bin".into(),
            size: signature.size,
            head: signature.head_hash,
            tail: signature.tail_hash,
        }];
        let file_as_root = target.to_string_lossy().into_owned();
        let err = scan_signature_roots(&rows, &[file_as_root], 1_000).unwrap_err();
        assert!(err.contains("未完成唯一性核验"), "{err}");
        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn clone_disk_identity_keeps_independent_rows_and_tags() {
        let base = std::env::temp_dir().join(format!("tl_clone_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        std::fs::create_dir_all(&base).unwrap();
        let path_a = base.join("a.exe");
        let path_b = base.join("b.exe");
        std::fs::write(&path_a, b"clone-a-payload").unwrap();
        std::fs::write(&path_b, b"clone-b-different").unwrap();
        let conn = setup();
        let item_a = add_item(&conn, &path_a.to_string_lossy()).unwrap();
        let tag = tag_service::add_tag(&conn, "保留", "#5064d8").unwrap();
        tag_service::set_item_tags(&conn, item_a.id, &[tag.id]).unwrap();
        conn.execute(
            "UPDATE items SET volume_serial = 7, file_id = '0000000000000063' WHERE id = ?1",
            [item_a.id],
        )
        .unwrap();
        let meta_b = AddFileMeta {
            path: path_b.to_string_lossy().into_owned(),
            name: "b.exe".into(),
            item_type: "exe",
            identity: Some(FileIdentity {
                volume_serial: 7,
                file_id: 0x63,
            }),
            sig: file_identity::compute_signature(&path_b.to_string_lossy()),
            times: (None, None),
        };
        let (item_b, created) = add_one_with_meta(&conn, &meta_b).unwrap();
        assert!(created, "克隆盘撞车应新建独立行");
        assert_ne!(item_a.id, item_b.id);
        let names: Vec<String> = get_item(&conn, item_a.id)
            .unwrap()
            .tags
            .into_iter()
            .map(|tag| tag.name)
            .collect();
        assert_eq!(names, ["保留"]);
        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn only_denied_subdirectories_are_skipped() {
        use std::io::ErrorKind;
        assert!(skippable_read_dir_error(false, ErrorKind::PermissionDenied));
        assert!(!skippable_read_dir_error(true, ErrorKind::PermissionDenied), "根不可读须整体报错");
        assert!(!skippable_read_dir_error(false, ErrorKind::NotFound), "枚举中断（目录消失）不可当作已扫完");
        assert!(!skippable_read_dir_error(false, ErrorKind::Other));
    }

    #[test]
    fn root_level_windows_dir_is_skipped_but_nested_one_is_scanned() {
        let base = std::env::temp_dir().join(format!("tl_skip_win_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        let sys = base.join("Windows");
        let nested = base.join("proj").join("Windows");
        std::fs::create_dir_all(&sys).unwrap();
        std::fs::create_dir_all(&nested).unwrap();
        std::fs::write(sys.join("dup.bin"), b"skip-root-windows").unwrap();
        let target = nested.join("keep.bin");
        std::fs::write(&target, b"skip-root-windows").unwrap();
        let sig = file_identity::compute_signature(&target.to_string_lossy()).unwrap();
        let rows = [MissingSignatureRow { id: 3, path: "D:/old.bin".into(), size: sig.size, head: sig.head_hash, tail: sig.tail_hash }];
        let found = scan_signature_roots(&rows, &[base.to_string_lossy().into_owned()], 1_000).unwrap();
        assert_eq!(found.len(), 1, "根下 Windows 不参与扫描，嵌套同名目录照常扫描");
        assert_eq!(found[0].1.len(), 1);
        assert!(found[0].1[0].ends_with("keep.bin"));
        std::fs::remove_dir_all(base).unwrap();
    }

    #[test]
    fn toolchain_and_unity_cache_dirs_are_skipped_but_plain_library_is_scanned() {
        let base = std::env::temp_dir().join(format!("tl_skip_cache_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        let unity = base.join("game");
        for d in ["Assets", "ProjectSettings", "Library"] { std::fs::create_dir_all(unity.join(d)).unwrap(); }
        let plain = base.join("docs").join("Library");
        std::fs::create_dir_all(&plain).unwrap();
        std::fs::create_dir_all(base.join("web").join("node_modules")).unwrap();
        std::fs::create_dir_all(base.join("repo").join(".git")).unwrap();
        let body = b"skip-cache-dirs-signature";
        std::fs::write(unity.join("Library").join("dup.bin"), body).unwrap();
        std::fs::write(base.join("web").join("node_modules").join("dup.bin"), body).unwrap();
        std::fs::write(base.join("repo").join(".git").join("dup.bin"), body).unwrap();
        let target = plain.join("keep.bin");
        std::fs::write(&target, body).unwrap();
        let sig = file_identity::compute_signature(&target.to_string_lossy()).unwrap();
        let rows = [MissingSignatureRow { id: 4, path: "D:/old.bin".into(), size: sig.size, head: sig.head_hash, tail: sig.tail_hash }];
        let found = scan_signature_roots(&rows, &[base.to_string_lossy().into_owned()], 1_000).unwrap();
        assert_eq!(found.len(), 1, "缓存目录内的同签名副本不应造成歧义");
        assert_eq!(found[0].1.len(), 1);
        assert!(found[0].1[0].ends_with("keep.bin"), "普通 Library 文件夹须照常扫描：{:?}", found);
        assert!(is_regenerable_cache_dir(&unity, "library"));
        assert!(!is_regenerable_cache_dir(plain.parent().unwrap(), "Library"));
        std::fs::remove_dir_all(base).unwrap();
    }

    #[test]
    fn partial_scan_does_not_accept_a_single_candidate() {
        let base = std::env::temp_dir().join(format!("tl_budget_{}", std::process::id()));
        let first = base.join("first");
        let second = base.join("second");
        std::fs::create_dir_all(&first).unwrap();
        std::fs::create_dir_all(&second).unwrap();
        let target = first.join("candidate.bin");
        std::fs::write(&target, b"same contents").unwrap();
        std::fs::write(second.join("duplicate.bin"), b"same contents").unwrap();
        let signature = file_identity::compute_signature(&target.to_string_lossy()).unwrap();
        let rows = [MissingSignatureRow { id: 1, path: "D:/old.bin".into(), size: signature.size, head: signature.head_hash, tail: signature.tail_hash }];
        let roots = [first.to_string_lossy().into_owned(), second.to_string_lossy().into_owned()];
        assert!(scan_signature_roots(&rows, &roots, 1).unwrap_err().contains("未完成唯一性核验"));
        let both = scan_signature_roots(&rows, &roots, 2).unwrap();
        assert_eq!(both.len(), 1);
        assert_eq!(both[0].1.len(), 2, "两份候选列出但不自动回写");
        assert_eq!(scan_signature_roots(&rows, &roots[..1], 1).unwrap().len(), 1);
        std::fs::remove_dir_all(base).unwrap();
    }

    #[test]
    fn ambiguous_signature_finishes_without_scanning_remaining_entries() {
        let base = std::env::temp_dir().join(format!("tl_scan_done_{}", std::process::id()));
        std::fs::create_dir_all(&base).unwrap();
        for name in ["one.bin", "two.bin", "three.bin"] { std::fs::write(base.join(name), b"same").unwrap(); }
        let signature = file_identity::compute_signature(&base.join("one.bin").to_string_lossy()).unwrap();
        let rows = [MissingSignatureRow { id: 1, path: "D:/old.bin".into(), size: signature.size, head: signature.head_hash, tail: signature.tail_hash }];
        let found = scan_signature_roots(&rows, &[base.to_string_lossy().into_owned()], 2).unwrap();
        assert_eq!(found.len(), 1);
        assert_eq!(found[0].1.len(), 2, "达到候选上限即结束扫描，仍不自动回写");
        std::fs::remove_dir_all(base).unwrap();
    }


    #[test]
    fn user_path_form_accepts_drive_and_unc_rejects_device_volume_recycle() {
        assert!(has_user_path_form(r"C:\Users\a\将删除.exe"));
        assert!(has_user_path_form(r"D:\dir\file"));
        assert!(has_user_path_form(r"\\server\share\file.exe"));
        assert!(has_user_path_form(r"\\?\UNC\server\share\file.exe"), "扩展 UNC 规范化后应接受");
        assert!(has_user_path_form(r"\\?\C:\Users\a\x.exe"));
        assert_eq!(normalize_user_path(r"\\?\UNC\server\share\file.exe"), r"\\server\share\file.exe");
        assert_eq!(normalize_user_path(r"\\?\C:\Users\a\x.exe"), r"C:\Users\a\x.exe");
        assert!(!has_user_path_form(""));
        assert!(!has_user_path_form("relative.exe"));
        assert!(!has_user_path_form(r"\Device\HarddiskVolume1\x"));
        assert!(!has_user_path_form(r"\\.\C:\x"));
        assert!(!has_user_path_form(r"\\?\Volume{12345678-1234-1234-1234-1234567890ab}\x"));
        assert!(!has_user_path_form(r"Volume{12345678-1234-1234-1234-1234567890ab}\0049"));
        assert!(!has_user_path_form(r"C:\$Recycle.Bin\S-1-5-18\00490000000062D879F2CF6D"));
        assert!(!has_user_path_form(r"D:\foo\$Recycle.Bin\xxx"));
    }

    #[test]
    fn accepted_relocate_path_requires_existing_user_path() {
        let dir = std::env::temp_dir().join(format!("tl-relocate-ok-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let f = dir.join("keep-name.exe");
        std::fs::write(&f, b"x").unwrap();
        let p = f.to_str().unwrap();
        assert!(accepted_relocate_path(p).is_some(), "真实存在的绝对路径应可持久化");
        std::fs::remove_file(&f).unwrap();
        assert!(accepted_relocate_path(p).is_none(), "刚删除的路径不得持久化");
        std::fs::remove_dir_all(&dir).unwrap();
        assert!(accepted_relocate_path(r"C:\__tl_no_such__\a.exe").is_none());
        assert!(accepted_relocate_path(r"\Device\HarddiskVolume1\x").is_none());
    }

    #[test]
    fn revert_launch_restores_name_when_relocated_target_is_gone() {
        let conn = setup();
        conn.execute(
            "INSERT INTO items (name, path, type, is_missing) VALUES ('将删除.exe', 'D:\\old\\将删除.exe', 'exe', 0)",
            [],
        )
        .unwrap();
        let id: i64 = conn
            .query_row("SELECT id FROM items WHERE name = '将删除.exe'", [], |r| r.get(0))
            .unwrap();
        // 模拟 resolve 已把路径/名称改成异常 basename，且该路径不存在
        conn.execute(
            "UPDATE items SET path = 'D:\\ghost\\00490000000062D879F2CF6D', name = '00490000000062D879F2CF6D', is_missing = 0 WHERE id = ?1",
            [id],
        )
        .unwrap();
        revert_launch_if_target_gone(
            &conn,
            id,
            r"D:\old\将删除.exe",
            "将删除.exe",
            r"D:\ghost\00490000000062D879F2CF6D",
        )
        .unwrap();
        let (name, path, missing): (String, String, i64) = conn
            .query_row(
                "SELECT name, path, is_missing FROM items WHERE id = ?1",
                [id],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
            )
            .unwrap();
        assert_eq!(name, "将删除.exe");
        assert_eq!(path, r"D:\old\将删除.exe");
        assert_eq!(missing, 1);
    }

    #[test]
    fn revert_launch_does_not_mark_missing_when_target_still_exists() {
        let conn = setup();
        let dir = std::env::temp_dir().join(format!("tl-launch-still-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let f = dir.join("alive.exe");
        std::fs::write(&f, b"x").unwrap();
        let p = f.to_str().unwrap().to_string();
        conn.execute(
            "INSERT INTO items (name, path, type, is_missing) VALUES ('alive.exe', ?1, 'exe', 0)",
            [&p],
        )
        .unwrap();
        let id: i64 = conn
            .query_row("SELECT id FROM items WHERE name = 'alive.exe'", [], |r| r.get(0))
            .unwrap();
        revert_launch_if_target_gone(&conn, id, &p, "alive.exe", &p).unwrap();
        let missing: i64 = conn
            .query_row("SELECT is_missing FROM items WHERE id = ?1", [id], |r| r.get(0))
            .unwrap();
        assert_eq!(missing, 0, "目标仍在时不得因启动失败标丢失（权限/无关联等）");
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn apply_reconcile_skips_unusable_relocate_and_marks_missing() {
        let conn = setup();
        conn.execute(
            "INSERT INTO items (name, path, type, is_missing) VALUES ('将删除.exe', 'D:\\old\\将删除.exe', 'exe', 0)",
            [],
        )
        .unwrap();
        let id: i64 = conn
            .query_row("SELECT id FROM items WHERE name = '将删除.exe'", [], |r| r.get(0))
            .unwrap();
        let writes = vec![ReconcileWrite::Relocate {
            id,
            new_path: r"\Device\HarddiskVolume1\00490000000062D879F2CF6D".to_string(),
            new_name: "00490000000062D879F2CF6D".to_string(),
            new_type: "exe",
            new_sig: None,
            new_times: (None, None),
            expected: ReconcileGuard {
                path: r"D:\old\将删除.exe".to_string(),
                is_missing: 0,
            },
        }];
        apply_reconcile(&conn, &writes).unwrap();
        let (name, path, missing): (String, String, i64) = conn
            .query_row(
                "SELECT name, path, is_missing FROM items WHERE id = ?1",
                [id],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
            )
            .unwrap();
        assert_eq!(name, "将删除.exe", "异常路径不得覆盖显示名");
        assert_eq!(path, r"D:\old\将删除.exe");
        assert_eq!(missing, 1);
    }


    #[test]
    fn revert_launch_cas_does_not_overwrite_newer_path() {
        let conn = setup();
        conn.execute(
            "INSERT INTO items (name, path, type, is_missing) VALUES ('将删除.exe', 'D:\\old\\将删除.exe', 'exe', 0)",
            [],
        )
        .unwrap();
        let id: i64 = conn
            .query_row("SELECT id FROM items WHERE name = '将删除.exe'", [], |r| r.get(0))
            .unwrap();
        // 模拟启动用的幽灵路径已写入，但回写前其它进程已重定位到新路径
        conn.execute(
            "UPDATE items SET path = 'D:\\alive\\将删除.exe', name = '将删除.exe', is_missing = 0 WHERE id = ?1",
            [id],
        )
        .unwrap();
        revert_launch_if_target_gone(
            &conn,
            id,
            r"D:\old\将删除.exe",
            "将删除.exe",
            r"D:\ghost\00490000000062D879F2CF6D",
        )
        .unwrap();
        let (name, path, missing): (String, String, i64) = conn
            .query_row(
                "SELECT name, path, is_missing FROM items WHERE id = ?1",
                [id],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
            )
            .unwrap();
        assert_eq!(path, r"D:\alive\将删除.exe", "CAS 未命中时不得打回 old_path");
        assert_eq!(name, "将删除.exe");
        assert_eq!(missing, 0);
    }

    #[test]
    fn path_presence_treats_permission_as_indeterminate_not_absent() {
        assert_eq!(
            path_presence_from_io_kind(std::io::ErrorKind::NotFound),
            PathPresence::Absent
        );
        assert_eq!(
            path_presence_from_io_kind(std::io::ErrorKind::PermissionDenied),
            PathPresence::Indeterminate
        );
        assert_eq!(
            path_presence_from_io_kind(std::io::ErrorKind::Other),
            PathPresence::Indeterminate
        );
    }


}
