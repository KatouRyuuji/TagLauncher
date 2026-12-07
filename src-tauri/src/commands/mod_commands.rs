use crate::db::Database;
use crate::extensions::fs_util;
use crate::extensions::mod_loader;
use crate::extensions::mod_registry::ModRegistry;
use crate::models::{ModInfo, ModLoadError, ModManifest};
use crate::services::path_service;
use crate::services::settings_service;
use serde::Serialize;
use std::path::{Path, PathBuf};
use tauri::State;

#[tauri::command]
pub fn get_mods(registry: State<ModRegistry>) -> Vec<ModInfo> {
    registry.list_mods()
}

/// 获取启动时收集的所有 mod 加载错误（manifest 解析失败 / enabled_mods 损坏等）
#[tauri::command]
pub fn get_mod_load_errors(registry: State<ModRegistry>) -> Vec<ModLoadError> {
    registry.get_load_errors()
}

#[tauri::command]
pub fn get_mod_content(
    registry: State<ModRegistry>,
    mod_id: String,
    entrypoint: String,
) -> Result<String, String> {
    let mod_path = registry
        .get_mod_path(&mod_id)
        .ok_or_else(|| format!("Mod '{}' not found", mod_id))?;
    mod_loader::read_mod_entrypoint(&mod_path, &entrypoint)
}

/// 返回 mod 的绝对目录路径（注册表中的真实目录，目录名可能与 id 不同）。
/// 前端用于解析 mod 主题包内 assets/fonts 的相对路径。
#[tauri::command]
pub fn get_mod_dir(registry: State<ModRegistry>, mod_id: String) -> Result<String, String> {
    registry
        .get_mod_path(&mod_id)
        .map(|p| p.to_string_lossy().to_string())
        .ok_or_else(|| format!("Mod '{}' not found", mod_id))
}

#[tauri::command]
pub fn enable_mod(
    db: State<Database>,
    registry: State<ModRegistry>,
    mod_id: String,
) -> Result<(), String> {
    crate::db::ensure_writes_allowed()?;
    // 先确认存在、先落库、最后改内存注册表：任一失败都不留"内存已启用但重启回退"的不一致。
    if registry.get_mod_path(&mod_id).is_none() {
        return Err(format!("Mod '{}' not found", mod_id));
    }
    if let Some((false, reason)) = registry.compatibility(&mod_id) {
        return Err(reason.unwrap_or_else(|| format!("Mod '{}' 与当前应用版本不兼容", mod_id)));
    }
    {
        let conn = db.get_conn();
        let (mut enabled, parse_err) = settings_service::get_enabled_mods(&conn);
        if let Some(err) = parse_err {
            // 解析失败时 get_enabled_mods 返回空列表，若继续写回会把其它已启用 Mod 全部丢弃
            return Err(format!(
                "enabled_mods 配置已损坏，为避免覆盖已启用列表，本次启用未落库：{}",
                err
            ));
        }
        if !enabled.contains(&mod_id) {
            enabled.push(mod_id.clone());
        }
        settings_service::set_enabled_mods(&conn, &enabled)?;
    }
    // 存在性已确认，此处必为 true
    registry.enable_mod(&mod_id);
    // 启用可能补齐了其它 mod 的依赖：重估被标「依赖未满足」的 mod，
    // 依赖齐备即恢复兼容，无需重启（启动时的同款检查见 lib.rs）。
    reassess_dependency_compatibility(&registry);
    Ok(())
}

/// 收集某 manifest 的依赖/加载顺序问题（与 lib.rs 启动检查、import_mod 同款口径）。
/// 返回空 Vec 表示依赖全部满足。
fn dependency_issues(
    manifest: &ModManifest,
    mod_map: &std::collections::HashMap<String, ModInfo>,
) -> Vec<String> {
    let mut reasons: Vec<String> = Vec::new();
    for (dep_id, required_ver) in &manifest.dependencies {
        match mod_map.get(dep_id) {
            None => reasons.push(format!("依赖 mod '{}' 不存在", dep_id)),
            Some(dep) if !dep.enabled => reasons.push(format!("依赖 mod '{}' 未启用", dep_id)),
            Some(dep) if !mod_loader::semver_satisfies(&dep.manifest.version, required_ver) => {
                reasons.push(format!(
                    "依赖 mod '{}' 版本不满足（需要 {}，实际 {}）",
                    dep_id, required_ver, dep.manifest.version
                ))
            }
            _ => {}
        }
    }
    for after_id in &manifest.load_after {
        if !mod_map.contains_key(after_id) {
            reasons.push(format!("前置 mod '{}' 不存在", after_id));
        }
    }
    reasons
}

