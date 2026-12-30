//! 把文件或文件夹移到系统回收站（可从资源管理器还原）。
//!
//! Windows 走 `IFileOperation` + `FOFX_RECYCLEONDELETE`，并配合删除前的
//! `IFileOperationProgressSink::PreDeleteItem` 拒绝：官方文档写明 PreDeleteItem
//! 返回错误即取消该删除及后续排队操作。`FOF_NOCONFIRMATION` 会把对话框自动答成
//! Yes，不能用来保证只回收。`FOF_NOERRORUI` 必须搭配 `FOFX_EARLYFAILURE`，否则
//! 错误会被当成 Continue。超配额等仍可能在 PreDelete 之后静默永久删除，故删除前
//! 还要用回收站容量预检；无法证明安全时返回错误、不发起删除、保留库记录。
//! 不得用 `FOF_WANTNUKEWARNING` 把「可能永久删除」当成仅回收。

use std::path::Path;

/// 将路径移到回收站。目标不存在时视为已经消失，返回成功，便于「删源文件」
/// 与库记录清理走同一条成功路径。无法保证仅回收时返回错误，不删除源文件。
pub fn move_to_recycle_bin(path: &str) -> Result<(), String> {
    let trimmed = path.trim();
    assess_recycle_eligibility(trimmed)?;
    let location = Path::new(trimmed);
    if path_is_definitely_missing(location)? {
        return Ok(());
    }

    #[cfg(test)]
    if let Some(result) = test_hook_run(trimmed) {
        return result;
    }

    #[cfg(windows)]
    {
        return move_to_recycle_bin_windows(location);
    }

    #[cfg(target_os = "macos")]
    {
        return move_to_recycle_bin_macos(location);
    }

    #[cfg(all(unix, not(target_os = "macos")))]
    {
        return move_to_recycle_bin_xdg(location);
    }

    #[cfg(not(any(windows, unix)))]
    {
        let _ = location;
        Err("当前平台不支持将本地文件移到回收站".to_string())
    }
}

