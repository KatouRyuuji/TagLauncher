//! 应用全局生命周期、优雅退出、重启与 Windows 系统关机/注销（`WM_QUERYENDSESSION` / `WM_ENDSESSION`）协调器。
//!
//! 核心保证：
//! 1. **绝不阻断系统直接关机/重启/注销**：顶层隐藏会话守卫窗口接收 `WM_QUERYENDSESSION` 时立即标记
//!    `OS_SESSION_ENDING` 并返回 `1`，使主窗「关闭到托盘」（`CloseAction::Tray`）与常驻快速窗（`quick`）
//!    在系统关机期间绝不调用 `prevent_close()` 拦截系统关机；若其他程序取消了系统关机（`WM_ENDSESSION(wParam=0)`），
//!    自动恢复常态运行。
//! 2. **系统杀进程前同步刷盘**：Windows 在 `WM_ENDSESSION(wParam!=0)` 返回后可能直接终止进程而不进入
//!    Tauri 事件循环尾部的 `RunEvent::Exit`；本协调器在 `WM_ENDSESSION`、`RunEvent::ExitRequested`、
//!    `RunEvent::Exit`、主窗退出销毁、托盘「退出」及 `restart_app` 任一入口幂等执行一次完整收尾：
//!    唤醒并停止后台线程 → 释放目录监听与原生 Win32 把手/钩子 → 保存窗口位置 → 执行「退出时清除最近使用」→
//!    关闭全部只读连接池并以 `synchronous=FULL` + `wal_checkpoint(TRUNCATE)` 归并数据库。
//! 3. **可中断后台休眠**：启动期延迟任务（2s 对账、8s 巡检、10s 自动备份、1.5s 钉住恢复/预创建）与周期源统一通过
//!    [`sleep_or_shutdown`] 等待，退出触发时在毫秒级内立即唤醒退出，杜绝僵尸线程在关库后继续读写或重建窗口。

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Condvar, Mutex, OnceLock};
use std::time::Duration;
use tauri::{AppHandle, Manager};
use tauri_plugin_window_state::AppHandleExt;

static SHUTTING_DOWN: AtomicBool = AtomicBool::new(false);
static OS_SESSION_ENDING: AtomicBool = AtomicBool::new(false);
static SHUTDOWN_COMPLETED: AtomicBool = AtomicBool::new(false);

fn shutdown_waiter() -> &'static (Mutex<bool>, Condvar) {
    static WAITER: OnceLock<(Mutex<bool>, Condvar)> = OnceLock::new();
    WAITER.get_or_init(|| (Mutex::new(false), Condvar::new()))
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ShutdownReason {
    NormalExit,
    MainWindowClosed,
    OsSessionEnd,
    Restart,
}

/// 应用是否已进入退出/重启收尾阶段。
pub fn is_shutting_down() -> bool {
    SHUTTING_DOWN.load(Ordering::Acquire)
}

/// Windows 系统是否正处于关机/重启/注销会话结束阶段。
pub fn is_os_session_ending() -> bool {
    OS_SESSION_ENDING.load(Ordering::Acquire)
}

/// 窗口收到 `CloseRequested` 时是否允许调用 `prevent_close()`（隐藏到托盘或保留快速窗）：
/// 一旦进入应用退出或系统关机阶段，必须放行所有窗口正常关闭。
pub fn should_prevent_window_close() -> bool {
    !is_shutting_down() && !is_os_session_ending()
}

/// 标记开始退出并立即唤醒所有处于 [`sleep_or_shutdown`] 中的后台线程。
pub fn begin_shutdown() {
    if !SHUTTING_DOWN.swap(true, Ordering::SeqCst) {
        let (lock, cv) = shutdown_waiter();
        let mut flag = lock.lock().unwrap_or_else(|e| e.into_inner());
        *flag = true;
        cv.notify_all();
    }
}

