// ============================================================================
// data_commands.rs — 数据目录 / 导入 / 导出 / 备份
// ============================================================================
// 设计要点：
// - 导出/备份/迁移统一走 SQLite Online Backup API（rusqlite backup feature），
//   页级一致快照，不受 WAL 未 checkpoint、文件句柄占用影响。
// - 数据目录重定向存放在 exe 旁 datapath.json（见 path_service），因为"数据在哪"
//   这一指针不能存在数据库自身内。切换目录 / 导入数据后需重启应用生效。
// - 导入前自动把当前库备份到 Backups/，操作可回退。
// ============================================================================

use crate::db::Database;
use crate::extensions::fs_util;
use crate::services::path_service;
use rusqlite::backup::Backup;
use rusqlite::Connection;
use std::path::{Path, PathBuf};
use tauri::State;

const DB_FILE_NAME: &str = "taglauncher.db";
const BACKUPS_DIR_NAME: &str = "Backups";
/// 自动备份文件名前缀，快照完成后原子落位。
const AUTO_BACKUP_PREFIX: &str = "taglauncher_auto_";
/// 自动备份间隔
const AUTO_BACKUP_INTERVAL: std::time::Duration = std::time::Duration::from_secs(24 * 60 * 60);
/// 各类备份的保留数量；手动备份（taglauncher_backup_）不自动清理
const BACKUP_RETENTION: [(&str, usize); 3] = [
    (AUTO_BACKUP_PREFIX, 7),
    ("taglauncher_pre_import_", 5),
    ("taglauncher_pre_restore_", 5),
];
/// 迁移中的临时文件名（同目录先写临时名再 rename 为终名，保证迁移原子性）
const MIGRATING_FILE_NAME: &str = "taglauncher.db.migrating";

#[derive(serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub struct DataDirectoryInfo {
    /// 当前生效的数据目录
    pub save_dir: String,
    /// 默认数据目录（%LOCALAPPDATA%\TagLauncher\Save\）
    pub default_save_dir: String,
    /// 是否使用了自定义目录
    pub is_custom: bool,
    /// 数据库文件大小（字节，文件缺失时为 0）
    pub db_size_bytes: u64,
    /// 备份目录
    pub backups_dir: String,
}

#[tauri::command]
pub fn get_data_directory_info(app: tauri::AppHandle) -> Result<DataDirectoryInfo, String> {
    let paths = path_service::resolve_app_paths(&app)?;
    let default_dir = path_service::default_save_dir(&paths.root_dir);
    let db_path = paths.save_dir.join(DB_FILE_NAME);
    Ok(DataDirectoryInfo {
        save_dir: paths.save_dir.to_string_lossy().to_string(),
        default_save_dir: default_dir.to_string_lossy().to_string(),
        is_custom: paths.save_dir != default_dir,
        db_size_bytes: std::fs::metadata(&db_path).map(|m| m.len()).unwrap_or(0),
        backups_dir: paths
            .save_dir
            .join(BACKUPS_DIR_NAME)
            .to_string_lossy()
            .to_string(),
    })
}

/// 切换数据目录。migrate=true 时把当前数据库快照到新目录；
/// 新目录已存在数据库时拒绝迁移覆盖（改用 migrate=false 直接采用该库）。
/// 返回后需要重启应用才能生效。
/// migrate=true 时会整库快照到新目录（阻塞），故用 (async) 放到工作线程；
/// DB 锁只在同步的 snapshot_live_db 小段内持有并随即释放，无跨 await 持锁。
/// 跨平台等价路径判定：兼容大小写、斜杠方向与 macOS `/var` ↔ `/private/var` 符号链接。
fn paths_equivalent(a: &Path, b: &Path) -> bool {
    if let (Ok(ca), Ok(cb)) = (std::fs::canonicalize(a), std::fs::canonicalize(b)) {
        return ca == cb;
    }
    let norm = |p: &Path| -> String {
        let base = if let (Some(parent), Some(name)) = (p.parent(), p.file_name()) {
            if let Ok(cp) = std::fs::canonicalize(parent) {
                cp.join(name)
            } else {
                p.to_path_buf()
            }
        } else {
            p.to_path_buf()
        };
        let s = base.to_string_lossy().replace('/', "\\");
        let trimmed = s.trim_end_matches('\\');
        if trimmed.ends_with(':') || trimmed.is_empty() {
            s
        } else {
            trimmed.to_string()
        }
    };
    let na = norm(a);
    let nb = norm(b);
    if cfg!(any(windows, target_os = "macos")) {
        na.eq_ignore_ascii_case(&nb)
    } else {
        na == nb
    }
}

