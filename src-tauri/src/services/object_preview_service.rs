use base64::{engine::general_purpose, Engine as _};
use lofty::file::{AudioFile, TaggedFileExt};
use lofty::picture::PictureType;
use lofty::tag::ItemKey;
use serde::Serialize;
use std::cmp::Ordering;
use std::path::{Path, PathBuf};
use std::time::{Duration, UNIX_EPOCH};

/// 单次目录列举返回的最大项数（超大目录只取前 N 项，防内存/IPC 膨胀）。
const MAX_DIR_ENTRIES: usize = 5000;

/// 内嵌封面 base64 的原始字节上限：超过则丢弃（预览降级为无封面），避免撑爆 IPC/内存。
const MAX_COVER_BYTES: usize = 5 * 1_048_576; // 5 MB

#[derive(Debug, Serialize)]
pub struct ObjectFileInfo {
    pub name: String,
    pub path: String,
    pub item_type: String,
    pub is_file: bool,
    pub is_dir: bool,
    pub size: Option<u64>,
    pub modified_at_secs: Option<u64>,
}

#[derive(Debug, Serialize)]
pub struct ObjectDirectoryEntry {
    pub name: String,
    pub path: String,
    pub item_type: String,
    pub is_file: bool,
    pub is_dir: bool,
    pub size: Option<u64>,
}

#[derive(Debug, Serialize)]
pub struct AudioPreviewInfo {
    pub duration_ms: Option<u64>,
    pub sample_rate: Option<u32>,
    pub encoding: Option<String>,
    pub bitrate_kbps: Option<u32>,
    pub bit_depth: Option<u8>,
    pub channels: Option<u8>,
    pub title: Option<String>,
    pub artist: Option<String>,
    pub album: Option<String>,
    pub album_cover_data_url: Option<String>,
}

pub fn get_object_file_info(path: &str) -> Result<ObjectFileInfo, String> {
    let path_buf = PathBuf::from(path);
    let meta = std::fs::metadata(&path_buf).map_err(|e| e.to_string())?;
    let is_app_bundle =
        meta.is_dir() && crate::services::item_service::is_app_bundle_name_or_path(&path_buf);
    let is_dir = meta.is_dir() && !is_app_bundle;
    let is_file = meta.is_file();
    Ok(ObjectFileInfo {
        name: display_name(&path_buf, path),
        path: path.to_string(),
        item_type: if is_app_bundle {
            "exe".to_string()
        } else {
            detect_preview_type_with_dir(&path_buf, is_dir).to_string()
        },
        is_file,
        is_dir,
        size: is_file.then_some(meta.len()),
        modified_at_secs: meta
            .modified()
            .ok()
            .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
            .map(|d| d.as_secs()),
    })
}

pub fn list_object_directory(path: &str) -> Result<Vec<ObjectDirectoryEntry>, String> {
    let dir = PathBuf::from(path);
    if !dir.is_dir() || crate::services::item_service::is_app_bundle_name_or_path(&dir) {
        return Err("路径不是文件夹".to_string());
    }

    let mut entries = Vec::new();
    for entry in std::fs::read_dir(&dir).map_err(|e| e.to_string())? {
        if entries.len() >= MAX_DIR_ENTRIES {
            break;
        }
        let Ok(entry) = entry else { continue };
        let path_buf = entry.path();
        // 使用 symlink_metadata + Reparse Tag 精确过滤符号链接与 NTFS 目录联接，
        // 避免预览目录钻取逃逸已注册的对象范围，同时不误伤 OneDrive / iCloud 云盘目录。
        let Ok(sym_meta) = std::fs::symlink_metadata(&path_buf) else {
            continue;
        };
        if crate::services::file_identity::is_symlink_or_junction(&path_buf, &sym_meta) {
            continue;
        }
        let meta = sym_meta;
        let is_app_bundle =
            meta.is_dir() && crate::services::item_service::is_app_bundle_name_or_path(&path_buf);
        let is_dir = meta.is_dir() && !is_app_bundle;
        let is_file = meta.is_file();
        // 直接复用 DirEntry::metadata() 已缓存的 is_dir，避免旧实现 detect_preview_type 再做 5000 次 stat 系统调用
        let item_type = if is_app_bundle {
            "exe".to_string()
        } else {
            detect_preview_type_with_dir(&path_buf, is_dir).to_string()
        };
        entries.push(ObjectDirectoryEntry {
            name: entry.file_name().to_string_lossy().into_owned(),
            path: path_buf.to_string_lossy().into_owned(),
            item_type,
            is_file,
            is_dir,
            size: is_file.then_some(meta.len()),
        });
    }

    entries.sort_unstable_by(|a, b| {
        b.is_dir
            .cmp(&a.is_dir)
            .then_with(|| cmp_name_case_insensitive(&a.name, &b.name))
    });
    Ok(entries)
}

