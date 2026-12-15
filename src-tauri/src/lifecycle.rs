//! Windows 查询关机期间暂停到期的后台任务，取消时恢复。
//! 确认退出时先停止后台工作并限时等待落盘。窗口与插件由正常事件循环收尾。

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Condvar, Mutex, OnceLock};
use std::time::Duration;
use tauri::{AppHandle, Manager};
use tauri_plugin_window_state::AppHandleExt;

static SHUTTING_DOWN: AtomicBool = AtomicBool::new(false);
static OS_SESSION_ENDING: AtomicBool = AtomicBool::new(false);
static SHUTDOWN_STARTED: AtomicBool = AtomicBool::new(false);
static UI_STOPPED: AtomicBool = AtomicBool::new(false);

fn shutdown_waiter() -> &'static (Mutex<bool>, Condvar) {
    static WAITER: OnceLock<(Mutex<bool>, Condvar)> = OnceLock::new();
    WAITER.get_or_init(|| (Mutex::new(false), Condvar::new()))
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ShutdownReason {
    NormalExit,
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
        crate::quick::cancel_on_exit();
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
    // 仅后台线程使用。查询阶段到期的任务等到取消后继续，确认关机则直接退出。
    let guard = cv
        .wait_while(guard, |shutdown| !*shutdown && is_os_session_ending())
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
        let (lock, cv) = shutdown_waiter();
        let _guard = lock.lock().unwrap_or_else(|e| e.into_inner());
        if !is_shutting_down() {
            OS_SESSION_ENDING.store(false, Ordering::SeqCst);
            cv.notify_all();
        }
        false
    }
}

/// 普通退出须等整库覆盖完成凭据回填或回滚。让事件循环继续接收系统会话消息，
/// 已经进入 WM_ENDSESSION 收尾时则按系统关机时限放行。
pub(crate) fn defer_exit_for_replacement(app: &AppHandle) -> bool {
    static WAITING: AtomicBool = AtomicBool::new(false);
    if SHUTDOWN_STARTED.load(Ordering::Acquire)
        || !app
            .try_state::<crate::db::Database>()
            .is_some_and(|db| db.replacement_in_progress())
    {
        return false;
    }
    if !WAITING.swap(true, Ordering::AcqRel) {
        let app = app.clone();
        tauri::async_runtime::spawn_blocking(move || {
            app.state::<crate::db::Database>().wait_for_replacement();
            WAITING.store(false, Ordering::Release);
            app.exit(0);
        });
    }
    true
}

// 给系统处理其他窗口留出时间。限时覆盖等锁、SQLite 和底层文件系统 I/O。
const SHUTDOWN_WAIT: Duration = Duration::from_secs(2);

fn finish_background(app: &AppHandle, reason: ShutdownReason) {
    let app = app.clone();
    let (done, wait) = std::sync::mpsc::channel();
    let worker = std::thread::Builder::new()
        .name("tl-shutdown".into())
        .spawn(move || {
            crate::data_sync::shutdown();
            #[cfg(windows)]
            let join_thumbnails = crate::services::shell_thumbnail::stop_workers();
            if let Some(db) = app.try_state::<crate::db::Database>() {
                db.shutdown_with(|conn| {
                    if reason != ShutdownReason::Restart {
                        crate::clear_recent_on_exit(conn);
                    }
                });
            }
            if let Some(hub) = app.try_state::<crate::services::watch_runtime::FolderWatchHub>() {
                hub.shutdown();
            }
            #[cfg(windows)]
            join_thumbnails();
            let _ = done.send(());
        });
    if let Err(e) = worker {
        log::error!("[exit] 无法启动收尾线程：{e}");
    } else if let Err(e) = wait.recv_timeout(SHUTDOWN_WAIT) {
        log::warn!("[exit] 后台收尾未完成：{e}");
    }
}

