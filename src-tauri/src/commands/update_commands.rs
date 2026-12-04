// ============================================================================
// update_commands.rs — 在线更新检查（GitHub Releases）
// ============================================================================
// 设计要点：
// - 只做「检查 + 引导下载」，不做静默自更新：NSIS 安装包由用户确认后经浏览器
//   下载安装，避免引入更新签名密钥管理与后台替换二进制的攻击面（轻量定位）。
// - 数据源为 GitHub Releases API 的 /releases/latest（语义上已排除草稿与预发布）。
// - 网络失败/限流不影响主流程：命令返回 Err，前端静默降级（启动自动检查场景）。
// ============================================================================

use crate::extensions::mod_loader;
use crate::services::settings_service;
use std::io::Read;

/// 更新源仓库（owner/repo）。
const GITHUB_REPO: &str = "KatouRyuuji/TagLauncher";
/// GitHub API 响应大小上限（Release 描述 + 资产列表远小于此）。
const MAX_API_RESPONSE_BYTES: u64 = 2 * 1_048_576;

#[derive(serde::Serialize, Debug, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct UpdateInfo {
    /// 当前运行版本（来自 Cargo 包版本）
    pub current_version: String,
    /// 远端最新版本（已去除 v 前缀）
    pub latest_version: String,
    /// 是否存在更新（latest > current）
    pub has_update: bool,
    /// Release 页面 URL（引导用户浏览器下载）
    pub release_url: String,
    /// 发布说明（原始 Markdown，前端截断展示）
    pub release_notes: String,
    /// 匹配当前架构的安装包直链（找不到时为空，回退 release_url）
    pub installer_url: String,
    /// 安装包字节数（无匹配资产时为 0）
    pub installer_size: u64,
}

/// 检查 GitHub Releases 上是否有新版本。
/// 同步阻塞 HTTP，用 (async) 放到工作线程执行；不触碰数据库锁。
#[tauri::command(async)]
pub fn update_check() -> Result<UpdateInfo, String> {
    let url = format!("https://api.github.com/repos/{}/releases/latest", GITHUB_REPO);
    let resp = ureq::AgentBuilder::new()
        .build()
        .get(&url)
        // GitHub API 要求 User-Agent，否则 403
        .set("User-Agent", &format!("TagLauncher/{}", settings_service::get_app_version()))
        .set("Accept", "application/vnd.github+json")
        .timeout(std::time::Duration::from_secs(10))
        .call()
        .map_err(|e| match e {
            ureq::Error::Status(404, _) => "仓库尚未发布任何 Release".to_string(),
            ureq::Error::Status(403, _) | ureq::Error::Status(429, _) => {
                "GitHub API 请求受限（稍后再试）".to_string()
            }
            other => format!("检查更新失败: {}", other),
        })?;

    // 上限 +1 字节探测：超过上限明确报"响应过大"，而不是静默截断后让 JSON 解析报
    // "格式错误"（用户分不清是响应太大还是内容异常），与 ai_commands 的读取口径一致。
    let mut body = String::new();
    resp.into_reader()
        .take(MAX_API_RESPONSE_BYTES + 1)
        .read_to_string(&mut body)
        .map_err(|e| format!("读取更新信息失败: {}", e))?;
    if body.len() as u64 > MAX_API_RESPONSE_BYTES {
        return Err("更新信息响应超过大小上限（2MB），已中止".to_string());
    }

    parse_release_response(&body, settings_service::get_app_version())
}