/// 可被退出信号毫秒级中断的后台等待：
/// - 完整休眠到期且未进入退出时返回 `true`（调用方可继续执行任务）；
/// - 等待前或等待期间触发退出时立即返回 `false`（调用方应直接退出线程）。
pub fn sleep_or_shutdown(duration: Duration) -> bool {
    if is_shutting_down() {
        return false;
    }
    let (lock, cv) = shutdown_waiter();
    let guard = lock.lock().unwrap_or_else(|e| e.into_inner());
    if *guard {
        return false;
    }
    let (guard, _) = cv
        .wait_timeout_while(guard, duration, |shutting| !*shutting)
        .unwrap_or_else(|e| e.into_inner());
    !*guard && !is_shutting_down()
}

/// 处理操作系统会话查询/结束事件（纯状态转换辅助，供 Win32 回调与单元测试共用）：
/// - `on_query_end_session`：标记系统正在询问关机并放行（绝不阻断系统关机）；
/// - `on_end_session(committed)`：`committed == true` 时进入不可逆关机收尾；`committed == false`（其他程序取消了系统关机）
///   且本进程尚未真正退出时恢复常态标志。
pub fn on_os_query_end_session() {
    OS_SESSION_ENDING.store(true, Ordering::SeqCst);
}

/// 返回 `true` 表示系统关机已确认生效，调用方应立即同步执行 `shutdown_gracefully`。
pub fn on_os_end_session(committed: bool) -> bool {
    if committed {
        OS_SESSION_ENDING.store(true, Ordering::SeqCst);
        begin_shutdown();
        true
    } else {
        if !SHUTDOWN_COMPLETED.load(Ordering::SeqCst) {
            OS_SESSION_ENDING.store(false, Ordering::SeqCst);
        }
        false
    }
}

/// 幂等执行全量优雅退出/重启收尾（在整个进程生命周期内至多实际执行一次）。
pub fn shutdown_gracefully(app: &AppHandle, reason: ShutdownReason) {
    begin_shutdown();
    if SHUTDOWN_COMPLETED.swap(true, Ordering::SeqCst) {
        return;
    }

    // 1. 趁主窗口尚未销毁或状态仍可读时先持久化窗口几何状态
    let _ = app.save_window_state(crate::WINDOW_STATE_FLAGS);

    // 2. 停止跨窗口轮询、目录监视线程、钉住抽屉钩子/原生把手、快速窗与托盘图标
    crate::data_sync::shutdown();
    if let Some(hub) = app.try_state::<crate::services::watch_runtime::FolderWatchHub>() {
        hub.shutdown();
    }
    crate::pin::shutdown(app);
    crate::quick::shutdown_now(app);
    crate::desktop::shutdown_tray(app);

    // 3. 非「切换目录/导入后内部重启」场景下，按用户设置执行退出时清除最近使用记录
    if reason != ShutdownReason::Restart && !crate::db::writes_frozen() {
        crate::clear_recent_on_exit(app);
    }

    // 4. 排空并关闭所有只读连接池，持久化干净退出哨兵并执行 WAL TRUNCATE 归并刷盘
    if let Some(db) = app.try_state::<crate::db::Database>() {
        db.shutdown();
    }

    // 释放单实例锁：
    // - Windows 下 destroy() 会对 state 中的 MutexHandle 执行 CloseHandle（且不移出 state），
    //   常规退出（RunEvent::Exit）会由插件自身 on_event 释放一次，故此处仅在 Restart
    //   （主线程 app.restart() 直接拉起新进程并 std::process::exit，不经 RunEvent::Exit）时显式释放，
    //   杜绝同一内核 HANDLE 被二次 CloseHandle（STATUS_INVALID_HANDLE）；
    // - 非 Windows（macOS Unix 域套接字 / Linux DBus）destroy() 幂等，所有退出原因统一清理，
    //   防止残留陈旧套接字文件。
    if should_destroy_single_instance_in_lifecycle(cfg!(windows), reason) {
        tauri_plugin_single_instance::destroy(app);
    }

    #[cfg(windows)]
    win::destroy_guard_window();
}

