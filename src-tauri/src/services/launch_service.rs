use crate::services::item_service;
use rusqlite::Connection;
use std::path::Path;

/// 规范化交给 Windows Shell 的路径：URL 原样保留；本地/UNC 路径剥除 `\\?\` / `\\?\UNC\`
/// 扩展前缀、统一反斜杠；裸盘符 `X:` 补成根目录 `X:\`，其余路径去掉多余尾部反斜杠
/// （避免回退命令行引号拼接 `\"` 转义异常与 Win32 Shell 对 `\\?\` / `/` 的兼容问题）。
#[cfg_attr(not(target_os = "windows"), allow(dead_code))]
fn normalize_windows_shell_path(path: &str) -> String {
    let trimmed = path.trim();
    if trimmed.contains("://") {
        return trimmed.to_string();
    }
    let normalized = item_service::normalize_user_path(trimmed).replace('/', "\\");
    let stripped = normalized.trim_end_matches('\\');
    if stripped.is_empty() {
        return String::new();
    }
    let bytes = stripped.as_bytes();
    if bytes.len() == 2 && bytes[0].is_ascii_alphabetic() && bytes[1] == b':' {
        format!("{stripped}\\")
    } else {
        stripped.to_string()
    }
}

#[cfg(target_os = "windows")]
fn to_wide_null(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

/// 在 STA COM 环境中执行 Windows Shell 调用（Win10/11 UWP `DelegateExecute` 与部分 Shell 扩展依赖 STA）。
/// 若当前工作线程已被其他代码初始化为 MTA（`RPC_E_CHANGED_MODE`），转至临时干净 STA 线程执行。
#[cfg(target_os = "windows")]
fn with_sta_com<R: Send + 'static>(f: impl FnOnce() -> R + Send + 'static) -> Result<R, String> {
    use windows_sys::Win32::Foundation::RPC_E_CHANGED_MODE;
    use windows_sys::Win32::System::Com::{
        CoInitializeEx, CoUninitialize, COINIT_APARTMENTTHREADED, COINIT_DISABLE_OLE1DDE,
    };

    struct ComGuard;
    impl Drop for ComGuard {
        fn drop(&mut self) {
            unsafe { CoUninitialize() };
        }
    }

    let flags = (COINIT_APARTMENTTHREADED | COINIT_DISABLE_OLE1DDE) as u32;
    let hr = unsafe { CoInitializeEx(std::ptr::null(), flags) };
    if hr == RPC_E_CHANGED_MODE {
        let handle = std::thread::Builder::new()
            .name("tl-shell-sta".into())
            .spawn(move || {
                let inner_hr = unsafe { CoInitializeEx(std::ptr::null(), flags) };
                let _guard = (inner_hr >= 0).then_some(ComGuard);
                f()
            })
            .map_err(|e| format!("无法创建 STA 线程执行打开操作：{e}"))?;
        return handle
            .join()
            .map_err(|_| "打开操作线程异常中止".to_string());
    }
    let _guard = (hr >= 0).then_some(ComGuard);
    Ok(f())
}

#[cfg(target_os = "windows")]
fn shell_execute_ex(
    file: &[u16],
    verb: Option<&[u16]>,
    dir: Option<&[u16]>,
) -> Result<(), u32> {
    use windows_sys::Win32::Foundation::GetLastError;
    use windows_sys::Win32::UI::Shell::{
        ShellExecuteExW, SEE_MASK_FLAG_NO_UI, SEE_MASK_NOASYNC, SHELLEXECUTEINFOW,
    };
    use windows_sys::Win32::UI::WindowsAndMessaging::SW_SHOWNORMAL;

    let mut sei: SHELLEXECUTEINFOW = unsafe { std::mem::zeroed() };
    sei.cbSize = std::mem::size_of::<SHELLEXECUTEINFOW>() as u32;
    // SEE_MASK_NOASYNC：确保后台线程反初始化 COM 前完成异步 DelegateExecute 激活；
    // SEE_MASK_FLAG_NO_UI：失败时不弹阻塞式系统错误框（UAC 提权弹窗不受此标志抑制），统一由应用返回可读错误。
    sei.fMask = SEE_MASK_NOASYNC | SEE_MASK_FLAG_NO_UI;
    sei.lpVerb = verb.map_or(std::ptr::null(), |v| v.as_ptr());
    sei.lpFile = file.as_ptr();
    sei.lpDirectory = dir.map_or(std::ptr::null(), |d| d.as_ptr());
    sei.nShow = SW_SHOWNORMAL;

    if unsafe { ShellExecuteExW(&mut sei) } != 0 {
        Ok(())
    } else {
        let code = unsafe { GetLastError() };
        Err(if code != 0 {
            code
        } else {
            sei.hInstApp as isize as u32
        })
    }
}

