//! Windows Shell 图像提取（4 线程常驻 STA COM 池 + 进程级常驻 GDI+ + 原生 `.lnk` 解析 + 云盘占位符防唤醒）：
//! - 经 `IShellItemImageFactory` 获取系统缩略图或关联图标，保留透明通道并使用常驻 GDI+ 编码为 PNG；
//! - 原生通过 `IShellLinkW` + `IPersistFile` + `SHDefExtractIconW` 提取 `.lnk` 目标/自定义图标（无快捷方式角标），
//!   彻底淘汰每次启动 `powershell.exe` 子进程（单次从 300~800ms 降至 ~1.5ms）；
//! - 拦截 OneDrive / iCloud 等云盘未水合占位文件（`FILE_ATTRIBUTE_OFFLINE | RECALL_ON_OPEN | RECALL_ON_DATA_ACCESS`），
//!   仅读取本地系统缩略图缓存（`SIIGBF_INCACHEONLY`），杜绝滚动列表触发后台批量云下载风暴。

#![cfg(target_os = "windows")]

use std::collections::{HashMap, VecDeque};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Condvar, Mutex, OnceLock};

use windows_sys::core::{GUID, HRESULT, PCWSTR};
use windows_sys::Win32::Foundation::SIZE;
use windows_sys::Win32::Graphics::Gdi::{
    CreateCompatibleDC, DeleteDC, DeleteObject, GetDIBits, GetObjectW, BITMAP, BITMAPINFO,
    BITMAPINFOHEADER, BI_RGB, DIB_RGB_COLORS, HBITMAP,
};
use windows_sys::Win32::Graphics::GdiPlus::{
    GdipCreateBitmapFromHICON, GdipCreateBitmapFromScan0, GdipDisposeImage, GdipSaveImageToFile,
    GdiplusStartup, GdiplusStartupInput, GpBitmap, GpImage, PixelFormatAlpha,
    PixelFormatCanonical, PixelFormatGDI, PixelFormatPAlpha,
};
use windows_sys::Win32::Storage::FileSystem::{
    GetFileAttributesW, FILE_ATTRIBUTE_OFFLINE, INVALID_FILE_ATTRIBUTES,
};
use windows_sys::Win32::System::Com::{
    CoInitializeEx, CoUninitialize, COINIT_APARTMENTTHREADED, COINIT_DISABLE_OLE1DDE,
};
use windows_sys::Win32::UI::Shell::{
    SHCreateItemFromParsingName, SHDefExtractIconW, SHGetFileInfoW, SHFILEINFOW, SHGFI_ICON,
    SHGFI_LARGEICON, SIIGBF_BIGGERSIZEOK, SIIGBF_ICONONLY, SIIGBF_INCACHEONLY,
    SIIGBF_THUMBNAILONLY,
};
use windows_sys::Win32::UI::WindowsAndMessaging::{DestroyIcon, GetIconInfo, HICON, ICONINFO};

/// Windows 云占位属性（OneDrive Files On-Demand / Cloud Filter API）
const FILE_ATTRIBUTE_RECALL_ON_OPEN: u32 = 0x0004_0000;
const FILE_ATTRIBUTE_RECALL_ON_DATA_ACCESS: u32 = 0x0040_0000;

/// IID_IShellItemImageFactory
const IID_SHELL_ITEM_IMAGE_FACTORY: GUID = GUID {
    data1: 0xBCC18B79,
    data2: 0xBA16,
    data3: 0x442F,
    data4: [0x80, 0xC4, 0x8A, 0x59, 0xC3, 0x0C, 0x46, 0x3B],
};

/// PNG 编码器 CLSID（GDI+ 内置）
const CLSID_PNG_ENCODER: GUID = GUID {
    data1: 0x557CF406,
    data2: 0x1A04,
    data3: 0x11D3,
    data4: [0x9A, 0x73, 0x00, 0x00, 0xF8, 0x1E, 0xF3, 0x2E],
};

