//! 目录复制与崩溃/断电安全原子写共用工具：
//! - mod 导入/导出与主题包安装统一复用目录复制与嵌套检测，保证「不跟随链接/重解析点」与「源/目标嵌套」单一来源；
//! - 配置文件、同义词、Mod 文件、主题文件、数据库备份快照统一复用「同目录唯一临时文件 → `sync_all` 刷盘 →
//!   `MoveFileExW(REPLACE_EXISTING | WRITE_THROUGH)` 原子落位」，杜绝进程崩溃或直接断电留下半截/零字节文件。

use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

static TEMP_SEQ: AtomicU64 = AtomicU64::new(1);

/// Windows 重解析点（junction / symlink）属性位（FILE_ATTRIBUTE_REPARSE_POINT）。
#[cfg(windows)]
const FILE_ATTRIBUTE_REPARSE_POINT: u32 = 0x400;

/// 生成与 `target` 同目录（同一文件系统/卷）的唯一临时文件路径，确保重命名是纯元数据原子操作。
pub fn unique_sibling_temp_path(target: &Path) -> PathBuf {
    let seq = TEMP_SEQ.fetch_add(1, Ordering::Relaxed);
    let pid = std::process::id();
    let base_name = target
        .file_name()
        .and_then(|n| n.to_str())
        .filter(|s| !s.is_empty())
        .unwrap_or("file");
    let temp_name = format!(".{base_name}.tl-{pid}-{seq}.tmp");
    match target.parent() {
        Some(parent) if !parent.as_os_str().is_empty() => parent.join(temp_name),
        _ => PathBuf::from(temp_name),
    }
}

/// 将已存在的文件数据与元数据刷入持久存储（Windows 下调用 `FlushFileBuffers`）。
pub fn sync_file_data(path: &Path) -> Result<(), String> {
    let file = std::fs::OpenOptions::new()
        .write(true)
        .open(path)
        .map_err(|e| format!("打开待刷盘文件 {:?} 失败: {}", path, e))?;
    file.sync_all()
        .map_err(|e| format!("刷盘文件 {:?} 失败: {}", path, e))
}

/// 将同卷临时文件原子替换到 `target`（支持覆盖已有目标文件，并在 Windows 上穿透写回目录项）。
/// 失败时自动清理 `src_temp`。
pub fn atomic_replace_file(src_temp: &Path, target: &Path) -> Result<(), String> {
    #[cfg(windows)]
    {
        use std::os::windows::ffi::OsStrExt;
        use windows_sys::Win32::Foundation::GetLastError;
        use windows_sys::Win32::Storage::FileSystem::{
            MoveFileExW, MOVEFILE_REPLACE_EXISTING, MOVEFILE_WRITE_THROUGH,
        };

        let src_w: Vec<u16> = src_temp
            .as_os_str()
            .encode_wide()
            .chain(std::iter::once(0))
            .collect();
        let dst_w: Vec<u16> = target
            .as_os_str()
            .encode_wide()
            .chain(std::iter::once(0))
            .collect();
        let ok = unsafe {
            MoveFileExW(
                src_w.as_ptr(),
                dst_w.as_ptr(),
                MOVEFILE_REPLACE_EXISTING | MOVEFILE_WRITE_THROUGH,
            )
        };
        if ok != 0 {
            return Ok(());
        }
        let code = unsafe { GetLastError() };
        let _ = std::fs::remove_file(src_temp);
        Err(format!(
            "原子替换文件 {:?} 失败（Win32 错误码 {}）",
            target, code
        ))
    }

    #[cfg(not(windows))]
    {
        if let Err(e) = std::fs::rename(src_temp, target) {
            let _ = std::fs::remove_file(src_temp);
            return Err(format!("原子替换文件 {:?} 失败: {}", target, e));
        }
        if let Some(parent) = target.parent() {
            if !parent.as_os_str().is_empty() {
                if let Ok(dir) = std::fs::File::open(parent) {
                    let _ = dir.sync_all();
                }
            }
        }
        Ok(())
    }
}