/// 预检：路径是否具备「仅回收站删除」的资格。失败时不得调用删除 API。
/// 跨平台可测：空路径、UNC/网络路径、回收站自身。Windows 另检卷类型。
pub fn assess_recycle_eligibility(path: &str) -> Result<(), String> {
    let trimmed = path.trim();
    if trimmed.is_empty() {
        return Err("路径不能为空".to_string());
    }
    let normalized = trimmed.replace('/', "\\");
    let lower = normalized.to_ascii_lowercase();
    if is_unc_or_network_path(&lower) {
        return Err("网络路径无法移到回收站，已取消删除以免永久丢失".to_string());
    }
    if lower.contains(r"\$recycle.bin\")
        || lower.ends_with(r"\$recycle.bin")
        || lower.contains(r"\.trash\")
        || lower.ends_with(r"\.trash")
        || lower.contains(r"\.trashes\")
        || lower.ends_with(r"\.trashes")
        || lower.contains(r"\.local\share\trash\")
        || lower.ends_with(r"\.local\share\trash")
    {
        return Err("不能对回收站路径执行回收删除".to_string());
    }
    Ok(())
}

/// `\\server\share`、`\\?\UNC\server\share` 为网络路径；`\\?\C:\` 是本地扩展前缀，不是 UNC。
fn is_unc_or_network_path(lower: &str) -> bool {
    if lower.starts_with(r"\\?\unc\") {
        return true;
    }
    if lower.starts_with(r"\\?\") {
        return false;
    }
    lower.starts_with(r"\\")
}

/// 官方 TRANSFER_SOURCE_FLAGS：该位未置上表示此次删除不会进入回收站。
/// 见 IFileOperationProgressSink::PreDeleteItem 与 TRANSFER_SOURCE_FLAGS。
pub const TSF_DELETE_RECYCLE_IF_POSSIBLE: u32 = 0x80;

/// IFileOperation 标志取值与 Win32 SDK 一致；FOF_NOCONFIRMATION 不得加入，
/// 因为它会把「永久删除」对话框自动答成 Yes。
pub const FOF_SILENT: u32 = 0x0004;
pub const FOF_NOCONFIRMATION: u32 = 0x0010;
pub const FOF_ALLOWUNDO: u32 = 0x0040;
pub const FOFX_EARLYFAILURE: u32 = 0x0010_0000;
pub const FOF_NOCONFIRMMKDIR: u32 = 0x0000_0200;
pub const FOF_NOERRORUI: u32 = 0x0400;
pub const FOFX_RECYCLEONDELETE: u32 = 0x00080000;

/// 仅回收操作允许使用的标志组合：不能回收则失败，错误不 Continue，不自动确认永久删除。
pub fn recycle_operation_flags() -> u32 {
    FOF_ALLOWUNDO | FOF_NOERRORUI | FOF_SILENT | FOFX_RECYCLEONDELETE | FOFX_EARLYFAILURE
}

/// CoInitializeEx 成功（含 S_FALSE / 值为 1）必须配对 CoUninitialize。
pub fn com_init_requires_uninit(hr: i32) -> bool {
    hr >= 0
}

/// 注册表 DWORD 读取结果：缺失与格式/类型错误必须区分，二者都不能当成“可回收”。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RegistryDword {
    Missing,
    Invalid,
    Value(u32),
}

/// 官方 REG_DWORD = 4；ERROR_FILE_NOT_FOUND = 2。仅成功且类型、长度都正确才取值。
pub const REG_DWORD: u32 = 4;
pub const ERROR_FILE_NOT_FOUND: i32 = 2;

pub fn interpret_registry_dword(
    status: i32,
    ty: u32,
    data_len: u32,
    data: [u8; 4],
) -> RegistryDword {
    if status == ERROR_FILE_NOT_FOUND {
        return RegistryDword::Missing;
    }
    if status != 0 || ty != REG_DWORD || data_len != 4 {
        return RegistryDword::Invalid;
    }
    RegistryDword::Value(u32::from_le_bytes(data))
}

/// 回收站注册表：仅当 NukeOnDelete 明确为 0 且 MaxCapacity 为正（单位 MB）时给出上限。
/// 缺失、类型错误、未知 Nuke 值一律拒绝，不得按默许容量放行。
pub fn recycle_max_from_registry(
    nuke_on_delete: RegistryDword,
    max_capacity_mb: RegistryDword,
) -> Result<i64, String> {
    match nuke_on_delete {
        RegistryDword::Value(0) => {}
        _ => return Err("回收站已关闭或删除策略未知，已取消删除以免永久丢失".to_string()),
    }
    match max_capacity_mb {
        RegistryDword::Value(mb) if mb > 0 => Ok((mb as i64) * 1024 * 1024),
        _ => Err("回收站容量未知，已取消删除以免永久丢失".to_string()),
    }
}

/// 删除前策略：缺少「尽可能回收」标志时必须中止，不能让操作降级为永久删除。
pub fn predelete_must_abort(dw_flags: u32) -> bool {
    dw_flags & TSF_DELETE_RECYCLE_IF_POSSIBLE == 0
}

/// 回收站查询结果。max <= 0 视为无法证明可回收（关闭或查询无效）。
#[derive(Clone, Copy, Debug)]
pub struct RecycleCapacity {
    pub used: i64,
    pub max: i64,
}

/// 对象大于剩余容量时拒绝。无法确认容量时同样拒绝，不发起可能永久删除的调用。
pub fn assess_recycle_capacity(needed_bytes: u64, cap: RecycleCapacity) -> Result<(), String> {
    if cap.max <= 0 {
        return Err("回收站容量未知或已关闭，已取消删除以免永久丢失".to_string());
    }
    let remaining = cap.max.saturating_sub(cap.used.max(0));
    if (needed_bytes as i128) > remaining as i128 {
        return Err("对象超过回收站剩余容量，已取消删除以免永久丢失".to_string());
    }
    Ok(())
}

pub fn interpret_try_exists(result: Result<bool, std::io::Error>) -> Result<bool, String> {
    match result {
        Ok(exists) => Ok(!exists),
        Err(e) => Err(format!("无法确认文件是否存在：{e}")),
    }
}

/// 只有确定不存在才算已消失。使用 `symlink_metadata` 避免跟随悬空符号链接而误判为已消失；
/// 权限或 IO 错误不得当成 NotFound。
pub fn path_is_definitely_missing(path: &Path) -> Result<bool, String> {
    match std::fs::symlink_metadata(path) {
        Ok(_) => Ok(false),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(true),
        Err(e) => Err(format!("无法确认文件是否存在：{e}")),
    }
}

#[cfg(target_os = "macos")]
fn volume_allows_recycle_macos(path: &Path) -> Result<(), String> {
    use std::ffi::CString;
    use std::os::unix::ffi::OsStrExt;
    let abs = if path.is_absolute() {
        path.to_path_buf()
    } else {
        std::env::current_dir()
            .map_err(|e| format!("无法解析当前目录：{e}"))?
            .join(path)
    };
    // statfs(2) 会跟随符号链接：悬空符号链接会报 ENOENT，跨卷符号链接会误检目标卷属性；
    // 对符号链接改为检查其父目录所在卷，确保删除链接本体本身时口径准确。
    let probe_path = match std::fs::symlink_metadata(&abs) {
        Ok(meta) if meta.file_type().is_symlink() => abs.parent().unwrap_or(abs.as_path()),
        _ => abs.as_path(),
    };
    let c_path = CString::new(probe_path.as_os_str().as_bytes())
        .map_err(|_| "路径包含非法字符".to_string())?;
    let mut st: libc::statfs = unsafe { std::mem::zeroed() };
    if unsafe { libc::statfs(c_path.as_ptr(), &mut st) } != 0 {
        return Err("无法确认文件所在卷信息，已取消删除以免永久丢失".to_string());
    }
    if (st.f_flags & (libc::MNT_LOCAL as u32)) == 0 {
        return Err("网络或远程卷无法安全移到废纸篓，已取消删除以免永久丢失".to_string());
    }
    if (st.f_flags & (libc::MNT_RDONLY as u32)) != 0 {
        return Err("所在磁盘处于只读状态，无法移到废纸篓".to_string());
    }
    Ok(())
}

#[cfg(target_os = "macos")]
fn move_to_recycle_bin_macos(path: &Path) -> Result<(), String> {
    volume_allows_recycle_macos(path)?;
    let abs = if path.is_absolute() {
        path.to_path_buf()
    } else {
        std::env::current_dir()
            .map_err(|e| format!("无法解析当前目录：{e}"))?
            .join(path)
    };
    // 走 Foundation NSFileManager.trashItemAtURL（JXA 直调 Objective-C，无需 AppleEvents 自动化授权，
    // 支持外置 APFS/HFS+ 卷独立 .Trashes、保留访达“放回原处”元数据，且卷不支持废纸篓时直接报错绝不降级永久删除）。
    const JXA_TRASH: &str = r#"ObjC.import('Foundation');
function run(argv) {
  var fm = $.NSFileManager.defaultManager;
  var url = $.NSURL.fileURLWithPath($(argv[0]));
  var err = Ref();
  var ok = fm.trashItemAtURLResultingItemURLError(url, null, err);
  if (!ok) {
    var msg = err[0] && err[0].localizedDescription ? ObjC.unwrap(err[0].localizedDescription) : '无法移到废纸篓';
    throw new Error(msg);
  }
}"#;
    let out = std::process::Command::new("/usr/bin/osascript")
        .args(["-l", "JavaScript", "-e", JXA_TRASH, "--"])
        .arg(&abs)
        .output()
        .map_err(|e| format!("无法调用 macOS 废纸篓服务：{e}"))?;
    if !out.status.success() {
        let detail = String::from_utf8_lossy(&out.stderr).trim().to_string();
        return Err(if detail.is_empty() {
            "移到废纸篓失败，源文件未删除".to_string()
        } else {
            format!("移到废纸篓失败：{detail}")
        });
    }
    if !path_is_definitely_missing(&abs)? {
        return Err("未能移到废纸篓，源文件仍在原位".to_string());
    }
    Ok(())
}

#[cfg(all(unix, not(target_os = "macos")))]
fn copy_dir_recursive_for_trash(src: &Path, dst: &Path) -> Result<(), String> {
    std::fs::create_dir_all(dst).map_err(|e| format!("无法创建回收站目录：{e}"))?;
    for entry in std::fs::read_dir(src).map_err(|e| format!("无法读取待回收目录：{e}"))? {
        let entry = entry.map_err(|e| format!("无法读取待回收目录项：{e}"))?;
        let ft = entry.file_type().map_err(|e| format!("无法读取文件类型：{e}"))?;
        let to = dst.join(entry.file_name());
        if ft.is_symlink() {
            let target = std::fs::read_link(entry.path()).map_err(|e| e.to_string())?;
            std::os::unix::fs::symlink(target, &to).map_err(|e| e.to_string())?;
        } else if ft.is_dir() {
            copy_dir_recursive_for_trash(&entry.path(), &to)?;
        } else {
            std::fs::copy(entry.path(), &to).map_err(|e| format!("无法复制文件至回收站：{e}"))?;
        }
    }
    Ok(())
}

#[cfg(all(unix, not(target_os = "macos")))]
fn copy_entry_for_trash(
    src: &Path,
    dst: &Path,
    meta: &std::fs::Metadata,
) -> Result<(), String> {
    if meta.file_type().is_symlink() {
        let target = std::fs::read_link(src).map_err(|e| e.to_string())?;
        std::os::unix::fs::symlink(target, dst).map_err(|e| e.to_string())
    } else if meta.is_dir() {
        copy_dir_recursive_for_trash(src, dst)
    } else {
        std::fs::copy(src, dst)
            .map(|_| ())
            .map_err(|e| format!("无法复制待回收文件：{e}"))
    }
}

#[cfg(all(unix, not(target_os = "macos")))]
fn xdg_path_field(path: &Path) -> String {
    use std::fmt::Write as _;
    use std::os::unix::ffi::OsStrExt;

    let mut out = String::with_capacity(path.as_os_str().len() * 2);
    for &b in path.as_os_str().as_bytes() {
        if b.is_ascii_alphanumeric()
            || matches!(b, b'/' | b'-' | b'_' | b'.' | b'!' | b'~' | b'*' | b'\'' | b'(' | b')')
        {
            out.push(char::from(b));
        } else {
            let _ = write!(out, "%{b:02X}");
        }
    }
    out
}

#[cfg(all(unix, not(target_os = "macos")))]
fn xdg_deletion_date(secs: libc::time_t) -> Result<String, String> {
    let mut local: libc::tm = unsafe { std::mem::zeroed() };
    if unsafe { libc::localtime_r(&secs, &mut local) }.is_null() {
        return Err("无法生成本地回收站删除时间".to_string());
    }
    Ok(format!(
        "{:04}-{:02}-{:02}T{:02}:{:02}:{:02}",
        local.tm_year + 1900,
        local.tm_mon + 1,
        local.tm_mday,
        local.tm_hour,
        local.tm_min,
        local.tm_sec
    ))
}

#[cfg(all(unix, not(target_os = "macos")))]
fn move_to_recycle_bin_xdg(path: &Path) -> Result<(), String> {
    let abs = if path.is_absolute() {
        path.to_path_buf()
    } else {
        std::env::current_dir()
            .map_err(|e| format!("无法解析当前目录：{e}"))?
            .join(path)
    };
    let trash_base = std::env::var_os("XDG_DATA_HOME")
        .map(std::path::PathBuf::from)
        .filter(|p| p.is_absolute())
        .or_else(|| {
            std::env::var_os("HOME")
                .map(std::path::PathBuf::from)
                .filter(|p| p.is_absolute())
                .map(|h| h.join(".local").join("share"))
        })
        .ok_or_else(|| "无法解析 XDG 回收站目录，已取消删除以免永久丢失".to_string())?
        .join("Trash");
    let files_dir = trash_base.join("files");
    let info_dir = trash_base.join("info");
    std::fs::create_dir_all(&files_dir).map_err(|e| format!("无法创建回收站目录：{e}"))?;
    std::fs::create_dir_all(&info_dir).map_err(|e| format!("无法创建回收站元数据目录：{e}"))?;

    let orig_name = abs
        .file_name()
        .and_then(|n| n.to_str())
        .filter(|n| !n.is_empty())
        .unwrap_or("item");
    let mut seq = 0u64;
    let (dest_file, info_file) = loop {
        let candidate = if seq == 0 {
            orig_name.to_string()
        } else {
            format!("{orig_name}.{seq}")
        };
        let df = files_dir.join(&candidate);
        let inf = info_dir.join(format!("{candidate}.trashinfo"));
        if !df.exists() && !inf.exists() {
            break (df, inf);
        }
        seq += 1;
    };

    let secs = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    let deletion_date = xdg_deletion_date(secs as libc::time_t)?;
    let info_body = format!(
        "[Trash Info]\nPath={}\nDeletionDate={}\n",
        xdg_path_field(&abs),
        deletion_date
    );
    crate::extensions::fs_util::atomic_write_str(&info_file, &info_body)
        .map_err(|e| format!("无法写入回收站还原信息：{e}"))?;

    match std::fs::rename(&abs, &dest_file) {
        Ok(()) => {}
        Err(_) => {
            // 跨挂载点（如 /tmp tmpfs -> ~/.local/share/Trash）：先完整复制校验存在后再移除原路径，绝不裸删
            let meta = std::fs::symlink_metadata(&abs)
                .map_err(|e| {
                    let _ = std::fs::remove_file(&info_file);
                    format!("无法读取待回收对象：{e}")
                })?;
            let copy_res = copy_entry_for_trash(&abs, &dest_file, &meta);
            if let Err(e) = copy_res {
                let _ = std::fs::remove_file(&info_file);
                let _ = std::fs::remove_file(&dest_file);
                let _ = std::fs::remove_dir_all(&dest_file);
                return Err(e);
            }
            if std::fs::symlink_metadata(&dest_file).is_err() {
                let _ = std::fs::remove_file(&info_file);
                return Err("未能写入回收站目标文件，已取消删除".to_string());
            }
            let rm_res = if meta.is_dir() {
                std::fs::remove_dir_all(&abs)
            } else {
                std::fs::remove_file(&abs)
            };
            if let Err(e) = rm_res {
                return Err(format!("已复制到回收站但移除原文件失败：{e}"));
            }
        }
    }
    if !path_is_definitely_missing(&abs)? {
        return Err("未能移到回收站，源文件仍在原位".to_string());
    }
    Ok(())
}

#[cfg_attr(not(windows), allow(dead_code))]
fn path_tree_size(path: &Path) -> Result<u64, String> {
    let meta = std::fs::symlink_metadata(path).map_err(|e| format!("无法读取待回收对象大小：{e}"))?;
    // 符号链接与 Windows NTFS 目录联接（Symlink/MountPoint）进回收站仅删除链接本体（0 字节），
    // 不得递归目标目录，同时保留 OneDrive/iCloud 云盘目录的正常容量统计。
    if crate::services::file_identity::is_symlink_or_junction(path, &meta) {
        return Ok(0);
    }
    if meta.is_file() || !meta.is_dir() {
        return Ok(meta.len());
    }
    let mut total = 0u64;
    let mut stack = vec![path.to_path_buf()];
    while let Some(cur) = stack.pop() {
        let entries =
            std::fs::read_dir(&cur).map_err(|e| format!("无法统计待回收目录大小：{e}"))?;
        for entry in entries {
            let entry = entry.map_err(|e| format!("无法统计待回收目录大小：{e}"))?;
            let entry_path = entry.path();
            let meta = std::fs::symlink_metadata(&entry_path)
                .map_err(|e| format!("无法统计待回收目录大小：{e}"))?;
            if crate::services::file_identity::is_symlink_or_junction(&entry_path, &meta) {
                continue;
            }
            if meta.is_dir() {
                stack.push(entry_path);
            } else {
                total = total.saturating_add(meta.len());
            }
        }
    }
    Ok(total)
}

#[cfg(windows)]
fn volume_allows_recycle(path: &Path) -> Result<(), String> {
    use windows_sys::Win32::Storage::FileSystem::GetDriveTypeW;

    // windows-sys 0.59 未再导出这些常量；取值与 Win32 GetDriveTypeW 一致。
    const DRIVE_UNKNOWN: u32 = 0;
    const DRIVE_NO_ROOT_DIR: u32 = 1;
    const DRIVE_REMOTE: u32 = 4;
    const DRIVE_CDROM: u32 = 5;

    let Some(root) = volume_root(path) else {
        return Err("无法确定文件所在卷，已取消删除以免永久丢失".to_string());
    };
    let mut wide: Vec<u16> =
        std::os::windows::ffi::OsStrExt::encode_wide(root.as_os_str()).collect();
    if !wide.last().is_some_and(|c| *c == 0) {
        wide.push(0);
    }
    let drive_type = unsafe { GetDriveTypeW(wide.as_ptr()) };
    if matches!(
        drive_type,
        DRIVE_REMOTE | DRIVE_CDROM | DRIVE_UNKNOWN | DRIVE_NO_ROOT_DIR
    ) {
        return Err("该位置无法移到回收站，已取消删除以免永久丢失".to_string());
    }
    Ok(())
}

#[cfg(windows)]
fn volume_root(path: &Path) -> Option<std::path::PathBuf> {
    let normalized = strip_windows_verbatim_prefix(path);
    let mut cur = if normalized.is_absolute() {
        normalized
    } else {
        std::env::current_dir().ok()?.join(normalized)
    };
    // 盘符根（C:\）或 UNC 根无法再取 parent 的有效根时停止。
    loop {
        match cur.parent() {
            Some(parent) if parent != cur => {
                if parent.as_os_str().is_empty() {
                    break;
                }
                cur = parent.to_path_buf();
            }
            _ => break,
        }
    }
    Some(cur)
}

#[cfg(windows)]
fn query_recycle_capacity(path: &Path) -> Result<RecycleCapacity, String> {
    let used = query_recycle_used(path)?;
    let max = query_recycle_max_bytes(path)?;
    Ok(RecycleCapacity { used, max })
}

/// 官方 SHQUERYRBINFO 仅有已用空间与项目数，不含上限。
#[cfg(windows)]
#[repr(C)]
struct ShQueryRbInfo {
    cb_size: u32,
    size: i64,
    num_items: i64,
}

#[cfg(windows)]
fn query_recycle_used(path: &Path) -> Result<i64, String> {
    use windows_sys::Win32::UI::Shell::SHQueryRecycleBinW;

    let Some(root) = volume_root(path) else {
        return Err("无法确定文件所在卷，已取消删除以免永久丢失".to_string());
    };
    let mut wide: Vec<u16> =
        std::os::windows::ffi::OsStrExt::encode_wide(root.as_os_str()).collect();
    if !wide.last().is_some_and(|c| *c == 0) {
        wide.push(0);
    }
    let mut info = ShQueryRbInfo {
        cb_size: std::mem::size_of::<ShQueryRbInfo>() as u32,
        size: 0,
        num_items: 0,
    };
    let hr =
        unsafe { SHQueryRecycleBinW(wide.as_ptr(), &mut info as *mut ShQueryRbInfo as *mut _) };
    if hr != 0 {
        return Err("无法查询回收站占用，已取消删除以免永久丢失".to_string());
    }
    Ok(info.size.max(0))
}

#[cfg(windows)]
fn query_recycle_max_bytes(path: &Path) -> Result<i64, String> {
    use windows_sys::Win32::Storage::FileSystem::GetVolumeNameForVolumeMountPointW;
    use windows_sys::Win32::System::Registry::{
        RegCloseKey, RegOpenKeyExW, RegQueryValueExW, HKEY_CURRENT_USER, KEY_READ,
    };

    let Some(root) = volume_root(path) else {
        return Err("无法确定文件所在卷，已取消删除以免永久丢失".to_string());
    };
    let mut root_wide: Vec<u16> =
        std::os::windows::ffi::OsStrExt::encode_wide(root.as_os_str()).collect();
    if !root_wide.last().is_some_and(|c| *c == 0) {
        root_wide.push(0);
    }
    let mut volume = [0u16; 80];
    let ok = unsafe {
        GetVolumeNameForVolumeMountPointW(
            root_wide.as_ptr(),
            volume.as_mut_ptr(),
            volume.len() as u32,
        )
    };
    if ok == 0 {
        return Err("无法确定卷标识，已取消删除以免永久丢失".to_string());
    }
    let volume = String::from_utf16_lossy(&volume)
        .trim_end_matches('\0')
        .to_string();
    // GetVolumeNameForVolumeMountPointW 返回 \\?\Volume{GUID}\
    let guid = volume
        .rsplit_once("Volume")
        .map(|(_, rest)| rest.trim_matches('\\'))
        .filter(|s| s.starts_with('{') && s.ends_with('}'))
        .ok_or_else(|| "无法解析卷 GUID，已取消删除以免永久丢失".to_string())?;

    let subkey =
        format!(r"Software\Microsoft\Windows\CurrentVersion\Explorer\BitBucket\Volume\{guid}");
    let mut subkey_wide: Vec<u16> = subkey.encode_utf16().collect();
    subkey_wide.push(0);
    let mut hkey = std::ptr::null_mut();
    let open = unsafe {
        RegOpenKeyExW(
            HKEY_CURRENT_USER,
            subkey_wide.as_ptr(),
            0,
            KEY_READ,
            &mut hkey,
        )
    };
    if open != 0 || hkey.is_null() {
        return Err("无法读取回收站容量设置，已取消删除以免永久丢失".to_string());
    }
    struct KeyGuard(*mut core::ffi::c_void);
    impl Drop for KeyGuard {
        fn drop(&mut self) {
            if !self.0.is_null() {
                unsafe { RegCloseKey(self.0) };
            }
        }
    }
    let _guard = KeyGuard(hkey);

    let read_dword = |name: &str| -> RegistryDword {
        let mut name_wide: Vec<u16> = name.encode_utf16().collect();
        name_wide.push(0);
        let mut data = [0u8; 4];
        let mut data_len = data.len() as u32;
        let mut ty = 0u32;
        let st = unsafe {
            RegQueryValueExW(
                hkey,
                name_wide.as_ptr(),
                std::ptr::null(),
                &mut ty,
                data.as_mut_ptr(),
                &mut data_len,
            )
        };
        interpret_registry_dword(st as i32, ty, data_len, data)
    };
    recycle_max_from_registry(read_dword("NukeOnDelete"), read_dword("MaxCapacity"))
}

#[cfg(windows)]
fn strip_windows_verbatim_prefix(path: &Path) -> std::path::PathBuf {
    let raw = path.to_string_lossy().replace('/', "\\");
    if raw.len() >= 8 && raw.as_bytes()[..8].eq_ignore_ascii_case(br"\\?\UNC\") {
        return std::path::PathBuf::from(format!(r"\\{}", &raw[8..]));
    }
    // 仅剥离驱动器 verbatim 前缀（\\?\C:\...），保留卷 GUID 路径（\\?\Volume{...}\...）以免破坏根前缀。
    if let Some(rest) = raw.strip_prefix(r"\\?\") {
        let bytes = rest.as_bytes();
        if bytes.len() >= 2 && bytes[0].is_ascii_alphabetic() && bytes[1] == b':' {
            return std::path::PathBuf::from(rest);
        }
    }
    std::path::PathBuf::from(raw)
}

#[cfg(windows)]
fn move_to_recycle_bin_windows(path: &Path) -> Result<(), String> {
    volume_allows_recycle(path)?;
    let needed = path_tree_size(path)?;
    let cap = query_recycle_capacity(path)?;
    assess_recycle_capacity(needed, cap)?;
    match recycle_with_ifile_operation(path) {
        Err(e) if is_com_apartment_mismatch(&e) => recycle_on_sta_thread(path),
        other => other,
    }
}

#[cfg(windows)]
fn is_com_apartment_mismatch(err: &str) -> bool {
    err.contains("RPC_E_CHANGED_MODE") || err.contains("0x80010106")
}

#[cfg(windows)]
fn recycle_on_sta_thread(path: &Path) -> Result<(), String> {
    let path = path.to_path_buf();
    let (tx, rx) = std::sync::mpsc::channel();
    std::thread::Builder::new()
        .name("tl-recycle".into())
        .spawn(move || {
            let _ = tx.send(recycle_with_ifile_operation(&path));
        })
        .map_err(|e| format!("无法启动回收站操作线程：{e}"))?;
    rx.recv().map_err(|_| "回收站操作线程已退出".to_string())?
}

#[cfg(windows)]
fn recycle_with_ifile_operation(path: &Path) -> Result<(), String> {
    use windows::core::{GUID, HRESULT, HSTRING};
    use windows::Win32::System::Com::{
        CoCreateInstance, CoInitializeEx, CoUninitialize, CLSCTX_ALL, COINIT_APARTMENTTHREADED,
    };
    use windows::Win32::UI::Shell::{
        IFileOperation, IFileOperationProgressSink, IShellItem, SHCreateItemFromParsingName,
    };

    // windows 0.62 未再导出 CLSID_FileOperation；GUID 来自官方 IFileOperation 类标识。
    const CLSID_FILE_OPERATION: GUID = GUID::from_u128(0x3ad05575_8857_4850_9277_11b85bdb8e09);
    const RPC_E_CHANGED_MODE: HRESULT = HRESULT(0x8001_0106u32 as i32);

    struct ComGuard {
        uninit: bool,
    }
    impl Drop for ComGuard {
        fn drop(&mut self) {
            if self.uninit {
                unsafe { CoUninitialize() };
            }
        }
    }

    // CoInitializeEx 返回 HRESULT。S_OK 与 S_FALSE 都算成功，都必须配对 CoUninitialize。
    let hr = unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED) };
    if hr.is_err() {
        if hr == RPC_E_CHANGED_MODE {
            return Err(format!("RPC_E_CHANGED_MODE：{hr}"));
        }
        return Err(format!("无法初始化回收站组件：{hr}"));
    }
    let _com = ComGuard {
        uninit: com_init_requires_uninit(hr.0),
    };

    let ops: IFileOperation = unsafe {
        CoCreateInstance(&CLSID_FILE_OPERATION, None, CLSCTX_ALL)
            .map_err(|e| format!("无法创建回收站操作：{e}"))?
    };
    // 不设 FOF_NOCONFIRMATION：该标志会把永久删除确认自动答成 Yes。
    // FOFX_EARLYFAILURE + FOF_NOERRORUI：错误必须失败，不能被当成 Continue。
    // 使用锁定的 windows 0.62 FILEOPERATION_FLAGS 常量，不用手写 u32 传入。
    {
        use windows::Win32::UI::Shell::{
            FOFX_EARLYFAILURE as SDK_FOFX_EARLYFAILURE,
            FOFX_RECYCLEONDELETE as SDK_FOFX_RECYCLEONDELETE, FOF_ALLOWUNDO as SDK_FOF_ALLOWUNDO,
            FOF_NOERRORUI as SDK_FOF_NOERRORUI, FOF_SILENT as SDK_FOF_SILENT,
        };
        debug_assert_eq!(SDK_FOFX_EARLYFAILURE.0, FOFX_EARLYFAILURE);
        debug_assert_eq!(SDK_FOFX_RECYCLEONDELETE.0, FOFX_RECYCLEONDELETE);
        debug_assert_eq!(SDK_FOF_ALLOWUNDO.0, FOF_ALLOWUNDO);
        debug_assert_eq!(SDK_FOF_NOERRORUI.0, FOF_NOERRORUI);
        debug_assert_eq!(SDK_FOF_SILENT.0, FOF_SILENT);
        unsafe {
            ops.SetOperationFlags(
                SDK_FOF_ALLOWUNDO
                    | SDK_FOF_NOERRORUI
                    | SDK_FOF_SILENT
                    | SDK_FOFX_RECYCLEONDELETE
                    | SDK_FOFX_EARLYFAILURE,
            )
            .map_err(|e| format!("无法设置回收站操作标志：{e}"))?;
        }
    }

    // SHCreateItemFromParsingName 不接受 `\\?\` 扩展前缀（会报 E_INVALIDARG）：转换为常规解析路径。
    let parsing_path = strip_windows_verbatim_prefix(path);
    let item: IShellItem = unsafe {
        SHCreateItemFromParsingName(&HSTRING::from(parsing_path.as_os_str()), None)
            .map_err(|e| format!("无法打开待回收项：{e}"))?
    };
    let sink: IFileOperationProgressSink = RecycleOnlySink.into();
    unsafe {
        ops.DeleteItem(&item, Some(&sink))
            .map_err(|e| format!("无法加入回收站删除：{e}"))?;
        ops.PerformOperations()
            .map_err(|e| format!("无法移到回收站：{e}"))?;
    }
    let aborted = unsafe { ops.GetAnyOperationsAborted() }
        .map_err(|e| format!("无法确认回收站操作状态：{e}"))?
        .as_bool();
    if aborted {
        return Err("移到回收站被取消".to_string());
    }
    if !path_is_definitely_missing(path)? {
        return Err("未能移到回收站，源文件仍在原位".to_string());
    }
    Ok(())
}

/// 官方 IFileOperationProgressSink：PreDeleteItem 返回错误即取消该删除及后续操作。
/// 缺少 TSF_DELETE_RECYCLE_IF_POSSIBLE 时拒绝，避免降级为永久删除。
#[cfg(windows)]
#[windows::core::implement(windows::Win32::UI::Shell::IFileOperationProgressSink)]
struct RecycleOnlySink;

#[cfg(windows)]
impl windows::Win32::UI::Shell::IFileOperationProgressSink_Impl for RecycleOnlySink_Impl {
    fn StartOperations(&self) -> windows::core::Result<()> {
        Ok(())
    }
    fn FinishOperations(&self, _hrresult: windows::core::HRESULT) -> windows::core::Result<()> {
        Ok(())
    }
    fn PreRenameItem(
        &self,
        _dwflags: u32,
        _psiitem: windows::core::Ref<windows::Win32::UI::Shell::IShellItem>,
        _psznewname: &windows::core::PCWSTR,
    ) -> windows::core::Result<()> {
        Ok(())
    }
    fn PostRenameItem(
        &self,
        _dwflags: u32,
        _psiitem: windows::core::Ref<windows::Win32::UI::Shell::IShellItem>,
        _psznewname: &windows::core::PCWSTR,
        _hrrename: windows::core::HRESULT,
        _psinewlycreated: windows::core::Ref<windows::Win32::UI::Shell::IShellItem>,
    ) -> windows::core::Result<()> {
        Ok(())
    }
    fn PreMoveItem(
        &self,
        _dwflags: u32,
        _psiitem: windows::core::Ref<windows::Win32::UI::Shell::IShellItem>,
        _psidestinationfolder: windows::core::Ref<windows::Win32::UI::Shell::IShellItem>,
        _psznewname: &windows::core::PCWSTR,
    ) -> windows::core::Result<()> {
        Ok(())
    }
    fn PostMoveItem(
        &self,
        _dwflags: u32,
        _psiitem: windows::core::Ref<windows::Win32::UI::Shell::IShellItem>,
        _psidestinationfolder: windows::core::Ref<windows::Win32::UI::Shell::IShellItem>,
        _psznewname: &windows::core::PCWSTR,
        _hrmove: windows::core::HRESULT,
        _psinewlycreated: windows::core::Ref<windows::Win32::UI::Shell::IShellItem>,
    ) -> windows::core::Result<()> {
        Ok(())
    }
    fn PreCopyItem(
        &self,
        _dwflags: u32,
        _psiitem: windows::core::Ref<windows::Win32::UI::Shell::IShellItem>,
        _psidestinationfolder: windows::core::Ref<windows::Win32::UI::Shell::IShellItem>,
        _psznewname: &windows::core::PCWSTR,
    ) -> windows::core::Result<()> {
        Ok(())
    }
    fn PostCopyItem(
        &self,
        _dwflags: u32,
        _psiitem: windows::core::Ref<windows::Win32::UI::Shell::IShellItem>,
        _psidestinationfolder: windows::core::Ref<windows::Win32::UI::Shell::IShellItem>,
        _psznewname: &windows::core::PCWSTR,
        _hrcopy: windows::core::HRESULT,
        _psinewlycreated: windows::core::Ref<windows::Win32::UI::Shell::IShellItem>,
    ) -> windows::core::Result<()> {
        Ok(())
    }
    fn PreDeleteItem(
        &self,
        dwflags: u32,
        _psiitem: windows::core::Ref<windows::Win32::UI::Shell::IShellItem>,
    ) -> windows::core::Result<()> {
        if predelete_must_abort(dwflags) {
            // E_ABORT：取消本次删除及后续排队操作，不降级为永久删除。
            return Err(windows::core::Error::from(windows::core::HRESULT(
                0x8000_4004u32 as i32,
            )));
        }
        Ok(())
    }
    fn PostDeleteItem(
        &self,
        _dwflags: u32,
        _psiitem: windows::core::Ref<windows::Win32::UI::Shell::IShellItem>,
        _hrdelete: windows::core::HRESULT,
        _psinewlycreated: windows::core::Ref<windows::Win32::UI::Shell::IShellItem>,
    ) -> windows::core::Result<()> {
        Ok(())
    }
    fn PreNewItem(
        &self,
        _dwflags: u32,
        _psidestinationfolder: windows::core::Ref<windows::Win32::UI::Shell::IShellItem>,
        _psznewname: &windows::core::PCWSTR,
    ) -> windows::core::Result<()> {
        Ok(())
    }
    fn PostNewItem(
        &self,
        _dwflags: u32,
        _psidestinationfolder: windows::core::Ref<windows::Win32::UI::Shell::IShellItem>,
        _psznewname: &windows::core::PCWSTR,
        _psztemplatename: &windows::core::PCWSTR,
        _dwfileattributes: u32,
        _hrnew: windows::core::HRESULT,
        _psinewitem: windows::core::Ref<windows::Win32::UI::Shell::IShellItem>,
    ) -> windows::core::Result<()> {
        Ok(())
    }
    fn UpdateProgress(&self, _iworktotal: u32, _iworksofar: u32) -> windows::core::Result<()> {
        Ok(())
    }
    fn ResetTimer(&self) -> windows::core::Result<()> {
        Ok(())
    }
    fn PauseTimer(&self) -> windows::core::Result<()> {
        Ok(())
    }
    fn ResumeTimer(&self) -> windows::core::Result<()> {
        Ok(())
    }
}

#[cfg(test)]
thread_local! {
    static TEST_HOOK: std::cell::Cell<Option<fn(&str) -> Result<(), String>>> =
        const { std::cell::Cell::new(None) };
}

#[cfg(test)]
fn test_hook_run(path: &str) -> Option<Result<(), String>> {
    TEST_HOOK.with(|hook| hook.get().map(|f| f(path)))
}

#[cfg(test)]
pub(crate) fn with_recycle_hook<F, R>(hook: fn(&str) -> Result<(), String>, f: F) -> R
where
    F: FnOnce() -> R,
{
    struct Guard;
    impl Drop for Guard {
        fn drop(&mut self) {
            TEST_HOOK.with(|hook| hook.set(None));
        }
    }
    TEST_HOOK.with(|cell| cell.set(Some(hook)));
    let _guard = Guard;
    f()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(all(unix, not(target_os = "macos")))]
    #[test]
    fn xdg_path_field_percent_encodes_raw_path_bytes() {
        use std::os::unix::ffi::OsStringExt;

        let mut bytes = "/tmp/a b%\n中文/".as_bytes().to_vec();
        bytes.push(0xff);
        let path = PathBuf::from(std::ffi::OsString::from_vec(bytes));
        assert_eq!(
            xdg_path_field(&path),
            "/tmp/a%20b%25%0A%E4%B8%AD%E6%96%87/%FF"
        );
    }

    #[cfg(all(unix, not(target_os = "macos")))]
    #[test]
    fn xdg_cross_volume_copy_preserves_dangling_symlink() {
        let unique = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let root = std::env::temp_dir().join(format!(
            "taglauncher-trash-symlink-{}-{unique}",
            std::process::id()
        ));
        std::fs::create_dir_all(&root).unwrap();
        let target = root.join("missing-target");
        let src = root.join("source-link");
        let dst = root.join("copied-link");
        std::os::unix::fs::symlink(&target, &src).unwrap();
        let meta = std::fs::symlink_metadata(&src).unwrap();

        copy_entry_for_trash(&src, &dst, &meta).unwrap();

        assert!(std::fs::symlink_metadata(&dst)
            .unwrap()
            .file_type()
            .is_symlink());
        assert_eq!(std::fs::read_link(&dst).unwrap(), target);
        let _ = std::fs::remove_dir_all(&root);
    }

    #[cfg(all(unix, not(target_os = "macos")))]
    #[test]
    fn xdg_deletion_date_uses_real_local_time() {
        let value = xdg_deletion_date(1_700_000_000).unwrap();
        assert_eq!(value.len(), 19);
        assert_eq!(value.as_bytes()[10], b'T');
        assert_ne!(value, "1970-01-01T00:00:00");
    }

    #[test]
    fn eligibility_rejects_empty_and_network_and_recycle_bin() {
        assert!(assess_recycle_eligibility("")
            .unwrap_err()
            .contains("不能为空"));
        assert!(assess_recycle_eligibility("   ")
            .unwrap_err()
            .contains("不能为空"));
        assert!(assess_recycle_eligibility(r"\\server\share\file.exe")
            .unwrap_err()
            .contains("网络路径"));
        assert!(assess_recycle_eligibility(r"\\?\UNC\server\share\file.exe")
            .unwrap_err()
            .contains("网络路径"));
        assert!(assess_recycle_eligibility(r"C:\$Recycle.Bin\S-1-5-18\file")
            .unwrap_err()
            .contains("回收站"));
        assert!(assess_recycle_eligibility("/Users/alice/.Trash/report.pdf")
            .unwrap_err()
            .contains("回收站"));
        assert!(assess_recycle_eligibility("/Volumes/Ext/.Trashes/501/report.pdf")
            .unwrap_err()
            .contains("回收站"));
        // 本地扩展前缀不是网络路径
        assert!(assess_recycle_eligibility(r"\\?\C:\Users\a\file.exe").is_ok());
        assert!(assess_recycle_eligibility(r"C:\Users\a\file.exe").is_ok());
        assert!(assess_recycle_eligibility(r"D:/docs/report.pdf").is_ok());
    }

    #[test]
    fn missing_path_is_already_gone_success() {
        let missing = std::env::temp_dir()
            .join(format!("__tl_test_recycle_missing_{}__", std::process::id()))
            .join("gone.exe");
        let err_or_ok = move_to_recycle_bin(&missing.to_string_lossy());
        assert_eq!(err_or_ok, Ok(()));
    }

    #[test]
    fn hook_failure_does_not_claim_success() {
        fn deny(_: &str) -> Result<(), String> {
            Err("回收站不可用（测试）".to_string())
        }
        let dir = std::env::temp_dir().join(format!("tl_recycle_hook_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let file = dir.join("keep.bin");
        std::fs::write(&file, b"keep").unwrap();
        let path = file.to_string_lossy().to_string();
        let result = with_recycle_hook(deny, || move_to_recycle_bin(&path));
        assert!(result.unwrap_err().contains("回收站不可用"));
        assert!(file.exists(), "失败不得删除源文件");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn recycle_flags_fail_closed_without_autoconfirm() {
        // 与 Win32 / windows 0.62 SDK 数值对照，禁止再用错误的 0x200 自证。
        assert_eq!(FOFX_EARLYFAILURE, 0x0010_0000);
        assert_eq!(FOF_NOCONFIRMMKDIR, 0x0000_0200);
        let flags = recycle_operation_flags();
        assert_eq!(flags & FOF_NOCONFIRMATION, 0, "不得自动 Yes 永久删除确认");
        assert_eq!(
            flags & FOF_NOCONFIRMMKDIR,
            0,
            "0x200 是 NOCONFIRMMKDIR，不是 EARLYFAILURE"
        );
        assert_eq!(flags & FOFX_RECYCLEONDELETE, FOFX_RECYCLEONDELETE);
        assert_eq!(flags & FOFX_EARLYFAILURE, FOFX_EARLYFAILURE);
        assert_eq!(flags & FOF_NOERRORUI, FOF_NOERRORUI);
        assert_eq!(flags & FOF_ALLOWUNDO, FOF_ALLOWUNDO);
    }

    #[test]
    fn predelete_aborts_when_recycle_flag_missing() {
        assert!(predelete_must_abort(0));
        assert!(predelete_must_abort(0x0001));
        assert!(!predelete_must_abort(TSF_DELETE_RECYCLE_IF_POSSIBLE));
        assert!(!predelete_must_abort(
            TSF_DELETE_RECYCLE_IF_POSSIBLE | 0x0001
        ));
    }

    #[test]
    fn capacity_preflight_rejects_overflow_and_unknown() {
        let cap = RecycleCapacity { used: 80, max: 100 };
        assert!(assess_recycle_capacity(20, cap).is_ok());
        assert!(assess_recycle_capacity(21, cap).is_err());
        assert!(assess_recycle_capacity(1, RecycleCapacity { used: 0, max: 0 }).is_err());
        assert!(assess_recycle_capacity(1, RecycleCapacity { used: 0, max: -1 }).is_err());
        assert!(assess_recycle_capacity(0, RecycleCapacity { used: 10, max: 10 }).is_ok());
        assert!(
            recycle_max_from_registry(RegistryDword::Value(1), RegistryDword::Value(4096)).is_err()
        );
        assert_eq!(
            recycle_max_from_registry(RegistryDword::Value(0), RegistryDword::Value(10)).unwrap(),
            10 * 1024 * 1024
        );
        assert!(recycle_max_from_registry(RegistryDword::Missing, RegistryDword::Missing).is_err());
        assert!(
            recycle_max_from_registry(RegistryDword::Value(0), RegistryDword::Value(0)).is_err()
        );
        assert!(
            recycle_max_from_registry(RegistryDword::Missing, RegistryDword::Value(100)).is_err(),
            "Nuke 缺失不得按正容量放行"
        );
        assert!(
            recycle_max_from_registry(RegistryDword::Value(2), RegistryDword::Value(10)).is_err()
        );
        assert!(
            recycle_max_from_registry(RegistryDword::Invalid, RegistryDword::Value(10)).is_err()
        );
        assert_eq!(
            interpret_registry_dword(0, REG_DWORD, 4, 10u32.to_le_bytes()),
            RegistryDword::Value(10)
        );
        assert_eq!(
            interpret_registry_dword(ERROR_FILE_NOT_FOUND, REG_DWORD, 4, [0; 4]),
            RegistryDword::Missing
        );
        assert_eq!(
            interpret_registry_dword(0, 3, 4, 10u32.to_le_bytes()),
            RegistryDword::Invalid,
            "非 DWORD 即使长度为 4 也必须拒绝"
        );
    }

    #[test]
    fn try_exists_errors_are_not_treated_as_missing() {
        let tmp = std::env::temp_dir().join(format!(
            "tl_recycle_exists_{}_{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let _ = std::fs::remove_file(&tmp);
        assert!(path_is_definitely_missing(&tmp).unwrap());
        std::fs::write(&tmp, b"keep").unwrap();
        assert!(!path_is_definitely_missing(&tmp).unwrap());
        let _ = std::fs::remove_file(&tmp);
        let err = interpret_try_exists(Err(std::io::Error::from(
            std::io::ErrorKind::PermissionDenied,
        )))
        .unwrap_err();
        assert!(err.contains("无法确认文件是否存在"), "{err}");
    }

    #[test]
    fn successful_com_init_including_s_false_requires_uninit() {
        assert!(com_init_requires_uninit(0));
        assert!(com_init_requires_uninit(1), "S_FALSE 也必须 CoUninitialize");
        assert!(!com_init_requires_uninit(0x8001_0106u32 as i32));
    }

    #[cfg(windows)]
    #[test]
    fn strip_windows_verbatim_prefix_and_volume_root_handle_drive_unc_and_guid() {
        assert_eq!(
            strip_windows_verbatim_prefix(Path::new(r"\\?\C:\dir\file.txt")),
            std::path::PathBuf::from(r"C:\dir\file.txt")
        );
        assert_eq!(
            volume_root(Path::new(r"\\?\C:\dir\file.txt")),
            Some(std::path::PathBuf::from(r"C:\"))
        );
        assert_eq!(
            strip_windows_verbatim_prefix(Path::new(r"\\?\UNC\srv\share\a.txt")),
            std::path::PathBuf::from(r"\\srv\share\a.txt")
        );
        let guid = r"\\?\Volume{01234567-89ab-cdef-0123-456789abcdef}\a.txt";
        assert_eq!(
            strip_windows_verbatim_prefix(Path::new(guid)),
            std::path::PathBuf::from(guid),
            "卷 GUID 路径不得被剥离成无效相对路径"
        );
    }
}
