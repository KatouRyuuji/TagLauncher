mod collect;
mod collect_forward;
pub mod lifecycle;
mod menu_delivery;
mod commands;
mod data_sync;
/// F18 托盘 / 全局快捷键 / 关闭行为（仅 GUI 使用）
mod desktop;
mod explorer_selection;
/// 钉住视图 / 边缘抽屉（复用快速窗 WebView）
mod pin;
mod pin_strip;
/// 探头文字（DirectWrite 灰度 AA → 预乘缓冲）
#[cfg(windows)]
mod handle_text;
mod quick;
mod quick_lifecycle;
mod quick_executor;
/// Win11 系统瞬态背景（DWMWA_SYSTEMBACKDROP_TYPE）
#[cfg(windows)]
mod dwm_backdrop;
/// 只读空闲诊断：HWND/WM_COPYDATA 触发 FrameId 关联快照（不重建 CDP、不改可见性）
#[cfg(windows)]
mod idle_diag;
pub mod search;
/// 资源管理器右键菜单 / 发送到（阶段③）
mod shell_clipboard;
pub mod shell_integration;
pub mod view;
/// Win11 一级右键菜单（未签名稀疏包，实验，默认关闭）
pub mod win11_menu;
// 集成测试（tests/ 目录把本 crate 当外部 rlib 使用）与 CLI 二进制（src/bin/tl.rs）
// 只能访问 pub 项，故将以下模块公开，使其 service/db/model/extension/cli 层可被直接调用。
// 仅放宽可见性，不改变任何业务逻辑。
pub mod cli;
pub mod db;
pub mod extensions;
pub mod models;
pub mod services;

pub use commands::*;
pub use db::Database;
// 桌面驻留命令（含 #[tauri::command] 生成的 __cmd__ 宏）需在 generate_handler! 处可见
use desktop::*;
// 快速搜索窗命令（阶段②）
use pin::{
    get_pin_settings, pin_collapse, pin_diag, pin_expand, pin_handle_chrome, pin_handle_color, pin_items, pin_state,
    set_pin_settings,
};
use quick::{quick_hide, quick_locate_in_main, quick_open, set_glass_dark};
// 收纳会话与右键菜单（阶段③）
use collect::{
    collect_finish, collect_session, collect_submit, get_collect_preference, set_collect_preference,
};
use shell_integration::{get_shell_integration, set_shell_integration};
use win11_menu::{get_win11_menu, set_win11_menu};
// 应用内「复制文件」/「打开方式…」与收纳剪贴板
use shell_clipboard::{clipboard_collect_candidates, copy_items_as_files, open_with_dialog};

use extensions::mod_loader;
use extensions::mod_registry::ModRegistry;
use services::path_service;
use services::settings_service;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::OnceLock;
use tauri::Manager;
use tauri_plugin_window_state::{StateFlags, WindowExt};

/// 将旧版数据库以一致快照方式迁移到新位置。
///
/// 旧库可能处于 WAL 模式且存在未 checkpoint 的 `-wal` 旁文件——仅复制主 `.db` 会丢失其中
/// 已提交但未合并的最新事务（经典 WAL 复制陷阱）。改用源库连接的 `VACUUM INTO` 产出单文件
/// 一致快照（含所有已提交改动、无旁文件依赖）。先清理目标及其 WAL/SHM 旁文件，既避免陈旧旁
/// 文件与新快照不匹配导致打开时数据错乱，也满足 `VACUUM INTO` 要求目标文件不存在。
fn migrate_legacy_db(src: &std::path::Path, dst: &std::path::Path) -> Result<(), String> {
    let dst_str = dst.to_string_lossy().to_string();
    for suffix in ["", "-wal", "-shm"] {
        let _ = std::fs::remove_file(format!("{}{}", dst_str, suffix));
    }
    // 优先 VACUUM INTO（一致快照，含未 checkpoint 的 WAL 数据）；以只读方式打开旧库，
    // 避免旧库位于只读位置（Program Files、只读盘）时因无法创建 -shm/-wal 而失败。
    let vacuum_result =
        rusqlite::Connection::open_with_flags(src, rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY)
            .and_then(|src_conn| {
                let target = dst_str.replace('\'', "''");
                src_conn.execute_batch(&format!("VACUUM INTO '{}'", target))
            });
    match vacuum_result {
        Ok(_) => Ok(()),
        Err(e) => {
            // 回退：只读打开/VACUUM 失败（如旧库带未 checkpoint 的 -wal，只读无法回放）
            // 时退回普通打开 + VACUUM；再不行用旧的 fs::copy 兜底（只需读权限）。
            log::warn!("[migrate] 只读 VACUUM INTO 失败({})，尝试读写打开后重试", e);
            let retry = rusqlite::Connection::open(src).and_then(|src_conn| {
                let target = dst_str.replace('\'', "''");
                src_conn.execute_batch(&format!("VACUUM INTO '{}'", target))
            });
            match retry {
                Ok(_) => Ok(()),
                Err(e2) => {
                    log::warn!("[migrate] VACUUM INTO 仍失败({})，回退 fs::copy", e2);
                    std::fs::copy(src, dst)
                        .map(|_| ())
                        .map_err(|e3| format!("迁移旧数据库失败 {:?} -> {:?}: {}", src, dst, e3))
                }
            }
        }
    }
}

/// 主窗口记住的状态：大小、位置与最大化
pub(crate) const WINDOW_STATE_FLAGS: StateFlags = StateFlags::SIZE
    .union(StateFlags::POSITION)
    .union(StateFlags::MAXIMIZED);

/// BUG-08：tauri.conf 的 minWidth/minHeight（800×600）在无边框窗口上作用于含不可见
/// 缩放边框的窗口矩形，内容区实际只有约 786×592。按当前 outer−inner 的边框差把最小值
/// 补到窗口矩形上，保证内容区（WebView 视口）不小于 800×600 逻辑像素。
pub const MIN_CONTENT_LOGICAL: (f64, f64) = (800.0, 600.0);

/// 由当前窗口外/内尺寸（物理像素）与缩放推出应设置的最小尺寸（物理像素）。
pub fn min_size_for_content(outer: (u32, u32), inner: (u32, u32), scale: f64) -> (u32, u32) {
    let border_w = outer.0.saturating_sub(inner.0);
    let border_h = outer.1.saturating_sub(inner.1);
    let scale = if scale.is_finite() && scale > 0.0 {
        scale
    } else {
        1.0
    };
    (
        (MIN_CONTENT_LOGICAL.0 * scale).ceil() as u32 + border_w,
        (MIN_CONTENT_LOGICAL.1 * scale).ceil() as u32 + border_h,
    )
}

