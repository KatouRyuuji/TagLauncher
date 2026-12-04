use crate::extensions::fs_util;
use std::collections::HashSet;
use std::path::PathBuf;
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant, SystemTime};
use tauri::AppHandle;
use tauri::Manager;

const DEFAULT_SYNONYMS_JSON: &str = include_str!("../../../src/data/synonyms.json");
const STAT_THROTTLE: Duration = Duration::from_millis(500);

static BUILTIN_GROUPS: OnceLock<Vec<Vec<String>>> = OnceLock::new();
static CACHE: OnceLock<Mutex<Option<CachedSynonyms>>> = OnceLock::new();

struct CachedSynonyms {
    path: PathBuf,
    file_len: u64,
    modified: Option<SystemTime>,
    last_checked: Instant,
    epoch: u64,
    groups: Arc<Vec<Vec<String>>>,
}

fn builtin_groups() -> &'static [Vec<String>] {
    BUILTIN_GROUPS
        .get_or_init(|| serde_json::from_str(DEFAULT_SYNONYMS_JSON).unwrap_or_default())
        .as_slice()
}

/// 解析同义词文件路径（首次落盘统一走断电安全原子写，避免启动瞬间崩溃留下半截 JSON）。
fn resolve_synonyms_path(app: &AppHandle, default_content: &str) -> Result<PathBuf, String> {
    let root_dir = crate::services::path_service::resolve_writable_root_dir()
        .ok_or("Cannot get writable app directory")?;
    let _ = std::fs::create_dir_all(&root_dir);
    let exe_path = root_dir.join("synonyms.json");

    if exe_path.exists() {
        return Ok(exe_path);
    }
    if fs_util::atomic_write_str(&exe_path, default_content).is_ok() {
        return Ok(exe_path);
    }

    let app_data_dir = app
        .path()
        .app_data_dir()
        .unwrap_or_else(|_| PathBuf::from("."));
    std::fs::create_dir_all(&app_data_dir).map_err(|e| e.to_string())?;

    let fallback_path = app_data_dir.join("synonyms.json");
    if !fallback_path.exists() {
        fs_util::atomic_write_str(&fallback_path, default_content)?;
    }
    Ok(fallback_path)
}

fn merge_groups(builtin: &[Vec<String>], file_groups: Vec<Vec<String>>) -> Vec<Vec<String>> {
    let mut merged = Vec::with_capacity(builtin.len() + file_groups.len());
    let mut seen = HashSet::with_capacity(builtin.len() + file_groups.len());
    for group in builtin.iter().cloned().chain(file_groups.into_iter()) {
        let cleaned: Vec<String> = group
            .into_iter()
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty())
            .collect();
        if cleaned.is_empty() {
            continue;
        }

        let mut key_words: Vec<String> = cleaned.iter().map(|s| s.to_lowercase()).collect();
        key_words.sort();
        key_words.dedup();
        let key = key_words.join("\u{1f}");
        if seen.insert(key) {
            merged.push(cleaned);
        }
    }
    merged
}

/// 无 `AppHandle` 场景（如 `tl tui` 或路径核对首次唤醒索引）的同义词加载器：
/// 优先合并可执行文件旁或 `%APPDATA%` / `%LOCALAPPDATA%\com.taglauncher.app` 下的 `synonyms.json`，否则回退内置同义词。
pub fn read_synonyms_standalone() -> Vec<Vec<String>> {
    let mut candidates = Vec::new();
    if let Some(root) = crate::services::path_service::resolve_writable_root_dir() {
        candidates.push(root.join("synonyms.json"));
    }
    if let Ok(exe) = std::env::current_exe() {
        if let Some(dir) = exe.parent() {
            candidates.push(dir.join("synonyms.json"));
        }
    }
    for env_key in ["APPDATA", "LOCALAPPDATA"] {
        if let Some(base) = std::env::var_os(env_key) {
            candidates.push(PathBuf::from(base).join("com.taglauncher.app").join("synonyms.json"));
        }
    }
    if let Some(home) = std::env::var_os("HOME").map(PathBuf::from) {
        let app_support = home.join("Library").join("Application Support");
        candidates.push(app_support.join("TagLauncher").join("synonyms.json"));
        candidates.push(app_support.join("com.taglauncher.app").join("synonyms.json"));
    }
    for candidate in candidates {
        if let Ok(content) = std::fs::read_to_string(&candidate) {
            if let Ok(file_groups) = serde_json::from_str::<Vec<Vec<String>>>(&content) {
                return merge_groups(builtin_groups(), file_groups);
            }
        }
    }
    builtin_groups().to_vec()
}

/// 读取并返回 `(epoch, 合并后的同义词组)`：
/// - 500ms 窗口内直接命中内存缓存（零磁盘 IO、零 JSON 解析）；
/// - 超过窗口后仅做一次 `fs::metadata` 校验 `(len, mtime)`，仅当磁盘文件实际变更时才重新解析并递增 `epoch`，
///   让内存搜索索引自动热重载最新同义词。
pub fn read_synonyms_cached(app: &AppHandle) -> Result<(u64, Arc<Vec<Vec<String>>>), String> {
    let mutex = CACHE.get_or_init(|| Mutex::new(None));
    let mut guard = mutex.lock().unwrap_or_else(|p| p.into_inner());
    let now = Instant::now();

    if let Some(cached) = guard.as_mut() {
        if now.duration_since(cached.last_checked) < STAT_THROTTLE {
            return Ok((cached.epoch, Arc::clone(&cached.groups)));
        }
        if let Ok(meta) = std::fs::metadata(&cached.path) {
            let mtime = meta.modified().ok();
            if meta.len() == cached.file_len && mtime == cached.modified {
                cached.last_checked = now;
                return Ok((cached.epoch, Arc::clone(&cached.groups)));
            }
        }
    }

    let path = resolve_synonyms_path(app, DEFAULT_SYNONYMS_JSON)?;
    let meta = std::fs::metadata(&path).ok();
    let file_len = meta.as_ref().map_or(0, |m| m.len());
    let modified = meta.and_then(|m| m.modified().ok());

    if let Some(cached) = guard.as_mut() {
        if cached.path == path && cached.file_len == file_len && cached.modified == modified {
            cached.last_checked = now;
            return Ok((cached.epoch, Arc::clone(&cached.groups)));
        }
    }

    let content = std::fs::read_to_string(&path).map_err(|e| e.to_string())?;
    let file_groups: Vec<Vec<String>> = match serde_json::from_str(&content) {
        Ok(groups) => groups,
        Err(e) => {
            log::warn!(
                "[synonyms] 用户同义词文件 {:?} JSON 格式异常，已回退内置同义词且不覆盖原文件: {e}",
                path
            );
            Vec::new()
        }
    };
    let merged = Arc::new(merge_groups(builtin_groups(), file_groups));
    let next_epoch = guard.as_ref().map_or(1, |c| c.epoch + 1);
    *guard = Some(CachedSynonyms {
        path,
        file_len,
        modified,
        last_checked: now,
        epoch: next_epoch,
        groups: Arc::clone(&merged),
    });
    Ok((next_epoch, merged))
}

/// 读取同义词列表（内置 + 用户文件合并去重，不覆盖用户自定义）。
pub fn read_synonyms(app: &AppHandle) -> Result<Vec<Vec<String>>, String> {
    let (_, groups) = read_synonyms_cached(app)?;
    Ok((*groups).clone())
}
