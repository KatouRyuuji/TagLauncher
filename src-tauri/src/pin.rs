//! 钉住视图 / 边缘抽屉（设计见 PROJECT_MANUAL「钉住视图」）。
//!
//! - 复用快速窗 WebView：钉住视图是 `quick` 窗口的另一个表面（surface）。唤出快速搜索时切到
//!   search；搜索收起时若钉住视图开启则还原为 pin，否则照旧隐藏。开启钉住视图不新增 WebView2。
//! - 边缘抽屉：收起 = 隐藏 quick WebView，显示贴边的原生「探头」卡片（休息 68×148 逻辑像素，
//!   悬停加宽到 168，顶与展开抽屉对齐）。系统 TrackMouseEvent(TME_HOVER, 120ms) 判定停留后
//!   才 `pin_expand`（划过不弹）；离开 / 失焦后 `pin_collapse`。
//! - 前台全屏：抽屉模式下用 `SetWinEventHook(EVENT_SYSTEM_FOREGROUND)`（前台切换事件，
//!   非输入钩子）在前台变化时判断；前台全屏且与抽屉同一显示器 → 隐藏把手。展开前再判一次。
//! - 位置记忆：抽屉 = 显示器名 + 边 + 上下比例（拖动展开的抽屉，松手 = 本进程 EVENT_SYSTEM_MOVESIZEEND
//!   时吸附到最近显示器的左 / 右边）；浮动窗 = 物理左上角 + 逻辑宽高（移动 / 改尺寸静默后保存）。

use serde::{Deserialize, Serialize};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::Mutex;
use std::time::{Duration, Instant};
use tauri::{AppHandle, Emitter, Manager, WebviewWindow};

use crate::services::settings_service;
use crate::Database;

pub const PIN_SURFACE_EVENT: &str = "pin-surface";
/// 面板最多列出的对象数（其余提示去主窗查看）
pub const PIN_ITEMS_LIMIT: usize = 500;
/// 抽屉面板逻辑宽度、探头休息宽度 / 高度（物理像素 = 此值 × DPI 缩放）。
/// 有意设计变更：由 8px 细条改为 68×148 的探头卡片（悬停加宽 168 由 pin_strip 内部处理）。
pub const DRAWER_WIDTH: f64 = 320.0;
pub const HANDLE_WIDTH: f64 = 68.0;
pub const HANDLE_HEIGHT: f64 = 148.0;
#[allow(dead_code)]
pub const HANDLE_HOVER_WIDTH: f64 = 168.0;
/// 抽屉面板高度：工作区的 70%，不超过 640 逻辑像素
const DRAWER_HEIGHT_FRACTION: f64 = 0.7;
const DRAWER_MAX_HEIGHT: f64 = 640.0;
/// 浮动窗默认逻辑尺寸
const FLOAT_DEFAULT: (f64, f64) = (340.0, 480.0);
const FLOAT_MIN: (f64, f64) = (240.0, 200.0);
/// 滑出 / 收回动画总时长仍为 240ms（DESIGN §2 的时长；默认 CSS `--transition-normal` 后来改成了 160ms，窗口动画不跟令牌再缩一次）。
/// 按时间插值、约 16ms 一帧改宽度，避免只有 6 个 40ms 台阶时玻璃窗一看就一顿一顿。
const ANIM_DURATION: Duration = Duration::from_millis(240);
const ANIM_FRAME: Duration = Duration::from_millis(16);
/// 拖动结束判定：最后一次 Moved 之后静默这么久
const DRAG_SETTLE: Duration = Duration::from_millis(350);
/// 光标离开展开的抽屉多久收回（与前端 PIN_LEAVE_COLLAPSE_MS 一致）
const LEAVE_COLLAPSE: Duration = Duration::from_millis(400);
/// 顶栏原生拖动命中高度（逻辑像素）。与 `.pin-chrome` 的 `min-height: 32px` 对齐；
/// E2E D-PIN-03 / D-PIN-04 点 `t+16`（已在此范围内）。
#[cfg_attr(not(windows), allow(dead_code))]
pub const PIN_CAPTION_LOGIC: i32 = 32;

/// 客户区 Y 是否落在钉住顶栏拖动区（物理像素，按 DPI 缩放）。
#[cfg_attr(not(windows), allow(dead_code))]
pub fn caption_hit(client_y: i32, scale: f64) -> bool {
    client_y >= 0 && client_y < (PIN_CAPTION_LOGIC as f64 * scale).round() as i32
}

const ENABLED_KEY: &str = "pin.enabled";
const SOURCE_KEY: &str = "pin.source";
const MODE_KEY: &str = "pin.mode";
const EDGE_KEY: &str = "pin.edge";
const TOPMOST_KEY: &str = "pin.topmost";
const DRAWER_MONITOR_KEY: &str = "pin.drawer_monitor";
const DRAWER_OFFSET_KEY: &str = "pin.drawer_offset";
const FLOAT_RECT_KEY: &str = "pin.float_rect";

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", content = "id", rename_all = "lowercase")]
pub enum PinSource {
    Tag(i64),
    Cabinet(i64),
}

impl PinSource {
    fn to_setting(self) -> String {
        match self {
            PinSource::Tag(id) => format!("tag:{id}"),
            PinSource::Cabinet(id) => format!("cabinet:{id}"),
        }
    }
    fn from_setting(s: &str) -> Option<Self> {
        let (kind, id) = s.split_once(':')?;
        let id = id.trim().parse().ok()?;
        match kind {
            "tag" => Some(PinSource::Tag(id)),
            "cabinet" => Some(PinSource::Cabinet(id)),
            _ => None,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "lowercase")]
pub enum PinMode {
    #[default]
    Float,
    Drawer,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "lowercase")]
pub enum PinEdge {
    Left,
    #[default]
    Right,
}

/// 用户可改的设置（设置页 / 托盘）
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PinSettings {
    pub enabled: bool,
    pub source: Option<PinSource>,
    pub mode: PinMode,
    pub edge: PinEdge,
    pub topmost: bool,
}

impl Default for PinSettings {
    fn default() -> Self {
        Self {
            enabled: false,
            source: None,
            mode: PinMode::Float,
            edge: PinEdge::Right,
            topmost: true,
        }
    }
}

impl PinSettings {
    pub fn from_settings(get: impl Fn(&str) -> Option<String>) -> Self {
        Self {
            enabled: get(ENABLED_KEY).as_deref() == Some("1"),
            source: get(SOURCE_KEY).as_deref().and_then(PinSource::from_setting),
            mode: if get(MODE_KEY).as_deref() == Some("drawer") {
                PinMode::Drawer
            } else {
                PinMode::Float
            },
            edge: if get(EDGE_KEY).as_deref() == Some("left") {
                PinEdge::Left
            } else {
                PinEdge::Right
            },
            topmost: get(TOPMOST_KEY).as_deref() != Some("0"),
        }
    }

    pub fn to_settings(self) -> Vec<(&'static str, String)> {
        let flag = |b: bool| if b { "1" } else { "0" }.to_string();
        vec![
            (ENABLED_KEY, flag(self.enabled)),
            (
                SOURCE_KEY,
                self.source.map(PinSource::to_setting).unwrap_or_default(),
            ),
            (
                MODE_KEY,
                match self.mode {
                    PinMode::Float => "float",
                    PinMode::Drawer => "drawer",
                }
                .into(),
            ),
            (
                EDGE_KEY,
                match self.edge {
                    PinEdge::Left => "left",
                    PinEdge::Right => "right",
                }
                .into(),
            ),
            (TOPMOST_KEY, flag(self.topmost)),
        ]
    }

    /// 开启且有来源才真正显示
    pub fn active(&self) -> bool {
        self.enabled && self.source.is_some()
    }
}

/// 记忆的位置（随拖动自动更新，不在设置页编辑）
#[derive(Debug, Clone, PartialEq, Default)]
pub struct PinPlace {
    pub drawer_monitor: Option<String>,
    /// 抽屉在工作区里的上下位置：0 = 顶、1 = 底
    pub drawer_offset: f64,
    /// 浮动窗：物理左上角 + 逻辑宽高
    pub float_rect: Option<(i32, i32, f64, f64)>,
}

impl PinPlace {
    fn from_settings(get: impl Fn(&str) -> Option<String>) -> Self {
        let float_rect = get(FLOAT_RECT_KEY).and_then(|s| {
            let p: Vec<&str> = s.split(',').collect();
            if p.len() != 4 {
                return None;
            }
            Some((
                p[0].trim().parse().ok()?,
                p[1].trim().parse().ok()?,
                p[2].trim().parse().ok()?,
                p[3].trim().parse().ok()?,
            ))
        });
        Self {
            drawer_monitor: get(DRAWER_MONITOR_KEY).filter(|s| !s.is_empty()),
            drawer_offset: get(DRAWER_OFFSET_KEY)
                .and_then(|s| s.parse::<f64>().ok())
                .filter(|v| v.is_finite())
                .map(|v| v.clamp(0.0, 1.0))
                .unwrap_or(0.5),
            float_rect,
        }
    }

    fn to_settings(&self) -> Vec<(&'static str, String)> {
        vec![
            (
                DRAWER_MONITOR_KEY,
                self.drawer_monitor.clone().unwrap_or_default(),
            ),
            (DRAWER_OFFSET_KEY, format!("{:.4}", self.drawer_offset)),
            (
                FLOAT_RECT_KEY,
                self.float_rect
                    .map(|(x, y, w, h)| format!("{x},{y},{w:.0},{h:.0}"))
                    .unwrap_or_default(),
            ),
        ]
    }
}

// ───────────────────────────── 纯几何（单测） ─────────────────────────────

/// 物理像素矩形 (x, y, w, h)
pub type Rect = (i32, i32, u32, u32);

/// 抽屉在工作区里的矩形。`width` 为当前宽度（把手宽 … 面板宽），贴 `edge` 锚定。
pub fn drawer_rect(work: Rect, edge: PinEdge, offset: f64, width: u32, height: u32) -> Rect {
    let (wx, wy, ww, wh) = work;
    let width = width.min(ww);
    let height = height.min(wh);
    let free = wh.saturating_sub(height) as f64;
    let y = wy + (free * offset.clamp(0.0, 1.0)).round() as i32;
    let x = match edge {
        PinEdge::Left => wx,
        PinEdge::Right => wx + (ww - width) as i32,
    };
    (x, y, width, height)
}

/// 抽屉面板的物理尺寸（按显示器缩放）
pub fn drawer_size(work: Rect, scale: f64) -> (u32, u32) {
    let w = (DRAWER_WIDTH * scale).round() as u32;
    let max_h = (DRAWER_MAX_HEIGHT * scale).round() as u32;
    let h = ((work.3 as f64 * DRAWER_HEIGHT_FRACTION).round() as u32).min(max_h);
    (w, h.max(1))
}

pub fn handle_width(scale: f64) -> u32 {
    ((HANDLE_WIDTH * scale).round() as u32).max(24)
}

/// 探头休息高度（物理像素）
pub fn handle_height(scale: f64) -> u32 {
    ((HANDLE_HEIGHT * scale).round() as u32).max(64)
}

/// 探头悬停宽度（物理像素）；由 pin_strip 在鼠标进入时使用，不影响 drawer_geometry。
#[allow(dead_code)]
pub fn handle_hover_width(scale: f64) -> u32 {
    ((HANDLE_HOVER_WIDTH * scale).round() as u32).max(handle_width(scale))
}