/// 解析 GitHub Release JSON，与当前版本比较。
/// 独立纯函数便于单元测试（不发真实网络请求）。
pub fn parse_release_response(json: &str, current_version: &str) -> Result<UpdateInfo, String> {
    let value: serde_json::Value =
        serde_json::from_str(json).map_err(|e| format!("更新信息格式错误: {}", e))?;

    let tag = value["tag_name"].as_str().unwrap_or("").trim();
    if tag.is_empty() {
        return Err("更新信息缺少版本号（tag_name）".to_string());
    }
    // 兼容 "v1.4.0" 与 "1.4.0" 两种 tag 风格
    let latest = tag.trim_start_matches(['v', 'V']).to_string();

    let release_url_raw = value["html_url"].as_str().unwrap_or("");
    let release_url = if is_allowed_download_url(release_url_raw) {
        release_url_raw.to_string()
    } else {
        format!("https://github.com/{}/releases/latest", GITHUB_REPO)
    };
    let release_notes = value["body"].as_str().unwrap_or("").to_string();

    // has_update = current 语义上早于 latest（beta 当前版本也会收到同号正式版提示）
    let has_update = current_is_older(current_version, &latest);

    let (installer_url, installer_size) = pick_installer_asset_for_platform(
        value["assets"].as_array().map(|v| v.as_slice()).unwrap_or(&[]),
        std::env::consts::OS,
        std::env::consts::ARCH,
    );

    Ok(UpdateInfo {
        current_version: current_version.to_string(),
        latest_version: latest,
        has_update,
        release_url,
        release_notes,
        installer_url,
        installer_size,
    })
}

/// has_update 判定：current 语义上早于 latest 即视为有更新。
/// 与裸 semver_gte 的差异：数字段相等时，带预发布段的 current（如 1.6.0-beta）
/// 视为早于同号正式版 latest（1.6.0）——否则 beta 用户永远收不到正式版发布提示
/// （semver_gte 解析时忽略预发布段，会把 1.6.0-beta 与 1.6.0 判等）。
/// 两边都带预发布段时按数字段判等处理（简化语义，beta 递增不提示）。
fn current_is_older(current: &str, latest: &str) -> bool {
    if !mod_loader::semver_gte(current, latest) {
        return true; // current 数字段更小
    }
    if mod_loader::semver_gte(latest, current) {
        // 双向 gte = 数字段相等：仅当 current 是预发布而 latest 是正式版时 current 更早
        let current_is_pre = current.split('-').nth(1).is_some();
        let latest_is_pre = latest.split('-').nth(1).is_some();
        return current_is_pre && !latest_is_pre;
    }
    false
}

/// 按操作系统与 CPU 架构从 Release 资产列表中挑选匹配安装包：
/// - Windows：`_{x64|arm64}-setup.exe`；
/// - macOS：`_{aarch64|arm64|x64|x86_64}.dmg` 或通用包 `_universal.dmg`；
/// - 其他平台返回空，由前端引导打开 Release 页。
pub fn pick_installer_asset_for_platform(
    assets: &[serde_json::Value],
    os: &str,
    arch: &str,
) -> (String, u64) {
    if os == "macos" {
        let suffixes: &[&str] = match arch {
            "aarch64" => &["_aarch64.dmg", "_arm64.dmg", "_universal.dmg"],
            "x86_64" => &["_x64.dmg", "_x86_64.dmg", "_universal.dmg"],
            _ => &["_universal.dmg", ".dmg"],
        };
        for suffix in suffixes {
            for asset in assets {
                let name = asset["name"].as_str().unwrap_or("");
                let url = asset["browser_download_url"].as_str().unwrap_or("");
                let size = asset["size"].as_u64().unwrap_or(0);
                if url.is_empty() || !is_allowed_download_url(url) {
                    continue;
                }
                if name.to_ascii_lowercase().ends_with(suffix) {
                    return (url.to_string(), size);
                }
            }
        }
        return (String::new(), 0);
    }
    if os == "windows" {
        return pick_installer_asset(assets, arch);
    }
    if os == "linux" {
        let suffixes: &[&str] = match arch {
            "x86_64" => &["_amd64.appimage", "_x86_64.appimage", "_amd64.deb"],
            "aarch64" => &["_aarch64.appimage", "_arm64.appimage", "_arm64.deb"],
            _ => &[".appimage", ".deb"],
        };
        for suffix in suffixes {
            for asset in assets {
                let name = asset["name"].as_str().unwrap_or("");
                let url = asset["browser_download_url"].as_str().unwrap_or("");
                let size = asset["size"].as_u64().unwrap_or(0);
                if url.is_empty() || !is_allowed_download_url(url) {
                    continue;
                }
                if name.to_ascii_lowercase().ends_with(suffix) {
                    return (url.to_string(), size);
                }
            }
        }
    }
    (String::new(), 0)
}