/// 判定生命周期收尾中是否应主动调用 `tauri_plugin_single_instance::destroy`。
pub(crate) const fn should_destroy_single_instance_in_lifecycle(
    is_windows: bool,
    reason: ShutdownReason,
) -> bool {
    if is_windows {
        matches!(reason, ShutdownReason::Restart)
    } else {
        true
    }
}

/// 在主线程安装 Windows 系统关机/注销会话监听守卫。
pub fn install_os_session_guard(app: AppHandle) {
    #[cfg(windows)]
    win::install(app);
    #[cfg(not(windows))]
    let _ = app;
}

#[cfg(windows)]
mod win {
    use super::*;
    use std::sync::atomic::AtomicIsize;
    use windows_sys::Win32::Foundation::{HWND, LPARAM, LRESULT, WPARAM};
    use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;
    use windows_sys::Win32::System::Threading::SetProcessShutdownParameters;
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        CreateWindowExW, DefWindowProcW, DestroyWindow, RegisterClassW, WM_ENDSESSION,
        WM_QUERYENDSESSION, WNDCLASSW, WS_EX_NOACTIVATE, WS_EX_TOOLWINDOW, WS_POPUP,
    };

    static SESSION_APP: OnceLock<AppHandle> = OnceLock::new();
    static GUARD_HWND: AtomicIsize = AtomicIsize::new(0);

    fn wide(s: &str) -> Vec<u16> {
        s.encode_utf16().chain(std::iter::once(0)).collect()
    }

    unsafe extern "system" fn guard_wnd_proc(
        hwnd: HWND,
        msg: u32,
        wparam: WPARAM,
        lparam: LPARAM,
    ) -> LRESULT {
        match msg {
            WM_QUERYENDSESSION => {
                on_os_query_end_session();
                // 返回 1：明确告知 Windows 本应用允许系统立即关机/重启/注销，绝不弹阻断提示
                1
            }
            WM_ENDSESSION => {
                if on_os_end_session(wparam != 0) {
                    if let Some(app) = SESSION_APP.get() {
                        shutdown_gracefully(app, ShutdownReason::OsSessionEnd);
                    }
                }
                0
            }
            _ => unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) },
        }
    }

    pub fn install(app: AppHandle) {
        let _ = SESSION_APP.set(app.clone());
        let create = move || unsafe {
            // 提升本进程在系统关机序列中的通知优先级（0x3FF 高于默认的 0x280），
            // 确保在子进程/文件系统辅助组件尚未卸载前完成 SQLite WAL 归并。
            let _ = SetProcessShutdownParameters(0x3FF, 0);

            if GUARD_HWND.load(Ordering::SeqCst) != 0 {
                return;
            }
            let class_name = wide("TagLauncherSessionGuard");
            let title = wide("TagLauncherSessionGuard");
            let hinst = GetModuleHandleW(std::ptr::null());
            let wc = WNDCLASSW {
                style: 0,
                lpfnWndProc: Some(guard_wnd_proc),
                cbClsExtra: 0,
                cbWndExtra: 0,
                hInstance: hinst,
                hIcon: std::ptr::null_mut(),
                hCursor: std::ptr::null_mut(),
                hbrBackground: std::ptr::null_mut(),
                lpszMenuName: std::ptr::null(),
                lpszClassName: class_name.as_ptr(),
            };
            RegisterClassW(&wc);
            // 注意：必须创建顶层隐藏窗口（parent = null，而非 HWND_MESSAGE 仅消息窗口），
            // 因为 Windows 不会向 HWND_MESSAGE 广播 WM_QUERYENDSESSION / WM_ENDSESSION。
            let hwnd = CreateWindowExW(
                WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE,
                class_name.as_ptr(),
                title.as_ptr(),
                WS_POPUP,
                0,
                0,
                0,
                0,
                std::ptr::null_mut(),
                std::ptr::null_mut(),
                hinst,
                std::ptr::null(),
            );
            if !hwnd.is_null() {
                GUARD_HWND.store(hwnd as isize, Ordering::SeqCst);
            }
        };
        if crate::quick::current_thread_is_ui() {
            create();
        } else {
            let _ = app.run_on_main_thread(create);
        }
    }

    pub fn destroy_guard_window() {
        let hwnd = GUARD_HWND.swap(0, Ordering::SeqCst);
        if hwnd != 0 && crate::quick::current_thread_is_ui() {
            unsafe {
                let _ = DestroyWindow(hwnd as HWND);
            }
        }
    }
}

