//! Native Windows shell file and folder icon extraction into top-down 32-bit RGBA pixel buffers.

use crate::com::ComGuard;
use crate::to_wide_null;
use onyx_core::{DriveKind, expand_env_vars, normalize_display_path};
use std::ffi::{OsStr, c_void};
use std::mem::size_of;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, PoisonError};
use windows::Win32::Foundation::{ERROR_NO_MORE_ITEMS, MAX_PATH};
use windows::Win32::Graphics::Gdi::{
    BI_RGB, BITMAP, BITMAPINFO, BITMAPINFOHEADER, DIB_RGB_COLORS, DeleteObject, GetDC, GetDIBits,
    GetObjectW, HBITMAP, HDC, HGDIOBJ, ReleaseDC,
};
use windows::Win32::Storage::FileSystem::{
    FILE_ATTRIBUTE_DIRECTORY, FILE_ATTRIBUTE_NORMAL, FILE_FLAGS_AND_ATTRIBUTES,
};
use windows::Win32::System::Registry::{
    HKEY, HKEY_CLASSES_ROOT, HKEY_CURRENT_USER, KEY_READ, RRF_RT_REG_SZ, RegCloseKey,
    RegEnumKeyExW, RegGetValueW, RegOpenKeyExW,
};
use windows::Win32::UI::Controls::{IImageList, ILD_TRANSPARENT};
use windows::Win32::UI::Shell::{
    ExtractIconExW, SHFILEINFOW, SHGFI_FLAGS, SHGFI_ICON, SHGFI_LARGEICON, SHGFI_SMALLICON,
    SHGFI_SYSICONINDEX, SHGFI_USEFILEATTRIBUTES, SHGSI_ICON, SHGSI_LARGEICON, SHGetFileInfoW,
    SHGetImageList, SHGetStockIconInfo, SHIL_EXTRALARGE, SHIL_JUMBO, SHSTOCKICONID,
    SHSTOCKICONINFO, SIID_DRIVECD, SIID_DRIVEFIXED, SIID_DRIVENET, SIID_DRIVERAM, SIID_DRIVEREMOVE,
    SIID_RECYCLER, SIID_RECYCLERFULL,
};
use windows::Win32::UI::WindowsAndMessaging::{DestroyIcon, GetIconInfo, HICON, ICONINFO};
use windows::core::{PCWSTR, PWSTR};

static SHELL_ICON_LOOKUP: Mutex<()> = Mutex::new(());

/// Decoded 32-bit straight-alpha RGBA icon bitmap.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RgbaIcon {
    pub width: u32,
    pub height: u32,
    pub pixels: Vec<u8>,
}

/// Requested Windows shell icon size.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum IconSize {
    /// Standard small shell icon (`SHGFI_SMALLICON`, 16x16 at 100% DPI).
    Small,
    /// Standard large shell icon (`SHGFI_LARGEICON`, 32x32 at 100% DPI, scaled on HiDPI).
    Large,
    /// High-resolution icon (`SHIL_JUMBO` 256x256 when populated, falling back to `SHIL_EXTRALARGE` 48x48 and 32x32).
    Jumbo,
}

impl IconSize {
    fn shgfi_flag(self) -> SHGFI_FLAGS {
        match self {
            Self::Small => SHGFI_SMALLICON,
            Self::Large | Self::Jumbo => SHGFI_LARGEICON,
        }
    }
}

struct IconGuard(HICON);

impl Drop for IconGuard {
    fn drop(&mut self) {
        if !self.0.is_invalid() {
            // SAFETY: `self.0` was created by `SHGetFileInfoW` (`SHGFI_ICON`) and is destroyed once.
            let _ = unsafe { DestroyIcon(self.0) };
        }
    }
}

pub(crate) struct BitmapGuard(pub(crate) HBITMAP);

impl Drop for BitmapGuard {
    fn drop(&mut self) {
        if !self.0.is_invalid() {
            // SAFETY: `self.0` is an owned GDI bitmap handle returned by `GetIconInfo` or `GetImage`.
            let _ = unsafe { DeleteObject(HGDIOBJ(self.0.0)) };
        }
    }
}

pub(crate) struct ScreenDcGuard(pub(crate) HDC);

impl Drop for ScreenDcGuard {
    fn drop(&mut self) {
        if !self.0.is_invalid() {
            // SAFETY: `self.0` was acquired via `GetDC(None)` and must be released via `ReleaseDC`.
            let _ = unsafe { ReleaseDC(None, self.0) };
        }
    }
}

