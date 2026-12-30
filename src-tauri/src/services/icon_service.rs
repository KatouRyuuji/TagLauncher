use crate::models::{Item, ItemWithTags};
#[cfg(any(target_os = "windows", target_os = "macos"))]
use crate::services::file_identity;
#[cfg(any(target_os = "windows", target_os = "macos"))]
use crate::services::object_preview_service;
#[cfg(target_os = "windows")]
use crate::services::shell_thumbnail;
#[cfg(any(target_os = "windows", target_os = "macos"))]
use std::collections::HashSet;
#[cfg(any(target_os = "windows", target_os = "macos"))]
use std::path::{Path, PathBuf};
#[cfg(any(target_os = "windows", target_os = "macos"))]
use std::sync::{OnceLock, RwLock};
use tauri::AppHandle;

#[cfg(any(target_os = "windows", target_os = "macos"))]
static AUTO_ICON_CACHE_DIR: OnceLock<PathBuf> = OnceLock::new();

#[cfg(any(target_os = "windows", target_os = "macos"))]
struct IconCacheIndex {
    loaded: bool,
    files: HashSet<Box<str>>,
}

#[cfg(any(target_os = "windows", target_os = "macos"))]
fn cache_index() -> &'static RwLock<IconCacheIndex> {
    static INDEX: OnceLock<RwLock<IconCacheIndex>> = OnceLock::new();
    INDEX.get_or_init(|| {
        RwLock::new(IconCacheIndex {
            loaded: false,
            files: HashSet::new(),
        })
    })
}

#[cfg(any(target_os = "windows", target_os = "macos"))]
fn resolve_cache_dir(app: &AppHandle) -> Option<&'static PathBuf> {
    if let Some(dir) = AUTO_ICON_CACHE_DIR.get() {
        return Some(dir);
    }
    let resolved = crate::services::path_service::resolve_app_paths(app)
        .ok()?
        .save_dir
        .join("item-icons");
    let _ = std::fs::create_dir_all(&resolved);
    Some(AUTO_ICON_CACHE_DIR.get_or_init(|| resolved))
}

#[cfg(any(target_os = "windows", target_os = "macos"))]
fn ensure_cache_index_loaded(cache_dir: &Path) {
    {
        let r = cache_index().read().unwrap_or_else(|e| e.into_inner());
        if r.loaded {
            return;
        }
    }
    let mut w = cache_index().write().unwrap_or_else(|e| e.into_inner());
    if w.loaded {
        return;
    }
    if let Ok(entries) = std::fs::read_dir(cache_dir) {
        for entry in entries.flatten() {
            if let Some(name) = entry.file_name().to_str() {
                if !name.starts_with('.')
                    && !name.ends_with(".none")
                    && !name.ends_with(".pending")
                    && !name.ends_with(".tmp")
                {
                    w.files.insert(name.into());
                }
            }
        }
    }
    w.loaded = true;
}

#[cfg(any(target_os = "windows", target_os = "macos"))]
fn record_cached_file(file_name: &str) {
    let mut w = cache_index().write().unwrap_or_else(|e| e.into_inner());
    w.files.insert(file_name.into());
}

/// 跨版本确定性 64-bit FNV-1a 缓存键（仅依赖路径与已知 `fs_modified_at`，热路径零磁盘 stat 系统调用）。
#[cfg(any(target_os = "windows", target_os = "macos"))]
fn item_cache_key(input_path: &str, fs_modified_at: Option<i64>) -> String {
    let mut h: u64 = 0xcbf2_9ce4_8422_2325;
    for b in input_path.bytes() {
        let norm = if b == b'/' {
            b'\\'
        } else {
            b.to_ascii_lowercase()
        };
        h ^= u64::from(norm);
        h = h.wrapping_mul(0x0000_0100_0000_01b3);
    }
    h ^= 0xff;
    h = h.wrapping_mul(0x0000_0100_0000_01b3);
    for &b in &fs_modified_at.unwrap_or(-1).to_le_bytes() {
        h ^= u64::from(b);
        h = h.wrapping_mul(0x0000_0100_0000_01b3);
    }
    format!("{h:016x}")
}

/// 判断是否有自定义图标路径
fn has_icon_path(item: &Item) -> bool {
    item.icon_path
        .as_ref()
        .map(|s| !s.trim().is_empty())
        .unwrap_or(false)
}

