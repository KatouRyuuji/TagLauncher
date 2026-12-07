//! 对象身份：用磁盘卷序列号（NTFS VolumeSerial / Unix st_dev）+ 文件ID（NTFS FileIndex / APFS·POSIX ino）
//! 标识同一个文件/文件夹，使其在同一磁盘卷内重命名/移动后仍可被追踪并 O(1) 重定位到新路径。
//!
//! - Windows：单次 `CreateFileW` + `GetFileInformationByHandle` 快速探针，`OpenFileById` + `GetFinalPathNameByHandleW` O(1) 反查；
//! - macOS：单次 `stat` 采集 `st_dev`、`st_ino`、`st_birthtime` 与 `SF_DATALESS`（iCloud 未水合云占位守卫），
//!   重定位经 Darwin 内核 `fsgetpath(fsid_t, ino)` O(1) 反查 APFS / HFS+ 当前路径；
//! - 其他 Unix：`MetadataExt` 采集 `(dev, ino)` 并在同卷工作目录树内复用缓存反查。

use std::io::{Read, Seek, SeekFrom};
use std::path::Path;

#[cfg(windows)]
use std::os::windows::ffi::OsStrExt;
#[cfg(windows)]
use windows_sys::Win32::Foundation::{CloseHandle, FILETIME, HANDLE, INVALID_HANDLE_VALUE};
#[cfg(windows)]
use windows_sys::Win32::Storage::FileSystem::{
    CreateFileW, GetFileAttributesW, GetFileInformationByHandle, GetFinalPathNameByHandleW,
    GetLogicalDriveStringsW, OpenFileById, BY_HANDLE_FILE_INFORMATION, FILE_ATTRIBUTE_DIRECTORY,
    FILE_ATTRIBUTE_OFFLINE, FILE_FLAG_BACKUP_SEMANTICS, FILE_ID_DESCRIPTOR, FILE_ID_DESCRIPTOR_0,
    FILE_LIST_DIRECTORY, FILE_NAME_NORMALIZED, FILE_READ_ATTRIBUTES, FILE_SHARE_DELETE,
    FILE_SHARE_READ, FILE_SHARE_WRITE, INVALID_FILE_ATTRIBUTES, OPEN_EXISTING,
};

#[cfg(windows)]
const SHARE_ALL: u32 = FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE;
#[cfg(windows)]
const FILE_ATTRIBUTE_RECALL_ON_OPEN: u32 = 0x0004_0000;
#[cfg(windows)]
const FILE_ATTRIBUTE_RECALL_ON_DATA_ACCESS: u32 = 0x0040_0000;
#[cfg(windows)]
const CLOUD_PLACEHOLDER_MASK: u32 =
    FILE_ATTRIBUTE_OFFLINE | FILE_ATTRIBUTE_RECALL_ON_OPEN | FILE_ATTRIBUTE_RECALL_ON_DATA_ACCESS;

/// Windows `FILETIME`（1601-01-01 起 100ns 刻度）与 Unix 纪元（1970-01-01）的秒差。
#[cfg(windows)]
const WINDOWS_TO_UNIX_EPOCH_SECS: i64 = 11_644_473_600;

/// macOS `stat.st_flags` 中的 `SF_DATALESS`（APFS 云端未水合占位符，如 iCloud Drive 仅云端文件）。
#[cfg(target_os = "macos")]
const MACOS_SF_DATALESS: u32 = 0x4000_0000;

/// 文件身份：卷序列号 + 文件索引（NTFS / APFS / HFS+ / ext4 上跨重命名与同卷移动稳定）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct FileIdentity {
    pub volume_serial: u32,
    pub file_id: u64,
}

impl FileIdentity {
    pub fn file_id_hex(&self) -> String {
        format!("{:016x}", self.file_id)
    }

    pub fn parse_file_id_hex(s: &str) -> Option<u64> {
        u64::from_str_radix(s.trim(), 16).ok()
    }
}

/// 单句柄综合探测结果：供批量导入与后台对账一次系统调用拿到全部元数据。
#[derive(Debug, Clone, Copy)]
pub struct FastPathProbe {
    pub is_dir: bool,
    pub is_cloud_placeholder: bool,
    pub identity: Option<FileIdentity>,
    pub size: u64,
    pub fs_created_at: Option<i64>,
    pub fs_modified_at: Option<i64>,
}

#[cfg(windows)]
#[inline]
fn filetime_to_unix_secs(ft: FILETIME) -> Option<i64> {
    let ticks = ((ft.dwHighDateTime as u64) << 32) | (ft.dwLowDateTime as u64);
    if ticks == 0 {
        return None;
    }
    let secs = (ticks / 10_000_000) as i64 - WINDOWS_TO_UNIX_EPOCH_SECS;
    (secs >= 0).then_some(secs)
}

/// 单次系统调用获取文件/目录存在性、类型、云占位状态、文件身份与时间戳（避免逐项 4~6 次重复 stat/open）。
#[cfg(windows)]
pub fn probe_path_fast(path: &str) -> Option<FastPathProbe> {
    let handle = open_metadata_handle(path)?;
    let mut info: BY_HANDLE_FILE_INFORMATION = unsafe { std::mem::zeroed() };
    let ok = unsafe { GetFileInformationByHandle(handle, &mut info) };
    unsafe { CloseHandle(handle) };
    if ok == 0 {
        return None;
    }
    let file_id = ((info.nFileIndexHigh as u64) << 32) | (info.nFileIndexLow as u64);
    let identity = (file_id != 0).then_some(FileIdentity {
        volume_serial: info.dwVolumeSerialNumber,
        file_id,
    });
    let size = ((info.nFileSizeHigh as u64) << 32) | (info.nFileSizeLow as u64);
    Some(FastPathProbe {
        is_dir: (info.dwFileAttributes & FILE_ATTRIBUTE_DIRECTORY) != 0,
        is_cloud_placeholder: (info.dwFileAttributes & CLOUD_PLACEHOLDER_MASK) != 0,
        identity,
        size,
        fs_created_at: filetime_to_unix_secs(info.ftCreationTime),
        fs_modified_at: filetime_to_unix_secs(info.ftLastWriteTime),
    })
}

