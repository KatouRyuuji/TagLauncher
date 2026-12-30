//! 应用内「复制文件」（CF_HDROP）、读取剪贴板里的文件或路径（收纳剪贴板）、系统「打开方式…」对话框。
//!
//! CF_HDROP 的内存布局（DROPFILES 头 + 双零结尾的 UTF-16 路径表）由纯函数生成与解析，便于单测；
//! 真正读写剪贴板、弹对话框的部分只在 Windows 上编译。
#![cfg_attr(not(windows), allow(dead_code))]

use crate::db::Database;
use crate::services::item_service;
use tauri::State;

/// DROPFILES 头长度：pFiles(u32) + pt(i32,i32) + fNC(u32) + fWide(u32)
const DROPFILES_HEADER: usize = 20;

/// 生成 CF_HDROP 数据：DROPFILES 头（fWide=1）+ 每条路径 UTF-16 以 0 结尾 + 末尾再一个 0。
pub fn dropfiles_payload(paths: &[String]) -> Vec<u8> {
    let mut out = Vec::with_capacity(
        DROPFILES_HEADER + paths.iter().map(|p| p.len() * 2 + 2).sum::<usize>() + 2,
    );
    out.extend_from_slice(&(DROPFILES_HEADER as u32).to_le_bytes());
    out.extend_from_slice(&0i32.to_le_bytes());
    out.extend_from_slice(&0i32.to_le_bytes());
    out.extend_from_slice(&0u32.to_le_bytes());
    out.extend_from_slice(&1u32.to_le_bytes());
    for p in paths {
        for unit in p.encode_utf16() {
            out.extend_from_slice(&unit.to_le_bytes());
        }
        out.extend_from_slice(&0u16.to_le_bytes());
    }
    out.extend_from_slice(&0u16.to_le_bytes());
    out
}

/// 解析 CF_HDROP 数据（宽字符或 ANSI 按 Latin-1 兜底）。格式不对返回空表。
pub fn parse_dropfiles(bytes: &[u8]) -> Vec<String> {
    if bytes.len() < DROPFILES_HEADER {
        return Vec::new();
    }
    let word = |i: usize| u32::from_le_bytes([bytes[i], bytes[i + 1], bytes[i + 2], bytes[i + 3]]);
    let offset = word(0) as usize;
    let wide = word(16) != 0;
    if offset > bytes.len() {
        return Vec::new();
    }
    let body = &bytes[offset..];
    let mut out = Vec::new();
    if wide {
        let units: Vec<u16> = body
            .chunks_exact(2)
            .map(|c| u16::from_le_bytes([c[0], c[1]]))
            .collect();
        for part in units.split(|u| *u == 0) {
            if part.is_empty() {
                break;
            }
            out.push(String::from_utf16_lossy(part));
        }
    } else {
        for part in body.split(|b| *b == 0) {
            if part.is_empty() {
                break;
            }
            out.push(part.iter().map(|b| *b as char).collect());
        }
    }
    out
}

/// 剪贴板文本 → 候选路径：每行一个，去引号与首尾空白；只保留存在的绝对路径（与收纳参数同一校验）。
pub fn paths_from_text(text: &str) -> Vec<String> {
    text.lines()
        .filter_map(|line| crate::collect::normalize_arg(line.trim()))
        .collect()
}

/// 收纳用：只保留存在的绝对路径并去重、限量
pub fn sanitize_paths(raw: Vec<String>) -> Vec<String> {
    let mut seen = std::collections::HashSet::new();
    raw.into_iter()
        .filter_map(|p| crate::collect::normalize_arg(&p))
        .filter(|p| seen.insert(crate::collect::path_key(p)))
        .take(crate::collect::MAX_COLLECT)
        .collect()
}

#[cfg(windows)]
mod win {
    use windows_sys::Win32::Foundation::{GlobalFree, HANDLE, HGLOBAL};
    use windows_sys::Win32::System::DataExchange::{
        CloseClipboard, EmptyClipboard, GetClipboardData, IsClipboardFormatAvailable,
        OpenClipboard, RegisterClipboardFormatW, SetClipboardData,
    };
    use windows_sys::Win32::System::Memory::{
        GlobalAlloc, GlobalLock, GlobalSize, GlobalUnlock, GMEM_MOVEABLE,
    };

    const CF_UNICODETEXT: u32 = 13;
    const CF_HDROP: u32 = 15;
    const DROPEFFECT_COPY: u32 = 1;