const RPC_E_CHANGED_MODE: HRESULT = -2147417850; // 0x80010106
const THUMB_SIZE: i32 = 256;
const STA_POOL_THREADS: usize = 4;

static PENDING_SEQ: AtomicU64 = AtomicU64::new(1);

#[repr(C)]
struct IShellItemImageFactory {
    lp_vtbl: *const IShellItemImageFactoryVtbl,
}

#[repr(C)]
struct IShellItemImageFactoryVtbl {
    query_interface: *const core::ffi::c_void,
    add_ref: *const core::ffi::c_void,
    release: unsafe extern "system" fn(*mut IShellItemImageFactory) -> u32,
    get_image: unsafe extern "system" fn(
        *mut IShellItemImageFactory,
        SIZE,
        i32, // SIIGBF
        *mut HBITMAP,
    ) -> HRESULT,
}

fn to_wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

/// 检测路径是否为未水合的云端占位文件（OneDrive / iCloud 等），避免触发静默网络拉取。
pub fn is_cloud_placeholder(path: &str) -> bool {
    let wide = to_wide(path);
    let attrs = unsafe { GetFileAttributesW(wide.as_ptr()) };
    if attrs == INVALID_FILE_ATTRIBUTES {
        return false;
    }
    const CLOUD_MASK: u32 =
        FILE_ATTRIBUTE_OFFLINE | FILE_ATTRIBUTE_RECALL_ON_OPEN | FILE_ATTRIBUTE_RECALL_ON_DATA_ACCESS;
    (attrs & CLOUD_MASK) != 0
}

/// 进程级常驻初始化 GDI+（免去每张图标反复启停 GDI+ 编解码器与后台线程）。
fn ensure_gdiplus() -> Result<(), String> {
    static GDIPLUS_INIT: OnceLock<Result<(), String>> = OnceLock::new();
    GDIPLUS_INIT
        .get_or_init(|| unsafe {
            let mut token: usize = 0;
            let input = GdiplusStartupInput {
                GdiplusVersion: 1,
                DebugEventCallback: 0,
                SuppressBackgroundThread: 0,
                SuppressExternalCodecs: 0,
            };
            let status = GdiplusStartup(&mut token, &input, std::ptr::null_mut());
            if status != 0 {
                Err(format!("GdiplusStartup 失败: {status}"))
            } else {
                Ok(())
            }
        })
        .clone()
}

#[derive(Clone, Copy)]
enum JobKind {
    Thumbnail,
    ShellIcon,
    ShortcutIcon,
}

struct StaJob {
    input_path: String,
    output_path: PathBuf,
    kind: JobKind,
    slot: Arc<(Mutex<Option<Result<(), String>>>, Condvar)>,
}

struct StaPool {
    queue: Arc<(Mutex<VecDeque<StaJob>>, Condvar)>,
    started: usize,
}

