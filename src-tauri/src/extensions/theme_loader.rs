use crate::extensions::fs_util;
use crate::models::{
    CustomThemesResult, ThemeDefinition, ThemeExportPayload, ThemeInstallResult, ThemeLoadError,
    ThemeValidationIssue,
};
use std::collections::HashSet;
use std::path::Path;

const REQUIRED_VARIABLES: &[&str] = &[
    "font-family",
    "font-family-mono",
    "font-family-body",
    "font-size-xs",
    "font-size-sm",
    "font-size-base",
    "font-size-lg",
    "font-size-xl",
    "font-weight-normal",
    "font-weight-medium",
    "font-weight-semibold",
    "font-weight-bold",
    "line-height-tight",
    "line-height-normal",
    "letter-spacing",
    "radius-sm",
    "radius-md",
    "radius-lg",
    "radius-xl",
    "radius-2xl",
    "radius-3xl",
    "radius-full",
    "shadow-sm",
    "shadow-md",
    "shadow-lg",
    "shadow-lift",
    "shadow-well",
    "shadow-focus",
    "shadow-overlay",
    "shadow-dropdown",
    "shadow-card",
    "shadow-glow",
    "glass-bg",
    "glass-bg-strong",
    "glass-blur",
    "glass-border",
    "glass-highlight",
    "glass-shadow",
    "glass-accent-bar",
    "spacing-unit",
    "spacing-xs",
    "spacing-sm",
    "spacing-md",
    "spacing-lg",
    "spacing-xl",
    "transition-fast",
    "transition-normal",
    "transition-slow",
    "bg-gradient",
    "card-backdrop-filter",
    "sidebar-backdrop-filter",
    "welcome-accent-gradient",
    "media-caption-gradient",
    "status-warning-bg",
    "status-success-bg",
    "tag-preset-colors",
    "sidebar-width",
    "grid-col-min",
    "bg-base",
    "bg-surface",
    "bg-card",
    "bg-hover",
    "bg-active",
    "bg-overlay",
    "bg-elevated",
    "bg-card-hover",
    "bg-input",
    "bg-input-hover",
    "text-primary",
    "text-secondary",
    "text-tertiary",
    "text-muted",
    "text-faint",
    "text-ghost",
    "text-placeholder",
    "text-invert",
    "border-subtle",
    "border-default",
    "border-medium",
    "border-strong",
    "accent-primary",
    "accent-primary-hover",
    "accent-primary-bg",
    "accent-primary-bg-light",
    "accent-primary-ink",
    "accent-primary-shallow",
    "accent-signal",
    "row-selected-bg",
    "row-selected-fg",
    "row-selected-sub-fg",
    "row-selected-shadow",
    "row-selected-weight",
    "color-danger",
    "color-on-danger",
    "color-danger-hover",
    "color-danger-bg",
    "color-danger-ink",
    "color-warning-ink",
    "color-success-ink",
    "color-info-ink",
    "color-warning",
    "color-success",
    "color-favorite",
    "color-focus-ring",
    "overlay-bg",
    "scrollbar-thumb",
    "scrollbar-thumb-hover",
    "z-bg-decoration",
    "z-context-overlay",
    "z-context-menu",
    "z-context-submenu",
    "z-drag-ghost",
    "z-welcome-modal",
    "z-floating-panel",
    "z-quick-preview",
    "z-settings-overlay",
    "z-settings-panel",
    "z-command-palette",
    "z-shortcuts-help",
    "z-mod-confirm-overlay",
    "z-mod-confirm-panel",
    "z-migration-overlay",
    "z-migration-panel",
    "z-toast",
    "drag-ghost-offset-x",
    "drag-ghost-offset-y",
    "tag-color-alpha",
    "tag-selected-alpha",
    "tag-muted-alpha",
    "tag-selected-border-alpha",
    "border-width",
    "border-style",
    "panel-floating-min-width",
    "panel-floating-min-height",
    "panel-floating-border-radius",
    "panel-titlebar-height",
    "panel-titlebar-bg",
    "panel-body-bg",
    "panel-border-color",
];

