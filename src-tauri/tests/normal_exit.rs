//! 独立进程中的真实 Tauri 事件循环，使用临时数据库，不创建 WebView。
#![cfg(windows)]

mod common;

use rusqlite::Connection;
use std::time::Duration;
use tag_launcher_lib::lifecycle;
use tauri::RunEvent;

// Tauri 的 Windows 清单默认只链接到应用程序。此测试同样需要 Common Controls v6。
#[cfg(target_env = "msvc")]
#[link(name = "resource", kind = "static")]
extern "C" {}

#[test]
fn normal_exit_keeps_pumping_events_until_recent_items_are_cleared() {
    let t = common::temp_db();
    let path = t.dir.db_path();
    t.db.get_conn()
        .execute_batch(
            "INSERT OR REPLACE INTO app_meta(key, value) VALUES ('recent.clear_on_exit', '1');
             INSERT INTO items(name, path, type, last_used_at)
             VALUES ('recent', 'recent.txt', 'text', CURRENT_TIMESTAMP);",
        )
        .unwrap();
    let mut context = tauri::generate_context!();
    context.config_mut().app.windows.clear();
    let app = tauri::Builder::default()
        .any_thread()
        .manage(t.db)
        .build(context)
        .unwrap();

    let writer = Connection::open(&path).unwrap();
    writer.execute_batch("BEGIN IMMEDIATE").unwrap();
    let (processed, received) = std::sync::mpsc::channel();
    let lock = std::thread::spawn(move || {
        // 第二次请求仍应在持锁期间得到处理。持锁超过系统关机预算，在 SQLite 超时前释放。
        let responsive = received.recv_timeout(Duration::from_secs(5)).is_ok();
        std::thread::sleep(Duration::from_millis(2300));
        writer.execute_batch("COMMIT").unwrap();
        responsive
    });
    let mut requests = 0;
    let exit_code = app.run_return(move |handle, event| match event {
        RunEvent::Ready => handle.exit(0),
        RunEvent::ExitRequested { api, code, .. } => {
            requests += 1;
            if lifecycle::defer_normal_exit(handle, code.unwrap_or(0)) {
                api.prevent_exit();
                match requests {
                    1 => handle.exit(0),
                    2 => {
                        let _ = processed.send(());
                    }
                    _ => {}
                }
            }
        }
        _ => {}
    });
    assert_eq!(exit_code, 0);
    let cleared: bool = Connection::open(path)
        .unwrap()
        .query_row(
            "SELECT last_used_at IS NULL FROM items WHERE name='recent'",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert!(lock.join().unwrap(), "收尾期间必须继续处理退出请求");
    assert!(cleared, "事件循环退出前应已清除最近使用");
}
