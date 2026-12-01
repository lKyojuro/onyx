//! Native Windows Shell media metadata extraction.
//!
//! Reads Windows Property System metadata (`System.Media.Duration`,
//! `System.Video.*`, `System.Audio.*`, `System.Music.*`) via `IShellItem2`
//! without loading third-party media decoders or hydrating cloud placeholders.

use crate::com::ComGuard;
use crate::thumbnails::is_cloud_placeholder;
use crate::to_wide_null;
use onyx_core::OnyxResult;
use std::ffi::c_void;
use std::os::windows::fs::MetadataExt;
use std::path::Path;
use windows::Win32::Foundation::PROPERTYKEY;
use windows::Win32::System::Com::CoTaskMemFree;
use windows::Win32::UI::Shell::{IShellItem2, SHCreateItemFromParsingName};
use windows::core::{GUID, PCWSTR, PWSTR};

/// 100-nanosecond ticks per second in `System.Media.Duration`.
const HUNDRED_NS_PER_SEC: u64 = 10_000_000;

/// `PKEY_Media_Duration` (`System.Media.Duration`): `{64440490-4C8B-11D1-8B70-080036B11A03}`, pid 3.
const PKEY_MEDIA_DURATION: PROPERTYKEY = PROPERTYKEY {
    fmtid: GUID::from_u128(0x6444_0490_4c8b_11d1_8b70_0800_36b1_1a03),
    pid: 3,
};

/// `PKEY_Audio_EncodingBitrate` (`System.Audio.EncodingBitrate`).
const PKEY_AUDIO_ENCODING_BITRATE: PROPERTYKEY = PROPERTYKEY {
    fmtid: GUID::from_u128(0x6444_0490_4c8b_11d1_8b70_0800_36b1_1a03),
    pid: 4,
};

/// `PKEY_Audio_SampleRate` (`System.Audio.SampleRate`).
const PKEY_AUDIO_SAMPLE_RATE: PROPERTYKEY = PROPERTYKEY {
    fmtid: GUID::from_u128(0x6444_0490_4c8b_11d1_8b70_0800_36b1_1a03),
    pid: 5,
};

/// `PKEY_Audio_ChannelCount` (`System.Audio.ChannelCount`).
const PKEY_AUDIO_CHANNEL_COUNT: PROPERTYKEY = PROPERTYKEY {
    fmtid: GUID::from_u128(0x6444_0490_4c8b_11d1_8b70_0800_36b1_1a03),
    pid: 7,
};

/// `PKEY_Video_FrameWidth` (`System.Video.FrameWidth`).
const PKEY_VIDEO_FRAME_WIDTH: PROPERTYKEY = PROPERTYKEY {
    fmtid: GUID::from_u128(0x6444_0491_4c8b_11d1_8b70_0800_36b1_1a03),
    pid: 3,
};

/// `PKEY_Video_FrameHeight` (`System.Video.FrameHeight`).
const PKEY_VIDEO_FRAME_HEIGHT: PROPERTYKEY = PROPERTYKEY {
    fmtid: GUID::from_u128(0x6444_0491_4c8b_11d1_8b70_0800_36b1_1a03),
    pid: 4,
};

/// `PKEY_Video_FrameRate` (`System.Video.FrameRate`, frames per 1000 seconds).
const PKEY_VIDEO_FRAME_RATE: PROPERTYKEY = PROPERTYKEY {
    fmtid: GUID::from_u128(0x6444_0491_4c8b_11d1_8b70_0800_36b1_1a03),
    pid: 6,
};

/// `PKEY_Video_EncodingBitrate` (`System.Video.EncodingBitrate`).
const PKEY_VIDEO_ENCODING_BITRATE: PROPERTYKEY = PROPERTYKEY {
    fmtid: GUID::from_u128(0x6444_0491_4c8b_11d1_8b70_0800_36b1_1a03),
    pid: 8,
};

/// `PKEY_Video_TotalBitrate` (`System.Video.TotalBitrate`).
const PKEY_VIDEO_TOTAL_BITRATE: PROPERTYKEY = PROPERTYKEY {
    fmtid: GUID::from_u128(0x6444_0491_4c8b_11d1_8b70_0800_36b1_1a03),
    pid: 43,
};