fn sta_pool() -> &'static StaPool {
    static POOL: OnceLock<StaPool> = OnceLock::new();
    POOL.get_or_init(|| {
        let queue = Arc::new((Mutex::new(VecDeque::<StaJob>::new()), Condvar::new()));
        let mut started = 0usize;
        for idx in 0..STA_POOL_THREADS {
            let q = Arc::clone(&queue);
            let spawned = std::thread::Builder::new()
                .name(format!("tl-shell-sta-{idx}"))
                .spawn(move || unsafe {
                    let coinit = CoInitializeEx(
                        std::ptr::null(),
                        (COINIT_APARTMENTTHREADED | COINIT_DISABLE_OLE1DDE) as u32,
                    );
                    let _should_uninit = coinit == 0 || coinit == 1;
                    loop {
                        let job = {
                            let (lock, cv) = &*q;
                            let mut guard = lock.lock().unwrap_or_else(|e| e.into_inner());
                            while guard.is_empty() {
                                guard = cv.wait(guard).unwrap_or_else(|e| e.into_inner());
                            }
                            guard.pop_front().unwrap()
                        };
                        let res = if coinit < 0 && coinit != RPC_E_CHANGED_MODE {
                            Err(format!("CoInitializeEx 失败: 0x{coinit:08x}"))
                        } else {
                            match std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                                execute_sta_job(&job.input_path, &job.output_path, job.kind)
                            })) {
                                Ok(r) => r,
                                Err(_) => Err("系统缩略图提取内部异常".to_string()),
                            }
                        };
                        // 先从 in_flight 表移除再唤醒等待方，避免新请求误命中已完成槽位拿到旧结果。
                        {
                            let mut map = in_flight_map().lock().unwrap_or_else(|e| e.into_inner());
                            if map.get(&job.output_path).is_some_and(|s| Arc::ptr_eq(s, &job.slot)) {
                                map.remove(&job.output_path);
                            }
                        }
                        let (res_lock, res_cv) = &*job.slot;
                        *res_lock.lock().unwrap_or_else(|e| e.into_inner()) = Some(res);
                        res_cv.notify_all();
                    }
                    #[allow(unreachable_code)]
                    if _should_uninit {
                        CoUninitialize();
                    }
                });
            if spawned.is_ok() {
                started += 1;
            }
        }
        if started == 0 {
            log::error!("[shell-thumb] 无法启动任何 STA 工作线程");
        }
        StaPool { queue, started }
    })
}

type InFlightSlot = Arc<(Mutex<Option<Result<(), String>>>, Condvar)>;

fn in_flight_map() -> &'static Mutex<HashMap<PathBuf, InFlightSlot>> {
    static MAP: OnceLock<Mutex<HashMap<PathBuf, InFlightSlot>>> = OnceLock::new();
    MAP.get_or_init(|| Mutex::new(HashMap::new()))
}

fn run_deduped_job(input_path: &str, output_path: &Path, kind: JobKind) -> Result<(), String> {
    ensure_gdiplus()?;
    let out_key = output_path.to_path_buf();
    let (slot, is_leader) = {
        let mut map = in_flight_map().lock().unwrap_or_else(|e| e.into_inner());
        if let Some(existing) = map.get(&out_key) {
            (Arc::clone(existing), false)
        } else {
            let slot = Arc::new((Mutex::new(None), Condvar::new()));
            map.insert(out_key.clone(), Arc::clone(&slot));
            (slot, true)
        }
    };

    if is_leader {
        let pool = sta_pool();
        if pool.started == 0 {
            let mut map = in_flight_map().lock().unwrap_or_else(|e| e.into_inner());
            if map.get(&out_key).is_some_and(|s| Arc::ptr_eq(s, &slot)) {
                map.remove(&out_key);
            }
            let err = Err("系统缩略图线程池不可用".to_string());
            let (res_lock, res_cv) = &*slot;
            *res_lock.lock().unwrap_or_else(|e| e.into_inner()) = Some(err.clone());
            res_cv.notify_all();
            return err;
        }
        let (q_lock, q_cv) = &*pool.queue;
        q_lock
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .push_back(StaJob {
                input_path: input_path.to_string(),
                output_path: out_key.clone(),
                kind,
                slot: Arc::clone(&slot),
            });
        q_cv.notify_one();
    }

    let (lock, cv) = &*slot;
    let mut guard = lock.lock().unwrap_or_else(|e| e.into_inner());
    while guard.is_none() {
        guard = cv.wait(guard).unwrap_or_else(|e| e.into_inner());
    }
    guard.clone().unwrap()
}

/// 提取 path 的系统缩略图并保存为 PNG。取不到缩略图或任一步骤失败时返回 Err。
pub fn save_shell_thumbnail_png(input_path: &str, output_path: &Path) -> Result<(), String> {
    run_deduped_job(input_path, output_path, JobKind::Thumbnail)
}

