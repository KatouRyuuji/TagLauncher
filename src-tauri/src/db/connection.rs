use crate::extensions::fs_util;
use rusqlite::Connection;
use std::path::Path;
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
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
    /// 巡检和后台备份共用一个维护时段，关库或替换数据时一并排空。
    maintenance: Mutex<()>,
    /// 整库恢复和目录切换跨越多次写入，普通退出须等操作完成。
    replacement: Mutex<()>,
    /// 巡检失败或中断时保留未干净退出标记，下次冷启动同步复核。
    needs_check: AtomicBool,
    /// 在线整库覆盖 / 冻结刷盘期间临时禁止新开只读连接的引用计数，支持嵌套与并发重入
    readers_paused: AtomicUsize,
    /// 只读连接重建代数：每次 `close_readers` 递增，防止整库覆盖后新开连接 `PRAGMA data_version` 重置为 1 撞上旧缓存版本。
    read_epoch: AtomicU64,
    /// 是否已执行关闭收尾（阻止关闭期间重新打开只读连接或重复 checkpoint）
    shutting_down: AtomicBool,
}

/// 在作用域内暂停新建只读连接并关闭已打开的只读连接池，离开作用域自动恢复。
pub struct ReaderPauseGuard<'a> {
    db: &'a Database,
}

impl Drop for ReaderPauseGuard<'_> {
    fn drop(&mut self) {
        self.db.readers_paused.fetch_sub(1, Ordering::AcqRel);
    }
}

impl Database {
    /// 创建数据库实例并初始化表结构（GUI 主会话用：写入未干净退出哨兵，由 shutdown() 归位）。
    pub fn new(path: &Path) -> Result<Self, rusqlite::Error> {
        Self::open_internal(path, true)
    }

    /// CLI 写命令 / TUI 打开已初始化实库：
    /// - 直接以 `Connection::open` + `busy_timeout` 打开，不跑阻塞式全库 `PRAGMA quick_check`、
    ///   绝不在 GUI 运行期触发文件级损坏备份替换（把自愈留给 GUI 冷启动 `Database::new`）；
    /// - 不覆盖 GUI 的 `db.clean_shutdown` 哨兵，库版本已最新时不执行多余写事务。
    pub fn open_for_cli(path: &Path) -> Result<Self, rusqlite::Error> {
        let conn = Connection::open(path)?;
        conn.busy_timeout(BUSY_TIMEOUT)?;
        let db = Self {
            conn: Mutex::new(conn),
            path: path.to_path_buf(),
            read: Mutex::new(None),
            query_pool: std::array::from_fn(|_| Mutex::new(None)),
            next_query_slot: AtomicUsize::new(0),
            skipped_boot_quick_check: AtomicBool::new(true),
            maintenance: Mutex::new(()),
            replacement: Mutex::new(()),
            needs_check: AtomicBool::new(false),
            readers_paused: AtomicUsize::new(0),
            read_epoch: AtomicU64::new(1),
            shutting_down: AtomicBool::new(false),
        };
        db.init(false)?;
        Ok(db)
    }

    /// 供 CLI 只读命令（list / search / get / stats 等）使用：以 `SQLITE_OPEN_READ_ONLY` 打开，
    /// 零写库、不推进 GUI 的 `PRAGMA data_version`、不破坏干净退出哨兵。
    pub fn open_readonly(path: &Path) -> Result<Connection, rusqlite::Error> {
        open_read_only(path)
    }

    fn open_internal(path: &Path, mark_dirty_session: bool) -> Result<Self, rusqlite::Error> {
        let (conn, skipped_quick_check) = open_or_recover(path)?;
        let db = Self {
            conn: Mutex::new(conn),
            path: path.to_path_buf(),
            read: Mutex::new(None),
            query_pool: std::array::from_fn(|_| Mutex::new(None)),
            next_query_slot: AtomicUsize::new(0),
            skipped_boot_quick_check: AtomicBool::new(skipped_quick_check),
            maintenance: Mutex::new(()),
            replacement: Mutex::new(()),
            needs_check: AtomicBool::new(false),
            readers_paused: AtomicUsize::new(0),
            read_epoch: AtomicU64::new(1),
            shutting_down: AtomicBool::new(false),
        };
        db.init(mark_dirty_session)?;
        Ok(db)
    }