pub(crate) fn read_bitmap_bgra(hdc: HDC, hbm: HBITMAP, width: u32, height: u32) -> Option<Vec<u8>> {
    let pixel_count = (width as usize).checked_mul(height as usize)?;
    let byte_len = pixel_count.checked_mul(4)?;
    let mut buf = vec![0u8; byte_len];

    let mut bmi = BITMAPINFO {
        bmiHeader: BITMAPINFOHEADER {
            biSize: size_of::<BITMAPINFOHEADER>() as u32,
            biWidth: i32::try_from(width).ok()?,
            // Negative height requests a top-down DIB layout.
            biHeight: -i32::try_from(height).ok()?,
            biPlanes: 1,
            biBitCount: 32,
            biCompression: BI_RGB.0,
            biSizeImage: 0,
            biXPelsPerMeter: 0,
            biYPelsPerMeter: 0,
            biClrUsed: 0,
            biClrImportant: 0,
        },
        bmiColors: [Default::default()],
    };

    // SAFETY: `hdc` and `hbm` are valid handles, `buf` is sized for `width * height * 4` bytes,
    // and `bmi` describes a 32-bit top-down uncompressed BGRA DIB.
    let lines = unsafe {
        GetDIBits(
            hdc,
            hbm,
            0,
            height,
            Some(buf.as_mut_ptr().cast::<c_void>()),
            &raw mut bmi,
            DIB_RGB_COLORS,
        )
    };

    if lines == 0 { None } else { Some(buf) }
}

fn shgetfileinfo_icon(
    wide_path: &[u16],
    attrs: FILE_FLAGS_AND_ATTRIBUTES,
    flags: SHGFI_FLAGS,
) -> Option<IconGuard> {
    let mut sfi = SHFILEINFOW::default();

    let status = {
        // Concurrent lookups can report success before they populate the icon handle.
        let _lookup = SHELL_ICON_LOOKUP
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        // SAFETY: `wide_path` is null-terminated UTF-16 and `sfi` is a valid `SHFILEINFOW` buffer.
        unsafe {
            SHGetFileInfoW(
                PCWSTR(wide_path.as_ptr()),
                attrs,
                Some(&raw mut sfi),
                size_of::<SHFILEINFOW>() as u32,
                flags,
            )
        }
    };

    if status == 0 || sfi.hIcon.is_invalid() {
        None
    } else {
        Some(IconGuard(sfi.hIcon))
    }
}

fn shgetfileinfo_sysicon_index(
    wide_path: &[u16],
    attrs: FILE_FLAGS_AND_ATTRIBUTES,
    use_file_attrs: bool,
) -> Option<i32> {
    let mut flags = SHGFI_SYSICONINDEX;
    if use_file_attrs {
        flags |= SHGFI_USEFILEATTRIBUTES;
    }
    let mut sfi = SHFILEINFOW::default();

    let status = {
        let _lookup = SHELL_ICON_LOOKUP
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        // SAFETY: `wide_path` is null-terminated UTF-16 and `sfi` is a valid `SHFILEINFOW` buffer.
        unsafe {
            SHGetFileInfoW(
                PCWSTR(wide_path.as_ptr()),
                attrs,
                Some(&raw mut sfi),
                size_of::<SHFILEINFOW>() as u32,
                flags,
            )
        }
    };

    if status == 0 { None } else { Some(sfi.iIcon) }
}

fn extract_imagelist_icon(icon_index: i32, shil_flag: u32) -> Option<RgbaIcon> {
    let list_id = i32::try_from(shil_flag).ok()?;
    // SAFETY: `SHGetImageList` queries the shell's COM image list on an STA-initialized thread.
    let image_list: IImageList = unsafe { SHGetImageList(list_id) }.ok()?;
    // SAFETY: `image_list` is a valid `IImageList` and `GetIcon` returns an owned `HICON` wrapped immediately in `IconGuard`.
    let hicon = unsafe { image_list.GetIcon(icon_index, ILD_TRANSPARENT.0) }.ok()?;
    if hicon.is_invalid() {
        return None;
    }
    decode_icon_rgba(&IconGuard(hicon))
}

fn has_top_left_only_padding(icon: &RgbaIcon) -> bool {
    if icon.width < 128 || icon.height < 128 {
        return false;
    }
    let half_w = icon.width / 2;
    let half_h = icon.height / 2;
    for y in 0..icon.height {
        for x in 0..icon.width {
            if x < half_w && y < half_h {
                continue;
            }
            let idx = ((y * icon.width + x) as usize) * 4;
            if icon.pixels.get(idx + 3).copied().unwrap_or(0) != 0 {
                return false;
            }
        }
    }
    true
}