/// 零磁盘 IO 快速回填已落盘的自动图标路径（写入 `item.auto_icon_path`，绝不污染自定义 `item.icon_path`）。
/// 供 `view_query` / `get_items_page` / `quick_search` 分页直出，让前端首帧直接显示已缓存图标，省去逐卡 IPC 往返。
pub fn fill_cached_auto_visuals_fast(app: &AppHandle, items: &mut [ItemWithTags]) {
    #[cfg(any(target_os = "windows", target_os = "macos"))]
    {
        let Some(cache_dir) = resolve_cache_dir(app) else {
            return;
        };
        ensure_cache_index_loaded(cache_dir);
        let idx = cache_index().read().unwrap_or_else(|e| e.into_inner());
        if idx.files.is_empty() {
            return;
        }
        for row in items.iter_mut() {
            let item = &mut row.item;
            if has_icon_path(item) || item.is_missing || item.item_type == "image" {
                continue;
            }
            let key = item_cache_key(&item.path, item.fs_modified_at);
            if item.item_type == "audio" {
                for ext in ["jpg", "jpeg", "png", "gif", "bmp", "tiff"] {
                    let name = format!("{key}-cover.{ext}");
                    if idx.files.contains(name.as_str()) {
                        item.auto_icon_path =
                            Some(cache_dir.join(name).to_string_lossy().into_owned());
                        break;
                    }
                }
                continue;
            }
            if item.item_type == "video" {
                let vt_name = format!("{key}-vt.png");
                if idx.files.contains(vt_name.as_str()) {
                    item.auto_icon_path =
                        Some(cache_dir.join(vt_name).to_string_lossy().into_owned());
                    continue;
                }
            }
            let suffix = if is_shortcut_path(&item.path) {
                "-lnk"
            } else {
                "-shell"
            };
            let shell_name = format!("{key}{suffix}.png");
            if idx.files.contains(shell_name.as_str()) {
                item.auto_icon_path =
                    Some(cache_dir.join(shell_name).to_string_lossy().into_owned());
            }
        }
    }

    #[cfg(not(any(target_os = "windows", target_os = "macos")))]
    {
        let _ = (app, items);
    }
}

/// 计算自动缩略图/图标路径（慢路径：缓存未命中时按平台原生能力提取并原子落盘）。
fn auto_visual_path(app: &AppHandle, item: &Item) -> Option<String> {
    if item.item_type == "image" {
        return Some(item.path.clone());
    }

    #[cfg(any(target_os = "windows", target_os = "macos"))]
    {
        let cache_dir = resolve_cache_dir(app)?;
        ensure_cache_index_loaded(cache_dir);
        let cache_key = item_cache_key(&item.path, item.fs_modified_at);

        if item.item_type == "audio" {
            if let Some(path) = audio_cover_cached_path(cache_dir, &cache_key, &item.path) {
                return Some(path.to_string_lossy().to_string());
            }
            return None;
        }

        if item.item_type == "video" {
            if let Some(path) = video_thumbnail_cached_path(cache_dir, &cache_key, &item.path) {
                return Some(path.to_string_lossy().to_string());
            }
        }

        let cache_suffix = if is_shortcut_path(&item.path) {
            "-lnk"
        } else {
            "-shell"
        };
        let file_name = format!("{cache_key}{cache_suffix}.png");
        let cached_path = cache_dir.join(&file_name);
        if cached_path.exists() {
            record_cached_file(&file_name);
            return Some(cached_path.to_string_lossy().to_string());
        }

        let none_marker = cache_dir.join(format!("{cache_key}{cache_suffix}.none"));
        if none_marker_is_fresh(&none_marker, std::time::Duration::from_secs(600)) {
            return None;
        }

        match extract_associated_icon_to_png(&item.path, &cached_path) {
            Ok(true) => {
                record_cached_file(&file_name);
                return Some(cached_path.to_string_lossy().to_string());
            }
            Ok(false) => {
                let _ = std::fs::write(none_marker, []);
            }
            Err(error) => {
                log::warn!("[icons] 系统图标读取失败 ({}): {}", item.path, error);
                let _ = std::fs::write(none_marker, []);
            }
        }
    }

    #[cfg(not(any(target_os = "windows", target_os = "macos")))]
    let _ = app;

    None
}

