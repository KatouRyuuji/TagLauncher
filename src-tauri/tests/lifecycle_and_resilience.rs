//! 集成测试：应用退出、系统关机、意外崩溃与断电高可用保障链路。

mod common;

use std::time::{Duration, Instant};

use tag_launcher_lib::db::Database;
use tag_launcher_lib::extensions::fs_util;
use tag_launcher_lib::lifecycle;
use tag_launcher_lib::services::{item_service, settings_service};
use tag_launcher_lib::{export_sanitized_db, snapshot_live_db};

/// 打开全部只读池（read + 4 路 query_pool）并产生 WAL 写入后调用 `shutdown()`：
/// 必须排空关闭只读池并将 `-wal` 归并截断至 0 字节，使下次冷启动命中快速路径。
#[test]
fn shutdown_drains_reader_pool_and_truncates_wal_to_zero() {
    let dir = common::TempDir::new("shutdown_wal");
    let db_path = dir.db_path();
    {
        let db = Database::new(&db_path).expect("open db");
        let file = common::write_file(&dir, "tool.exe", b"mz");
        {
            let conn = db.get_conn();
            item_service::add_item(&conn, &file).expect("add item");
            settings_service::set_setting(&conn, "theme", "sakura").expect("set theme");
        }
        // 同时激活专用只读连接与全部 4 个查询池槽位
        let _ = db.read_data_version().expect("read dv");
        for _ in 0..4 {
            let ro = db.query_conn().expect("query conn");
            let count: i64 = ro
                .conn()
                .query_row("SELECT COUNT(*) FROM items", [], |r| r.get(0))
                .unwrap();
            assert_eq!(count, 1);
        }

        db.shutdown();
        // 关闭后拒绝新建只读连接，防止在途尾随任务重新挂载 mmap
        assert!(db.query_conn().is_err());
        assert!(db.read_conn().is_err());
    }

    let wal_path = std::path::PathBuf::from(format!("{}-wal", db_path.display()));
    let wal_len = std::fs::metadata(&wal_path).map(|m| m.len()).unwrap_or(0);
    assert_eq!(wal_len, 0, "优雅退出后 -wal 应被截断为 0 字节或移除");

    let reopened = Database::new(&db_path).expect("reopen after clean shutdown");
    assert!(
        reopened.skipped_boot_quick_check(),
        "干净退出且 WAL 归零后冷启动应走快速通道"
    );
    reopened
        .verify_quick_check_readonly()
        .expect("后置只读完整性巡检应通过");
}