#[cfg(windows)]
fn enforce_min_content_size(window: &tauri::WebviewWindow) {
    // 最大化/全屏时没有缩放边框，outer−inner 不代表还原态边框，跳过
    if window.is_maximized().unwrap_or(false) || window.is_fullscreen().unwrap_or(false) {
        return;
    }
    let (Ok(outer), Ok(inner), Ok(scale)) = (
        window.outer_size(),
        window.inner_size(),
        window.scale_factor(),
    ) else {
        return;
    };
    let (w, h) = min_size_for_content(
        (outer.width, outer.height),
        (inner.width, inner.height),
        scale,
    );
    let _ = window.set_min_size(Some(tauri::PhysicalSize::new(w, h)));
}

/// 把恢复后的主窗口限制在所在显示器的工作区（不含任务栏）内：内容区超出工作区时
/// 缩到工作区大小并居中。用于修正旧版本（tao 0.37.1，issue #45）每次重启累积撑大的
/// 尺寸，以及显示器分辨率 / 缩放变小后恢复出超出屏幕的窗口。
/// 调用时主窗口仍处于隐藏状态：current_monitor / outer_size / inner_size 均基于窗口矩形，
/// 隐藏时同样有效；取不到所在显示器时退回主显示器。
fn clamp_window_to_work_area(window: &tauri::WebviewWindow) {
    let monitor = match window.current_monitor() {
        Ok(Some(m)) => m,
        _ => match window.primary_monitor() {
            Ok(Some(m)) => m,
            _ => return,
        },
    };
    let work = *monitor.work_area();
    let (Ok(outer), Ok(inner)) = (window.outer_size(), window.inner_size()) else {
        return;
    };
    // 以内容区比较：Win11 无边框阴影窗口的外框含不可见的缩放边框，贴满屏幕的窗口
    // 外框本就略大于工作区，不应被误判
    if inner.width <= work.size.width && inner.height <= work.size.height {
        return;
    }
    let width = inner.width.min(work.size.width);
    let height = inner.height.min(work.size.height);
    let _ = window.set_size(tauri::PhysicalSize::new(width, height));
    // 外框 = 内容区 + 不可见边框；按外框尺寸在工作区内居中
    let frame_w = outer.width.saturating_sub(inner.width) as i32;
    let frame_h = outer.height.saturating_sub(inner.height) as i32;
    let x = work.position.x + (work.size.width as i32 - width as i32 - frame_w) / 2;
    let y = work.position.y + (work.size.height as i32 - height as i32 - frame_h) / 2;
    let _ = window.set_position(tauri::PhysicalPosition::new(x, y.max(work.position.y)));
}

