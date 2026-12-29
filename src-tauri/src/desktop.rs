//! 桌面驻留（F18）：托盘、「动作 → 快捷键」全局热键表、关闭窗口行为、启动参数路由。
//!
//! 默认保持旧行为：不注册任何全局快捷键、关闭窗口即退出、不建托盘、不开机自启。
//! 设置保存在 app_meta：每个动作一个键（`hotkey.<action>`），另有 `hotkey.ignore_fullscreen`
//! 与 `desktop.close_action`；这些键只能经本模块的专用命令写入（通用 set_setting 拦截）。
//! 全局快捷键只在 Rust 侧注册（tauri-plugin-global-shortcut），不向前端开放插件权限；
//! 按下时按快捷键查表再分派动作，不写死某个动作。本批只开放 `toggle_main`。

use crate::db::Database;
use crate::services::settings_service;
use serde::Serialize;
use std::collections::BTreeMap;
use std::str::FromStr;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};
use tauri::menu::{Menu, MenuItem, PredefinedMenuItem};
use tauri::tray::{MouseButton, MouseButtonState, TrayIconBuilder, TrayIconEvent};
use tauri::{AppHandle, Emitter, Manager};
use tauri_plugin_global_shortcut::{GlobalShortcutExt, Modifiers, Shortcut};

pub const CLOSE_ACTION_KEY: &str = "desktop.close_action";
pub const MINIMIZE_TO_TRAY_KEY: &str = "desktop.minimize_to_tray";
pub const IGNORE_FULLSCREEN_KEY: &str = "hotkey.ignore_fullscreen";
pub const TRAY_ID: &str = "taglauncher-tray";
/// 设置变化后广播（设置页、托盘菜单据此同步）
pub const SETTINGS_CHANGED_EVENT: &str = "desktop-settings-changed";
const MENU_SHOW: &str = "tray-show";
const MENU_QUIT: &str = "tray-quit";
const MENU_QUICK: &str = "tray-quick";
const MENU_PIN: &str = "tray-pin";
/// 前台全屏时被忽略的热键：窗口期内连按 3 次强制执行
const FORCE_PRESSES: usize = 3;
const FORCE_WINDOW: Duration = Duration::from_secs(2);

// ───────────────────────────── 动作表 ─────────────────────────────

/// 可绑定全局快捷键的动作。以后加快速搜索、收纳选中项时在此追加，并逐项注册/回滚。
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum HotkeyAction {
    ToggleMain,
    /// 全局快速搜索窗（阶段②）。绑定快捷键即开启功能（预创建隐藏窗口），清除即关闭（销毁窗口）。
    OpenQuick,
    /// 热键 B（阶段③）：收纳前台资源管理器 / 桌面的选中项；没有选中项时收纳剪贴板里的文件。
    CollectSelection,
}

impl HotkeyAction {
    /// 本批开放的动作（设置页只显示这些）
    pub const ALL: [HotkeyAction; 3] = [
        HotkeyAction::ToggleMain,
        HotkeyAction::OpenQuick,
        HotkeyAction::CollectSelection,
    ];

    pub fn id(self) -> &'static str {
        match self {
            HotkeyAction::ToggleMain => "toggle_main",
            HotkeyAction::OpenQuick => "open_quick",
            HotkeyAction::CollectSelection => "collect_selection",
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            HotkeyAction::ToggleMain => "显示 / 隐藏主窗口",
            HotkeyAction::OpenQuick => "打开快速搜索窗",
            HotkeyAction::CollectSelection => if cfg!(target_os = "macos") { "收纳访达选中项" } else { "收纳资源管理器选中项" },
        }
    }

    /// 设置键名带动作名，避免以后从单字段迁移到多字段
    pub fn setting_key(self) -> String {
        format!("hotkey.{}", self.id())
    }

    pub fn parse(value: &str) -> Result<Self, String> {
        Self::ALL
            .into_iter()
            .find(|a| a.id() == value)
            .ok_or_else(|| format!("未知的快捷键动作「{value}」"))
    }
}

/// 关闭窗口行为：退出（默认，旧行为）/ 最小化到托盘。
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum CloseAction {
    Exit,
    Tray,
}

impl CloseAction {
    /// 未设置或无法识别的持久值一律按「退出」处理（不因脏数据改变关闭语义）。
    pub fn from_setting(value: Option<&str>) -> Self {
        match value {
            Some("tray") => CloseAction::Tray,
            _ => CloseAction::Exit,
        }
    }

    pub fn parse(value: &str) -> Result<Self, String> {
        match value {
            "exit" => Ok(CloseAction::Exit),
            "tray" => Ok(CloseAction::Tray),
            other => Err(format!("未知的关闭行为「{other}」，只能是 exit 或 tray")),
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            CloseAction::Exit => "exit",
            CloseAction::Tray => "tray",
        }
    }
}

/// 启动方式：首个实例来自进程参数，后续实例经单实例插件转发参数。
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum LaunchMode {
    /// 显示主窗口（默认）
    Show,
    /// 后台启动：不显示主窗，只驻托盘
    Background,
}

/// 解析启动参数（不含 exe 本身）。认 `--show` / `--background`，后出现的生效；
/// `--collect` 之后全是路径数据（见 collect.rs），不再当开关解析，且未显式 `--show` 时按后台启动
/// （右键收纳只弹快速窗，不打扰主窗）。其余参数忽略。参数只当数据，绝不执行。
pub fn parse_launch_args<I, S>(args: I) -> LaunchMode
where
    I: IntoIterator<Item = S>,
    S: AsRef<str>,
{
    let mut mode = None;
    for arg in args {
        match arg.as_ref() {
            "--show" => mode = Some(LaunchMode::Show),
            "--background" => mode = Some(LaunchMode::Background),
            crate::collect::COLLECT_ARG => return mode.unwrap_or(LaunchMode::Background),
            _ => {}
        }
    }
    mode.unwrap_or(LaunchMode::Show)
}

/// 解析用户录入的快捷键。必须含 Ctrl / Alt / Win 之一：单键或只加 Shift 的组合会拦截日常输入。
pub fn parse_user_shortcut(raw: &str) -> Result<(String, Shortcut), String> {
    let text = raw.trim();
    if text.is_empty() {
        return Err("快捷键为空".to_string());
    }
    let shortcut =
        Shortcut::from_str(text).map_err(|e| format!("无法识别的快捷键「{text}」：{e}"))?;
    if !shortcut
        .mods
        .intersects(Modifiers::CONTROL | Modifiers::ALT | Modifiers::SUPER)
    {
        let mods_hint = if cfg!(target_os = "macos") {
            "⌘ Cmd、⌥ Option 或 ⌃ Ctrl"
        } else {
            "Ctrl、Alt 或 Win"
        };
        return Err(format!(
            "全局快捷键「{text}」至少要包含 {mods_hint} 之一，避免拦截日常输入"
        ));
    }
    Ok((text.to_string(), shortcut))
}

/// "Ctrl+Alt+KeyK" → "Ctrl+Alt+K"（托盘菜单展示用）
pub fn display_accelerator(accelerator: &str) -> String {
    display_accelerator_for(accelerator, cfg!(target_os = "macos"))
}

fn display_accelerator_for(accelerator: &str, is_mac: bool) -> String {
    accelerator
        .split('+')
        .map(|part| {
            if part == "Super" {
                if is_mac { "⌘".to_string() } else { "Win".to_string() }
            } else if let Some(k) = part.strip_prefix("Key").filter(|k| k.len() == 1) {
                k.to_string()
            } else if let Some(d) = part.strip_prefix("Digit").filter(|d| d.len() == 1) {
                d.to_string()
            } else {
                part.to_string()
            }
        })
        .collect::<Vec<_>>()
        .join("+")
}

/// 「前台全屏时忽略」闸门：非全屏直接放行；全屏时只有在窗口期内连按 3 次才放行（逃生口）。
#[derive(Default)]
pub struct PressGate {
    presses: Vec<Instant>,
}

impl PressGate {
    pub fn allow(&mut self, now: Instant, blocked: bool) -> bool {
        if !blocked {
            self.presses.clear();
            return true;
        }
        self.presses
            .retain(|t| now.saturating_duration_since(*t) <= FORCE_WINDOW);
        self.presses.push(now);
        if self.presses.len() >= FORCE_PRESSES {
            self.presses.clear();
            true
        } else {
            false
        }
    }
}