/// 提取关联图标，直接访问系统图标缓存和处理器。
pub fn save_shell_icon_png(input_path: &str, output_path: &Path) -> Result<(), String> {
    run_deduped_job(input_path, output_path, JobKind::ShellIcon)
}

/// 原生提取 `.lnk` 快捷方式目标或自定义图标为 PNG（无快捷方式箭头角标，零子进程开销）。
pub fn save_shortcut_icon_png(input_path: &str, output_path: &Path) -> Result<(), String> {
    run_deduped_job(input_path, output_path, JobKind::ShortcutIcon)
}

unsafe fn execute_sta_job(
    input_path: &str,
    output_path: &Path,
    kind: JobKind,
) -> Result<(), String> {
    let seq = PENDING_SEQ.fetch_add(1, Ordering::Relaxed);
    let pending = output_path.with_extension(format!("{}.{}.pending", std::process::id(), seq));

    let extract_res = match kind {
        JobKind::Thumbnail => {
            if is_cloud_placeholder(input_path) {
                // 云占位文件：仅尝试系统本地缩略图缓存，绝不触发网络水合下载
                save_shell_image_png_inner(
                    input_path,
                    &pending,
                    THUMB_SIZE,
                    SIIGBF_THUMBNAILONLY | SIIGBF_INCACHEONLY,
                )
            } else {
                // 本地文件：先查 Explorer 已缓存缩略图快路径，未命中再实时解码首帧
                save_shell_image_png_inner(
                    input_path,
                    &pending,
                    THUMB_SIZE,
                    SIIGBF_THUMBNAILONLY | SIIGBF_INCACHEONLY,
                )
                .or_else(|_| {
                    save_shell_image_png_inner(input_path, &pending, THUMB_SIZE, SIIGBF_THUMBNAILONLY)
                })
            }
        }
        JobKind::ShellIcon => save_shell_image_png_inner(input_path, &pending, 128, SIIGBF_ICONONLY),
        JobKind::ShortcutIcon => save_shortcut_icon_png_inner(input_path, &pending),
    };

    let final_res = extract_res.and_then(|_| {
        std::fs::rename(&pending, output_path)
            .map_err(|error| format!("发布系统图像失败: {error}"))
    });
    if final_res.is_err() {
        match std::fs::remove_file(&pending) {
            Ok(()) => {}
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(error) => log::warn!("[icons] 清理临时图像失败: {error}"),
        }
    }
    final_res
}

/// 展开 Windows `%VAR%` 环境变量（供 `.lnk` 自定义图标与目标路径解析使用）。
fn expand_percent_env(raw: &str) -> String {
    if !raw.contains('%') {
        return raw.to_string();
    }
    let mut out = String::with_capacity(raw.len());
    let mut rest = raw;
    while let Some(start) = rest.find('%') {
        out.push_str(&rest[..start]);
        let after = &rest[start + 1..];
        if let Some(end) = after.find('%') {
            let var_name = &after[..end];
            if !var_name.is_empty() {
                if let Ok(val) = std::env::var(var_name) {
                    out.push_str(&val);
                    rest = &after[end + 1..];
                    continue;
                }
            }
            out.push('%');
            out.push_str(var_name);
            out.push('%');
            rest = &after[end + 1..];
        } else {
            out.push_str(&rest[start..]);
            return out;
        }
    }
    out.push_str(rest);
    out
}

fn wide_nul_str(buf: &[u16]) -> String {
    let end = buf.iter().position(|&c| c == 0).unwrap_or(buf.len());
    String::from_utf16_lossy(&buf[..end])
        .trim()
        .trim_matches('"')
        .to_string()
}