#[tauri::command(async)]
pub fn set_data_directory(
    app: tauri::AppHandle,
    db: State<Database>,
    new_dir: String,
    migrate: bool,
) -> Result<(), String> {
    crate::db::ensure_writes_allowed()?;
    let paths = path_service::resolve_app_paths(&app)?;
    let raw_dir = PathBuf::from(new_dir.trim());
    if raw_dir.as_os_str().is_empty() {
        return Err("目标目录不能为空".to_string());
    }
    // 相对路径一律锚定到应用根目录：否则创建目录按当前 CWD 解析、重启后
    // read_data_dir_redirect 又按新 CWD 解析，数据目录随启动方式漂移。
    let new_dir = if raw_dir.is_absolute() {
        raw_dir
    } else {
        paths.root_dir.join(raw_dir)
    };
    if paths_equivalent(&new_dir, &paths.save_dir) {
        return Err("目标目录与当前数据目录相同".to_string());
    }

    std::fs::create_dir_all(&new_dir).map_err(|e| format!("无法创建目标目录: {}", e))?;

    // 可写性探测
    let probe = new_dir.join(".taglauncher_write_probe");
    std::fs::write(&probe, b"probe").map_err(|e| format!("目标目录不可写: {}", e))?;
    std::fs::remove_file(&probe).ok();

    // 在整库快照、落位与重定向前加 replacement 互斥锁，避免与并发恢复/迁移竞争。
    let _replacement = db.begin_replacement()?;
    let target_db = new_dir.join(DB_FILE_NAME);
    let mut staged = None;
    if migrate {
        if target_db.exists() {
            return Err(
                "目标目录已存在 TagLauncher 数据库。若要使用该目录中的数据，请选择“直接使用目标目录数据”。"
                    .to_string(),
            );
        }
        // 原子迁移：先快照到同目录临时文件再 rename 落位。直接以终名写入时断电/崩溃
        // 会留下半成品 taglauncher.db——此后既不能迁移（目标已存在）也不能采用（库不完整）。
        let temp_db = new_dir.join(MIGRATING_FILE_NAME);
        // 进入迁移前清理上次中断残留的同名临时文件（含 WAL 旁文件）
        let temp_str = temp_db.to_string_lossy().to_string();
        for suffix in ["", "-wal", "-shm"] {
            let _ = std::fs::remove_file(format!("{}{}", temp_str, suffix));
        }
        snapshot_live_db(&db, &temp_db)?;
        staged = Some(StagedFile(temp_db));
    } else if target_db.exists() {
        // 采用目标目录已有库：先校验它是合法的 TagLauncher 库，
        // 否则重定向后下次启动会因损坏/不兼容库直接起不来。
        let source_version = validate_importable_db(&target_db)?;
        let current_version = crate::db::live_schema_version(&db);
        if current_version > 0 && source_version > current_version {
            return Err(format!(
                "目标目录中的数据库 schema 版本(v{})高于当前应用支持的版本(v{})，请升级 TagLauncher 后再使用该目录",
                source_version, current_version
            ));
        }
    }

    let moved_db = if let Some(staged) = staged {
        std::fs::rename(&staged.0, &target_db)
            .map_err(|e| format!("迁移失败：无法将快照落位到目标目录: {e}"))?;
        true
    } else {
        false
    };
    let default_dir = path_service::default_save_dir(&paths.root_dir);
    let redirect = if paths_equivalent(&new_dir, &default_dir) { None } else { Some(new_dir.as_path()) };
    if let Err(e) = path_service::write_data_dir_redirect(&paths.root_dir, redirect) {
        // 重定向写入失败时清理刚落位的迁移副本，防止重试被误判为「目标目录已存在数据库」
        if moved_db {
            let target_str = target_db.to_string_lossy().to_string();
            for suffix in ["", "-wal", "-shm"] {
                let _ = std::fs::remove_file(format!("{}{}", target_str, suffix));
            }
        }
        return Err(e);
    }
    // 重定向已生效：重启前对当前（旧）库的写入都会随重启丢失，冻结写入
    db.freeze_writes();
    Ok(())
}

/// 恢复默认数据目录（%LOCALAPPDATA%\TagLauncher\Save\）。返回后需重启生效。
#[tauri::command(async)]
pub fn reset_data_directory(app: tauri::AppHandle, db: State<Database>) -> Result<(), String> {
    crate::db::ensure_writes_allowed()?;
    let paths = path_service::resolve_app_paths(&app)?;
    let default_dir = path_service::default_save_dir(&paths.root_dir);
    if paths_equivalent(&paths.save_dir, &default_dir) {
        return Err("当前已使用默认数据目录".to_string());
    }
    let default_db = default_dir.join(DB_FILE_NAME);
    if default_db.exists() {
        let source_version = validate_importable_db(&default_db)?;
        let current_version = crate::db::live_schema_version(&db);
        if current_version > 0 && source_version > current_version {
            return Err(format!(
                "默认目录中的数据库 schema 版本(v{})高于当前应用支持的版本(v{})，请升级 TagLauncher 后再恢复",
                source_version, current_version
            ));
        }
    }
    let _replacement = db.begin_replacement()?;
    path_service::write_data_dir_redirect(&paths.root_dir, None)?;
    // 与 set_data_directory 同理：重启前对当前库的写入都会随重启丢失，冻结写入
    db.freeze_writes();
    Ok(())
}

/// 一键备份：把当前库快照到 Save/Backups/taglauncher_backup_<UTC时间戳>.db，返回备份文件路径。
/// 本机灾备：**不剔除敏感配置**，保留完整数据（含 AI 密钥）以支持从备份完整恢复。
/// Backups/ 位于本机 Save/ 内，安全面等同主库（主库本就明文存密钥），保留不扩大泄露面；
/// 真正的对外分享出口是 export_data，那里才剔除密钥。
#[tauri::command(async)]
pub fn backup_data(app: tauri::AppHandle, db: State<Database>) -> Result<String, String> {
    let paths = path_service::resolve_app_paths(&app)?;
    let backups_dir = paths.save_dir.join(BACKUPS_DIR_NAME);
    std::fs::create_dir_all(&backups_dir).map_err(|e| format!("无法创建备份目录: {}", e))?;

    let target = backups_dir.join(format!("taglauncher_backup_{}.db", utc_timestamp_compact()));
    snapshot_live_db(&db, &target)?;
    Ok(target.to_string_lossy().to_string())
}