/// 窗口矩形 (l, t, r, b) 是否覆盖整个显示器矩形
#[cfg_attr(not(windows), allow(dead_code))]
pub fn covers_monitor(window: (i32, i32, i32, i32), monitor: (i32, i32, i32, i32)) -> bool {
    window.0 <= monitor.0 && window.1 <= monitor.1 && window.2 >= monitor.2 && window.3 >= monitor.3
}

fn foreground_is_fullscreen() -> bool {
    fullscreen_foreground_monitor().is_some()
}

/// 前台是全屏程序时返回它所在显示器（HMONITOR 数值），否则 None。钉住视图抽屉据此隐藏把手。
#[cfg(windows)]
pub fn fullscreen_foreground_monitor() -> Option<isize> {
    use windows_sys::Win32::Foundation::RECT;
    use windows_sys::Win32::Graphics::Gdi::{
        GetMonitorInfoW, MonitorFromWindow, MONITORINFO, MONITOR_DEFAULTTONEAREST,
    };
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        GetClassNameW, GetForegroundWindow, GetWindowRect, GetWindowThreadProcessId,
    };
    // SAFETY：只读查询前台窗口几何，所有输出缓冲为本函数栈上局部变量
    unsafe {
        let hwnd = GetForegroundWindow();
        if hwnd.is_null() {
            return None;
        }
        let mut pid = 0u32;
        GetWindowThreadProcessId(hwnd, &mut pid);
        if pid == std::process::id() {
            return None;
        }
        // 桌面与任务栏铺满屏幕但不是「全屏程序」
        let mut buf = [0u16; 64];
        let n = GetClassNameW(hwnd, buf.as_mut_ptr(), buf.len() as i32).max(0) as usize;
        let class = String::from_utf16_lossy(&buf[..n]);
        if matches!(class.as_str(), "Progman" | "WorkerW" | "Shell_TrayWnd") {
            return None;
        }
        let mut rect: RECT = std::mem::zeroed();
        if GetWindowRect(hwnd, &mut rect) == 0 {
            return None;
        }
        let monitor = MonitorFromWindow(hwnd, MONITOR_DEFAULTTONEAREST);
        if monitor.is_null() {
            return None;
        }
        let mut info: MONITORINFO = std::mem::zeroed();
        info.cbSize = std::mem::size_of::<MONITORINFO>() as u32;
        if GetMonitorInfoW(monitor, &mut info) == 0 {
            return None;
        }
        let m = info.rcMonitor;
        covers_monitor(
            (rect.left, rect.top, rect.right, rect.bottom),
            (m.left, m.top, m.right, m.bottom),
        )
        .then_some(monitor as isize)
    }
}

#[cfg(not(windows))]
pub fn fullscreen_foreground_monitor() -> Option<isize> {
    None
}

// ───────────────────────────── 运行期状态 ─────────────────────────────

static LAUNCH_MODE: OnceLock<LaunchMode> = OnceLock::new();

#[derive(Default)]
pub struct DesktopState {
    close_to_tray: AtomicBool,
    minimize_to_tray: AtomicBool,
    ignore_fullscreen: AtomicBool,
    inner: Mutex<DesktopInner>,
    /// 仅串行化 set_hotkey 事务。热键回调只拿 inner，绝不获取此锁，避免
    /// register/unregister 在 UI 线程同步等待时与回调形成锁等待环。
    hotkey_update: Mutex<()>,
}