/// 零堆分配大小写不敏感文件名比较（替代比较器内每次 `to_lowercase()` 的 13 万次堆分配）
#[inline]
fn cmp_name_case_insensitive(a: &str, b: &str) -> Ordering {
    if a.is_ascii() && b.is_ascii() {
        let ab = a.as_bytes();
        let bb = b.as_bytes();
        let n = ab.len().min(bb.len());
        for i in 0..n {
            let ca = ab[i].to_ascii_lowercase();
            let cb = bb[i].to_ascii_lowercase();
            if ca != cb {
                return ca.cmp(&cb);
            }
        }
        return ab.len().cmp(&bb.len());
    }
    let mut ia = a.chars().flat_map(char::to_lowercase);
    let mut ib = b.chars().flat_map(char::to_lowercase);
    loop {
        match (ia.next(), ib.next()) {
            (Some(ca), Some(cb)) => {
                if ca != cb {
                    return ca.cmp(&cb);
                }
            }
            (Some(_), None) => return Ordering::Greater,
            (None, Some(_)) => return Ordering::Less,
            (None, None) => return Ordering::Equal,
        }
    }
}

pub fn get_audio_preview(path: &str) -> Result<AudioPreviewInfo, String> {
    let tagged_file = lofty::read_from_path(path).map_err(|e| e.to_string())?;
    let properties = tagged_file.properties();
    let duration = properties.duration();
    let tag = tagged_file
        .primary_tag()
        .or_else(|| tagged_file.first_tag());

    let album_cover_data_url = tag
        .and_then(select_cover_picture)
        .and_then(picture_data_url);

    Ok(AudioPreviewInfo {
        duration_ms: (duration > Duration::ZERO).then_some(duration.as_millis() as u64),
        sample_rate: properties.sample_rate(),
        encoding: Some(audio_encoding_label(
            path,
            &format!("{:?}", tagged_file.file_type()),
        )),
        bitrate_kbps: properties
            .audio_bitrate()
            .or_else(|| properties.overall_bitrate()),
        bit_depth: properties.bit_depth(),
        channels: properties.channels(),
        title: tag.and_then(|t| t.get_string(ItemKey::TrackTitle).map(str::to_string)),
        artist: tag.and_then(|t| t.get_string(ItemKey::TrackArtist).map(str::to_string)),
        album: tag.and_then(|t| t.get_string(ItemKey::AlbumTitle).map(str::to_string)),
        album_cover_data_url,
    })
}

pub fn extract_audio_cover(path: &str) -> Result<Option<(String, Vec<u8>)>, String> {
    let tagged_file = lofty::read_from_path(path).map_err(|e| e.to_string())?;
    let picture = tagged_file
        .primary_tag()
        .or_else(|| tagged_file.first_tag())
        .and_then(select_cover_picture);

    Ok(picture.and_then(|p| {
        let mime = p.mime_type()?.as_str().to_string();
        Some((mime, p.data().to_vec()))
    }))
}

fn select_cover_picture(tag: &lofty::tag::Tag) -> Option<&lofty::picture::Picture> {
    tag.get_picture_type(PictureType::CoverFront)
        .or_else(|| tag.pictures().first())
}