/// 探头休息矩形：宽度 / 高度用探头尺寸，但 Y 按展开抽屉的高度计算，保证顶与抽屉对齐（D-PIN-03）。
pub fn peek_rect(work: Rect, edge: PinEdge, offset: f64, scale: f64) -> Rect {
    let (_, ph) = drawer_size(work, scale);
    let hw = handle_width(scale);
    let hh = handle_height(scale).min(ph);
    let full = drawer_rect(work, edge, offset, hw, ph);
    (full.0, full.1, hw, hh)
}

/// 动画进度 `t`（0..=1）对应的宽度（ease-out）
pub fn anim_at(from: u32, to: u32, t: f64) -> u32 {
    let t = t.clamp(0.0, 1.0);
    let eased = 1.0 - (1.0 - t) * (1.0 - t);
    (from as f64 + (to as f64 - from as f64) * eased).round() as u32
}

/// 动画第 `step`（1..=steps）步的宽度（ease-out）
#[allow(dead_code)]
pub fn anim_width(from: u32, to: u32, step: u32, steps: u32) -> u32 {
    anim_at(from, to, step as f64 / steps.max(1) as f64)
}

/// 拖动松手后吸附：窗口中心落在哪块显示器（都不在则最近的一块）、靠左还是靠右、上下比例。
/// `monitors` 为各显示器工作区；返回 (显示器下标, 边, 比例)。
pub fn snap(window: Rect, monitors: &[Rect]) -> Option<(usize, PinEdge, f64)> {
    if monitors.is_empty() {
        return None;
    }
    let cx = window.0 + window.2 as i32 / 2;
    let cy = window.1 + window.3 as i32 / 2;
    let dist = |m: &Rect| -> i64 {
        let dx = if cx < m.0 {
            (m.0 - cx) as i64
        } else if cx >= m.0 + m.2 as i32 {
            (cx - (m.0 + m.2 as i32) + 1) as i64
        } else {
            0
        };
        let dy = if cy < m.1 {
            (m.1 - cy) as i64
        } else if cy >= m.1 + m.3 as i32 {
            (cy - (m.1 + m.3 as i32) + 1) as i64
        } else {
            0
        };
        dx * dx + dy * dy
    };
    let (index, m) = monitors.iter().enumerate().min_by_key(|(_, m)| dist(m))?;
    let edge = if cx < m.0 + m.2 as i32 / 2 {
        PinEdge::Left
    } else {
        PinEdge::Right
    };
    let free = m.3.saturating_sub(window.3) as f64;
    let offset = if free <= 0.0 {
        0.5
    } else {
        ((window.1 - m.1) as f64 / free).clamp(0.0, 1.0)
    };
    Some((index, edge, offset))
}

/// 浮动窗记忆的左上角是否还在某块显示器的工作区里（显示器拔掉 / 分辨率变了则不在）
pub fn point_on_any(x: i32, y: i32, monitors: &[Rect]) -> bool {
    monitors
        .iter()
        .any(|m| x >= m.0 && y >= m.1 && x < m.0 + m.2 as i32 && y < m.1 + m.3 as i32)
}

/// 浮动窗默认位置：工作区右侧、竖直居中，留 24 逻辑像素边距
pub fn float_default(work: Rect, w: u32, h: u32, scale: f64) -> (i32, i32) {
    let margin = (24.0 * scale).round() as i32;
    let x = work.0 + work.2 as i32 - w as i32 - margin;
    let y = work.1 + (work.3.saturating_sub(h) / 2) as i32;
    (x.max(work.0), y.max(work.1))
}

// ───────────────────────────── 运行期状态 ─────────────────────────────

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Surface {
    Search,
    Pin,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub enum DrawerState {
    Collapsed,
    Expanded,
    /// 前台全屏：把手隐藏
    HiddenFullscreen,
}

struct Runtime {
    settings: PinSettings,
    place: PinPlace,
    surface: Surface,
    drawer: DrawerState,
    /// 我们自己挪窗口后的一小段时间里忽略 Moved（不当成用户拖动）
    ignore_moves_until: Option<Instant>,
    /// 系统拖动循环进行中（EVENT_SYSTEM_MOVESIZESTART..END）：期间不收回抽屉
    dragging: bool,
}

static RUNTIME: Mutex<Runtime> = Mutex::new(Runtime {
    settings: PinSettings {
        enabled: false,
        source: None,
        mode: PinMode::Float,
        edge: PinEdge::Right,
        topmost: true,
    },
    place: PinPlace {
        drawer_monitor: None,
        drawer_offset: 0.5,
        float_rect: None,
    },
    surface: Surface::Search,
    drawer: DrawerState::Collapsed,
    ignore_moves_until: None,
    dragging: false,
});
/// 动画 / 拖动结束计时的代数：新的操作让旧的作废
static ANIM_GEN: AtomicU64 = AtomicU64::new(0);
static MOVE_GEN: AtomicU64 = AtomicU64::new(0);
static LEAVE_GEN: AtomicU64 = AtomicU64::new(0);
/// 钉住表面时顶栏走原生 HTCAPTION（热路径只读此原子，不锁 Runtime）。
static CAPTION_DRAG: AtomicBool = AtomicBool::new(false);
/// 钉住视图是否修改过 quick 窗口属性（resizable / always_on_top / shadow），切回搜索或关闭钉住时按需还原。
static PIN_ATTRS_DIRTY: AtomicBool = AtomicBool::new(false);
// Bounded native-input evidence. Synthetic WM_NCHITTEST diagnostics do not count.
static CAPTION_INPUT_EVENTS: [std::sync::atomic::AtomicU32; 5] =
    [const { std::sync::atomic::AtomicU32::new(0) }; 5];
/// 诊断计数（pin_diag.dragEvents）：[拖动开始, 拖动结束, 抽屉 Moved, 抽屉吸附, 失焦收回, 轮询收回, 前端离开收回]
/// 0/1 来自 EVENT_SYSTEM_MOVESIZESTART/END（MOVE_HOOK），与窗口 WM_ENTER/EXITSIZEMOVE 分开计数。
static DRAG_EVENTS: [std::sync::atomic::AtomicU32; 7] = [
    std::sync::atomic::AtomicU32::new(0),
    std::sync::atomic::AtomicU32::new(0),
    std::sync::atomic::AtomicU32::new(0),
    std::sync::atomic::AtomicU32::new(0),
    std::sync::atomic::AtomicU32::new(0),
    std::sync::atomic::AtomicU32::new(0),
    std::sync::atomic::AtomicU32::new(0),
];
/// 诊断计数（pin_diag.sizeMoveEvents）：[WM_ENTERSIZEMOVE, WM_EXITSIZEMOVE]（窗口过程，非 winevent）
static SIZE_MOVE_EVENTS: [std::sync::atomic::AtomicU32; 2] = [
    std::sync::atomic::AtomicU32::new(0),
    std::sync::atomic::AtomicU32::new(0),
];

fn count(i: usize) {
    DRAG_EVENTS[i].fetch_add(1, Ordering::Relaxed);
}

fn set_caption_drag(on: bool) {
    CAPTION_DRAG.store(on, Ordering::SeqCst);
}

fn reset_search_window_attrs(window: &WebviewWindow) {
    if PIN_ATTRS_DIRTY.swap(false, Ordering::SeqCst) {
        let _ = window.set_resizable(false);
        let _ = window.set_always_on_top(true);
        let _ = window.set_shadow(true);
    }
}

/// 给 quick 窗口装顶栏原生拖动（幂等）。创建窗口与切到钉住表面时调用。
pub fn install_caption_drag(window: &WebviewWindow) {
    #[cfg(windows)]
    caption::install(window);
    #[cfg(not(windows))]
    let _ = window;
}

fn rt() -> std::sync::MutexGuard<'static, Runtime> {
    RUNTIME.lock().unwrap_or_else(|e| e.into_inner())
}

pub fn settings() -> PinSettings {
    rt().settings
}

pub fn active() -> bool {
    rt().settings.active()
}

pub fn surface() -> Surface {
    rt().surface
}

/// quick 窗口当前是不是钉住视图（而不是搜索）
pub fn is_pin_surface() -> bool {
    rt().surface == Surface::Pin
}