/// enable_mod 成功后重估依赖兼容性：启用只会让更多依赖得到满足（不会反向破坏），
/// 故只需扫描当前因「依赖未满足」被标不兼容的 mod，重算通过即恢复，无需重启
/// （min/max_app_version 标记不受启用动作影响，不在此重估）。
/// pub 以便集成测试验证「启用依赖后 dependents 即时恢复」。
pub fn reassess_dependency_compatibility(registry: &ModRegistry) {
    let all_mods = registry.list_mods();
    let mod_map: std::collections::HashMap<String, ModInfo> = all_mods
        .iter()
        .map(|m| (m.manifest.id.clone(), m.clone()))
        .collect();

    for mod_info in &all_mods {
        if mod_info.is_compatible {
            continue;
        }
        // 只重估「依赖未满足」标记者：版本兼容性标记不因启用动作而变化
        let dep_marked = mod_info
            .incompatible_reason
            .as_deref()
            .map(|r| r.starts_with("依赖未满足"))
            .unwrap_or(false);
        if !dep_marked {
            continue;
        }
        let issues = dependency_issues(&mod_info.manifest, &mod_map);
        if issues.is_empty() {
            registry.mark_compatible(&mod_info.manifest.id);
        } else {
            // 仍不满足时刷新原因文案：避免依赖已启用后仍显示过时的「未启用」
            // （如启用后版本不满足，应改报版本问题）
            let reason = format!("依赖未满足：{}", issues.join("；"));
            if mod_info.incompatible_reason.as_deref() != Some(reason.as_str()) {
                registry.mark_incompatible(&mod_info.manifest.id, reason);
            }
        }
    }
}

#[tauri::command]
pub fn disable_mod(
    db: State<Database>,
    registry: State<ModRegistry>,
    mod_id: String,
) -> Result<(), String> {
    crate::db::ensure_writes_allowed()?;
    // 同 enable_mod：先落库、后改内存，避免失败路径留下不一致状态。
    if registry.get_mod_path(&mod_id).is_none() {
        return Err(format!("Mod '{}' not found", mod_id));
    }
    {
        let conn = db.get_conn();
        let (mut enabled, parse_err) = settings_service::get_enabled_mods(&conn);
        if let Some(err) = parse_err {
            // 同上：损坏状态下写回空列表会误伤其它已启用 Mod
            return Err(format!(
                "enabled_mods 配置已损坏，为避免覆盖已启用列表，本次禁用未落库：{}",
                err
            ));
        }
        enabled.retain(|id| id != &mod_id);
        settings_service::set_enabled_mods(&conn, &enabled)?;
    }
    registry.disable_mod(&mod_id);
    Ok(())
}

#[tauri::command]
pub fn delete_mod(
    db: State<Database>,
    registry: State<ModRegistry>,
    mod_id: String,
) -> Result<(), String> {
    crate::db::ensure_writes_allowed()?;
    // 1. 确保 mod 存在
    let mod_path = registry
        .get_mod_path(&mod_id)
        .ok_or_else(|| format!("Mod '{}' not found", mod_id))?;

    // 2. 先删目录：目录删除失败（只读文件/占用）时不触碰任何持久状态，避免
    // "数据已清但 mod 还在"的半截状态（重试 delete 仍可走完整流程）。
    if mod_path.exists() {
        std::fs::remove_dir_all(&mod_path).map_err(|e| format!("删除 mod 目录失败: {}", e))?;
    }

    // 3. 目录已删，清理持久化状态：从 enabled_mods 移除，并清理该 mod 在 SQLite 中的
    // 专属数据表，避免残留孤儿数据。三步 DB 写包进一个事务：任一步失败整体回滚，
    // 不留"enabled_mods 已改但 mod_kv 残留"的半截状态。
    {
        let conn = db.get_conn();
        let tx = crate::db::write_tx(&conn).map_err(|e| e.to_string())?;
        let (mut enabled, _) = settings_service::get_enabled_mods(&tx);
        if enabled.contains(&mod_id) {
            enabled.retain(|id| id != &mod_id);
            settings_service::set_enabled_mods(&tx, &enabled)?;
        }

        tx.execute("DELETE FROM mod_kv WHERE mod_id = ?1", [&mod_id])
            .map_err(|e| e.to_string())?;
        tx.execute("DELETE FROM mod_records WHERE mod_id = ?1", [&mod_id])
            .map_err(|e| e.to_string())?;
        tx.commit().map_err(|e| e.to_string())?;
    }

    // 4. 从注册表中注销
    registry.unregister(&mod_id);

    Ok(())
}