fn picture_data_url(picture: &lofty::picture::Picture) -> Option<String> {
    let data = picture.data();
    if data.len() > MAX_COVER_BYTES {
        return None;
    }
    let mime = picture.mime_type()?.as_str();
    let encoded = general_purpose::STANDARD.encode(data);
    Some(format!("data:{};base64,{}", mime, encoded))
}

fn display_name(path: &Path, fallback: &str) -> String {
    path.file_name()
        .and_then(|n| n.to_str())
        .unwrap_or(fallback)
        .to_string()
}

fn detect_preview_type_with_dir(path: &Path, is_dir: bool) -> &'static str {
    if is_dir {
        return "folder";
    }
    let Some(ext) = path.extension().and_then(|e| e.to_str()) else {
        return crate::services::item_service::classify_by_extension(None);
    };
    let bytes = ext.as_bytes();
    if bytes.len() <= 16 && bytes.is_ascii() {
        let mut buf = [0u8; 16];
        for (i, &b) in bytes.iter().enumerate() {
            buf[i] = b.to_ascii_lowercase();
        }
        // SAFETY: 输入已校验为纯 ASCII，转小写后仍为有效 UTF-8
        let lower = unsafe { std::str::from_utf8_unchecked(&buf[..bytes.len()]) };
        return crate::services::item_service::classify_by_extension(Some(lower));
    }
    let lower = ext.to_lowercase();
    crate::services::item_service::classify_by_extension(Some(lower.as_str()))
}

#[cfg(test)]
fn detect_preview_type(path: &Path) -> &'static str {
    detect_preview_type_with_dir(path, path.is_dir())
}

fn audio_encoding_label(path: &str, fallback: &str) -> String {
    let ext = Path::new(path)
        .extension()
        .and_then(|e| e.to_str())
        .map(|e| e.to_ascii_lowercase());

    match ext.as_deref() {
        Some("mp3") => "MP3".to_string(),
        Some("mp2") => "MP2".to_string(),
        Some("mp1") => "MP1".to_string(),
        Some("flac") => "FLAC".to_string(),
        Some("wav") | Some("wave") => "WAV".to_string(),
        Some("ogg") => "Ogg Vorbis".to_string(),
        Some("opus") => "Opus".to_string(),
        Some("m4a") | Some("m4b") | Some("m4p") | Some("m4r") => "MPEG-4 Audio".to_string(),
        Some("aac") => "AAC".to_string(),
        Some("aiff") | Some("aif") | Some("aifc") => "AIFF".to_string(),
        Some("ape") => "Monkey's Audio".to_string(),
        Some("wv") => "WavPack".to_string(),
        Some("mpc") | Some("mp+") | Some("mpp") => "Musepack".to_string(),
        Some("spx") => "Speex".to_string(),
        _ => fallback.to_string(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::{SystemTime, UNIX_EPOCH};

    #[test]
    fn detects_media_extensions_with_audio_video_boundary() {
        assert_eq!(detect_preview_type(Path::new("track.mp3")), "audio");
        assert_eq!(detect_preview_type(Path::new("track.flac")), "audio");
        assert_eq!(detect_preview_type(Path::new("track.m4a")), "audio");
        assert_eq!(detect_preview_type(Path::new("clip.mp4")), "video");
        assert_eq!(detect_preview_type(Path::new("clip.m4v")), "video");
        assert_eq!(detect_preview_type(Path::new("track.wma")), "exe");
    }

    #[test]
    fn list_directory_sorts_directories_first() {
        let stamp = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .expect("system time should be after epoch")
            .as_nanos();
        let root = std::env::temp_dir().join(format!("taglauncher-preview-test-{}", stamp));
        let child_dir = root.join("B-folder");
        let child_file = root.join("a-track.mp3");

        std::fs::create_dir_all(&child_dir).expect("create child dir");
        std::fs::write(&child_file, []).expect("create child file");

        let entries = list_object_directory(root.to_str().expect("temp path should be valid UTF-8"))
            .expect("list directory");

        std::fs::remove_dir_all(&root).ok();

        assert_eq!(entries.len(), 2);
        assert!(entries[0].is_dir);
        assert_eq!(entries[0].name, "B-folder");
        assert_eq!(entries[1].item_type, "audio");
    }
}