/// `PKEY_Title` (`System.Title`).
const PKEY_TITLE: PROPERTYKEY = PROPERTYKEY {
    fmtid: GUID::from_u128(0xf29f_85e0_4ff9_1068_ab91_0800_2b27_b3d9),
    pid: 2,
};

/// `PKEY_Music_Artist` (`System.Music.Artist`).
const PKEY_MUSIC_ARTIST: PROPERTYKEY = PROPERTYKEY {
    fmtid: GUID::from_u128(0x56a3_372e_ce9c_11d2_9f0e_0060_97c6_86f6),
    pid: 2,
};

/// `PKEY_Music_AlbumTitle` (`System.Music.AlbumTitle`).
const PKEY_MUSIC_ALBUM_TITLE: PROPERTYKEY = PROPERTYKEY {
    fmtid: GUID::from_u128(0x56a3_372e_ce9c_11d2_9f0e_0060_97c6_86f6),
    pid: 4,
};

/// `PKEY_Media_Year` (`System.Media.Year`).
const PKEY_MEDIA_YEAR: PROPERTYKEY = PROPERTYKEY {
    fmtid: GUID::from_u128(0x56a3_372e_ce9c_11d2_9f0e_0060_97c6_86f6),
    pid: 5,
};

/// `PKEY_Music_DisplayArtist` (`System.Music.DisplayArtist`).
const PKEY_MUSIC_DISPLAY_ARTIST: PROPERTYKEY = PROPERTYKEY {
    fmtid: GUID::from_u128(0xfd12_2953_fa93_4ef7_92c3_04c9_46b2_f3c8),
    pid: 100,
};

/// Structured media metadata extracted from the Windows Shell property store.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct MediaMetadata {
    pub duration_secs: Option<u64>,
    pub duration_formatted: Option<String>,
    pub width: Option<u32>,
    pub height: Option<u32>,
    pub frame_rate_x1000: Option<u32>,
    pub bitrate_bps: Option<u32>,
    pub sample_rate_hz: Option<u32>,
    pub channels: Option<u32>,
    pub title: Option<String>,
    pub artist: Option<String>,
    pub album: Option<String>,
    pub year: Option<u32>,
}

impl MediaMetadata {
    /// Returns `true` when every metadata field is empty.
    pub fn is_empty(&self) -> bool {
        self.duration_secs.is_none()
            && self.width.is_none()
            && self.height.is_none()
            && self.frame_rate_x1000.is_none()
            && self.bitrate_bps.is_none()
            && self.sample_rate_hz.is_none()
            && self.channels.is_none()
            && self.title.is_none()
            && self.artist.is_none()
            && self.album.is_none()
            && self.year.is_none()
    }

    /// Formats populated fields into `(label, value)` rows for the preview inspector.
    pub fn to_preview_rows(&self) -> Vec<(String, String)> {
        let mut rows = Vec::new();
        if let Some(title) = self.title.as_ref() {
            rows.push(("Title".to_string(), title.clone()));
        }
        if let Some(artist) = self.artist.as_ref() {
            rows.push(("Artist".to_string(), artist.clone()));
        }
        if let Some(album) = self.album.as_ref() {
            rows.push(("Album".to_string(), album.clone()));
        }
        if let Some(year) = self.year.filter(|&y| y > 0) {
            rows.push(("Year".to_string(), year.to_string()));
        }
        if let Some(duration) = self.duration_formatted.as_ref() {
            rows.push(("Duration".to_string(), duration.clone()));
        }
        if let (Some(w), Some(h)) = (self.width, self.height)
            && w > 0
            && h > 0
        {
            rows.push(("Resolution".to_string(), format!("{w} × {h}")));
        }
        if let Some(fps_x1000) = self.frame_rate_x1000.filter(|&f| f > 0) {
            rows.push(("Frame rate".to_string(), format_frame_rate(fps_x1000)));
        }
        if let Some(bps) = self.bitrate_bps.filter(|&b| b > 0) {
            rows.push(("Bitrate".to_string(), format_bitrate(bps)));
        }
        if let Some(hz) = self.sample_rate_hz.filter(|&s| s > 0) {
            rows.push(("Sample rate".to_string(), format!("{hz} Hz")));
        }
        if let Some(ch) = self.channels.filter(|&c| c > 0) {
            let label = match ch {
                1 => "Mono (1)".to_string(),
                2 => "Stereo (2)".to_string(),
                other => format!("{other} ch"),
            };
            rows.push(("Channels".to_string(), label));
        }
        rows
    }
}