/// data_sync 是否把 quick 窗口算作「可见」：收起的把手 / 全屏隐藏不算（不因常驻把手提高检测频率）
pub fn counts_as_visible() -> bool {
    let r = rt();
    !(r.surface == Surface::Pin
        && r.settings.mode == PinMode::Drawer
        && r.drawer != DrawerState::Expanded)
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PinView {
    pub surface: Surface,
    pub settings: PinSettings,
    pub drawer: DrawerState,
}

fn view() -> PinView {
    let r = rt();
    PinView {
        surface: r.surface,
        settings: r.settings,
        drawer: r.drawer,
    }
}

fn emit_view(window: &WebviewWindow) {
    let _ = window.emit(PIN_SURFACE_EVENT, view());
}

/// 启动：读设置；开启时延迟创建 quick 窗口并显示钉住视图。
pub fn init(app: &AppHandle) {
    {
        let db = app.state::<Database>();
        let conn = db.get_conn();
        let get = |k: &str| settings_service::get_setting(&conn, k);
        let mut r = rt();
        r.settings = PinSettings::from_settings(get);
        r.place = PinPlace::from_settings(|k| settings_service::get_setting(&conn, k));
    }
    if active() {
        let app = app.clone();
        let _ = std::thread::Builder::new()
            .name("tl-pin-init".into())
            .spawn(move || {
                if !crate::lifecycle::sleep_or_shutdown(Duration::from_millis(1500)) {
                    return;
                }
                if let Err(e) = restore(&app) {
                    log::warn!("[pin] {e}");
                }
            });
    }
}

fn save_place(app: &AppHandle) {
    let place = rt().place.clone();
    let db = app.state::<Database>();
    let conn = db.get_conn();
    for (k, v) in place.to_settings() {
        if let Err(e) = settings_service::set_setting(&conn, k, &v) {
            log::warn!("[pin] 保存位置失败：{e}");
        }
    }
}

fn monitors(app: &AppHandle) -> Vec<tauri::Monitor> {
    app.available_monitors().unwrap_or_default()
}

fn work_of(m: &tauri::Monitor) -> Rect {
    let a = m.work_area();
    (a.position.x, a.position.y, a.size.width, a.size.height)
}

/// 抽屉所在显示器：记住的名字 → 主显示器 → 第一块
fn drawer_monitor(app: &AppHandle) -> Option<tauri::Monitor> {
    let wanted = rt().place.drawer_monitor.clone();
    let all = monitors(app);
    if let Some(name) = wanted {
        if let Some(m) = all.iter().find(|m| m.name() == Some(&name)) {
            return Some(m.clone());
        }
    }
    app.primary_monitor()
        .ok()
        .flatten()
        .or_else(|| all.into_iter().next())
}

fn ignore_own_moves() {
    rt().ignore_moves_until = Some(Instant::now() + Duration::from_millis(400));
}

/// 不激活地设置窗口边界（Windows 上一次 SetWindowPos，避免先挪后改尺寸的闪烁）
fn set_bounds(window: &WebviewWindow, r: Rect) {
    ignore_own_moves();
    #[cfg(windows)]
    {
        use windows_sys::Win32::UI::WindowsAndMessaging::{
            SetWindowPos, SWP_NOACTIVATE, SWP_NOZORDER,
        };
        if let Ok(h) = window.hwnd() {
            // SAFETY：hwnd 来自本进程窗口；SetWindowPos 只改几何
            unsafe {
                SetWindowPos(
                    h.0 as _,
                    std::ptr::null_mut(),
                    r.0,
                    r.1,
                    r.2 as i32,
                    r.3 as i32,
                    SWP_NOACTIVATE | SWP_NOZORDER,
                );
            }
            return;
        }
    }
    let _ = window.set_size(tauri::PhysicalSize::new(r.2, r.3));
    let _ = window.set_position(tauri::PhysicalPosition::new(r.0, r.1));
}

/// 隐藏：只用原生 SW_HIDE，与 [`show_no_activate`] 成对。
/// 不经 tauri hide：钉住表面的显示是原生的，tao 的可见标志与真实状态不一致，tauri hide/show 按标志差异
/// 决定做不做，会变成空操作；混用还会让 WebView 尺寸停在动画中间值。搜索表面的 show 见 quick::show（会补原生 SW_SHOW）。
fn hide_window(window: &WebviewWindow) {
    crate::quick::set_intended_visible(false);
    crate::quick::clear_glass_effect(window);
    #[cfg(windows)]
    {
        use windows_sys::Win32::UI::WindowsAndMessaging::{ShowWindow, SW_HIDE};
        if let Ok(h) = window.hwnd() {
            // SAFETY：hwnd 来自本进程窗口
            unsafe {
                ShowWindow(h.0 as _, SW_HIDE);
            }
        }
    }
    #[cfg(not(windows))]
    {
        let _ = window.hide();
    }
}

/// 显示但不抢前台
fn show_no_activate(window: &WebviewWindow) {
    if crate::lifecycle::is_shutting_down() {
        return;
    }
    crate::quick::set_intended_visible(true);
    #[cfg(windows)]
    {
        use windows_sys::Win32::UI::WindowsAndMessaging::{ShowWindow, SW_SHOWNOACTIVATE};
        if let Ok(h) = window.hwnd() {
            // SAFETY：hwnd 来自本进程窗口
            unsafe {
                ShowWindow(h.0 as _, SW_SHOWNOACTIVATE);
            }
            crate::quick::apply_glass_effect(window);
            return;
        }
    }
    let _ = window.show();
    crate::quick::apply_glass_effect(window);
}

fn place_float(app: &AppHandle, window: &WebviewWindow) {
    let all = monitors(app);
    let works: Vec<Rect> = all.iter().map(work_of).collect();
    let remembered = rt().place.float_rect;
    let (x, y, lw, lh) = match remembered {
        Some((x, y, w, h)) if point_on_any(x, y, &works) => (x, y, w, h),
        _ => {
            let m = app
                .primary_monitor()
                .ok()
                .flatten()
                .or_else(|| all.first().cloned());
            let Some(m) = m else {
                let _ = window.center();
                return;
            };
            let s = m.scale_factor();
            let (w, h) = (
                (FLOAT_DEFAULT.0 * s).round() as u32,
                (FLOAT_DEFAULT.1 * s).round() as u32,
            );
            let (x, y) = float_default(work_of(&m), w, h, s);
            (x, y, FLOAT_DEFAULT.0, FLOAT_DEFAULT.1)
        }
    };
    let scale = app
        .monitor_from_point(x as f64, y as f64)
        .ok()
        .flatten()
        .map(|m| m.scale_factor())
        .unwrap_or(1.0);
    let r = (
        x,
        y,
        (lw.max(FLOAT_MIN.0) * scale).round() as u32,
        (lh.max(FLOAT_MIN.1) * scale).round() as u32,
    );
    // 跨 DPI 移动时系统会按新 DPI 建议矩形改尺寸：设两次，第二次按目标显示器归位
    set_bounds(window, r);
    set_bounds(window, r);
}

fn drawer_geometry(app: &AppHandle, expanded: bool) -> Option<(Rect, u32, u32)> {
    let m = drawer_monitor(app)?;
    let scale = m.scale_factor();
    let work = work_of(&m);
    let (pw, ph) = drawer_size(work, scale);
    let hw = handle_width(scale);
    let (edge, offset) = {
        let r = rt();
        (r.settings.edge, r.place.drawer_offset)
    };
    if expanded {
        Some((drawer_rect(work, edge, offset, pw, ph), pw, hw))
    } else {
        // Y 按展开抽屉高度计算，探头顶与抽屉顶对齐
        Some((peek_rect(work, edge, offset, scale), pw, hw))
    }
}

/// 展开动画的起始宽度：从面板宽的 1/4 起滑（不让 WebView 经过极窄宽度）
fn anim_start(pw: u32, hw: u32) -> u32 {
    (pw / 4).max(hw)
}

/// 收起：quick 窗口隐藏，原生把手贴边显示（见 pin_strip）
fn show_handle(app: &AppHandle) {
    if crate::lifecycle::is_shutting_down() {
        return;
    }
    if let Some((rect, _, _)) = drawer_geometry(app, false) {
        #[cfg(windows)]
        {
            let edge = rt().settings.edge;
            refresh_peek(app);
            crate::pin_strip::show(app, rect, edge);
        }
        // 非 Windows（如 macOS）：直接复用 quick WebView 缩放到贴边探头尺寸（68×148 逻辑像素），
        // 由前端收起态探头卡片承接悬停展开，无需 Win32 分层窗口即可实现完整边缘抽屉体验。
        #[cfg(not(windows))]
        if let Some(window) = app.get_webview_window(crate::quick::QUICK_LABEL) {
            set_bounds(&window, rect);
            show_no_activate(&window);
        }
    }
}

/// 原生边缘探头专用轻量查询：只取标题、总数和前 3 条显示名（别名优先），不做 500 行宽表水合与标签查询。
#[cfg_attr(not(windows), allow(dead_code))]
fn load_peek_summary(
    conn: &rusqlite::Connection,
    source: Option<PinSource>,
) -> Result<(Option<String>, usize, Vec<String>), String> {
    use crate::services::{cabinet_service, tag_service};
    let Some(src) = source else {
        return Ok((None, 0, Vec::new()));
    };
    let pick_display = |name: String, alias: Option<String>| -> String {
        alias
            .as_deref()
            .map(str::trim)
            .filter(|a| !a.is_empty())
            .map(str::to_string)
            .unwrap_or(name)
    };
    match src {
        PinSource::Cabinet(id) => {
            let cabinets = cabinet_service::get_cabinets(conn)?;
            if !cabinets.iter().any(|c| c.id == id) {
                return Ok((None, 0, Vec::new()));
            }
            let title = cabinet_path(&cabinets, id);
            let (total, items) = cabinet_service::get_cabinet_items_limited(conn, id, true, 3)?;
            let names = items
                .into_iter()
                .map(|i| pick_display(i.item.name, i.item.alias))
                .collect();
            Ok((Some(title), total, names))
        }
        PinSource::Tag(id) => {
            let name: Option<String> = conn
                .query_row("SELECT name FROM tags WHERE id = ?1", [id], |r| r.get(0))
                .ok();
            let Some(name) = name else {
                return Ok((None, 0, Vec::new()));
            };
            let tags = tag_service::expand_with_descendants(conn, &[id])?;
            let placeholders = tags.iter().map(|_| "?").collect::<Vec<_>>().join(",");
            let params: Vec<&dyn rusqlite::ToSql> =
                tags.iter().map(|t| t as &dyn rusqlite::ToSql).collect();
            let sql = format!(
                "WITH matched(id) AS MATERIALIZED (
                     SELECT DISTINCT item_id FROM item_tags WHERE tag_id IN ({placeholders})
                 )
                 SELECT COUNT(*) OVER(), i.name, i.alias
                 FROM matched m
                 JOIN items i ON i.id = m.id
                 ORDER BY i.is_favorite DESC, i.last_used_at DESC NULLS LAST, i.name
                 LIMIT 3"
            );
            let mut stmt = conn.prepare(&sql).map_err(|e| e.to_string())?;
            let mut total = 0usize;
            let mut names = Vec::with_capacity(3);
            let rows = stmt
                .query_map(params.as_slice(), |r| {
                    Ok((
                        r.get::<_, i64>(0)?,
                        r.get::<_, String>(1)?,
                        r.get::<_, Option<String>>(2)?,
                    ))
                })
                .map_err(|e| e.to_string())?;
            for row in rows {
                let (cnt, item_name, alias) = row.map_err(|e| e.to_string())?;
                total = cnt.max(0) as usize;
                names.push(pick_display(item_name, alias));
            }
            Ok((Some(name), total, names))
        }
    }
}

/// 从当前钉住来源取标题、数量、前三项显示名（别名优先）和来源色，交给原生探头绘制。
/// 优先使用只读查询池，避免在数据同步线程或主窗写事务期间抢占 SQLite 写锁。
#[cfg_attr(not(windows), allow(dead_code))]
fn refresh_peek(app: &AppHandle) {
    let source = settings().source;
    let load_with = |conn: &rusqlite::Connection| match load_peek_summary(conn, source) {
        Ok((title_opt, total, names)) => {
            let title = title_opt.unwrap_or_else(|| "来源已删除".to_string());
            let stripe = source_color(conn, source)
                .and_then(|c| crate::pin_strip::parse_css_color(&c));
            (title, total, names, stripe)
        }
        Err(_) => ("钉住视图".to_string(), 0, Vec::new(), None),
    };
    let (title, count, names, stripe) = if let Some(db) = app.try_state::<Database>() {
        match db.query_conn() {
            Ok(ro) => load_with(ro.conn()),
            Err(_) => return,
        }
    } else {
        ("钉住视图".to_string(), 0, Vec::new(), None)
    };
    crate::pin_strip::set_peek(
        app,
        crate::pin_strip::PeekContent {
            title,
            count,
            names,
            stripe,
        },
    );
}

/// 数据变更后，若当前为收起态的原生边缘探头（Windows），同步刷新探头计数与预览名。
pub(crate) fn refresh_peek_if_collapsed(app: &AppHandle) {
    #[cfg(windows)]
    {
        let collapsed = {
            let r = rt();
            r.surface == Surface::Pin
                && r.settings.mode == PinMode::Drawer
                && r.drawer == DrawerState::Collapsed
        };
        if collapsed {
            refresh_peek(app);
        }
    }
    #[cfg(not(windows))]
    let _ = app;
}

#[cfg_attr(not(windows), allow(dead_code))]
fn source_color(conn: &rusqlite::Connection, source: Option<PinSource>) -> Option<String> {
    match source? {
        PinSource::Cabinet(id) => conn
            .query_row("SELECT color FROM cabinets WHERE id = ?1", [id], |r| r.get(0))
            .ok(),
        PinSource::Tag(id) => conn
            .query_row("SELECT color FROM tags WHERE id = ?1", [id], |r| r.get(0))
            .ok(),
    }
}

