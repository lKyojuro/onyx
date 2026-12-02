use crate::memory::RgbaImageData;
use flate2::Compression;
use flate2::read::DeflateDecoder;
use flate2::write::DeflateEncoder;
use onyx_core::{OnyxError, OnyxResult};
use std::collections::HashMap;
use std::fs::{self, OpenOptions};
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use tracing::{debug, warn};

const MAGIC: &[u8; 8] = b"ONYXICN1";
const HEADER_LEN: usize = 16; // 8-byte magic + 8-byte FNV-1a checksum of decoded body
const MAX_SIDEBAR_ICON_ENTRIES: usize = 256;
const MAX_ICON_DIMENSION: u32 = 512;
const MAX_DECOMPRESSED_BYTES: usize = 16 * 1024 * 1024;
static TEMP_SEQUENCE: AtomicU64 = AtomicU64::new(0);

/// Compact persistent disk cache for fixed Sidebar Shell icon bitmaps
/// (drives, Known Folders, Cloud, WSL, Favorites, Recycle Bin).
///
/// Stored as a single deflate-compressed binary file with an FNV-1a integrity
/// check and atomic write-to-temp-and-rename persistence so cold starts can
/// hydrate sidebar artwork in under a millisecond without hitting `SHGetFileInfoW`/COM.
#[derive(Debug, Clone)]
pub struct SidebarIconStore {
    path: PathBuf,
    entries: HashMap<String, RgbaImageData>,
}

impl SidebarIconStore {
    /// Loads cached sidebar icons from `path`, returning an empty store bound to `path`
    /// if the file does not exist or fails integrity validation.
    #[must_use]
    pub fn load(path: impl Into<PathBuf>) -> Self {
        let path = path.into();
        let entries = match fs::read(&path) {
            Ok(bytes) => match decode_archive(&bytes) {
                Ok(map) => map,
                Err(err) => {
                    warn!(path = %path.display(), error = %err, "Sidebar icon cache corrupt; ignoring");
                    HashMap::new()
                }
            },
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => HashMap::new(),
            Err(err) => {
                debug!(path = %path.display(), error = %err, "Could not read sidebar icon cache");
                HashMap::new()
            }
        };

        Self { path, entries }
    }

    /// Creates an empty store bound to `path` without reading from disk.
    #[must_use]
    pub fn empty(path: impl Into<PathBuf>) -> Self {
        Self {
            path: path.into(),
            entries: HashMap::new(),
        }
    }

    /// Filesystem path backing this store.
    #[must_use]
    pub fn path(&self) -> &Path {
        &self.path
    }

    /// Returns a cached RGBA icon bitmap for `key`, if present.
    #[must_use]
    pub fn get(&self, key: &str) -> Option<&RgbaImageData> {
        self.entries.get(key)
    }

    /// Inserts or updates a cached icon bitmap.
    ///
    /// Returns `true` if the stored bitmap was added or changed. Rejects empty or
    /// oversized bitmaps and caps total entries at 256.
    pub fn put(&mut self, key: String, image: RgbaImageData) -> bool {
        if !is_valid_image(&image) || key.is_empty() || key.len() > usize::from(u16::MAX) {
            return false;
        }
        if let Some(existing) = self.entries.get(&key)
            && *existing == image
        {
            return false;
        }
        if !self.entries.contains_key(&key)
            && self.entries.len() >= MAX_SIDEBAR_ICON_ENTRIES
            && let Some(evict_key) = self.entries.keys().next().cloned()
        {
            self.entries.remove(&evict_key);
        }
        self.entries.insert(key, image);
        true
    }

    /// Iterates over all cached `(key, image)` entries.
    pub fn iter(&self) -> impl Iterator<Item = (&str, &RgbaImageData)> {
        self.entries.iter().map(|(k, v)| (k.as_str(), v))
    }

    /// Number of cached sidebar icons.
    #[must_use]
    pub fn len(&self) -> usize {
        self.entries.len()
    }

    /// Returns `true` when no icons are cached.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    /// Atomically persists all cached sidebar icons to `self.path()`.
    pub fn save(&self) -> OnyxResult<()> {
        let encoded = encode_archive(&self.entries)?;
        atomic_write(&self.path, &encoded)
    }
}

fn is_valid_image(image: &RgbaImageData) -> bool {
    if image.width == 0
        || image.height == 0
        || image.width > MAX_ICON_DIMENSION
        || image.height > MAX_ICON_DIMENSION
    {
        return false;
    }
    let Some(expected) = (image.width as usize)
        .checked_mul(image.height as usize)
        .and_then(|px| px.checked_mul(4))
    else {
        return false;
    };
    image.pixels.len() == expected
}

fn fnv1a_64(bytes: &[u8]) -> u64 {
    const OFFSET_BASIS: u64 = 0xcbf2_9ce4_8422_2325;
    const PRIME: u64 = 0x0100_0000_01b3;
    let mut hash = OFFSET_BASIS;
    for &byte in bytes {
        hash ^= u64::from(byte);
        hash = hash.wrapping_mul(PRIME);
    }
    hash
}