/// 自动本地备份：最新自动备份不存在或已满 24h 时快照一份，然后按 BACKUP_RETENTION 清理旧备份。
/// 写入冻结（切换目录 / 导入 / 恢复后待重启）时不做任何事。返回新写入的备份路径。
pub fn run_auto_backup(db: &Database, backups_dir: &Path) -> Result<Option<PathBuf>, String> {
    if crate::db::writes_frozen() || crate::lifecycle::is_shutting_down() {
        return Ok(None);
    }
    std::fs::create_dir_all(backups_dir).map_err(|e| format!("无法创建备份目录: {}", e))?;
    fs_util::cleanup_stale_temp_files(backups_dir, std::time::Duration::from_secs(600));
    let due = match backup_files(backups_dir, AUTO_BACKUP_PREFIX).first() {
        // 时钟回拨导致修改时间在未来时按到期处理，宁可多备份一次
        Some(latest) => std::fs::metadata(latest)
            .and_then(|m| m.modified())
            .ok()
            .and_then(|t| t.elapsed().ok())
            .map_or(true, |age| age >= AUTO_BACKUP_INTERVAL),
        None => true,
    };
    let created = if due {
        let target = backups_dir.join(format!(
            "{AUTO_BACKUP_PREFIX}{}.db",
            utc_timestamp_compact()
        ));
        if !snapshot_if_running(db, &target)? {
            return Ok(None);
        }
        Some(target)
    } else {
        None
    };
    for (prefix, keep) in BACKUP_RETENTION {
        if crate::lifecycle::is_shutting_down() {
            break;
        }
        for old in backup_files(backups_dir, prefix).into_iter().skip(keep) {
            if let Err(e) = std::fs::remove_file(&old) {
                log::warn!("[backup] 清理旧备份 {:?} 失败: {}", old, e);
            }
        }
    }
    Ok(created)
}

/// 列出备份目录中某一前缀的 `.db` 备份，按文件名（含 UTC 时间戳）从新到旧排序。
fn backup_files(backups_dir: &Path, prefix: &str) -> Vec<PathBuf> {
    let mut files: Vec<PathBuf> = std::fs::read_dir(backups_dir)
        .into_iter()
        .flatten()
        .filter_map(|e| e.ok())
        .map(|e| e.path())
        .filter(|p| {
            p.file_name()
                .and_then(|n| n.to_str())
                .is_some_and(|n| n.starts_with(prefix) && n.ends_with(".db"))
        })
        .collect();
    files.sort_by(|a, b| b.file_name().cmp(&a.file_name()));
    files
}

/// 导出数据：把当前库快照到用户指定的 .db 文件（副本剔除敏感键，供安全分享）。
/// 阻塞式整库拷贝，用 (async) 放到工作线程；DB 锁只在同步的 snapshot 小段内持有并随即释放。
#[tauri::command(async)]
pub fn export_data(
    app: tauri::AppHandle,
    db: State<Database>,
    target_path: String,
) -> Result<(), String> {
    let target = PathBuf::from(target_path.trim());
    if target.as_os_str().is_empty() {
        return Err("导出路径不能为空".to_string());
    }
    // 防御：目标就是实库自身时，Backup 自拷贝会静默"成功"（no-op），误导用户以为导出了数据；
    // macOS 上原子 rename 覆盖实库更会丢失脱敏前的本机凭据与后续写入。
    let live_path = path_service::resolve_app_paths(&app)?.save_dir.join(DB_FILE_NAME);
    if paths_equivalent(&target, &live_path) {
        return Err("导出目标不能是当前正在使用的数据库文件".to_string());
    }
    export_sanitized_db(&db, &target)
}

/// 崩溃与同步盘安全的脱敏导出：
/// 先把实库快照到系统私有临时文件并完成 `DELETE ai.*/sync.* + VACUUM` 物理脱敏，
/// 再拷贝到目标同目录唯一临时文件、`sync_all()` 刷盘后原子落位到 `target`。
/// 全程绝不在用户指定的目标目录（可能位于 OneDrive/Dropbox/共享盘）暴露哪怕一毫秒的未脱敏明文副本，
/// 即使导出中途进程崩溃或断电，也不会在目标路径留下半截或含密钥的文件。
pub fn export_sanitized_db(db: &Database, target: &Path) -> Result<(), String> {
    if let Some(parent) = target.parent() {
        if !parent.as_os_str().is_empty() {
            std::fs::create_dir_all(parent).map_err(|e| format!("无法创建导出目录: {}", e))?;
        }
    }
    let staged = std::env::temp_dir().join(format!(
        "taglauncher_export_{}_{}.db",
        std::process::id(),
        utc_timestamp_compact()
    ));
    let _staged_guard = StagedFile(staged.clone());
    snapshot_live_db(db, &staged)?;
    strip_sensitive_keys(&staged)?;

    let sibling_tmp = fs_util::unique_sibling_temp_path(target);
    if let Err(e) = std::fs::copy(&staged, &sibling_tmp) {
        let _ = std::fs::remove_file(&sibling_tmp);
        return Err(format!("无法写入导出临时文件 {:?}: {}", sibling_tmp, e));
    }
    if let Err(e) = fs_util::sync_file_data(&sibling_tmp) {
        let _ = std::fs::remove_file(&sibling_tmp);
        return Err(e);
    }
    fs_util::atomic_replace_file(&sibling_tmp, target)
}