/// 切到钉住视图表面（搜索收起、设置变化、启动、托盘切换时调用）。未开启时隐藏窗口。
pub fn restore(app: &AppHandle) -> Result<(), String> {
    if crate::lifecycle::is_shutting_down() {
        return Ok(());
    }
    if !crate::quick::on_lifecycle_worker() {
        let handle = app.clone();
        if crate::quick::current_thread_is_ui() {
            crate::quick::defer_lifecycle(move || {
                if let Err(e) = restore(&handle) { log::warn!("[pin] {e}"); }
            });
            return Ok(());
        }
        return crate::quick::call_lifecycle(move || restore(&handle))?;
    }
    ANIM_GEN.fetch_add(1, Ordering::SeqCst);
    let settings = settings();
    if !settings.active() {
        set_caption_drag(false);
        rt().surface = Surface::Search;
        set_foreground_hook(app, false);
        crate::pin_strip::hide(app);
        if let Some(w) = app.get_webview_window(crate::quick::QUICK_LABEL) {
            reset_search_window_attrs(&w);
            hide_window(&w);
            emit_view(&w);
        }
        return Ok(());
    }
    let window = crate::quick::ensure_window(app)?;
    {
        let mut r = rt();
        r.surface = Surface::Pin;
        r.drawer = DrawerState::Collapsed;
    }
    set_caption_drag(true);
    install_caption_drag(&window);
    match settings.mode {
        PinMode::Float => {
            set_foreground_hook(app, false);
            crate::pin_strip::hide(app);
            PIN_ATTRS_DIRTY.store(true, Ordering::SeqCst);
            let _ = window.set_always_on_top(settings.topmost);
            let _ = window.set_resizable(true);
            let _ = window.set_shadow(true);
            place_float(app, &window);
            emit_view(&window);
            show_no_activate(&window);
        }
        PinMode::Drawer => {
            PIN_ATTRS_DIRTY.store(true, Ordering::SeqCst);
            let _ = window.set_always_on_top(true);
            let _ = window.set_resizable(false);
            // 无阴影：tao 给带阴影的无边框窗口在客户区四周留出系统边框宽的内缩（Win10 每边约 8px），
            // 抽屉的内容就会比窗口窄、且贴不到屏幕边（实测窗口 320 / 页面 304）
            let _ = window.set_shadow(false);
            // Windows 收起 = quick 窗口隐藏（只留 Win32 原生把手）；macOS 在 show_handle 中把 quick 置为贴边探头矩形显示
            #[cfg(windows)]
            hide_window(&window);
            emit_view(&window);
            set_foreground_hook(app, true);
            if crate::desktop::fullscreen_foreground_monitor()
                .is_some_and(|fs| Some(fs) == drawer_hmonitor(app))
            {
                rt().drawer = DrawerState::HiddenFullscreen;
                crate::pin_strip::hide(app);
                #[cfg(not(windows))]
                hide_window(&window);
                emit_view(&window);
            } else {
                show_handle(app);
            }
        }
    }
    Ok(())
}

/// 快速搜索唤出前调用：切回搜索表面（尺寸 / 位置由 quick 负责）
pub fn enter_search(window: &WebviewWindow) {
    ANIM_GEN.fetch_add(1, Ordering::SeqCst);
    let was_pin = {
        let mut r = rt();
        let was = r.surface == Surface::Pin;
        r.surface = Surface::Search;
        r.drawer = DrawerState::Collapsed;
        was
    };
    set_caption_drag(false);
    if was_pin {
        crate::pin_strip::hide(window.app_handle());
        reset_search_window_attrs(window);
        ignore_own_moves();
        emit_view(window);
    } else {
        reset_search_window_attrs(window);
    }
}

/// 抽屉所在显示器的 HMONITOR（按把手矩形中心点取；收起时 quick 窗口是隐藏的，不能按窗口取）
fn drawer_hmonitor(app: &AppHandle) -> Option<isize> {
    #[cfg(windows)]
    {
        use windows_sys::Win32::Foundation::POINT;
        use windows_sys::Win32::Graphics::Gdi::{MonitorFromPoint, MONITOR_DEFAULTTONEAREST};
        let (rect, _, _) = drawer_geometry(app, false)?;
        let pt = POINT {
            x: rect.0 + rect.2 as i32 / 2,
            y: rect.1 + rect.3 as i32 / 2,
        };
        // SAFETY：只读查询
        Some(unsafe { MonitorFromPoint(pt, MONITOR_DEFAULTTONEAREST) } as isize)
    }
    #[cfg(not(windows))]
    {
        let _ = app;
        None
    }
}

fn fullscreen_on_drawer_monitor(app: &AppHandle) -> bool {
    match crate::desktop::fullscreen_foreground_monitor() {
        Some(fs) => drawer_hmonitor(app).map_or(true, |m| m == fs),
        None => false,
    }
}

/// 把手收到鼠标进入：滑出。返回是否展开（全屏 / 非抽屉 / 已展开时 false）。
/// 展开抽屉。`by_hover`：由把手悬停触发（光标此刻就在边缘、即面板里）——离开轮询从一开始就计离开；
/// 程序化展开（pin_expand 命令）要等光标先进入过面板才计。
pub fn expand(app: &AppHandle, by_hover: bool) -> Result<bool, String> {
    let Some(window) = app.get_webview_window(crate::quick::QUICK_LABEL) else {
        return Ok(false);
    };
    {
        let r = rt();
        if r.surface != Surface::Pin
            || r.settings.mode != PinMode::Drawer
            || r.drawer != DrawerState::Collapsed
        {
            return Ok(false);
        }
    }
    if fullscreen_on_drawer_monitor(app) {
        rt().drawer = DrawerState::HiddenFullscreen;
        crate::pin_strip::hide(app);
        hide_window(&window);
        emit_view(&window);
        return Ok(false);
    }
    let Some((_, pw, hw)) = drawer_geometry(app, false) else {
        return Ok(false);
    };
    rt().drawer = DrawerState::Expanded;
    emit_view(&window);
    let start = anim_start(pw, hw);
    if let Some((r, _, _)) = drawer_geometry(app, true) {
        let (edge, x) = (rt().settings.edge, r.0);
        let sx = if edge == PinEdge::Right {
            x + (pw - start) as i32
        } else {
            x
        };
        set_bounds(&window, (sx, r.1, start, r.3));
    }
    show_no_activate(&window);
    crate::pin_strip::hide(app);
    if !animate(app, &window, start, pw) {
        return Ok(false);
    }
    sync_webview_bounds(&window);
    watch_leave(app, by_hover);
    Ok(true)
}

/// 鼠标离开面板 / 失焦 / Esc / 打开对象后：收回成把手。
/// `from_leave`：前端 mouseleave 计时触发——光标其实还在窗口里（开始拖动时 WebView 会误报离开）就不收。
/// 系统拖动循环进行中一律不收（拖动循环按起始尺寸摆窗口，收起会被它改回去，状态就乱了）。
pub fn collapse(app: &AppHandle, from_leave: bool) -> Result<bool, String> {
    let Some(window) = app.get_webview_window(crate::quick::QUICK_LABEL) else {
        return Ok(false);
    };
    {
        let r = rt();
        if r.surface != Surface::Pin || r.drawer != DrawerState::Expanded || r.dragging {
            return Ok(false);
        }
    }
    if from_leave && cursor_inside(&window) {
        return Ok(false);
    }
    let Some((_, pw, hw)) = drawer_geometry(app, false) else {
        return Ok(false);
    };
    rt().drawer = DrawerState::Collapsed;
    if !animate(app, &window, pw, anim_start(pw, hw)) {
        return Ok(false);
    }
    show_handle(app);
    #[cfg(windows)]
    hide_window(&window);
    emit_view(&window);
    Ok(true)
}

/// 贴边锚定地把宽度从 `from` 变到 `to`。按时间插值，阻塞调用线程约 [`ANIM_DURATION`]。
/// 返回 true 表示动画完整走完；被新操作（如唤出搜索/全屏/关闭）打断时返回 false。
fn animate(app: &AppHandle, window: &WebviewWindow, from: u32, to: u32) -> bool {
    let gen = ANIM_GEN.fetch_add(1, Ordering::SeqCst) + 1;
    let Some(m) = drawer_monitor(app) else {
        return false;
    };
    let work = work_of(&m);
    let (_, ph) = drawer_size(work, m.scale_factor());
    let (edge, offset) = {
        let r = rt();
        (r.settings.edge, r.place.drawer_offset)
    };
    let started = Instant::now();
    loop {
        if ANIM_GEN.load(Ordering::SeqCst) != gen {
            return false;
        }
        let t = (started.elapsed().as_secs_f64() / ANIM_DURATION.as_secs_f64()).min(1.0);
        let w = anim_at(from, to, t);
        set_bounds(window, drawer_rect(work, edge, offset, w, ph));
        // 不等待：每帧只投递边界，避免把 200ms 同步核对叠进帧间隔。
        post_webview_bounds(window);
        if t >= 1.0 {
            break;
        }
        // 按截止时刻休眠，避免把本帧 SetWindowPos / 投递边界的耗时叠进 16ms 间隔、把总时长拉过 240ms。
        let elapsed = started.elapsed();
        let frame_ms = ANIM_FRAME.as_millis().max(1);
        let next = ANIM_FRAME.saturating_mul(((elapsed.as_millis() / frame_ms) + 1) as u32);
        if let Some(rem) = started
            .checked_add(next)
            .and_then(|at| at.checked_duration_since(Instant::now()))
        {
            std::thread::sleep(rem);
        }
    }
    ANIM_GEN.load(Ordering::SeqCst) == gen
}

/// 把当前客户区尺寸投递给 WebView 控制器（不等待）。动画每帧调用，避免页面停在上一档宽度。
fn post_webview_bounds(window: &WebviewWindow) {
    let _ = apply_webview_bounds(window);
}

/// 动画是从工作线程连续 SetWindowPos 的：WebView2 控制器边界偶尔停在倒数第二步（窗口 320、页面 304，
/// 右侧一条不渲染）。动画结束后按客户区核对一次控制器边界，不一致就补设。
fn sync_webview_bounds(window: &WebviewWindow) {
    let Some(rx) = apply_webview_bounds(window) else {
        return;
    };
    if rx.recv_timeout(Duration::from_millis(200)).is_err() {
        log::info!("[pin] 同步 WebView 边界超时");
    }
}

/// 向 WebView 线程投递 SetBounds。返回接收端时调用方可选择等待完成。
fn apply_webview_bounds(window: &WebviewWindow) -> Option<std::sync::mpsc::Receiver<()>> {
    #[cfg(windows)]
    {
        use windows_sys::Win32::UI::WindowsAndMessaging::GetClientRect;
        let Ok(h) = window.hwnd() else {
            return None;
        };
        let mut rc = windows_sys::Win32::Foundation::RECT { left: 0, top: 0, right: 0, bottom: 0 };
        // SAFETY：只读查询本进程窗口
        if unsafe { GetClientRect(h.0 as _, &mut rc) } == 0 {
            return None;
        }
        let (w, hgt) = (rc.right - rc.left, rc.bottom - rc.top);
        // with_webview 把工作投递到 WebView 线程。结束时的同步路径必须等到 SetBounds
        // 真正完成再返回，否则窗口已是终宽、页面仍停在动画中间值，
        // 顶栏中点（D-PIN-03 的 t+16）会点到空白客户区、拖动无法开始。
        let (tx, rx) = std::sync::mpsc::channel();
        let posted = window.with_webview(move |webview| {
            let controller = webview.controller();
            // SAFETY：with_webview 回调在 WebView 所在线程执行，controller 在回调期间有效
            unsafe {
                // 展开刚把 HWND 显示出来：把可能仍排队的 SetIsVisible(false) 盖掉，
                // 并通知控制器父窗口已从工作线程 SetWindowPos。
                let _ = controller.SetIsVisible(true.into());
                let _ = controller.SetBounds(windows::Win32::Foundation::RECT {
                    left: 0,
                    top: 0,
                    right: w,
                    bottom: hgt,
                });
                let _ = controller.NotifyParentWindowPositionChanged();
            }
            let _ = tx.send(());
        });
        posted.ok().map(|_| rx)
    }
    #[cfg(not(windows))]
    {
        let _ = window;
        None
    }
}

fn left_button_down() -> bool {
    #[cfg(windows)]
    {
        use windows_sys::Win32::UI::Input::KeyboardAndMouse::{GetAsyncKeyState, VK_LBUTTON};
        // SAFETY：只读查询
        unsafe { (GetAsyncKeyState(VK_LBUTTON as i32) as u16 & 0x8000) != 0 }
    }
    #[cfg(target_os = "macos")]
    {
        #[link(name = "CoreGraphics", kind = "framework")]
        extern "C" {
            fn CGEventSourceButtonState(state_id: i32, button: u32) -> bool;
        }
        // SAFETY：CoreGraphics 纯只读查询（kCGEventSourceStateCombinedSessionState = 0,
        // kCGMouseButtonLeft = 0），无需辅助功能权限即可判断左键/触控板按压是否尚未松手。
        unsafe { CGEventSourceButtonState(0, 0) }
    }
    #[cfg(all(not(windows), not(target_os = "macos")))]
    false
}