/// 从 Release 资产列表中挑选匹配当前架构的 Windows 安装包。
/// tauri NSIS 产物命名形如 `TagLauncher_1.4.0_x64-setup.exe` / `..._arm64-setup.exe`。
/// 已知架构（x64 / arm64）只接受精确后缀；找不到时返回空，前端回退 Release 页。
/// 无法识别的架构才回退第一个合法 .exe，避免 x64 用户拿到 arm64 包。
fn pick_installer_asset(assets: &[serde_json::Value], arch: &str) -> (String, u64) {
    let (arch_token, known_arch) = match arch {
        "x86_64" => ("x64", true),
        "aarch64" => ("arm64", true),
        other => (other, false),
    };
    let wanted_suffix = format!("_{}-setup.exe", arch_token);

    let mut fallback: Option<(&str, u64)> = None;
    for asset in assets {
        let name = asset["name"].as_str().unwrap_or("");
        let url = asset["browser_download_url"].as_str().unwrap_or("");
        let size = asset["size"].as_u64().unwrap_or(0);
        if url.is_empty() || !is_allowed_download_url(url) {
            continue;
        }
        let lower = name.to_ascii_lowercase();
        if lower.ends_with(&wanted_suffix) {
            return (url.to_string(), size);
        }
        if !known_arch && lower.ends_with(".exe") && fallback.is_none() {
            fallback = Some((url, size));
        }
    }
    fallback
        .map(|(u, s)| (u.to_string(), s))
        .unwrap_or((String::new(), 0))
}