#[derive(Default)]
struct DesktopInner {
    /// 已由本应用注册成功的快捷键：动作 → (原文, 快捷键 id)
    registered: BTreeMap<HotkeyAction, (String, u32)>,
    /// 设置里保存、但启动时注册失败的原因（例如被其他程序占用）
    startup_errors: BTreeMap<HotkeyAction, String>,
    gate: PressGate,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct HotkeyInfo {
    pub action: HotkeyAction,
    pub label: &'static str,
    pub accelerator: Option<String>,
    pub error: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct DesktopSettings {
    pub hotkeys: Vec<HotkeyInfo>,
    pub close_action: CloseAction,
    /// 最小化窗口时隐藏到系统托盘（不占任务栏，默认关）
    pub minimize_to_tray: bool,
    /// 是否已启用开机自启（以系统实际注册状态为准，默认关）
    pub autostart: bool,
    /// 当前平台是否支持开机自启（Windows / macOS）
    pub autostart_supported: bool,
    pub ignore_fullscreen: bool,
    pub launch_mode: LaunchMode,
    /// 托盘图标当前是否存在（托盘模式或后台启动时才有）
    pub tray_active: bool,
    /// 快速窗选项（失焦隐藏 / 保留输入 / 唤出显示器）
    pub quick: crate::quick::QuickOptions,
    /// 钉住视图设置（托盘菜单据此出现「显示 / 隐藏钉住视图」）
    pub pin: crate::pin::PinSettings,
}

impl DesktopState {
    pub fn close_to_tray(&self) -> bool {
        self.close_to_tray.load(Ordering::SeqCst)
    }

    pub fn minimize_to_tray(&self) -> bool {
        self.minimize_to_tray.load(Ordering::SeqCst)
    }

    fn snapshot(&self, app: &AppHandle) -> DesktopSettings {
        let inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        DesktopSettings {
            hotkeys: HotkeyAction::ALL
                .into_iter()
                .map(|action| HotkeyInfo {
                    action,
                    label: action.label(),
                    accelerator: inner.registered.get(&action).map(|(a, _)| a.clone()),
                    error: inner.startup_errors.get(&action).cloned(),
                })
                .collect(),
            close_action: if self.close_to_tray() {
                CloseAction::Tray
            } else {
                CloseAction::Exit
            },
            minimize_to_tray: self.minimize_to_tray(),
            autostart: autostart::is_enabled(),
            autostart_supported: autostart::SUPPORTED,
            ignore_fullscreen: self.ignore_fullscreen.load(Ordering::SeqCst),
            launch_mode: launch_mode(),
            tray_active: app.tray_by_id(TRAY_ID).is_some(),
            quick: crate::quick::options(),
            pin: crate::pin::settings(),
        }
    }
}

pub fn launch_mode() -> LaunchMode {
    LAUNCH_MODE.get().copied().unwrap_or(LaunchMode::Show)
}

// ───────────────────────────── 动作分派 ─────────────────────────────

/// 全局快捷键回调：按快捷键 id 查表得到动作，经「全屏忽略」闸门后分派。
pub fn on_shortcut_pressed(app: &AppHandle, shortcut: &Shortcut) {
    if crate::lifecycle::is_shutting_down() {
        return;
    }
    let t0_ms = crate::quick::now_ms();
    let Some(state) = app.try_state::<DesktopState>() else {
        return;
    };
    let action = {
        let mut inner = state.inner.lock().unwrap_or_else(|e| e.into_inner());
        let Some(action) = inner
            .registered
            .iter()
            .find(|(_, (_, id))| *id == shortcut.id())
            .map(|(a, _)| *a)
        else {
            return;
        };
        let blocked = state.ignore_fullscreen.load(Ordering::SeqCst) && foreground_is_fullscreen();
        if !inner.gate.allow(Instant::now(), blocked) {
            log::info!(
                "[desktop] 前台全屏，忽略热键 {}（2 秒内连按 3 次可强制）",
                action.id()
            );
            return;
        }
        action
    };
    match action {
        HotkeyAction::ToggleMain => toggle_main_window(app),
        HotkeyAction::OpenQuick => crate::quick::toggle(app, t0_ms),
        HotkeyAction::CollectSelection => collect_selection(app),
    }
}

/// 热键 B：先取前台窗口（之后弹窗会改变前台），在 STA 线程里读资源管理器选中项；
/// 读不到（前台不是资源管理器、没有选中、权限不同）时改收剪贴板里的文件；都没有则提示音。
pub fn collect_selection(app: &AppHandle) {
    let foreground = crate::explorer_selection::foreground_window();
    let app = app.clone();
    let _ = std::thread::Builder::new()
        .name("tl-collect-selection".into())
        .spawn(move || {
            let mut paths =
                crate::explorer_selection::selection_of(foreground).unwrap_or_else(|e| {
                    log::warn!("[desktop] {e}");
                    Vec::new()
                });
            let mut source = "explorer";
            if paths.is_empty() {
                paths = crate::shell_clipboard::read_clipboard_candidates();
                source = "clipboard";
            }
            if crate::lifecycle::is_shutting_down() {
                return;
            }
            if crate::collect::submit_now(&app, paths).is_none() {
                log::info!("[desktop] 收纳热键：前台没有资源管理器选中项，剪贴板里也没有文件");
                beep();
            } else {
                log::info!("[desktop] 收纳热键：来源 {source}");
            }
        });
}

fn beep() {
    #[cfg(windows)]
    // SAFETY：无指针参数
    unsafe {
        windows_sys::Win32::System::Diagnostics::Debug::MessageBeep(
            windows_sys::Win32::UI::WindowsAndMessaging::MB_ICONWARNING,
        );
    }
}

/// 唤起/收起主窗口：可见且有焦点时收起（托盘模式隐藏，否则最小化），其余情况显示并聚焦。
pub fn toggle_main_window(app: &AppHandle) {
    let Some(window) = app.get_webview_window("main") else {
        return;
    };
    let visible = window.is_visible().unwrap_or(false);
    let minimized = window.is_minimized().unwrap_or(false);
    let focused = window.is_focused().unwrap_or(false);
    if visible && !minimized && focused {
        let to_tray = app
            .try_state::<DesktopState>()
            .is_some_and(|s| s.close_to_tray())
            || app.tray_by_id(TRAY_ID).is_some();
        if to_tray {
            hide_main_to_tray(&window);
        } else {
            let _ = window.minimize();
        }
    } else {
        show_main_window(app);
    }
}

/// 主窗收到托盘：隐藏 HWND，并把 WebView2 controller 设为不可见。
/// Tauri 的 `hide` 只隐藏窗口，WebView2 仍以为自己可见，页面里的无限动画（缩略图占位脉冲、
/// 加载转圈）和光标闪烁会继续合成，只能靠 Chromium 的遮挡推断才停。显式 `SetIsVisible(false)`
/// 让页面进入 hidden：rAF 与 CSS 动画停止、渲染降频（WebView2 文档推荐的隐藏 / 最小化做法）。
pub fn hide_main_to_tray(window: &tauri::WebviewWindow) {
    let _ = window.hide();
    crate::quick::set_controller_visible(window, false);
}

pub fn show_main_window(app: &AppHandle) {
    if crate::lifecycle::is_shutting_down() {
        return;
    }
    if let Some(window) = app.get_webview_window("main") {
        crate::quick::set_controller_visible(&window, true);
        let _ = window.unminimize();
        let _ = window.show();
        let _ = window.set_focus();
    }
    // 唤出即检测外部写入：隐藏期间检测间隔较长，唤出时不等下一轮
    crate::data_sync::poke();
    // 隐藏期间跳过了周期对账，恢复可见时若距上次已超节流间隔立即补跑
    crate::services::reconcile_runtime::catch_up_if_due(app);
}

/// 单实例回调：第二次启动转发来的参数（含 exe 本身）按参数路由处理。
pub fn handle_second_instance(app: &AppHandle, args: &[String]) {
    if crate::lifecycle::is_shutting_down() {
        return;
    }
    // 右键菜单 / 发送到：每项一进程转发过来，交给收纳会话合并
    if let Some(paths) = crate::collect::collect_args(args.iter().skip(1)) {
        let req = crate::menu_delivery::request_id_from_args(args.iter().skip(1));
        let receipt = crate::collect::submit(app, paths, req.as_deref());
        crate::menu_delivery::record_merge(req.as_deref(), &receipt);
        return;
    }
    match parse_launch_args(args.iter().skip(1)) {
        LaunchMode::Show => show_main_window(app),
        // 已在运行：后台启动请求不打扰用户（不动窗口），托盘按现有设置重新同步（幂等）；
        // 是否需要托盘只看首个实例的启动方式与「关闭到托盘」，不因二次 --background 新增
        LaunchMode::Background => sync_tray(app),
    }
}

// ───────────────────────────── 托盘（由数据模型生成） ─────────────────────────────

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TrayEntry {
    Item { id: &'static str, label: String },
    Separator,
}

/// 托盘菜单模型：由设置生成，设置变化即重建。以后加「快速搜索」「右键菜单：已开启」等项在此扩展。
pub fn tray_menu_model(settings: &DesktopSettings) -> Vec<TrayEntry> {
    let toggle = accelerator_of(settings, HotkeyAction::ToggleMain);
    let show_label = match toggle {
        Some(acc) => format!("显示 TagLauncher（{}）", display_accelerator(acc)),
        None => "显示 TagLauncher".to_string(),
    };
    let mut model = vec![TrayEntry::Item {
        id: MENU_SHOW,
        label: show_label,
    }];
    // 快速搜索窗开启（已绑定快捷键）时才出现
    if let Some(acc) = accelerator_of(settings, HotkeyAction::OpenQuick) {
        model.push(TrayEntry::Item {
            id: MENU_QUICK,
            label: format!("快速搜索（{}）", display_accelerator(acc)),
        });
    }
    // 已选好来源时出现钉住视图开关
    if settings.pin.source.is_some() {
        model.push(TrayEntry::Item {
            id: MENU_PIN,
            label: if settings.pin.enabled {
                "隐藏钉住视图".to_string()
            } else {
                "显示钉住视图".to_string()
            },
        });
    }
    model.extend([
        TrayEntry::Separator,
        TrayEntry::Item {
            id: MENU_QUIT,
            label: "退出".to_string(),
        },
    ]);
    model
}

fn accelerator_of(settings: &DesktopSettings, action: HotkeyAction) -> Option<&str> {
    settings
        .hotkeys
        .iter()
        .find(|h| h.action == action)
        .and_then(|h| h.accelerator.as_deref())
}

/// 是否需要托盘：关闭到托盘、最小化到托盘，或后台启动（否则没有入口唤回主窗）
fn tray_needed(app: &AppHandle) -> bool {
    launch_mode() == LaunchMode::Background
        || app
            .try_state::<DesktopState>()
            .is_some_and(|s| s.close_to_tray() || s.minimize_to_tray())
}

fn build_menu(app: &AppHandle, model: &[TrayEntry]) -> tauri::Result<Menu<tauri::Wry>> {
    let menu = Menu::new(app)?;
    for entry in model {
        match entry {
            TrayEntry::Item { id, label } => {
                menu.append(&MenuItem::with_id(app, *id, label, true, None::<&str>)?)?
            }
            TrayEntry::Separator => menu.append(&PredefinedMenuItem::separator(app)?)?,
        }
    }
    Ok(menu)
}

fn create_tray(app: &AppHandle, menu: &Menu<tauri::Wry>) -> Result<(), String> {
    let mut builder = TrayIconBuilder::with_id(TRAY_ID)
        .tooltip("TagLauncher")
        .menu(menu)
        .show_menu_on_left_click(false)
        .on_menu_event(|app, event| match event.id().as_ref() {
            MENU_SHOW => show_main_window(app),
            MENU_QUICK => crate::quick::toggle(app, crate::quick::now_ms()),
            MENU_PIN => {
                // 可能要创建窗口：离开主线程
                let app = app.clone();
                std::thread::spawn(move || {
                    let mut next = crate::pin::settings();
                    next.enabled = !next.enabled;
                    if let Err(e) = crate::pin::apply_settings(&app, next) {
                        log::warn!("[desktop] 切换钉住视图失败：{e}");
                    }
                });
            }
            // 由 ExitRequested 统一处理正在进行的整库覆盖和退出收尾。
            MENU_QUIT => {
                crate::lifecycle::begin_shutdown();
                app.exit(0);
            }
            _ => {}
        })
        .on_tray_icon_event(|tray, event| {
            if let TrayIconEvent::Click {
                button: MouseButton::Left,
                button_state: MouseButtonState::Up,
                ..
            } = event
            {
                show_main_window(tray.app_handle());
            }
        });
    if let Some(icon) = app.default_window_icon() {
        builder = builder.icon(icon.clone());
    }
    let _tray = builder
        .build(app)
        .map_err(|e| format!("创建托盘图标失败：{e}"))?;
    #[cfg(windows)]
    {
        use windows_sys::Win32::UI::Shell::SetWindowSubclass;
        // with_inner_tray_icon 在托盘窗口所属的 UI 线程执行。
        let installed = _tray.with_inner_tray_icon(|icon| unsafe {
            SetWindowSubclass(icon.window_handle(), Some(tray_subclass), 1, 0) != 0
        });
        if !matches!(installed, Ok(true)) {
            log::warn!("[desktop] 无法安装托盘窗口销毁保护");
        }
    }
    Ok(())
}

// tray-icon 0.25.1 在 WM_DESTROY 中释放 Box，后继消息仍会读取 GWLP_USERDATA。
// 由原窗口过程释放一次，随后清空槽位，供 WM_NCDESTROY 和定时器回调判空。
#[cfg(windows)]
unsafe extern "system" fn tray_subclass(
    hwnd: windows_sys::Win32::Foundation::HWND,
    msg: u32,
    wparam: usize,
    lparam: isize,
    id: usize,
    _: usize,
) -> isize {
    use windows_sys::Win32::UI::Shell::{DefSubclassProc, RemoveWindowSubclass};
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        SetWindowLongPtrW, GWLP_USERDATA, WM_DESTROY, WM_NCDESTROY,
    };
    if msg == WM_NCDESTROY {
        unsafe { RemoveWindowSubclass(hwnd, Some(tray_subclass), id) };
    }
    let result = unsafe { DefSubclassProc(hwnd, msg, wparam, lparam) };
    if msg == WM_DESTROY {
        unsafe { SetWindowLongPtrW(hwnd, GWLP_USERDATA, 0) };
    }
    result
}

/// 退出或重启前显式移除系统托盘图标，避免任务栏残留悬停才消失的幽灵图标。
pub fn shutdown_tray(app: &AppHandle) {
    if let Some(tray) = app.remove_tray_by_id(TRAY_ID) {
        let _ = tray.set_visible(false);
    }
}

/// 设置变化后重建托盘菜单并广播（钉住视图等模块用）
pub fn refresh_tray(app: &AppHandle) {
    sync_tray(app);
}

/// 按当前设置建立/重建/移除托盘，并广播设置变化。
fn sync_tray(app: &AppHandle) {
    if crate::lifecycle::is_shutting_down() {
        return;
    }
    if let Err(e) = try_sync_tray(app) {
        log::warn!("[desktop] {e}");
    }
    if let Some(state) = app.try_state::<DesktopState>() {
        let _ = app.emit(SETTINGS_CHANGED_EVENT, state.snapshot(app));
    }
}

fn try_sync_tray(app: &AppHandle) -> Result<(), String> {
    if crate::lifecycle::is_shutting_down() {
        return Ok(());
    }
    if !tray_needed(app) {
        shutdown_tray(app);
        return Ok(());
    }
    let Some(state) = app.try_state::<DesktopState>() else {
        return Ok(());
    };
    let model = tray_menu_model(&state.snapshot(app));
    let menu = build_menu(app, &model).map_err(|e| format!("生成托盘菜单失败：{e}"))?;
    match app.tray_by_id(TRAY_ID) {
        Some(tray) => tray
            .set_menu(Some(menu))
            .map_err(|e| format!("更新托盘菜单失败：{e}")),
        None => create_tray(app, &menu),
    }
}

// ───────────────────────────── 注册 / 启动恢复 ─────────────────────────────

fn register(app: &AppHandle, text: &str) -> Result<u32, String> {
    let (_, shortcut) = parse_user_shortcut(text)?;
    app.global_shortcut()
        .register(shortcut)
        .map(|_| shortcut.id())
        .map_err(|e| format!("无法注册全局快捷键「{text}」，可能已被其他程序占用（{e}）"))
}

fn unregister(app: &AppHandle, text: &str) {
    if let Ok((_, shortcut)) = parse_user_shortcut(text) {
        if let Err(e) = app.global_shortcut().unregister(shortcut) {
            log::warn!("[desktop] 注销全局快捷键 {text} 失败：{e}");
        }
    }
}

fn apply_registered(inner: &mut DesktopInner, action: HotkeyAction, entry: Option<(String, u32)>) {
    match entry {
        Some(entry) => {
            inner.registered.insert(action, entry);
        }
        None => {
            inner.registered.remove(&action);
        }
    }
}

fn rollback_kept_message(restored: &Option<(String, u32)>) -> String {
    match restored {
        Some((p, _)) => format!("，已保留原快捷键「{p}」"),
        None => "，该快捷键保持未启用".to_string(),
    }
}

fn rollback_hotkey_registration(
    previous: &Option<(String, u32)>,
    register: &mut impl FnMut(&str) -> Result<u32, String>,
) -> Option<(String, u32)> {
    let (old, _) = previous.as_ref()?;
    match register(old) {
        Ok(id) => Some((old.clone(), id)),
        Err(e) => {
            log::warn!("[desktop] 回滚旧快捷键失败：{e}");
            None
        }
    }
}

/// 注销旧键、注册新键并持久化。失败时回滚旧键。
/// 调用方不得在持有 `DesktopInner` 时进入：`register`/`unregister` 可能派发到 UI 线程并同步等待。
fn swap_hotkey_registration(
    previous: &Option<(String, u32)>,
    next_text: Option<&str>,
    mut register: impl FnMut(&str) -> Result<u32, String>,
    mut unregister: impl FnMut(&str),
    save: impl FnOnce(Option<&str>) -> Result<(), String>,
) -> Result<Option<(String, u32)>, (String, Option<(String, u32)>)> {
    if let Some((old, _)) = previous {
        unregister(old);
    }
    let mut new_entry = None;
    if let Some(text) = next_text {
        match register(text) {
            Ok(id) => new_entry = Some((text.to_string(), id)),
            Err(e) => {
                let restored = rollback_hotkey_registration(previous, &mut register);
                let kept = rollback_kept_message(&restored);
                return Err((format!("{e}{kept}"), restored));
            }
        }
    }
    if let Err(e) = save(new_entry.as_ref().map(|(t, _)| t.as_str())) {
        if let Some((text, _)) = &new_entry {
            unregister(text);
        }
        let restored = rollback_hotkey_registration(previous, &mut register);
        return Err((format!("保存快捷键失败：{e}"), restored));
    }
    Ok(new_entry)
}

/// 启动时按设置恢复。注册失败只记录原因（设置页可见），不阻断启动、不改用户设置。
pub fn init(app: &AppHandle, mode: LaunchMode) {
    let _ = LAUNCH_MODE.set(mode);
    let state = DesktopState::default();
    let (hotkeys, close_action, minimize_to_tray, ignore_fullscreen) = {
        let db = app.state::<Database>();
        let conn = db.get_conn();
        let hotkeys: Vec<(HotkeyAction, String)> = HotkeyAction::ALL
            .into_iter()
            .filter_map(|a| {
                settings_service::get_setting(&conn, &a.setting_key())
                    .filter(|s| !s.trim().is_empty())
                    .map(|s| (a, s))
            })
            .collect();
        (
            hotkeys,
            CloseAction::from_setting(
                settings_service::get_setting(&conn, CLOSE_ACTION_KEY).as_deref(),
            ),
            // 默认关：只有显式 "1" 才开启最小化到托盘
            settings_service::get_setting(&conn, MINIMIZE_TO_TRAY_KEY).as_deref() == Some("1"),
            // 默认开：只有显式 "0" 才关闭
            settings_service::get_setting(&conn, IGNORE_FULLSCREEN_KEY).as_deref() != Some("0"),
        )
    };
    {
        let db = app.state::<Database>();
        let conn = db.get_conn();
        crate::quick::set_options(crate::quick::QuickOptions::from_settings(|k| {
            settings_service::get_setting(&conn, k)
        }));
    }
    state
        .close_to_tray
        .store(close_action == CloseAction::Tray, Ordering::SeqCst);
    state
        .minimize_to_tray
        .store(minimize_to_tray, Ordering::SeqCst);
    state
        .ignore_fullscreen
        .store(ignore_fullscreen, Ordering::SeqCst);
    {
        let mut registered = BTreeMap::new();
        let mut startup_errors = BTreeMap::new();
        // 注册在锁外完成：插件会派发到 UI 线程并同步等待，持 inner 会与热键回调死锁。
        for (action, text) in hotkeys {
            match register(app, &text) {
                Ok(id) => {
                    registered.insert(action, (text, id));
                }
                Err(e) => {
                    log::warn!("[desktop] {e}");
                    startup_errors.insert(action, e);
                }
            }
        }
        let mut inner = state.inner.lock().unwrap_or_else(|e| e.into_inner());
        inner.registered = registered;
        inner.startup_errors = startup_errors;
    }
    let quick_enabled = state
        .inner
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .registered
        .contains_key(&HotkeyAction::OpenQuick);
    app.manage(state);
    crate::pin::init(app);
    sync_tray(app);
    crate::quick::sync_window(app, quick_enabled || crate::pin::active());
}

/// quick 窗口是否需要常驻：快速搜索开启，或钉住视图开启（共用同一个 WebView）
pub fn quick_window_needed(app: &AppHandle) -> bool {
    quick_enabled(app) || crate::pin::active()
}

/// 快速搜索窗是否开启（「打开快速搜索窗」已绑定快捷键）
pub fn quick_enabled(app: &AppHandle) -> bool {
    app.try_state::<DesktopState>().is_some_and(|s| {
        s.inner
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .registered
            .contains_key(&HotkeyAction::OpenQuick)
    })
}

// ───────────────────────────── 命令 ─────────────────────────────

#[tauri::command]
pub fn get_desktop_settings(app: AppHandle) -> DesktopSettings {
    app.state::<DesktopState>().snapshot(&app)
}

/// 窗口刚被前端显示（启动时主题就绪后的 show）：立即检测一次外部写入。
/// 没有焦点的显示不会触发 Focused 事件，隐藏期的检测间隔又较长，冷路径靠这里补上。
#[tauri::command]
pub fn wake_data_sync() {
    crate::data_sync::poke();
}

/// 首个实例的启动方式：前端据此决定主题就绪后是否显示主窗（后台启动不显示）。
#[tauri::command]
pub fn get_launch_mode() -> LaunchMode {
    launch_mode()
}

/// 设置或清除（None）某个动作的全局快捷键。先注销旧键再注册新键；新键注册失败（冲突/占用）
/// 或保存失败时重新注册旧键并返回错误，设置保持旧值。同一组合不能绑给两个动作。
/// async：注册需派发到主线程，不能在主线程上同步等待。
#[tauri::command]
pub async fn set_hotkey(
    app: AppHandle,
    action: String,
    shortcut: Option<String>,
) -> Result<DesktopSettings, String> {
    crate::db::ensure_writes_allowed()?;
    let action = HotkeyAction::parse(action.trim())?;
    let next = match shortcut.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
        Some(text) => Some(parse_user_shortcut(text)?),
        None => None,
    };
    let state = app.state::<DesktopState>();
    // 与热键回调分离：此锁只挡并发 set_hotkey，回调不获取。
    let _update_guard = state.hotkey_update.lock().unwrap_or_else(|e| e.into_inner());
    let (previous, had_startup_error) = {
        let mut inner = state.inner.lock().unwrap_or_else(|e| e.into_inner());
        let previous = inner.registered.get(&action).cloned();
        if previous.as_ref().map(|(_, id)| *id) == next.as_ref().map(|(_, s)| s.id()) {
            let had_err = inner.startup_errors.remove(&action).is_some();
            (None, had_err)
        } else if let Some((text, shortcut)) = &next {
            if let Some((other, _)) = inner
                .registered
                .iter()
                .find(|(a, (_, id))| **a != action && *id == shortcut.id())
            {
                return Err(format!(
                    "「{text}」已用于「{}」，请换一个组合",
                    other.label()
                ));
            }
            (Some(previous), false)
        } else {
            (Some(previous), false)
        }
    };
    let Some(previous) = previous else {
        // 启动时注册失败的快捷键用户点击「清除」时，须把持久化配置一并清空，避免重启后复活。
        if had_startup_error && next.is_none() {
            let db = app.state::<Database>();
            let conn = db.get_conn();
            settings_service::set_setting(&conn, &action.setting_key(), "")?;
        }
        // 快捷键未变：已清启动错误。snapshot 必须在释放 inner 之后调用。
        if action == HotkeyAction::OpenQuick {
            crate::quick::sync_window(&app, quick_window_needed(&app));
        }
        sync_tray(&app);
        return Ok(state.snapshot(&app));
    };

    let result = swap_hotkey_registration(
        &previous,
        next.as_ref().map(|(text, _)| text.as_str()),
        |text| register(&app, text),
        |text| unregister(&app, text),
        |value| {
            let db = app.state::<Database>();
            let conn = db.get_conn();
            settings_service::set_setting(&conn, &action.setting_key(), value.unwrap_or(""))
        },
    );
    {
        let mut inner = state.inner.lock().unwrap_or_else(|e| e.into_inner());
        match &result {
            Ok(entry) => {
                apply_registered(&mut inner, action, entry.clone());
                inner.startup_errors.remove(&action);
            }
            Err((_, restored)) => apply_registered(&mut inner, action, restored.clone()),
        }
    }
    if let Err((e, _)) = result {
        return Err(e);
    }
    if action == HotkeyAction::OpenQuick {
        crate::quick::sync_window(&app, quick_window_needed(&app));
    }
    sync_tray(&app);
    Ok(state.snapshot(&app))
}

/// 设置关闭窗口行为。切到托盘时托盘随之建立；建立失败则不保存、保持旧值。
#[tauri::command]
pub fn set_close_action(app: AppHandle, action: String) -> Result<DesktopSettings, String> {
    crate::db::ensure_writes_allowed()?;
    let action = CloseAction::parse(action.trim())?;
    let state = app.state::<DesktopState>();
    let previous = state.close_to_tray();
    state
        .close_to_tray
        .store(action == CloseAction::Tray, Ordering::SeqCst);
    if let Err(e) = try_sync_tray(&app) {
        state.close_to_tray.store(previous, Ordering::SeqCst);
        let _ = try_sync_tray(&app);
        return Err(e);
    }
    let saved = {
        let db = app.state::<Database>();
        let conn = db.get_conn();
        settings_service::set_setting(&conn, CLOSE_ACTION_KEY, action.as_str())
    };
    if let Err(e) = saved {
        state.close_to_tray.store(previous, Ordering::SeqCst);
        sync_tray(&app);
        return Err(format!("保存关闭行为失败：{e}"));
    }
    sync_tray(&app);
    Ok(state.snapshot(&app))
}

/// 设置最小化窗口时是否隐藏到系统托盘（不占任务栏）。
/// 开启时随之建立托盘；建立或落库失败时回滚，保证不会出现隐藏后无托盘唤回的情况。
#[tauri::command]
pub fn set_minimize_to_tray(app: AppHandle, enabled: bool) -> Result<DesktopSettings, String> {
    crate::db::ensure_writes_allowed()?;
    let state = app.state::<DesktopState>();
    let previous = state.minimize_to_tray();
    state.minimize_to_tray.store(enabled, Ordering::SeqCst);
    if let Err(e) = try_sync_tray(&app) {
        state.minimize_to_tray.store(previous, Ordering::SeqCst);
        let _ = try_sync_tray(&app);
        return Err(e);
    }
    let saved = {
        let db = app.state::<Database>();
        let conn = db.get_conn();
        settings_service::set_setting(&conn, MINIMIZE_TO_TRAY_KEY, if enabled { "1" } else { "0" })
    };
    if let Err(e) = saved {
        state.minimize_to_tray.store(previous, Ordering::SeqCst);
        sync_tray(&app);
        return Err(format!("保存最小化行为失败：{e}"));
    }
    sync_tray(&app);
    Ok(state.snapshot(&app))
}

/// 开关开机自启（以 `--background` 静默驻托盘启动，不弹出主窗口）。
/// 状态以操作系统注册项为准（Windows HKCU Run / macOS LaunchAgents），无需管理员权限。
#[tauri::command]
pub fn set_autostart(app: AppHandle, enabled: bool) -> Result<DesktopSettings, String> {
    crate::db::ensure_writes_allowed()?;
    autostart::set_enabled(enabled)?;
    sync_tray(&app);
    Ok(app.state::<DesktopState>().snapshot(&app))
}

/// 前台全屏时忽略全局快捷键（默认开；2 秒内连按 3 次仍可强制）。
#[tauri::command]
pub fn set_hotkey_ignore_fullscreen(
    app: AppHandle,
    enabled: bool,
) -> Result<DesktopSettings, String> {
    crate::db::ensure_writes_allowed()?;
    {
        let db = app.state::<Database>();
        let conn = db.get_conn();
        settings_service::set_setting(
            &conn,
            IGNORE_FULLSCREEN_KEY,
            if enabled { "1" } else { "0" },
        )?;
    }
    let state = app.state::<DesktopState>();
    state.ignore_fullscreen.store(enabled, Ordering::SeqCst);
    sync_tray(&app);
    Ok(state.snapshot(&app))
}

/// 快速窗选项：落库后立即生效（下次唤出 / 失焦即按新值）。
#[tauri::command]
pub fn set_quick_options(
    app: AppHandle,
    options: crate::quick::QuickOptions,
) -> Result<DesktopSettings, String> {
    crate::db::ensure_writes_allowed()?;
    {
        let db = app.state::<Database>();
        let conn = db.get_conn();
        for (key, value) in options.to_settings() {
            settings_service::set_setting(&conn, key, value)?;
        }
    }
    crate::quick::set_options(options);
    sync_tray(&app);
    Ok(app.state::<DesktopState>().snapshot(&app))
}

/// 开机自启（Windows `HKCU\...\Run` / macOS `~/Library/LaunchAgents`），以 `--background` 静默驻托盘启动。
mod autostart {
    pub const SUPPORTED: bool = cfg!(windows) || cfg!(target_os = "macos");