#[cfg(target_os = "windows")]
fn format_win_shell_error(code: u32) -> String {
    match code {
        1223 => "已取消打开操作（错误码 1223）".to_string(),
        1155 | 31 => format!("此文件类型没有关联的默认打开程序（错误码 {code}）"),
        2 | 3 => format!("找不到目标文件或路径（错误码 {code}）"),
        5 => "没有权限打开目标对象（错误码 5）".to_string(),
        _ => format!("无法打开对象（ShellExecute 错误码 {code}）"),
    }
}

/// 用系统关联程序打开文件/文件夹/URL：在 STA COM 环境下以单个宽字符串调用 Win32
/// `ShellExecuteExW`（不经 `cmd.exe`，从根上杜绝 shell 元字符注入）。
/// 优先传默认动词（`NULL`，与资源管理器双击一致），仅在无默认关联/DDE 失败时回退 `"open"`。
#[cfg(target_os = "windows")]
fn shell_open(path: &str) -> Result<(), String> {
    let normalized = normalize_windows_shell_path(path);
    if normalized.is_empty() {
        return Err("路径不能为空".to_string());
    }
    if !normalized.contains("://")
        && item_service::path_presence(&normalized) == item_service::PathPresence::Absent
    {
        return Err("找不到目标文件或路径（可能已被移动或删除）".to_string());
    }
    // 工作目录 = 目标文件所在目录（与资源管理器双击一致）；传 null 会继承
    // TagLauncher 自身的 cwd，依赖相对路径读配置/资源的程序会找不到文件。
    let dir = launch_working_dir(&normalized);

    with_sta_com(move || {
        let file = to_wide_null(&normalized);
        let dir_wide = dir.as_deref().map(to_wide_null);
        match shell_execute_ex(&file, None, dir_wide.as_deref()) {
            Ok(()) => Ok(()),
            // ERROR_NO_ASSOCIATION (1155) / ERROR_DDE_FAIL (1156) / SE_ERR_NOASSOC (31)
            Err(code @ (1155 | 1156 | 31)) => {
                let open_verb = to_wide_null("open");
                shell_execute_ex(&file, Some(&open_verb), dir_wide.as_deref())
                    .map_err(|_| format_win_shell_error(code))
            }
            Err(code) => Err(format_win_shell_error(code)),
        }
    })?
}

/// Windows 端打开指定目录内部：优先经 STA COM `ShellExecuteExW("explore")`，
/// 避免 `explorer.exe` 命令行把含逗号/空格的路径拆错；失败回退 `explorer.exe`。
#[cfg(target_os = "windows")]
fn open_dir_in_explorer_win(dir: &str) -> Result<(), String> {
    let owned = dir.to_string();
    let shell_res = with_sta_com(move || {
        let wide_dir = to_wide_null(&owned);
        let explore_verb = to_wide_null("explore");
        shell_execute_ex(&wide_dir, Some(&explore_verb), None)
            .or_else(|_| shell_execute_ex(&wide_dir, None, None))
    });
    if matches!(shell_res, Ok(Ok(()))) {
        return Ok(());
    }
    std::process::Command::new("explorer")
        .arg(dir)
        .spawn()
        .map(|_| ())
        .map_err(|e| e.to_string())
}