/// 导入数据：校验来源库 → 自动备份当前库 → 覆盖当前库文件。
/// 返回自动备份文件路径。调用方应在成功后立即重启应用。
/// 阻塞式整库拷贝，用 (async) 放到工作线程；DB 锁只在同步的快照/覆盖小段内持有并随即释放
/// （函数体无 await）。覆盖中途失败会**自动用安全备份回滚**实库，避免半成品损坏数据。
#[tauri::command(async)]
pub fn import_data(
    app: tauri::AppHandle,
    db: State<Database>,
    source_path: String,
) -> Result<String, String> {
    crate::db::ensure_writes_allowed()?;
    let source = PathBuf::from(source_path.trim());

    // 防御：来源就是实库自身时，"先快照安全备份 → 再覆盖实库"会变成自己灌自己（no-op），
    // 用户以为导入了数据其实什么都没发生（与 export 侧的自身防御同理）。
    let live_path = path_service::resolve_app_paths(&app)?.save_dir.join(DB_FILE_NAME);
    if paths_equivalent(&source, &live_path) {
        return Err("导入来源不能是当前正在使用的数据库文件".to_string());
    }

    // 先把来源拷到临时文件再校验/灌库：直接打开用户选中的文件会拒绝只读位置
    // （只读共享盘/只读属性），且 WAL 来源在读写打开时会被恢复+checkpoint 静默改写。
    // WAL/SHM 旁文件一并暂存：WAL 模式下来源库的最近提交可能还在 -wal 里，
    // 只拷主文件会静默丢掉这部分数据；暂存后 WAL 在临时副本上回放，不碰用户原文件。
    let staged = std::env::temp_dir().join(format!(
        "taglauncher_import_{}_{}.db",
        std::process::id(),
        utc_timestamp_compact()
    ));
    // 暂存守卫先于一切写入建立：任一步失败（含主文件 copy 半截）都清理暂存
    let staged_guard = StagedFile(staged.clone());
    stage_import_source(&source, &staged)?;
    let source_version = validate_importable_db(&staged)?;
    let source = staged;

    // 版本区间校验：来源库 schema 不得高于当前应用支持的版本（= 当前实库已迁移到的版本），
    // 否则导入后可能触发不兼容 / 破坏性迁移。
    let current_version = crate::db::live_schema_version(&db);
    if current_version > 0 && source_version > current_version {
        return Err(format!(
            "来源库 schema 版本(v{})高于当前应用支持的版本(v{})，请升级 TagLauncher 后再导入",
            source_version, current_version
        ));
    }

    // 导入前自动备份当前库（可回退）
    let paths = path_service::resolve_app_paths(&app)?;
    let backups_dir = paths.save_dir.join(BACKUPS_DIR_NAME);
    std::fs::create_dir_all(&backups_dir).map_err(|e| format!("无法创建备份目录: {}", e))?;
    let safety_backup =
        backups_dir.join(format!("taglauncher_pre_import_{}.db", utc_timestamp_compact()));
    snapshot_live_db(&db, &safety_backup)?;

    // 与云恢复同一策略：导入后保留本机 AI / WebDAV 凭据，避免被来源库覆盖。
    // 覆盖→回填凭据→冻结全程持有 pause_readers，防止窗口期内并发读/维护任务访问半状态库。
    let _replacement = db.begin_replacement()?;
    let local_secrets = crate::commands::sync_commands::read_local_secrets(&db)?;
    let _pause = db.pause_readers();

    // 用 Backup API 把来源库内容灌入"当前打开的连接"（避免 Windows 文件占用/页缓存不一致）。
    // 一旦覆盖失败，立即用安全备份把实库回滚到导入前状态，再返回错误。
    if let Err(e) = overwrite_live_from(&db, &source) {
        return match overwrite_live_from(&db, &safety_backup) {
            Ok(()) => Err(format!("导入失败，已自动回滚到导入前状态：{}", e)),
            Err(re) => Err(format!(
                "导入失败且自动回滚也失败：{}（原始错误：{}）。可手动用安全备份恢复：{}",
                re,
                e,
                safety_backup.to_string_lossy()
            )),
        };
    }

    // 凭据回填失败不影响导入本身（数据已覆盖完成）：与 sync_restore 同口径——
    // 先冻结写入再返回说明文案，避免前端走"导入失败"分支让用户在已被覆盖的新库上继续操作。
    if let Err(e) = crate::commands::sync_commands::reapply_local_secrets(&db, &local_secrets) {
        db.freeze_writes();
        return Err(format!(
            "数据已导入，但保留本机凭据失败（{}），AI/云同步凭据需在重启后重新填写。原数据备份：{}",
            e,
            safety_backup.to_string_lossy()
        ));
    }
    drop(staged_guard);

    // 实库内容已被来源库覆盖：重启前的一切后续写入都会随重启丢失，冻结写入
    db.freeze_writes();
    Ok(safety_backup.to_string_lossy().to_string())
}

/// 把来源主库和旁文件拷到暂存。WAL 若存在或无法判断是否存在，必须成功复制，
/// 否则报错并停止导入（尚未覆盖实库）。SHM 可重建：复制失败只记日志。
pub(crate) fn stage_import_source(source: &Path, staged: &Path) -> Result<(), String> {
    std::fs::copy(source, staged).map_err(|e| format!("无法读取来源文件: {}", e))?;
    stage_wal_sidecar(source, staged)?;
    stage_shm_sidecar(source, staged);
    Ok(())
}

fn sidecar_path(base: &Path, suffix: &str) -> PathBuf {
    PathBuf::from(format!("{}{}", base.to_string_lossy(), suffix))
}

/// 旁文件是否存在。`exists()` 会把权限/IO 错误当成「不存在」，WAL 必须闭门：查不到就失败。
fn sidecar_present(path: &Path, label: &str) -> Result<bool, String> {
    map_sidecar_presence(path, label, path.try_exists())
}

fn map_sidecar_presence(
    path: &Path,
    label: &str,
    result: Result<bool, std::io::Error>,
) -> Result<bool, String> {
    result.map_err(|e| {
        format!(
            "无法确认来源{label} {:?} 是否存在，已取消导入以免丢失最近提交: {}",
            path, e
        )
    })
}