/// 为单个项目补齐自动可视路径（供 `get_item_visual` 等显式视觉命令使用）。
/// 失效对象直接跳过，防止对已丢失图片路径放行 `asset://` 或对死路径写入 `.none` 负缓存。
pub fn fill_item_visual(app: &AppHandle, item: &mut Item) {
    if has_icon_path(item) || item.is_missing {
        return;
    }
    if let Some(auto_path) = auto_visual_path(app, item) {
        item.icon_path = Some(auto_path);
    }
}

/// 手动刷新时清除图标失败标记（.none）并重扫内存缓存集合。
#[cfg(any(target_os = "windows", target_os = "macos"))]
pub fn clear_none_markers(app: &AppHandle) -> Result<(), String> {
    let cache_dir = crate::services::path_service::resolve_app_paths(app)?
        .save_dir
        .join("item-icons");
    let entries = match std::fs::read_dir(&cache_dir) {
        Ok(entries) => entries,
        Err(_) => return Ok(()),
    };
    let mut fresh_files = HashSet::new();
    for entry in entries.flatten() {
        let path = entry.path();
        let is_none_marker = path
            .extension()
            .and_then(|ext| ext.to_str())
            .map(|ext| ext.eq_ignore_ascii_case("none"))
            .unwrap_or(false);
        if is_none_marker {
            let _ = std::fs::remove_file(&path);
        } else if let Some(name) = entry.file_name().to_str() {
            if !name.starts_with('.') && !name.ends_with(".pending") && !name.ends_with(".tmp") {
                fresh_files.insert(name.into());
            }
        }
    }
    let mut w = cache_index().write().unwrap_or_else(|e| e.into_inner());
    w.files = fresh_files;
    w.loaded = true;
    Ok(())
}

#[cfg(not(any(target_os = "windows", target_os = "macos")))]
pub fn clear_none_markers(_app: &AppHandle) -> Result<(), String> {
    Ok(())
}

#[cfg(any(target_os = "windows", target_os = "macos"))]
fn is_shortcut_path(path: &str) -> bool {
    Path::new(path)
        .extension()
        .and_then(|e| e.to_str())
        .map(|e| e.eq_ignore_ascii_case("lnk"))
        .unwrap_or(false)
}

#[cfg(any(target_os = "windows", target_os = "macos"))]
fn audio_cover_cached_path(cache_dir: &Path, key: &str, input_path: &str) -> Option<PathBuf> {
    let no_cover_marker = cache_dir.join(format!("{key}-cover.none"));
    if none_marker_is_fresh(&no_cover_marker, VIDEO_THUMB_NONE_TTL) {
        return None;
    }

    for ext in ["jpg", "jpeg", "png", "gif", "bmp", "tiff"] {
        let file_name = format!("{key}-cover.{ext}");
        let cached = cache_dir.join(&file_name);
        if cached.exists() {
            record_cached_file(&file_name);
            return Some(cached);
        }
    }

    // 云端未水合占位音频（OneDrive / iCloud SF_DATALESS）：禁止直接打开文件提取内嵌封面，防止触发后台静默拉取大文件
    if file_identity::is_cloud_placeholder_path(input_path) {
        return None;
    }

    let cover = object_preview_service::extract_audio_cover(input_path)
        .ok()
        .flatten();
    let Some((mime, bytes)) = cover else {
        let _ = std::fs::write(no_cover_marker, []);
        return None;
    };
    let ext = match mime.as_str() {
        "image/jpeg" => "jpg",
        "image/png" => "png",
        "image/gif" => "gif",
        "image/bmp" => "bmp",
        "image/tiff" => "tiff",
        _ => {
            let _ = std::fs::write(no_cover_marker, []);
            return None;
        }
    };
    let file_name = format!("{key}-cover.{ext}");
    let output_path = cache_dir.join(&file_name);
    crate::extensions::fs_util::atomic_write_bytes(&output_path, &bytes).ok()?;
    record_cached_file(&file_name);
    Some(output_path)
}

#[cfg(any(target_os = "windows", target_os = "macos"))]
const VIDEO_THUMB_NONE_TTL: std::time::Duration = std::time::Duration::from_secs(10 * 60);

/// `.none` 标记在 TTL 内视为有效（跳过重试）；读不到 mtime 时保守视为有效。
#[cfg(any(target_os = "windows", target_os = "macos"))]
fn none_marker_is_fresh(path: &Path, ttl: std::time::Duration) -> bool {
    let Ok(meta) = std::fs::metadata(path) else {
        return false;
    };
    let Ok(modified) = meta.modified() else {
        return true;
    };
    match modified.elapsed() {
        Ok(elapsed) => elapsed < ttl,
        Err(_) => true,
    }
}