/// 展开期间每 100ms 看一次光标：离开窗口满 [`LEAVE_COLLAPSE`] 就收回。
/// 不只靠前端 mouseleave——碰边滑出时面板出现在光标下，光标若直接跳走 WebView 收不到 enter/leave。
fn watch_leave(app: &AppHandle, by_hover: bool) {
    let gen = LEAVE_GEN.fetch_add(1, Ordering::SeqCst) + 1;
    let app = app.clone();
    std::thread::spawn(move || {
        let mut outside_since: Option<Instant> = None;
        // 光标先进入过面板才开始计离开（程序化展开 / 键盘展开时光标本就不在面板上，不能立刻收回）
        let mut seen_inside = by_hover;
        loop {
            std::thread::sleep(Duration::from_millis(100));
            if LEAVE_GEN.load(Ordering::SeqCst) != gen {
                return;
            }
            let (expanded, dragging) = {
                let r = rt();
                (r.surface == Surface::Pin && r.drawer == DrawerState::Expanded, r.dragging)
            };
            if !expanded {
                return;
            }
            let Some(window) = app.get_webview_window(crate::quick::QUICK_LABEL) else {
                return;
            };
            if dragging || left_button_down() || cursor_inside(&window) {
                seen_inside |= !dragging;
                outside_since = None;
                continue;
            }
            if !seen_inside {
                continue;
            }
            if outside_since.get_or_insert_with(Instant::now).elapsed() >= LEAVE_COLLAPSE {
                if collapse(&app, true) == Ok(true) {
                    count(5);
                }
                return;
            }
        }
    });
}

fn cursor_inside(window: &WebviewWindow) -> bool {
    #[cfg(windows)]
    {
        use windows_sys::Win32::Foundation::{POINT, RECT};
        use windows_sys::Win32::UI::WindowsAndMessaging::{GetCursorPos, GetWindowRect};
        let Ok(h) = window.hwnd() else {
            return false;
        };
        let mut pt = POINT { x: 0, y: 0 };
        let mut rc = RECT { left: 0, top: 0, right: 0, bottom: 0 };
        // SAFETY：只读查询本进程窗口与光标位置
        unsafe {
            if GetCursorPos(&mut pt) == 0 || GetWindowRect(h.0 as _, &mut rc) == 0 {
                return false;
            }
        }
        pt.x >= rc.left && pt.x < rc.right && pt.y >= rc.top && pt.y < rc.bottom
    }
    #[cfg(not(windows))]
    {
        let (Ok(pt), Ok(pos), Ok(size)) = (
            window.app_handle().cursor_position(),
            window.outer_position(),
            window.outer_size(),
        ) else {
            return false;
        };
        let x = pt.x.round() as i32;
        let y = pt.y.round() as i32;
        x >= pos.x
            && x < pos.x + size.width as i32
            && y >= pos.y
            && y < pos.y + size.height as i32
    }
}

/// quick 窗口失焦：钉住表面下只有展开的抽屉收回
pub fn on_blur(app: &AppHandle) {
    let expanded = {
        let r = rt();
        r.surface == Surface::Pin && r.drawer == DrawerState::Expanded
    };
    if expanded {
        let app = app.clone();
        std::thread::spawn(move || {
            // WebView2 子窗口拿焦点（点面板 / 开始拖标题栏）时顶层窗口也会报失焦；
            // 前台仍是本窗口就不是真失焦，不收（真正离开由离开轮询 / mouseleave 处理）
            std::thread::sleep(Duration::from_millis(60));
            if let Some(w) = app.get_webview_window(crate::quick::QUICK_LABEL) {
                if is_foreground(&w) {
                    return;
                }
            }
            if collapse(&app, false) == Ok(true) {
                count(4);
            }
        });
    }
}

fn is_foreground(window: &WebviewWindow) -> bool {
    #[cfg(windows)]
    {
        use windows_sys::Win32::UI::WindowsAndMessaging::GetForegroundWindow;
        // SAFETY：只读查询
        let fg = unsafe { GetForegroundWindow() } as isize;
        window.hwnd().ok().is_some_and(|h| h.0 as isize == fg)
    }
    #[cfg(not(windows))]
    {
        window.is_focused().unwrap_or(false)
    }
}

/// quick 窗口移动 / 改尺寸：浮动窗静默 DRAG_SETTLE 后记位置
pub fn on_moved(app: &AppHandle) {
    {
        let r = rt();
        if r.surface != Surface::Pin {
            return;
        }
        if r.ignore_moves_until.is_some_and(|t| Instant::now() < t) {
            return;
        }
        if r.settings.mode == PinMode::Drawer && r.drawer != DrawerState::Expanded {
            return;
        }
    }
    if settings().mode == PinMode::Drawer {
        // 抽屉：拖动循环结束（EVENT_SYSTEM_MOVESIZEEND，见 movesize_proc）时吸附；这里是兜底——
        // 收到用户拖动产生的 Moved 就标记拖动中，左键松开且位置稳定后吸附（与钩子重复吸附是幂等的）
        count(2);
        rt().dragging = true;
        let gen = MOVE_GEN.fetch_add(1, Ordering::SeqCst) + 1;
        let app = app.clone();
        std::thread::spawn(move || loop {
            std::thread::sleep(Duration::from_millis(120));
            if MOVE_GEN.load(Ordering::SeqCst) != gen {
                return;
            }
            if left_button_down() {
                continue;
            }
            let expanded = {
                let mut r = rt();
                r.dragging = false;
                r.surface == Surface::Pin && r.drawer == DrawerState::Expanded
            };
            if expanded {
                settle_after_move(&app);
            }
            return;
        });
        return;
    }
    let gen = MOVE_GEN.fetch_add(1, Ordering::SeqCst) + 1;
    let app = app.clone();
    std::thread::spawn(move || {
        std::thread::sleep(DRAG_SETTLE);
        if MOVE_GEN.load(Ordering::SeqCst) != gen {
            return;
        }
        settle_after_move(&app);
    });
}

fn settle_after_move(app: &AppHandle) {
    let Some(window) = app.get_webview_window(crate::quick::QUICK_LABEL) else {
        return;
    };
    let (Ok(pos), Ok(size)) = (window.outer_position(), window.outer_size()) else {
        return;
    };
    let scale = window.scale_factor().unwrap_or(1.0);
    let rect: Rect = (pos.x, pos.y, size.width, size.height);
    let mode = settings().mode;
    match mode {
        PinMode::Float => {
            rt().place.float_rect = Some((
                rect.0,
                rect.1,
                (rect.2 as f64 / scale).round(),
                (rect.3 as f64 / scale).round(),
            ));
            save_place(app);
        }
        PinMode::Drawer => {
            count(3);
            let all = monitors(app);
            let works: Vec<Rect> = all.iter().map(work_of).collect();
            let Some((index, edge, offset)) = snap(rect, &works) else {
                return;
            };
            let name = all[index].name().cloned();
            let changed_edge = {
                let mut r = rt();
                r.place.drawer_monitor = name;
                r.place.drawer_offset = offset;
                let changed = r.settings.edge != edge;
                r.settings.edge = edge;
                changed
            };
            save_place(app);
            if changed_edge {
                let db = app.state::<Database>();
                let conn = db.get_conn();
                let edge_value = if edge == PinEdge::Left {
                    "left"
                } else {
                    "right"
                };
                let _ = settings_service::set_setting(&conn, EDGE_KEY, edge_value);
            }
            if let Some((r, _, _)) = drawer_geometry(app, true) {
                set_bounds(&window, r);
                set_bounds(&window, r);
            }
            emit_view(&window);
        }
    }
}

/// 前台变化（WinEvent 回调，主线程）：抽屉把手按前台全屏隐藏 / 恢复
#[cfg_attr(not(windows), allow(dead_code))]
fn on_foreground_changed(app: &AppHandle) {
    let (surface, mode, drawer) = {
        let r = rt();
        (r.surface, r.settings.mode, r.drawer)
    };
    if surface != Surface::Pin || mode != PinMode::Drawer {
        return;
    }
    let Some(window) = app.get_webview_window(crate::quick::QUICK_LABEL) else {
        return;
    };
    let fullscreen = fullscreen_on_drawer_monitor(app);
    match (drawer, fullscreen) {
        (DrawerState::HiddenFullscreen, false) => {
            rt().drawer = DrawerState::Collapsed;
            emit_view(&window);
            show_handle(app);
        }
        (DrawerState::Collapsed | DrawerState::Expanded, true) => {
            ANIM_GEN.fetch_add(1, Ordering::SeqCst);
            rt().drawer = DrawerState::HiddenFullscreen;
            crate::pin_strip::hide(app);
            hide_window(&window);
            emit_view(&window);
        }
        _ => {}
    }
}

// ── 前台切换事件钩子（只在抽屉模式开启时装） ──

#[cfg(windows)]
static HOOK_APP: std::sync::OnceLock<AppHandle> = std::sync::OnceLock::new();
#[cfg(windows)]
static HOOK: std::sync::atomic::AtomicIsize = std::sync::atomic::AtomicIsize::new(0);
/// 本进程窗口的拖动结束事件（只看自己的进程），抽屉松手吸附用
#[cfg(windows)]
static MOVE_HOOK: std::sync::atomic::AtomicIsize = std::sync::atomic::AtomicIsize::new(0);

#[cfg(windows)]
unsafe extern "system" fn movesize_proc(
    _hook: windows_sys::Win32::UI::Accessibility::HWINEVENTHOOK,
    event: u32,
    hwnd: windows_sys::Win32::Foundation::HWND,
    _id_object: i32,
    _id_child: i32,
    _thread: u32,
    _time: u32,
) {
    let Some(app) = HOOK_APP.get() else {
        return;
    };
    let Some(window) = app.get_webview_window(crate::quick::QUICK_LABEL) else {
        return;
    };
    if window.hwnd().ok().map(|h| h.0 as isize) != Some(hwnd as isize) {
        return;
    }
    if event == windows_sys::Win32::UI::WindowsAndMessaging::EVENT_SYSTEM_MOVESIZESTART {
        count(0);
        rt().dragging = true;
        return;
    }
    count(1);
    let dragging_drawer = {
        let mut r = rt();
        r.dragging = false;
        r.surface == Surface::Pin
            && r.settings.mode == PinMode::Drawer
            && r.drawer == DrawerState::Expanded
    };
    if dragging_drawer {
        let app = app.clone();
        std::thread::spawn(move || settle_after_move(&app));
    }
}

#[cfg(windows)]
unsafe extern "system" fn foreground_proc(
    _hook: windows_sys::Win32::UI::Accessibility::HWINEVENTHOOK,
    _event: u32,
    _hwnd: windows_sys::Win32::Foundation::HWND,
    _id_object: i32,
    _id_child: i32,
    _thread: u32,
    _time: u32,
) {
    if let Some(app) = HOOK_APP.get() {
        on_foreground_changed(app);
    }
}