/// 判断路径是否为真正的符号链接或 Windows NTFS 目录联接（Mount Point / Junction）。
/// 与 `import_paths.rs` 同口径：Windows 下 OneDrive / iCloud / Dropbox 等云端占位符也会带
/// `FILE_ATTRIBUTE_REPARSE_POINT`（tag `IO_REPARSE_TAG_CLOUD* = 0x9000_xxxx`），不得误判为链接。
pub fn is_symlink_or_junction(path: &Path, meta: &std::fs::Metadata) -> bool {
    if meta.file_type().is_symlink() {
        return true;
    }
    #[cfg(windows)]
    {
        use std::os::windows::ffi::OsStrExt;
        use std::os::windows::fs::MetadataExt;
        use windows_sys::Win32::Foundation::INVALID_HANDLE_VALUE;
        use windows_sys::Win32::Storage::FileSystem::{
            FindClose, FindFirstFileW, FILE_ATTRIBUTE_REPARSE_POINT, WIN32_FIND_DATAW,
        };
        const IO_REPARSE_TAG_SYMLINK: u32 = 0xA000_000C;
        const IO_REPARSE_TAG_MOUNT_POINT: u32 = 0xA000_0003;

        if (meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT) == 0 {
            return false;
        }
        let raw = path.to_string_lossy();
        let trimmed = raw.trim_end_matches(['\\', '/']);
        if trimmed.is_empty() || trimmed.ends_with(':') {
            return false;
        }
        let wide: Vec<u16> = std::ffi::OsStr::new(trimmed)
            .encode_wide()
            .chain(std::iter::once(0))
            .collect();
        let mut data: WIN32_FIND_DATAW = unsafe { std::mem::zeroed() };
        let handle = unsafe { FindFirstFileW(wide.as_ptr(), &mut data) };
        if handle == INVALID_HANDLE_VALUE {
            return false;
        }
        unsafe { FindClose(handle) };
        return (data.dwFileAttributes & FILE_ATTRIBUTE_REPARSE_POINT) != 0
            && matches!(
                data.dwReserved0,
                IO_REPARSE_TAG_SYMLINK | IO_REPARSE_TAG_MOUNT_POINT
            );
    }
    #[cfg(not(windows))]
    {
        let _ = path;
        false
    }
}

#[cfg(target_os = "macos")]
fn fold_uuid_to_u32(uuid: [u8; 16]) -> u32 {
    let a = u32::from_le_bytes([uuid[0], uuid[1], uuid[2], uuid[3]]);
    let b = u32::from_le_bytes([uuid[4], uuid[5], uuid[6], uuid[7]]);
    let c = u32::from_le_bytes([uuid[8], uuid[9], uuid[10], uuid[11]]);
    let d = u32::from_le_bytes([uuid[12], uuid[13], uuid[14], uuid[15]]);
    a ^ b.rotate_left(7) ^ c.rotate_left(13) ^ d.rotate_left(19)
}

#[cfg(target_os = "macos")]
fn macos_mount_volume_uuid_key(mount_path: *const libc::c_char) -> Option<u32> {
    const ATTR_BIT_MAP_COUNT: u16 = 5;
    #[repr(C, align(4))]
    struct VolUuidBuf {
        length: u32,
        uuid: [u8; 16],
    }
    let mut list = libc::attrlist {
        bitmapcount: ATTR_BIT_MAP_COUNT,
        reserved: 0,
        commonattr: 0,
        volattr: libc::ATTR_VOL_INFO | libc::ATTR_VOL_UUID,
        dirattr: 0,
        fileattr: 0,
        forkattr: 0,
    };
    let mut buf = VolUuidBuf {
        length: 0,
        uuid: [0u8; 16],
    };
    let rc = unsafe {
        libc::getattrlist(
            mount_path,
            (&mut list as *mut libc::attrlist).cast(),
            (&mut buf as *mut VolUuidBuf).cast(),
            std::mem::size_of::<VolUuidBuf>(),
            0,
        )
    };
    if rc != 0 || (buf.length as usize) < std::mem::size_of::<VolUuidBuf>() {
        return None;
    }
    if buf.uuid == [0u8; 16] {
        return None;
    }
    let key = fold_uuid_to_u32(buf.uuid);
    (key != 0).then_some(key)
}

#[cfg(target_os = "macos")]
fn macos_volume_serial(c_path: &std::ffi::CString, fallback_dev: u32) -> u32 {
    let mut sfs: libc::statfs = unsafe { std::mem::zeroed() };
    if unsafe { libc::statfs(c_path.as_ptr(), &mut sfs) } == 0 {
        if let Some(key) = macos_mount_volume_uuid_key(sfs.f_mntonname.as_ptr()) {
            return key;
        }
    }
    fallback_dev
}