#[cfg(target_os = "windows")]
fn video_thumbnail_cached_path(cache_dir: &Path, key: &str, input_path: &str) -> Option<PathBuf> {
    let file_name = format!("{key}-vt.png");
    let thumb_path = cache_dir.join(&file_name);
    if thumb_path.exists() {
        record_cached_file(&file_name);
        return Some(thumb_path);
    }

    let none_marker = cache_dir.join(format!("{key}-vt.none"));
    if none_marker_is_fresh(&none_marker, VIDEO_THUMB_NONE_TTL) {
        return None;
    }
    let _ = std::fs::remove_file(&none_marker);

    match shell_thumbnail::save_shell_thumbnail_png(input_path, &thumb_path) {
        Ok(()) if thumb_path.exists() => {
            record_cached_file(&file_name);
            Some(thumb_path)
        }
        _ => {
            let _ = std::fs::write(none_marker, []);
            None
        }
    }
}

#[cfg(target_os = "macos")]
fn video_thumbnail_cached_path(cache_dir: &Path, key: &str, input_path: &str) -> Option<PathBuf> {
    let file_name = format!("{key}-vt.png");
    let thumb_path = cache_dir.join(&file_name);
    if thumb_path.exists() {
        record_cached_file(&file_name);
        return Some(thumb_path);
    }
    if file_identity::is_cloud_placeholder_path(input_path) {
        return None;
    }
    let none_marker = cache_dir.join(format!("{key}-vt.none"));
    if none_marker_is_fresh(&none_marker, VIDEO_THUMB_NONE_TTL) {
        return None;
    }
    let _ = std::fs::remove_file(&none_marker);
    match extract_macos_quicklook_png(input_path, &thumb_path) {
        Ok(true) if thumb_path.exists() => {
            record_cached_file(&file_name);
            Some(thumb_path)
        }
        _ => {
            let _ = std::fs::write(none_marker, []);
            None
        }
    }
}

#[cfg(target_os = "windows")]
fn extract_associated_icon_to_png(input_path: &str, output_path: &Path) -> Result<bool, String> {
    if is_shortcut_path(input_path) {
        return extract_shortcut_icon_to_png(input_path, output_path);
    }
    shell_thumbnail::save_shell_icon_png(input_path, output_path)?;
    Ok(true)
}

#[cfg(target_os = "windows")]
fn extract_shortcut_icon_to_png(input_path: &str, output_path: &Path) -> Result<bool, String> {
    shell_thumbnail::save_shortcut_icon_png(input_path, output_path)?;
    Ok(output_path.exists())
}

#[cfg(target_os = "macos")]
fn find_app_bundle_icns(bundle_dir: &Path) -> Option<PathBuf> {
    let resources = bundle_dir.join("Contents").join("Resources");
    if !resources.is_dir() {
        return None;
    }
    // 优先经 plutil 解析 Info.plist（兼容 XML 与二进制 bplist 格式）读取 CFBundleIconFile
    let info_plist = bundle_dir.join("Contents").join("Info.plist");
    if info_plist.is_file() {
        if let Ok(out) = std::process::Command::new("/usr/bin/plutil")
            .args(["-extract", "CFBundleIconFile", "raw", "-o", "-", "--"])
            .arg(&info_plist)
            .output()
        {
            if out.status.success() {
                let raw_name = String::from_utf8_lossy(&out.stdout).trim().to_string();
                if !raw_name.is_empty() {
                    let candidate = if raw_name.to_ascii_lowercase().ends_with(".icns") {
                        resources.join(&raw_name)
                    } else {
                        resources.join(format!("{raw_name}.icns"))
                    };
                    if candidate.is_file() {
                        return Some(candidate);
                    }
                }
            }
        }
    }
    // 兜底：取 Contents/Resources 下首个 .icns 图标
    let entries = std::fs::read_dir(&resources).ok()?;
    for entry in entries.flatten() {
        let p = entry.path();
        if p.extension()
            .and_then(|e| e.to_str())
            .is_some_and(|e| e.eq_ignore_ascii_case("icns"))
            && p.is_file()
        {
            return Some(p);
        }
    }
    None
}