pub(crate) fn stage_wal_sidecar(source: &Path, staged: &Path) -> Result<(), String> {
    let wal = sidecar_path(source, "-wal");
    if !sidecar_present(&wal, " WAL")? {
        return Ok(());
    }
    let dest = sidecar_path(staged, "-wal");
    std::fs::copy(&wal, &dest).map_err(|e| {
        format!(
            "无法复制来源 WAL（最近提交可能尚未写入主库），已取消导入以免覆盖当前库: {}",
            e
        )
    })?;
    Ok(())
}

fn stage_shm_sidecar(source: &Path, staged: &Path) {
    let shm = sidecar_path(source, "-shm");
    match sidecar_present(&shm, " SHM") {
        Ok(true) => {
            let dest = sidecar_path(staged, "-shm");
            if let Err(e) = std::fs::copy(&shm, &dest) {
                // SHM 是 WAL 索引，打开时可由 SQLite 重建，不阻断导入。
                log::warn!("[import] 来源 SHM {:?} 暂存失败（可重建，继续导入）: {}", shm, e);
            }
        }
        Ok(false) => {}
        Err(e) => {
            log::warn!("[import] 无法确认来源 SHM 是否存在（可重建，继续导入）: {}", e);
        }
    }
}

/// 作用域结束时清理数据库暂存文件及其 WAL、SHM 旁文件。
pub(super) struct StagedFile(pub(super) PathBuf);
impl Drop for StagedFile {
    fn drop(&mut self) {
        let s = self.0.to_string_lossy().to_string();
        let _ = std::fs::remove_file(&self.0);
        for suffix in ["-wal", "-shm"] {
            let _ = std::fs::remove_file(format!("{}{}", s, suffix));
        }
    }
}

/// 重启应用（数据目录切换 / 导入完成后调用）。
#[tauri::command]
pub async fn restart_app(app: tauri::AppHandle) -> Result<(), String> {
    // 系统查询期间保留重启请求。等待放在阻塞线程，留出 UI 线程接收会话结果。
    if crate::lifecycle::is_os_session_ending() {
        let resume = tauri::async_runtime::spawn_blocking(|| {
            crate::lifecycle::sleep_or_shutdown(std::time::Duration::ZERO)
        })
        .await
        .map_err(|e| format!("等待系统会话结果失败：{e}"))?;
        if !resume {
            return Ok(());
        }
    }
    if !crate::lifecycle::is_shutting_down() {
        app.request_restart();
    }
    Ok(())
}

// ---------------------------------------------------------------------------
// 内部工具
// ---------------------------------------------------------------------------

/// 把当前打开的库在线快照到目标文件（页级一致，不依赖 WAL checkpoint）。
/// pub 以便集成测试验证备份/导出的整库快照原语（命令层带 State，测其内部逻辑函数）。
pub fn snapshot_live_db(db: &Database, target: &Path) -> Result<(), String> {
    if write_snapshot(target, |dst| copy_snapshot(&db.get_conn(), dst))? {
        Ok(())
    } else {
        Err("应用正在退出，已取消快照".into())
    }
}

/// 本机自动备份和云备份使用独立读快照。退出或数据切换时取消，目标文件保持原样。
pub(super) fn snapshot_if_running(db: &Database, target: &Path) -> Result<bool, String> {
    write_snapshot(target, |dst| {
        db.with_backup_reader(|src| copy_snapshot(src, dst))
    })
}

fn copy_snapshot(src: &Connection, dst: &mut Connection) -> Result<bool, String> {
    use crate::lifecycle::is_shutting_down;
    if is_shutting_down() {
        return Ok(false);
    }
    let backup = Backup::new(src, dst).map_err(|e| format!("备份失败: {e}"))?;
    run_backup_with_timeout(&backup, is_shutting_down).map_err(|e| format!("备份失败: {e}"))
}

fn write_snapshot(
    target: &Path,
    copy: impl FnOnce(&mut Connection) -> Result<bool, String>,
) -> Result<bool, String> {
    use crate::lifecycle::is_shutting_down;
    if is_shutting_down() {
        return Ok(false);
    }
    if let Some(parent) = target.parent() {
        if !parent.as_os_str().is_empty() {
            std::fs::create_dir_all(parent)
                .map_err(|e| format!("无法创建目标目录 {:?}: {}", parent, e))?;
        }
    }
    // 统一先快照到同目录唯一临时文件 → 关闭句柄 → sync_all 刷盘 → 原子落位终名，
    // 保证一键备份、导入/云恢复安全备份、自动备份与迁移快照在崩溃或断电时均不会留下半截 .db。
    let temp = fs_util::unique_sibling_temp_path(target);
    let temp_guard = StagedFile(temp.clone());
    {
        let mut dst = Connection::open(&temp)
            .map_err(|e| format!("无法创建目标临时数据库 {:?}: {}", temp, e))?;
        if !copy(&mut dst)? {
            return Ok(false);
        }
    }
    fs_util::sync_file_data(&temp)?;
    if is_shutting_down() {
        return Ok(false);
    }
    fs_util::atomic_replace_file(&temp, target)?;
    drop(temp_guard);
    Ok(true)
}