unsafe fn save_shortcut_icon_png_inner(
    input_path: &str,
    output_path: &Path,
) -> Result<(), String> {
    use windows::Win32::System::Com::{
        CoCreateInstance, IPersistFile, CLSCTX_INPROC_SERVER, STGM_READ,
    };
    use windows::Win32::UI::Shell::{IShellLinkW, ShellLink};
    use windows_core::{Interface, PCWSTR as WinPCWSTR};

    if input_path
        .rsplit('.')
        .next()
        .is_some_and(|ext| ext.eq_ignore_ascii_case("lnk"))
    {
        if let Ok(link) = CoCreateInstance::<_, IShellLinkW>(&ShellLink, None, CLSCTX_INPROC_SERVER)
        {
            if let Ok(persist) = link.cast::<IPersistFile>() {
                let lnk_wide = to_wide(input_path);
                if persist
                    .Load(WinPCWSTR(lnk_wide.as_ptr()), STGM_READ)
                    .is_ok()
                {
                    // 1) 优先提取快捷方式显式指定的自定义 IconLocation（支持 dll/exe/ico 内指定序号，无箭头角标）
                    let mut icon_buf = [0u16; 1024];
                    let mut icon_index: i32 = 0;
                    if link.GetIconLocation(&mut icon_buf, &mut icon_index).is_ok() {
                        let icon_loc = expand_percent_env(&wide_nul_str(&icon_buf));
                        if !icon_loc.is_empty() && Path::new(&icon_loc).exists() {
                            let mut hicon: HICON = std::ptr::null_mut();
                            let hr = SHDefExtractIconW(
                                to_wide(&icon_loc).as_ptr(),
                                icon_index,
                                0,
                                &mut hicon,
                                std::ptr::null_mut(),
                                128,
                            );
                            if hr == 0 && !hicon.is_null() {
                                let saved = save_icon_as_png(hicon, output_path);
                                DestroyIcon(hicon);
                                if saved.is_ok() {
                                    return Ok(());
                                }
                            }
                            if icon_index == 0
                                && save_shell_image_png_inner(
                                    &icon_loc,
                                    output_path,
                                    128,
                                    SIIGBF_ICONONLY,
                                )
                                .is_ok()
                            {
                                return Ok(());
                            }
                        }
                    }

                    // 2) 解析目标程序/文件路径并直接提取目标图标（自动去除快捷方式左下角箭头角标）
                    let mut target_buf = [0u16; 1024];
                    if link
                        .GetPath(&mut target_buf, std::ptr::null_mut(), 0)
                        .is_ok()
                    {
                        let target = expand_percent_env(&wide_nul_str(&target_buf));
                        if !target.is_empty()
                            && Path::new(&target).exists()
                            && save_shell_image_png_inner(
                                &target,
                                output_path,
                                128,
                                SIIGBF_ICONONLY,
                            )
                            .is_ok()
                        {
                            return Ok(());
                        }
                    }
                }
            }
        }
    }

    // 3) 兜底：UWP 应用快捷方式、目标不存在或非 .lnk 文件，回退提取对象本体关联图标
    save_shell_image_png_inner(input_path, output_path, 128, SIIGBF_ICONONLY)
}

unsafe fn save_shell_image_png_inner(
    input_path: &str,
    output_path: &Path,
    size: i32,
    flags: i32,
) -> Result<(), String> {
    let path_wide = to_wide(input_path);
    let mut factory: *mut IShellItemImageFactory = std::ptr::null_mut();
    let hr = SHCreateItemFromParsingName(
        path_wide.as_ptr() as PCWSTR,
        std::ptr::null_mut(),
        &IID_SHELL_ITEM_IMAGE_FACTORY,
        &mut factory as *mut _ as *mut *mut core::ffi::c_void,
    );
    if hr < 0 || factory.is_null() {
        return Err(format!("SHCreateItemFromParsingName 失败: 0x{hr:08x}"));
    }

    let result = extract_and_save(factory, output_path, size, flags);

    let vtbl = (*factory).lp_vtbl;
    ((*vtbl).release)(factory);
    if flags == SIIGBF_ICONONLY {
        result.or_else(|primary| {
            save_file_icon_png(input_path, output_path)
                .map_err(|fallback| format!("{primary}; {fallback}"))
        })
    } else {
        result
    }
}