fn extract_jumbo_icon_from_index(icon_index: i32) -> Option<RgbaIcon> {
    if let Some(jumbo) = extract_imagelist_icon(icon_index, SHIL_JUMBO)
        && !has_top_left_only_padding(&jumbo)
    {
        return Some(jumbo);
    }
    extract_imagelist_icon(icon_index, SHIL_EXTRALARGE)
}

fn decode_icon_rgba(icon_guard: &IconGuard) -> Option<RgbaIcon> {
    let mut icon_info = ICONINFO::default();
    // SAFETY: `icon_guard.0` is a valid `HICON`. Returned bitmaps are wrapped immediately in RAII guards.
    unsafe { GetIconInfo(icon_guard.0, &raw mut icon_info) }.ok()?;
    let color_guard = BitmapGuard(icon_info.hbmColor);
    let mask_guard = BitmapGuard(icon_info.hbmMask);

    let has_color = !color_guard.0.is_invalid();
    let target_bm = if has_color {
        color_guard.0
    } else if !mask_guard.0.is_invalid() {
        mask_guard.0
    } else {
        return None;
    };

    let mut bm = BITMAP::default();
    // SAFETY: `target_bm` is a valid `HBITMAP` and `bm` is a stack-allocated `BITMAP` struct.
    let got_obj = unsafe {
        GetObjectW(
            HGDIOBJ(target_bm.0),
            size_of::<BITMAP>() as i32,
            Some((&raw mut bm).cast::<c_void>()),
        )
    };
    if got_obj == 0 || bm.bmWidth <= 0 || bm.bmHeight <= 0 {
        return None;
    }

    let width = u32::try_from(bm.bmWidth).ok()?;
    let raw_height = u32::try_from(bm.bmHeight).ok()?;
    let height = if has_color {
        raw_height
    } else {
        // Monochrome icons pack AND + XOR masks stacked vertically in hbmMask.
        (raw_height / 2).max(1)
    };

    // SAFETY: `GetDC(None)` acquires the screen DC, immediately wrapped in `ScreenDcGuard`.
    let screen_dc = ScreenDcGuard(unsafe { GetDC(None) });
    if screen_dc.0.is_invalid() {
        return None;
    }

    let mut pixels = read_bitmap_bgra(screen_dc.0, target_bm, width, height)?;

    // Convert BGRA -> RGBA and check whether any pixel has non-zero alpha.
    let mut has_alpha = false;
    for chunk in pixels.chunks_exact_mut(4) {
        chunk.swap(0, 2);
        if chunk[3] != 0 {
            has_alpha = true;
        }
    }

    // Legacy icons without an embedded alpha channel rely on the monochrome AND mask.
    if !has_alpha {
        if !mask_guard.0.is_invalid()
            && let Some(mask_bgra) = read_bitmap_bgra(screen_dc.0, mask_guard.0, width, height)
        {
            for (dst, mask) in pixels.chunks_exact_mut(4).zip(mask_bgra.chunks_exact(4)) {
                // In an icon AND mask, white (non-zero) means transparent and black (0) means opaque.
                dst[3] = if mask[0] == 0 && mask[1] == 0 && mask[2] == 0 {
                    0xFF
                } else {
                    0x00
                };
            }
        } else {
            for chunk in pixels.chunks_exact_mut(4) {
                chunk[3] = 0xFF;
            }
        }
    }

    Some(RgbaIcon {
        width,
        height,
        pixels,
    })
}

/// Extracts the large (32x32 at 100% DPI) Windows shell icon for `path` using
/// `SHGFI_USEFILEATTRIBUTES` (so `path` does not need to exist on disk) and converts
/// it into a top-down 32-bit RGBA image.
#[must_use]
pub fn extract_file_icon_rgba(path: &Path, is_dir: bool) -> Option<RgbaIcon> {
    extract_file_icon_rgba_sized(path, is_dir, IconSize::Large)
}