#[cfg(target_os = "macos")]
pub fn probe_path_fast(path: &str) -> Option<FastPathProbe> {
    use std::ffi::CString;
    use std::os::unix::ffi::OsStrExt;
    let c_path = CString::new(Path::new(path).as_os_str().as_bytes()).ok()?;
    let mut st: libc::stat = unsafe { std::mem::zeroed() };
    if unsafe { libc::stat(c_path.as_ptr(), &mut st) } != 0 {
        return None;
    }
    let is_dir = (st.st_mode & libc::S_IFMT) == libc::S_IFDIR;
    let is_dataless =
        (st.st_flags & MACOS_SF_DATALESS) != 0 || is_icloud_stub_filename(Path::new(path));
    let file_id = st.st_ino;
    let identity = (file_id != 0).then(|| FileIdentity {
        volume_serial: macos_volume_serial(&c_path, st.st_dev as u32),
        file_id,
    });
    let fs_created_at = (st.st_birthtime > 0).then_some(st.st_birthtime);
    let fs_modified_at = (st.st_mtime >= 0).then_some(st.st_mtime);
    Some(FastPathProbe {
        is_dir,
        is_cloud_placeholder: is_dataless,
        identity,
        size: st.st_size.max(0) as u64,
        fs_created_at,
        fs_modified_at,
    })
}

#[cfg(all(unix, not(target_os = "macos")))]
pub fn probe_path_fast(path: &str) -> Option<FastPathProbe> {
    use std::os::unix::fs::MetadataExt;
    let meta = std::fs::metadata(path).ok()?;
    let file_id = meta.ino();
    let identity = (file_id != 0).then_some(FileIdentity {
        volume_serial: meta.dev() as u32,
        file_id,
    });
    let to_secs = |t: std::io::Result<std::time::SystemTime>| -> Option<i64> {
        t.ok()?
            .duration_since(std::time::UNIX_EPOCH)
            .ok()
            .and_then(|d| i64::try_from(d.as_secs()).ok())
    };
    Some(FastPathProbe {
        is_dir: meta.is_dir(),
        is_cloud_placeholder: is_icloud_stub_filename(Path::new(path)),
        identity,
        size: meta.len(),
        fs_created_at: to_secs(meta.created()),
        fs_modified_at: to_secs(meta.modified()),
    })
}

/// 捕获给定路径的文件身份。
#[cfg(windows)]
pub fn get_identity(path: &str) -> Option<FileIdentity> {
    let handle = open_metadata_handle(path)?;
    let identity = identity_from_handle(handle);
    unsafe { CloseHandle(handle) };
    identity
}

#[cfg(target_os = "macos")]
pub fn get_identity(path: &str) -> Option<FileIdentity> {
    use std::ffi::CString;
    use std::os::unix::ffi::OsStrExt;
    let c_path = CString::new(Path::new(path).as_os_str().as_bytes()).ok()?;
    let mut st: libc::stat = unsafe { std::mem::zeroed() };
    if unsafe { libc::stat(c_path.as_ptr(), &mut st) } != 0 {
        return None;
    }
    let file_id = st.st_ino;
    (file_id != 0).then(|| FileIdentity {
        volume_serial: macos_volume_serial(&c_path, st.st_dev as u32),
        file_id,
    })
}

#[cfg(all(unix, not(target_os = "macos")))]
pub fn get_identity(path: &str) -> Option<FileIdentity> {
    use std::os::unix::fs::MetadataExt;
    let meta = std::fs::metadata(path).ok()?;
    let file_id = meta.ino();
    (file_id != 0).then_some(FileIdentity {
        volume_serial: meta.dev() as u32,
        file_id,
    })
}

#[cfg(windows)]
fn identity_from_handle(handle: HANDLE) -> Option<FileIdentity> {
    let mut info: BY_HANDLE_FILE_INFORMATION = unsafe { std::mem::zeroed() };
    let ok = unsafe { GetFileInformationByHandle(handle, &mut info) };
    if ok == 0 {
        return None;
    }
    let file_id = ((info.nFileIndexHigh as u64) << 32) | (info.nFileIndexLow as u64);
    if file_id == 0 {
        return None;
    }
    Some(FileIdentity {
        volume_serial: info.dwVolumeSerialNumber,
        file_id,
    })
}

#[cfg(windows)]
fn open_metadata_handle(path: &str) -> Option<HANDLE> {
    let wide = to_wide(path);
    let handle = unsafe {
        CreateFileW(
            wide.as_ptr(),
            FILE_READ_ATTRIBUTES,
            SHARE_ALL,
            std::ptr::null(),
            OPEN_EXISTING,
            FILE_FLAG_BACKUP_SEMANTICS,
            std::ptr::null_mut(),
        )
    };
    if handle == INVALID_HANDLE_VALUE {
        None
    } else {
        Some(handle)
    }
}

pub fn resolve_path(identity: FileIdentity, hint_path: &str) -> Option<String> {
    FileResolver::default().resolve(identity, hint_path)
}

#[cfg(windows)]
struct VolumeHandle(HANDLE);

#[cfg(windows)]
impl Drop for VolumeHandle {
    fn drop(&mut self) {
        unsafe { CloseHandle(self.0) };
    }
}

#[cfg(not(windows))]
#[derive(Default)]
struct VolumeSlot {
    #[cfg(not(target_os = "macos"))]
    search_root: std::path::PathBuf,
    #[cfg(not(target_os = "macos"))]
    inode_cache: std::collections::HashMap<u64, String>,
}

#[cfg(target_os = "macos")]
#[repr(C)]
#[derive(Clone, Copy)]
struct MacosFsid {
    val: [libc::c_int; 2],
}