/// Formats a duration in seconds into `M:SS` or `H:MM:SS`.
pub fn format_duration(total_secs: u64) -> String {
    let hours = total_secs / 3600;
    let mins = (total_secs % 3600) / 60;
    let secs = total_secs % 60;
    if hours > 0 {
        format!("{hours}:{mins:02}:{secs:02}")
    } else {
        format!("{mins}:{secs:02}")
    }
}

fn format_frame_rate(fps_x1000: u32) -> String {
    let whole = fps_x1000 / 1000;
    let frac = (fps_x1000 % 1000) / 10;
    if frac == 0 {
        format!("{whole} fps")
    } else {
        format!("{whole}.{frac:02} fps")
    }
}

fn format_bitrate(bps: u32) -> String {
    if bps >= 1_000_000 {
        let mbps = f64::from(bps) / 1_000_000.0;
        format!("{mbps:.1} Mbps")
    } else {
        let kbps = (bps + 500) / 1_000;
        format!("{kbps} kbps")
    }
}

/// Frees a Shell-allocated `PWSTR` on drop so error paths cannot leak COM heap memory.
struct CoTaskMemStrGuard(PWSTR);

impl Drop for CoTaskMemStrGuard {
    fn drop(&mut self) {
        if !self.0.0.is_null() {
            // SAFETY: `self.0` was returned by `IShellItem2::GetString` and allocated
            // with `CoTaskMemAlloc`.
            unsafe { CoTaskMemFree(Some(self.0.0.cast::<c_void>())) };
            self.0 = PWSTR::null();
        }
    }
}

impl CoTaskMemStrGuard {
    fn to_text(&self) -> Option<String> {
        if self.0.0.is_null() {
            return None;
        }
        // SAFETY: `self.0` points to a NUL-terminated UTF-16 string valid for the guard lifetime.
        let s = unsafe { self.0.to_string() }.ok()?;
        let trimmed = s.trim();
        if trimmed.is_empty() {
            None
        } else {
            Some(trimmed.to_string())
        }
    }
}

fn read_string_prop(item: &IShellItem2, key: &PROPERTYKEY) -> Option<String> {
    // SAFETY: `item` is a live `IShellItem2` and `key` is a valid `PROPERTYKEY`.
    let raw = unsafe { item.GetString(key) }.ok()?;
    CoTaskMemStrGuard(raw).to_text()
}

fn read_u32_prop(item: &IShellItem2, key: &PROPERTYKEY) -> Option<u32> {
    // SAFETY: `item` is a live `IShellItem2` and `key` is a valid `PROPERTYKEY`.
    unsafe { item.GetUInt32(key) }.ok().filter(|&v| v > 0)
}

fn read_u64_prop(item: &IShellItem2, key: &PROPERTYKEY) -> Option<u64> {
    // SAFETY: `item` is a live `IShellItem2` and `key` is a valid `PROPERTYKEY`.
    unsafe { item.GetUInt64(key) }.ok().filter(|&v| v > 0)
}