fn set_foreground_hook(app: &AppHandle, on: bool) {
    #[cfg(windows)]
    {
        let _ = HOOK_APP.set(app.clone());
        let install = move || {
            if on && crate::lifecycle::is_shutting_down() {
                return;
            }
            use windows_sys::Win32::UI::Accessibility::SetWinEventHook;
            use windows_sys::Win32::UI::WindowsAndMessaging::{
                EVENT_SYSTEM_FOREGROUND, EVENT_SYSTEM_MOVESIZEEND, EVENT_SYSTEM_MOVESIZESTART,
                WINEVENT_OUTOFCONTEXT,
                WINEVENT_SKIPOWNPROCESS,
            };
            let current = HOOK.load(Ordering::SeqCst);
            if on && current == 0 {
                // SAFETY：回调为 'static 函数；OUTOFCONTEXT 事件投递到本线程（主线程）的消息循环
                let h = unsafe {
                    SetWinEventHook(
                        EVENT_SYSTEM_FOREGROUND,
                        EVENT_SYSTEM_FOREGROUND,
                        std::ptr::null_mut(),
                        Some(foreground_proc),
                        0,
                        0,
                        WINEVENT_OUTOFCONTEXT | WINEVENT_SKIPOWNPROCESS,
                    )
                };
                HOOK.store(h as isize, Ordering::SeqCst);
                // SAFETY：同上；只订阅本进程窗口的拖动结束
                let m = unsafe {
                    SetWinEventHook(
                        EVENT_SYSTEM_MOVESIZESTART,
                        EVENT_SYSTEM_MOVESIZEEND,
                        std::ptr::null_mut(),
                        Some(movesize_proc),
                        std::process::id(),
                        0,
                        WINEVENT_OUTOFCONTEXT,
                    )
                };
                MOVE_HOOK.store(m as isize, Ordering::SeqCst);
            } else if !on {
                unhook_win_events_on_ui_thread();
            }
        };
        if crate::quick::current_thread_is_ui() {
            install();
        } else if let Err(e) = app.run_on_main_thread(install) {
            log::warn!("[pin] 前台事件钩子切换失败：{e}");
        }
    }
    #[cfg(not(windows))]
    let _ = (app, on);
}

#[cfg(windows)]
fn unhook_win_events_on_ui_thread() {
    use windows_sys::Win32::UI::Accessibility::UnhookWinEvent;
    let h = HOOK.swap(0, Ordering::SeqCst);
    let m = MOVE_HOOK.swap(0, Ordering::SeqCst);
    unsafe {
        if h != 0 {
            UnhookWinEvent(h as _);
        }
        if m != 0 {
            UnhookWinEvent(m as _);
        }
    }
}

/// 退出或重启收尾：终止抽屉动画与轮询线程，卸载前台/拖动 WinEvent 钩子并销毁原生探头把手窗口。
pub fn shutdown(app: &AppHandle) {
    ANIM_GEN.fetch_add(1, Ordering::SeqCst);
    MOVE_GEN.fetch_add(1, Ordering::SeqCst);
    LEAVE_GEN.fetch_add(1, Ordering::SeqCst);
    set_caption_drag(false);
    PIN_ATTRS_DIRTY.store(false, Ordering::SeqCst);
    {
        let mut r = rt();
        r.dragging = false;
        r.surface = Surface::Search;
        r.drawer = DrawerState::Collapsed;
    }
    set_foreground_hook(app, false);
    crate::pin_strip::destroy(app);
}

// ── 钉住顶栏原生拖动（WM_NCHITTEST → HTCAPTION） ──
//
// 展开抽屉后立刻拖顶栏是真实用法。动画用工作线程 SetWindowPos，WebView2 控制器
// 边界会落后；透明亚克力窗里 Chromium 对半透明像素的 data-tauri-drag-region 命中
// 也不稳定（失败时 dragEvents[0]=0，随后轮询收回）。顶层窗口先收到 WM_NCHITTEST：
// 钉住表面且点在顶栏 32 逻辑像素内则返回 HTCAPTION，由系统启动拖动，不依赖 WebView。
// 搜索表面绝不拦截（输入框在顶部）。

#[cfg(windows)]
mod caption {
    use super::*;
    use std::sync::atomic::AtomicIsize;
    use windows_sys::Win32::Foundation::{HWND, LPARAM, LRESULT, POINT, RECT, WPARAM};
    use windows_sys::Win32::Graphics::Gdi::{GetDC, GetDeviceCaps, ReleaseDC, ScreenToClient, LOGPIXELSX};
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        CallWindowProcW, DefWindowProcW, GetClientRect, GetWindowLongPtrW, SetWindowLongPtrW,
        GWLP_WNDPROC, HTCAPTION, SC_MOVE, WM_CAPTURECHANGED, WM_ENTERSIZEMOVE,
        WM_EXITSIZEMOVE, WM_LBUTTONDOWN, WM_MOUSEACTIVATE, WM_NCHITTEST,
        WM_NCLBUTTONDOWN, WM_SYSCOMMAND,
    };

    static PREV_PROC: AtomicIsize = AtomicIsize::new(0);
    static INSTALLED: AtomicIsize = AtomicIsize::new(0);

    fn dpi_scale(hwnd: HWND) -> f64 {
        use std::sync::OnceLock;
        use windows_sys::Win32::System::LibraryLoader::{GetModuleHandleW, GetProcAddress};

        type GetDpiForWindowFn = unsafe extern "system" fn(HWND) -> u32;
        static GET_DPI_FOR_WINDOW: OnceLock<Option<GetDpiForWindowFn>> = OnceLock::new();
        let get_dpi_fn = *GET_DPI_FOR_WINDOW.get_or_init(|| {
            const USER32: [u16; 11] = [
                b'u' as u16,
                b's' as u16,
                b'e' as u16,
                b'r' as u16,
                b'3' as u16,
                b'2' as u16,
                b'.' as u16,
                b'd' as u16,
                b'l' as u16,
                b'l' as u16,
                0,
            ];
            // SAFETY：user32.dll 已加载在 GUI 进程中，按导出名查询 GetDpiForWindow（Win10 1607+）
            unsafe {
                let module = GetModuleHandleW(USER32.as_ptr());
                if module.is_null() {
                    return None;
                }
                let proc = GetProcAddress(module, b"GetDpiForWindow\0".as_ptr());
                proc.map(|p| std::mem::transmute::<unsafe extern "system" fn() -> isize, GetDpiForWindowFn>(p))
            }
        });
        if let Some(get_dpi) = get_dpi_fn {
            // SAFETY：hwnd 是本进程窗口；失败返回 0 时回退系统 DPI
            let dpi = unsafe { get_dpi(hwnd) };
            if dpi > 0 {
                return dpi as f64 / 96.0;
            }
        }
        // SAFETY：回退查询本进程窗口的 DC
        unsafe {
            let hdc = GetDC(hwnd);
            if hdc.is_null() {
                return 1.0;
            }
            let dpi = GetDeviceCaps(hdc, LOGPIXELSX as i32);
            ReleaseDC(hwnd, hdc);
            if dpi > 0 {
                dpi as f64 / 96.0
            } else {
                1.0
            }
        }
    }

    fn in_caption(hwnd: HWND, lparam: LPARAM) -> bool {
        if !CAPTION_DRAG.load(Ordering::Relaxed) {
            return false;
        }
        let mut pt = POINT {
            x: (lparam as i16) as i32,
            y: ((lparam >> 16) as i16) as i32,
        };
        let mut rc = RECT { left: 0, top: 0, right: 0, bottom: 0 };
        // SAFETY：hwnd 是本进程 quick 窗口
        unsafe {
            if ScreenToClient(hwnd, &mut pt) == 0 || GetClientRect(hwnd, &mut rc) == 0 {
                return false;
            }
        }
        pt.x >= rc.left && pt.x < rc.right && caption_hit(pt.y, dpi_scale(hwnd))
    }

    pub struct HookStatus {
        pub proc_ours: bool,
        pub proc_replaced: bool,
    }

    pub fn status(hwnd: HWND) -> HookStatus {
        let installed = INSTALLED.load(Ordering::SeqCst);
        // SAFETY：只读查询本进程窗口当前 WndProc
        let cur = unsafe { GetWindowLongPtrW(hwnd, GWLP_WNDPROC) };
        HookStatus {
            proc_ours: installed == hwnd as isize && cur == wnd_proc as *const () as isize,
            proc_replaced: installed == hwnd as isize && cur != 0 && cur != wnd_proc as *const () as isize,
        }
    }

    unsafe extern "system" fn wnd_proc(
        hwnd: HWND,
        msg: u32,
        wparam: WPARAM,
        lparam: LPARAM,
    ) -> LRESULT {
        let input_index = match msg {
            WM_MOUSEACTIVATE => Some(0),
            WM_NCLBUTTONDOWN => Some(1),
            WM_LBUTTONDOWN => Some(2),
            WM_SYSCOMMAND if (wparam & 0xfff0) == SC_MOVE as usize => Some(3),
            WM_CAPTURECHANGED => Some(4),
            _ => None,
        };
        if let Some(index) = input_index {
            CAPTION_INPUT_EVENTS[index].fetch_add(1, Ordering::Relaxed);
        }
        if msg == WM_ENTERSIZEMOVE {
            SIZE_MOVE_EVENTS[0].fetch_add(1, Ordering::Relaxed);
        } else if msg == WM_EXITSIZEMOVE {
            SIZE_MOVE_EVENTS[1].fetch_add(1, Ordering::Relaxed);
        }
        if msg == WM_NCHITTEST && in_caption(hwnd, lparam) {
            return HTCAPTION as LRESULT;
        }
        let prev = PREV_PROC.load(Ordering::SeqCst);
        if prev == 0 {
            unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) }
        } else {
            let f: unsafe extern "system" fn(HWND, u32, WPARAM, LPARAM) -> LRESULT =
                unsafe { std::mem::transmute(prev) };
            unsafe { CallWindowProcW(Some(f), hwnd, msg, wparam, lparam) }
        }
    }

    pub fn install(window: &WebviewWindow) {
        let Ok(h) = window.hwnd() else {
            return;
        };
        let hwnd = h.0 as isize;
        let app = window.app_handle().clone();
        let _ = app.run_on_main_thread(move || {
            if crate::lifecycle::is_shutting_down() {
                return;
            }
            let hwnd = hwnd as HWND;
            // 已装在同一 HWND 上则不再 SetWindowLongPtr：无证据时每次重装会把
            // 后来的子类链拆掉或把自己接到自己后面（PREV_PROC 成环、指针失效）。
            // 若 WndProc 被别人换掉，status().proc_replaced 会为 true，再决定是否重装。
            if INSTALLED.load(Ordering::SeqCst) == hwnd as isize {
                return;
            }
            // SAFETY：hwnd 是本进程 quick 窗口；在主线程替换 WndProc 并保存原指针以便转发
            let prev = unsafe { SetWindowLongPtrW(hwnd, GWLP_WNDPROC, wnd_proc as *const () as isize) };
            if prev == 0 {
                log::warn!("[pin] 安装顶栏拖动 WndProc 失败");
                return;
            }
            PREV_PROC.store(prev, Ordering::SeqCst);
            INSTALLED.store(hwnd as isize, Ordering::SeqCst);
        });
    }
}

/// 前台事件钩子是否已装（E2E / 诊断用）
pub fn hook_installed() -> bool {
    #[cfg(windows)]
    {
        HOOK.load(Ordering::SeqCst) != 0
    }
    #[cfg(not(windows))]
    {
        false
    }
}

// ───────────────────────────── 数据 ─────────────────────────────

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PinItems {
    pub source: Option<PinSource>,
    /// 来源名（标签名 / 柜路径名）；来源已删除时为 None
    pub title: Option<String>,
    pub total: usize,
    pub items: Vec<crate::models::item::ItemWithTags>,
}