/// 崩溃与断电安全的字节原子写入：
/// 1. 确保父目录存在；
/// 2. 写入同目录唯一临时文件并调用 `sync_all()` 刷入物理介质；
/// 3. 关闭文件句柄后原子替换目标路径；任一步失败均不破坏目标原文件并清理临时文件。
pub fn atomic_write_bytes(target: &Path, bytes: &[u8]) -> Result<(), String> {
    if let Some(parent) = target.parent() {
        if !parent.as_os_str().is_empty() {
            std::fs::create_dir_all(parent)
                .map_err(|e| format!("无法创建父目录 {:?}: {}", parent, e))?;
        }
    }
    let temp = unique_sibling_temp_path(target);
    let write_res = (|| -> Result<(), String> {
        let mut file = std::fs::File::create(&temp)
            .map_err(|e| format!("创建临时文件 {:?} 失败: {}", temp, e))?;
        file.write_all(bytes)
            .map_err(|e| format!("写入临时文件 {:?} 失败: {}", temp, e))?;
        file.sync_all()
            .map_err(|e| format!("刷盘临时文件 {:?} 失败: {}", temp, e))?;
        Ok(())
    })();
    if let Err(e) = write_res {
        let _ = std::fs::remove_file(&temp);
        return Err(e);
    }
    atomic_replace_file(&temp, target)
}

/// 崩溃与断电安全的 UTF-8 文本原子写入。
pub fn atomic_write_str(target: &Path, content: &str) -> Result<(), String> {
    atomic_write_bytes(target, content.as_bytes())
}

/// 清理指定目录下因历史崩溃/硬断电遗留的陈旧临时文件（`.tl-*-*.tmp`、`*.db.tmp`、`*.pending`、`datapath.json.tmp`）。
/// 仅删除修改时间早于 `max_age` 的文件，绝不干扰并发或正在进行的写入。
pub fn cleanup_stale_temp_files(dir: &Path, max_age: Duration) {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let file_name = entry.file_name();
        let Some(name) = file_name.to_str() else {
            continue;
        };
        let is_temp = (name.starts_with('.') && name.contains(".tl-") && name.ends_with(".tmp"))
            || name.ends_with(".db.tmp")
            || name.ends_with(".pending")
            || name == "datapath.json.tmp"
            || name.starts_with("taglauncher.db.migrating")
            || name.starts_with("taglauncher.db.recovering");
        if !is_temp {
            continue;
        }
        let Ok(meta) = entry.metadata() else {
            continue;
        };
        if !meta.is_file() {
            continue;
        }
        let is_stale = meta
            .modified()
            .ok()
            .and_then(|t| t.elapsed().ok())
            .map_or(false, |age| age >= max_age);
        if is_stale {
            let _ = std::fs::remove_file(entry.path());
        }
    }
}

/// 判断目录项是否为链接/重解析点（复制时不跟随、遇到即跳过）。
/// Windows 上 junction 的 file_type().is_symlink() 为 false，必须用
/// REPARSE_POINT 属性位判定（与 item_service 扫描同一写法）；非 Windows 平台回退 is_symlink。
fn is_reparse_point(meta: &std::fs::Metadata) -> bool {
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0
    }
    #[cfg(not(windows))]
    {
        meta.file_type().is_symlink()
    }
}

/// 递归复制目录。不跟随符号链接/重解析点（遇到即跳过）：包内链接会把包外
/// 任意文件拖入目标目录（主题包随后可能被前端经 convertFileSrc 读取）。
pub fn copy_dir_all(src: &Path, dst: &Path) -> Result<(), String> {
    std::fs::create_dir_all(dst).map_err(|e| e.to_string())?;
    for entry in std::fs::read_dir(src).map_err(|e| e.to_string())? {
        let entry = entry.map_err(|e| e.to_string())?;
        let src_path = entry.path();
        let dst_path = dst.join(entry.file_name());
        let meta = std::fs::symlink_metadata(&src_path).map_err(|e| e.to_string())?;
        if is_reparse_point(&meta) {
            continue;
        }
        if meta.is_dir() {
            copy_dir_all(&src_path, &dst_path)?;
        } else {
            std::fs::copy(&src_path, &dst_path).map_err(|e| e.to_string())?;
        }
    }
    Ok(())
}