#[cfg(target_os = "macos")]
fn extract_macos_quicklook_png(input_path: &str, output_path: &Path) -> Result<bool, String> {
    let temp_dir = output_path
        .parent()
        .ok_or("缺少缓存目录")?
        .join(format!(
            ".ql_{}_{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_nanos())
                .unwrap_or(0)
        ));
    std::fs::create_dir_all(&temp_dir).map_err(|e| e.to_string())?;
    let status = std::process::Command::new("/usr/bin/qlmanage")
        .args(["-t", "-s", "256", "-o"])
        .arg(&temp_dir)
        .arg(input_path)
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .status();
    let mut moved = false;
    if status.is_ok_and(|s| s.success()) {
        if let Ok(entries) = std::fs::read_dir(&temp_dir) {
            for entry in entries.flatten() {
                let p = entry.path();
                if p.extension()
                    .and_then(|e| e.to_str())
                    .is_some_and(|e| e.eq_ignore_ascii_case("png"))
                {
                    if std::fs::rename(&p, output_path).is_ok() {
                        moved = true;
                        break;
                    }
                }
            }
        }
    }
    let _ = std::fs::remove_dir_all(&temp_dir);
    Ok(moved)
}

#[cfg(target_os = "macos")]
fn extract_associated_icon_to_png(input_path: &str, output_path: &Path) -> Result<bool, String> {
    if file_identity::is_cloud_placeholder_path(input_path) {
        return Ok(false);
    }
    let p = Path::new(input_path);
    if p.is_dir() && crate::services::item_service::is_app_bundle_name_or_path(p) {
        if let Some(icns) = find_app_bundle_icns(p) {
            // 使用唯一且不以 `.png` 结尾的临时路径，避免并发提取竞态及被缓存扫描误收入
            let tmp = crate::extensions::fs_util::unique_sibling_temp_path(output_path);
            let status = std::process::Command::new("/usr/bin/sips")
                .args(["-s", "format", "png", "-Z", "256"])
                .arg(&icns)
                .arg("--out")
                .arg(&tmp)
                .stdout(std::process::Stdio::null())
                .stderr(std::process::Stdio::null())
                .status()
                .map_err(|e| e.to_string())?;
            if status.success() && tmp.is_file() {
                std::fs::rename(&tmp, output_path).map_err(|e| {
                    let _ = std::fs::remove_file(&tmp);
                    e.to_string()
                })?;
                return Ok(true);
            }
            let _ = std::fs::remove_file(&tmp);
        }
    }
    // 普通文件（PDF/文档等）尝试 QuickLook 缩略图，无缩略图时返回 false 使用内置矢量类型图标
    if p.is_file() {
        return extract_macos_quicklook_png(input_path, output_path);
    }
    Ok(false)
}

#[cfg(all(test, target_os = "windows"))]
mod tests {
    use super::{none_marker_is_fresh, VIDEO_THUMB_NONE_TTL};
    use std::time::Duration;

    #[test]
    fn missing_none_marker_is_not_fresh() {
        assert!(!none_marker_is_fresh(
            std::path::Path::new("Z:\\no-such-tl-none-marker"),
            VIDEO_THUMB_NONE_TTL
        ));
    }

    #[test]
    fn just_written_none_marker_is_fresh() {
        let p = std::env::temp_dir().join(format!("tl-none-{}.none", std::process::id()));
        std::fs::write(&p, []).expect("write marker");
        assert!(none_marker_is_fresh(&p, Duration::from_secs(600)));
        assert!(!none_marker_is_fresh(&p, Duration::from_secs(0)));
        let _ = std::fs::remove_file(&p);
    }

    #[test]
    fn native_and_shortcut_icon_extraction_produce_png() {
        let dir = std::env::temp_dir().join(format!("tl-icon-paths-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let file = dir.join("图标基准.txt");
        std::fs::write(&file, b"icon benchmark").unwrap();
        let input = file.to_string_lossy();
        let native = dir.join("native.png");
        let shortcut = dir.join("shortcut.png");
        let started = std::time::Instant::now();
        assert!(super::extract_associated_icon_to_png(&input, &native).unwrap());
        let native_time = started.elapsed();
        let started = std::time::Instant::now();
        assert!(super::extract_shortcut_icon_to_png(&input, &shortcut).unwrap());
        let shortcut_time = started.elapsed();
        for path in [&native, &shortcut] {
            let bytes = std::fs::read(path).unwrap();
            assert_eq!(&bytes[..8], b"\x89PNG\r\n\x1a\n");
        }
        eprintln!("icon extraction: native={native_time:?}, shortcut={shortcut_time:?}");
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