#[tauri::command]
pub fn get_mod_install_state(
    db: State<Database>,
    registry: State<ModRegistry>,
    mod_id: String,
) -> Result<String, String> {
    let manifest = registry
        .get_mod_manifest(&mod_id)
        .ok_or_else(|| format!("Mod '{}' not found", mod_id))?;

    let ro = db.query_conn()?;
    let key = format!("mod_version::{}", mod_id);
    match settings_service::get_setting(ro.conn(), &key) {
        None => Ok("new".to_string()),
        Some(old_version) if old_version != manifest.version => {
            Ok(format!("updated:{}", old_version))
        }
        _ => Ok("unchanged".to_string()),
    }
}

#[tauri::command]
pub fn mark_mod_version(
    db: State<Database>,
    mod_id: String,
    version: String,
) -> Result<(), String> {
    crate::db::ensure_writes_allowed()?;
    let conn = db.get_conn();
    let key = format!("mod_version::{}", mod_id);
    settings_service::set_setting(&conn, &key, &version)
}

// ============================================================================
// Mod 数据 API
// ============================================================================

/// 校验 mod_id：复用 mod_loader::is_valid_mod_id 的单一规则来源（非空、长度受限、
/// 仅含字母/数字/`.`/`_`/`-`、排除全点号），且已在注册表中存在。
/// 可信模型下用于挡明显越权 / 非法 id（非强身份校验）。
/// pub 以便集成测试验证 kv/record/file 命令共用的 id 合法性 + 注册表存在性校验。
pub fn ensure_valid_mod_id(registry: &ModRegistry, mod_id: &str) -> Result<(), String> {
    if !mod_loader::is_valid_mod_id(mod_id) {
        return Err("非法的 mod id".to_string());
    }
    if registry.get_mod_path(mod_id).is_none() {
        return Err(format!("Mod '{}' not found", mod_id));
    }
    Ok(())
}

#[tauri::command]
pub fn mod_kv_get(
    db: State<Database>,
    registry: State<ModRegistry>,
    mod_id: String,
    key: String,
) -> Result<Option<String>, String> {
    ensure_valid_mod_id(&registry, &mod_id)?;
    let ro = db.query_conn()?;
    ro.conn().query_row(
        "SELECT value FROM mod_kv WHERE mod_id = ?1 AND key = ?2",
        [&mod_id, &key],
        |r| r.get::<_, String>(0),
    )
    .map(Some)
    .or_else(|e| match e {
        rusqlite::Error::QueryReturnedNoRows => Ok(None),
        _ => Err(e.to_string()),
    })
}

#[tauri::command]
pub fn mod_kv_set(
    db: State<Database>,
    registry: State<ModRegistry>,
    mod_id: String,
    key: String,
    value: String,
) -> Result<(), String> {
    ensure_valid_mod_id(&registry, &mod_id)?;
    crate::db::ensure_writes_allowed()?;
    let conn = db.get_conn();
    conn.execute(
        "INSERT OR REPLACE INTO mod_kv (mod_id, key, value, updated_at) VALUES (?1, ?2, ?3, CURRENT_TIMESTAMP)",
        [&mod_id, &key, &value],
    )
    .map_err(|e| e.to_string())?;
    Ok(())
}