    /// 打开剪贴板：被别的程序占用时短暂重试
    fn open() -> Result<Clipboard, String> {
        for _ in 0..10 {
            // SAFETY：无窗口所有者打开剪贴板；成功后由 Clipboard 的 Drop 负责关闭
            if unsafe { OpenClipboard(std::ptr::null_mut()) } != 0 {
                return Ok(Clipboard);
            }
            std::thread::sleep(std::time::Duration::from_millis(30));
        }
        Err("剪贴板被其他程序占用，请稍后再试".into())
    }

    struct Clipboard;
    impl Drop for Clipboard {
        fn drop(&mut self) {
            // SAFETY：仅在 open() 成功后构造，配对关闭
            unsafe {
                CloseClipboard();
            }
        }
    }

    fn global_from(bytes: &[u8]) -> Result<HGLOBAL, String> {
        // SAFETY：分配可移动全局内存并拷入数据；交给 SetClipboardData 后所有权归系统
        unsafe {
            let h = GlobalAlloc(GMEM_MOVEABLE, bytes.len());
            if h.is_null() {
                return Err("分配剪贴板内存失败".into());
            }
            let p = GlobalLock(h) as *mut u8;
            if p.is_null() {
                GlobalFree(h);
                return Err("锁定剪贴板内存失败".into());
            }
            std::ptr::copy_nonoverlapping(bytes.as_ptr(), p, bytes.len());
            GlobalUnlock(h);
            Ok(h)
        }
    }

    fn put(format: u32, bytes: &[u8]) -> Result<(), String> {
        let h = global_from(bytes)?;
        // SAFETY：剪贴板已打开；成功后内存归系统，失败时自行释放
        unsafe {
            if SetClipboardData(format, h as HANDLE).is_null() {
                GlobalFree(h);
                return Err("写入剪贴板失败".into());
            }
        }
        Ok(())
    }

    pub fn write_files(paths: &[String]) -> Result<(), String> {
        let normalized: Vec<String> = paths
            .iter()
            .map(|p| crate::services::item_service::normalize_user_path(p).replace('/', "\\"))
            .collect();
        let _clip = open()?;
        // SAFETY：剪贴板已由本线程打开
        if unsafe { EmptyClipboard() } == 0 {
            return Err("清空剪贴板失败".into());
        }
        put(CF_HDROP, &super::dropfiles_payload(&normalized))?;
        // 告诉资源管理器这是「复制」而不是「剪切」
        let name: Vec<u16> = "Preferred DropEffect\0".encode_utf16().collect();
        // SAFETY：以 0 结尾的 UTF-16 格式名
        let effect = unsafe { RegisterClipboardFormatW(name.as_ptr()) };
        if effect != 0 {
            put(effect, &DROPEFFECT_COPY.to_le_bytes())?;
        }
        // 纯文本同时放路径，粘到文本框里也有用
        let text: Vec<u16> = normalized
            .join("\r\n")
            .encode_utf16()
            .chain(std::iter::once(0))
            .collect();
        let bytes: Vec<u8> = text.iter().flat_map(|u| u.to_le_bytes()).collect();
        put(CF_UNICODETEXT, &bytes)?;
        Ok(())
    }

    fn read_global(format: u32) -> Option<Vec<u8>> {
        // SAFETY：剪贴板已打开；只读拷出锁定的数据，句柄归剪贴板所有
        unsafe {
            if IsClipboardFormatAvailable(format) == 0 {
                return None;
            }
            let h = GetClipboardData(format);
            if h.is_null() {
                return None;
            }
            let size = GlobalSize(h as HGLOBAL);
            let p = GlobalLock(h as HGLOBAL) as *const u8;
            if p.is_null() {
                return None;
            }
            let out = std::slice::from_raw_parts(p, size).to_vec();
            GlobalUnlock(h as HGLOBAL);
            Some(out)
        }
    }

    /// 剪贴板里的文件（CF_HDROP），没有则读文本里的路径
    pub fn read_paths() -> Result<Vec<String>, String> {
        let _clip = open()?;
        if let Some(bytes) = read_global(CF_HDROP) {
            return Ok(super::parse_dropfiles(&bytes));
        }
        if let Some(bytes) = read_global(CF_UNICODETEXT) {
            let units: Vec<u16> = bytes
                .chunks_exact(2)
                .map(|c| u16::from_le_bytes([c[0], c[1]]))
                .take_while(|u| *u != 0)
                .collect();
            return Ok(super::paths_from_text(&String::from_utf16_lossy(&units)));
        }
        Ok(Vec::new())
    }