/// 钉住视图内容：柜含全部子柜（F16 默认口径）、标签含全部子标签；排序同文件柜视图。
/// 直接在 SQLite 层下推 `ORDER BY ... LIMIT 500` 与去重计数，免除为 15k~30k 对象全量分块水合后再丢弃。
#[allow(dead_code)]
pub fn load_items(
    conn: &rusqlite::Connection,
    source: Option<PinSource>,
) -> Result<PinItems, String> {
    use crate::services::{cabinet_service, item_service, tag_service};
    let Some(src) = source else {
        return Ok(PinItems {
            source,
            title: None,
            total: 0,
            items: Vec::new(),
        });
    };
    let (title, total, items) = match src {
        PinSource::Cabinet(id) => {
            let cabinets = cabinet_service::get_cabinets(conn)?;
            if !cabinets.iter().any(|c| c.id == id) {
                return Ok(PinItems {
                    source,
                    title: None,
                    total: 0,
                    items: Vec::new(),
                });
            }
            let title = cabinet_path(&cabinets, id);
            let (total, items) =
                cabinet_service::get_cabinet_items_limited(conn, id, true, PIN_ITEMS_LIMIT)?;
            (title, total, items)
        }
        PinSource::Tag(id) => {
            let name: Option<String> = conn
                .query_row("SELECT name FROM tags WHERE id = ?1", [id], |r| r.get(0))
                .ok();
            let Some(name) = name else {
                return Ok(PinItems {
                    source,
                    title: None,
                    total: 0,
                    items: Vec::new(),
                });
            };
            let tags = tag_service::expand_with_descendants(conn, &[id])?;
            let placeholders = tags.iter().map(|_| "?").collect::<Vec<_>>().join(",");
            let params: Vec<&dyn rusqlite::ToSql> =
                tags.iter().map(|t| t as &dyn rusqlite::ToSql).collect();
            // 走覆盖索引 `idx_item_tags_tag_item` 物化候选 ID 并单趟窗口统计总数 + 取 Top-500 轻量排序键，免除全表 50k 宽行扫描
            let sql = format!(
                "WITH matched(id) AS MATERIALIZED (
                     SELECT DISTINCT item_id FROM item_tags WHERE tag_id IN ({placeholders})
                 )
                 SELECT COUNT(*) OVER(), i.id
                 FROM matched m
                 JOIN items i ON i.id = m.id
                 ORDER BY i.is_favorite DESC, i.last_used_at DESC NULLS LAST, i.name
                 LIMIT {PIN_ITEMS_LIMIT}"
            );
            let mut stmt = conn.prepare(&sql).map_err(|e| e.to_string())?;
            let mut total = 0usize;
            let mut top_ids: Vec<i64> = Vec::with_capacity(PIN_ITEMS_LIMIT.min(64));
            let rows = stmt
                .query_map(params.as_slice(), |r| Ok((r.get::<_, i64>(0)?, r.get::<_, i64>(1)?)))
                .map_err(|e| e.to_string())?;
            for row in rows {
                let (cnt, iid) = row.map_err(|e| e.to_string())?;
                total = cnt.max(0) as usize;
                top_ids.push(iid);
            }
            if top_ids.is_empty() {
                (name, 0, Vec::new())
            } else {
                let hydrated = item_service::get_items_by_ids(conn, &top_ids)?;
                (name, total, hydrated)
            }
        }
    };
    Ok(PinItems {
        source,
        title: Some(title),
        total,
        items,
    })
}

#[cfg_attr(not(windows), allow(dead_code))]
fn cabinet_path(cabinets: &[crate::models::cabinet::Cabinet], id: i64) -> String {
    let mut names = Vec::new();
    let mut seen = std::collections::HashSet::new();
    let mut current = cabinets.iter().find(|c| c.id == id);
    while let Some(c) = current {
        if !seen.insert(c.id) {
            break;
        }
        names.push(c.name.clone());
        current = c
            .parent_id
            .and_then(|p| cabinets.iter().find(|x| x.id == p));
    }
    names.reverse();
    names.join(" / ")
}

/// 来源必须存在（设置时校验）
pub fn validate_source(conn: &rusqlite::Connection, source: PinSource) -> Result<(), String> {
    let (sql, what) = match source {
        PinSource::Tag(_) => ("SELECT 1 FROM tags WHERE id = ?1", "标签"),
        PinSource::Cabinet(_) => ("SELECT 1 FROM cabinets WHERE id = ?1", "文件柜"),
    };
    let id = match source {
        PinSource::Tag(id) | PinSource::Cabinet(id) => id,
    };
    conn.query_row(sql, [id], |_| Ok(()))
        .map_err(|_| format!("{what}不存在（id {id}），可能已被删除"))
}

/// 托盘切换 / 设置保存：落库并按新设置显示或隐藏
pub fn apply_settings(app: &AppHandle, next: PinSettings) -> Result<PinSettings, String> {
    crate::db::ensure_writes_allowed()?;
    {
        let db = app.state::<Database>();
        let conn = db.get_conn();
        if let Some(src) = next.source {
            validate_source(&conn, src)?;
        } else if next.enabled {
            return Err("请先选择钉住视图要显示的标签或文件柜".into());
        }
        for (k, v) in next.to_settings() {
            settings_service::set_setting(&conn, k, &v)?;
        }
    }
    let was_active = active();
    rt().settings = next;
    // 搜索或收纳表面在用时不打断（收起时自然还原到新的钉住视图）
    let searching = surface() == Surface::Search
        && app
            .get_webview_window(crate::quick::QUICK_LABEL)
            .is_some_and(|w| w.is_visible().unwrap_or(false));
    let collecting = app
        .try_state::<crate::collect::CollectState>()
        .is_some_and(|s| s.snapshot().is_some());
    let quick_busy = searching || collecting;
    if was_active && !next.active() {
        // 关闭钉住：探头同步关掉。
        // 快速搜索或收纳正在使用时只关闭钉住钩子与把手，不打断当前活动会话；
        // 否则按快速搜索是否仍开决定只隐藏或销毁窗口。
        ANIM_GEN.fetch_add(1, Ordering::SeqCst);
        set_caption_drag(false);
        rt().surface = Surface::Search;
        set_foreground_hook(app, false);
        crate::pin_strip::hide(app);
        if !quick_busy {
            if crate::desktop::quick_window_needed(app) {
                if let Some(w) = app.get_webview_window(crate::quick::QUICK_LABEL) {
                    reset_search_window_attrs(&w);
                    hide_window(&w);
                    emit_view(&w);
                }
            } else {
                PIN_ATTRS_DIRTY.store(false, Ordering::SeqCst);
                crate::quick::destroy_window(app);
            }
        }
    } else if !quick_busy {
        restore(app)?;
    }
    crate::desktop::refresh_tray(app);
    Ok(next)
}

// ───────────────────────────── 命令 ─────────────────────────────

#[tauri::command]
pub fn get_pin_settings() -> PinSettings {
    settings()
}

#[tauri::command]
pub async fn set_pin_settings(
    app: AppHandle,
    settings: PinSettings,
) -> Result<PinSettings, String> {
    apply_settings(&app, settings)
}