#[cfg_attr(mobile, tauri::mobile_entry_point)]
pub fn run() {
    // 便携版清理入口 `--shell-integration remove`：在单实例转发之前处理并退出
    {
        let args: Vec<String> = std::env::args().skip(1).collect();
        if let Some(code) = shell_integration::handle_cli(&args) {
            std::process::exit(code);
        }
        if let Some(code) = win11_menu::handle_cli(&args) {
            std::process::exit(code);
        }
    }
    install_startup_failure_dialog();
    // 第二个实例（右键菜单 / 发送到 / 再次双击）由前台进程启动，持有前台权；单实例插件转发参数后
    // 它马上退出，真正 show 窗口的是首个实例。先把前台权让给任意进程，首个实例的 set_focus 才不被
    // Windows 前台锁拦下（只放行下一次 SetForegroundWindow，不常驻）。
    desktop::allow_foreground_handoff();
    // 右键多选每项一个进程：已有实例时在建运行时之前直接转发并退出（见 collect_forward.rs）
    {
        let args: Vec<String> = std::env::args().skip(1).collect();
        if collect_forward::is_collect_launch(&args) {
            menu_delivery::record_child_start(&args);
            match collect_forward::try_forward(&args) {
                // 窗口过程返回 1 只是 transport_ack（插件 callback 后无条件返回 1，dwData 不匹配也是 1）。
                // 发送失败不再退回插件（2.5.3 失败仍 exit 0）。merge_committed 另记，不改 tag/回执常量。
                collect_forward::ForwardOutcome::TransportAck => std::process::exit(0),
                collect_forward::ForwardOutcome::Undelivered => std::process::exit(2),
                collect_forward::ForwardOutcome::Skipped => {}
            }
        }
    }
    let app = tauri::Builder::default()
        // 须在单实例插件之前注册。tauri 2.12.3 `Builder::build` 先把 `self.state`
        // 交给 AppManager（app.rs:2425），再 `initialize_plugins`（app.rs:2607）。
        // 插件 initialize 里建接收窗时，try_state::<CollectState>() 已可取。
        .manage(collect::CollectState::default())
        // 须为首个插件：第二个实例在初始化其余部分前即退出，只把已有主窗口唤到前台
        // 第二个实例转发的参数按参数路由处理（--show 默认唤主窗，--background 不打扰）
        .plugin(tauri_plugin_single_instance::init(|app, args, _cwd| {
            desktop::handle_second_instance(app, &args);
        }))
        // 日志写入系统应用日志目录（Windows：%LOCALAPPDATA%\com.taglauncher.app\logs），
        // 单文件 5 MB，除当前文件外保留最近 5 份
        .plugin(
            tauri_plugin_log::Builder::new()
                .level(log::LevelFilter::Info)
                .max_file_size(5_000_000)
                .rotation_strategy(tauri_plugin_log::RotationStrategy::KeepSome(5))
                .timezone_strategy(tauri_plugin_log::TimezoneStrategy::UseLocal)
                .build(),
        )
        // 记住主窗口大小、位置与最大化（存于应用配置目录）；所在显示器已断开时由系统摆放。
        // 主窗口启动时隐藏，跳过插件的自动恢复：大小与位置在 setup 里恢复，
        // 最大化须等前端主题就绪后再恢复，否则 Windows 会提前显示窗口
        .plugin(
            tauri_plugin_window_state::Builder::new()
                .with_state_flags(WINDOW_STATE_FLAGS)
                .skip_initial_state("main")
                .build(),
        )
        .plugin(tauri_plugin_shell::init())
        .plugin(tauri_plugin_dialog::init())
        // F18：插件只提供注册能力；默认不注册任何键，用户在设置里启用后才由 desktop 模块注册
        .plugin(
            tauri_plugin_global_shortcut::Builder::new()
                // 按下时按快捷键查「动作 → 快捷键」表再分派，不写死某个动作
                .with_handler(|app, shortcut, event| {
                    if event.state() == tauri_plugin_global_shortcut::ShortcutState::Pressed {
                        desktop::on_shortcut_pressed(app, shortcut);
                    }
                })
                .build(),
        )
        // F18：关闭行为为「最小化到托盘」时拦截关闭、只隐藏主窗口；默认（退出）不拦截，保持旧行为
        .on_window_event(|window, event| {
            quick::note_ui_thread();
            // 主窗获焦：立即检测一次外部写入（tl 在后台改了库，切回来就能看到）
            if let tauri::WindowEvent::Focused(true) = event {
                if window.label() == "main" || window.label() == quick::QUICK_LABEL {
                    data_sync::poke();
                }
                // 主窗经任何路径重新显示并获焦（含前端 show）：确保 WebView2 恢复可见（幂等），并补跑隐藏期间跳过的周期对账
                if window.label() == "main" {
                    if let Some(w) = window.app_handle().get_webview_window("main") {
                        quick::set_controller_visible(&w, true);
                    }
                    services::reconcile_runtime::catch_up_if_due(window.app_handle());
                }
            }
            // 主窗在「最小化到托盘」开启时，经标题栏按钮 / 任务栏 / Win+↓ 最小化后立即隐藏到托盘（不占任务栏）
            if let tauri::WindowEvent::Resized(_) = event {
                if window.label() == "main"
                    && !lifecycle::is_shutting_down()
                    && window
                        .app_handle()
                        .try_state::<desktop::DesktopState>()
                        .is_some_and(|s| s.minimize_to_tray())
                    && window.is_visible().unwrap_or(false)
                    && window.is_minimized().unwrap_or(false)
                {
                    if let Some(w) = window.app_handle().get_webview_window("main") {
                        desktop::hide_main_to_tray(&w);
                    }
                }
            }
            // 快速搜索窗在日常使用中不真正关闭（Alt+F4 也只是收起），但进入应用退出或系统关机时必须直接放行销毁
            if let tauri::WindowEvent::CloseRequested { api, .. } = event {
                if window.label() == quick::QUICK_LABEL {
                    if lifecycle::should_prevent_window_close() {
                        api.prevent_close();
                        // 钉住视图表面上 Alt+F4 不关（在设置 / 托盘里关闭钉住视图）
                        if pin::surface() == pin::Surface::Search {
                            quick::hide(window.app_handle());
                        }
                    }
                    return;
                }
            }
            if let tauri::WindowEvent::CloseRequested { api, .. } = event {
                if window.label() == "main" {
                    if lifecycle::should_prevent_window_close()
                        && window
                            .app_handle()
                            .try_state::<desktop::DesktopState>()
                            .is_some_and(|s| s.close_to_tray())
                    {
                        api.prevent_close();
                        if let Some(w) = window.app_handle().get_webview_window("main") {
                            desktop::hide_main_to_tray(&w);
                        } else {
                            let _ = window.hide();
                        }
                    } else {
                        // 主窗口即将真正关闭退出：趁窗口尚未销毁先标记退出态并保存窗口几何状态
                        let _ = tauri_plugin_window_state::AppHandleExt::save_window_state(
                            window.app_handle(),
                            WINDOW_STATE_FLAGS,
                        );
                        lifecycle::begin_shutdown();
                    }
                }
            }
            // 隐藏快速窗仍在时也要请求退出，统一在 ExitRequested 收尾。
            if let tauri::WindowEvent::Destroyed = event {
                if window.label() == "main" {
                    lifecycle::begin_shutdown();
                    window.app_handle().exit(0);
                }
                // 完成通知接在 Builder 全局监听（窗口对外暴露前已安装）。
                // 不在 build() 之后再异步加 per-window Destroyed 监听。
                if window.label() == quick::QUICK_LABEL {
                    quick::notify_quick_destroyed();
                }
            }
        })
        .setup(|app| {
            quick::note_ui_thread();
            if lifecycle::is_shutting_down() {
                return Ok(());
            }
            #[cfg(windows)]
            crate::idle_diag::install(app.handle().clone());
            if let Some(window) = app.get_webview_window("main") {
                let _ = window.restore_state(StateFlags::SIZE | StateFlags::POSITION);
                clamp_window_to_work_area(&window);
                #[cfg(windows)]
                {
                    enforce_min_content_size(&window);
                    let w = window.clone();
                    window.on_window_event(move |e| {
                        if matches!(e, tauri::WindowEvent::ScaleFactorChanged { .. }) {
                            enforce_min_content_size(&w);
                        }
                    });
                }
            }
            let app_dir = app
                .path()
                .app_data_dir()
                .unwrap_or_else(|_| PathBuf::from("."));
            std::fs::create_dir_all(&app_dir).ok();
            let app_paths = path_service::resolve_app_paths(app.handle()).map_err(|e| std::io::Error::new(std::io::ErrorKind::InvalidData, e))?;
            let _ = STARTUP_SAVE_DIR.set(app_paths.save_dir.clone());
            app_paths.ensure_dirs().map_err(|e| {
                std::io::Error::new(std::io::ErrorKind::Other, e)
            })?;
            // BUG-18：asset 协议只放行应用自有目录，库内对象随列表下发增量放行
            crate::services::asset_scope::allow_app_paths(app.handle(), &app_paths);

            // 初始化数据库：数据落在 %LOCALAPPDATA%\TagLauncher\Save\（见 path_service）。
            // 若用户来自旧版本（exe 同级 Save/、老 AppData、Program Files MSI 等位置）
            // 首次启动时自动扫描所有历史可能位置，复制最新的健康 db 到当前数据目录
            // （原位置留底不删，历史备份随之一并复制，用户确认无误后可自行清理旧目录）。
            // 仅当当前 db 缺失或为未完成迁移残骸（schema_version=0）时才触发扫描；
            // 真损坏的库不在此覆盖——交给 Database::new 的 open_or_recover 走安全备份
            // 自愈（Backups 恢复 + .corrupt 留存现场），避免被陈旧 legacy 静默回退。
            let db_path = app_paths.save_dir.join("taglauncher.db");
            let db_state = probe_db(&db_path);
            let needs_legacy_scan = matches!(db_state, DbState::Missing | DbState::Debris);
            if needs_legacy_scan {
                if let Some(src) = find_legacy_db(&app_dir, &app_paths.root_dir) {
                    if src != db_path {
                        migrate_legacy_db(&src, &db_path).map_err(|e| {
                            std::io::Error::new(std::io::ErrorKind::Other, e)
                        })?;
                        // 历史备份随数据迁移：open_or_recover 自愈只认
                        // 当前数据目录 Backups/ 下的备份
                        if let (Some(src_save), Some(dst_save)) = (src.parent(), db_path.parent()) {
                            migrate_backups(src_save, dst_save);
                        }
                    }
                }
            }
            let database = Database::new(&db_path).map_err(|e| {
                // 库损坏且无安全备份可自愈时走到这里；若旧版本留底仍健康，
                // 在报错中给出可操作的恢复指引（复制旧 Save 内容到数据目录）。
                let hint = find_legacy_db(&app_dir, &app_paths.root_dir)
                    .and_then(|p| p.parent().map(|d| d.to_path_buf()))
                    .filter(|dir| *dir != app_paths.save_dir)
                    .map(|dir| {
                        format!(
                            "。检测到旧版本数据目录 {} 仍完好，可关闭应用后将其内容复制到数据目录 {} 再启动",
                            dir.display(),
                            app_paths.save_dir.display()
                        )
                    })
                    .unwrap_or_default();
                std::io::Error::new(
                    std::io::ErrorKind::Other,
                    format!("Failed to initialize database: {}{}", e, hint),
                )
            })?;

            // 初始化 Mod 注册表
            let registry = ModRegistry::new();
            let mods_dir = app_paths.mods_dir.clone();

            let (enabled_mods, enabled_mods_err) = {
                let conn = database.get_conn();
                settings_service::get_enabled_mods(&conn)
            };

            // enabled_mods 解析失败时记录错误，防止误禁所有 mod
            if let Some(err) = enabled_mods_err {
                registry.add_load_error("系统".to_string(), err);
            }

            let app_version = settings_service::get_app_version();
            let (mods, mod_errors) = mod_loader::discover_mods(&mods_dir);

            // 记录 manifest 解析失败的错误
            for err in mod_errors {
                registry.add_load_error(err.dir_name, err.error);
            }

            for (manifest, path) in mods {
                let enabled = enabled_mods.contains(&manifest.id);

                // 校验 min_app_version 和 max_app_version（与 import_mod 同一共用判定）
                let (is_compatible, incompatible_reason) =
                    mod_loader::check_app_version_compat(&manifest, app_version);

                registry.register(manifest, path, enabled, is_compatible, incompatible_reason);
            }

            // ── 依赖兼容性检查 ─────────────────────────────────────────────
            // 所有 mod 注册完成后，检查每个 mod 的 dependencies 和 load_after
            // 是否指向已存在且版本满足的 mod
            {
                let all_mods = registry.list_mods();
                let mod_map: std::collections::HashMap<String, crate::models::ModInfo> =
                    all_mods.iter().map(|m| (m.manifest.id.clone(), m.clone())).collect();

                for mod_info in &all_mods {
                    if !mod_info.is_compatible {
                        continue; // 已标记不兼容的跳过
                    }

                    let mut reasons: Vec<String> = Vec::new();

                    // 检查 dependencies
                    for (dep_id, required_ver) in &mod_info.manifest.dependencies {
                        match mod_map.get(dep_id) {
                            None => {
                                reasons.push(format!(
                                    "依赖 mod '{}' 不存在",
                                    dep_id
                                ));
                            }
                            Some(dep) if !dep.enabled => {
                                reasons.push(format!(
                                    "依赖 mod '{}' 未启用",
                                    dep_id
                                ));
                            }
                            Some(dep) if !mod_loader::semver_satisfies(&dep.manifest.version,
                                required_ver
                            ) => {
                                reasons.push(format!(
                                    "依赖 mod '{}' 版本不满足（需要 {}，实际 {}）",
                                    dep_id, required_ver, dep.manifest.version
                                ));
                            }
                            _ => {}
                        }
                    }

                    // 检查 load_after
                    for after_id in &mod_info.manifest.load_after {
                        if !mod_map.contains_key(after_id) {
                            reasons.push(format!(
                                "前置 mod '{}' 不存在",
                                after_id
                            ));
                        }
                    }

                    if !reasons.is_empty() {
                        registry.mark_incompatible(
                            &mod_info.manifest.id,
                            format!("依赖未满足：{}", reasons.join("；")),
                        );
                    }
                }
            }

            let verify_boot_db = database.skipped_boot_quick_check();
            app.manage(database);
            if lifecycle::is_shutting_down() {
                return Ok(());
            }
            if verify_boot_db {
                let verify_handle = app.handle().clone();
                std::thread::spawn(move || {
                    if !lifecycle::sleep_or_shutdown(std::time::Duration::from_secs(8))
                        || db::writes_frozen()
                    {
                        return;
                    }
                    let db = verify_handle.state::<Database>();
                    if let Err(e) = db.verify_quick_check_readonly() {
                        log::error!("[db] 冷启动后置完整性复核未通过: {e}");
                        db.mark_corrupted();
                    }
                });
            }
            app.manage(services::search_index::SearchIndex::default());
            data_sync::start(app.handle());
            app.manage(registry);
            collect::flush_pending(app.handle());
            desktop::init(app.handle(), desktop::parse_launch_args(std::env::args().skip(1)));
            // 设置里开了 Win11 一级菜单：升级/挪目录后后台补注册（关着时不做任何事）
            win11_menu::reconcile_on_startup(app.handle().clone());
            // 由右键菜单/发送到启动的首个实例：后台启动（不显示主窗），只弹快速窗收纳
            if let Some(paths) = collect::collect_args(std::env::args().skip(1)) {
                let argv: Vec<String> = std::env::args().skip(1).collect();
                let req = menu_delivery::request_id_from_args(&argv);
                let receipt = collect::submit(app.handle(), paths, req.as_deref());
                menu_delivery::record_merge(req.as_deref(), &receipt);
            }
            app.manage(services::watch_runtime::FolderWatchHub::new());
            app.manage(services::reconcile_runtime::ReconcileScheduler::new());
            let handle = app.handle().clone();
            handle
                .state::<services::watch_runtime::FolderWatchHub>()
                .reload(&handle);

            // 对账解耦：启动后 2s 首跑（避开首屏），之后 60s 周期节流
            {
                let first = app.handle().clone();
                std::thread::spawn(move || {
                    if lifecycle::sleep_or_shutdown(std::time::Duration::from_secs(2))
                        && !db::writes_frozen()
                    {
                        services::reconcile_runtime::request_reconcile(&first, true);
                    }
                });
                services::reconcile_runtime::spawn_periodic(&app.handle());
            }

            // 自动本地备份：启动 10s 后检查，距上次自动备份满 24h 才写入，并按上限清理旧备份
            {
                let auto = app.handle().clone();
                let backups_dir = app_paths.save_dir.join("Backups");
                std::thread::spawn(move || {
                    if !lifecycle::sleep_or_shutdown(std::time::Duration::from_secs(10))
                        || db::writes_frozen()
                    {
                        return;
                    }
                    let db = auto.state::<Database>();
                    if let Err(e) = commands::data_commands::run_auto_backup(&db, &backups_dir) {
                        log::error!("[backup] 自动备份失败: {e}");
                    }
                });
            }

            STARTUP_DONE.store(true, Ordering::SeqCst);
            Ok(())
        })
        .invoke_handler(lifecycle::guard_commands(tauri::generate_handler![
            // 桌面驻留（F18）
            get_desktop_settings,
            get_launch_mode,
            wake_data_sync,
            // 快速搜索窗（阶段②）
            quick_open,
            quick_hide,
            set_glass_dark,
            quick_locate_in_main,
            // 收纳与右键菜单（阶段③）
            collect_session,
            collect_finish,
            get_collect_preference,
            set_collect_preference,
            get_shell_integration,
            get_win11_menu,
            copy_items_as_files,
            clipboard_collect_candidates,
            collect_submit,
            open_with_dialog,
            set_shell_integration,
            set_win11_menu,
            set_hotkey,
            set_close_action,
            set_minimize_to_tray,
            set_autostart,
            set_hotkey_ignore_fullscreen,
            set_quick_options,
            get_pin_settings,
            set_pin_settings,
            pin_state,
            pin_diag,
            pin_items,
            pin_expand,
            pin_collapse,
            pin_handle_color,
            pin_handle_chrome,
            // 项目 CRUD
            add_item,
            add_items,
            classify_import_paths,
            expand_folder_import,
            get_folder_watch_status,
            set_folder_watch_master,
            set_folder_watch,
            list_ignored_paths,
            restore_ignored_paths,
            remove_item,
            remove_items,
            remove_items_and_files,
            set_many_item_tags,
            update_item_icon,
            get_items,
            reconcile_items,
            get_item,
            get_item_visual,
            clear_icon_none_markers,
            get_items_by_ids,
            get_object_file_info,
            list_object_directory,
            open_object_path,
            get_audio_preview,
            // 标签管理
            get_tags,
            add_tag,
            update_tag,
            remove_tag,
            reorder_tags,
            set_item_tags,
            get_tag_relations,
            add_tag_relation,
            move_tag_parent,
            remove_tag_relation,
            recolor_tags_and_cabinets,
            // 搜索
            search_items,
            quick_search,
            search_warm,
            search_index_stats,
            view_query,
            library_stats,
            view_typeahead,
            get_items_page,
            browse_target,
            // 启动/打开
            launch_item,
            open_in_explorer,
            open_in_explorer_by_id,
            // 收藏
            toggle_favorite,
            set_item_note,
            set_item_alias,
            rename_items,
            rebind_item,
            set_favorites,
            clear_recent_items,
            // 跨盘符兜底找回
            relocate_missing,
            confirm_signature_relocations,
            cancel_relocate,
            // 文件柜
            get_cabinets,
            add_cabinet,
            update_cabinet,
            remove_cabinet,
            reorder_cabinets,
            set_cabinet_folder,
            set_cabinet_parent,
            add_item_to_cabinet,
            remove_item_from_cabinet,
            add_items_to_cabinet,
            remove_items_from_cabinet,
            get_cabinet_items,
            get_cabinet_item_counts,
            // 同义词
            read_synonyms,
            // 设置
            get_app_version,
            get_cli_integration_info,
            get_current_theme,
            set_current_theme,
            get_setting,
            set_setting,
            check_version_migration,
            // 数据目录 / 导入导出备份
            get_data_directory_info,
            set_data_directory,
            reset_data_directory,
            backup_data,
            export_data,
            import_data,
            restart_app,
            // WebDAV 云同步
            sync_get_config,
            sync_set_config,
            sync_clear_password,
            sync_test_connection,
            sync_list_backups,
            sync_backup_now,
            sync_restore,
            // 在线更新检查
            update_check,
            // AI 自动打标
            ai_get_config,
            ai_set_config,
            ai_clear_api_key,
            ai_test_connection,
            ai_suggest_tags,
            get_custom_themes,
            get_theme_directory_info,
            install_theme_file,
            export_theme_file,
            // Mod 网络原语
            net_fetch,
            // Mod
            get_mods,
            get_mod_load_errors,
            get_mod_content,
            get_mod_dir,
            enable_mod,
            disable_mod,
            delete_mod,
            get_mod_install_state,
            mark_mod_version,
            mod_kv_get,
            mod_kv_set,
            mod_kv_remove,
            mod_records_list,
            mod_record_put,
            mod_record_remove,
            // Mod FS
            read_mod_file,
            read_mod_file_bytes,
            write_mod_file,
            write_mod_file_bytes,
            list_mod_files,
            remove_mod_file,
            // Mod Import/Export
            import_mod,
            export_mod,
        ]))
        .build(tauri::generate_context!())
        .expect("error while running tauri application");
    // Tao 消息窗已存在，主 WebView 的创建和 setup 尚未开始。
    lifecycle::install_os_session_guard(app.handle().clone());
    app.run(|app, event| match event {
        #[cfg(target_os = "macos")]
        tauri::RunEvent::Reopen {
            has_visible_windows,
            ..
        } => {
            // 钉住面板或 macOS 68×148 边缘抽屉触发条常驻可见时 has_visible_windows 为 true，
            // 但主窗可能已隐藏至菜单栏或最小化至程序坞——此时点击 Dock 图标仍须唤出主窗口。
            let main_visible = app
                .get_webview_window("main")
                .is_some_and(|w| w.is_visible().unwrap_or(false) && !w.is_minimized().unwrap_or(false));
            if should_reopen_main_on_dock_click(has_visible_windows, main_visible) {
                desktop::show_main_window(app);
            }
        }
        tauri::RunEvent::ExitRequested { code, api, .. } => {
            let reason = if code == Some(tauri::RESTART_EXIT_CODE) {
                lifecycle::ShutdownReason::Restart
            } else if lifecycle::defer_normal_exit(app, code.unwrap_or(0)) {
                api.prevent_exit();
                return;
            } else {
                lifecycle::ShutdownReason::NormalExit
            };
            lifecycle::shutdown_gracefully(app, reason);
        }
        tauri::RunEvent::Exit => {
            lifecycle::shutdown_gracefully(app, lifecycle::ShutdownReason::NormalExit);
        }
        _ => {}
    });
}