fn encode_archive(entries: &HashMap<String, RgbaImageData>) -> OnyxResult<Vec<u8>> {
    let mut keys: Vec<&String> = entries.keys().collect();
    keys.sort();
    keys.truncate(MAX_SIDEBAR_ICON_ENTRIES);

    let mut body = Vec::with_capacity(keys.len() * 4128 + 4);
    let count = u32::try_from(keys.len()).map_err(|_| OnyxError::Config {
        message: "too many sidebar icons to encode".to_string(),
    })?;
    body.extend_from_slice(&count.to_le_bytes());

    for key in keys {
        let Some(img) = entries.get(key) else {
            continue;
        };
        let key_bytes = key.as_bytes();
        let key_len = u16::try_from(key_bytes.len()).map_err(|_| OnyxError::Config {
            message: "sidebar icon key exceeds 64 KiB".to_string(),
        })?;
        body.extend_from_slice(&key_len.to_le_bytes());
        body.extend_from_slice(key_bytes);
        body.extend_from_slice(&img.width.to_le_bytes());
        body.extend_from_slice(&img.height.to_le_bytes());
        let px_len = u32::try_from(img.pixels.len()).map_err(|_| OnyxError::Config {
            message: "sidebar icon pixel buffer too large".to_string(),
        })?;
        body.extend_from_slice(&px_len.to_le_bytes());
        body.extend_from_slice(&img.pixels);
    }

    let checksum = fnv1a_64(&body);
    let mut out = Vec::with_capacity(HEADER_LEN + body.len() / 2);
    out.extend_from_slice(MAGIC);
    out.extend_from_slice(&checksum.to_le_bytes());

    let mut encoder = DeflateEncoder::new(out, Compression::fast());
    encoder.write_all(&body)?;
    encoder.finish().map_err(OnyxError::Io)
}

fn decode_archive(bytes: &[u8]) -> Result<HashMap<String, RgbaImageData>, String> {
    if bytes.len() < HEADER_LEN {
        return Err("header truncated".to_string());
    }
    if &bytes[..8] != MAGIC {
        return Err("invalid magic header".to_string());
    }
    let expected_checksum = u64::from_le_bytes(
        bytes[8..16]
            .try_into()
            .map_err(|_| "invalid checksum slice".to_string())?,
    );

    let decoder = DeflateDecoder::new(&bytes[HEADER_LEN..]);
    let mut body = Vec::new();
    decoder
        .take((MAX_DECOMPRESSED_BYTES + 1) as u64)
        .read_to_end(&mut body)
        .map_err(|err| format!("deflate decode failed: {err}"))?;
    if body.len() > MAX_DECOMPRESSED_BYTES {
        return Err("decompressed payload exceeds safety cap".to_string());
    }
    if fnv1a_64(&body) != expected_checksum {
        return Err("checksum mismatch".to_string());
    }

    let mut cursor = 0usize;
    let count = read_u32(&body, &mut cursor)? as usize;
    if count > MAX_SIDEBAR_ICON_ENTRIES {
        return Err(format!("entry count {count} exceeds limit"));
    }

    let mut map = HashMap::with_capacity(count);
    for _ in 0..count {
        let key_len = usize::from(read_u16(&body, &mut cursor)?);
        let key_slice = read_slice(&body, &mut cursor, key_len)?;
        let key = std::str::from_utf8(key_slice)
            .map_err(|err| format!("invalid UTF-8 key: {err}"))?
            .to_string();
        let width = read_u32(&body, &mut cursor)?;
        let height = read_u32(&body, &mut cursor)?;
        let px_len = read_u32(&body, &mut cursor)? as usize;
        let pixels = read_slice(&body, &mut cursor, px_len)?.to_vec();
        let image = RgbaImageData::new(width, height, pixels);
        if !is_valid_image(&image) {
            return Err(format!("invalid icon dimensions for key {key:?}"));
        }
        map.insert(key, image);
    }

    if cursor != body.len() {
        return Err("trailing bytes in archive body".to_string());
    }
    Ok(map)
}

fn read_u16(buf: &[u8], cursor: &mut usize) -> Result<u16, String> {
    let slice = read_slice(buf, cursor, 2)?;
    Ok(u16::from_le_bytes([slice[0], slice[1]]))
}

fn read_u32(buf: &[u8], cursor: &mut usize) -> Result<u32, String> {
    let slice = read_slice(buf, cursor, 4)?;
    Ok(u32::from_le_bytes([slice[0], slice[1], slice[2], slice[3]]))
}

fn read_slice<'a>(buf: &'a [u8], cursor: &mut usize, len: usize) -> Result<&'a [u8], String> {
    let end = cursor
        .checked_add(len)
        .filter(|&end| end <= buf.len())
        .ok_or_else(|| "unexpected end of archive".to_string())?;
    let slice = &buf[*cursor..end];
    *cursor = end;
    Ok(slice)
}

