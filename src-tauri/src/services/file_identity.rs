//! 对象身份：用 NTFS 卷序列号 + 文件ID 标识同一个文件/文件夹，
//! 使其在同一磁盘卷内重命名/移动后仍可被追踪并重定位到新路径。
//!
//! - 快速单句柄探针 `probe_path_fast`：单次 `CreateFileW` + `GetFileInformationByHandle` 同时采齐
//!   目录属性、云盘占位符标记、NTFS `FileIdentity`、文件大小与创建/修改时间戳，消除重复元数据系统调用；
//! - 身份捕获 `get_identity`：只读属性句柄与 Windows 文件身份 API；
//! - 路径重定位 `resolve_path`：`OpenFileById` + `GetFinalPathNameByHandleW` O(1) 反查当前路径。

use std::io::{Read, Seek, SeekFrom};
use std::os::windows::ffi::OsStrExt;
use std::path::Path;

use windows_sys::Win32::Foundation::{CloseHandle, FILETIME, HANDLE, INVALID_HANDLE_VALUE};
use windows_sys::Win32::Storage::FileSystem::{
    CreateFileW, GetFileAttributesW, GetFileInformationByHandle, GetFinalPathNameByHandleW,
    GetLogicalDriveStringsW, OpenFileById, BY_HANDLE_FILE_INFORMATION, FILE_ATTRIBUTE_DIRECTORY,
    FILE_ATTRIBUTE_OFFLINE, FILE_FLAG_BACKUP_SEMANTICS, FILE_ID_DESCRIPTOR, FILE_ID_DESCRIPTOR_0,
    FILE_LIST_DIRECTORY, FILE_NAME_NORMALIZED, FILE_READ_ATTRIBUTES, FILE_SHARE_DELETE,
    FILE_SHARE_READ, FILE_SHARE_WRITE, INVALID_FILE_ATTRIBUTES, OPEN_EXISTING,
};

const SHARE_ALL: u32 = FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE;
const FILE_ATTRIBUTE_RECALL_ON_OPEN: u32 = 0x0004_0000;
const FILE_ATTRIBUTE_RECALL_ON_DATA_ACCESS: u32 = 0x0040_0000;
const CLOUD_PLACEHOLDER_MASK: u32 =
    FILE_ATTRIBUTE_OFFLINE | FILE_ATTRIBUTE_RECALL_ON_OPEN | FILE_ATTRIBUTE_RECALL_ON_DATA_ACCESS;

/// Windows `FILETIME`（1601-01-01 起 100ns 刻度）与 Unix 纪元（1970-01-01）的秒差。
const WINDOWS_TO_UNIX_EPOCH_SECS: i64 = 11_644_473_600;

/// 文件身份：卷序列号 + 文件索引（NTFS 上跨重命名/同盘移动稳定）。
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

#[inline]
fn filetime_to_unix_secs(ft: FILETIME) -> Option<i64> {
    let ticks = ((ft.dwHighDateTime as u64) << 32) | (ft.dwLowDateTime as u64);
    if ticks == 0 {
        return None;
    }
    let secs = (ticks / 10_000_000) as i64 - WINDOWS_TO_UNIX_EPOCH_SECS;
    (secs >= 0).then_some(secs)
}

/// 单次打开属性句柄获取文件/目录存在性、类型、云占位状态、文件身份与时间戳（避免逐项 4~6 次重复 stat/open）。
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

/// 捕获给定路径的文件身份（FFI：CreateFileW + GetFileInformationByHandle）。
pub fn get_identity(path: &str) -> Option<FileIdentity> {
    let handle = open_metadata_handle(path)?;
    let identity = identity_from_handle(handle);
    unsafe { CloseHandle(handle) };
    identity
}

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

struct VolumeHandle(HANDLE);

impl Drop for VolumeHandle {
    fn drop(&mut self) {
        unsafe { CloseHandle(self.0) };
    }
}

/// 单次对账期间复用卷句柄和盘符枚举，释放解析器时关闭句柄。
#[derive(Default)]
pub struct FileResolver {
    roots: Option<Vec<String>>,
    volumes: std::collections::HashMap<String, Option<VolumeHandle>>,
}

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

fn drive_root_of(path: &str) -> Option<String> {
    let normalized = path.strip_prefix(r"\\?\").unwrap_or(path);
    let bytes = normalized.as_bytes();
    if bytes.len() >= 2 && bytes[1] == b':' && bytes[0].is_ascii_alphabetic() {
        Some(format!("{}:\\", bytes[0] as char))
    } else {
        None
    }
}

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

fn strip_extended_prefix(path: &str) -> String {
    if let Some(rest) = path.strip_prefix(r"\\?\UNC\") {
        format!(r"\\{}", rest)
    } else if let Some(rest) = path.strip_prefix(r"\\?\") {
        rest.to_string()
    } else {
        path.to_string()
    }
}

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

fn is_cloud_placeholder_attr(path: &str) -> bool {
    let wide = to_wide(path);
    let attrs = unsafe { GetFileAttributesW(wide.as_ptr()) };
    attrs != INVALID_FILE_ATTRIBUTES && (attrs & CLOUD_PLACEHOLDER_MASK) != 0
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
    logical_drive_roots()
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