/// 只允许打开 GitHub / GitHub 资产域名的 https 链接，避免 Release JSON 被篡改后打开任意 URL。
fn is_allowed_download_url(url: &str) -> bool {
    let url = url.trim();
    let rest = match url.get(..8) {
        Some(prefix) if prefix.eq_ignore_ascii_case("https://") => &url[8..],
        _ => return false,
    };
    let host = rest.split('/').next().unwrap_or("").to_ascii_lowercase();
    matches!(
        host.as_str(),
        "github.com"
            | "www.github.com"
            | "objects.githubusercontent.com"
            | "release-assets.githubusercontent.com"
            | "github-releases.githubusercontent.com"
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_release(tag: &str) -> String {
        format!(
            r###"{{
                "tag_name": "{tag}",
                "html_url": "https://github.com/KatouRyuuji/TagLauncher/releases/tag/{tag}",
                "body": "## 新特性 - WebDAV 云同步",
                "assets": [
                    {{"name": "TagLauncher_9.9.9_arm64-setup.exe", "browser_download_url": "https://github.com/KatouRyuuji/TagLauncher/releases/download/{tag}/arm64.exe", "size": 111}},
                    {{"name": "TagLauncher_9.9.9_x64-setup.exe", "browser_download_url": "https://github.com/KatouRyuuji/TagLauncher/releases/download/{tag}/x64.exe", "size": 222}}
                ]
            }}"###
        )
    }

    #[test]
    fn detects_newer_version_with_v_prefix() {
        let info = parse_release_response(&sample_release("v9.9.9"), "1.4.0").unwrap();
        assert!(info.has_update);
        assert_eq!(info.latest_version, "9.9.9");
        assert_eq!(info.current_version, "1.4.0");
    }

    #[test]
    fn same_or_older_version_is_not_update() {
        let info = parse_release_response(&sample_release("1.4.0"), "1.4.0").unwrap();
        assert!(!info.has_update);
        let info = parse_release_response(&sample_release("1.3.0"), "1.4.0").unwrap();
        assert!(!info.has_update);
    }

    #[test]
    fn prerelease_current_is_notified_of_same_numbered_final() {
        // beta 当前版本应收到同号正式版的发布提示（semver_gte 忽略预发布段会误判相等）
        let info = parse_release_response(&sample_release("1.6.0"), "1.6.0-beta").unwrap();
        assert!(info.has_update, "1.6.0-beta 用户应收到 1.6.0 正式版提示");
        // latest 也是预发布 → 数字段相等不提示（简化语义）
        let info = parse_release_response(&sample_release("v1.6.0-rc.1"), "1.6.0-beta").unwrap();
        assert!(!info.has_update);
    }

    #[test]
    fn picks_arch_matching_installer() {
        let json: serde_json::Value =
            serde_json::from_str(&sample_release("2.0.0")).unwrap();
        let assets = json["assets"].as_array().unwrap().as_slice();

        let (url, size) = pick_installer_asset(assets, "x86_64");
        assert_eq!(
            url,
            "https://github.com/KatouRyuuji/TagLauncher/releases/download/2.0.0/x64.exe"
        );
        assert_eq!(size, 222);

        let (url, size) = pick_installer_asset(assets, "aarch64");
        assert_eq!(
            url,
            "https://github.com/KatouRyuuji/TagLauncher/releases/download/2.0.0/arm64.exe"
        );
        assert_eq!(size, 111);

        let mac_json: serde_json::Value = serde_json::from_str(
            r#"{
                "assets": [
                    {"name": "TagLauncher_2.0.0_aarch64.dmg", "browser_download_url": "https://github.com/KatouRyuuji/TagLauncher/releases/download/2.0.0/TagLauncher_2.0.0_aarch64.dmg", "size": 333},
                    {"name": "TagLauncher_2.0.0_x64.dmg", "browser_download_url": "https://github.com/KatouRyuuji/TagLauncher/releases/download/2.0.0/TagLauncher_2.0.0_x64.dmg", "size": 444}
                ]
            }"#,
        )
        .unwrap();
        let mac_assets = mac_json["assets"].as_array().unwrap().as_slice();
        let (m_arm_url, m_arm_sz) =
            pick_installer_asset_for_platform(mac_assets, "macos", "aarch64");
        assert!(m_arm_url.ends_with("aarch64.dmg") && m_arm_sz == 333);
        let (m_x64_url, m_x64_sz) =
            pick_installer_asset_for_platform(mac_assets, "macos", "x86_64");
        assert!(m_x64_url.ends_with("x64.dmg") && m_x64_sz == 444);
    }

    #[test]
    fn known_arch_without_matching_suffix_returns_empty() {
        let json: serde_json::Value = serde_json::from_str(
            r#"{
                "assets": [
                    {"name": "TagLauncher_2.0.0_arm64-setup.exe", "browser_download_url": "https://github.com/KatouRyuuji/TagLauncher/releases/download/2.0.0/arm64.exe", "size": 111}
                ]
            }"#,
        )
        .unwrap();
        let assets = json["assets"].as_array().unwrap().as_slice();
        let (url, size) = pick_installer_asset(assets, "x86_64");
        assert_eq!(url, "");
        assert_eq!(size, 0);
    }

    #[test]
    fn falls_back_to_first_exe_for_unknown_arch() {
        let json: serde_json::Value =
            serde_json::from_str(&sample_release("2.0.0")).unwrap();
        let assets = json["assets"].as_array().unwrap().as_slice();
        let (url, _) = pick_installer_asset(assets, "riscv64");
        assert_eq!(
            url,
            "https://github.com/KatouRyuuji/TagLauncher/releases/download/2.0.0/arm64.exe"
        );
    }

    #[test]
    fn rejects_non_github_installer_host() {
        let json = r#"{
            "tag_name": "2.0.0",
            "html_url": "https://evil.example/release",
            "body": "",
            "assets": [
                {"name": "TagLauncher_2.0.0_x64-setup.exe", "browser_download_url": "https://evil.example/x.exe", "size": 1}
            ]
        }"#;
        let info = parse_release_response(json, "1.0.0").unwrap();
        assert_eq!(info.installer_url, "");
        assert_eq!(
            info.release_url,
            "https://github.com/KatouRyuuji/TagLauncher/releases/latest"
        );
    }

    #[test]
    fn missing_tag_name_is_error() {
        assert!(parse_release_response(r#"{"assets": []}"#, "1.0.0").is_err());
        assert!(parse_release_response("not json", "1.0.0").is_err());
    }

    #[test]
    fn no_assets_falls_back_to_release_page() {
        let info = parse_release_response(
            r#"{"tag_name": "2.0.0", "html_url": "https://x", "body": "", "assets": []}"#,
            "1.0.0",
        )
        .unwrap();
        assert!(info.has_update);
        assert_eq!(info.installer_url, "");
        assert_eq!(info.installer_size, 0);
        assert_eq!(
            info.release_url,
            "https://github.com/KatouRyuuji/TagLauncher/releases/latest"
        );
    }
}