#[tauri::command]
pub fn mod_kv_remove(
    db: State<Database>,
    registry: State<ModRegistry>,
    mod_id: String,
    key: String,
) -> Result<(), String> {
    ensure_valid_mod_id(&registry, &mod_id)?;
    crate::db::ensure_writes_allowed()?;
    let conn = db.get_conn();
    conn.execute(
        "DELETE FROM mod_kv WHERE mod_id = ?1 AND key = ?2",
        [&mod_id, &key],
    )
    .map_err(|e| e.to_string())?;
    Ok(())
}

#[tauri::command]
pub fn mod_records_list(
    db: State<Database>,
    registry: State<ModRegistry>,
    mod_id: String,
    collection: String,
) -> Result<Vec<String>, String> {
    ensure_valid_mod_id(&registry, &mod_id)?;
    let ro = db.query_conn()?;
    let mut stmt = ro
        .conn()
        .prepare("SELECT value FROM mod_records WHERE mod_id = ?1 AND collection = ?2 ORDER BY updated_at DESC")
        .map_err(|e| e.to_string())?;
    let rows = stmt
        .query_map([&mod_id, &collection], |r| r.get::<_, String>(0))
        .map_err(|e| e.to_string())?;
    rows.collect::<Result<Vec<_>, _>>()
        .map_err(|e| e.to_string())
}

#[tauri::command]
pub fn mod_record_put(
    db: State<Database>,
    registry: State<ModRegistry>,
    mod_id: String,
    collection: String,
    id: String,
    value: String,
) -> Result<(), String> {
    ensure_valid_mod_id(&registry, &mod_id)?;
    crate::db::ensure_writes_allowed()?;
    let conn = db.get_conn();
    conn.execute(
        "INSERT OR REPLACE INTO mod_records (mod_id, collection, id, value, updated_at) VALUES (?1, ?2, ?3, ?4, CURRENT_TIMESTAMP)",
        [&mod_id, &collection, &id, &value],
    )
    .map_err(|e| e.to_string())?;
    Ok(())
}

#[tauri::command]
pub fn mod_record_remove(
    db: State<Database>,
    registry: State<ModRegistry>,
    mod_id: String,
    collection: String,
    id: String,
) -> Result<(), String> {
    ensure_valid_mod_id(&registry, &mod_id)?;
    crate::db::ensure_writes_allowed()?;
    let conn = db.get_conn();
    conn.execute(
        "DELETE FROM mod_records WHERE mod_id = ?1 AND collection = ?2 AND id = ?3",
        [&mod_id, &collection, &id],
    )
    .map_err(|e| e.to_string())?;
    Ok(())
}

// ============================================================================
// Mod 文件系统 API
// ============================================================================

#[derive(Serialize)]
pub struct ModFileEntry {
    pub name: String,
    pub is_file: bool,
    pub is_dir: bool,
}