    /// 系统「打开方式」对话框：在独立线程里弹出（模态阻塞），立即返回
    pub fn open_with(path: String) {
        let normalized = crate::services::item_service::normalize_user_path(&path).replace('/', "\\");
        let _ = std::thread::Builder::new()
            .name("tl-open-with".into())
            .spawn(move || {
                use windows_sys::Win32::System::Com::{
                    CoInitializeEx, CoUninitialize, COINIT_APARTMENTTHREADED,
                };
                use windows_sys::Win32::UI::Shell::{
                    SHOpenWithDialog, OAIF_ALLOW_REGISTRATION, OAIF_EXEC, OPENASINFO,
                };
                let wide: Vec<u16> = normalized.encode_utf16().chain(std::iter::once(0)).collect();
                let info = OPENASINFO {
                    pcszFile: wide.as_ptr(),
                    pcszClass: std::ptr::null(),
                    oaifInFlags: OAIF_ALLOW_REGISTRATION | OAIF_EXEC,
                };
                // SAFETY：本线程 STA 初始化后调用；info 与 wide 在调用期间有效
                unsafe {
                    let hr = CoInitializeEx(std::ptr::null(), COINIT_APARTMENTTHREADED as u32);
                    let r = SHOpenWithDialog(std::ptr::null_mut(), &info);
                    if r < 0 {
                        log::warn!("[open-with] SHOpenWithDialog 失败：0x{:08x}", r as u32);
                    }
                    if hr >= 0 {
                        CoUninitialize();
                    }
                }
            });
    }
}

#[cfg(target_os = "macos")]
mod mac {
    /// 将本地文件路径作为 Finder 文件对象（`NSURL`）写入 `NSPasteboard.generalPasteboard`，
    /// 支持直接粘贴到访达文件夹、微信/飞书/Slack 等桌面软件或文本编辑器。
    pub fn write_files(paths: &[String]) -> Result<(), String> {
        const JXA_WRITE: &str = r#"ObjC.import('AppKit');
function run(argv) {
  var pb = $.NSPasteboard.generalPasteboard;
  pb.clearContents;
  var arr = $.NSMutableArray.alloc.init;
  for (var i = 0; i < argv.length; i++) {
    arr.addObject($.NSURL.fileURLWithPath($(argv[i])));
  }
  if (!pb.writeObjects(arr)) {
    throw new Error('写入 macOS 剪贴板失败');
  }
}"#;
        let out = std::process::Command::new("/usr/bin/osascript")
            .args(["-l", "JavaScript", "-e", JXA_WRITE, "--"])
            .args(paths)
            .output()
            .map_err(|e| format!("无法调用 macOS 剪贴板服务：{e}"))?;
        if !out.status.success() {
            return Err(format!(
                "写入剪贴板失败：{}",
                String::from_utf8_lossy(&out.stderr).trim()
            ));
        }
        Ok(())
    }

    /// 读取 macOS 剪贴板中的文件 URL（优先，自动将访达 `file:///.file/id=...` 引用 URL 转为真实路径）、
    /// `NSFilenamesPboardType` 文件列表或纯文本路径行。
    pub fn read_paths() -> Result<Vec<String>, String> {
        let out = std::process::Command::new("/usr/bin/osascript")
            .args(["-l", "JavaScript", "-e", super::JXA_READ_PATHS])
            .output()
            .map_err(|e| format!("读取剪贴板失败：{e}"))?;
        if !out.status.success() {
            return Ok(Vec::new());
        }
        let text = String::from_utf8_lossy(&out.stdout);
        Ok(serde_json::from_str::<Vec<String>>(text.trim()).unwrap_or_default())
    }