unsafe fn save_file_icon_png(input_path: &str, output_path: &Path) -> Result<(), String> {
    let mut info: SHFILEINFOW = std::mem::zeroed();
    let result = SHGetFileInfoW(
        to_wide(input_path).as_ptr(),
        0,
        &mut info,
        std::mem::size_of::<SHFILEINFOW>() as u32,
        SHGFI_ICON | SHGFI_LARGEICON,
    );
    if result == 0 || info.hIcon.is_null() {
        return Err("关联图标不可用".to_string());
    }
    let saved = save_icon_as_png(info.hIcon, output_path);
    DestroyIcon(info.hIcon);
    saved
}

unsafe fn save_icon_as_png(icon: HICON, output_path: &Path) -> Result<(), String> {
    let mut info: ICONINFO = std::mem::zeroed();
    if GetIconInfo(icon, &mut info) == 0 {
        return Err("读取关联图标像素失败".to_string());
    }
    let result = (|| {
        if info.hbmColor.is_null() {
            return save_gdiplus_png(
                |bitmap| GdipCreateBitmapFromHICON(icon, bitmap),
                output_path,
            );
        }
        let (width, height, mut pixels) = read_bitmap_pixels(info.hbmColor)?;
        if pixels.chunks_exact(4).all(|pixel| pixel[3] == 0) {
            let (mask_width, mask_height, mask) = read_bitmap_pixels(info.hbmMask)?;
            if mask_width != width || mask_height < height {
                return Err("图标掩码尺寸不匹配".to_string());
            }
            for (pixel, mask_pixel) in pixels.chunks_exact_mut(4).zip(mask.chunks_exact(4)) {
                if mask_pixel[0] != 0 {
                    pixel.fill(0);
                } else {
                    pixel[3] = 255;
                }
            }
        }
        // HICON 的 hbmColor 像素是直通 Alpha（PixelFormat32bppARGB），而非预乘 Alpha（PARGB）
        save_pixels_as_png(width, height, width * 4, &pixels, false, output_path)
    })();
    if !info.hbmColor.is_null() {
        DeleteObject(info.hbmColor);
    }
    if !info.hbmMask.is_null() {
        DeleteObject(info.hbmMask);
    }
    result
}

unsafe fn extract_and_save(
    factory: *mut IShellItemImageFactory,
    output_path: &Path,
    size: i32,
    flags: i32,
) -> Result<(), String> {
    let mut hbmp: HBITMAP = std::ptr::null_mut();
    let hr = ((*(*factory).lp_vtbl).get_image)(
        factory,
        SIZE { cx: size, cy: size },
        flags | SIIGBF_BIGGERSIZEOK,
        &mut hbmp,
    );
    if hr < 0 || hbmp.is_null() {
        if !hbmp.is_null() {
            DeleteObject(hbmp);
        }
        return Err(format!("无可用系统图像: 0x{hr:08x}"));
    }

    let result = save_hbitmap_as_png(hbmp, output_path);
    DeleteObject(hbmp);
    result
}