/// 校验 relative_path 不逃出 mod 目录，返回绝对路径
/// pub 以便集成测试验证 mod 文件 API 的目录逃逸（../、绝对路径）防御。
pub fn resolve_mod_file_path(
    registry: &ModRegistry,
    mod_id: &str,
    relative_path: &str,
) -> Result<PathBuf, String> {
    ensure_valid_mod_id(registry, mod_id)?;
    let mod_path = registry
        .get_mod_path(mod_id)
        .ok_or_else(|| format!("Mod '{}' not found", mod_id))?;

    if relative_path.contains('\0') {
        return Err("Invalid path".to_string());
    }
    let normalized_rel = relative_path.replace('\\', "/");
    let rel_bytes = normalized_rel.as_bytes();
    if normalized_rel.starts_with('/')
        || (rel_bytes.len() >= 2 && rel_bytes[0].is_ascii_alphabetic() && rel_bytes[1] == b':')
    {
        return Err("Absolute path not allowed".to_string());
    }

    let canonical_mod = mod_path.canonicalize().map_err(|e| e.to_string())?;
    let target = canonical_mod.join(&normalized_rel);

    if target.exists() {
        let canonical_target = target.canonicalize().map_err(|e| e.to_string())?;
        if !canonical_target.starts_with(&canonical_mod) {
            return Err("Path traversal detected".to_string());
        }
        Ok(canonical_target)
    } else {
        // 目标不存在时（如写入新文件），手动校验组件不逃出目录
        let mut check = canonical_mod.clone();
        for component in std::path::Path::new(&normalized_rel).components() {
            match component {
                std::path::Component::Normal(name) => check.push(name),
                std::path::Component::ParentDir => {
                    if !check.pop() {
                        return Err("Path traversal detected".to_string());
                    }
                }
                std::path::Component::RootDir | std::path::Component::Prefix(_) => {
                    return Err("Absolute path not allowed".to_string());
                }
                std::path::Component::CurDir => {}
            }
        }
        if !check.starts_with(&canonical_mod) {
            return Err("Path traversal detected".to_string());
        }
        // 组件校验看不到链接语义：若中间目录是指向外部的符号链接（mod 目录内
        // link -> 外部目录），写 link/x 会落到 mod 目录外。锚定最近存在的祖先
        // canonicalize 再校验一次（Path::exists 跟随链接；链接断裂时目标写入
        // 本身就会失败，此处按通过处理）。
        let mut ancestor = target.as_path();
        while !ancestor.exists() {
            match ancestor.parent() {
                Some(p) => ancestor = p,
                None => break,
            }
        }
        if ancestor.exists() {
            let canonical_ancestor = ancestor.canonicalize().map_err(|e| e.to_string())?;
            if !canonical_ancestor.starts_with(&canonical_mod) {
                return Err("Path traversal detected".to_string());
            }
        }
        Ok(target)
    }
}

/// Mod 文件读写大小上限（32 MiB）：mod 可读写自身目录文件（可信模型），
/// 但不设限时一次误读/误写超大文件会把整个缓冲区灌进 IPC 与内存。
const MAX_MOD_FILE_BYTES: u64 = 32 * 1024 * 1024;

/// 读前检查文件大小，超限拒绝（避免一次性读入超大文件）。
fn ensure_file_size_within_limit(path: &Path) -> Result<(), String> {
    let len = std::fs::metadata(path).map_err(|e| e.to_string())?.len();
    if len > MAX_MOD_FILE_BYTES {
        return Err(format!(
            "文件过大（{} 字节），超过 mod 文件读写上限 {} 字节",
            len, MAX_MOD_FILE_BYTES
        ));
    }
    Ok(())
}

#[tauri::command]
pub fn read_mod_file(
    registry: State<ModRegistry>,
    mod_id: String,
    relative_path: String,
) -> Result<String, String> {
    let path = resolve_mod_file_path(&registry, &mod_id, &relative_path)?;
    if !path.is_file() {
        return Err("Path is not a file".to_string());
    }
    ensure_file_size_within_limit(&path)?;
    std::fs::read_to_string(&path).map_err(|e| e.to_string())
}

#[tauri::command]
pub fn read_mod_file_bytes(
    registry: State<ModRegistry>,
    mod_id: String,
    relative_path: String,
) -> Result<Vec<u8>, String> {
    let path = resolve_mod_file_path(&registry, &mod_id, &relative_path)?;
    if !path.is_file() {
        return Err("Path is not a file".to_string());
    }
    ensure_file_size_within_limit(&path)?;
    std::fs::read(&path).map_err(|e| e.to_string())
}

#[tauri::command]
pub fn write_mod_file(
    registry: State<ModRegistry>,
    mod_id: String,
    relative_path: String,
    content: String,
) -> Result<(), String> {
    if content.len() as u64 > MAX_MOD_FILE_BYTES {
        return Err(format!(
            "写入内容过大（{} 字节），超过 mod 文件写入上限 {} 字节",
            content.len(),
            MAX_MOD_FILE_BYTES
        ));
    }
    let path = resolve_mod_file_path(&registry, &mod_id, &relative_path)?;
    fs_util::atomic_write_str(&path, &content)
}