#[cfg(test)]
pub(crate) fn test_serial() -> &'static Mutex<()> {
    static TEST_SERIAL: Mutex<()> = Mutex::new(());
    &TEST_SERIAL
}

#[cfg(test)]
pub(crate) fn reset_for_test() {
    SHUTTING_DOWN.store(false, Ordering::SeqCst);
    OS_SESSION_ENDING.store(false, Ordering::SeqCst);
    SHUTDOWN_COMPLETED.store(false, Ordering::SeqCst);
    let (lock, _) = shutdown_waiter();
    *lock.lock().unwrap_or_else(|e| e.into_inner()) = false;
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Instant;

    #[test]
    fn cancelled_os_shutdown_restores_window_close_interception() {
        let _g = test_serial().lock().unwrap_or_else(|e| e.into_inner());
        reset_for_test();
        assert!(should_prevent_window_close());

        // 系统广播 WM_QUERYENDSESSION：期间禁止拦截窗口关闭
        on_os_query_end_session();
        assert!(is_os_session_ending());
        assert!(!should_prevent_window_close());

        // 其他程序取消了系统关机（WM_ENDSESSION wParam=0）：恢复常态
        assert!(!on_os_end_session(false));
        assert!(!is_os_session_ending());
        assert!(!is_shutting_down());
        assert!(should_prevent_window_close());

        // 系统确认关机（WM_ENDSESSION wParam=1）：进入不可逆退出态
        assert!(on_os_end_session(true));
        assert!(is_os_session_ending());
        assert!(is_shutting_down());
        assert!(!should_prevent_window_close());
        reset_for_test();
    }

    #[test]
    fn sleep_or_shutdown_wakes_immediately_when_shutdown_begins() {
        let _g = test_serial().lock().unwrap_or_else(|e| e.into_inner());
        reset_for_test();
        assert!(sleep_or_shutdown(Duration::from_millis(5)));

        let started = Instant::now();
        let worker = std::thread::spawn(|| sleep_or_shutdown(Duration::from_secs(10)));
        std::thread::sleep(Duration::from_millis(20));
        begin_shutdown();
        let completed_full_sleep = worker.join().unwrap();
        assert!(!completed_full_sleep, "收到退出信号应立即中断等待并返回 false");
        assert!(
            started.elapsed() < Duration::from_secs(1),
            "唤醒耗时应远低于 10s 休眠上限: {:?}",
            started.elapsed()
        );
        reset_for_test();
    }

    #[test]
    fn single_instance_destroy_policy_prevents_windows_double_close() {
        assert!(!should_destroy_single_instance_in_lifecycle(
            true,
            ShutdownReason::NormalExit
        ));
        assert!(!should_destroy_single_instance_in_lifecycle(
            true,
            ShutdownReason::OsSessionEnd
        ));
        assert!(should_destroy_single_instance_in_lifecycle(
            true,
            ShutdownReason::Restart
        ));

        assert!(should_destroy_single_instance_in_lifecycle(
            false,
            ShutdownReason::NormalExit
        ));
        assert!(should_destroy_single_instance_in_lifecycle(
            false,
            ShutdownReason::OsSessionEnd
        ));
        assert!(should_destroy_single_instance_in_lifecycle(
            false,
            ShutdownReason::Restart
        ));
    }
}