/// Windows 端打开文件所在目录并高亮选中该文件：
/// 优先经 STA COM 调用 `SHOpenFolderAndSelectItems`（PIDL 传参，免疫逗号/空格/Unicode），
/// 失败回退 `explorer /select,"<path>"`。
#[cfg(target_os = "windows")]
fn reveal_file_in_explorer_win(file_path: &str) -> Result<(), String> {
    use std::os::windows::process::CommandExt;
    use windows_sys::Win32::UI::Shell::{ILCreateFromPathW, ILFree, SHOpenFolderAndSelectItems};

    let owned = file_path.to_string();
    let native_ok = with_sta_com(move || {
        let wide = to_wide_null(&owned);
        unsafe {
            let pidl = ILCreateFromPathW(wide.as_ptr());
            if pidl.is_null() {
                return false;
            }
            let hr = SHOpenFolderAndSelectItems(pidl, 0, std::ptr::null(), 0);
            ILFree(pidl);
            hr >= 0
        }
    })
    .unwrap_or(false);
    if native_ok {
        return Ok(());
    }
    if !file_path.contains('"') {
        if std::process::Command::new("explorer")
            .raw_arg(format!("/select,\"{}\"", file_path))
            .spawn()
            .is_ok()
        {
            return Ok(());
        }
    }
    if let Some(parent) = Path::new(file_path)
        .parent()
        .and_then(|p| p.to_str())
        .map(normalize_windows_shell_path)
        .filter(|d| !d.is_empty() && Path::new(d).is_dir())
    {
        return open_dir_in_explorer_win(&parent);
    }
    Err("无法在资源管理器中定位该文件".to_string())
}

#[cfg(target_os = "macos")]
fn shell_open(path: &str) -> Result<(), String> {
    let trimmed = path.trim();
    if trimmed.is_empty() {
        return Err("路径不能为空".to_string());
    }
    if !trimmed.contains("://")
        && item_service::path_presence(trimmed) == item_service::PathPresence::Absent
    {
        return Err("找不到目标文件或应用，可能已被移动或删除".to_string());
    }
    let mut cmd = std::process::Command::new("/usr/bin/open");
    if let Some(wd) = launch_working_dir(trimmed) {
        cmd.current_dir(wd);
    }
    let status = cmd
        .arg("--")
        .arg(trimmed)
        .status()
        .map_err(|e| format!("无法调用 macOS 打开服务：{e}"))?;
    if status.success() {
        Ok(())
    } else {
        Err(format!("无法打开对象（open 退出码 {:?}）", status.code()))
    }
}

#[cfg(all(unix, not(target_os = "macos")))]
fn shell_open(path: &str) -> Result<(), String> {
    let trimmed = path.trim();
    if trimmed.is_empty() {
        return Err("路径不能为空".to_string());
    }
    if !trimmed.contains("://")
        && item_service::path_presence(trimmed) == item_service::PathPresence::Absent
    {
        return Err("找不到目标文件，可能已被移动或删除".to_string());
    }
    let mut cmd = std::process::Command::new("xdg-open");
    if let Some(wd) = launch_working_dir(trimmed) {
        cmd.current_dir(wd);
    }
    cmd.arg(trimmed)
        .spawn()
        .map(|_| ())
        .map_err(|e| format!("无法打开对象：{e}"))
}

/// 启动时的工作目录：普通文件取其父目录；目录（含 macOS `.app` 包）、URL、Windows 快捷方式（`.lnk`/`.url`）
/// 或无父目录时返回 None（沿用快捷方式自身配置或系统默认）。
fn launch_working_dir(path: &str) -> Option<String> {
    if path.contains("://") {
        return None;
    }
    let p = Path::new(path);
    if p.is_dir() {
        return None;
    }
    if p.extension()
        .and_then(|e| e.to_str())
        .is_some_and(|ext| ext.eq_ignore_ascii_case("lnk") || ext.eq_ignore_ascii_case("url"))
    {
        return None;
    }
    let parent = p.parent()?;
    if parent.as_os_str().is_empty() || !parent.is_dir() {
        return None;
    }
    parent.to_str().map(str::to_string)
}

/// 用关联程序打开任意路径（调用方负责先校验路径属于库内对象）。
pub fn open_path(path: &str) -> Result<(), String> {
    shell_open(path)
}

pub use item_service::ResolvedPath as LaunchPrep;

/// CLI/TUI 在独立连接上完成定位，GUI 使用 resolve_path_db 分段获取连接。
pub fn prepare_launch(conn: &Connection, id: i64) -> Result<LaunchPrep, String> {
    item_service::resolve_path(conn, id)
}

/// 用系统关联程序打开（Windows 在 STA COM 下走 ShellExecuteExW，macOS 走 `/usr/bin/open`）。失败不更新 last_used_at。
pub fn open_prepared(path: &str) -> Result<(), String> {
    shell_open(path)
}