/// Extracts a Windows shell icon at the requested [`IconSize`] for `path` using
/// `SHGFI_USEFILEATTRIBUTES` (extension/type-based lookup without touching disk).
#[must_use]
pub fn extract_file_icon_rgba_sized(path: &Path, is_dir: bool, size: IconSize) -> Option<RgbaIcon> {
    let _com = ComGuard::init_sta().ok();

    let wide = to_wide_null(path.as_os_str());
    let attrs = if is_dir {
        FILE_ATTRIBUTE_DIRECTORY
    } else {
        FILE_ATTRIBUTE_NORMAL
    };
    if matches!(size, IconSize::Jumbo)
        && let Some(icon_idx) = shgetfileinfo_sysicon_index(&wide, attrs, true)
        && let Some(icon) = extract_jumbo_icon_from_index(icon_idx)
    {
        return Some(icon);
    }
    let flags = SHGFI_ICON | size.shgfi_flag() | SHGFI_USEFILEATTRIBUTES;
    let icon_guard = shgetfileinfo_icon(&wide, attrs, flags)?;
    decode_icon_rgba(&icon_guard)
}

/// Resolves the Windows stock icon for the Recycle Bin, empty or full.
///
/// This is the artwork Explorer itself draws, so the sidebar does not have to
/// fake a trash glyph. Call from a blocking worker like the other shell lookups.
#[must_use]
pub fn recycle_bin_icon_rgba(full: bool) -> Option<RgbaIcon> {
    let _com = ComGuard::init_sta().ok();

    let mut info = SHSTOCKICONINFO {
        cbSize: u32::try_from(size_of::<SHSTOCKICONINFO>()).ok()?,
        ..Default::default()
    };
    let id = if full {
        SIID_RECYCLERFULL
    } else {
        SIID_RECYCLER
    };
    // SAFETY: `info` is a `SHSTOCKICONINFO` with `cbSize` set as the API requires, and the
    // returned `HICON` is owned, so it is wrapped in `IconGuard` before anything can leak it.
    let status = unsafe { SHGetStockIconInfo(id, SHGSI_ICON | SHGSI_LARGEICON, &raw mut info) };
    if status.is_err() || info.hIcon.is_invalid() {
        return None;
    }
    decode_icon_rgba(&IconGuard(info.hIcon))
}

/// Resolves the large (32x32 at 100% DPI) Shell icon for an existing item, including known
/// folders and drive roots, without falling back to `SHGFI_USEFILEATTRIBUTES`.
/// Call from a blocking worker because the Shell may access the filesystem or network.
#[must_use]
pub fn extract_existing_icon_rgba(path: &Path) -> Option<RgbaIcon> {
    if path.as_os_str().is_empty() {
        return None;
    }
    let _com = ComGuard::init_sta().ok();
    let wide = to_wide_null(path.as_os_str());
    let icon_guard = shgetfileinfo_icon(
        &wide,
        FILE_FLAGS_AND_ATTRIBUTES(0),
        SHGFI_ICON | IconSize::Large.shgfi_flag(),
    )?;
    decode_icon_rgba(&icon_guard)
}

/// Extracts the large (32x32 at 100% DPI) native Windows shell icon for a real filesystem
/// `path` (such as drives `C:\`, Known Folders like Downloads/Desktop/Documents/Pictures,
/// UserProfile, custom folders, or files).
///
/// Queries `SHGetFileInfoW` directly against the path on disk so Windows returns authentic
/// per-folder and per-drive icons, and falls back safely to `SHGFI_USEFILEATTRIBUTES` if
/// the path does not exist or cannot be queried directly.
#[must_use]
pub fn extract_path_icon_rgba(path: &Path, is_dir: bool) -> Option<RgbaIcon> {
    extract_path_icon_rgba_sized(path, is_dir, IconSize::Large)
}

/// Extracts a native Windows shell icon at the requested [`IconSize`] for a real filesystem
/// `path`, with safe fallback to `SHGFI_USEFILEATTRIBUTES` if the path does not exist.
#[must_use]
pub fn extract_path_icon_rgba_sized(path: &Path, is_dir: bool, size: IconSize) -> Option<RgbaIcon> {
    let _com = ComGuard::init_sta().ok();

    let wide = to_wide_null(path.as_os_str());
    let attrs = if is_dir {
        FILE_ATTRIBUTE_DIRECTORY
    } else {
        FILE_ATTRIBUTE_NORMAL
    };
    if matches!(size, IconSize::Jumbo) {
        let jumbo = if !path.as_os_str().is_empty() {
            shgetfileinfo_sysicon_index(&wide, FILE_FLAGS_AND_ATTRIBUTES(0), false)
                .and_then(extract_jumbo_icon_from_index)
        } else {
            None
        }
        .or_else(|| {
            shgetfileinfo_sysicon_index(&wide, attrs, true).and_then(extract_jumbo_icon_from_index)
        });
        if jumbo.is_some() {
            return jumbo;
        }
    }

    let direct_flags = SHGFI_ICON | size.shgfi_flag();
    let icon_guard = if !path.as_os_str().is_empty() {
        shgetfileinfo_icon(&wide, FILE_FLAGS_AND_ATTRIBUTES(0), direct_flags)
    } else {
        None
    }
    .or_else(|| shgetfileinfo_icon(&wide, attrs, direct_flags | SHGFI_USEFILEATTRIBUTES))?;

    decode_icon_rgba(&icon_guard)
}