/// WM_ENDSESSION 可能在 WebView/COM 调用中重入。此时仅等待后台收尾，
/// 用 Tauri 事件代理投递退出，窗口和插件清理留在正常事件循环中执行。
pub fn shutdown_gracefully(app: &AppHandle, reason: ShutdownReason) {
    begin_shutdown();
    if !SHUTDOWN_STARTED.swap(true, Ordering::SeqCst) {
        finish_background(app, reason);
        if reason == ShutdownReason::OsSessionEnd {
            app.exit(0);
        }
    }
    if reason == ShutdownReason::OsSessionEnd || UI_STOPPED.swap(true, Ordering::SeqCst) {
        return;
    }

    let _ = app.save_window_state(crate::WINDOW_STATE_FLAGS);
    crate::pin::shutdown(app);
    crate::desktop::shutdown_tray(app);

    // request_restart 和普通退出都经过 RunEvent::Exit，单实例句柄只由插件释放一次。
    #[cfg(windows)]
    win::destroy_guard_window();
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
    use windows_sys::Win32::System::Threading::{GetCurrentThreadId, SetProcessShutdownParameters};
    use windows_sys::Win32::UI::Shell::{DefSubclassProc, RemoveWindowSubclass, SetWindowSubclass};
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        CreateWindowExW, DefWindowProcW, DestroyWindow, EnumThreadWindows, GetClassNameW,
        RegisterClassW, WM_ENDSESSION, WM_NCDESTROY, WM_QUERYENDSESSION, WNDCLASSW,
        WS_EX_NOACTIVATE, WS_EX_TOOLWINDOW, WS_POPUP,
    };

    static ON_SESSION_END: OnceLock<Box<dyn Fn() + Send + Sync>> = OnceLock::new();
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
                    if let Some(shutdown) = ON_SESSION_END.get() {
                        shutdown();
                    }
                }
                0
            }
            _ => unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) },
        }
    }

    // tao 0.37 在此窗口的 WM_ENDSESSION 里同步调用 loop_destroyed。
    // COM 嵌套消息循环可能正借用事件回调（tauri-apps/tao#1345）。
    unsafe extern "system" fn session_subclass(
        hwnd: HWND,
        msg: u32,
        wparam: WPARAM,
        lparam: LPARAM,
        id: usize,
        _: usize,
    ) -> LRESULT {
        if matches!(msg, WM_QUERYENDSESSION | WM_ENDSESSION) {
            return unsafe { guard_wnd_proc(hwnd, msg, wparam, lparam) };
        }
        if msg == WM_NCDESTROY {
            unsafe { RemoveWindowSubclass(hwnd, Some(session_subclass), id) };
        }
        unsafe { DefSubclassProc(hwnd, msg, wparam, lparam) }
    }

    unsafe extern "system" fn install_on_target(hwnd: HWND, result: LPARAM) -> i32 {
        let mut name = [0u16; 64];
        let n = unsafe { GetClassNameW(hwnd, name.as_mut_ptr(), name.len() as i32) };
        if name[..n as usize]
            .iter()
            .copied()
            .eq("Tao Thread Event Target".encode_utf16())
            && unsafe { SetWindowSubclass(hwnd, Some(session_subclass), 1, 0) } != 0
        {
            // EnumThreadWindows 同步调用，result 指向调用栈上的目标句柄。
            unsafe { *(result as *mut HWND) = hwnd };
            return 0;
        }
        1
    }

    fn guard_event_target() -> HWND {
        let mut target: HWND = std::ptr::null_mut();
        unsafe {
            EnumThreadWindows(
                GetCurrentThreadId(),
                Some(install_on_target),
                std::ptr::addr_of_mut!(target) as LPARAM,
            );
        }
        target
    }

    pub fn install(app: AppHandle) {
        let handle = app.clone();
        if ON_SESSION_END
            .set(Box::new(move || {
                shutdown_gracefully(&handle, ShutdownReason::OsSessionEnd)
            }))
            .is_err()
        {
            return;
        }
        let create = move || unsafe {
            // 提升本进程在系统关机序列中的通知优先级（0x3FF 高于默认的 0x280），
            // 确保在子进程/文件系统辅助组件尚未卸载前完成 SQLite WAL 归并。
            let _ = SetProcessShutdownParameters(0x3FF, 0);

            if !guard_event_target().is_null() {
                return;
            }
            log::warn!("[exit] 未挂接 Tao 消息窗，使用独立会话守卫");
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

    #[test]
    fn guards_the_runtime_window_before_webview_setup() {
        use windows_sys::Win32::UI::WindowsAndMessaging::SendMessageW;
        fn runtime<R: tauri::Runtime>() -> R {
            R::new_any_thread(Default::default()).unwrap()
        }
        let _guard = test_serial().lock().unwrap_or_else(|e| e.into_inner());
        reset_for_test();
        let _runtime = runtime::<tauri::Wry>();
        let target = guard_event_target();
        assert!(!target.is_null(), "检查当前 Tao 的事件窗口类名");
        // 只通知当前测试线程自己的隐藏窗，查询后立即取消。
        assert_eq!(unsafe { SendMessageW(target, WM_QUERYENDSESSION, 0, 0) }, 1);
        assert!(is_os_session_ending());
        assert_eq!(unsafe { SendMessageW(target, WM_ENDSESSION, 0, 0) }, 0);
        assert!(should_prevent_window_close());
        reset_for_test();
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
    SHUTDOWN_STARTED.store(false, Ordering::SeqCst);
    UI_STOPPED.store(false, Ordering::SeqCst);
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

        // 先等工作线程就绪，避免把线程启动耗时计入暂停和唤醒时间。
        let (ready, started) = std::sync::mpsc::sync_channel(0);
        let (tx, rx) = std::sync::mpsc::channel();
        let task = std::thread::spawn(move || {
            ready.send(()).unwrap();
            tx.send(sleep_or_shutdown(Duration::ZERO)).unwrap();
        });
        started.recv().unwrap();
        let paused = rx.recv_timeout(Duration::from_millis(30));

        // 其他程序取消了系统关机（WM_ENDSESSION wParam=0）：恢复常态
        assert!(!on_os_end_session(false));
        assert_eq!(paused, Err(std::sync::mpsc::RecvTimeoutError::Timeout));
        assert_eq!(rx.recv_timeout(Duration::from_secs(1)), Ok(true));
        task.join().unwrap();
        assert!(!is_os_session_ending());
        assert!(!is_shutting_down());
        assert!(should_prevent_window_close());

        // 系统确认关机（WM_ENDSESSION wParam=1）：进入不可逆退出态
        assert!(on_os_end_session(true));
        assert!(is_os_session_ending());
        assert!(is_shutting_down());
        assert!(!should_prevent_window_close());
        assert!(!on_os_end_session(false));
        assert!(is_os_session_ending());
        assert!(!sleep_or_shutdown(Duration::ZERO));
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
        assert!(
            !completed_full_sleep,
            "收到退出信号应立即中断等待并返回 false"
        );
        assert!(
            started.elapsed() < Duration::from_secs(1),
            "唤醒耗时应远低于 10s 休眠上限: {:?}",
            started.elapsed()
        );
        reset_for_test();
    }

    #[test]
    fn committed_session_end_cancels_pending_restart() {
        let _g = test_serial().lock().unwrap_or_else(|e| e.into_inner());
        reset_for_test();
        on_os_query_end_session();
        let restart = std::thread::spawn(|| sleep_or_shutdown(Duration::ZERO));
        assert!(on_os_end_session(true));
        assert!(!restart.join().unwrap());
        reset_for_test();
    }
}