#[tauri::command]
pub fn write_mod_file_bytes(
    registry: State<ModRegistry>,
    mod_id: String,
    relative_path: String,
    bytes: Vec<u8>,
) -> Result<(), String> {
    if bytes.len() as u64 > MAX_MOD_FILE_BYTES {
        return Err(format!(
            "写入内容过大（{} 字节），超过 mod 文件写入上限 {} 字节",
            bytes.len(),
            MAX_MOD_FILE_BYTES
        ));
    }
    let path = resolve_mod_file_path(&registry, &mod_id, &relative_path)?;
    fs_util::atomic_write_bytes(&path, &bytes)
}

#[tauri::command]
pub fn list_mod_files(
    registry: State<ModRegistry>,
    mod_id: String,
    relative_path: String,
) -> Result<Vec<ModFileEntry>, String> {
    let path = resolve_mod_file_path(&registry, &mod_id, &relative_path)?;
    if !path.is_dir() {
        return Err("Path is not a directory".to_string());
    }
    let mut entries = Vec::new();
    for entry in std::fs::read_dir(&path).map_err(|e| e.to_string())? {
        let entry = entry.map_err(|e| e.to_string())?;
        let name = entry.file_name().to_string_lossy().to_string();
        if name.starts_with('.') && name.contains(".tl-") && name.ends_with(".tmp") {
            continue;
        }
        let meta = entry.metadata().map_err(|e| e.to_string())?;
        entries.push(ModFileEntry {
            name,
            is_file: meta.is_file(),
            is_dir: meta.is_dir(),
        });
    }
    Ok(entries)
}

#[tauri::command]
pub fn remove_mod_file(
    registry: State<ModRegistry>,
    mod_id: String,
    relative_path: String,
) -> Result<(), String> {
    let mod_root = registry
        .get_mod_path(&mod_id)
        .ok_or_else(|| format!("Mod '{}' not found", mod_id))?
        .canonicalize()
        .map_err(|e| e.to_string())?;
    let path = resolve_mod_file_path(&registry, &mod_id, &relative_path)?;
    if path == mod_root {
        return Err("Cannot remove mod root directory".to_string());
    }
    if path.is_file() {
        std::fs::remove_file(&path).map_err(|e| e.to_string())
    } else if path.is_dir() {
        std::fs::remove_dir_all(&path).map_err(|e| e.to_string())
    } else {
        Err("Path does not exist".to_string())
    }
}

// ============================================================================
// Mod 导入导出
// ============================================================================