    fn init(&self, mark_dirty_session: bool) -> Result<(), rusqlite::Error> {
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
        if mark_dirty_session {
            schema::create_tables(&conn)?;
            migrations::run_pending(&conn)?;
            // 会话运行期间置为未干净退出：若进程异常终止，下次冷启动必走同步 quick_check 自愈检查。
            // 标记失败（如另一进程持写锁）必须中止启动，不能沿用上一会话的 clean=1 继续运行。
            conn.execute(
                "INSERT OR REPLACE INTO app_meta (key, value) VALUES (?1, '0')",
                [CLEAN_SHUTDOWN_META_KEY],
            )?;
        } else {
            // CLI 写入打开：仅在库版本落后时补跑建表/迁移，避免无谓写事务触发运行中 GUI 虚假重载。
            let current_ver: u32 = conn
                .query_row(
                    "SELECT value FROM app_meta WHERE key = 'schema_version'",
                    [],
                    |r| r.get::<_, String>(0),
                )
                .ok()
                .and_then(|s| s.parse().ok())
                .unwrap_or(0);
            let latest = migrations::latest_schema_version();
            if current_ver > latest {
                migrations::run_pending(&conn)?;
            } else if current_ver < latest {
                schema::create_tables(&conn)?;
                migrations::run_pending(&conn)?;
            }
        }
        Ok(())
    }

    /// 本次启动是否因命中干净退出哨兵跳过了同步 `PRAGMA quick_check`。
    pub fn skipped_boot_quick_check(&self) -> bool {
        self.skipped_boot_quick_check.load(Ordering::Relaxed)
    }