unsafe fn read_bitmap_pixels(hbmp: HBITMAP) -> Result<(i32, i32, Vec<u8>), String> {
    let mut info: BITMAP = std::mem::zeroed();
    if GetObjectW(
        hbmp,
        std::mem::size_of::<BITMAP>() as i32,
        &mut info as *mut _ as *mut _,
    ) == 0
    {
        return Err("读取系统图像尺寸失败".to_string());
    }
    let width = info.bmWidth;
    let height = info.bmHeight.checked_abs().ok_or("系统图像高度无效")?;
    if !(1..=4096).contains(&width) || !(1..=4096).contains(&height) {
        return Err("系统图像尺寸超出支持范围".to_string());
    }
    let stride = width * 4;
    let mut pixels = vec![0u8; (stride * height) as usize];
    let mut dib: BITMAPINFO = std::mem::zeroed();
    dib.bmiHeader = BITMAPINFOHEADER {
        biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
        biWidth: width,
        biHeight: -height,
        biPlanes: 1,
        biBitCount: 32,
        biCompression: BI_RGB,
        ..std::mem::zeroed()
    };
    let dc = CreateCompatibleDC(std::ptr::null_mut());
    if dc.is_null() {
        return Err("创建图像读取上下文失败".to_string());
    }
    let lines = GetDIBits(
        dc,
        hbmp,
        0,
        height as u32,
        pixels.as_mut_ptr() as *mut _,
        &mut dib,
        DIB_RGB_COLORS,
    );
    DeleteDC(dc);
    if lines != height {
        return Err("读取系统图像像素失败".to_string());
    }
    Ok((width, height, pixels))
}

unsafe fn save_hbitmap_as_png(hbmp: HBITMAP, output_path: &Path) -> Result<(), String> {
    let (width, height, mut pixels) = read_bitmap_pixels(hbmp)?;
    if pixels.chunks_exact(4).all(|pixel| pixel[3] == 0) {
        for pixel in pixels.chunks_exact_mut(4) {
            pixel[3] = 255;
        }
    }
    save_pixels_as_png(width, height, width * 4, &pixels, true, output_path)
}

unsafe fn save_pixels_as_png(
    width: i32,
    height: i32,
    stride: i32,
    pixels: &[u8],
    premultiplied: bool,
    output_path: &Path,
) -> Result<(), String> {
    let pixel_format = if premultiplied {
        (11 | (32 << 8) | PixelFormatAlpha | PixelFormatPAlpha | PixelFormatGDI) as i32
    } else {
        (10 | (32 << 8) | PixelFormatAlpha | PixelFormatGDI | PixelFormatCanonical) as i32
    };
    save_gdiplus_png(
        |bitmap| {
            GdipCreateBitmapFromScan0(width, height, stride, pixel_format, pixels.as_ptr(), bitmap)
        },
        output_path,
    )
}