fn atomic_write(target: &Path, data: &[u8]) -> OnyxResult<()> {
    if let Some(parent) = target.parent()
        && !parent.as_os_str().is_empty()
    {
        fs::create_dir_all(parent)?;
    }

    let pid = std::process::id();
    let (tmp_path, mut file) = loop {
        let sequence = TEMP_SEQUENCE.fetch_add(1, Ordering::Relaxed);
        let mut os = target.as_os_str().to_os_string();
        os.push(format!(".tmp.{pid}.{sequence}"));
        let path = PathBuf::from(os);
        match OpenOptions::new().write(true).create_new(true).open(&path) {
            Ok(file) => break (path, file),
            Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => continue,
            Err(error) => return Err(error.into()),
        }
    };

    let write_res = file.write_all(data).and_then(|()| file.sync_all());
    drop(file);

    if let Err(err) = write_res {
        let _ = fs::remove_file(&tmp_path);
        return Err(OnyxError::Io(err));
    }

    if let Err(err) = fs::rename(&tmp_path, target) {
        let _ = fs::remove_file(&tmp_path);
        return Err(OnyxError::Io(err));
    }

    Ok(())
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use super::*;
    use tempfile::TempDir;

    fn sample_icon(seed: u8, side: u32) -> RgbaImageData {
        let len = (side * side * 4) as usize;
        let pixels = (0..len)
            .map(|idx| seed.wrapping_add((idx % 251) as u8))
            .collect();
        RgbaImageData::new(side, side, pixels)
    }

    #[test]
    fn sidebar_icon_store_roundtrips_cleanly_and_leaves_no_temps() {
        let tmp = TempDir::new().unwrap();
        let cache_path = tmp.path().join("cache").join("sidebar_icons.bin");

        let mut store = SidebarIconStore::load(&cache_path);
        assert!(store.is_empty());

        let c_drive = sample_icon(10, 32);
        let wsl = sample_icon(70, 32);
        let onedrive = sample_icon(140, 32);

        assert!(store.put("path:C:\\".to_string(), c_drive.clone()));
        assert!(!store.put("path:C:\\".to_string(), c_drive.clone()));
        assert!(store.put(r"path:\\wsl.localhost\Ubuntu".to_string(), wsl.clone()));
        assert!(store.put(r"path:C:\Users\Test\OneDrive".to_string(), onedrive.clone()));
        store.save().unwrap();

        let reloaded = SidebarIconStore::load(&cache_path);
        assert_eq!(reloaded.len(), 3);
        assert_eq!(reloaded.get("path:C:\\"), Some(&c_drive));
        assert_eq!(reloaded.get(r"path:\\wsl.localhost\Ubuntu"), Some(&wsl));
        assert_eq!(
            reloaded.get(r"path:C:\Users\Test\OneDrive"),
            Some(&onedrive)
        );

        let leftover_tmp = fs::read_dir(cache_path.parent().unwrap())
            .unwrap()
            .filter_map(Result::ok)
            .any(|e| e.file_name().to_string_lossy().contains(".tmp."));
        assert!(!leftover_tmp);
    }

    #[test]
    fn corrupt_or_truncated_sidebar_icon_cache_recovers_as_empty() {
        let tmp = TempDir::new().unwrap();
        let cache_path = tmp.path().join("sidebar_icons.bin");

        fs::write(&cache_path, b"not a valid icon cache").unwrap();
        assert!(SidebarIconStore::load(&cache_path).is_empty());

        // Write a valid file, then corrupt one payload byte -> checksum mismatch must reject cleanly.
        let mut store = SidebarIconStore::empty(&cache_path);
        assert!(store.put("path:C:\\".to_string(), sample_icon(33, 32)));
        store.save().unwrap();
        let mut bytes = fs::read(&cache_path).unwrap();
        let last = bytes.len() - 1;
        bytes[last] ^= 0xFF;
        fs::write(&cache_path, &bytes).unwrap();
        assert!(SidebarIconStore::load(&cache_path).is_empty());
    }

    #[test]
    fn rejects_invalid_images_and_respects_entry_cap() {
        let tmp = TempDir::new().unwrap();
        let mut store = SidebarIconStore::empty(tmp.path().join("icons.bin"));

        assert!(!store.put("empty-key".to_string(), RgbaImageData::new(0, 32, vec![])));
        assert!(!store.put("".to_string(), sample_icon(1, 32)));
        assert!(!store.put(
            "bad-len".to_string(),
            RgbaImageData::new(32, 32, vec![1, 2, 3])
        ));

        for idx in 0..(MAX_SIDEBAR_ICON_ENTRIES + 10) {
            assert!(store.put(format!("key:{idx}"), sample_icon(idx as u8, 16)));
        }
        assert_eq!(store.len(), MAX_SIDEBAR_ICON_ENTRIES);
    }
}