/// 单次对账期间复用卷句柄/卷缓存和盘符枚举，释放解析器时自动回收。
#[derive(Default)]
pub struct FileResolver {
    #[cfg_attr(not(windows), allow(dead_code))]
    roots: Option<Vec<String>>,
    #[cfg(windows)]
    volumes: std::collections::HashMap<String, Option<VolumeHandle>>,
    #[cfg(not(windows))]
    volumes: std::collections::HashMap<String, Option<VolumeSlot>>,
    #[cfg(target_os = "macos")]
    macos_mounts: Option<Vec<(Option<u32>, MacosFsid)>>,
}

#[cfg(windows)]
impl FileResolver {
    pub fn resolve(&mut self, identity: FileIdentity, hint_path: &str) -> Option<String> {
        let preferred = drive_root_of(hint_path).or_else(|| unc_root_of(hint_path));
        if let Some(root) = preferred.as_deref() {
            if let Some(path) = self.resolve_on_volume(root, identity) {
                return Some(path);
            }
        }
        let roots = self.roots.get_or_insert_with(logical_drive_roots).clone();
        for root in roots {
            if preferred
                .as_ref()
                .is_some_and(|hint| hint.eq_ignore_ascii_case(&root))
            {
                continue;
            }
            if let Some(path) = self.resolve_on_volume(&root, identity) {
                return Some(path);
            }
        }
        None
    }

    fn resolve_on_volume(&mut self, root: &str, identity: FileIdentity) -> Option<String> {
        let volume = self
            .volumes
            .entry(root.to_ascii_lowercase())
            .or_insert_with(|| open_volume(root));
        let handle = volume.as_ref()?.0;
        let (resolved_identity, path) = open_by_id_on_volume(handle, identity.file_id)?;
        (resolved_identity == identity).then_some(path)
    }
}

#[cfg(not(windows))]
impl FileResolver {
    pub fn resolve(&mut self, identity: FileIdentity, hint_path: &str) -> Option<String> {
        let vol_key = format!("dev:{:08x}", identity.volume_serial);

        #[cfg(target_os = "macos")]
        {
            let _ = hint_path;
            self.volumes
                .entry(vol_key)
                .or_insert_with(|| Some(VolumeSlot::default()));
            let mounts = self.macos_mounts.get_or_insert_with(macos_collect_local_mounts);
            return macos_fsgetpath(identity, mounts);
        }

        #[cfg(not(target_os = "macos"))]
        {
            let slot_opt = self.volumes.entry(vol_key).or_insert_with(|| {
                let root = unix_hint_anchor(hint_path, identity.volume_serial)?;
                Some(VolumeSlot {
                    search_root: root,
                    inode_cache: std::collections::HashMap::new(),
                })
            });
            let slot = slot_opt.as_mut()?;
            if let Some(cached) = slot.inode_cache.get(&identity.file_id) {
                if get_identity(cached) == Some(identity) {
                    return Some(cached.clone());
                }
                slot.inode_cache.remove(&identity.file_id);
            }
            scan_unix_tree_for_inode(
                &slot.search_root,
                identity,
                &mut slot.inode_cache,
                50_000,
            )
        }
    }
}

#[cfg(target_os = "macos")]
fn macos_collect_local_mounts() -> Vec<(Option<u32>, MacosFsid)> {
    let mut out = Vec::new();
    let count = unsafe { libc::getfsstat(std::ptr::null_mut(), 0, libc::MNT_NOWAIT) };
    if count <= 0 {
        return out;
    }
    let cap = (count as usize) + 8;
    let mut mounts: Vec<libc::statfs> = vec![unsafe { std::mem::zeroed() }; cap];
    let buf_bytes = (mounts.len() * std::mem::size_of::<libc::statfs>()) as libc::c_int;
    let actual = unsafe { libc::getfsstat(mounts.as_mut_ptr(), buf_bytes, libc::MNT_NOWAIT) };
    if actual <= 0 {
        return out;
    }
    for m in &mounts[..(actual as usize).min(mounts.len())] {
        // 跳过远程 SMB/NFS/FUSE 挂载：fsgetpath 仅支持本地卷，避免 getattrlist 在断网远端卷上同步卡死。
        if (m.f_flags & (libc::MNT_LOCAL as u32)) == 0 {
            continue;
        }
        let fsid: MacosFsid = unsafe { *(&m.f_fsid as *const libc::fsid_t as *const MacosFsid) };
        let uuid_key = macos_mount_volume_uuid_key(m.f_mntonname.as_ptr());
        out.push((uuid_key, fsid));
    }
    out
}

