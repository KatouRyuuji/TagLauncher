use rusqlite::Connection;
use std::path::Path;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::Mutex;
use std::time::Duration;

use super::migrations;
use super::schema;

const QUERY_POOL_SIZE: usize = 4;
const CLEAN_SHUTDOWN_META_KEY: &str = "db.clean_shutdown";

/// 数据库管理结构体
/// 通过 `app.manage(database)` 注入 Tauri 状态，命令函数通过 `State<Database>` 获取
pub struct Database {
    conn: Mutex<Connection>,
    /// 实库路径（只读连接按需打开）
    path: std::path::PathBuf,
    /// 专用只读版本探针连接：专供 `read_data_version` 与 `SearchIndex` 新鲜度单调检测（SQLite `PRAGMA data_version` 为每连接独立语义）
    read: Mutex<Option<Connection>>,
    /// 4 路并发只读查询连接池：供 `get_item_visual`、`browse_target`、文件柜成员查询等并发读命令无阻塞执行
    query_pool: [Mutex<Option<Connection>>; QUERY_POOL_SIZE],
    next_query_slot: AtomicUsize,
    /// 冷启动是否因干净退出哨兵跳过了同步 `PRAGMA quick_check`（跳过时在启动稳定后后台补检一次）
    skipped_boot_quick_check: AtomicBool,
}

impl Database {
    /// 创建数据库实例并初始化表结构
    pub fn new(path: &Path) -> Result<Self, rusqlite::Error> {
        let (conn, skipped_quick_check) = open_or_recover(path)?;
        let db = Self {
            conn: Mutex::new(conn),
            path: path.to_path_buf(),
            read: Mutex::new(None),
            query_pool: std::array::from_fn(|_| Mutex::new(None)),
            next_query_slot: AtomicUsize::new(0),
            skipped_boot_quick_check: AtomicBool::new(skipped_quick_check),
        };
        db.init()?;
        Ok(db)
    }

    fn init(&self) -> Result<(), rusqlite::Error> {
        let conn = self.conn.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
        conn.execute_batch(
            "PRAGMA foreign_keys = ON;
             PRAGMA journal_mode = WAL;
             PRAGMA synchronous = NORMAL;
             PRAGMA temp_store = MEMORY;
             PRAGMA cache_size = -16384;
             PRAGMA mmap_size = 268435456;",
        )?;
        conn.set_prepared_statement_cache_capacity(64);
        schema::create_tables(&conn)?;
        migrations::run_pending(&conn)?;
        // 会话运行期间置为未干净退出：若进程异常终止，下次冷启动必走同步 quick_check 自愈检查
        let _ = conn.execute(
            "INSERT OR REPLACE INTO app_meta (key, value) VALUES (?1, '0')",
            [CLEAN_SHUTDOWN_META_KEY],
        );
        Ok(())
    }

    /// 本次启动是否因命中干净退出哨兵跳过了同步 `PRAGMA quick_check`。
    pub fn skipped_boot_quick_check(&self) -> bool {
        self.skipped_boot_quick_check.load(Ordering::Relaxed)
    }

    /// 后台只读完整性巡检（供快速冷启动后延迟异步调用，不阻塞写连接与首屏）。
    pub fn verify_quick_check_readonly(&self) -> Result<(), String> {
        let ro = self.query_conn()?;
        let res: Result<String, rusqlite::Error> =
            ro.conn().query_row("PRAGMA quick_check", [], |r| r.get(0));
        if is_corruption(&res) {
            return Err(format!("后台数据库完整性校验异常: {:?}", res));
        }
        res.map(|_| ()).map_err(|e| e.to_string())
    }

    /// 正常退出时记录干净退出哨兵并尝试归并 WAL，加速下一次冷启动。
    pub fn mark_clean_shutdown(&self) {
        if super::writes_frozen() {
            return;
        }
        let conn = self.get_conn();
        let _ = conn.execute(
            "INSERT OR REPLACE INTO app_meta (key, value) VALUES (?1, '1')",
            [CLEAN_SHUTDOWN_META_KEY],
        );
        let _ = conn.execute_batch("PRAGMA wal_checkpoint(TRUNCATE);");
    }