/// macOS 点击程序坞图标时是否应唤出主窗口：无任何可见窗口，或主窗口当前隐藏/最小化时均唤出。
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
pub(crate) const fn should_reopen_main_on_dock_click(
    has_visible_windows: bool,
    main_visible_unminimized: bool,
) -> bool {
    !has_visible_windows || !main_visible_unminimized
}

/// 设置「退出时清除最近使用」开启时，在正常退出或系统关机时清除。
pub(crate) fn clear_recent_on_exit(conn: &rusqlite::Connection) {
    let enabled =
        settings_service::get_setting(conn, services::item_service::CLEAR_RECENT_ON_EXIT_KEY)
            .is_some_and(|v| v == "1");
    if enabled {
        if let Err(e) = services::item_service::clear_recent(conn) {
            log::warn!("退出时清除最近使用失败：{e}");
        }
    }
}

/// setup 走完前置为 true；此前的 panic（setup 返回错误、WebView2 缺失等）视为启动失败。
static STARTUP_DONE: AtomicBool = AtomicBool::new(false);
/// 启动失败弹窗里展示的数据目录，setup 解析出路径后写入。
static STARTUP_SAVE_DIR: OnceLock<PathBuf> = OnceLock::new();

/// 发布版无控制台，启动失败的 panic 只写 stderr 时用户只会看到「点了没反应」。
/// 在默认 panic 输出之后，用系统原生对话框展示原因与数据目录；启动完成后的 panic 不弹窗。
fn install_startup_failure_dialog() {
    let default_hook = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        default_hook(info);
        let location = info
            .location()
            .map(|l| format!(" ({}:{})", l.file(), l.line()))
            .unwrap_or_default();
        log::error!("[panic] {}{}", panic_reason(info.payload()), location);
        if STARTUP_DONE.load(Ordering::SeqCst) {
            return;
        }
        show_fatal_dialog(&startup_failure_text(
            &panic_reason(info.payload()),
            STARTUP_SAVE_DIR.get(),
        ));
    }));
}