unsafe fn save_gdiplus_png(
    create_bitmap: impl FnOnce(*mut *mut GpBitmap) -> i32,
    output_path: &Path,
) -> Result<(), String> {
    ensure_gdiplus()?;
    let mut bitmap: *mut GpBitmap = std::ptr::null_mut();
    let status = create_bitmap(&mut bitmap);
    if status != 0 || bitmap.is_null() {
        return Err(format!("创建 PNG 源图像失败: {status}"));
    }

    let out_wide = to_wide(&output_path.to_string_lossy());
    let status = GdipSaveImageToFile(
        bitmap as *mut GpImage,
        out_wide.as_ptr() as PCWSTR,
        &CLSID_PNG_ENCODER,
        std::ptr::null(),
    );
    GdipDisposeImage(bitmap as *mut GpImage);
    if status != 0 {
        return Err(format!("GdipSaveImageToFile 失败: {status}"));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parallel_icon_requests_publish_complete_png() {
        let dir = std::env::temp_dir().join(format!("tl-parallel-icons-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let input = dir.join("并发图标.txt");
        let output = dir.join("shared.png");
        std::fs::write(&input, b"native image fixture").unwrap();
        let barrier = std::sync::Barrier::new(4);
        std::thread::scope(|scope| {
            for _ in 0..4 {
                let input = &input;
                let output = &output;
                let barrier = &barrier;
                scope.spawn(move || {
                    barrier.wait();
                    save_shell_icon_png(&input.to_string_lossy(), output).unwrap();
                    let bytes = std::fs::read(output).unwrap();
                    assert!(bytes.len() > 100);
                    assert_eq!(&bytes[..8], b"\x89PNG\r\n\x1a\n");
                });
            }
        });
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn png_preserves_pixel_orientation_and_alpha() {
        use windows_sys::Win32::Graphics::Gdi::CreateDIBSection;
        use windows_sys::Win32::Graphics::GdiPlus::{GdipBitmapGetPixel, GdipCreateBitmapFromFile};
        let output = std::env::temp_dir().join(format!("tl-alpha-{}.png", std::process::id()));
        unsafe {
            let mut dib: BITMAPINFO = std::mem::zeroed();
            dib.bmiHeader = BITMAPINFOHEADER {
                biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
                biWidth: 2,
                biHeight: -2,
                biPlanes: 1,
                biBitCount: 32,
                biCompression: BI_RGB,
                ..std::mem::zeroed()
            };
            let mut bits = std::ptr::null_mut();
            let bitmap = CreateDIBSection(
                std::ptr::null_mut(),
                &dib,
                DIB_RGB_COLORS,
                &mut bits,
                std::ptr::null_mut(),
                0,
            );
            assert!(!bitmap.is_null());
            let pixels = [0u8, 0, 128, 128, 0, 0, 0, 0, 0, 255, 0, 255, 255, 0, 0, 255];
            std::ptr::copy_nonoverlapping(pixels.as_ptr(), bits as *mut u8, pixels.len());
            let saved = save_hbitmap_as_png(bitmap, &output);
            DeleteObject(bitmap);
            saved.unwrap();

            ensure_gdiplus().unwrap();
            let mut decoded = std::ptr::null_mut();
            assert_eq!(
                GdipCreateBitmapFromFile(to_wide(&output.to_string_lossy()).as_ptr(), &mut decoded),
                0
            );
            let mut actual = Vec::new();
            for (x, y) in [(0, 0), (1, 0), (0, 1), (1, 1)] {
                let mut pixel = 0;
                assert_eq!(GdipBitmapGetPixel(decoded, x, y, &mut pixel), 0);
                actual.push(pixel);
            }
            GdipDisposeImage(decoded as *mut GpImage);
            assert_eq!(actual, [0x80ff0000, 0, 0xff00ff00, 0xff0000ff]);
        }
        std::fs::remove_file(output).unwrap();
    }

    #[test]
    fn shell_icons_support_directories_and_missing_paths_fail() {
        let dir = std::env::temp_dir().join(format!("tl-shell-icon-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let output = dir.join("folder.png");
        save_shell_icon_png(&dir.to_string_lossy(), &output).unwrap();
        assert_eq!(&std::fs::read(&output).unwrap()[..8], b"\x89PNG\r\n\x1a\n");
        let missing = dir.join("missing.png");
        assert!(save_shell_icon_png(&dir.join("absent.exe").to_string_lossy(), &missing).is_err());
        assert!(!missing.exists());
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    #[ignore = "需要本机真实视频文件与 Windows Shell 环境"]
    fn extracts_thumbnail_from_real_video() {
        let manifest = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR"));
        let default_video = manifest.join("../视频素材/自定义扩展.mp4");
        let input = std::env::var("TL_THUMB_SMOKE")
            .map(std::path::PathBuf::from)
            .unwrap_or(default_video);
        if !input.exists() {
            eprintln!("跳过：测试视频不存在 {}", input.display());
            return;
        }

        let output = std::env::temp_dir().join("taglauncher-thumb-smoke.png");
        let _ = std::fs::remove_file(&output);

        super::save_shell_thumbnail_png(&input.to_string_lossy(), &output).expect("提取系统缩略图");

        let bytes = std::fs::read(&output).expect("读取缩略图 PNG");
        assert!(
            bytes.len() > 1000,
            "PNG 体积异常小（疑似空白）: {}",
            bytes.len()
        );
        assert_eq!(&bytes[..8], b"\x89PNG\r\n\x1a\n", "输出必须是合法 PNG");
        let _ = std::fs::remove_file(&output);
    }
}
