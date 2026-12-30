//! 导入路径预检与文件夹展开。
//!
//! Windows 下采用 `FindFirstFileExW(FindExInfoBasic, FIND_FIRST_EX_LARGE_FETCH)` 大缓冲批量遍历：
//! 跳过 NTFS 8.3 短文件名生成，单次内核读取即可就地获得 `cFileName` 与完整文件属性（目录/隐藏/系统/重解析点），
//! 零逐项 `metadata()` 二次系统调用。

use serde::Serialize;
use std::path::{Path, PathBuf};

/// 单次展开的文件数上限，避免把整盘误拖进来卡死导入。
pub const FOLDER_IMPORT_FILE_CAP: usize = 2000;

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ImportPathClass {
    pub files: Vec<String>,
    pub folders: Vec<String>,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ExpandFolderImportResult {
    pub paths: Vec<String>,
    pub truncated: bool,
}

/// 把路径分成文件与文件夹。不存在的路径按文件处理，交给后续 add_items 报错。
pub fn classify_import_paths(paths: Vec<String>) -> ImportPathClass {
    let mut files = Vec::new();
    let mut folders = Vec::new();
    for path in paths {
        let trimmed = path.trim();
        if trimmed.is_empty() {
            continue;
        }
        let p = Path::new(trimmed);
        // macOS .app 应用包在文件系统中是目录，但语义上是单个可启动程序（绝不拆解 Contents/）
        if p.is_dir() && !crate::services::item_service::is_app_bundle_name_or_path(p) {
            folders.push(trimmed.to_string());
        } else {
            files.push(trimmed.to_string());
        }
    }
    ImportPathClass { files, folders }
}

/// 文件夹替换为其中的文件（递归）；已是文件的路径原样保留。不加入文件夹对象本身。
pub fn expand_folder_import(paths: Vec<String>) -> ExpandFolderImportResult {
    let mut out = Vec::new();
    let mut truncated = false;
    let mut budget = FOLDER_IMPORT_FILE_CAP;

    for path in paths {
        let trimmed = path.trim();
        if trimmed.is_empty() {
            continue;
        }
        let location = Path::new(trimmed);
        if location.is_dir() && !crate::services::item_service::is_app_bundle_name_or_path(location) {
            if !walk_files(location, &mut out, &mut budget, false) {
                truncated = true;
                break;
            }
        } else {
            if budget == 0 {
                truncated = true;
                break;
            }
            out.push(trimmed.to_string());
            budget = budget.saturating_sub(1);
        }
    }

    ExpandFolderImportResult {
        paths: out,
        truncated,
    }
}

/// 递归收集文件夹内条目，跳过规则与 expand_folder_import 一致；include_dirs 时子文件夹也计入
/// （占用同一 cap）。返回 (路径, 是否因 cap 截断)。
pub fn walk_folder_entries(root: &Path, cap: usize, include_dirs: bool) -> (Vec<String>, bool) {
    let mut out = Vec::new();
    let mut budget = cap;
    let complete = walk_files(root, &mut out, &mut budget, include_dirs);
    (out, !complete)
}

/// 单个路径是否会被遍历跳过：名称规则、符号链接/NTFS 目录联接、隐藏/系统属性。
pub fn is_skipped_entry(path: &Path) -> bool {
    let name = path
        .file_name()
        .map(|n| n.to_string_lossy().to_string())
        .unwrap_or_default();
    if should_skip_name(&name) {
        return true;
    }
    match std::fs::symlink_metadata(path) {
        Ok(metadata) => {
            crate::services::file_identity::is_symlink_or_junction(path, &metadata)
                || is_hidden_or_system(&metadata)
        }
        Err(_) => true,
    }
}

#[cfg(windows)]
fn walk_files(root: &Path, out: &mut Vec<String>, budget: &mut usize, include_dirs: bool) -> bool {
    use std::os::windows::ffi::OsStrExt;
    use windows_sys::Win32::Foundation::INVALID_HANDLE_VALUE;
    use windows_sys::Win32::Storage::FileSystem::{
        FindClose, FindExInfoBasic, FindExSearchNameMatch, FindFirstFileExW, FindNextFileW,
        FILE_ATTRIBUTE_DIRECTORY, FILE_ATTRIBUTE_HIDDEN, FILE_ATTRIBUTE_REPARSE_POINT,
        FILE_ATTRIBUTE_SYSTEM, FIND_FIRST_EX_LARGE_FETCH, WIN32_FIND_DATAW,
    };
    // 云端占位符虽然在 NTFS 下带 REPARSE_POINT 标签，但属于正常文件而非符号链接/目录交接点：
    // IO_REPARSE_TAG_CLOUD* 高位为 0x9000_xxxx，符号链接与挂载点为 0xA000_000C / 0xA000_0003。
    const IO_REPARSE_TAG_SYMLINK: u32 = 0xA000_000C;
    const IO_REPARSE_TAG_MOUNT_POINT: u32 = 0xA000_0003;

    let root_str = root.to_string_lossy();
    let sep = if root_str.ends_with('\\') || root_str.ends_with('/') {
        ""
    } else {
        "\\"
    };
    let pattern_str = format!("{root_str}{sep}*");
    let pattern: Vec<u16> = std::ffi::OsStr::new(&pattern_str)
        .encode_wide()
        .chain(std::iter::once(0))
        .collect();

    let mut data: WIN32_FIND_DATAW = unsafe { std::mem::zeroed() };
    let handle = unsafe {
        FindFirstFileExW(
            pattern.as_ptr(),
            FindExInfoBasic,
            &mut data as *mut _ as *mut _,
            FindExSearchNameMatch,
            std::ptr::null(),
            FIND_FIRST_EX_LARGE_FETCH,
        )
    };
    if handle == INVALID_HANDLE_VALUE {
        return true;
    }

    let mut dirs: Vec<PathBuf> = Vec::new();
    let mut aborted = false;

    loop {
        if *budget == 0 {
            aborted = true;
            break;
        }
        let len = data
            .cFileName
            .iter()
            .position(|&c| c == 0)
            .unwrap_or(data.cFileName.len());
        let name = String::from_utf16_lossy(&data.cFileName[..len]);
        if name != "." && name != ".." && !should_skip_name(&name) {
            let attrs = data.dwFileAttributes;
            let hidden_or_sys = (attrs & (FILE_ATTRIBUTE_HIDDEN | FILE_ATTRIBUTE_SYSTEM)) != 0;
            let is_link = (attrs & FILE_ATTRIBUTE_REPARSE_POINT) != 0
                && matches!(
                    data.dwReserved0,
                    IO_REPARSE_TAG_SYMLINK | IO_REPARSE_TAG_MOUNT_POINT
                );
            if !hidden_or_sys && !is_link {
                let child = root.join(&name);
                if (attrs & FILE_ATTRIBUTE_DIRECTORY) != 0
                    && crate::services::item_service::is_app_bundle_name_or_path(&child)
                {
                    // .app 应用包作为单个对象收集，不拆解 Contents/。
                    out.push(child.to_string_lossy().into_owned());
                    *budget = budget.saturating_sub(1);
                } else if (attrs & FILE_ATTRIBUTE_DIRECTORY) != 0 {
                    if include_dirs {
                        out.push(child.to_string_lossy().into_owned());
                        *budget = budget.saturating_sub(1);
                    }
                    dirs.push(child);
                } else {
                    out.push(child.to_string_lossy().into_owned());
                    *budget = budget.saturating_sub(1);
                }
            }
        }

        let has_next = unsafe { FindNextFileW(handle, &mut data) != 0 };
        if !has_next {
            break;
        }
    }

    unsafe {
        let _ = FindClose(handle);
    }
    if aborted {
        return false;
    }

    for dir in dirs {
        if *budget == 0 {
            return false;
        }
        if !walk_files(&dir, out, budget, include_dirs) {
            return false;
        }
    }
    true
}

#[cfg(not(windows))]
fn walk_files(root: &Path, out: &mut Vec<String>, budget: &mut usize, include_dirs: bool) -> bool {
    let entries = match std::fs::read_dir(root) {
        Ok(entries) => entries,
        Err(_) => return true,
    };

    let mut dirs: Vec<PathBuf> = Vec::new();
    for entry in entries.flatten() {
        if *budget == 0 {
            return false;
        }
        let path = entry.path();
        let name = entry.file_name().to_string_lossy().to_string();
        if should_skip_name(&name) {
            continue;
        }

        let metadata = match entry.metadata() {
            Ok(metadata) => metadata,
            Err(_) => continue,
        };
        if metadata.file_type().is_symlink() {
            continue;
        }
        if is_hidden_or_system(&metadata) {
            continue;
        }
        if metadata.is_dir() {
            // macOS .app 应用包作为单个可执行对象直接收集，绝不递归拆解其内部 Contents/
            if crate::services::item_service::is_app_bundle_name_or_path(&path) {
                out.push(path.to_string_lossy().to_string());
                *budget = budget.saturating_sub(1);
                continue;
            }
            if include_dirs {
                out.push(path.to_string_lossy().to_string());
                *budget = budget.saturating_sub(1);
            }
            dirs.push(path);
            continue;
        }
        if metadata.is_file() {
            out.push(path.to_string_lossy().to_string());
            *budget = budget.saturating_sub(1);
        }
    }

    for dir in dirs {
        if *budget == 0 {
            return false;
        }
        if !walk_files(&dir, out, budget, include_dirs) {
            return false;
        }
    }
    true
}

fn should_skip_name(name: &str) -> bool {
    let lower = name.to_ascii_lowercase();
    if lower.starts_with('.') || lower.starts_with('$') {
        return true;
    }
    matches!(
        lower.as_str(),
        "desktop.ini"
            | "thumbs.db"
            | "ehthumbs.db"
            | "ehthumbs_vista.db"
            | "system volume information"
    )
}

fn is_hidden_or_system(metadata: &std::fs::Metadata) -> bool {
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        const FILE_ATTRIBUTE_HIDDEN: u32 = 0x2;
        const FILE_ATTRIBUTE_SYSTEM: u32 = 0x4;
        let attrs = metadata.file_attributes();
        attrs & (FILE_ATTRIBUTE_HIDDEN | FILE_ATTRIBUTE_SYSTEM) != 0
    }
    #[cfg(not(windows))]
    {
        let _ = metadata;
        false
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use std::sync::atomic::{AtomicU64, Ordering};
    use std::time::{SystemTime, UNIX_EPOCH};

    static COUNTER: AtomicU64 = AtomicU64::new(0);

    fn temp_root() -> PathBuf {
        let n = COUNTER.fetch_add(1, Ordering::SeqCst);
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0);
        let path = std::env::temp_dir().join(format!(
            "tl_import_{}_{}_{}",
            std::process::id(),
            n,
            nanos
        ));
        let _ = fs::remove_dir_all(&path);
        fs::create_dir_all(&path).unwrap();
        path
    }

    #[test]
    fn classify_splits_files_and_folders() {
        let root = temp_root();
        let file = root.join("clip.mp4");
        fs::write(&file, b"x").unwrap();
        let folder = root.join("movies");
        fs::create_dir(&folder).unwrap();

        let classified = classify_import_paths(vec![
            file.to_string_lossy().to_string(),
            folder.to_string_lossy().to_string(),
            "   ".to_string(),
        ]);
        assert_eq!(classified.files.len(), 1);
        assert_eq!(classified.folders.len(), 1);
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn expand_walks_nested_files_and_skips_junk() {
        let root = temp_root();
        fs::create_dir_all(root.join("sub")).unwrap();
        fs::write(root.join("a.mp4"), b"a").unwrap();
        fs::write(root.join("sub").join("b.png"), b"b").unwrap();
        fs::write(root.join("desktop.ini"), b"junk").unwrap();
        fs::write(root.join(".hidden.txt"), b"no").unwrap();

        let result = expand_folder_import(vec![root.to_string_lossy().to_string()]);
        assert!(!result.truncated);
        assert_eq!(result.paths.len(), 2, "{:?}", result.paths);
        assert!(result.paths.iter().any(|p| p.ends_with("a.mp4")));
        assert!(result.paths.iter().any(|p| p.ends_with("b.png")));
        assert!(result
            .paths
            .iter()
            .all(|p| !p.to_ascii_lowercase().contains("desktop.ini")));
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn expand_keeps_loose_files_and_replaces_folders() {
        let root = temp_root();
        let loose = root.join("alone.exe");
        fs::write(&loose, b"e").unwrap();
        let folder = root.join("pack");
        fs::create_dir(&folder).unwrap();
        fs::write(folder.join("in.mp3"), b"m").unwrap();

        let result = expand_folder_import(vec![
            loose.to_string_lossy().to_string(),
            folder.to_string_lossy().to_string(),
        ]);
        assert!(!result.truncated);
        assert_eq!(result.paths.len(), 2);
        assert!(result.paths[0].ends_with("alone.exe"));
        assert!(result.paths[1].ends_with("in.mp3"));
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn macos_app_bundle_treated_as_single_launchable_file_not_expanded_folder() {
        let root = temp_root();
        let app_bundle = root.join("Safari.app");
        fs::create_dir_all(app_bundle.join("Contents").join("MacOS")).unwrap();
        fs::write(
            app_bundle.join("Contents").join("MacOS").join("Safari"),
            b"macho",
        )
        .unwrap();

        let classified = classify_import_paths(vec![app_bundle.to_string_lossy().to_string()]);
        assert_eq!(classified.files.len(), 1, ".app 应归入单个可启动文件项");
        assert!(classified.folders.is_empty(), ".app 不得归入待展开文件夹");

        let expanded = expand_folder_import(vec![root.to_string_lossy().to_string()]);
        assert_eq!(expanded.paths, vec![app_bundle.to_string_lossy().to_string()]);
        let _ = fs::remove_dir_all(&root);
    }
}