    /// 冻结写入：置全局冻结标志（各写入口据此返回友好报错），并把实库连接切为 query_only
    pub fn freeze_writes(&self) {
        super::freeze_writes();
        let conn = self.get_conn();
        let _ = conn.execute_batch("PRAGMA query_only = ON");
    }

    /// 获取数据库写连接（自动加锁）
    pub fn get_conn(&self) -> std::sync::MutexGuard<'_, Connection> {
        self.conn.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    /// 写连接的 `PRAGMA data_version`：只在**其他连接**（含其他进程，如 tl）提交后变化。
    pub fn try_write_data_version(&self) -> Option<i64> {
        let conn = match self.conn.try_lock() {
            Ok(c) => c,
            Err(std::sync::TryLockError::Poisoned(p)) => p.into_inner(),
            Err(std::sync::TryLockError::WouldBlock) => return None,
        };
        data_version(&conn).ok()
    }

    /// 专用只读连接（保持单连接单调 `PRAGMA data_version` 语义）。
    pub fn read_conn(&self) -> Result<ReadConn<'_>, String> {
        let mut guard = self.read.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
        if guard.is_none() {
            *guard = Some(open_read_only(&self.path).map_err(|e| format!("打开只读连接失败：{e}"))?);
        }
        Ok(ReadConn(guard))
    }

    /// 4 路并发只读查询连接池：优先抢占空闲槽位，彻底避免读命令被后台写事务或慢查询串行阻塞。
    pub fn query_conn(&self) -> Result<ReadConn<'_>, String> {
        let start = self.next_query_slot.fetch_add(1, Ordering::Relaxed);
        for offset in 0..QUERY_POOL_SIZE {
            let idx = (start + offset) % QUERY_POOL_SIZE;
            if let Ok(mut guard) = self.query_pool[idx].try_lock() {
                if guard.is_none() {
                    *guard = Some(
                        open_read_only(&self.path).map_err(|e| format!("打开只读查询连接失败：{e}"))?,
                    );
                }
                return Ok(ReadConn(guard));
            }
        }
        let idx = start % QUERY_POOL_SIZE;
        let mut guard = self.query_pool[idx]
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if guard.is_none() {
            *guard =
                Some(open_read_only(&self.path).map_err(|e| format!("打开只读查询连接失败：{e}"))?);
        }
        Ok(ReadConn(guard))
    }

    /// 只读连接的 `PRAGMA data_version`：任何其他连接（本进程写连接或外部进程）提交后都会变化。
    pub fn read_data_version(&self) -> Result<i64, String> {
        let guard = self.read_conn()?;
        data_version(guard.conn()).map_err(|e| e.to_string())
    }
}

/// 只读连接守卫：持有锁期间 `conn()` 必然可用。
pub struct ReadConn<'a>(std::sync::MutexGuard<'a, Option<Connection>>);

impl ReadConn<'_> {
    pub fn conn(&self) -> &Connection {
        self.0.as_ref().expect("只读连接已打开")
    }
}

fn data_version(conn: &Connection) -> Result<i64, rusqlite::Error> {
    conn.query_row("PRAGMA data_version", [], |r| r.get(0))
}

/// 只读打开实库：对齐写连接的 16MB 页缓存、256MB mmap 与 64 条预编译语句缓存。
fn open_read_only(path: &Path) -> Result<Connection, rusqlite::Error> {
    use rusqlite::OpenFlags;
    let conn = Connection::open_with_flags(
        path,
        OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX | OpenFlags::SQLITE_OPEN_URI,
    )?;
    conn.busy_timeout(BUSY_TIMEOUT)?;
    conn.execute_batch(
        "PRAGMA query_only = ON;
         PRAGMA temp_store = MEMORY;
         PRAGMA cache_size = -16384;
         PRAGMA mmap_size = 268435456;",
    )?;
    conn.set_prepared_statement_cache_capacity(64);
    Ok(conn)
}