// 保留 id 组成：14 套内置主题的 uuid + 迁移仍会改写的全部停用字符串 id
// （v008/v009/v010 的输入 id）——自定义/mod 主题占用这些 id 会与内置主题或
// 持久化配置的迁移映射产生歧义。与前端 modRuntime::RESERVED_THEME_IDS 同步。
const RESERVED_THEME_IDS: &[&str] = &[
    // 在架内置主题 uuid（src/themes/ryuuji.ts DEFS 与 sakura.ts）
    "7f47aab2-74bb-4c77-b99b-550f0acf3c9c",
    "8cebf811-9b9d-4c49-ac9f-1d1fa685ce93",
    "668e5856-9d9f-481a-8f82-325372d2e256",
    "65596bf6-3aaf-4322-93f2-bbb60cb94b5d",
    "3f8ae7b3-244f-4429-a7bc-84d8bbde3ca2",
    "cd4665e5-081f-434b-943f-bd44b49cd6ac",
    "6794e521-fd01-4e6d-997a-c4d0f1c66de2",
    "f2368e2a-ee19-4192-96ea-3db85f15c74d",
    "70492696-751c-4a29-9ab4-09ad8ddff1a4",
    "ad9b379f-0f3d-45e3-8b55-bf077b4ab97a",
    "e0f5add7-8b67-42c9-9b2b-c7bbf49e255d",
    "6c309a70-ec6a-4429-8299-c4cde7c0ffcc",
    "5298ac16-455f-42f8-8bc8-e9b03ee0fdbf",
    "cfaadcb4-7e85-460c-a8fe-52e848959719",
    "f04d4499-959f-4e56-859d-3e84764e325d",
    "2db7495f-f5a6-43a8-b826-267170dc74f3",
    // 迁移仍会改写的停用字符串 id
    "sakura",
    "light",
    "dark",
    "cyber-cyan",
    "ryuuji-a1-dark",
    "ryuuji-a2-light",
    "ryuuji-a3-light",
    "ryuuji-a3-dark",
    "ryuuji-a4-light",
    "ryuuji-a4-dark",
    "ryuuji-a5-light",
    "ryuuji-a5-dark",
    "ryuuji-a6-light",
    "ryuuji-a6-dark",
    "ryuuji-b1-light",
    "ryuuji-b1-dark",
    "ryuuji-b2-light",
    "ryuuji-b3-light",
    "ryuuji-b3-dark",
    "ryuuji-b4-light",
    "ryuuji-b4-dark",
];

/// 从目录加载自定义主题文件，返回成功列表与错误列表
pub fn load_custom_themes(themes_dir: &Path) -> CustomThemesResult {
    let mut themes = Vec::new();
    let mut errors = Vec::new();
    let mut seen_ids = HashSet::new();

    let entries = match std::fs::read_dir(themes_dir) {
        Ok(entries) => entries,
        Err(e) => {
            errors.push(ThemeLoadError {
                file_name: themes_dir
                    .file_name()
                    .map(|n| n.to_string_lossy().to_string())
                    .unwrap_or_else(|| "themes".to_string()),
                error: format!("无法读取主题目录: {}", e),
            });
            return CustomThemesResult { themes, errors };
        }
    };

    for entry in entries.flatten() {
        if entry
            .file_name()
            .to_str()
            .is_some_and(|n| n.starts_with('.'))
        {
            continue;
        }
        let path = entry.path();
        let manifest_path = if path.is_dir() {
            path.join("theme.json")
        } else if path.extension().and_then(|e| e.to_str()) == Some("json") {
            path.clone()
        } else {
            continue;
        };

        let file_name = manifest_path
            .file_name()
            .map(|n| n.to_string_lossy().to_string())
            .unwrap_or_else(|| "theme.json".to_string());

        let content = match std::fs::read_to_string(&manifest_path) {
            Ok(c) => c,
            Err(e) => {
                errors.push(ThemeLoadError {
                    file_name,
                    error: format!("无法读取文件: {}", e),
                });
                continue;
            }
        };

        let mut theme: ThemeDefinition = match parse_theme_json(&content) {
            Ok(t) => t,
            Err(e) => {
                errors.push(ThemeLoadError {
                    file_name,
                    error: e,
                });
                continue;
            }
        };

        if let Err(error) = validate_theme_for_loading(&theme) {
            errors.push(ThemeLoadError { file_name, error });
            continue;
        }

        if RESERVED_THEME_IDS.contains(&theme.id.as_str()) {
            errors.push(ThemeLoadError {
                file_name,
                error: format!("主题 ID '{}' 与内置主题冲突", theme.id),
            });
            continue;
        }

        if !seen_ids.insert(theme.id.clone()) {
            errors.push(ThemeLoadError {
                file_name,
                error: format!("主题 ID '{}' 与其他自定义主题重复", theme.id),
            });
            continue;
        }

        theme.is_preset = false;
        theme.source = Some("custom".to_string());
        theme.file_name = Some(
            manifest_path.file_name()
                .map(|n| n.to_string_lossy().to_string())
                .unwrap_or_else(|| "theme.json".to_string()),
        );
        themes.push(theme);
    }

    CustomThemesResult { themes, errors }
}