pub fn record_launch_success(conn: &Connection, id: i64) -> Result<(), String> {
    conn.execute(
        "UPDATE items SET last_used_at = CURRENT_TIMESTAMP WHERE id = ?1",
        [id],
    )
    .map_err(|e| e.to_string())?;
    Ok(())
}

/// 仅当目标确定不存在才标 missing / 回滚异常重定位；权限或无关联不等于丢失。
pub fn on_launch_open_failed(conn: &Connection, prep: &LaunchPrep, err: String) -> Result<(), String> {
    let _ = item_service::revert_launch_if_target_gone(
        conn,
        prep.id,
        &prep.old_path,
        &prep.old_name,
        &prep.path,
    );
    Err(err)
}

/// 启动项目。已持有独立连接（CLI/TUI）时可直接调用；GUI 命令路径须拆成
/// prepare → 释放 DB 锁 → open_prepared → 再取锁收尾，避免在 ShellExecute 期间占锁。
pub fn launch_item(conn: &Connection, id: i64) -> Result<(), String> {
    let prep = prepare_launch(conn, id)?;
    match open_prepared(&prep.path) {
        Ok(()) => record_launch_success(conn, id),
        Err(e) => on_launch_open_failed(conn, &prep, e),
    }
}

/// 在资源管理器中打开（按 id）：先按文件ID重定位到当前真实路径，再打开。
pub fn open_in_explorer_by_id(conn: &Connection, id: i64) -> Result<(), String> {
    let path = item_service::resolve_current_path(conn, id)?;
    open_in_explorer(&path)
}