fn wal_absent_or_empty(path: &Path) -> bool {
    let wal = std::path::PathBuf::from(format!("{}-wal", path.to_string_lossy()));
    match std::fs::metadata(wal) {
        Ok(meta) => meta.len() == 0,
        Err(e) => e.kind() == std::io::ErrorKind::NotFound,
    }
}

/// 打开实库：
/// - 若上次会话正常退出（`app_meta['db.clean_shutdown'] == '1'` 且 WAL 为空），跳过冷启动阻塞式全库 `quick_check`，
///   交由启动稳定后后台异步复核；
/// - 若存在异常退出、非空 WAL、新库或损坏迹象，立即执行同步 `PRAGMA quick_check` 并在损坏时从安全备份文件级自愈恢复。
fn open_or_recover(path: &Path) -> Result<(Connection, bool), rusqlite::Error> {
    let conn = Connection::open(path)?;
    conn.busy_timeout(BUSY_TIMEOUT)?;

    if wal_absent_or_empty(path) {
        let clean_flag: Result<String, rusqlite::Error> = conn.query_row(
            "SELECT value FROM app_meta WHERE key = ?1",
            [CLEAN_SHUTDOWN_META_KEY],
            |r| r.get(0),
        );
        match clean_flag {
            Ok(v) if v == "1" => return Ok((conn, true)),
            Err(e)
                if matches!(
                    e.sqlite_error_code(),
                    Some(rusqlite::ErrorCode::DatabaseBusy | rusqlite::ErrorCode::DatabaseLocked)
                ) =>
            {
                return Err(e);
            }
            _ => {}
        }
    }

    let check = conn.query_row("PRAGMA quick_check", [], |r| r.get::<_, String>(0));
    if !is_corruption(&check) {
        return check.map(|_| (conn, false));
    }
    drop(conn);
    recover_from_safety_backup(path);
    let conn = Connection::open(path)?;
    conn.busy_timeout(BUSY_TIMEOUT)?;
    Ok((conn, false))
}

const BUSY_TIMEOUT: Duration = Duration::from_secs(5);

fn is_corruption(check: &Result<String, rusqlite::Error>) -> bool {
    match check {
        Ok(first) => first != "ok",
        Err(e) => matches!(
            e.sqlite_error_code(),
            Some(rusqlite::ErrorCode::DatabaseCorrupt | rusqlite::ErrorCode::NotADatabase)
        ),
    }
}

const BACKUPS_DIR_NAME: &str = "Backups";

const RECOVERY_BACKUP_PREFIXES: [&str; 4] = [
    "taglauncher_auto_",
    "taglauncher_pre_import_",
    "taglauncher_pre_restore_",
    "taglauncher_backup_",
];

fn latest_recovery_backup(backups_dir: &Path) -> Option<std::path::PathBuf> {
    std::fs::read_dir(backups_dir)
        .ok()?
        .filter_map(|e| e.ok())
        .filter_map(|e| {
            let name = e.file_name().to_str()?.to_string();
            let stamp = RECOVERY_BACKUP_PREFIXES
                .iter()
                .find_map(|prefix| name.strip_prefix(prefix))?
                .strip_suffix(".db")?
                .to_string();
            Some((stamp, e.path()))
        })
        .max()
        .map(|(_, path)| path)
}