fn panic_reason(payload: &(dyn std::any::Any + Send)) -> String {
    payload
        .downcast_ref::<&str>()
        .map(|s| s.to_string())
        .or_else(|| payload.downcast_ref::<String>().cloned())
        .unwrap_or_else(|| "未知错误".to_string())
}

fn startup_failure_text(reason: &str, save_dir: Option<&PathBuf>) -> String {
    let mut text = format!("TagLauncher 启动失败：\n\n{reason}");
    if let Some(dir) = save_dir {
        text.push_str(&format!("\n\n数据目录：{}", dir.display()));
    }
    text
}

#[cfg(windows)]
fn show_fatal_dialog(text: &str) {
    use windows_sys::Win32::UI::WindowsAndMessaging::{MessageBoxW, MB_ICONERROR, MB_OK};
    let wide = |s: &str| {
        s.encode_utf16()
            .chain(std::iter::once(0))
            .collect::<Vec<u16>>()
    };
    let (text, title) = (wide(text), wide("TagLauncher"));
    unsafe {
        MessageBoxW(
            std::ptr::null_mut(),
            text.as_ptr(),
            title.as_ptr(),
            MB_OK | MB_ICONERROR,
        );
    }
}

#[cfg(target_os = "macos")]
fn show_fatal_dialog(text: &str) {
    const SCRIPT: &str = r#"on run argv
    display alert "TagLauncher" message (item 1 of argv) as critical buttons {"确定"} default button "确定"
end run"#;
    let _ = std::process::Command::new("/usr/bin/osascript")
        .args(["-e", SCRIPT, "--", text])
        .status();
}