/// 从任意路径安装主题 JSON 或主题包目录到 Plugins_Theme，并返回标准化主题。
pub fn install_theme_file(
    themes_dir: &Path,
    source_path: &Path,
) -> Result<ThemeInstallResult, String> {
    std::fs::create_dir_all(themes_dir).map_err(|e| format!("无法创建主题目录: {}", e))?;

    let manifest_path = if source_path.is_dir() {
        source_path.join("theme.json")
    } else if source_path.extension().and_then(|e| e.to_str()) == Some("json") {
        source_path.to_path_buf()
    } else {
        return Err("请选择 .json 主题文件或包含 theme.json 的主题包目录".to_string());
    };

    let content = std::fs::read_to_string(&manifest_path)
        .map_err(|e| format!("无法读取主题文件: {}", e))?;
    let mut theme = parse_theme_json(&content)?;
    validate_theme_for_loading(&theme)?;

    if RESERVED_THEME_IDS.contains(&theme.id.as_str()) {
        return Err(format!(
            "主题 ID '{}' 与内置主题冲突，请修改 id 后再导入",
            theme.id
        ));
    }

    let validation_issues = validate_theme_contract(&theme);
    let file_stem = sanitize_theme_file_stem(&theme.id);
    let file_name = if source_path.is_dir() {
        "theme.json".to_string()
    } else {
        format!("{}.json", file_stem)
    };
    let target_path = if source_path.is_dir() {
        themes_dir.join(&file_stem)
    } else {
        themes_dir.join(&file_name)
    };
    let replaced = target_path.exists();

    theme.is_preset = false;
    theme.source = Some("custom".to_string());
    theme.file_name = Some(file_name);

    if source_path.is_dir() {
        // 嵌套防御（与 mod 导入/导出同一共用判定 fs_util::detect_dir_nesting）：
        // 源即目标时 remove_dir_all + copy_dir_all 会先把源删掉再拷贝失败（主题被自删）；
        // 源与目标互相包含时替换语义不成立或会自我递归，必须逐一区分处理。
        match fs_util::detect_dir_nesting(source_path, &target_path)? {
            fs_util::DirNesting::Same => {
                // 源即目标（对已安装的主题包再次导入）：跳过删除与拷贝，原子重写 theme.json。
                let payload = theme_to_pretty_json(&theme)?;
                fs_util::atomic_write_str(&target_path.join("theme.json"), &payload)
                    .map_err(|e| format!("无法写入主题文件: {}", e))?;
            }
            fs_util::DirNesting::SourceContainsTarget => {
                return Err("不能把主题目录的父目录作为主题包导入".to_string());
            }
            fs_util::DirNesting::TargetContainsSource => {
                return Err("不能把已安装主题目录内的子目录作为主题包导入".to_string());
            }
            fs_util::DirNesting::Disjoint => {
                // 先完整拷贝并刷盘到同级暂存目录，成功后再替换旧目录：
                // 避免拷贝中途失败或进程崩溃把用户原本已安装的旧主题包误删。
                let stage_dir = themes_dir.join(format!(
                    ".theme-stage-{}-{}",
                    std::process::id(),
                    file_stem
                ));
                let backup_dir = themes_dir.join(format!(
                    ".theme-prev-{}-{}",
                    std::process::id(),
                    file_stem
                ));
                let _ = std::fs::remove_dir_all(&stage_dir);
                let _ = std::fs::remove_dir_all(&backup_dir);
                let stage_res = (|| -> Result<(), String> {
                    fs_util::copy_dir_all(source_path, &stage_dir)?;
                    let payload = theme_to_pretty_json(&theme)?;
                    fs_util::atomic_write_str(&stage_dir.join("theme.json"), &payload)
                        .map_err(|e| format!("无法写入主题文件: {}", e))
                })();
                if let Err(e) = stage_res {
                    let _ = std::fs::remove_dir_all(&stage_dir);
                    return Err(e);
                }
                if replaced {
                    if let Err(e) = std::fs::rename(&target_path, &backup_dir) {
                        let _ = std::fs::remove_dir_all(&stage_dir);
                        return Err(format!("无法替换主题包: {}", e));
                    }
                }
                if let Err(e) = std::fs::rename(&stage_dir, &target_path) {
                    let _ = std::fs::remove_dir_all(&stage_dir);
                    if replaced {
                        let _ = std::fs::rename(&backup_dir, &target_path);
                    }
                    return Err(format!("无法落位主题包: {}", e));
                }
                if replaced {
                    let _ = std::fs::remove_dir_all(&backup_dir);
                }
            }
        }
    } else {
        let payload = theme_to_pretty_json(&theme)?;
        fs_util::atomic_write_str(&target_path, &payload)
            .map_err(|e| format!("无法写入主题文件: {}", e))?;
    }

    Ok(ThemeInstallResult {
        theme,
        replaced,
        file_path: target_path.to_string_lossy().to_string(),
        validation_issues,
    })
}