    fn begin_maintenance(&self) -> Option<std::sync::MutexGuard<'_, ()>> {
        let guard = self.maintenance.lock().unwrap_or_else(|p| p.into_inner());
        // 覆盖结束到凭据回填完成之间，只读池可能已恢复，维护任务仍需避开这段时间。
        if self.shutting_down.load(Ordering::Acquire)
            || crate::lifecycle::is_shutting_down()
            || super::writes_frozen()
            || self.is_readers_paused()
            || self.replacement_in_progress()
        {
            return None;
        }
        Some(guard)
    }

    /// 后台独立连接完整性巡检（供快速冷启动后延迟异步调用，不占用 `self.conn` 写锁、不阻塞首屏）：
    /// 注意：SQLite FTS5 虚表（`items_fts`）在 `SQLITE_OPEN_READ_ONLY` / `query_only = ON` 连接上执行
    /// `PRAGMA quick_check` 会报错 `"unable to validate the inverted index ... attempt to write a readonly database"`，
    /// 故此处打开短生命周期的独立普通连接执行无写入校验（与 `validate_importable_db` 同口径），检毕即释放。
    pub fn verify_quick_check_readonly(&self) -> Result<(), String> {
        let Some(_maintenance) = self.begin_maintenance() else {
            return Ok(());
        };
        let checker = Connection::open(&self.path).map_err(|e| {
            self.needs_check.store(true, Ordering::Release);
            format!("打开后台巡检连接失败：{e}")
        })?;
        let _ = checker.busy_timeout(BUSY_TIMEOUT);
        checker.progress_handler(1000, Some(crate::lifecycle::is_shutting_down));
        let res: Result<String, rusqlite::Error> =
            checker.query_row("PRAGMA quick_check", [], |r| r.get(0));
        if !matches!(&res, Ok(s) if s == "ok") {
            self.needs_check.store(true, Ordering::Release);
        }
        if crate::lifecycle::is_shutting_down()
            && matches!(&res, Err(e) if e.sqlite_error_code() == Some(rusqlite::ErrorCode::OperationInterrupted))
        {
            return Ok(());
        }
        if is_corruption(&res) {
            return Err(format!("后台数据库完整性校验异常: {:?}", res));
        }
        res.map(|_| ()).map_err(|e| e.to_string())
    }

    /// 后台备份使用独立读事务，避免整库复制占用 UI 命令依赖的写连接或查询池。
    pub(crate) fn with_backup_reader(
        &self,
        copy: impl FnOnce(&Connection) -> Result<bool, String>,
    ) -> Result<bool, String> {
        let Some(_maintenance) = self.begin_maintenance() else {
            return Ok(false);
        };
        let mut reader =
            open_read_only(&self.path).map_err(|e| format!("打开备份读连接失败：{e}"))?;
        let tx = reader.transaction().map_err(|e| e.to_string())?;
        // BEGIN DEFERRED 在首次读时才建立快照，提前固定视图，避免并发写使分批备份反复重来。
        tx.query_row("SELECT 1 FROM sqlite_schema LIMIT 1", [], |_| Ok(()))
            .map_err(|e| format!("读取备份快照失败：{e}"))?;
        copy(&tx)
    }

    /// 标记后台巡检检测到损坏：清除干净退出哨兵并阻止本次退出再写 `clean=1`，确保下次启动执行同步自愈。
    pub fn mark_corrupted(&self) {
        self.needs_check.store(true, Ordering::SeqCst);
        if !super::writes_frozen() {
            let conn = self.get_conn();
            let _ = conn.execute(
                "INSERT OR REPLACE INTO app_meta (key, value) VALUES (?1, '0')",
                [CLEAN_SHUTDOWN_META_KEY],
            );
        }
    }

    /// 临时禁止并排空全部只读连接（供在线整库覆盖与冻结刷盘独占使用，引用计数支持重入）。
    pub fn pause_readers(&self) -> ReaderPauseGuard<'_> {
        self.readers_paused.fetch_add(1, Ordering::SeqCst);
        let guard = ReaderPauseGuard { db: self };
        self.close_readers();
        guard
    }

    fn is_readers_paused(&self) -> bool {
        self.readers_paused.load(Ordering::Acquire) > 0
    }

    /// 显式关闭全部只读连接（`read` 版本探针 + 4 路 `query_pool`）：
    /// 释放 256MB mmap 映射与 WAL 读快照游标，确保后续整库覆盖（Online Backup）或
    /// `PRAGMA wal_checkpoint(TRUNCATE)` 能将 `-wal` 彻底截断归零而无句柄争用。
    pub fn close_readers(&self) {
        let _maintenance = self.maintenance.lock().unwrap_or_else(|p| p.into_inner());
        {
            let mut read_guard = self.read.lock().unwrap_or_else(|p| p.into_inner());
            let _ = read_guard.take();
        }
        for slot in &self.query_pool {
            let mut pool_guard = slot.lock().unwrap_or_else(|p| p.into_inner());
            let _ = pool_guard.take();
        }
        self.read_epoch.fetch_add(1, Ordering::AcqRel);
    }

    /// 在即将覆盖实库或切换目录时调用，网络传输和快照均在锁外完成。
    pub(crate) fn begin_replacement(&self) -> Result<std::sync::MutexGuard<'_, ()>, String> {
        let guard = self.replacement.lock().unwrap_or_else(|p| p.into_inner());
        if self.shutting_down.load(Ordering::Acquire) || crate::lifecycle::is_shutting_down() {
            return Err("应用正在退出，已取消数据切换".into());
        }
        super::ensure_writes_allowed()?;
        Ok(guard)
    }

    fn replacement_in_progress(&self) -> bool {
        matches!(
            self.replacement.try_lock(),
            Err(std::sync::TryLockError::WouldBlock)
        )
    }

    pub(crate) fn wait_for_replacement(&self) {
        drop(self.replacement.lock().unwrap_or_else(|p| p.into_inner()));
    }

    /// 幂等关库，排空读连接后写入干净退出标记并归并 WAL。
    pub fn shutdown(&self) {
        self.shutdown_with(|_| {}, || {});
    }

    /// 先在 WAL 写连接执行退出写入，再排空独立读连接和归并 WAL。
    pub(crate) fn shutdown_with(
        &self,
        before_close: impl FnOnce(&Connection),
        writes_done: impl FnOnce(),
    ) {
        if self.shutting_down.swap(true, Ordering::SeqCst) {
            writes_done();
            return;
        }
        // 关库标记已拒绝新覆盖，在后台等当前恢复完成凭据回填或回滚。
        self.wait_for_replacement();
        let frozen = super::writes_frozen();
        let mut durable = false;
        if !frozen {
            let conn = self.get_conn();
            durable = conn.execute_batch("PRAGMA synchronous = FULL;").is_ok();
            before_close(&conn);
            // 排空读连接前释放写锁，防止与读后取写锁的任务互等。期间拒绝迟到写入。
            if let Err(e) = conn.execute_batch("PRAGMA query_only = ON;") {
                log::warn!("[db] 退出时冻结写入失败：{e}");
            }
        }
        writes_done();
        self.close_readers();
        let conn = self.get_conn();
        // 只在独占写锁的收尾阶段恢复写权限，checkpoint_and_freeze 会在解锁前再次冻结。
        let _ = conn.execute_batch("PRAGMA query_only = OFF;");
        if !frozen && !crate::lifecycle::is_os_session_ending() {
            let _ = conn.execute_batch("PRAGMA optimize;");
        }
        self.checkpoint_and_freeze(&conn, durable);
    }

    /// 兼容原调用名：委托给完整幂等收尾 [`Database::shutdown`]。
    pub fn mark_clean_shutdown(&self) {
        self.shutdown();
    }

    /// 切换目录、导入或云恢复后暂停写入，待重启后使用目标库。
    pub fn freeze_writes(&self) {
        let _pause = self.pause_readers();
        super::freeze_writes();
        let conn = self.get_conn();
        let durable = conn.execute_batch("PRAGMA synchronous = FULL;").is_ok();
        self.checkpoint_and_freeze(&conn, durable);
    }

    fn checkpoint_and_freeze(&self, conn: &Connection, mark_clean: bool) {
        if mark_clean && !self.needs_check.load(Ordering::Acquire) {
            let _ = conn.execute(
                "INSERT OR REPLACE INTO app_meta (key, value) VALUES (?1, '1')",
                [CLEAN_SHUTDOWN_META_KEY],
            );
        }
        // 仅缩短归并 WAL 时的等锁时间。清除最近使用等退出写入沿用正常等待策略。
        if crate::lifecycle::is_shutting_down() {
            let _ = conn.busy_timeout(Duration::from_millis(200));
        }
        match conn.query_row("PRAGMA wal_checkpoint(TRUNCATE)", [], |r| r.get::<_, i32>(0)) {
            Ok(0) => {}
            Ok(_) => log::warn!("[db] WAL 仍被占用，保留至下次启动"),
            Err(e) => log::warn!("[db] WAL 归并失败：{e}"),
        }
        let _ = conn.execute_batch("PRAGMA query_only = ON;");
    }

    /// 获取数据库写连接（自动加锁）
    pub fn get_conn(&self) -> std::sync::MutexGuard<'_, Connection> {
        self.conn.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    /// 写连接的 `PRAGMA data_version`：只在**其他连接**（含其他进程，如 tl）提交后变化。
    pub fn try_write_data_version(&self) -> Option<i64> {
        if self.shutting_down.load(Ordering::Acquire) {
            return None;
        }
        let conn = match self.conn.try_lock() {
            Ok(c) => c,
            Err(std::sync::TryLockError::Poisoned(p)) => p.into_inner(),
            Err(std::sync::TryLockError::WouldBlock) => return None,
        };
        data_version(&conn).ok()
    }

    /// 专用只读连接（保持单连接单调 `PRAGMA data_version` 语义）。
    pub fn read_conn(&self) -> Result<ReadConn<'_>, String> {
        if self.shutting_down.load(Ordering::Acquire) || self.is_readers_paused() {
            return Err("数据库正在关闭或维护中".to_string());
        }
        let mut guard = self.read.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
        if self.shutting_down.load(Ordering::Acquire) || self.is_readers_paused() {
            return Err("数据库正在关闭或维护中".to_string());
        }
        if guard.is_none() {
            *guard = Some(open_read_only(&self.path).map_err(|e| format!("打开只读连接失败：{e}"))?);
        }
        Ok(ReadConn(guard))
    }

    /// 4 路并发只读查询连接池：优先抢占空闲槽位，彻底避免读命令被后台写事务或慢查询串行阻塞。
    pub fn query_conn(&self) -> Result<ReadConn<'_>, String> {
        if self.shutting_down.load(Ordering::Acquire) || self.is_readers_paused() {
            return Err("数据库正在关闭或维护中".to_string());
        }
        let start = self.next_query_slot.fetch_add(1, Ordering::Relaxed);
        for offset in 0..QUERY_POOL_SIZE {
            let idx = (start + offset) % QUERY_POOL_SIZE;
            if let Ok(mut guard) = self.query_pool[idx].try_lock() {
                if self.shutting_down.load(Ordering::Acquire) || self.is_readers_paused() {
                    return Err("数据库正在关闭或维护中".to_string());
                }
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
        if self.shutting_down.load(Ordering::Acquire) || self.is_readers_paused() {
            return Err("数据库正在关闭或维护中".to_string());
        }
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

    /// 带只读连接代数的 `(read_epoch, data_version)`：跨 `close_readers` / 整库覆盖保持严格单调可区分。
    pub fn read_data_version_epoch(&self) -> Result<(u64, i64), String> {
        let guard = self.read_conn()?;
        let epoch = self.read_epoch.load(Ordering::Acquire);
        let ver = data_version(guard.conn()).map_err(|e| e.to_string())?;
        Ok((epoch, ver))
    }
}

impl Drop for Database {
    fn drop(&mut self) {
        // RAII 安全网：CLI 子命令退出、测试作用域结束或未显式调用 shutdown 的提前析构路径，
        // 统一先关闭全部只读连接再释放主写连接，避免留存未截断的 -wal/-shm。
        self.close_readers();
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
    let recheck = conn.query_row("PRAGMA quick_check", [], |r| r.get::<_, String>(0));
    if is_corruption(&recheck) {
        return Err(match recheck {
            Err(e) => e,
            Ok(detail) => rusqlite::Error::SqliteFailure(
                rusqlite::ffi::Error::new(rusqlite::ffi::SQLITE_CORRUPT),
                Some(format!("数据库损坏且未能自愈：{detail}")),
            ),
        });
    }
    recheck.map(|_| (conn, false))
}

pub(crate) const BUSY_TIMEOUT: Duration = Duration::from_secs(5);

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

/// 按时间戳从新到旧列出全部备份候选（仅做文件名筛选与排序，供自愈恢复逐一校验健康度）。
fn sorted_recovery_candidates(backups_dir: &Path) -> Vec<std::path::PathBuf> {
    let Ok(entries) = std::fs::read_dir(backups_dir) else {
        return Vec::new();
    };
    let mut candidates: Vec<(String, std::path::PathBuf)> = entries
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
        .collect();
    candidates.sort_by(|a, b| b.0.cmp(&a.0));
    candidates.into_iter().map(|(_, path)| path).collect()
}

/// 校验备份候选是否为非空、包含有效 `schema_version` 且通过 `PRAGMA quick_check` 的健康 TagLauncher 数据库。
/// 防止历史断电残留的 0 字节文件或损坏备份被误选用于覆盖实库（否则会初始化成空白库丢失用户数据）。
fn is_healthy_backup_candidate(candidate: &Path) -> bool {
    let Ok(meta) = std::fs::metadata(candidate) else {
        return false;
    };
    if !meta.is_file() || meta.len() == 0 {
        return false;
    }
    let Ok(conn) = Connection::open(candidate) else {
        return false;
    };
    let _ = conn.busy_timeout(Duration::from_secs(2));
    let version: u32 = conn
        .query_row(
            "SELECT CAST(value AS INTEGER) FROM app_meta WHERE key='schema_version'",
            [],
            |r| r.get(0),
        )
        .unwrap_or(0);
    if version == 0 {
        return false;
    }
    conn.query_row("PRAGMA quick_check", [], |r| r.get::<_, String>(0))
        .map(|s| s == "ok")
        .unwrap_or(false)
}

/// 从备份目录中选出最新的**健康**安全备份（若最新一份损坏或为 0 字节，自动回退次新健康备份）。
fn latest_healthy_recovery_backup(backups_dir: &Path) -> Option<std::path::PathBuf> {
    for candidate in sorted_recovery_candidates(backups_dir) {
        if is_healthy_backup_candidate(&candidate) {
            return Some(candidate);
        }
        log::warn!("[db] 跳过损坏或未完成的备份候选 {:?}", candidate);
    }
    None
}

fn recover_from_safety_backup(path: &Path) {
    let Some(dir) = path.parent() else { return };
    let Some(backup) = latest_healthy_recovery_backup(&dir.join(BACKUPS_DIR_NAME)) else {
        log::error!("[db] 实库 {:?} 打开/完整性校验失败，且无健康备份可自愈", path);
        return;
    };

    // 先把健康备份复制到同目录临时恢复文件并刷盘，确认落盘无误后再改名损坏实库并原子替换，
    // 防止恢复拷贝途中再次断电导致实库缺失或半截。
    let recovering_tmp = path.with_file_name("taglauncher.db.recovering.tmp");
    let _ = std::fs::remove_file(&recovering_tmp);
    let stage_ok = std::fs::copy(&backup, &recovering_tmp)
        .map_err(|e| e.to_string())
        .and_then(|_| fs_util::sync_file_data(&recovering_tmp));
    if let Err(e) = stage_ok {
        let _ = std::fs::remove_file(&recovering_tmp);
        log::error!("[db] 暂存健康备份 {:?} 失败({})，放弃自愈", backup, e);
        return;
    }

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
        let _ = std::fs::remove_file(&recovering_tmp);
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
    match fs_util::atomic_replace_file(&recovering_tmp, path) {
        Ok(()) => log::warn!(
            "[db] 实库损坏，已用健康安全备份 {:?} 自愈恢复；损坏文件留存为 {:?}",
            backup,
            corrupt
        ),
        Err(e) => {
            log::error!("[db] 从安全备份 {:?} 落位恢复失败: {}", backup, e);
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
        db.get_conn()
            .execute("INSERT INTO tags (name) VALUES ('own')", [])
            .unwrap();
        assert_eq!(
            db.try_write_data_version(),
            Some(w0),
            "自身提交不改变写连接 data_version"
        );
        let r1 = db.read_data_version().unwrap();
        assert_ne!(r1, r0, "只读连接应看到写连接的提交");
        {
            let other = Connection::open(&path).unwrap();
            other.busy_timeout(BUSY_TIMEOUT).unwrap();
            other
                .execute("INSERT INTO tags (name) VALUES ('external')", [])
                .unwrap();
        }
        assert_ne!(
            db.try_write_data_version(),
            Some(w0),
            "外部提交改变写连接 data_version"
        );
        assert_ne!(db.read_data_version().unwrap(), r1);
        let held = db.get_conn();
        assert_eq!(
            db.try_write_data_version(),
            None,
            "写连接被占用时立即返回 None"
        );
        drop(held);
        drop(db);
        let p = path.to_string_lossy().to_string();
        for f in [p.clone(), format!("{p}-wal"), format!("{p}-shm")] {
            let _ = std::fs::remove_file(&f);
        }
    }

    #[test]
    fn read_and_query_pool_connections_see_commits_and_shutdown_truncates_wal() {
        let _guard = crate::lifecycle::test_serial()
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        let path = temp_db("ro");
        let db = Database::new(&path).expect("db");
        let replacement = db.begin_replacement().unwrap();
        assert!(db.replacement_in_progress());
        assert!(!db
            .with_backup_reader(|_| panic!("整库替换完成前不能打开快照"))
            .unwrap());
        drop(replacement);
        assert!(!db.replacement_in_progress());
        db.get_conn()
            .execute("INSERT INTO tags (name) VALUES ('可见')", [])
            .unwrap();
        {
            let ro = db.read_conn().expect("open ro");
            let n: i64 = ro
                .conn()
                .query_row("SELECT COUNT(*) FROM tags WHERE name='可见'", [], |r| r.get(0))
                .unwrap();
            assert_eq!(n, 1);
            assert!(
                ro.conn()
                    .execute("INSERT INTO tags (name) VALUES ('x')", [])
                    .is_err(),
                "只读连接必须拒绝写入"
            );
        }
        // 打开全部 4 路并发只读查询连接池，模拟真实运行态高并发读后立即关机退出
        for _ in 0..QUERY_POOL_SIZE {
            let q = db.query_conn().expect("q");
            let n: i64 = q
                .conn()
                .query_row("SELECT COUNT(*) FROM tags", [], |r| r.get(0))
                .unwrap();
            assert_eq!(n, 1);
        }
        assert!(!db.skipped_boot_quick_check());
        // 即使先前已打开过 read 与 4 路 query_pool，shutdown 也会先排空关闭只读连接再做 TRUNCATE checkpoint
        db.get_conn()
            .execute_batch(
                "INSERT OR REPLACE INTO app_meta(key, value) VALUES ('recent.clear_on_exit', '1');
                 INSERT INTO items(name, path, type, last_used_at)
                 VALUES ('recent', 'recent.txt', 'text', CURRENT_TIMESTAMP);",
            )
            .unwrap();
        db.shutdown_with(crate::clear_recent_on_exit, || {
            // 写入已完成，读连接尚未排空，其他任务也不能再改动最近记录。
            assert!(db.query_conn().is_err());
            let conn = db.conn.try_lock().expect("排空读连接前已释放写锁");
            assert!(conn
                .execute("UPDATE items SET last_used_at = CURRENT_TIMESTAMP", [])
                .is_err());
        });
        assert!(
            wal_absent_or_empty(&path),
            "优雅关库后 -wal 必须被截断归零"
        );
        assert!(
            db.query_conn().is_err(),
            "已关库实例不得再次打开新的只读连接"
        );
        assert!(db.begin_replacement().is_err(), "关库后拒绝开始整库覆盖");
        assert!(
            db.get_conn()
                .execute("INSERT INTO tags (name) VALUES ('shutdown-write')", [])
                .is_err(),
            "干净退出收尾后必须拒绝迟到的后台写入"
        );
        drop(db);

        let db2 = Database::new(&path).expect("reopen clean db");
        let cleared: bool = db2
            .get_conn()
            .query_row("SELECT last_used_at IS NULL FROM items WHERE name='recent'", [], |r| r.get(0))
            .unwrap();
        assert!(cleared, "清除最近使用应在关库前落盘");
        assert!(
            db2.skipped_boot_quick_check(),
            "干净退出且空 WAL 时冷启动跳过阻塞 quick_check"
        );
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
        for f in [
            p.clone(),
            format!("{p}-wal"),
            format!("{p}-shm"),
            format!("{p}.pre-v5.bak"),
        ] {
            let _ = std::fs::remove_file(&f);
        }

        {
            let db = Database::new(&path).expect("init real file db");
            let conn = db.get_conn();
            let mode: String = conn
                .query_row("PRAGMA journal_mode", [], |r| r.get(0))
                .unwrap();
            assert_eq!(mode.to_lowercase(), "wal");
            let ver: String = conn
                .query_row(
                    "SELECT value FROM app_meta WHERE key='schema_version'",
                    [],
                    |r| r.get(0),
                )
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
            conn.execute(
                "INSERT INTO items (name, path, type) VALUES ('t', 'D:\\t.exe', 'exe')",
                [],
            )
            .unwrap();
            let cnt: i64 = conn
                .query_row("SELECT COUNT(*) FROM items", [], |r| r.get(0))
                .unwrap();
            assert_eq!(cnt, 1);
        }

        for f in [
            p.clone(),
            format!("{p}-wal"),
            format!("{p}-shm"),
            format!("{p}.pre-v5.bak"),
        ] {
            let _ = std::fs::remove_file(&f);
        }
    }

    #[test]
    fn database_new_recovers_corrupt_db_skipping_newer_corrupt_or_empty_backups() {
        let base = std::env::temp_dir().join(format!("tl_recover_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        let backups = base.join(BACKUPS_DIR_NAME);
        std::fs::create_dir_all(&backups).unwrap();

        // 次新但健康的备份
        let healthy = backups.join("taglauncher_pre_import_20260101_000000_000.db");
        {
            let db = Database::new(&healthy).expect("seed backup db");
            db.get_conn()
                .execute(
                    "INSERT INTO items (name, path, type) VALUES ('survivor', 'D:\\s.exe', 'exe')",
                    [],
                )
                .unwrap();
            db.shutdown();
        }
        // 更新但因崩溃/断电留下的 0 字节与损坏备份：自愈时必须自动跳过，回退到健康备份！
        std::fs::write(
            backups.join("taglauncher_auto_20260201_000000_000.db"),
            b"",
        )
        .unwrap();
        std::fs::write(
            backups.join("taglauncher_backup_20260301_000000_000.db"),
            b"corrupt-partial-backup",
        )
        .unwrap();

        let live = base.join("taglauncher.db");
        std::fs::write(&live, b"not a sqlite database at all").unwrap();

        let db = Database::new(&live).expect("应跳过损坏的新备份并从次新健康备份自愈恢复");
        let name: String = db
            .get_conn()
            .query_row("SELECT name FROM items", [], |r| r.get(0))
            .unwrap();
        assert_eq!(name, "survivor", "恢复后应读到健康备份中的数据而非空白库");
        let leftover = std::fs::read_dir(&base).unwrap().flatten().any(|e| {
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

    struct WriteLockGuard {
        release_tx: Option<std::sync::mpsc::Sender<()>>,
        handle: Option<std::thread::JoinHandle<()>>,
    }

    impl WriteLockGuard {
        fn release(mut self) {
            if let Some(tx) = self.release_tx.take() {
                let _ = tx.send(());
            }
            if let Some(handle) = self.handle.take() {
                handle.join().unwrap();
            }
        }
    }

    impl Drop for WriteLockGuard {
        fn drop(&mut self) {
            if let Some(tx) = self.release_tx.take() {
                let _ = tx.send(());
            }
            if let Some(handle) = self.handle.take() {
                let _ = handle.join();
            }
        }
    }

    /// 持有 WAL 写锁直到调用方显式释放（消除 SQLite 多次 usleep 定时器合并导致固定时长提前解锁的竞态）。
    fn hold_write_lock_until_released(path: &Path) -> WriteLockGuard {
        let path = path.to_path_buf();
        let (locked_tx, locked_rx) = std::sync::mpsc::channel();
        let (release_tx, release_rx) = std::sync::mpsc::channel();
        let handle = std::thread::spawn(move || {
            let conn = Connection::open(&path).unwrap();
            conn.execute_batch("BEGIN IMMEDIATE;").unwrap();
            locked_tx.send(()).unwrap();
            let _ = release_rx.recv();
            conn.execute_batch("COMMIT").unwrap();
        });
        locked_rx.recv().unwrap();
        WriteLockGuard {
            release_tx: Some(release_tx),
            handle: Some(handle),
        }
    }

    fn hold_write_lock(path: &Path, hold: Duration) -> std::thread::JoinHandle<()> {
        let path = path.to_path_buf();
        let (locked_tx, locked_rx) = std::sync::mpsc::channel();
        let handle = std::thread::spawn(move || {
            let conn = Connection::open(&path).unwrap();
            conn.execute_batch("BEGIN IMMEDIATE;").unwrap();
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
        let db = Database::new(&live).expect("seed live db");
        db.shutdown();
        (base, live)
    }

    #[test]
    fn database_new_waits_for_short_lock() {
        let (base, live) = seeded_db("tl_busy_wait");
        let holder = hold_write_lock(&live, Duration::from_millis(500));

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
        let holder = hold_write_lock_until_released(&live);

        let err = match Database::new(&live) {
            Ok(_) => panic!("持锁超过等待上限时应报错"),
            Err(e) => e,
        };
        assert!(is_lock_error(&err), "应为锁错误: {err}");
        holder.release();
        let renamed = std::fs::read_dir(&base).unwrap().flatten().any(|e| {
            e.file_name()
                .to_string_lossy()
                .starts_with("taglauncher.db.corrupt-")
        });
        assert!(!renamed, "锁冲突不应触发自愈");

        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn sorted_recovery_candidates_orders_timestamps_across_kinds() {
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

        let ordered = sorted_recovery_candidates(&dir);
        assert_eq!(ordered.len(), 4);
        assert_eq!(
            ordered[0].file_name().unwrap(),
            "taglauncher_backup_20260302_000000_000.db"
        );
        // 0 字节文件不得被选为健康恢复源
        assert!(latest_healthy_recovery_backup(&dir).is_none());

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn pause_readers_refcounts_nested_guards() {
        let (base, live) = seeded_db("tl_pause_refcount");
        let db = Database::new(&live).expect("open db");
        assert!(db.read_conn().is_ok());
        assert!(db.query_conn().is_ok());

        let g1 = db.pause_readers();
        assert!(db.read_conn().is_err());
        assert!(db.query_conn().is_err());
        assert!(!db
            .with_backup_reader(|_| panic!("暂停读取期间不能打开快照"))
            .unwrap());

        {
            let _g2 = db.pause_readers();
            assert!(db.read_conn().is_err());
            assert!(db.query_conn().is_err());
        }
        // 内层守卫释放后，外层仍持有暂停计数，只读连接必须继续保持暂停
        assert!(db.read_conn().is_err());
        assert!(db.query_conn().is_err());

        drop(g1);
        // 全部守卫释放后恢复正常查询
        assert!(db.read_conn().is_ok());
        assert!(db.query_conn().is_ok());

        db.shutdown();
        drop(db);
        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn cli_open_modes_preserve_clean_shutdown_and_data_version() {
        let (base, live) = seeded_db("tl_cli_open_clean");
        // GUI 干净关闭后 db.clean_shutdown 应为 '1'
        let ro = Database::open_readonly(&live).expect("open readonly");
        let clean_before: String = ro
            .query_row(
                "SELECT value FROM app_meta WHERE key = 'db.clean_shutdown'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(clean_before, "1");
        let ver_before: i64 = ro
            .query_row("PRAGMA data_version", [], |r| r.get(0))
            .unwrap();

        // CLI 可写打开当前版本库不应覆盖 clean_shutdown，也不应产生无谓写事务推进 data_version
        let cli_db = Database::open_for_cli(&live).expect("open_for_cli");
        let clean_after: String = cli_db
            .get_conn()
            .query_row(
                "SELECT value FROM app_meta WHERE key = 'db.clean_shutdown'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(clean_after, "1", "CLI 打开不得弄脏 GUI 干净退出哨兵");
        let ver_after: i64 = ro
            .query_row("PRAGMA data_version", [], |r| r.get(0))
            .unwrap();
        assert_eq!(ver_after, ver_before, "CLI 打开最新版本库不应触发写事务");

        drop(cli_db);
        drop(ro);
        let _ = std::fs::remove_dir_all(&base);
    }
}