    #[cfg_attr(not(windows), allow(dead_code))]
    pub const RUN_KEY: &str = r"Software\Microsoft\Windows\CurrentVersion\Run";
    #[cfg_attr(not(windows), allow(dead_code))]
    const STARTUP_APPROVED_KEY: &str =
        r"Software\Microsoft\Windows\CurrentVersion\Explorer\StartupApproved\Run";
    #[cfg_attr(not(windows), allow(dead_code))]
    pub const RUN_VALUE: &str = "TagLauncher";
    #[cfg_attr(not(target_os = "macos"), allow(dead_code))]
    const MAC_AGENT_LABEL: &str = "com.taglauncher.app";

    /// Windows 任务管理器「启动应用」禁用标记判定：StartupApproved 首字节奇数表示已禁用。
    #[cfg_attr(not(windows), allow(dead_code))]
    pub fn startup_approved_disabled(bytes: &[u8]) -> bool {
        bytes.first().is_some_and(|b| b & 1 == 1)
    }

    /// Windows Run 注册表值：给 exe 加引号，并附 `--background` 静默启动参数。
    #[cfg_attr(not(windows), allow(dead_code))]
    pub fn windows_command_line(exe: &str) -> String {
        format!("\"{exe}\" --background")
    }

    #[cfg_attr(not(target_os = "macos"), allow(dead_code))]
    fn xml_escape(raw: &str) -> String {
        raw.replace('&', "&amp;")
            .replace('<', "&lt;")
            .replace('>', "&gt;")
            .replace('"', "&quot;")
            .replace('\'', "&apos;")
    }