#[cfg(all(not(windows), not(target_os = "macos")))]
fn show_fatal_dialog(_text: &str) {}

/// 扫描所有可能存放旧版本数据库的位置，返回最近修改的**健康**库。
/// 涵盖：exe 同级 Save/（v1.0~1.7.4 的默认位置）、老 AppData roaming 位置、
/// MSI per-machine 安装位置（Program Files / Program Files (x86)）。
/// 只迁移健康库：候选为残骸/损坏时跳过，避免把坏库复制到新位置，
/// 也避免候选恰为 db_path 自身残骸时遮蔽其他位置的健康旧库。
fn find_legacy_db(app_data_dir: &PathBuf, root_dir: &PathBuf) -> Option<PathBuf> {
    let mut candidates: Vec<PathBuf> = Vec::new();

    // 1. exe 同级 Save/（v1.0~1.7.4 默认位置；升级后数据由此自动复制到用户目录）
    candidates.push(root_dir.join("Save").join("taglauncher.db"));

    // 2. 老 AppData roaming 位置（v1.0.x 之前的默认位置）
    candidates.push(app_data_dir.join("taglauncher.db"));

    // 3. MSI per-machine 安装位置（Program Files\TagLauncher\Save\）
    // 64 位进程下 ProgramFiles 已指向真实 Program Files; ProgramFiles(x86) 用于兼容
    // 32 位安装残留。无需检查 ProgramW6432（在 64 位进程中与 ProgramFiles 重复）。
    for env_key in ["ProgramFiles", "ProgramFiles(x86)"] {
        if let Ok(pf) = std::env::var(env_key) {
            candidates.push(
                PathBuf::from(pf)
                    .join("TagLauncher")
                    .join("Save")
                    .join("taglauncher.db"),
            );
        }
    }

    candidates
        .into_iter()
        .filter(|p| matches!(probe_db(p), DbState::Healthy))
        .max_by_key(|p| std::fs::metadata(p).and_then(|m| m.modified()).ok())
}