/// 源/目标嵌套关系（目录复制前的自我递归防御）。
pub enum DirNesting {
    /// 源即目标
    Same,
    /// 源是目标的祖先：继续复制会把源递归搬进其子目录（copy_dir_all 自我递归）
    SourceContainsTarget,
    /// 源在目标内：替换式删除/复制会连源一起处理掉
    TargetContainsSource,
    /// 无嵌套，可安全复制
    Disjoint,
}

/// canonical 后判定源/目标嵌套关系。目标可能尚不存在（canonicalize 会失败），
/// 退化为 canonicalize 最近存在的祖先后拼回缺失组件（宽松规范化）。
pub fn detect_dir_nesting(source: &Path, target: &Path) -> Result<DirNesting, String> {
    let canonical_source = canonicalize_lenient(source)?;
    let canonical_target = canonicalize_lenient(target)?;
    if canonical_source == canonical_target {
        Ok(DirNesting::Same)
    } else if canonical_target.starts_with(&canonical_source) {
        Ok(DirNesting::SourceContainsTarget)
    } else if canonical_source.starts_with(&canonical_target) {
        Ok(DirNesting::TargetContainsSource)
    } else {
        Ok(DirNesting::Disjoint)
    }
}

/// 宽松 canonicalize：路径不存在时向上找最近存在的祖先，canonicalize 后拼回缺失部分；
/// 一路到根仍不存在（异常形态）时按原样返回，后续比较退化为词法比较。
fn canonicalize_lenient(path: &Path) -> Result<PathBuf, String> {
    let mut missing: Vec<&std::ffi::OsStr> = Vec::new();
    let mut cursor = path;
    loop {
        if cursor.exists() {
            let mut base = cursor
                .canonicalize()
                .map_err(|e| format!("无法解析路径 {:?}: {}", path, e))?;
            for name in missing.iter().rev() {
                base.push(name);
            }
            return Ok(base);
        }
        match (cursor.parent(), cursor.file_name()) {
            (Some(parent), Some(name)) => {
                missing.push(name);
                cursor = parent;
            }
            _ => return Ok(path.to_path_buf()),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn atomic_write_creates_overwrites_and_leaves_no_temp_files() {
        let dir = std::env::temp_dir().join(format!(
            "tl_atomic_fs_{}_{}",
            std::process::id(),
            TEMP_SEQ.fetch_add(1, Ordering::Relaxed)
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();

        let target = dir.join("配置_测试.json");
        atomic_write_str(&target, "{\"v\":1}").unwrap();
        assert_eq!(std::fs::read_to_string(&target).unwrap(), "{\"v\":1}");

        // 覆盖已有文件
        atomic_write_str(&target, "{\"v\":2,\"msg\":\"断电安全\"}").unwrap();
        assert_eq!(
            std::fs::read_to_string(&target).unwrap(),
            "{\"v\":2,\"msg\":\"断电安全\"}"
        );

        let entries: Vec<String> = std::fs::read_dir(&dir)
            .unwrap()
            .flatten()
            .map(|e| e.file_name().to_string_lossy().into_owned())
            .collect();
        assert_eq!(entries, vec!["配置_测试.json".to_string()]);

        // 验证残留临时文件清理只清理超时临时文件，不误删正式文件
        let stale_tmp = dir.join(".配置_测试.json.tl-999-1.tmp");
        let fresh_tmp = dir.join("taglauncher_auto_1.db.tmp");
        std::fs::write(&stale_tmp, b"orphan").unwrap();
        std::fs::write(&fresh_tmp, b"in-progress").unwrap();
        let old_time = std::time::SystemTime::now() - Duration::from_secs(7200);
        std::fs::File::options()
            .write(true)
            .open(&stale_tmp)
            .unwrap()
            .set_modified(old_time)
            .unwrap();

        cleanup_stale_temp_files(&dir, Duration::from_secs(600));
        assert!(!stale_tmp.exists(), "超时孤儿临时文件应被清理");
        assert!(fresh_tmp.exists(), "未超时的在途临时文件不得误删");
        assert!(target.exists(), "正式文件不得受影响");

        let _ = std::fs::remove_dir_all(&dir);
    }
}