/// 每批检查取消信号，Busy/Locked 重试受累计时限约束。
fn run_backup_with_timeout(backup: &Backup, cancel: impl Fn() -> bool) -> Result<bool, String> {
    use rusqlite::backup::StepResult;
    const TIMEOUT: std::time::Duration = std::time::Duration::from_secs(15);
    let start = std::time::Instant::now();
    loop {
        if cancel() {
            return Ok(false);
        }
        match backup.step(64) {
            Ok(StepResult::Done) => return Ok(true),
            Ok(StepResult::More) => {}
            Ok(StepResult::Busy) | Ok(StepResult::Locked) => {
                if start.elapsed() > TIMEOUT {
                    return Err("目标数据库正被其它程序占用，操作超时（请关闭占用方后重试）".to_string());
                }
                std::thread::sleep(std::time::Duration::from_millis(50));
            }
            Ok(_) => {} // non_exhaustive：未来新增变体按未完成继续轮询
            Err(e) => return Err(e.to_string()),
        }
    }
}

/// 从**对外导出**副本中剔除敏感配置（AI 密钥、WebDAV 凭据等），避免密钥随可分享的 .db 外泄。
/// 剔除范围与 is_sensitive_setting_key / strip_cloud_secrets 保持一致（ai.* 与 sync.*）：
/// sync.password 同为明文凭据，缺一即形成脱敏旁路。
/// 仅 export_data（用户主动导出到任意路径，真正的分享出口）调用；
/// backup_data（本机灾备）、import 的 safety_backup、数据目录迁移均保留密钥以支持完整恢复。
/// DELETE 后立即 VACUUM 重写文件，确保密钥明文不残留在被释放的空闲页里（否则可被 strings/hex 还原）。
/// 实现单源在 db::strip_sensitive_keys_in_file（与云端副本剔除共用）。
/// pub 以便集成测试验证导出副本已剔除 ai.*/sync.* 且明文不残留于文件字节。
pub fn strip_sensitive_keys(db_file: &Path) -> Result<(), String> {
    crate::db::strip_sensitive_keys_in_file(db_file)
}

/// 用来源库内容覆盖当前打开的库（Backup API，页级一致）。用于导入及导入失败回滚。
/// 只在内部短暂持有 db 锁，调用方保证前后不重叠持锁。
/// pub 以便集成测试验证导入覆盖与"从安全备份回滚"这一原语。
pub fn overwrite_live_from(db: &Database, source: &Path) -> Result<(), String> {
    // 整库覆盖期间暂停并排空本实例全部只读连接（释放 256MB mmap 与 WAL 共享读游标），
    // 避免覆盖页与只读池内存映射冲突，且防止覆盖途中被后台轮询重新打开。
    let _pause = db.pause_readers();
    let src_conn = Connection::open_with_flags(source, rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY)
        .map_err(|e| format!("无法打开来源数据库: {}", e))?;
    let mut live = db.get_conn();
    let backup = Backup::new(&src_conn, &mut live).map_err(|e| format!("覆盖失败: {}", e))?;
    // 实库覆盖与失败回滚必须完成，只有写临时文件的快照可以取消。
    run_backup_with_timeout(&backup, || false)
        .map(|_| ())
        .map_err(|e| format!("覆盖失败: {}", e))
}

/// 校验待导入文件是一个完成过初始化迁移的 TagLauncher 库，返回其 schema_version。
/// pub 以便集成测试验证导入前的版本校验（非 db/缺 schema_version 拒绝、合法库返回版本号）。
pub fn validate_importable_db(source: &Path) -> Result<u32, String> {
    if !source.exists() {
        return Err("来源文件不存在".to_string());
    }
    // 读写打开：quick_check 校验 FTS5 反向索引需要可写连接（只读/query_only 会误报
    // "unable to validate the inverted index ... readonly database"）。校验本身不改库内容。
    let conn = Connection::open(source)
        .map_err(|e| format!("无法打开来源文件（不是有效的 SQLite 数据库？）: {}", e))?;
    let version: u32 = conn
        .query_row(
            "SELECT CAST(value AS INTEGER) FROM app_meta WHERE key='schema_version'",
            [],
            |r| r.get(0),
        )
        .unwrap_or(0);
    if version == 0 {
        return Err("来源文件不是有效的 TagLauncher 数据库（缺少 schema_version）".to_string());
    }
    // 完整性校验：损坏库（截断/写坏）即使读得出 schema_version，覆盖实库后会让应用
    // 起不来。导入与云端恢复共用本校验（quick_check 通过时恰返回单行 "ok"）。
    let healthy = conn
        .query_row("PRAGMA quick_check", [], |r| r.get::<_, String>(0))
        .map(|first| first == "ok")
        .unwrap_or(false);
    if !healthy {
        return Err("来源数据库已损坏（完整性校验未通过）".to_string());
    }
    Ok(version)
}

/// UTC 时间戳（YYYYMMDD_HHMMSS_mmm，毫秒后缀避免同秒多次备份互相覆盖），无第三方依赖的民用历法换算。
/// pub(crate) 供 sync_commands 命名云端备份文件（同一时间戳格式，本地/云端备份可互相对照）。
pub(crate) fn utc_timestamp_compact() -> String {
    let millis = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis())
        .unwrap_or(0);
    let secs = (millis / 1000) as u64;
    let ms = millis % 1000;
    let days = (secs / 86_400) as i64;
    let (year, month, day) = civil_from_days(days);
    let rem = secs % 86_400;
    format!(
        "{:04}{:02}{:02}_{:02}{:02}{:02}_{:03}",
        year,
        month,
        day,
        rem / 3600,
        (rem % 3600) / 60,
        rem % 60,
        ms
    )
}