/// 实库损坏且 Backups/ 中最新备份因崩溃/断电呈 0 字节或半截损坏时：
/// 自愈流程必须自动跳过损坏备份，回退到次新健康备份恢复数据，绝不把用户库刷成空白库。
#[test]
fn self_healing_skips_corrupt_latest_backup_and_restores_older_healthy_backup() {
    let dir = common::TempDir::new("heal_fallback");
    let backups = dir.join("Backups");
    std::fs::create_dir_all(&backups).unwrap();

    // 1. 较早但完整健康的自动备份
    let healthy_backup = backups.join("taglauncher_auto_20260101_120000_000.db");
    {
        let seed = Database::new(&healthy_backup).expect("seed healthy backup");
        let f = common::write_file(&dir, "important.docx", b"doc");
        let conn = seed.get_conn();
        item_service::add_item(&conn, &f).expect("seed item");
        drop(conn);
        seed.shutdown();
    }

    // 2. 更新但因崩溃/硬断电损坏的备份文件（0 字节 + 截断垃圾字节）
    std::fs::write(
        backups.join("taglauncher_pre_import_20260201_120000_000.db"),
        b"",
    )
    .unwrap();
    std::fs::write(
        backups.join("taglauncher_backup_20260301_120000_000.db"),
        b"SQLite format 3\0truncated_corrupt_pages",
    )
    .unwrap();

    // 3. 破坏主库文件
    let live_path = dir.db_path();
    std::fs::write(&live_path, b"corrupted_live_database_header").unwrap();

    // 4. 重新打开：应自动跳过两份较新的坏备份，从 20260101 健康备份恢复
    let recovered = Database::new(&live_path).expect("recover from older healthy backup");
    let count: i64 = recovered
        .get_conn()
        .query_row(
            "SELECT COUNT(*) FROM items WHERE name = 'important.docx'",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(count, 1, "应成功找回次新健康备份中的用户数据");
}

/// 脱敏导出原子性：目标目录不遗留任何临时文件，且密钥与 WebDAV 密码被物理抹除。
#[test]
fn export_sanitized_db_stages_privately_and_leaves_clean_directory() {
    let t = common::temp_db();
    const API_SECRET: &str = "sk-ant-SUPER-SECRET-998877";
    const DAV_SECRET: &str = "webdav-PASS-554433";
    {
        let conn = t.db.get_conn();
        settings_service::set_setting(&conn, "ai.api_key", API_SECRET).unwrap();
        settings_service::set_setting(&conn, "sync.password", DAV_SECRET).unwrap();
        settings_service::set_setting(&conn, "theme", "dark").unwrap();
        let f = common::write_file(&t.dir, "app.exe", b"bin");
        item_service::add_item(&conn, &f).unwrap();
    }

    let export_dir = t.dir.join("export_out");
    let target = export_dir.join("shared.db");
    export_sanitized_db(&t.db, &target).expect("sanitized export");

    // 导出目录内仅存在最终的 shared.db，无任何 .tmp 残留
    let files: Vec<String> = std::fs::read_dir(&export_dir)
        .unwrap()
        .flatten()
        .map(|e| e.file_name().to_string_lossy().into_owned())
        .collect();
    assert_eq!(files, vec!["shared.db".to_string()]);

    let raw = std::fs::read(&target).unwrap();
    assert!(
        !raw.windows(API_SECRET.len()).any(|w| w == API_SECRET.as_bytes()),
        "导出文件字节不得包含 AI 密钥明文"
    );
    assert!(
        !raw.windows(DAV_SECRET.len()).any(|w| w == DAV_SECRET.as_bytes()),
        "导出文件字节不得包含 WebDAV 密码明文"
    );

    // 验证 snapshot_live_db 支持安全覆盖已有备份文件且不留 .tmp
    snapshot_live_db(&t.db, &target).expect("atomic overwrite snapshot");
    let files_after: Vec<String> = std::fs::read_dir(&export_dir)
        .unwrap()
        .flatten()
        .map(|e| e.file_name().to_string_lossy().into_owned())
        .collect();
    assert_eq!(files_after, vec!["shared.db".to_string()]);
}

/// 原子配置写与系统关机会话取消/确认状态机验证。
#[test]
fn atomic_config_and_os_session_guard_transitions() {
    let dir = common::TempDir::new("atomic_cfg");
    let cfg = dir.join("datapath.json");
    fs_util::atomic_write_str(&cfg, "{\"save_dir\":\"D:/Data\"}").expect("first write");
    fs_util::atomic_write_str(&cfg, "{\"save_dir\":\"E:/NewData\"}").expect("overwrite");
    assert_eq!(
        std::fs::read_to_string(&cfg).unwrap(),
        "{\"save_dir\":\"E:/NewData\"}"
    );

    // 模拟系统广播 WM_QUERYENDSESSION 后被其它软件取消（WM_ENDSESSION wParam=0）
    lifecycle::on_os_query_end_session();
    assert!(lifecycle::is_os_session_ending());
    assert!(!lifecycle::should_prevent_window_close());

    assert!(!lifecycle::on_os_end_session(false));
    assert!(!lifecycle::is_os_session_ending());

    // 验证可中断等待在正常未退出态按预期完成短等待
    let start = Instant::now();
    let _ = lifecycle::sleep_or_shutdown(Duration::from_millis(5));
    assert!(start.elapsed() < Duration::from_secs(1));
}