#[cfg(target_os = "macos")]
fn macos_fsgetpath(identity: FileIdentity, mounts: &[(Option<u32>, MacosFsid)]) -> Option<String> {
    extern "C" {
        fn fsgetpath(
            buf: *mut libc::c_char,
            buflen: libc::size_t,
            fsid: *mut MacosFsid,
            obj_id: u64,
        ) -> libc::ssize_t;
    }
    let try_fsid = |mut fsid: MacosFsid| -> Option<String> {
        let mut buf = vec![0u8; 4096];
        let n = unsafe {
            fsgetpath(
                buf.as_mut_ptr() as *mut libc::c_char,
                buf.len(),
                &mut fsid,
                identity.file_id,
            )
        };
        if n <= 0 {
            return None;
        }
        let end = buf[..n as usize]
            .iter()
            .position(|&b| b == 0)
            .unwrap_or(n as usize);
        std::str::from_utf8(&buf[..end]).ok().map(str::to_string)
    };

    let verify_legacy_dev = |resolved: &str| -> bool {
        use std::ffi::CString;
        use std::os::unix::ffi::OsStrExt;
        let Ok(c_path) = CString::new(Path::new(resolved).as_os_str().as_bytes()) else {
            return false;
        };
        let mut st: libc::stat = unsafe { std::mem::zeroed() };
        let stat_ok = unsafe { libc::stat(c_path.as_ptr(), &mut st) == 0 };
        stat_ok
            && st.st_ino == identity.file_id
            && (st.st_dev as u32) == identity.volume_serial
    };

    // 优先遍历本地已挂载卷，先按持久 ATTR_VOL_UUID 键反查真实 statfs.f_fsid（重挂/重启后依然精准定位）；
    // 若未命中再兼容升级前遗留的裸 st_dev 记录（按 live stat 的 st_ino + st_dev 双重核验，避免被新 UUID 键误拒）。
    for &(uuid_key, fsid) in mounts {
        if uuid_key == Some(identity.volume_serial) {
            if let Some(resolved) = try_fsid(fsid) {
                if get_identity(&resolved) == Some(identity) {
                    return Some(resolved);
                }
            }
        }
    }
    for &(_, fsid) in mounts {
        if (fsid.val[0] as u32) == identity.volume_serial {
            if let Some(resolved) = try_fsid(fsid) {
                if verify_legacy_dev(&resolved) {
                    return Some(resolved);
                }
            }
        }
    }

    try_fsid(MacosFsid {
        val: [identity.volume_serial as libc::c_int, 0],
    })
    .filter(|resolved| get_identity(resolved) == Some(identity) || verify_legacy_dev(resolved))
}

#[cfg(all(unix, not(target_os = "macos")))]
fn unix_hint_anchor(hint_path: &str, expected_dev: u32) -> Option<std::path::PathBuf> {
    use std::os::unix::fs::MetadataExt;
    let p = Path::new(hint_path);
    let mut best: Option<std::path::PathBuf> = None;
    let mut cur = p.parent();
    let mut climbed = 0usize;
    while let Some(dir) = cur {
        if dir.as_os_str().is_empty() || dir == Path::new("/") {
            break;
        }
        if let Ok(meta) = std::fs::metadata(dir) {
            if (meta.dev() as u32) == expected_dev {
                best = Some(dir.to_path_buf());
                climbed += 1;
                if climbed >= 2 {
                    break;
                }
            } else if best.is_some() {
                break;
            }
        }
        cur = dir.parent();
    }
    best
}

#[cfg(all(unix, not(target_os = "macos")))]
fn scan_unix_tree_for_inode(
    root: &Path,
    target: FileIdentity,
    cache: &mut std::collections::HashMap<u64, String>,
    mut budget: usize,
) -> Option<String> {
    use std::os::unix::fs::MetadataExt;
    let mut stack = vec![root.to_path_buf()];
    let mut hit: Option<String> = None;
    while let Some(dir) = stack.pop() {
        let Ok(rd) = std::fs::read_dir(&dir) else {
            continue;
        };
        for entry in rd.flatten() {
            if budget == 0 {
                return hit;
            }
            budget -= 1;
            let Ok(ft) = entry.file_type() else {
                continue;
            };
            if ft.is_symlink() {
                continue;
            }
            let Ok(meta) = entry.metadata() else {
                continue;
            };
            if (meta.dev() as u32) != target.volume_serial {
                continue;
            }
            let path = entry.path();
            let path_str = path.to_string_lossy().into_owned();
            cache.insert(meta.ino(), path_str.clone());
            if meta.ino() == target.file_id {
                hit = Some(path_str);
            }
            if ft.is_dir() {
                let name = entry.file_name();
                let s = name.to_string_lossy();
                if s != ".git" && s != "node_modules" && s != "target" {
                    stack.push(path);
                }
            }
        }
        if hit.is_some() {
            break;
        }
    }
    hit
}