struct IconRegGuard(HKEY);

impl Drop for IconRegGuard {
    fn drop(&mut self) {
        if !self.0.is_invalid() {
            // SAFETY: `self.0` is an open registry key handle owned by this guard.
            let _ = unsafe { RegCloseKey(self.0) };
        }
    }
}

fn read_reg_sz(root: HKEY, subkey: &str, value_name: Option<&str>) -> Option<String> {
    let subkey_w = to_wide_null(OsStr::new(subkey));
    let value_w = value_name.map(|v| to_wide_null(OsStr::new(v)));
    let value_ptr = value_w
        .as_ref()
        .map_or(PCWSTR::null(), |buf| PCWSTR(buf.as_ptr()));
    let mut byte_len: u32 = 0;

    // SAFETY: `subkey_w` and `value_ptr` are valid null-terminated UTF-16 strings (or null for default).
    let status = unsafe {
        RegGetValueW(
            root,
            PCWSTR(subkey_w.as_ptr()),
            value_ptr,
            RRF_RT_REG_SZ,
            None,
            None,
            Some(&raw mut byte_len),
        )
    };
    if status.is_err() || byte_len < 2 {
        return None;
    }

    let word_len = (byte_len as usize).div_ceil(2);
    let mut buf = vec![0u16; word_len];
    // SAFETY: `buf` is sized for at least `byte_len` bytes from `RegGetValueW`.
    let status = unsafe {
        RegGetValueW(
            root,
            PCWSTR(subkey_w.as_ptr()),
            value_ptr,
            RRF_RT_REG_SZ,
            None,
            Some(buf.as_mut_ptr().cast::<c_void>()),
            Some(&raw mut byte_len),
        )
    };
    if status.is_err() {
        return None;
    }
    let decoded = crate::wide_slice_to_string(&buf);
    (!decoded.trim().is_empty()).then_some(decoded)
}

fn enum_hkcu_icon_subkeys(subkey: &str) -> Vec<String> {
    let subkey_w = to_wide_null(OsStr::new(subkey));
    let mut handle = HKEY::default();
    // SAFETY: `subkey_w` is null-terminated UTF-16 and `handle` receives the opened key.
    let status = unsafe {
        RegOpenKeyExW(
            HKEY_CURRENT_USER,
            PCWSTR(subkey_w.as_ptr()),
            None,
            KEY_READ,
            &raw mut handle,
        )
    };
    if status.is_err() {
        return Vec::new();
    }
    let guard = IconRegGuard(handle);
    let mut names = Vec::new();
    let mut index = 0u32;
    loop {
        let mut name_buf = vec![0u16; (MAX_PATH + 1) as usize];
        let mut name_len = name_buf.len() as u32;
        // SAFETY: `guard.0` is an open registry key and `name_buf` is a writable UTF-16 buffer.
        let status = unsafe {
            RegEnumKeyExW(
                guard.0,
                index,
                Some(PWSTR(name_buf.as_mut_ptr())),
                &raw mut name_len,
                None,
                None,
                None,
                None,
            )
        };
        if status == ERROR_NO_MORE_ITEMS || status.is_err() {
            break;
        }
        let len = (name_len as usize).min(name_buf.len());
        names.push(String::from_utf16_lossy(&name_buf[..len]));
        index = index.saturating_add(1);
    }
    names
}

fn stock_icon_rgba(id: SHSTOCKICONID) -> Option<RgbaIcon> {
    let _com = ComGuard::init_sta().ok();
    let mut info = SHSTOCKICONINFO {
        cbSize: u32::try_from(size_of::<SHSTOCKICONINFO>()).ok()?,
        ..Default::default()
    };
    // SAFETY: `info.cbSize` matches `SHSTOCKICONINFO`; returned `HICON` is wrapped in `IconGuard`.
    let status = unsafe { SHGetStockIconInfo(id, SHGSI_ICON | SHGSI_LARGEICON, &raw mut info) };
    if status.is_err() || info.hIcon.is_invalid() {
        return None;
    }
    decode_icon_rgba(&IconGuard(info.hIcon))
}