    /// macOS LaunchAgent plist 内容：登录后静默后台运行。
    #[cfg_attr(not(target_os = "macos"), allow(dead_code))]
    pub fn macos_plist_content(exe: &str) -> String {
        let escaped = xml_escape(exe);
        format!(
            "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n\
<!DOCTYPE plist PUBLIC \"-//Apple//DTD PLIST 1.0//EN\" \"http://www.apple.com/DTDs/PropertyList-1.0.dtd\">\n\
<plist version=\"1.0\">\n\
<dict>\n\
  <key>Label</key>\n\
  <string>{MAC_AGENT_LABEL}</string>\n\
  <key>ProgramArguments</key>\n\
  <array>\n\
    <string>{escaped}</string>\n\
    <string>--background</string>\n\
  </array>\n\
  <key>RunAtLoad</key>\n\
  <true/>\n\
</dict>\n\
</plist>\n"
        )
    }

    #[cfg(windows)]
    pub fn is_enabled() -> bool {
        use winreg::enums::HKEY_CURRENT_USER;
        use winreg::RegKey;
        let hkcu = RegKey::predef(HKEY_CURRENT_USER);
        let has_run = hkcu
            .open_subkey(RUN_KEY)
            .ok()
            .and_then(|k| k.get_value::<String, _>(RUN_VALUE).ok())
            .is_some_and(|v| !v.trim().is_empty());
        if !has_run {
            return false;
        }
        // 任务管理器禁用启动项不会删 Run 值，而是写 StartupApproved\Run 奇数首字节
        let disabled_by_os = hkcu
            .open_subkey(STARTUP_APPROVED_KEY)
            .ok()
            .and_then(|k| k.get_raw_value(RUN_VALUE).ok())
            .is_some_and(|v| startup_approved_disabled(&v.bytes));
        !disabled_by_os
    }