#[tauri::command]
pub fn pin_state() -> PinView {
    view()
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PinDiag {
    pub view: PinView,
    pub hook_installed: bool,
    pub counts_as_visible: bool,
    /// 原生把手：是否显示与物理矩形 [x, y, w, h]
    pub handle_visible: bool,
    pub handle_rect: [i64; 4],
    /// [拖动开始, 拖动结束, 抽屉 Moved, 抽屉吸附] 累计次数
    pub drag_events: [u32; 7],
    /// quick 窗口 [窗口宽, 窗口高, 客户区宽, 客户区高, GWL_STYLE, GWL_EXSTYLE]
    pub quick_geometry: [i64; 6],
    /// 顶栏 WndProc 仍是本模块过程（未丢失）
    pub caption_installed: bool,
    /// 曾安装，但当前 GWLP_WNDPROC 已不是本模块过程（被重设）；无证据时不自动重装
    pub caption_replaced: bool,
    /// EVENT_SYSTEM_MOVESIZE* 钩子（MOVE_HOOK）是否已装
    pub move_hook: bool,
    /// [WM_ENTERSIZEMOVE, WM_EXITSIZEMOVE]
    pub size_move_events: [u32; 2],
    /// [WM_MOUSEACTIVATE, WM_NCLBUTTONDOWN, WM_LBUTTONDOWN, SC_MOVE, WM_CAPTURECHANGED]
    pub caption_input_events: [u32; 5],
}

fn quick_geometry(app: &AppHandle) -> [i64; 6] {
    #[cfg(windows)]
    {
        use windows_sys::Win32::Foundation::RECT;
        use windows_sys::Win32::UI::WindowsAndMessaging::{
            GetClientRect, GetWindowLongW, GetWindowRect, GWL_EXSTYLE, GWL_STYLE,
        };
        let Some(h) = app
            .get_webview_window(crate::quick::QUICK_LABEL)
            .and_then(|w| w.hwnd().ok())
        else {
            return [0; 6];
        };
        let mut wr = RECT { left: 0, top: 0, right: 0, bottom: 0 };
        let mut cr = wr;
        // SAFETY：只读查询本进程窗口
        unsafe {
            GetWindowRect(h.0 as _, &mut wr);
            GetClientRect(h.0 as _, &mut cr);
            [
                (wr.right - wr.left) as i64,
                (wr.bottom - wr.top) as i64,
                (cr.right - cr.left) as i64,
                (cr.bottom - cr.top) as i64,
                GetWindowLongW(h.0 as _, GWL_STYLE) as u32 as i64,
                GetWindowLongW(h.0 as _, GWL_EXSTYLE) as u32 as i64,
            ]
        }
    }
    #[cfg(not(windows))]
    {
        let _ = app;
        [0; 6]
    }
}

fn caption_diag(app: &AppHandle) -> (bool, bool, bool) {
    #[cfg(windows)]
    {
        let move_hook = MOVE_HOOK.load(Ordering::SeqCst) != 0;
        let Some(h) = app
            .get_webview_window(crate::quick::QUICK_LABEL)
            .and_then(|w| w.hwnd().ok())
        else {
            return (false, false, move_hook);
        };
        let st = caption::status(h.0 as _);
        (st.proc_ours, st.proc_replaced, move_hook)
    }
    #[cfg(not(windows))]
    {
        let _ = app;
        (false, false, false)
    }
}

#[tauri::command]
pub fn pin_diag(app: AppHandle) -> PinDiag {
    let (handle_visible, r) = crate::pin_strip::state();
    let cap = caption_diag(&app);
    PinDiag {
        view: view(),
        hook_installed: hook_installed(),
        counts_as_visible: counts_as_visible(),
        handle_visible,
        handle_rect: [r.0 as i64, r.1 as i64, r.2 as i64, r.3 as i64],
        drag_events: std::array::from_fn(|i| DRAG_EVENTS[i].load(Ordering::Relaxed)),
        quick_geometry: quick_geometry(&app),
        caption_installed: cap.0,
        caption_replaced: cap.1,
        move_hook: cap.2,
        size_move_events: [
            SIZE_MOVE_EVENTS[0].load(Ordering::Relaxed),
            SIZE_MOVE_EVENTS[1].load(Ordering::Relaxed),
        ],
        caption_input_events: std::array::from_fn(|i| CAPTION_INPUT_EVENTS[i].load(Ordering::Relaxed)),
    }
}

#[tauri::command(async)]
pub fn pin_items(
    app: AppHandle,
    db: tauri::State<Database>,
    index: tauri::State<crate::services::search_index::SearchIndex>,
) -> Result<PinItems, String> {
    let source = settings().source;
    let Some(src) = source else {
        return Ok(PinItems {
            source,
            title: None,
            total: 0,
            items: Vec::new(),
        });
    };
    if let Ok((epoch, groups)) = crate::services::synonym_service::read_synonyms_cached(&app) {
        index.sync_synonyms_epoch(epoch, &groups);
    }
    let loader = || crate::services::synonym_service::read_synonyms(&app).unwrap_or_default();
    let resolved = match src {
        PinSource::Tag(id) => index.pin_tag_items_db(&db, id, PIN_ITEMS_LIMIT, &loader)?,
        PinSource::Cabinet(id) => index.pin_cabinet_items_db(&db, id, PIN_ITEMS_LIMIT, &loader)?,
    };
    let mut out = match resolved {
        Some((title, total, items)) => PinItems {
            source,
            title: Some(title),
            total,
            items,
        },
        None => PinItems {
            source,
            title: None,
            total: 0,
            items: Vec::new(),
        },
    };
    if !out.items.is_empty() {
        crate::services::icon_service::fill_cached_auto_visuals_fast(&app, &mut out.items);
        crate::services::asset_scope::allow_items_for_cards(&app, &out.items);
    }
    Ok(out)
}

#[tauri::command]
pub async fn pin_expand(app: AppHandle) -> Result<bool, String> {
    expand(&app, false)
}

#[tauri::command]
pub async fn pin_collapse(app: AppHandle, from_leave: Option<bool>) -> Result<bool, String> {
    let from_leave = from_leave.unwrap_or(false);
    let r = collapse(&app, from_leave);
    if from_leave && r == Ok(true) {
        count(6);
    }
    r
}

/// 前端告知主题强调色，用于原生把手
#[tauri::command]
pub fn pin_handle_color(app: AppHandle, color: String) {
    crate::pin_strip::set_color(&app, &color);
}

/// 前端告知探头卡片底 / 正文 / 次要文字与是否深色（探头绘制）
#[tauri::command]
pub fn pin_handle_chrome(app: AppHandle, bg: String, fg: String, muted: String, dark: bool) {
    crate::pin_strip::set_chrome(&app, &bg, &fg, &muted, dark);
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashMap;

    #[test]
    fn settings_round_trip_and_defaults_off() {
        let none = PinSettings::from_settings(|_| None);
        assert_eq!(none, PinSettings::default());
        assert!(!none.enabled && !none.active());
        let s = PinSettings {
            enabled: true,
            source: Some(PinSource::Cabinet(7)),
            mode: PinMode::Drawer,
            edge: PinEdge::Left,
            topmost: false,
        };
        let stored: HashMap<&str, String> = s.to_settings().into_iter().collect();
        let back = PinSettings::from_settings(|k| stored.get(k).cloned());
        assert_eq!(back, s);
        assert!(back.active());
        let bad = PinSettings::from_settings(|k| (k == SOURCE_KEY).then(|| "folder:3".to_string()));
        assert_eq!(bad.source, None);
        assert_eq!(
            serde_json::to_value(PinSource::Tag(3)).unwrap(),
            serde_json::json!({"kind": "tag", "id": 3})
        );
    }

    #[test]
    fn place_round_trip_and_clamps() {
        let p = PinPlace {
            drawer_monitor: Some("\\\\.\\DISPLAY2".into()),
            drawer_offset: 0.25,
            float_rect: Some((-1500, 40, 340.0, 480.0)),
        };
        let stored: HashMap<&str, String> = p.to_settings().into_iter().collect();
        assert_eq!(PinPlace::from_settings(|k| stored.get(k).cloned()), p);
        let odd = PinPlace::from_settings(|k| match k {
            DRAWER_OFFSET_KEY => Some("7".into()),
            FLOAT_RECT_KEY => Some("1,2,3".into()),
            _ => None,
        });
        assert_eq!(odd.drawer_offset, 1.0);
        assert_eq!(odd.float_rect, None);
    }

    #[test]
    fn drawer_rect_anchors_to_edge_and_offset() {
        let work = (0, 0, 1920, 1040);
        assert_eq!(
            drawer_rect(work, PinEdge::Right, 0.5, 320, 640),
            (1600, 200, 320, 640)
        );
        assert_eq!(
            drawer_rect(work, PinEdge::Left, 0.0, 4, 640),
            (0, 0, 4, 640)
        );
        assert_eq!(
            drawer_rect(work, PinEdge::Right, 1.0, 4, 640),
            (1916, 400, 4, 640)
        );
        // 副屏在左侧负坐标
        let left = (-2560, 0, 2560, 1400);
        assert_eq!(drawer_rect(left, PinEdge::Right, 0.0, 480, 896).0, -480);
    }

    #[test]
    fn sizes_follow_dpi() {
        let (w1, h1) = drawer_size((0, 0, 1920, 1040), 1.0);
        assert_eq!((w1, h1), (320, 640));
        let (w2, h2) = drawer_size((0, 0, 2880, 1560), 1.5);
        assert_eq!((w2, h2), (480, 960));
        assert_eq!(handle_width(1.0), 68);
        assert_eq!(handle_width(1.5), 102);
        assert_eq!(handle_width(0.5), 34, "缩小显示时仍看得见、点得到");
        assert_eq!(handle_height(1.0), 148);
        assert_eq!(handle_height(1.5), 222);
        assert_eq!(handle_hover_width(1.0), 168);
        // 探头顶与同 offset 的展开抽屉顶对齐（D-PIN-03）
        let work = (0, 0, 1920, 1040);
        let expanded = drawer_rect(work, PinEdge::Right, 0.5, 320, 640);
        let peek = peek_rect(work, PinEdge::Right, 0.5, 1.0);
        assert_eq!(peek.1, expanded.1, "探头顶应等于抽屉顶");
        assert_eq!(peek, (1852, 200, 68, 148));
        assert_eq!(peek.0 + peek.2 as i32, 1920, "右缘贴边");
        let peek_l = peek_rect(work, PinEdge::Left, 0.0, 1.0);
        assert_eq!(peek_l.0, 0);
        assert_eq!(peek_l.1, drawer_rect(work, PinEdge::Left, 0.0, 320, 640).1);
    }

    #[test]
    fn anim_width_eases_and_ends_exactly() {
        assert_eq!(anim_width(4, 320, 6, 6), 320);
        assert_eq!(anim_width(320, 4, 6, 6), 4);
        let w1 = anim_width(4, 320, 1, 6);
        let w2 = anim_width(4, 320, 2, 6);
        assert!(w1 > 4 && w2 > w1 && w2 < 320);
        assert!(w1 - 4 > w2 - w1, "ease-out：先快后慢");
    }

    #[test]
    fn anim_at_is_monotonic_and_hits_the_end() {
        assert_eq!(anim_at(80, 320, 0.0), 80);
        assert_eq!(anim_at(80, 320, 1.0), 320);
        assert_eq!(anim_at(320, 80, 1.0), 80);
        let mut prev = 80;
        for i in 1..=16 {
            let w = anim_at(80, 320, i as f64 / 16.0);
            assert!(w >= prev, "t 增加时宽度不应回退：{prev} -> {w}");
            prev = w;
        }
        let early = anim_at(80, 320, 0.25);
        let mid = anim_at(80, 320, 0.5);
        assert!(early - 80 > mid - early, "ease-out：先快后慢");
    }

    #[test]
    fn snap_picks_monitor_edge_and_offset() {
        let mons = [(0, 0, 1920, 1040), (1920, 0, 2560, 1400)];
        // 拖到第一块屏左半边、偏上
        assert_eq!(
            snap((100, 100, 320, 640), &mons),
            Some((0, PinEdge::Left, 0.25))
        );
        // 拖到第二块屏右半边、最底
        let (i, e, o) = snap((3900, 760, 320, 640), &mons).unwrap();
        assert_eq!((i, e), (1, PinEdge::Right));
        assert!((o - 1.0).abs() < 1e-9);
        // 中心落在所有屏外：取最近的一块
        assert_eq!(snap((5000, 200, 320, 640), &mons).unwrap().0, 1);
        assert_eq!(snap((0, 0, 10, 10), &[]), None);
    }

    #[test]
    fn caption_hit_covers_title_bar_across_dpi() {
        // 与 CSS min-height: 32px、测试点 t+16 对齐
        assert!(caption_hit(0, 1.0));
        assert!(caption_hit(16, 1.0));
        assert!(caption_hit(31, 1.0));
        assert!(!caption_hit(32, 1.0), "32 逻辑像素已到顶栏下沿之外");
        assert!(!caption_hit(-1, 1.0));
        // 150% DPI：t+16 CSS = 24 物理像素；顶栏高 48
        assert!(caption_hit(16, 1.5));
        assert!(caption_hit(24, 1.5));
        assert!(caption_hit(47, 1.5));
        assert!(!caption_hit(48, 1.5));
        // 200%
        assert!(caption_hit(32, 2.0));
        assert!(caption_hit(63, 2.0));
        assert!(!caption_hit(64, 2.0));
    }

    #[test]
    fn float_position_validity_and_default() {
        let mons = [(0, 0, 1920, 1040)];
        assert!(point_on_any(100, 100, &mons));
        assert!(!point_on_any(-1500, 40, &mons), "副屏拔掉后回退默认位置");
        assert_eq!(
            float_default((0, 0, 1920, 1040), 340, 480, 1.0),
            (1556, 280)
        );
    }

    fn db() -> rusqlite::Connection {
        let conn = rusqlite::Connection::open_in_memory().unwrap();
        crate::db::schema::create_tables(&conn).unwrap();
        conn
    }

    #[test]
    fn items_cabinet_includes_children_and_tag_includes_descendants() {
        let conn = db();
        for (i, name) in ["a.txt", "b.txt", "c.txt"].iter().enumerate() {
            conn.execute(
                "INSERT INTO items (id, name, path, type) VALUES (?1, ?2, ?3, 'text')",
                rusqlite::params![i as i64 + 1, name, format!("D:\\{name}")],
            )
            .unwrap();
        }
        conn.execute_batch(
            "INSERT INTO cabinets (id, name, color) VALUES (1, '资料', '#000'), (2, '项目', '#000');
             UPDATE cabinets SET parent_id = 1 WHERE id = 2;
             INSERT INTO cabinet_items (cabinet_id, item_id) VALUES (1, 1), (2, 2);
             INSERT INTO tags (id, name, color) VALUES (10, '工作', '#000'), (11, '报告', '#000');
             INSERT INTO tag_relations (parent_id, child_id) VALUES (10, 11);
             INSERT INTO item_tags (item_id, tag_id) VALUES (3, 11);",
        )
        .unwrap();
        let cab = load_items(&conn, Some(PinSource::Cabinet(1))).unwrap();
        assert_eq!(cab.title.as_deref(), Some("资料"));
        let mut ids: Vec<i64> = cab.items.iter().map(|i| i.item.id).collect();
        ids.sort();
        assert_eq!(ids, vec![1, 2], "父柜含子柜成员");
        let child = load_items(&conn, Some(PinSource::Cabinet(2))).unwrap();
        assert_eq!(child.title.as_deref(), Some("资料 / 项目"));
        let tag = load_items(&conn, Some(PinSource::Tag(10))).unwrap();
        assert_eq!(
            tag.items.iter().map(|i| i.item.id).collect::<Vec<_>>(),
            vec![3]
        );
        let gone = load_items(&conn, Some(PinSource::Cabinet(99))).unwrap();
        assert!(gone.title.is_none() && gone.items.is_empty());
        assert!(validate_source(&conn, PinSource::Tag(10)).is_ok());
        assert!(validate_source(&conn, PinSource::Tag(99))
            .unwrap_err()
            .contains("标签不存在"));
    }
}