    /// 弹出 macOS 原生应用选择面板并用所选 `.app` 打开目标文件。
    pub fn open_with(path: String) {
        let _ = std::thread::Builder::new()
            .name("tl-open-with".into())
            .spawn(move || {
                const SCRIPT: &str = r#"on run argv
    set chosenApp to POSIX path of (choose application with prompt "选择用于打开此文件的应用程序：" as alias)
    do shell script "/usr/bin/open -a " & quoted form of chosenApp & " -- " & quoted form of (item 1 of argv)
end run"#;
                let res = std::process::Command::new("/usr/bin/osascript")
                    .args(["-e", SCRIPT, "--", &path])
                    .output();
                if let Ok(out) = res {
                    if !out.status.success() {
                        let err = String::from_utf8_lossy(&out.stderr);
                        // 用户点「取消」（-128）属正常交互，不记告警
                        if !err.contains("-128") {
                            log::warn!("[open-with] macOS 选择打开方式失败：{}", err.trim());
                        }
                    }
                }
            });
    }
}

#[derive(Debug, Clone, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub struct CopyFilesResult {
    pub copied: usize,
    pub missing: usize,
}

/// 「复制文件」：把对象以文件形式放进剪贴板，可直接粘贴到资源管理器或聊天软件。
/// 经只读连接池批量取数并在锁外完成路径校验与卷句柄复用重定位，避免大选集复制时长时间独占全局写锁。
#[tauri::command(async)]
pub fn copy_items_as_files(
    app: tauri::AppHandle,
    db: State<Database>,
    ids: Vec<i64>,
) -> Result<CopyFilesResult, String> {
    #[cfg_attr(not(any(windows, target_os = "macos")), allow(unused_variables))]
    let (paths, missing, watch_affected) =
        item_service::resolve_existing_paths_batch_with_watch(&db, &ids)?;
    if watch_affected {
        use tauri::Manager;
        if let Some(hub) = app.try_state::<crate::services::watch_runtime::FolderWatchHub>() {
            hub.reload(&app);
        }
    }
    if paths.is_empty() {
        return Err("所选对象的文件都不存在，无法复制".into());
    }
    #[cfg(windows)]
    win::write_files(&paths)?;
    #[cfg(target_os = "macos")]
    mac::write_files(&paths)?;
    #[cfg(all(not(windows), not(target_os = "macos")))]
    return Err("当前平台暂不支持将文件写入系统剪贴板".into());
    #[cfg(any(windows, target_os = "macos"))]
    Ok(CopyFilesResult {
        copied: paths.len(),
        missing,
    })
}

/// 热键 B 的降级来源：读剪贴板失败按空处理
pub fn read_clipboard_candidates() -> Vec<String> {
    clipboard_collect_candidates().unwrap_or_default()
}

/// 剪贴板里可收纳的路径（文件，或一行一个的存在路径）
#[tauri::command(async)]
pub fn clipboard_collect_candidates() -> Result<Vec<String>, String> {
    #[cfg(windows)]
    let raw = win::read_paths()?;
    #[cfg(target_os = "macos")]
    let raw = mac::read_paths()?;
    #[cfg(all(not(windows), not(target_os = "macos")))]
    let raw: Vec<String> = Vec::new();
    Ok(sanitize_paths(raw))
}

/// 系统「打开方式…」：只对存在的文件（文件夹没有打开方式）
#[tauri::command(async)]
pub fn open_with_dialog(
    app: tauri::AppHandle,
    db: State<Database>,
    id: i64,
) -> Result<(), String> {
    let resolved = item_service::resolve_path_db(&db, id)?;
    if resolved.watch_affected {
        use tauri::Manager;
        if let Some(hub) = app.try_state::<crate::services::watch_runtime::FolderWatchHub>() {
            hub.reload(&app);
        }
    }
    let path = resolved.path;
    if !std::path::Path::new(&path).is_file() {
        return Err("只有文件可以选择打开方式".into());
    }
    #[cfg(windows)]
    win::open_with(path);
    #[cfg(target_os = "macos")]
    mac::open_with(path);
    #[cfg(all(not(windows), not(target_os = "macos")))]
    return Err("当前平台暂不支持系统打开方式对话框".into());
    #[cfg(any(windows, target_os = "macos"))]
    Ok(())
}