/// 迁移时把旧位置 Backups/ 的历史备份一并复制到新位置（同名文件已存在则跳过，
/// 保留现有）。备份是 open_or_recover 自愈的唯一料源；失败仅记录不阻断启动。
fn migrate_backups(src_save_dir: &std::path::Path, dst_save_dir: &std::path::Path) {
    let src_backups = src_save_dir.join("Backups");
    let entries = match std::fs::read_dir(&src_backups) {
        Ok(e) => e,
        Err(_) => return,
    };
    let dst_backups = dst_save_dir.join("Backups");
    if let Err(e) = std::fs::create_dir_all(&dst_backups) {
        log::warn!(
            "[migrate] 创建备份目录 {:?} 失败({})，跳过历史备份迁移",
            dst_backups,
            e
        );
        return;
    }
    for entry in entries.flatten() {
        let from = entry.path();
        if !from.is_file() {
            continue;
        }
        let to = dst_backups.join(entry.file_name());
        if to.exists() {
            continue;
        }
        if let Err(e) = std::fs::copy(&from, &to) {
            log::warn!("[migrate] 历史备份 {:?} 复制失败: {}", from, e);
        }
    }
}

/// 数据库状态探测（决定启动时走哪条路径）。
#[derive(Debug, PartialEq)]
enum DbState {
    /// 文件不存在 → 触发 legacy 迁移扫描
    Missing,
    /// schema_version > 0 → 直接使用
    Healthy,
    /// 能打开但没有 app_meta 或 schema_version=0 → 未完成迁移的残骸，可被 legacy 覆盖
    Debris,
    /// 打不开或连 sqlite_master 都查询失败 → 真损坏。不做 legacy 覆盖（那会静默回退
    /// 到数月前的旧快照并毁掉现场），交给 open_or_recover 走安全备份自愈
    Corrupt,
}