    #[cfg(windows)]
    fn clear_startup_approved(hkcu: &winreg::RegKey) {
        use winreg::enums::KEY_SET_VALUE;
        if let Ok(key) = hkcu.open_subkey_with_flags(STARTUP_APPROVED_KEY, KEY_SET_VALUE) {
            let _ = key.delete_value(RUN_VALUE);
        }
    }

    #[cfg(windows)]
    pub fn set_enabled(enabled: bool) -> Result<(), String> {
        use std::io::ErrorKind;
        use winreg::enums::{HKEY_CURRENT_USER, KEY_SET_VALUE};
        use winreg::RegKey;

        let hkcu = RegKey::predef(HKEY_CURRENT_USER);
        if enabled {
            let exe = std::env::current_exe()
                .map_err(|e| format!("无法获取程序路径：{e}"))?
                .to_string_lossy()
                .to_string();
            let (key, _) = hkcu
                .create_subkey(RUN_KEY)
                .map_err(|e| format!("无法打开开机启动注册表项：{e}"))?;
            key.set_value(RUN_VALUE, &windows_command_line(&exe))
                .map_err(|e| format!("写入开机自启失败：{e}"))?;
            // 清除任务管理器曾留下的禁用记录，使开启操作立即生效
            clear_startup_approved(&hkcu);
        } else {
            match hkcu.open_subkey_with_flags(RUN_KEY, KEY_SET_VALUE) {
                Ok(key) => match key.delete_value(RUN_VALUE) {
                    Ok(()) => {}
                    Err(e) if e.kind() == ErrorKind::NotFound => {}
                    Err(e) => return Err(format!("关闭开机自启失败：{e}")),
                },
                Err(e) if e.kind() == ErrorKind::NotFound => {}
                Err(e) => return Err(format!("访问开机启动注册表项失败：{e}")),
            }
            clear_startup_approved(&hkcu);
        }
        Ok(())
    }

    #[cfg(target_os = "macos")]
    fn macos_plist_path() -> Result<std::path::PathBuf, String> {
        let home = std::env::var_os("HOME").ok_or_else(|| "无法获取用户主目录（HOME）".to_string())?;
        Ok(std::path::PathBuf::from(home)
            .join("Library")
            .join("LaunchAgents")
            .join(format!("{MAC_AGENT_LABEL}.plist")))
    }

    #[cfg(target_os = "macos")]
    pub fn is_enabled() -> bool {
        macos_plist_path().is_ok_and(|p| p.is_file())
    }

    #[cfg(target_os = "macos")]
    pub fn set_enabled(enabled: bool) -> Result<(), String> {
        let path = macos_plist_path()?;
        if enabled {
            let exe = std::env::current_exe()
                .map_err(|e| format!("无法获取程序路径：{e}"))?
                .to_string_lossy()
                .to_string();
            if let Some(parent) = path.parent() {
                std::fs::create_dir_all(parent)
                    .map_err(|e| format!("无法创建 LaunchAgents 目录：{e}"))?;
            }
            crate::extensions::fs_util::atomic_write_bytes(&path, macos_plist_content(&exe).as_bytes())
                .map_err(|e| format!("写入开机自启配置失败：{e}"))?;
        } else if let Err(e) = std::fs::remove_file(&path) {
            if e.kind() != std::io::ErrorKind::NotFound {
                return Err(format!("关闭开机自启失败：{e}"));
            }
        }
        Ok(())
    }