/// 写出主题 JSON 到用户选择的位置。
pub fn export_theme_file(
    theme: ThemeDefinition,
    target_path: &Path,
) -> Result<ThemeExportPayload, String> {
    let file_name = target_path
        .file_name()
        .map(|n| n.to_string_lossy().to_string())
        .unwrap_or_else(|| format!("{}.json", sanitize_theme_file_stem(&theme.id)));
    let json = theme_to_pretty_json(&theme)?;

    fs_util::atomic_write_str(target_path, &json)
        .map_err(|e| format!("无法写入导出文件: {}", e))?;

    Ok(ThemeExportPayload {
        theme,
        file_name,
        json,
    })
}

fn parse_theme_json(content: &str) -> Result<ThemeDefinition, String> {
    serde_json::from_str(content).map_err(|e| format!("JSON 格式错误: {}", e))
}

fn validate_theme_for_loading(theme: &ThemeDefinition) -> Result<(), String> {
    if theme.id.trim().is_empty() {
        return Err("缺少主题 id".to_string());
    }
    if theme.name.trim().is_empty() {
        return Err("缺少主题 name".to_string());
    }
    if theme.variables.is_empty() {
        return Err("缺少 variables 或 variables 为空".to_string());
    }
    if let Some(invalid_key) = theme
        .variables
        .keys()
        .find(|key| key.trim().is_empty() || key.starts_with("--"))
    {
        return Err(format!(
            "变量名 '{}' 无效，变量名不能为空且不应包含 -- 前缀",
            invalid_key
        ));
    }
    Ok(())
}

fn validate_theme_contract(theme: &ThemeDefinition) -> Vec<ThemeValidationIssue> {
    let mut issues = Vec::new();
    for key in REQUIRED_VARIABLES {
        if !theme.variables.contains_key(*key) {
            issues.push(ThemeValidationIssue {
                level: "warning".to_string(),
                message: format!("缺少推荐变量 '{}'", key),
            });
        }
    }
    issues
}

fn sanitize_theme_file_stem(id: &str) -> String {
    let mut stripped = false;
    let sanitized: String = id
        .chars()
        .map(|ch| {
            if ch.is_ascii_alphanumeric() || ch == '-' || ch == '_' {
                ch
            } else {
                stripped = true;
                '-'
            }
        })
        .collect();
    let trimmed = sanitized.trim_matches('-');
    if trimmed.is_empty() {
        // 非 ASCII 主题 ID（如中文 ID）附加稳定短哈希，避免不同主题互相覆盖 theme.json
        let mut h: u32 = 2166136261;
        for b in id.as_bytes() {
            h ^= *b as u32;
            h = h.wrapping_mul(16777619);
        }
        format!("theme-{h:08x}")
    } else if stripped {
        let mut h: u32 = 2166136261;
        for b in id.as_bytes() {
            h ^= *b as u32;
            h = h.wrapping_mul(16777619);
        }
        format!("{trimmed}-{h:08x}")
    } else {
        trimmed.to_string()
    }
}

fn theme_to_pretty_json(theme: &ThemeDefinition) -> Result<String, String> {
    let mut export_theme = theme.clone();
    export_theme.is_preset = false;
    export_theme.source = None;
    export_theme.file_name = None;
    serde_json::to_string_pretty(&export_theme).map_err(|e| format!("无法序列化主题: {}", e))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_and_validate_minimal_theme() {
        let json = r#"{"id":"t","name":"T","variables":{"accent-primary":"white"}}"#;
        let theme = parse_theme_json(json).expect("parse minimal theme");
        assert_eq!(theme.id, "t");
        validate_theme_for_loading(&theme).expect("minimal theme should be loadable");
        // 缺少绝大多数推荐变量 → 产生 warning 级 issue（不阻断加载）
        assert!(!validate_theme_contract(&theme).is_empty());
    }

    #[test]
    fn validate_rejects_empty_id_and_bad_variable_keys() {
        let no_id = parse_theme_json(r#"{"id":"","name":"T","variables":{"a":"b"}}"#).unwrap();
        assert!(validate_theme_for_loading(&no_id).is_err());

        let empty_vars = parse_theme_json(r#"{"id":"t","name":"T","variables":{}}"#).unwrap();
        assert!(validate_theme_for_loading(&empty_vars).is_err());

        let bad_key = parse_theme_json(r#"{"id":"t","name":"T","variables":{"--x":"b"}}"#).unwrap();
        assert!(validate_theme_for_loading(&bad_key).is_err());
    }

    #[test]
    fn parse_theme_json_rejects_invalid_json() {
        assert!(parse_theme_json("{ not json").is_err());
    }
}