/// Parses a Windows `DefaultIcon` string such as `"C:\App\app.exe",-134`,
/// `C:\WINDOWS\system32\wsl.exe,-1`, or `%SystemRoot%\foo.ico` into `(path, index)`.
#[must_use]
pub fn parse_icon_location(location: &str) -> Option<(PathBuf, i32)> {
    let trimmed = location.trim();
    if trimmed.is_empty() {
        return None;
    }

    let (raw_path, index) = if let Some((left, right)) = trimmed.rsplit_once(',') {
        let right_trimmed = right.trim().trim_matches('"');
        if let Ok(parsed) = right_trimmed.parse::<i32>() {
            (left.trim(), parsed)
        } else {
            (trimmed, 0)
        }
    } else {
        (trimmed, 0)
    };

    let unquoted = raw_path.trim().trim_matches('"').trim();
    if unquoted.is_empty() {
        return None;
    }
    let expanded = expand_env_vars(unquoted);
    Some((PathBuf::from(expanded), index))
}

/// Extracts an icon bitmap from a Windows icon location string (`"path.exe,-101"` or `.ico`).
#[must_use]
pub fn extract_icon_from_location_rgba(location: &str, size: IconSize) -> Option<RgbaIcon> {
    let (path, index) = parse_icon_location(location)?;
    if !path.exists() {
        return None;
    }
    let _com = ComGuard::init_sta().ok();
    let path_w = to_wide_null(path.as_os_str());
    let mut large = HICON::default();
    let mut small = HICON::default();

    // SAFETY: `path_w` is null-terminated UTF-16; both output `HICON`s are immediately wrapped in `IconGuard`.
    let extracted = unsafe {
        ExtractIconExW(
            PCWSTR(path_w.as_ptr()),
            index,
            Some(&raw mut large),
            Some(&raw mut small),
            1,
        )
    };
    let large_guard = (!large.is_invalid()).then_some(IconGuard(large));
    let small_guard = (!small.is_invalid()).then_some(IconGuard(small));

    if extracted > 0 {
        let preferred = match size {
            IconSize::Large | IconSize::Jumbo => large_guard.as_ref().or(small_guard.as_ref()),
            IconSize::Small => small_guard.as_ref().or(large_guard.as_ref()),
        };
        if let Some(guard) = preferred
            && let Some(decoded) = decode_icon_rgba(guard)
        {
            return Some(decoded);
        }
    }

    if path
        .extension()
        .and_then(|e| e.to_str())
        .is_some_and(|ext| ext.eq_ignore_ascii_case("ico"))
    {
        return extract_existing_icon_rgba(&path);
    }

    None
}

fn normalize_cmp_path(path: &Path) -> String {
    normalize_display_path(path)
        .trim_end_matches(['\\', '/'])
        .replace('/', "\\")
        .to_ascii_lowercase()
}

fn resolve_cloud_namespace_icon(root: &Path) -> Option<RgbaIcon> {
    let target_norm = normalize_cmp_path(root);
    for clsid in enum_hkcu_icon_subkeys(
        r"Software\Microsoft\Windows\CurrentVersion\Explorer\Desktop\NameSpace",
    ) {
        let bag_key = format!(r"Software\Classes\CLSID\{clsid}\Instance\InitPropertyBag");
        let Some(raw_folder) = read_reg_sz(HKEY_CURRENT_USER, &bag_key, Some("TargetFolderPath"))
        else {
            continue;
        };
        let expanded = expand_env_vars(raw_folder.trim());
        if normalize_cmp_path(Path::new(&expanded)) != target_norm {
            continue;
        }
        let hkcu_icon = read_reg_sz(
            HKEY_CURRENT_USER,
            &format!(r"Software\Classes\CLSID\{clsid}\DefaultIcon"),
            None,
        );
        let hkcr_icon = read_reg_sz(
            HKEY_CLASSES_ROOT,
            &format!(r"CLSID\{clsid}\DefaultIcon"),
            None,
        );
        if let Some(icon_loc) = hkcu_icon.or(hkcr_icon)
            && let Some(icon) = extract_icon_from_location_rgba(&icon_loc, IconSize::Large)
        {
            return Some(icon);
        }
    }

    let lower_root = target_norm;
    if lower_root.contains("onedrive")
        && let Some(icon_loc) = read_reg_sz(
            HKEY_CLASSES_ROOT,
            r"CLSID\{018D5C66-4533-4307-9B53-224DE2ED1FE6}\DefaultIcon",
            None,
        )
        && let Some(icon) = extract_icon_from_location_rgba(&icon_loc, IconSize::Large)
    {
        return Some(icon);
    }

    extract_path_icon_rgba(root, true)
}