    #[cfg(all(not(windows), not(target_os = "macos")))]
    pub fn is_enabled() -> bool {
        false
    }

    #[cfg(all(not(windows), not(target_os = "macos")))]
    pub fn set_enabled(_enabled: bool) -> Result<(), String> {
        Err("当前平台暂不支持开机自启".to_string())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn close_action_defaults_to_exit_and_rejects_unknown() {
        assert_eq!(CloseAction::from_setting(None), CloseAction::Exit);
        assert_eq!(
            CloseAction::from_setting(Some("garbage")),
            CloseAction::Exit
        );
        assert_eq!(CloseAction::from_setting(Some("tray")), CloseAction::Tray);
        assert!(CloseAction::parse("minimize").is_err());
        assert_eq!(CloseAction::parse("tray").unwrap().as_str(), "tray");
    }

    #[test]
    fn hotkey_actions_use_action_named_setting_keys() {
        assert_eq!(HotkeyAction::ToggleMain.setting_key(), "hotkey.toggle_main");
        assert_eq!(
            HotkeyAction::parse("toggle_main").unwrap(),
            HotkeyAction::ToggleMain
        );
        assert_eq!(
            HotkeyAction::parse("open_quick").unwrap(),
            HotkeyAction::OpenQuick
        );
        assert_eq!(HotkeyAction::OpenQuick.setting_key(), "hotkey.open_quick");
        assert!(
            HotkeyAction::parse("quick_search").is_err(),
            "未开放的动作一律拒绝"
        );
    }

    #[test]
    fn shortcut_requires_ctrl_alt_or_win() {
        assert!(parse_user_shortcut("Ctrl+Alt+KeyK").is_ok());
        assert!(parse_user_shortcut("Alt+Space").is_ok());
        assert!(parse_user_shortcut("Super+Digit1").is_ok());
        assert!(parse_user_shortcut("KeyK").is_err(), "单键会拦截日常输入");
        assert!(
            parse_user_shortcut("Shift+KeyK").is_err(),
            "只加 Shift 会拦截大写输入"
        );
        assert!(parse_user_shortcut("   ").is_err());
        assert!(parse_user_shortcut("Ctrl+NotAKey").is_err());
        assert_eq!(parse_user_shortcut("  Ctrl+KeyK ").unwrap().0, "Ctrl+KeyK");
    }

    #[test]
    fn launch_args_route_show_and_background() {
        assert_eq!(parse_launch_args(Vec::<String>::new()), LaunchMode::Show);
        assert_eq!(parse_launch_args(["--background"]), LaunchMode::Background);
        assert_eq!(
            parse_launch_args(["--background", "--show"]),
            LaunchMode::Show
        );
        assert_eq!(
            parse_launch_args(["D:\\a b.txt", "--collect", "--background"]),
            LaunchMode::Background,
            "未知参数只当数据忽略"
        );
        // --collect 之后都是路径：其后的 --show 不算开关；之前显式 --show 才显示主窗
        assert_eq!(
            parse_launch_args(["--collect", "--show"]),
            LaunchMode::Background
        );
        assert_eq!(
            parse_launch_args(["--show", "--collect", "D:\\a.txt"]),
            LaunchMode::Show
        );
    }

    #[test]
    fn fullscreen_gate_ignores_until_three_quick_presses() {
        let mut gate = PressGate::default();
        let t0 = Instant::now();
        assert!(gate.allow(t0, false), "非全屏直接放行");
        assert!(!gate.allow(t0, true));
        assert!(!gate.allow(t0 + Duration::from_millis(500), true));
        assert!(
            gate.allow(t0 + Duration::from_millis(900), true),
            "2 秒内第 3 次强制"
        );
        assert!(!gate.allow(t0 + Duration::from_secs(5), true), "计数已清零");
        assert!(
            !gate.allow(t0 + Duration::from_secs(8), true),
            "超出窗口期不累计"
        );
        assert!(!gate.allow(t0 + Duration::from_millis(8500), true));
        assert!(gate.allow(t0 + Duration::from_millis(9000), true));
    }

    #[test]
    fn covers_monitor_detects_fullscreen_geometry() {
        assert!(covers_monitor((0, 0, 1920, 1080), (0, 0, 1920, 1080)));
        assert!(
            covers_monitor((-8, -8, 1928, 1088), (0, 0, 1920, 1080)),
            "无边框最大化溢出也算"
        );
        assert!(
            !covers_monitor((0, 0, 1920, 1040), (0, 0, 1920, 1080)),
            "留出任务栏不算全屏"
        );
    }

    #[test]
    fn display_accelerator_is_readable() {
        assert_eq!(display_accelerator("Ctrl+Alt+KeyK"), "Ctrl+Alt+K");
        assert_eq!(display_accelerator_for("Super+Digit1", false), "Win+1");
        assert_eq!(display_accelerator_for("Super+Digit1", true), "⌘+1");
        assert_eq!(
            display_accelerator("Super+Digit1"),
            if cfg!(target_os = "macos") { "⌘+1" } else { "Win+1" }
        );
        assert_eq!(display_accelerator("Ctrl+Shift+F9"), "Ctrl+Shift+F9");
    }

    fn settings_with(accelerator: Option<&str>) -> DesktopSettings {
        settings_with_quick(accelerator, None)
    }

    fn settings_with_quick(accelerator: Option<&str>, quick: Option<&str>) -> DesktopSettings {
        DesktopSettings {
            hotkeys: [
                (HotkeyAction::ToggleMain, accelerator),
                (HotkeyAction::OpenQuick, quick),
            ]
            .into_iter()
            .map(|(action, acc)| HotkeyInfo {
                action,
                label: action.label(),
                accelerator: acc.map(str::to_string),
                error: None,
            })
            .collect(),
            close_action: CloseAction::Tray,
            minimize_to_tray: false,
            autostart: false,
            autostart_supported: true,
            ignore_fullscreen: true,
            launch_mode: LaunchMode::Show,
            tray_active: true,
            quick: crate::quick::QuickOptions::default(),
            pin: crate::pin::PinSettings::default(),
        }
    }

    #[test]
    fn tray_menu_is_generated_from_settings() {
        let plain = tray_menu_model(&settings_with(None));
        assert_eq!(
            plain,
            vec![
                TrayEntry::Item {
                    id: MENU_SHOW,
                    label: "显示 TagLauncher".into()
                },
                TrayEntry::Separator,
                TrayEntry::Item {
                    id: MENU_QUIT,
                    label: "退出".into()
                },
            ]
        );
        let with_key = tray_menu_model(&settings_with(Some("Ctrl+Alt+KeyK")));
        assert_eq!(
            with_key[0],
            TrayEntry::Item {
                id: MENU_SHOW,
                label: "显示 TagLauncher（Ctrl+Alt+K）".into()
            }
        );
    }

    #[test]
    fn tray_menu_lists_quick_search_only_when_bound() {
        let model = tray_menu_model(&settings_with_quick(None, Some("Alt+Space")));
        assert_eq!(
            model,
            vec![
                TrayEntry::Item {
                    id: MENU_SHOW,
                    label: "显示 TagLauncher".into()
                },
                TrayEntry::Item {
                    id: MENU_QUICK,
                    label: "快速搜索（Alt+Space）".into()
                },
                TrayEntry::Separator,
                TrayEntry::Item {
                    id: MENU_QUIT,
                    label: "退出".into()
                },
            ]
        );
        assert!(!tray_menu_model(&settings_with(None))
            .iter()
            .any(|e| matches!(e, TrayEntry::Item { id, .. } if *id == MENU_QUICK)));
    }

    #[test]
    fn tray_menu_has_pin_toggle_only_when_source_chosen() {
        let has_pin = |s: &DesktopSettings| {
            tray_menu_model(s).into_iter().find_map(|e| match e {
                TrayEntry::Item { id, label } if id == MENU_PIN => Some(label),
                _ => None,
            })
        };
        let mut s = settings_with(None);
        assert_eq!(has_pin(&s), None, "未选来源不出现");
        s.pin.source = Some(crate::pin::PinSource::Cabinet(3));
        assert_eq!(has_pin(&s).as_deref(), Some("显示钉住视图"));
        s.pin.enabled = true;
        assert_eq!(has_pin(&s).as_deref(), Some("隐藏钉住视图"));
        // 位置在「退出」之前
        let model = tray_menu_model(&s);
        assert_eq!(model.last(), Some(&TrayEntry::Item { id: MENU_QUIT, label: "退出".into() }));
    }

    #[test]
    fn quick_action_is_listed_after_toggle_main_and_unbound_by_default() {
        assert_eq!(
            HotkeyAction::ALL,
            [
                HotkeyAction::ToggleMain,
                HotkeyAction::OpenQuick,
                HotkeyAction::CollectSelection
            ]
        );
        assert_eq!(HotkeyAction::OpenQuick.label(), "打开快速搜索窗");
    }

    #[test]
    fn collect_selection_action_has_its_own_setting_key() {
        assert_eq!(
            HotkeyAction::parse("collect_selection").unwrap(),
            HotkeyAction::CollectSelection
        );
        assert_eq!(
            HotkeyAction::CollectSelection.setting_key(),
            "hotkey.collect_selection"
        );
        assert_eq!(
            HotkeyAction::CollectSelection.label(),
            if cfg!(target_os = "macos") {
                "收纳访达选中项"
            } else {
                "收纳资源管理器选中项"
            }
        );
        // 托盘菜单只列显示主窗与快速搜索：绑定收纳热键不增加托盘项
        let mut settings = settings_with(Some("Ctrl+Alt+KeyK"));
        settings.hotkeys.push(HotkeyInfo {
            action: HotkeyAction::CollectSelection,
            label: HotkeyAction::CollectSelection.label(),
            accelerator: Some("Ctrl+Alt+KeyC".into()),
            error: None,
        });
        assert_eq!(tray_menu_model(&settings).len(), 3);
    }

    #[test]
    fn register_failure_rolls_back_previous_hotkey() {
        let previous = Some(("Ctrl+Alt+KeyA".to_string(), 11));
        let calls = std::sync::Mutex::new(Vec::<String>::new());
        let result = swap_hotkey_registration(
            &previous,
            Some("Ctrl+Alt+KeyB"),
            |text| {
                calls.lock().unwrap().push(format!("register:{text}"));
                if text.contains("KeyB") {
                    Err("已被占用".to_string())
                } else {
                    Ok(11)
                }
            },
            |text| {
                calls.lock().unwrap().push(format!("unregister:{text}"));
            },
            |_| Ok(()),
        );
        let (err, restored) = result.expect_err("new register should fail");
        assert!(err.contains("已被占用"), "{err}");
        assert!(err.contains("已保留原快捷键「Ctrl+Alt+KeyA」"), "{err}");
        assert_eq!(restored, Some(("Ctrl+Alt+KeyA".to_string(), 11)));
        assert_eq!(
            *calls.lock().unwrap(),
            vec![
                "unregister:Ctrl+Alt+KeyA".to_string(),
                "register:Ctrl+Alt+KeyB".to_string(),
                "register:Ctrl+Alt+KeyA".to_string(),
            ]
        );
    }

    #[test]
    fn save_failure_unregisters_new_and_rolls_back_previous() {
        let previous = Some(("Ctrl+Alt+KeyA".to_string(), 11));
        let calls = std::sync::Mutex::new(Vec::<String>::new());
        let result = swap_hotkey_registration(
            &previous,
            Some("Ctrl+Alt+KeyB"),
            |text| {
                calls.lock().unwrap().push(format!("register:{text}"));
                Ok(if text.contains("KeyB") { 22 } else { 11 })
            },
            |text| {
                calls.lock().unwrap().push(format!("unregister:{text}"));
            },
            |_| Err("disk full".to_string()),
        );
        let (err, restored) = result.expect_err("save should fail");
        assert!(err.contains("保存快捷键失败"), "{err}");
        assert!(err.contains("disk full"), "{err}");
        assert_eq!(restored, Some(("Ctrl+Alt+KeyA".to_string(), 11)));
        assert_eq!(
            *calls.lock().unwrap(),
            vec![
                "unregister:Ctrl+Alt+KeyA".to_string(),
                "register:Ctrl+Alt+KeyB".to_string(),
                "unregister:Ctrl+Alt+KeyB".to_string(),
                "register:Ctrl+Alt+KeyA".to_string(),
            ]
        );
    }

    #[test]
    fn hotkey_swap_does_not_hold_inner_during_register() {
        use std::sync::{Arc, Barrier, Mutex};
        use std::time::Duration;

        let inner = Arc::new(Mutex::new(0u32));
        let start = Arc::new(Barrier::new(2));
        let finish = Arc::new(Barrier::new(2));
        let (done_tx, done_rx) = std::sync::mpsc::channel();

        let inner_reg = inner.clone();
        let start_reg = start.clone();
        let finish_reg = finish.clone();
        let done_tx_reg = done_tx.clone();
        let updater = std::thread::spawn(move || {
            // 模拟 set_hotkey：先短持 inner 读表，再在锁外 register。
            {
                let mut g = inner_reg.lock().unwrap();
                *g = 1;
            }
            let result = swap_hotkey_registration(
                &None,
                Some("Ctrl+Alt+KeyK"),
                |_| {
                    start_reg.wait();
                    finish_reg.wait();
                    Ok(7u32)
                },
                |_| {},
                |_| Ok(()),
            );
            {
                let mut g = inner_reg.lock().unwrap();
                *g = 2;
            }
            let _ = done_tx_reg.send(result.map(|e| e.map(|(_, id)| id)));
        });

        let inner_cb = inner.clone();
        let callback = std::thread::spawn(move || {
            start.wait();
            // 模拟热键回调：此时 updater 应已释放 inner，正在 register 等待。
            let mut g = inner_cb.lock().unwrap();
            let seen = *g;
            *g = 3;
            drop(g);
            finish.wait();
            seen
        });

        let swap = done_rx
            .recv_timeout(Duration::from_secs(2))
            .expect("register 等待环：set_hotkey 未在超时内完成");
        assert_eq!(swap, Ok(Some(7)));
        let seen = callback
            .join()
            .expect("热键回调线程 panic");
        assert_eq!(seen, 1, "回调应在 register 期间读到已释放的 inner");
        updater.join().expect("更新线程 panic");
        assert_eq!(*inner.lock().unwrap(), 2);
    }

    #[test]
    fn autostart_formats_background_launch_for_windows_and_macos() {
        assert_eq!(
            autostart::windows_command_line(r"C:\Program Files\TagLauncher\tag-launcher.exe"),
            r#""C:\Program Files\TagLauncher\tag-launcher.exe" --background"#
        );
        let plist = autostart::macos_plist_content("/Applications/Tag & Launcher.app/Contents/MacOS/tag-launcher");
        assert!(plist.contains("<string>/Applications/Tag &amp; Launcher.app/Contents/MacOS/tag-launcher</string>"));
        assert!(plist.contains("<string>--background</string>"));
        assert!(plist.contains("<key>RunAtLoad</key>"));
        assert!(!autostart::startup_approved_disabled(&[]));
        assert!(!autostart::startup_approved_disabled(&[0x02, 0, 0, 0]));
        assert!(autostart::startup_approved_disabled(&[0x03, 0, 0, 0]));
    }
}

/// 见 lib.rs `run()`：第二个实例把前台权让出，首个实例弹快速窗 / 唤主窗时能拿到前台。
pub fn allow_foreground_handoff() {
    #[cfg(windows)]
    // SAFETY: 无参数指针；ASFW_ANY 允许任意进程下一次 SetForegroundWindow，失败只是没有前台权。
    unsafe {
        windows_sys::Win32::UI::WindowsAndMessaging::AllowSetForegroundWindow(
            windows_sys::Win32::UI::WindowsAndMessaging::ASFW_ANY,
        );
    }
}