/// 在资源管理器 / macOS 访达（Finder）中显示并选中目标位置
pub fn open_in_explorer(path: &str) -> Result<(), String> {
    #[cfg(target_os = "windows")]
    {
        let normalized = normalize_windows_shell_path(path);
        if normalized.is_empty() {
            return Err("路径不能为空".to_string());
        }
        let p = Path::new(&normalized);
        if p.is_dir() {
            open_dir_in_explorer_win(&normalized)?;
        } else if p.exists() {
            reveal_file_in_explorer_win(&normalized)?;
        } else if let Some(parent) = p
            .parent()
            .and_then(|d| d.to_str())
            .map(normalize_windows_shell_path)
            .filter(|d| !d.is_empty() && Path::new(d).is_dir())
        {
            open_dir_in_explorer_win(&parent)?;
        } else {
            return Err("目标路径及其所在目录均不存在".to_string());
        }
    }
    #[cfg(target_os = "macos")]
    {
        let p = Path::new(path);
        let is_package_bundle = crate::services::item_service::is_app_bundle_name_or_path(p)
            || p.extension()
                .and_then(|e| e.to_str())
                .is_some_and(|ext| {
                    matches!(
                        ext.to_ascii_lowercase().as_str(),
                        "bundle"
                            | "framework"
                            | "kext"
                            | "plugin"
                            | "pkg"
                            | "mpkg"
                            | "xcodeproj"
                            | "xcworkspace"
                            | "playground"
                            | "pages"
                            | "numbers"
                            | "key"
                            | "rtfd"
                            | "photoslibrary"
                            | "appex"
                            | "prefpane"
                    )
                });
        if p.is_dir() && !is_package_bundle {
            // 普通文件夹显式交由 Finder 打开目录内部（与 Windows `explorer <dir>` 一致），
            // 指定 `-a Finder` 避免未知第三方 bundle 目录被默认宿主应用直接启动。
            let status = std::process::Command::new("/usr/bin/open")
                .arg("-a")
                .arg("Finder")
                .arg("--")
                .arg(path)
                .status()
                .map_err(|e| format!("无法在访达中打开文件夹：{e}"))?;
            if !status.success() {
                return Err(format!("访达打开目录失败（退出码 {:?}）", status.code()));
            }
        } else if p.exists() {
            let status = std::process::Command::new("/usr/bin/open")
                .arg("-R")
                .arg("--")
                .arg(path)
                .status()
                .map_err(|e| format!("无法在访达中显示：{e}"))?;
            if !status.success() {
                return Err(format!("访达定位失败（退出码 {:?}）", status.code()));
            }
        } else if let Some(parent) = p.parent().filter(|d| d.is_dir()) {
            std::process::Command::new("/usr/bin/open")
                .arg("-a")
                .arg("Finder")
                .arg("--")
                .arg(parent)
                .status()
                .map_err(|e| format!("无法在访达中打开所在目录：{e}"))?;
        } else {
            return Err("目标路径及其所在目录均不存在".to_string());
        }
    }
    #[cfg(all(unix, not(target_os = "macos")))]
    {
        let p = Path::new(path);
        let dir = if p.is_dir() {
            p.to_path_buf()
        } else {
            p.parent().unwrap_or(p).to_path_buf()
        };
        if dir.exists() {
            std::process::Command::new("xdg-open")
                .arg(dir)
                .spawn()
                .map_err(|e| e.to_string())?;
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::{launch_working_dir, normalize_windows_shell_path};

    #[test]
    fn working_dir_is_parent_of_file() {
        let dir = std::env::temp_dir().join(format!("tl-launch-wd-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let exe = dir.join("tool.exe");
        std::fs::write(&exe, b"x").unwrap();
        assert_eq!(
            launch_working_dir(exe.to_str().unwrap()).as_deref(),
            dir.to_str()
        );
        // 目录与 URL 不设工作目录
        assert_eq!(launch_working_dir(dir.to_str().unwrap()), None);
        assert_eq!(launch_working_dir("https://example.com/a"), None);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn working_dir_none_when_parent_missing() {
        assert_eq!(launch_working_dir("Z:/__tl_no_such_dir__/a.exe"), None);
        assert_eq!(launch_working_dir("a.exe"), None);
    }

    #[test]
    fn normalizes_windows_shell_paths() {
        assert_eq!(
            normalize_windows_shell_path(r"\\?\D:\Games\a, b.txt"),
            r"D:\Games\a, b.txt"
        );
        assert_eq!(
            normalize_windows_shell_path(r"\\?\UNC\nas\share\doc.pdf"),
            r"\\nas\share\doc.pdf"
        );
        assert_eq!(
            normalize_windows_shell_path("D:/Lib/Sub/note.md"),
            r"D:\Lib\Sub\note.md"
        );
        assert_eq!(
            normalize_windows_shell_path(r"D:\Lib\Sub\\\"),
            r"D:\Lib\Sub"
        );
        assert_eq!(normalize_windows_shell_path("D:"), r"D:\");
        assert_eq!(normalize_windows_shell_path(r"D:\\\"), r"D:\");
        assert_eq!(
            normalize_windows_shell_path("https://example.com/a/b"),
            "https://example.com/a/b"
        );
    }

    #[test]
    fn working_dir_skips_shortcuts() {
        let dir = std::env::temp_dir().join(format!("tl-launch-lnk-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let lnk = dir.join("app.lnk");
        let url = dir.join("site.url");
        std::fs::write(&lnk, b"x").unwrap();
        std::fs::write(&url, b"x").unwrap();
        assert_eq!(launch_working_dir(lnk.to_str().unwrap()), None);
        assert_eq!(launch_working_dir(url.to_str().unwrap()), None);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[cfg(target_os = "windows")]
    #[test]
    fn open_in_explorer_errors_when_target_and_parent_missing() {
        let err = super::open_in_explorer(r"Z:\__tl_definitely_missing__\sub\a.txt").unwrap_err();
        assert!(err.contains("不存在"), "unexpected error: {err}");
    }

    #[cfg(target_os = "windows")]
    #[test]
    fn shell_open_errors_cleanly_for_missing_file() {
        let err = super::shell_open(r"Z:\__tl_definitely_missing__\a.txt").unwrap_err();
        assert!(err.contains("找不到"), "unexpected error: {err}");
    }

    #[cfg(target_os = "windows")]
    #[test]
    fn with_sta_com_succeeds_from_mta_thread() {
        use windows_sys::Win32::System::Com::{
            CoInitializeEx, CoUninitialize, COINIT_MULTITHREADED,
        };
        let result = std::thread::spawn(|| {
            let hr = unsafe { CoInitializeEx(std::ptr::null(), COINIT_MULTITHREADED as u32) };
            let out = super::with_sta_com(|| 42u32).unwrap();
            if hr >= 0 {
                unsafe { CoUninitialize() };
            }
            out
        })
        .join()
        .unwrap();
        assert_eq!(result, 42);
    }
}