fn resolve_wsl_drive_icon() -> Option<RgbaIcon> {
    if let Some(icon_loc) = read_reg_sz(
        HKEY_CLASSES_ROOT,
        r"CLSID\{B2B4A4D1-2754-4140-A2EB-9A76D9D7CDC6}\DefaultIcon",
        None,
    ) && let Some(icon) = extract_icon_from_location_rgba(&icon_loc, IconSize::Large)
    {
        return Some(icon);
    }

    for fallback_loc in [
        r"C:\Windows\System32\wsl.exe,-1",
        r"C:\Program Files\WSL\wsl.exe,0",
        r"C:\Windows\System32\wsl.exe,0",
    ] {
        if let Some(icon) = extract_icon_from_location_rgba(fallback_loc, IconSize::Large) {
            return Some(icon);
        }
    }

    stock_icon_rgba(SIID_DRIVENET)
}

/// Extracts the authentic Windows icon for a sidebar drive entry (`Fixed`, `Removable`,
/// `Network`, `Cloud`, `Wsl`, `CdRom`, `RamDisk`), resolving Cloud Namespace CLSIDs and
/// WSL Tux artwork instead of generic folder fallbacks.
#[must_use]
pub fn extract_drive_icon_rgba(root: &Path, kind: DriveKind) -> Option<RgbaIcon> {
    match kind {
        DriveKind::Wsl => resolve_wsl_drive_icon(),
        DriveKind::Cloud => resolve_cloud_namespace_icon(root),
        DriveKind::Network => {
            extract_existing_icon_rgba(root).or_else(|| stock_icon_rgba(SIID_DRIVENET))
        }
        DriveKind::Removable => {
            extract_path_icon_rgba(root, true).or_else(|| stock_icon_rgba(SIID_DRIVEREMOVE))
        }
        DriveKind::CdRom => {
            extract_path_icon_rgba(root, true).or_else(|| stock_icon_rgba(SIID_DRIVECD))
        }
        DriveKind::RamDisk => {
            extract_path_icon_rgba(root, true).or_else(|| stock_icon_rgba(SIID_DRIVERAM))
        }
        DriveKind::Fixed | DriveKind::Unknown => {
            extract_path_icon_rgba(root, true).or_else(|| stock_icon_rgba(SIID_DRIVEFIXED))
        }
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use super::*;
    use std::sync::{Mutex, MutexGuard};

    /// The Shell's image lists are process-wide, so concurrent icon requests on
    /// different test threads make each other fail intermittently. The icon tests
    /// that go through `SHGetFileInfo` / `SHGetStockIconInfo` take turns instead.
    static SHELL_ICON_LOCK: Mutex<()> = Mutex::new(());

    fn shell_icon_guard() -> MutexGuard<'static, ()> {
        SHELL_ICON_LOCK
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    fn assert_valid_rgba_icon(icon: &RgbaIcon, min_dim: u32) {
        assert!(
            icon.width >= min_dim && icon.height >= min_dim,
            "expected icon at least {min_dim}x{min_dim}, got {}x{}",
            icon.width,
            icon.height
        );
        assert_eq!(icon.width, icon.height);
        assert_eq!(icon.pixels.len(), (icon.width * icon.height * 4) as usize);
        assert!(
            icon.pixels.chunks_exact(4).any(|px| px[3] > 0),
            "icon should contain at least one visible (non-transparent) pixel"
        );
    }

    #[test]
    fn resolves_shell_icon_for_existing_folder() {
        let _shell = shell_icon_guard();
        let folder = tempfile::TempDir::new().unwrap();
        let icon = extract_existing_icon_rgba(folder.path())
            .expect("Windows should resolve the existing folder icon");
        assert_valid_rgba_icon(&icon, 32);
    }

    #[test]
    fn extract_large_icons_for_file_and_directory() {
        let _shell = shell_icon_guard();
        let file_icon = extract_file_icon_rgba(Path::new("example.txt"), false)
            .expect("Windows should provide a large icon for .txt");
        assert_valid_rgba_icon(&file_icon, 32);

        let dir_icon = extract_file_icon_rgba(Path::new("folder"), true)
            .expect("Windows should provide a large icon for directories");
        assert_valid_rgba_icon(&dir_icon, 32);

        let small_icon =
            extract_file_icon_rgba_sized(Path::new("example.txt"), false, IconSize::Small)
                .expect("Windows should provide a small icon for .txt");
        assert_valid_rgba_icon(&small_icon, 16);
        assert!(file_icon.width >= small_icon.width);
    }

    #[test]
    fn stock_recycle_bin_icons_decode_in_both_states() {
        let _shell = shell_icon_guard();
        let empty = recycle_bin_icon_rgba(false)
            .expect("Windows should provide the stock empty Recycle Bin icon");
        assert_valid_rgba_icon(&empty, 32);

        let full = recycle_bin_icon_rgba(true)
            .expect("Windows should provide the stock full Recycle Bin icon");
        assert_valid_rgba_icon(&full, 32);
        assert_eq!(empty.width, full.width);
    }

    #[test]
    fn extract_path_icons_for_real_drive_folder_and_missing_fallback() {
        let _shell = shell_icon_guard();
        let drive_icon = extract_path_icon_rgba(Path::new("C:\\"), true)
            .expect("Windows should provide a large shell icon for C:\\");
        assert_valid_rgba_icon(&drive_icon, 32);

        let temp_dir = std::env::temp_dir();
        let folder_icon = extract_path_icon_rgba(&temp_dir, true)
            .expect("Windows should provide a large shell icon for an existing directory");
        assert_valid_rgba_icon(&folder_icon, 32);

        let missing_fallback = extract_path_icon_rgba(
            Path::new("C:\\__onyx_nonexistent_path_for_icon_test__\\sample.rs"),
            false,
        )
        .expect("Missing path should fall back to SHGFI_USEFILEATTRIBUTES");
        assert_valid_rgba_icon(&missing_fallback, 32);
    }

    #[test]
    fn parse_icon_location_handles_resource_ids_quotes_and_ico_paths() {
        assert_eq!(
            parse_icon_location(r"C:\WINDOWS\system32\wsl.exe,-1"),
            Some((PathBuf::from(r"C:\WINDOWS\system32\wsl.exe"), -1))
        );
        assert_eq!(
            parse_icon_location("\"C:\\Program Files\\WindowsApps\\Apple\\iCloudDrive.exe\",-134"),
            Some((
                PathBuf::from(r"C:\Program Files\WindowsApps\Apple\iCloudDrive.exe"),
                -134
            ))
        );
        assert_eq!(
            parse_icon_location(r"C:\Icons\custom.ico"),
            Some((PathBuf::from(r"C:\Icons\custom.ico"), 0))
        );
        assert_eq!(parse_icon_location("   "), None);
    }

    #[test]
    fn extract_drive_icon_resolves_fixed_and_wsl_icons() {
        let _shell = shell_icon_guard();
        let fixed = extract_drive_icon_rgba(Path::new(r"C:\"), DriveKind::Fixed)
            .expect("Windows should resolve fixed drive icon");
        assert_valid_rgba_icon(&fixed, 32);

        let wsl = extract_drive_icon_rgba(Path::new(r"\\wsl.localhost\Ubuntu"), DriveKind::Wsl)
            .expect("Windows should resolve WSL Tux or network fallback icon");
        assert_valid_rgba_icon(&wsl, 16);
    }

    #[test]
    fn has_top_left_only_padding_detects_legacy_jumbo_canvas() {
        let mut padded = vec![0u8; 256 * 256 * 4];
        for y in 0..48 {
            for x in 0..48 {
                let idx = (y * 256 + x) * 4;
                padded[idx + 3] = 0xFF;
            }
        }
        assert!(has_top_left_only_padding(&RgbaIcon {
            width: 256,
            height: 256,
            pixels: padded.clone(),
        }));

        // An icon spanning into the bottom-right quadrant is a genuine 256x256 asset.
        let corner_idx = (200 * 256 + 200) * 4;
        padded[corner_idx + 3] = 0xFF;
        assert!(!has_top_left_only_padding(&RgbaIcon {
            width: 256,
            height: 256,
            pixels: padded,
        }));
    }

    #[test]
    fn extract_jumbo_icon_returns_at_least_48px_bitmap() {
        let _shell = shell_icon_guard();
        let jumbo = extract_file_icon_rgba_sized(Path::new("notes.txt"), false, IconSize::Jumbo)
            .expect("Windows should provide an ExtraLarge/Jumbo icon for .txt");
        assert_valid_rgba_icon(&jumbo, 48);
    }
}