/// macOS `osascript -l JavaScript` 剪贴板路径读取脚本：
/// - 严禁使用 JXA 中返回 `undefined` 的 `$.NSURL.class`；
/// - 优先遍历 `pasteboardItems` 读取 `public.file-url` 并通过 `u.filePathURL` 将 APFS
///   文件引用 URL（`file:///.file/id=...`）还原为真实 POSIX 路径；
/// - 依次回退 `NSFilenamesPboardType` 与 `public.utf8-plain-text`。
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
pub(crate) const JXA_READ_PATHS: &str = r#"ObjC.import('AppKit');
function isOk(x) {
  return x != null && !(typeof x.isNil === 'function' && x.isNil());
}
function run() {
  var pb = $.NSPasteboard.generalPasteboard;
  var out = [];
  var items = pb.pasteboardItems;
  if (isOk(items) && items.count > 0) {
    for (var i = 0; i < items.count; i++) {
      var raw = items.objectAtIndex(i).stringForType($('public.file-url'));
      if (isOk(raw)) {
        var u = $.NSURL.URLWithString(raw);
        if (isOk(u)) {
          var fp = u.filePathURL;
          var p = (isOk(fp) && isOk(fp.path)) ? fp.path : u.path;
          if (isOk(p)) {
            var s = ObjC.unwrap(p);
            if (typeof s === 'string' && s.length > 0) out.push(s);
          }
        }
      }
    }
    if (out.length > 0) return JSON.stringify(out);
  }
  var legacy = pb.propertyListForType($('NSFilenamesPboardType'));
  if (isOk(legacy) && legacy.count > 0) {
    for (var j = 0; j < legacy.count; j++) {
      var lp = legacy.objectAtIndex(j);
      if (isOk(lp)) {
        var ls = ObjC.unwrap(lp);
        if (typeof ls === 'string' && ls.length > 0) out.push(ls);
      }
    }
    if (out.length > 0) return JSON.stringify(out);
  }
  var txt = pb.stringForType($('public.utf8-plain-text'));
  if (isOk(txt)) {
    var ts = ObjC.unwrap(txt);
    if (typeof ts === 'string' && ts.length > 0) return JSON.stringify(ts.split(/\r?\n/));
  }
  return '[]';
}"#;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dropfiles_round_trips_unicode_paths() {
        let paths = vec![r"C:\资料\报告 v2.docx".to_string(), r"D:\a.txt".to_string()];
        let bytes = dropfiles_payload(&paths);
        assert_eq!(
            u32::from_le_bytes(bytes[0..4].try_into().unwrap()),
            20,
            "pFiles 指向头之后"
        );
        assert_eq!(
            u32::from_le_bytes(bytes[16..20].try_into().unwrap()),
            1,
            "fWide"
        );
        assert_eq!(
            &bytes[bytes.len() - 4..],
            &[0, 0, 0, 0],
            "最后一条路径的 0 + 表尾 0"
        );
        assert_eq!(parse_dropfiles(&bytes), paths);
    }

    #[test]
    fn parse_dropfiles_rejects_garbage_and_reads_ansi() {
        assert!(parse_dropfiles(&[1, 2, 3]).is_empty());
        let mut ansi = vec![20, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0];
        ansi.extend_from_slice(b"C:\\x.txt\0D:\\y\0\0");
        assert_eq!(
            parse_dropfiles(&ansi),
            vec!["C:\\x.txt".to_string(), "D:\\y".to_string()]
        );
        let mut bad_offset = dropfiles_payload(&["C:\\x".into()]);
        bad_offset[0] = 0xff;
        assert!(parse_dropfiles(&bad_offset).is_empty());
    }

    #[test]
    fn text_paths_keep_only_existing_absolute_paths() {
        let dir = std::env::temp_dir().join(format!("tl-clip-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let f = dir.join("a.txt");
        std::fs::write(&f, b"x").unwrap();
        let text = format!(
            "\"{}\"\r\nrelative.txt\r\n{}\\nope.txt\r\n",
            f.display(),
            dir.display()
        );
        assert_eq!(paths_from_text(&text), vec![f.display().to_string()]);
        let dup = sanitize_paths(vec![
            f.display().to_string(),
            f.display().to_string().to_uppercase(),
        ]);
        assert_eq!(dup.len(), 1, "大小写不同的同一路径只留一条");
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn macos_jxa_clipboard_script_avoids_invalid_class_bridge_and_resolves_apfs_file_ref() {
        assert!(
            !JXA_READ_PATHS.contains(".class"),
            "JXA 中 $.NSURL.class 为 undefined，不得使用 .class 桥接"
        );
        assert!(JXA_READ_PATHS.contains("public.file-url"));
        assert!(JXA_READ_PATHS.contains("filePathURL"));
        assert!(JXA_READ_PATHS.contains("NSFilenamesPboardType"));
        assert!(JXA_READ_PATHS.contains("public.utf8-plain-text"));
    }
}
