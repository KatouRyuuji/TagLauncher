use crate::services::item_service;
use rusqlite::Connection;
use std::path::Path;

/// 用系统关联程序打开文件/文件夹/URL：把路径作为**单个宽字符串**交给 Win32
/// ShellExecuteW（"open" 动词），**不经 cmd.exe**，从根上杜绝 `&`/`^`/`(` 等 shell
/// 元字符导致的命令注入（原实现 `cmd /C start "" <path>` 对不含空格的路径不加引号，
/// 会把这些字符当命令分隔符解释）。ShellExecuteW 不做任何 shell 解析。
#[cfg(target_os = "windows")]
fn shell_open(path: &str) -> Result<(), String> {
    use windows_sys::Win32::UI::Shell::ShellExecuteW;
    use windows_sys::Win32::UI::WindowsAndMessaging::SW_SHOWNORMAL;

    let file: Vec<u16> = path.encode_utf16().chain(std::iter::once(0)).collect();
    let verb: Vec<u16> = "open".encode_utf16().chain(std::iter::once(0)).collect();
    // 工作目录 = 目标文件所在目录（与资源管理器双击一致）；传 null 会继承
    // TagLauncher 自身的 cwd，依赖相对路径读配置/资源的程序会找不到文件。
    let dir: Option<Vec<u16>> =
        launch_working_dir(path).map(|d| d.encode_utf16().chain(std::iter::once(0)).collect());

    // ShellExecuteW 约定：返回值 > 32 表示成功，否则即为错误码（如文件不存在）。
    let result = unsafe {
        ShellExecuteW(
            std::ptr::null_mut(),
            verb.as_ptr(),
            file.as_ptr(),
            std::ptr::null(),
            dir.as_ref().map_or(std::ptr::null(), |d| d.as_ptr()),
            SW_SHOWNORMAL,
        )
    };
    if result as isize > 32 {
        Ok(())
    } else {
        Err(format!(
            "无法打开对象（ShellExecute 错误码 {}）",
            result as isize
        ))
    }
}

#[cfg(target_os = "macos")]
fn shell_open(path: &str) -> Result<(), String> {
    let trimmed = path.trim();
    if trimmed.is_empty() {
        return Err("路径不能为空".to_string());
    }
    if !trimmed.contains("://") && !Path::new(trimmed).exists() {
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
    if !trimmed.contains("://") && !Path::new(trimmed).exists() {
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

/// 启动时的工作目录：文件取其父目录；目录（含 macOS `.app` 包）、URL、无父目录时返回 None（沿用系统默认）。
fn launch_working_dir(path: &str) -> Option<String> {
    if path.contains("://") {
        return None;
    }
    let p = Path::new(path);
    if p.is_dir() {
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

/// 启动准备结果：在 DB 锁内完成快照与重定位后交给调用方，锁释放后再做 ShellExecute。
pub struct LaunchPrep {
    pub id: i64,
    pub old_path: String,
    pub old_name: String,
    pub path: String,
}

/// 记住启动前的 path/name，并按文件 ID 重定位到当前真实路径（可能持久化）。
/// 调用方应在持锁时调用本函数，释放锁后再 `open_prepared`。
pub fn prepare_launch(conn: &Connection, id: i64) -> Result<LaunchPrep, String> {
    let (old_path, old_name): (String, String) = conn
        .query_row(
            "SELECT path, name FROM items WHERE id = ?1",
            [id],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .map_err(|e| match e {
            rusqlite::Error::QueryReturnedNoRows => format!("对象不存在（id {id}），可能已被删除"),
            other => other.to_string(),
        })?;
    let path = item_service::resolve_current_path(conn, id)?;
    Ok(LaunchPrep {
        id,
        old_path,
        old_name,
        path,
    })
}

/// 用系统关联程序打开（Windows 走 ShellExecuteW，macOS 走 `/usr/bin/open`）。失败不更新 last_used_at。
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
        let p = Path::new(path);
        let dir = if p.is_dir() {
            path.to_string()
        } else {
            p.parent()
                .map(|p| p.to_str().unwrap_or(path))
                .unwrap_or(path)
                .to_string()
        };
        std::process::Command::new("explorer")
            .arg(dir)
            .spawn()
            .map_err(|e| e.to_string())?;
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
    use super::launch_working_dir;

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
}