fn probe_db(db_path: &std::path::Path) -> DbState {
    if !db_path.exists() {
        return DbState::Missing;
    }
    let conn = match rusqlite::Connection::open(db_path) {
        Ok(c) => c,
        Err(_) => return DbState::Corrupt,
    };
    // 垃圾字节/截断文件 open 也能成功（SQLite 延迟读），sqlite_master 查询才现形
    let has_meta = conn.query_row(
        "SELECT COUNT(*) FROM sqlite_master WHERE type='table' AND name='app_meta'",
        [],
        |r| r.get::<_, i64>(0),
    );
    match has_meta {
        Err(_) => DbState::Corrupt,
        Ok(0) => DbState::Debris,
        Ok(_) => {
            // 版本查询的 Err 不能折叠为 0：sqlite_master 可读而 app_meta 数据页损坏
            // 时此处报 Err——那是真损坏（Corrupt），误判 Debris 会被 legacy 静默覆盖。
            match conn.query_row(
                "SELECT CAST(value AS INTEGER) FROM app_meta WHERE key='schema_version'",
                [],
                |r| r.get::<_, u32>(0),
            ) {
                Ok(version) if version > 0 => DbState::Healthy,
                // 表在但无版本行（建表后迁移中断的残骸）：可覆盖
                Ok(_) | Err(rusqlite::Error::QueryReturnedNoRows) => DbState::Debris,
                Err(_) => DbState::Corrupt,
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn panic_reason_reads_str_and_string_payloads() {
        let s: Box<dyn std::any::Any + Send> = Box::new("Failed to setup app: x");
        assert_eq!(panic_reason(s.as_ref()), "Failed to setup app: x");
        let owned: Box<dyn std::any::Any + Send> = Box::new(String::from("boom"));
        assert_eq!(panic_reason(owned.as_ref()), "boom");
        let other: Box<dyn std::any::Any + Send> = Box::new(42u8);
        assert_eq!(panic_reason(other.as_ref()), "未知错误");
    }

    #[test]
    fn startup_failure_text_includes_save_dir_when_known() {
        let dir = PathBuf::from(r"C:\Data\Save");
        let text = startup_failure_text("db error", Some(&dir));
        assert!(text.contains("db error"));
        assert!(text.contains(r"C:\Data\Save"));
        assert!(!startup_failure_text("db error", None).contains("数据目录"));
    }
    use std::path::Path;

    fn seed_healthy_db(path: &Path) {
        let db = crate::Database::new(path).expect("seed healthy db");
        drop(db);
    }

    fn cleanup(base: &Path) {
        let _ = std::fs::remove_dir_all(base);
    }

    /// find_legacy_db 候选必须覆盖 exe 同级 Save/（v1.0~1.7.4 默认位置）：
    /// 旧版便携/安装用户升级到用户目录数据模型后，数据由该候选被发现并复制。
    #[test]
    fn find_legacy_db_discovers_exe_side_save() {
        let base = std::env::temp_dir().join(format!("tl_legacy_{}", std::process::id()));
        cleanup(&base);
        let root = base.join("root");
        let roaming = base.join("roaming");
        std::fs::create_dir_all(root.join("Save")).unwrap();
        std::fs::create_dir_all(&roaming).unwrap();
        let exe_side = root.join("Save").join("taglauncher.db");
        seed_healthy_db(&exe_side);

        assert_eq!(find_legacy_db(&roaming, &root), Some(exe_side));

        cleanup(&base);
    }

    /// 不健康候选（损坏字节文件）不参与迁移：避免把坏库复制到新位置。
    #[test]
    fn find_legacy_db_skips_corrupt_candidates() {
        let base = std::env::temp_dir().join(format!("tl_legacy_corrupt_{}", std::process::id()));
        cleanup(&base);
        let root = base.join("root");
        let roaming = base.join("roaming");
        std::fs::create_dir_all(root.join("Save")).unwrap();
        std::fs::create_dir_all(&roaming).unwrap();
        std::fs::write(root.join("Save").join("taglauncher.db"), b"junk").unwrap();

        assert_eq!(find_legacy_db(&roaming, &root), None);

        cleanup(&base);
    }

    /// probe_db 三态：缺失 / 垃圾字节损坏 / 空库残骸 / 正常健康。
    #[test]
    fn probe_db_distinguishes_missing_corrupt_debris_healthy() {
        let base = std::env::temp_dir().join(format!("tl_probe_{}", std::process::id()));
        cleanup(&base);
        std::fs::create_dir_all(&base).unwrap();

        let missing = base.join("missing.db");
        assert_eq!(probe_db(&missing), DbState::Missing);

        let corrupt = base.join("corrupt.db");
        std::fs::write(&corrupt, b"not a sqlite database at all").unwrap();
        assert_eq!(probe_db(&corrupt), DbState::Corrupt);

        let debris = base.join("debris.db");
        rusqlite::Connection::open(&debris).unwrap(); // 空库：无 app_meta
        assert_eq!(probe_db(&debris), DbState::Debris);

        let healthy = base.join("healthy.db");
        seed_healthy_db(&healthy);
        assert_eq!(probe_db(&healthy), DbState::Healthy);

        cleanup(&base);
    }

    /// 残骸细分：app_meta 表存在但无版本行（建表后迁移中断）→ Debris；
    /// app_meta 数据页损坏但 sqlite_master 可读（中间页损坏）→ Corrupt，
    /// 绝不能误判 Debris 而被 legacy 覆盖回退。
    #[test]
    fn probe_db_distinguishes_debris_from_mid_page_corruption() {
        let base = std::env::temp_dir().join(format!("tl_probe_mid_{}", std::process::id()));
        cleanup(&base);
        std::fs::create_dir_all(&base).unwrap();

        // 残骸：有 app_meta 表、无 schema_version 行
        let debris = base.join("debris_no_version.db");
        {
            let conn = rusqlite::Connection::open(&debris).unwrap();
            conn.execute_batch(
                "CREATE TABLE app_meta (key TEXT PRIMARY KEY, value TEXT NOT NULL);",
            )
            .unwrap();
        }
        assert_eq!(probe_db(&debris), DbState::Debris);

        // 中间页损坏：seed 健康库 → 查出 app_meta 根页号 → 填零该页（保持文件长度，
        // sqlite_master 页不动）→ 版本查询必报损坏 → Corrupt
        let corrupt = base.join("mid_corrupt.db");
        seed_healthy_db(&corrupt);
        let app_meta_root = {
            let conn = rusqlite::Connection::open(&corrupt).unwrap();
            let page_size: i64 = conn
                .query_row("PRAGMA page_size", [], |r| r.get(0))
                .unwrap();
            let root_page: i64 = conn
                .query_row(
                    "SELECT rootpage FROM sqlite_master WHERE name='app_meta'",
                    [],
                    |r| r.get(0),
                )
                .unwrap();
            drop(conn);
            (root_page, page_size)
        };
        let (root_page, page_size) = app_meta_root;
        {
            use std::io::{Seek, SeekFrom, Write};
            let mut f = std::fs::OpenOptions::new()
                .read(true)
                .write(true)
                .open(&corrupt)
                .unwrap();
            f.seek(SeekFrom::Start(((root_page - 1) * page_size) as u64))
                .unwrap();
            f.write_all(&vec![0u8; page_size as usize]).unwrap();
        }
        assert_eq!(probe_db(&corrupt), DbState::Corrupt);

        cleanup(&base);
    }

    /// migrate_legacy_db 主路径：VACUUM INTO 一致快照复制数据，
    /// 并清理目标处残留的 WAL/SHM 旁文件（防止陈旧旁文件与新快照不匹配）。
    #[test]
    fn migrate_legacy_db_copies_data_and_clears_stale_sidecars() {
        let base = std::env::temp_dir().join(format!("tl_migrate_{}", std::process::id()));
        cleanup(&base);
        std::fs::create_dir_all(&base).unwrap();
        let src = base.join("src.db");
        let dst = base.join("dst.db");

        // 播种源库数据
        {
            let db = crate::Database::new(&src).expect("seed src");
            db.get_conn()
                .execute("INSERT INTO items (name, path, type) VALUES ('migrated', 'D:\\\\m.exe', 'exe')", [])
                .unwrap();
        }
        // 目标处放残骸：既有文件 + 陈旧 WAL 旁文件
        std::fs::write(&dst, b"leftover").unwrap();
        let dst_wal = format!("{}-wal", dst.to_string_lossy());
        std::fs::write(&dst_wal, b"stale wal").unwrap();

        migrate_legacy_db(&src, &dst).expect("migrate");

        assert!(!Path::new(&dst_wal).exists(), "陈旧 WAL 旁文件应被清理");
        let conn = rusqlite::Connection::open(&dst).unwrap();
        let name: String = conn
            .query_row("SELECT name FROM items", [], |r| r.get(0))
            .unwrap();
        assert_eq!(name, "migrated");

        cleanup(&base);
    }
}

#[cfg(test)]
mod min_size_tests {
    use super::min_size_for_content;

    #[test]
    fn bug08_min_size_adds_invisible_border() {
        // 实测：800×600 窗口矩形 → 786×592 内容区（左右 7px、底 8px 不可见边框）
        assert_eq!(
            min_size_for_content((800, 600), (786, 592), 1.0),
            (814, 608)
        );
        // 150% 缩放：内容区 1200×900 物理像素 + 边框
        assert_eq!(
            min_size_for_content((1221, 912), (1200, 900), 1.5),
            (1221, 912)
        );
        // 无边框差（或取值异常）时退回 800×600
        assert_eq!(
            min_size_for_content((900, 700), (900, 700), 1.0),
            (800, 600)
        );
        assert_eq!(
            min_size_for_content((10, 10), (20, 20), f64::NAN),
            (800, 600)
        );
    }

    #[test]
    fn dock_reopen_restores_main_even_when_pin_or_drawer_window_is_visible() {
        use super::should_reopen_main_on_dock_click;
        // 没有任何可见窗口 → 唤出主窗
        assert!(should_reopen_main_on_dock_click(false, false));
        // quick（钉住面板/边缘抽屉）可见但 main 隐藏或最小化 → 仍须唤出主窗
        assert!(should_reopen_main_on_dock_click(true, false));
        // main 已正常显示在前台 → 不重复抢焦点重置
        assert!(!should_reopen_main_on_dock_click(true, true));
    }
}