/// Extracts media metadata from a local video or audio file using Windows Shell properties.
///
/// Must run on a background/blocking thread (never on the UI thread). Cloud-only
/// placeholders are skipped without hydration so OneDrive/Dropbox files stay dehydrated.
pub fn extract_media_metadata(path: &Path) -> OnyxResult<Option<MediaMetadata>> {
    let meta = match std::fs::symlink_metadata(path) {
        Ok(m) => m,
        Err(_) => return Ok(None),
    };
    if meta.is_dir() || is_cloud_placeholder(meta.file_attributes()) {
        return Ok(None);
    }

    let _com = ComGuard::init_sta()?;
    let wide_path = to_wide_null(path.as_os_str());
    // SAFETY: COM STA is initialized on this thread and `wide_path` is NUL-terminated UTF-16.
    let item: IShellItem2 =
        match unsafe { SHCreateItemFromParsingName(PCWSTR(wide_path.as_ptr()), None) } {
            Ok(item) => item,
            Err(_) => return Ok(None),
        };

    let duration_secs = read_u64_prop(&item, &PKEY_MEDIA_DURATION)
        .map(|ticks| (ticks + HUNDRED_NS_PER_SEC / 2) / HUNDRED_NS_PER_SEC);
    let duration_formatted = duration_secs.map(format_duration);

    let width = read_u32_prop(&item, &PKEY_VIDEO_FRAME_WIDTH);
    let height = read_u32_prop(&item, &PKEY_VIDEO_FRAME_HEIGHT);
    let frame_rate_x1000 = read_u32_prop(&item, &PKEY_VIDEO_FRAME_RATE);
    let bitrate_bps = read_u32_prop(&item, &PKEY_VIDEO_ENCODING_BITRATE)
        .or_else(|| read_u32_prop(&item, &PKEY_AUDIO_ENCODING_BITRATE))
        .or_else(|| read_u32_prop(&item, &PKEY_VIDEO_TOTAL_BITRATE));
    let sample_rate_hz = read_u32_prop(&item, &PKEY_AUDIO_SAMPLE_RATE);
    let channels = read_u32_prop(&item, &PKEY_AUDIO_CHANNEL_COUNT);
    let title = read_string_prop(&item, &PKEY_TITLE);
    let artist = read_string_prop(&item, &PKEY_MUSIC_DISPLAY_ARTIST)
        .or_else(|| read_string_prop(&item, &PKEY_MUSIC_ARTIST));
    let album = read_string_prop(&item, &PKEY_MUSIC_ALBUM_TITLE);
    let year = read_u32_prop(&item, &PKEY_MEDIA_YEAR);

    let parsed = MediaMetadata {
        duration_secs,
        duration_formatted,
        width,
        height,
        frame_rate_x1000,
        bitrate_bps,
        sample_rate_hz,
        channels,
        title,
        artist,
        album,
        year,
    };

    if parsed.is_empty() {
        Ok(None)
    } else {
        Ok(Some(parsed))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn formats_short_and_long_durations() {
        assert_eq!(format_duration(0), "0:00");
        assert_eq!(format_duration(9), "0:09");
        assert_eq!(format_duration(185), "3:05");
        assert_eq!(format_duration(3661), "1:01:01");
    }

    #[test]
    fn formats_preview_rows_in_expected_order() {
        let meta = MediaMetadata {
            duration_secs: Some(225),
            duration_formatted: Some("3:45".to_string()),
            width: Some(1920),
            height: Some(1080),
            frame_rate_x1000: Some(29970),
            bitrate_bps: Some(320_000),
            sample_rate_hz: Some(48_000),
            channels: Some(2),
            title: Some("Track".to_string()),
            artist: Some("Artist".to_string()),
            album: Some("Album".to_string()),
            year: Some(2026),
        };
        let rows = meta.to_preview_rows();
        assert!(rows.contains(&("Duration".to_string(), "3:45".to_string())));
        assert!(rows.contains(&("Resolution".to_string(), "1920 × 1080".to_string())));
        assert!(rows.contains(&("Frame rate".to_string(), "29.97 fps".to_string())));
        assert!(rows.contains(&("Bitrate".to_string(), "320 kbps".to_string())));
        assert!(rows.contains(&("Sample rate".to_string(), "48000 Hz".to_string())));
        assert!(rows.contains(&("Channels".to_string(), "Stereo (2)".to_string())));
    }

    #[test]
    fn returns_none_for_missing_or_directory_paths() -> Result<(), Box<dyn std::error::Error>> {
        let dir = tempfile::tempdir()?;
        assert_eq!(extract_media_metadata(dir.path())?, None);
        let missing = dir.path().join("does-not-exist.mp4");
        assert_eq!(extract_media_metadata(&missing)?, None);
        Ok(())
    }
}