#[cfg_attr(not(windows), allow(dead_code))]
fn drive_root_of(path: &str) -> Option<String> {
    let normalized = path.strip_prefix(r"\\?\").unwrap_or(path);
    let bytes = normalized.as_bytes();
    if bytes.len() >= 2 && bytes[1] == b':' && bytes[0].is_ascii_alphabetic() {
        Some(format!("{}:\\", bytes[0] as char))
    } else {
        None
    }
}

#[cfg_attr(not(windows), allow(dead_code))]
fn unc_root_of(path: &str) -> Option<String> {
    let body = if let Some(rest) = path.strip_prefix(r"\\?\UNC\") {
        rest
    } else if path.starts_with(r"\\?\") {
        return None;
    } else {
        path.strip_prefix(r"\\")?
    };
    let mut parts = body.splitn(3, '\\');
    let server = parts.next()?;
    let share = parts.next()?;
    if server.is_empty() || share.is_empty() {
        return None;
    }
    Some(format!(r"\\{}\{}\", server, share))
}

#[cfg(windows)]
fn logical_drive_roots() -> Vec<String> {
    let mut buf = [0u16; 512];
    let len = unsafe { GetLogicalDriveStringsW(buf.len() as u32, buf.as_mut_ptr()) };
    if len == 0 || len as usize > buf.len() {
        return Vec::new();
    }
    buf[..len as usize]
        .split(|&c| c == 0)
        .filter(|s| !s.is_empty())
        .map(|s| String::from_utf16_lossy(s))
        .collect()
}

#[cfg(windows)]
fn open_volume(volume_root: &str) -> Option<VolumeHandle> {
    let root_wide = to_wide(volume_root);
    let hvol = unsafe {
        CreateFileW(
            root_wide.as_ptr(),
            FILE_LIST_DIRECTORY | FILE_READ_ATTRIBUTES,
            SHARE_ALL,
            std::ptr::null(),
            OPEN_EXISTING,
            FILE_FLAG_BACKUP_SEMANTICS,
            std::ptr::null_mut(),
        )
    };
    if hvol == INVALID_HANDLE_VALUE {
        None
    } else {
        Some(VolumeHandle(hvol))
    }
}

#[cfg(windows)]
fn open_by_id_on_volume(hvol: HANDLE, file_id: u64) -> Option<(FileIdentity, String)> {
    let descriptor = FILE_ID_DESCRIPTOR {
        dwSize: std::mem::size_of::<FILE_ID_DESCRIPTOR>() as u32,
        Type: 0,
        Anonymous: FILE_ID_DESCRIPTOR_0 {
            FileId: file_id as i64,
        },
    };
    let hfile = unsafe {
        OpenFileById(
            hvol,
            &descriptor,
            0,
            SHARE_ALL,
            std::ptr::null(),
            FILE_FLAG_BACKUP_SEMANTICS,
        )
    };
    if hfile == INVALID_HANDLE_VALUE {
        return None;
    }

    let identity = identity_from_handle(hfile);
    let path = final_path_by_handle(hfile);
    unsafe { CloseHandle(hfile) };
    match (identity, path) {
        (Some(id), Some(p)) => Some((id, p)),
        _ => None,
    }
}

#[cfg(windows)]
fn final_path_by_handle(handle: HANDLE) -> Option<String> {
    let mut buf = vec![0u16; 1024];
    loop {
        let needed = unsafe {
            GetFinalPathNameByHandleW(
                handle,
                buf.as_mut_ptr(),
                buf.len() as u32,
                FILE_NAME_NORMALIZED,
            )
        };
        if needed == 0 {
            return None;
        }
        if needed as usize >= buf.len() {
            buf = vec![0u16; needed as usize + 1];
            continue;
        }
        let raw = String::from_utf16_lossy(&buf[..needed as usize]);
        return Some(strip_extended_prefix(&raw));
    }
}

#[cfg_attr(not(windows), allow(dead_code))]
fn strip_extended_prefix(path: &str) -> String {
    if let Some(rest) = path.strip_prefix(r"\\?\UNC\") {
        format!(r"\\{}", rest)
    } else if let Some(rest) = path.strip_prefix(r"\\?\") {
        rest.to_string()
    } else {
        path.to_string()
    }
}

#[cfg(windows)]
fn to_wide(s: &str) -> Vec<u16> {
    std::ffi::OsStr::new(s)
        .encode_wide()
        .chain(std::iter::once(0))
        .collect()
}

// ─────────────────────────────────────────────────────────────────────────
// 内容签名：跨盘符移动后的兜底重定位
// ─────────────────────────────────────────────────────────────────────────

const SIGNATURE_SAMPLE: u64 = 16 * 1024;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct FileSignature {
    pub size: u64,
    pub head_hash: u64,
    pub tail_hash: u64,
}

fn fnv1a_64(bytes: &[u8]) -> u64 {
    let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
    for &b in bytes {
        hash ^= b as u64;
        hash = hash.wrapping_mul(0x0000_0100_0000_01b3);
    }
    hash
}

/// iCloud Drive 未下载到本地的占位文件名形如 `.Report.pdf.icloud`。
#[cfg_attr(windows, allow(dead_code))]
pub fn is_icloud_stub_filename(path: &Path) -> bool {
    let Some(name) = path.file_name().and_then(|n| n.to_str()) else {
        return false;
    };
    name.starts_with('.') && name.len() > 8 && name.to_ascii_lowercase().ends_with(".icloud")
}

/// 判断路径是否为云盘未水合占位符（OneDrive RecallOnDataAccess / macOS APFS `SF_DATALESS` / `.icloud` 占位）。
pub fn is_cloud_placeholder_path(path: &str) -> bool {
    is_cloud_placeholder_attr(path)
}

#[cfg(windows)]
fn is_cloud_placeholder_attr(path: &str) -> bool {
    // 同步盘或 SMB 上的 .icloud 占位文件同样不得读取内容计算签名。
    if is_icloud_stub_filename(Path::new(path)) {
        return true;
    }
    let wide = to_wide(path);
    let attrs = unsafe { GetFileAttributesW(wide.as_ptr()) };
    attrs != INVALID_FILE_ATTRIBUTES && (attrs & CLOUD_PLACEHOLDER_MASK) != 0
}

#[cfg(target_os = "macos")]
fn is_cloud_placeholder_attr(path: &str) -> bool {
    use std::ffi::CString;
    use std::os::unix::ffi::OsStrExt;
    if is_icloud_stub_filename(Path::new(path)) {
        return true;
    }
    let Ok(c_path) = CString::new(Path::new(path).as_os_str().as_bytes()) else {
        return false;
    };
    let mut st: libc::stat = unsafe { std::mem::zeroed() };
    unsafe { libc::lstat(c_path.as_ptr(), &mut st) == 0 && (st.st_flags & MACOS_SF_DATALESS) != 0 }
}

#[cfg(all(not(windows), not(target_os = "macos")))]
fn is_cloud_placeholder_attr(path: &str) -> bool {
    is_icloud_stub_filename(Path::new(path))
}

/// 计算文件内容签名。仅对**已水合本地文件**生效（目录/云端未水合占位符/空文件/读失败返回 None）。
/// 使用栈上 16KB 缓冲区，零堆内存分配。
pub fn compute_signature(path: &str) -> Option<FileSignature> {
    if is_cloud_placeholder_attr(path) {
        return None;
    }
    let mut file = std::fs::File::open(Path::new(path)).ok()?;
    let meta = file.metadata().ok()?;
    if !meta.is_file() {
        return None;
    }
    let size = meta.len();
    if size == 0 {
        return None;
    }

    let head_len = size.min(SIGNATURE_SAMPLE) as usize;
    let mut buf = [0u8; SIGNATURE_SAMPLE as usize];
    file.read_exact(&mut buf[..head_len]).ok()?;
    let head_hash = fnv1a_64(&buf[..head_len]);

    let tail_hash = if size <= SIGNATURE_SAMPLE {
        head_hash
    } else {
        file.seek(SeekFrom::Start(size - SIGNATURE_SAMPLE)).ok()?;
        file.read_exact(&mut buf).ok()?;
        fnv1a_64(&buf)
    };
    let after = file.metadata().ok()?;
    if after.len() != size || after.modified().ok() != meta.modified().ok() {
        return None;
    }

    Some(FileSignature {
        size,
        head_hash,
        tail_hash,
    })
}

pub fn candidate_roots() -> Vec<String> {
    #[cfg(windows)]
    {
        logical_drive_roots()
    }
    #[cfg(target_os = "macos")]
    {
        let mut out = Vec::new();
        if let Some(home) = std::env::var_os("HOME")
            .map(std::path::PathBuf::from)
            .filter(|p| p.is_dir())
        {
            out.push(home.to_string_lossy().into_owned());
        } else if Path::new("/Users").is_dir() {
            out.push("/Users".to_string());
        }
        if Path::new("/Applications").is_dir() {
            out.push("/Applications".to_string());
        }
        if let Ok(entries) = std::fs::read_dir("/Volumes") {
            for entry in entries.flatten() {
                // 跳过指向根分区的符号链接（如 /Volumes/Macintosh HD -> /），只扫外接卷与独立分区
                if entry.file_type().is_ok_and(|ft| ft.is_dir() && !ft.is_symlink()) {
                    out.push(entry.path().to_string_lossy().into_owned());
                }
            }
        }
        let tmp = std::env::temp_dir();
        if tmp.is_dir() {
            let tmp_str = tmp.to_string_lossy().into_owned();
            let tmp_low = tmp_str.to_lowercase();
            if !out.iter().any(|r| tmp_low.starts_with(&r.to_lowercase())) {
                out.push(tmp_str);
            }
        }
        out
    }
    #[cfg(all(not(windows), not(target_os = "macos")))]
    {
        let mut out = Vec::new();
        if let Some(home) = std::env::var_os("HOME")
            .map(std::path::PathBuf::from)
            .filter(|p| p.is_dir())
        {
            out.push(home.to_string_lossy().into_owned());
        }
        let tmp = std::env::temp_dir();
        if tmp.is_dir() {
            let tmp_str = tmp.to_string_lossy().into_owned();
            let tmp_low = tmp_str.to_lowercase();
            if !out.iter().any(|r| tmp_low.starts_with(&r.to_lowercase())) {
                out.push(tmp_str);
            }
        }
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn batch_resolver_reuses_volume_and_keeps_file_identity() {
        let dir = unique_dir("batch_resolver");
        let original = dir.join("source.bin");
        let renamed = dir.join("renamed.bin");
        std::fs::write(&original, b"identity fixture").unwrap();
        let original = original.to_string_lossy().into_owned();
        let identity = get_identity(&original).expect("temp volume file identity");
        std::fs::rename(&original, &renamed).unwrap();
        let start = std::time::Instant::now();
        for _ in 0..200 {
            assert!(resolve_path(identity, &original).is_some());
        }
        let individual = start.elapsed();
        let start = std::time::Instant::now();
        let mut resolver = FileResolver::default();
        for _ in 0..200 {
            let path = resolver.resolve(identity, &original).unwrap();
            assert!(path.ends_with("renamed.bin"));
        }
        let batch = start.elapsed();
        assert_eq!(resolver.volumes.len(), 1);
        assert!(resolver.roots.is_none(), "所在卷已命中时无需枚举其他卷");
        drop(resolver);
        eprintln!("200 identity resolutions: individual={individual:?}, shared={batch:?}");
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn signature_matches_full_sample_hashes_for_small_and_large_files() {
        let dir = unique_dir("signature_samples");
        let path = dir.join("sample.bin");
        for size in [1, 16384, 16385, 50000] {
            let data = (0..size).map(|index| (index % 251) as u8).collect::<Vec<_>>();
            std::fs::write(&path, &data).unwrap();
            let signature = compute_signature(&path.to_string_lossy()).unwrap();
            let sample = size.min(SIGNATURE_SAMPLE as usize);
            assert_eq!(signature.size, size as u64);
            assert_eq!(signature.head_hash, fnv1a_64(&data[..sample]));
            assert_eq!(signature.tail_hash, fnv1a_64(&data[size - sample..]));
        }
        std::fs::write(&path, []).unwrap();
        assert!(compute_signature(&path.to_string_lossy()).is_none());
        assert!(compute_signature(&dir.to_string_lossy()).is_none());
        let icloud_stub = dir.join(".DesignSpec.pdf.icloud");
        std::fs::write(&icloud_stub, b"bplist00").unwrap();
        assert!(
            compute_signature(&icloud_stub.to_string_lossy()).is_none(),
            "iCloud .icloud 占位文件不得计算内容签名以免触发云下载或误匹配 stub 内容"
        );
        std::fs::remove_dir_all(dir).unwrap();
    }

    fn unique_dir(label: &str) -> std::path::PathBuf {
        let mut base = std::env::temp_dir();
        base.push(format!("tl_fileid_{}_{}", std::process::id(), label));
        let _ = std::fs::remove_dir_all(&base);
        std::fs::create_dir_all(&base).expect("create temp dir");
        base
    }

    #[test]
    fn identity_survives_rename_and_move_then_resolves_new_path() {
        let dir = unique_dir("rename_move");
        let orig = dir.join("orig.txt");
        std::fs::write(&orig, b"hello").expect("write file");
        let orig_str = orig.to_string_lossy().to_string();

        let identity = match get_identity(&orig_str) {
            Some(id) => id,
            None => {
                eprintln!("skip: 临时目录文件系统不支持文件ID");
                let _ = std::fs::remove_dir_all(&dir);
                return;
            }
        };

        let renamed = dir.join("renamed.txt");
        std::fs::rename(&orig, &renamed).expect("rename");
        let resolved = resolve_path(identity, &orig_str).expect("resolve after rename");
        assert_eq!(get_identity(&resolved), Some(identity));
        assert!(resolved.to_lowercase().ends_with("renamed.txt"));

        let sub = dir.join("sub");
        std::fs::create_dir_all(&sub).expect("create subdir");
        let moved = sub.join("moved.txt");
        std::fs::rename(&renamed, &moved).expect("move");
        let resolved2 =
            resolve_path(identity, &renamed.to_string_lossy()).expect("resolve after move");
        assert_eq!(get_identity(&resolved2), Some(identity));
        assert!(resolved2.to_lowercase().ends_with("moved.txt"));

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn identity_works_for_directories() {
        let dir = unique_dir("dir");
        let orig = dir.join("orig_folder");
        std::fs::create_dir_all(&orig).expect("create folder");
        let orig_str = orig.to_string_lossy().to_string();

        let identity = match get_identity(&orig_str) {
            Some(id) => id,
            None => {
                eprintln!("skip: 文件系统不支持文件ID");
                let _ = std::fs::remove_dir_all(&dir);
                return;
            }
        };

        let renamed = dir.join("renamed_folder");
        std::fs::rename(&orig, &renamed).expect("rename folder");
        let resolved = resolve_path(identity, &orig_str).expect("resolve folder after rename");
        assert_eq!(get_identity(&resolved), Some(identity));
        assert!(resolved.to_lowercase().ends_with("renamed_folder"));

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn root_extraction_handles_drive_unc_and_extended_prefixes() {
        assert_eq!(drive_root_of(r"D:\dir\file.txt"), Some(r"D:\".to_string()));
        assert_eq!(
            drive_root_of(r"\\?\D:\dir\file.txt"),
            Some(r"D:\".to_string())
        );
        assert_eq!(drive_root_of(r"\\server\share\x"), None);

        assert_eq!(
            unc_root_of(r"\\nas\media\videos\a.mp4"),
            Some(r"\\nas\media\".to_string())
        );
        assert_eq!(
            unc_root_of(r"\\?\UNC\nas\media\videos\a.mp4"),
            Some(r"\\nas\media\".to_string())
        );
        assert_eq!(unc_root_of(r"D:\dir\file.txt"), None);
        assert_eq!(unc_root_of(r"\\?\D:\dir\file.txt"), None);
        assert_eq!(unc_root_of(r"\\serveronly"), None);

        assert_eq!(strip_extended_prefix(r"\\?\C:\a\b"), r"C:\a\b");
        assert_eq!(
            strip_extended_prefix(r"\\?\UNC\nas\share\f"),
            r"\\nas\share\f"
        );
        assert_eq!(strip_extended_prefix(r"C:\plain"), r"C:\plain");
    }

    #[test]
    fn file_id_hex_round_trips() {
        let id = FileIdentity {
            volume_serial: 0x1234abcd,
            file_id: 0x0001_0000_0000_002a,
        };
        let hex = id.file_id_hex();
        assert_eq!(FileIdentity::parse_file_id_hex(&hex), Some(id.file_id));
    }

    #[test]
    fn signature_matches_identical_content_regardless_of_path() {
        let dir = unique_dir("signature");
        let a = dir.join("a.bin");
        let b = dir.join("nested").join("b.bin");
        std::fs::create_dir_all(b.parent().unwrap()).unwrap();
        let mut data = vec![0u8; 40 * 1024];
        for (i, byte) in data.iter_mut().enumerate() {
            *byte = (i % 251) as u8;
        }
        std::fs::write(&a, &data).unwrap();
        std::fs::write(&b, &data).unwrap();

        let sa = compute_signature(&a.to_string_lossy()).expect("sig a");
        let sb = compute_signature(&b.to_string_lossy()).expect("sig b");
        assert_eq!(sa, sb, "相同内容不同路径签名应一致");

        let mut data2 = data.clone();
        *data2.last_mut().unwrap() ^= 0xff;
        let c = dir.join("c.bin");
        std::fs::write(&c, &data2).unwrap();
        let sc = compute_signature(&c.to_string_lossy()).expect("sig c");
        assert_ne!(sa, sc, "内容不同签名应不同");

        assert!(compute_signature(&dir.to_string_lossy()).is_none());

        let _ = std::fs::remove_dir_all(&dir);
    }
}