#[tauri::command]
pub fn import_mod(
    app_handle: tauri::AppHandle,
    registry: State<ModRegistry>,
    source_path: String,
) -> Result<ModInfo, String> {
    let source = PathBuf::from(&source_path);
    let manifest_path = source.join("manifest.json");
    if !manifest_path.exists() {
        return Err("所选目录缺少 manifest.json".to_string());
    }

    let content = std::fs::read_to_string(&manifest_path)
        .map_err(|e| format!("无法读取 manifest.json: {}", e))?;
    let manifest: ModManifest =
        serde_json::from_str(&content).map_err(|e| format!("manifest.json 格式错误: {}", e))?;

    if manifest.id.trim().is_empty() {
        return Err("manifest.json 中缺少 id".to_string());
    }

    // 与启动发现路径同一 id 规则（含全点号排除）：非法 id 的 mod 导入后
    // kv/record/file 命令会在调用期全被拒（故障面割裂）；且 id 直接拼接目标目录，
    // ".."/"." 等形态会造成目录逃逸，必须在复制前拦截。
    if !mod_loader::is_valid_mod_id(&manifest.id) {
        return Err(format!(
            "manifest.json 中的 id \"{}\" 非法：仅允许字母、数字及 . _ -，且 ≤128 字符",
            manifest.id
        ));
    }

    let mods_dir = path_service::resolve_app_paths(&app_handle)?.mods_dir;
    let target = mods_dir.join(&manifest.id);

    if target.exists() {
        return Err(format!(
            " mods 目录中已存在 id 为 '{}' 的 mod，请删除后再导入",
            manifest.id
        ));
    }

    // 嵌套防御（与主题安装同一共用判定）：源是目标祖先时 copy_dir_all 会把源递归
    // 搬进其子目录（自我递归）；源即目标/源在目标内时复制语义不成立，逐一明确拒绝。
    match fs_util::detect_dir_nesting(&source, &target)? {
        fs_util::DirNesting::Disjoint => {}
        fs_util::DirNesting::Same => {
            return Err("不能把 mods 目录中已安装的 mod 作为导入源".to_string());
        }
        fs_util::DirNesting::SourceContainsTarget => {
            return Err("不能把 mods 目录的祖先目录作为导入源".to_string());
        }
        fs_util::DirNesting::TargetContainsSource => {
            return Err("导入源不能位于 mods 目标目录内".to_string());
        }
    }

    let stage_dir = mods_dir.join(format!(
        ".mod-import-{}-{}",
        std::process::id(),
        manifest.id
    ));
    let _ = std::fs::remove_dir_all(&stage_dir);
    if let Err(e) = fs_util::copy_dir_all(&source, &stage_dir) {
        let _ = std::fs::remove_dir_all(&stage_dir);
        return Err(e);
    }
    if let Err(e) = std::fs::rename(&stage_dir, &target) {
        let _ = std::fs::remove_dir_all(&stage_dir);
        return Err(format!("导入 mod 落位失败: {}", e));
    }

    // 与启动发现路径（lib.rs）同一共用版本兼容判定，不再硬编码 true。
    let app_version = settings_service::get_app_version();
    let (mut is_compatible, mut incompatible_reason) =
        mod_loader::check_app_version_compat(&manifest, app_version);

    // 依赖 / load_after 校验（基于已注册的其它 mod 全集；与启动检查/reassess 同款口径）
    if is_compatible {
        let mod_map: std::collections::HashMap<String, ModInfo> = registry
            .list_mods()
            .into_iter()
            .map(|m| (m.manifest.id.clone(), m))
            .collect();

        let reasons = dependency_issues(&manifest, &mod_map);
        if !reasons.is_empty() {
            is_compatible = false;
            incompatible_reason = Some(format!("依赖未满足：{}", reasons.join("；")));
        }
    }

    registry.register(
        manifest.clone(),
        target.clone(),
        false,
        is_compatible,
        incompatible_reason.clone(),
    );

    Ok(ModInfo {
        manifest: manifest.clone(),
        enabled: false,
        path: target.to_string_lossy().to_string(),
        is_compatible,
        incompatible_reason,
    })
}

#[tauri::command]
pub fn export_mod(
    registry: State<ModRegistry>,
    mod_id: String,
    target_dir: String,
) -> Result<String, String> {
    let mod_path = registry
        .get_mod_path(&mod_id)
        .ok_or_else(|| format!("Mod '{}' not found", mod_id))?;
    let target = PathBuf::from(&target_dir).join(&mod_id);

    if target.exists() {
        return Err(format!("目标目录中已存在 '{}' 文件夹", mod_id));
    }

    // 嵌套防御（与 import_mod 同一共用判定）：导出目标是 mod 目录的子路径时
    // copy_dir_all 会把源递归搬进其自身子目录（自我递归），逐一明确拒绝。
    match fs_util::detect_dir_nesting(&mod_path, &target)? {
        fs_util::DirNesting::Disjoint => {}
        fs_util::DirNesting::Same => {
            return Err("不能把 mod 导出到其自身目录".to_string());
        }
        fs_util::DirNesting::SourceContainsTarget => {
            return Err("不能把 mod 导出到其目录内部".to_string());
        }
        fs_util::DirNesting::TargetContainsSource => {
            return Err("导出目标目录不能包含 mod 源目录".to_string());
        }
    }

    let stage_dir = PathBuf::from(&target_dir).join(format!(
        ".mod-export-{}-{}",
        std::process::id(),
        mod_id
    ));
    let _ = std::fs::remove_dir_all(&stage_dir);
    if let Err(e) = fs_util::copy_dir_all(&mod_path, &stage_dir) {
        let _ = std::fs::remove_dir_all(&stage_dir);
        return Err(e);
    }
    if let Err(e) = std::fs::rename(&stage_dir, &target) {
        let _ = std::fs::remove_dir_all(&stage_dir);
        return Err(format!("导出 mod 落位失败: {}", e));
    }
    Ok(target.to_string_lossy().to_string())
}