/// Howard Hinnant 的 days→civil 算法（公历，1970-01-01 为第 0 天）。
fn civil_from_days(z: i64) -> (i64, u32, u32) {
    let z = z + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = (doy - (153 * mp + 2) / 5 + 1) as u32;
    let m = if mp < 10 { mp + 3 } else { mp - 9 } as u32;
    (if m <= 2 { y + 1 } else { y }, m, d)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn shutdown_cancels_in_progress_snapshot_without_replacing_destination() {
        let src = Connection::open_in_memory().unwrap();
        src.execute_batch("CREATE TABLE data AS SELECT zeroblob(1048576) AS value")
            .unwrap();
        let mut dst = Connection::open_in_memory().unwrap();
        dst.execute_batch("CREATE TABLE prior AS SELECT 42 AS value")
            .unwrap();
        {
            let backup = Backup::new(&src, &mut dst).unwrap();
            let completed = run_backup_with_timeout(&backup, || backup.progress().pagecount > 0);
            assert!(!completed.unwrap());
            assert!(backup.progress().remaining > 0);
        }
        let original: i32 = dst
            .query_row("SELECT value FROM prior", [], |r| r.get(0))
            .unwrap();
        assert_eq!(original, 42);
    }

    #[test]
    fn civil_from_days_known_dates() {
        assert_eq!(civil_from_days(0), (1970, 1, 1));
        assert_eq!(civil_from_days(19_723), (2024, 1, 1)); // 2024-01-01
        assert_eq!(civil_from_days(20_635), (2026, 7, 1)); // 2026-07-01
    }

    #[test]
    fn validate_rejects_non_db_file() {
        let mut p = std::env::temp_dir();
        p.push(format!("tl_not_a_db_{}.txt", std::process::id()));
        std::fs::write(&p, "hello world, definitely not sqlite").unwrap();
        assert!(validate_importable_db(&p).is_err());
        std::fs::remove_file(&p).ok();
    }

    #[test]
    fn validate_rejects_missing_file() {
        assert!(validate_importable_db(Path::new("Z:/definitely/missing.db")).is_err());
    }

    #[test]
    fn validate_returns_schema_version() {
        let mut p = std::env::temp_dir();
        p.push(format!("tl_validate_ver_{}.db", std::process::id()));
        let _ = std::fs::remove_file(&p);
        {
            let conn = Connection::open(&p).unwrap();
            conn.execute_batch(
                "CREATE TABLE app_meta (key TEXT PRIMARY KEY, value TEXT);
                 INSERT INTO app_meta VALUES ('schema_version', '7');",
            )
            .unwrap();
        }
        assert_eq!(validate_importable_db(&p).unwrap(), 7);
        let _ = std::fs::remove_file(&p);
    }

    #[test]
    fn strip_sensitive_keys_removes_ai_and_sync_keys() {
        let mut p = std::env::temp_dir();
        p.push(format!("tl_strip_{}.db", std::process::id()));
        let _ = std::fs::remove_file(&p);
        {
            let conn = Connection::open(&p).unwrap();
            conn.execute_batch(
                "CREATE TABLE app_meta (key TEXT PRIMARY KEY, value TEXT);
                 INSERT INTO app_meta VALUES ('ai.api_key', 'sk-secret');
                 INSERT INTO app_meta VALUES ('ai.base_url', 'https://x');
                 INSERT INTO app_meta VALUES ('sync.password', 'dav-secret');
                 INSERT INTO app_meta VALUES ('sync.webdav_url', 'https://dav');
                 INSERT INTO app_meta VALUES ('theme', 'dark');",
            )
            .unwrap();
        }

        strip_sensitive_keys(&p).expect("strip should succeed");

        let conn = Connection::open(&p).unwrap();
        let secret_cnt: i64 = conn
            .query_row(
                "SELECT COUNT(*) FROM app_meta WHERE key LIKE 'ai.%' OR key LIKE 'sync.%'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        let theme_cnt: i64 = conn
            .query_row("SELECT COUNT(*) FROM app_meta WHERE key = 'theme'", [], |r| r.get(0))
            .unwrap();
        assert_eq!(secret_cnt, 0, "ai.*/sync.* 敏感键应被清除");
        assert_eq!(theme_cnt, 1, "非敏感键应保留");
        drop(conn);
        let _ = std::fs::remove_file(&p);
    }
    fn count_prefix(dir: &Path, prefix: &str) -> usize {
        backup_files(dir, prefix).len()
    }

    #[test]
    fn auto_backup_preserves_view_across_concurrent_write() {
        let _guard = crate::lifecycle::test_serial()
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        let live = StagedFile(fs_util::unique_sibling_temp_path(
            &std::env::temp_dir().join("tl_backup_reader.db"),
        ));
        let db = Database::new(&live.0).unwrap();
        let mut dst = Connection::open_in_memory().unwrap();
        let completed = db
            .with_backup_reader(|src| {
                let backup = Backup::new(src, &mut dst).unwrap();
                assert!(matches!(
                    backup.step(1),
                    Ok(rusqlite::backup::StepResult::More)
                ));
                assert!(
                    db.try_write_data_version().is_some(),
                    "备份期间写连接应可用"
                );
                db.get_conn()
                    .execute("INSERT INTO tags (name) VALUES ('after-first-page')", [])
                    .unwrap();
                run_backup_with_timeout(&backup, || false)
            })
            .unwrap();
        assert!(completed);
        let count = |conn: &Connection| {
            conn.query_row(
                "SELECT count(*) FROM tags WHERE name='after-first-page'",
                [],
                |r| r.get::<_, i64>(0),
            )
            .unwrap()
        };
        assert_eq!(count(&db.get_conn()), 1);
        assert_eq!(count(&dst), 0);
    }

    #[test]
    fn auto_backup_runs_daily_and_prunes_by_kind() {
        let _guard = crate::lifecycle::test_serial()
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        let base = std::env::temp_dir().join(format!("tl_auto_backup_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        std::fs::create_dir_all(&base).unwrap();
        let db = Database::new(&base.join(DB_FILE_NAME)).unwrap();
        let backups = base.join(BACKUPS_DIR_NAME);

        let first = run_auto_backup(&db, &backups)
            .unwrap()
            .expect("首次应写入自动备份");
        assert!(validate_importable_db(&first).is_ok());
        assert!(
            run_auto_backup(&db, &backups).unwrap().is_none(),
            "24h 内不重复备份"
        );

        for i in 0..8 {
            std::fs::write(
                backups.join(format!("taglauncher_auto_2020010{i}_000000_000.db")),
                b"",
            )
            .unwrap();
        }
        for prefix in ["taglauncher_pre_import_", "taglauncher_pre_restore_"] {
            for i in 0..6 {
                std::fs::write(
                    backups.join(format!("{prefix}2020010{i}_000000_000.db")),
                    b"",
                )
                .unwrap();
            }
        }
        for i in 0..3 {
            std::fs::write(
                backups.join(format!("taglauncher_backup_2020010{i}_000000_000.db")),
                b"",
            )
            .unwrap();
        }
        run_auto_backup(&db, &backups).unwrap();
        assert_eq!(count_prefix(&backups, AUTO_BACKUP_PREFIX), 7);
        assert!(first.exists(), "最新的自动备份应保留");
        assert_eq!(count_prefix(&backups, "taglauncher_pre_import_"), 5);
        assert_eq!(count_prefix(&backups, "taglauncher_pre_restore_"), 5);
        assert_eq!(
            count_prefix(&backups, "taglauncher_backup_"),
            3,
            "手动备份不清理"
        );

        let day_ago = std::time::SystemTime::now() - AUTO_BACKUP_INTERVAL;
        std::fs::File::options()
            .write(true)
            .open(&first)
            .unwrap()
            .set_modified(day_ago)
            .unwrap();
        let second = run_auto_backup(&db, &backups)
            .unwrap()
            .expect("满 24h 应再次备份");
        assert_ne!(second, first);
        assert!(!backups
            .join(format!(
                "{}.tmp",
                second.file_name().unwrap().to_string_lossy()
            ))
            .exists());

        drop(db);
        let _ = std::fs::remove_dir_all(&base);
    }

    fn unique_import_dir(tag: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "tl_{tag}_{}_{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_nanos())
                .unwrap_or(0)
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn marker_bytes(label: &str) -> Vec<u8> {
        format!("WAL-MARKER:{label}:").into_bytes()
    }

    #[test]
    fn stage_import_copies_wal_and_tolerates_shm_copy_failure() {
        let dir = unique_import_dir("stage_ok");
        let source = dir.join("source.db");
        let staged = dir.join("staged.db");
        std::fs::write(&source, b"main-db-bytes").unwrap();
        let wal_bytes = marker_bytes("wal");
        std::fs::write(PathBuf::from(format!("{}-wal", source.display())), &wal_bytes).unwrap();
        std::fs::write(PathBuf::from(format!("{}-shm", source.display())), b"shm").unwrap();
        // SHM 目标先占成目录，复制失败，不得阻断。
        std::fs::create_dir(PathBuf::from(format!("{}-shm", staged.display()))).unwrap();

        stage_import_source(&source, &staged).expect("SHM 失败仍应成功");
        assert_eq!(std::fs::read(&staged).unwrap(), b"main-db-bytes");
        assert_eq!(
            std::fs::read(PathBuf::from(format!("{}-wal", staged.display()))).unwrap(),
            wal_bytes
        );
        // 来源原件保持不变
        assert_eq!(std::fs::read(&source).unwrap(), b"main-db-bytes");
        assert_eq!(
            std::fs::read(PathBuf::from(format!("{}-wal", source.display()))).unwrap(),
            wal_bytes
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn unreadable_or_uncopyable_wal_aborts_and_leaves_source_untouched() {
        let dir = unique_import_dir("stage_wal_fail");
        let source = dir.join("source.db");
        let staged = dir.join("staged.db");
        let original_main = b"live-or-source-main";
        let original_wal = marker_bytes("must-keep");
        std::fs::write(&source, original_main).unwrap();
        let wal = PathBuf::from(format!("{}-wal", source.display()));
        std::fs::write(&wal, &original_wal).unwrap();
        // 把暂存 WAL 目标占成目录，强制 copy 失败。
        std::fs::create_dir(PathBuf::from(format!("{}-wal", staged.display()))).unwrap();

        let err = stage_import_source(&source, &staged).unwrap_err();
        assert!(err.contains("WAL"), "{err}");
        assert!(err.contains("取消导入") || err.contains("已取消"), "{err}");
        assert_eq!(std::fs::read(&source).unwrap(), original_main, "来源主库不得改写");
        assert_eq!(std::fs::read(&wal).unwrap(), original_wal, "来源 WAL 不得改写");
        // 主文件可能已拷到暂存，调用方的 StagedFile 负责清理；来源必须原样。
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn wal_presence_probe_failure_aborts_import_staging() {
        let path = PathBuf::from("/locked/source.db-wal");
        let err = map_sidecar_presence(
            &path,
            " WAL",
            Err(std::io::Error::from(std::io::ErrorKind::PermissionDenied)),
        )
        .unwrap_err();
        assert!(err.contains("WAL"), "{err}");
        assert!(err.contains("是否存在"), "{err}");
        assert!(err.contains("取消导入"), "{err}");
        // 探测失败发生在覆盖实库之前：此错误必须阻断导入。
        assert!(!err.contains("SHM"));
    }
}