fn recover_from_safety_backup(path: &Path) {
    let Some(dir) = path.parent() else { return };
    let Some(backup) = latest_recovery_backup(&dir.join(BACKUPS_DIR_NAME)) else {
        log::error!("[db] 实库 {:?} 打开/完整性校验失败，且无备份可自愈", path);
        return;
    };

    let ts = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    let corrupt = path.with_file_name(format!(
        "{}.corrupt-{}",
        path.file_name().and_then(|n| n.to_str()).unwrap_or("taglauncher.db"),
        ts
    ));
    let path_str = path.to_string_lossy().to_string();
    if let Err(e) = std::fs::rename(path, &corrupt) {
        log::error!("[db] 损坏实库改名留存失败({})，放弃自愈", e);
        return;
    }
    let corrupt_str = corrupt.to_string_lossy().to_string();
    for suffix in ["-wal", "-shm"] {
        let side = format!("{}{}", path_str, suffix);
        if std::path::Path::new(&side).exists() {
            if std::fs::rename(&side, format!("{}{}", corrupt_str, suffix)).is_err() {
                let _ = std::fs::remove_file(&side);
            }
        }
    }
    match std::fs::copy(&backup, path) {
        Ok(_) => log::warn!(
            "[db] 实库损坏，已用安全备份 {:?} 自愈恢复；损坏文件留存为 {:?}",
            backup, corrupt
        ),
        Err(e) => {
            log::error!("[db] 从安全备份 {:?} 恢复失败: {}", backup, e);
            let _ = std::fs::rename(&corrupt, path);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_db(tag: &str) -> std::path::PathBuf {
        let path = std::env::temp_dir().join(format!("tl_{tag}_{}.db", std::process::id()));
        let p = path.to_string_lossy().to_string();
        for f in [p.clone(), format!("{p}-wal"), format!("{p}-shm")] {
            let _ = std::fs::remove_file(&f);
        }
        path
    }

    #[test]
    fn data_version_distinguishes_external_from_own_commits() {
        let path = temp_db("dv");
        let db = Database::new(&path).expect("db");
        let w0 = db.try_write_data_version().expect("write dv");
        let r0 = db.read_data_version().expect("read dv");
        db.get_conn().execute("INSERT INTO tags (name) VALUES ('own')", []).unwrap();
        assert_eq!(db.try_write_data_version(), Some(w0), "自身提交不改变写连接 data_version");
        let r1 = db.read_data_version().unwrap();
        assert_ne!(r1, r0, "只读连接应看到写连接的提交");
        {
            let other = Connection::open(&path).unwrap();
            other.busy_timeout(BUSY_TIMEOUT).unwrap();
            other.execute("INSERT INTO tags (name) VALUES ('external')", []).unwrap();
        }
        assert_ne!(db.try_write_data_version(), Some(w0), "外部提交改变写连接 data_version");
        assert_ne!(db.read_data_version().unwrap(), r1);
        let held = db.get_conn();
        assert_eq!(db.try_write_data_version(), None, "写连接被占用时立即返回 None");
        drop(held);
        drop(db);
        let p = path.to_string_lossy().to_string();
        for f in [p.clone(), format!("{p}-wal"), format!("{p}-shm")] {
            let _ = std::fs::remove_file(&f);
        }
    }

    #[test]
    fn read_and_query_pool_connections_see_commits_and_reject_writes() {
        let path = temp_db("ro");
        let db = Database::new(&path).expect("db");
        db.get_conn().execute("INSERT INTO tags (name) VALUES ('可见')", []).unwrap();
        {
            let ro = db.read_conn().expect("open ro");
            let n: i64 = ro.conn().query_row("SELECT COUNT(*) FROM tags WHERE name='可见'", [], |r| r.get(0)).unwrap();
            assert_eq!(n, 1);
            assert!(ro.conn().execute("INSERT INTO tags (name) VALUES ('x')", []).is_err(), "只读连接必须拒绝写入");
        }
        // 验证 4 路并发只读查询池可同时持有多把连接而不阻塞写连接
        {
            let q1 = db.query_conn().expect("q1");
            let q2 = db.query_conn().expect("q2");
            let n1: i64 = q1.conn().query_row("SELECT COUNT(*) FROM tags", [], |r| r.get(0)).unwrap();
            let n2: i64 = q2.conn().query_row("SELECT COUNT(*) FROM tags", [], |r| r.get(0)).unwrap();
            assert_eq!(n1, n2);
        }
        // 验证干净退出哨兵快速路径
        assert!(!db.skipped_boot_quick_check());
        db.mark_clean_shutdown();
        drop(db);
        let db2 = Database::new(&path).expect("reopen clean db");
        assert!(db2.skipped_boot_quick_check(), "干净退出且空 WAL 时冷启动跳过阻塞 quick_check");
        db2.verify_quick_check_readonly().expect("后台完整性复核通过");
        drop(db2);
        let p = path.to_string_lossy().to_string();
        for f in [p.clone(), format!("{p}-wal"), format!("{p}-shm")] {
            let _ = std::fs::remove_file(&f);
        }
    }

    #[test]
    fn database_new_initializes_real_file_db() {
        let mut path = std::env::temp_dir();
        path.push(format!("tl_dbinit_{}.db", std::process::id()));
        let p = path.to_string_lossy().to_string();
        for f in [p.clone(), format!("{p}-wal"), format!("{p}-shm"), format!("{p}.pre-v5.bak")] {
            let _ = std::fs::remove_file(&f);
        }

        {
            let db = Database::new(&path).expect("init real file db");
            let conn = db.get_conn();
            let mode: String = conn.query_row("PRAGMA journal_mode", [], |r| r.get(0)).unwrap();
            assert_eq!(mode.to_lowercase(), "wal");
            let ver: String = conn
                .query_row("SELECT value FROM app_meta WHERE key='schema_version'", [], |r| r.get(0))
                .unwrap();
            assert_eq!(ver, super::migrations::latest_schema_version().to_string());
            let cols: i64 = conn
                .query_row(
                    "SELECT COUNT(*) FROM pragma_table_info('items') WHERE name IN ('file_id','is_missing','volume_serial')",
                    [],
                    |r| r.get(0),
                )
                .unwrap();
            assert_eq!(cols, 3);
            conn.execute("INSERT INTO items (name, path, type) VALUES ('t', 'D:\\t.exe', 'exe')", [])
                .unwrap();
            let cnt: i64 = conn.query_row("SELECT COUNT(*) FROM items", [], |r| r.get(0)).unwrap();
            assert_eq!(cnt, 1);
        }

        for f in [p.clone(), format!("{p}-wal"), format!("{p}-shm"), format!("{p}.pre-v5.bak")] {
            let _ = std::fs::remove_file(&f);
        }
    }

    #[test]
    fn database_new_recovers_corrupt_db_from_safety_backup() {
        let base = std::env::temp_dir().join(format!("tl_recover_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        let backups = base.join(BACKUPS_DIR_NAME);
        std::fs::create_dir_all(&backups).unwrap();
        let backup = backups.join("taglauncher_pre_import_20260101_000000_000.db");
        {
            let db = Database::new(&backup).expect("seed backup db");
            db.get_conn()
                .execute(
                    "INSERT INTO items (name, path, type) VALUES ('survivor', 'D:\\s.exe', 'exe')",
                    [],
                )
                .unwrap();
        }
        let live = base.join("taglauncher.db");
        std::fs::write(&live, b"not a sqlite database at all").unwrap();

        let db = Database::new(&live).expect("应从安全备份自愈恢复");
        let name: String = db
            .get_conn()
            .query_row("SELECT name FROM items", [], |r| r.get(0))
            .unwrap();
        assert_eq!(name, "survivor", "恢复后应读到备份中的数据");
        let leftover = std::fs::read_dir(&base)
            .unwrap()
            .flatten()
            .any(|e| {
                e.file_name()
                    .to_string_lossy()
                    .starts_with("taglauncher.db.corrupt-")
            });
        assert!(leftover, "损坏原文件应改名留存为 .corrupt-*");

        let _ = std::fs::remove_dir_all(&base);
    }

    fn is_lock_error(e: &rusqlite::Error) -> bool {
        matches!(
            e.sqlite_error_code(),
            Some(rusqlite::ErrorCode::DatabaseBusy | rusqlite::ErrorCode::DatabaseLocked)
        )
    }

    #[test]
    fn only_corruption_triggers_recovery() {
        use rusqlite::ffi;
        let sqlite_err = |code| Err(rusqlite::Error::SqliteFailure(ffi::Error::new(code), None));
        assert!(!is_corruption(&Ok("ok".to_string())));
        assert!(is_corruption(&Ok("*** in database main ***".to_string())));
        assert!(is_corruption(&sqlite_err(ffi::SQLITE_CORRUPT)));
        assert!(is_corruption(&sqlite_err(ffi::SQLITE_NOTADB)));
        for code in [
            ffi::SQLITE_IOERR,
            ffi::SQLITE_CANTOPEN,
            ffi::SQLITE_BUSY,
            ffi::SQLITE_READONLY,
        ] {
            assert!(!is_corruption(&sqlite_err(code)), "code {code}");
        }
    }

    fn hold_exclusive_lock(path: &Path, hold: Duration) -> std::thread::JoinHandle<()> {
        let path = path.to_path_buf();
        let (locked_tx, locked_rx) = std::sync::mpsc::channel();
        let handle = std::thread::spawn(move || {
            let conn = Connection::open(&path).unwrap();
            conn.execute_batch("PRAGMA locking_mode = EXCLUSIVE; BEGIN EXCLUSIVE;")
                .unwrap();
            locked_tx.send(()).unwrap();
            std::thread::sleep(hold);
            conn.execute_batch("COMMIT").unwrap();
        });
        locked_rx.recv().unwrap();
        handle
    }

    fn seeded_db(dir_name: &str) -> (std::path::PathBuf, std::path::PathBuf) {
        let base = std::env::temp_dir().join(format!("{dir_name}_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        std::fs::create_dir_all(&base).unwrap();
        let live = base.join("taglauncher.db");
        Database::new(&live).expect("seed live db");
        (base, live)
    }

    #[test]
    fn database_new_waits_for_short_lock() {
        let (base, live) = seeded_db("tl_busy_wait");
        let holder = hold_exclusive_lock(&live, Duration::from_millis(500));

        let db = Database::new(&live).expect("锁释放后应正常打开");
        db.get_conn()
            .execute(
                "INSERT INTO items (name, path, type) VALUES ('w', 'D:\\w.exe', 'exe')",
                [],
            )
            .expect("锁释放后应能写入");
        holder.join().unwrap();

        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn database_new_reports_lock_timeout_without_recovery() {
        let (base, live) = seeded_db("tl_busy_timeout");
        let backups = base.join(BACKUPS_DIR_NAME);
        std::fs::create_dir_all(&backups).unwrap();
        std::fs::copy(
            &live,
            backups.join("taglauncher_pre_import_20260101_000000_000.db"),
        )
        .unwrap();
        let holder = hold_exclusive_lock(&live, BUSY_TIMEOUT + Duration::from_secs(2));

        let err = match Database::new(&live) {
            Ok(_) => panic!("持锁超过等待上限时应报错"),
            Err(e) => e,
        };
        assert!(is_lock_error(&err), "应为锁错误: {err}");
        holder.join().unwrap();
        let renamed = std::fs::read_dir(&base).unwrap().flatten().any(|e| {
            e.file_name()
                .to_string_lossy()
                .starts_with("taglauncher.db.corrupt-")
        });
        assert!(!renamed, "锁冲突不应触发自愈");

        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn latest_recovery_backup_compares_timestamps_across_kinds() {
        let dir = std::env::temp_dir().join(format!("tl_latest_backup_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        for name in [
            "taglauncher_pre_restore_20260301_000000_000.db",
            "taglauncher_auto_20260105_000000_000.db",
            "taglauncher_backup_20260302_000000_000.db",
            "taglauncher_pre_import_20260201_000000_000.db",
            "taglauncher_auto_20260401_000000_000.db.tmp",
            "taglauncher_20260501_000000_000.db",
        ] {
            std::fs::write(dir.join(name), b"").unwrap();
        }

        let latest = latest_recovery_backup(&dir).unwrap();
        assert_eq!(
            latest.file_name().unwrap(),
            "taglauncher_backup_20260302_000000_000.db"
        );

        let _ = std::fs::remove_dir_all(&dir);
    }
}
