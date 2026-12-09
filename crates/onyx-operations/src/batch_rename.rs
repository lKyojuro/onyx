//! Safe batch renaming engine with live conflict detection, extension preservation,
//! two-phase cycle-safe execution, and full undo support.

use crate::path_guard::{path_exists_any, validate_item_name};
use crate::types::OperationReport;
use crate::undo::UndoAction;
use chrono::{DateTime, Local};
use onyx_core::{OnyxError, OnyxResult};
use regex::RegexBuilder;
use std::collections::{HashMap, HashSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::time::SystemTime;

/// Case transformation applied during batch rename.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum CaseTransform {
    #[default]
    Keep,
    Lowercase,
    Uppercase,
    TitleCase,
}

/// Configurable rules for [`preview_batch_rename`].
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct BatchRenameRule {
    pub find: String,
    pub replace: String,
    pub case_sensitive: bool,
    pub use_regex: bool,
    pub prefix: String,
    pub suffix: String,
    pub numbering_start: Option<u32>,
    pub numbering_pad: usize,
    pub case_transform: CaseTransform,
    pub include_extension: bool,
}

/// Preview entry for a single item in a batch rename operation.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BatchRenamePreviewItem {
    pub source: PathBuf,
    pub old_name: String,
    pub new_name: String,
    pub changed: bool,
    pub error: Option<String>,
}

fn normalize_cmp_path(path: &Path) -> String {
    let raw = path.to_string_lossy();
    #[cfg(windows)]
    {
        raw.replace('/', "\\").to_ascii_lowercase()
    }
    #[cfg(not(windows))]
    {
        raw.to_string()
    }
}

fn replace_case_insensitive(haystack: &str, needle: &str, replacement: &str) -> String {
    if needle.is_empty() {
        return haystack.to_string();
    }
    if !haystack.is_ascii() || !needle.is_ascii() {
        // Non-ASCII fallback: case-insensitive match via Unicode lowercase char sequences.
        let needle_chars: Vec<char> = needle.chars().flat_map(char::to_lowercase).collect();
        if needle_chars.is_empty() {
            return haystack.to_string();
        }
        let hay_chars: Vec<char> = haystack.chars().collect();
        let mut out = String::with_capacity(haystack.len());
        let mut i = 0usize;
        while i < hay_chars.len() {
            let mut matched_hay_chars = 0usize;
            let mut needle_idx = 0usize;
            let mut is_match = true;
            for &hc in &hay_chars[i..] {
                for lc in hc.to_lowercase() {
                    if needle_idx >= needle_chars.len() || lc != needle_chars[needle_idx] {
                        is_match = false;
                        break;
                    }
                    needle_idx += 1;
                }
                matched_hay_chars += 1;
                if !is_match || needle_idx == needle_chars.len() {
                    break;
                }
            }
            if is_match && needle_idx == needle_chars.len() {
                out.push_str(replacement);
                i += matched_hay_chars;
            } else {
                out.push(hay_chars[i]);
                i += 1;
            }
        }
        return out;
    }

    let hay_lower = haystack.to_ascii_lowercase();
    let needle_lower = needle.to_ascii_lowercase();
    let mut out = String::with_capacity(haystack.len());
    let mut pos = 0usize;
    while let Some(rel) = hay_lower[pos..].find(&needle_lower) {
        let match_start = pos + rel;
        out.push_str(&haystack[pos..match_start]);
        out.push_str(replacement);
        pos = match_start + needle.len();
    }
    out.push_str(&haystack[pos..]);
    out
}

fn apply_case_transform(input: &str, transform: CaseTransform) -> String {
    match transform {
        CaseTransform::Keep => input.to_string(),
        CaseTransform::Lowercase => input.to_lowercase(),
        CaseTransform::Uppercase => input.to_uppercase(),
        CaseTransform::TitleCase => {
            let mut out = String::with_capacity(input.len());
            let mut new_word = true;
            for ch in input.chars() {
                if ch.is_alphanumeric() {
                    if new_word {
                        for up in ch.to_uppercase() {
                            out.push(up);
                        }
                        new_word = false;
                    } else {
                        for low in ch.to_lowercase() {
                            out.push(low);
                        }
                    }
                } else {
                    new_word = true;
                    out.push(ch);
                }
            }
            out
        }
    }
}

fn split_stem_and_ext(name: &str, is_dir: bool, include_extension: bool) -> (&str, Option<&str>) {
    if is_dir || include_extension {
        return (name, None);
    }
    match name.rsplit_once('.') {
        Some((stem, ext)) if !stem.is_empty() && !ext.is_empty() => (stem, Some(ext)),
        _ => (name, None),
    }
}

/// Values available when expanding `{token}` placeholders in a batch rename rule.
#[derive(Debug, Clone)]
pub struct RenameTokenContext<'a> {
    pub name: &'a str,
    pub ext: &'a str,
    pub parent: &'a str,
    pub date: &'a str,
    pub time: &'a str,
    pub mtime: &'a str,
    pub seq: u32,
    pub default_pad: usize,
    pub short_uuid: &'a str,
}

fn short_fnv1a_hex(source: &Path, idx: usize) -> String {
    let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
    for byte in source.to_string_lossy().as_bytes() {
        hash ^= u64::from(*byte);
        hash = hash.wrapping_mul(0x0100_0000_01b3);
    }
    for byte in idx.to_le_bytes() {
        hash ^= u64::from(byte);
        hash = hash.wrapping_mul(0x0100_0000_01b3);
    }
    format!("{:08x}", (hash >> 32) ^ (hash & 0xffff_ffff))
}

fn format_local_date(ts: SystemTime) -> String {
    let dt: DateTime<Local> = DateTime::from(ts);
    dt.format("%Y-%m-%d").to_string()
}

/// Expands `{name}`, `{ext}`, `{parent}`, `{date}`, `{time}`, `{mtime}`, `{seq}`, `{seq:N}`,
/// and `{uuid}` tokens inside `input`.
#[must_use]
pub fn expand_rename_tokens(input: &str, ctx: &RenameTokenContext<'_>) -> String {
    if !input.contains('{') {
        return input.to_string();
    }
    let mut out = String::with_capacity(input.len());
    let mut rest = input;
    while let Some(open) = rest.find('{') {
        out.push_str(&rest[..open]);
        let after_open = &rest[open + 1..];
        let Some(close) = after_open.find('}') else {
            out.push_str(&rest[open..]);
            rest = "";
            break;
        };
        let token = &after_open[..close];
        match token {
            "name" => out.push_str(ctx.name),
            "ext" => out.push_str(ctx.ext),
            "parent" => out.push_str(ctx.parent),
            "date" => out.push_str(ctx.date),
            "time" => out.push_str(ctx.time),
            "mtime" => out.push_str(ctx.mtime),
            "uuid" => out.push_str(ctx.short_uuid),
            "seq" => {
                let pad = ctx.default_pad.clamp(1, 8);
                let num = ctx.seq;
                out.push_str(&format!("{num:0pad$}"));
            }
            _ => {
                if let Some(width_str) = token.strip_prefix("seq:")
                    && let Ok(width) = width_str.parse::<usize>()
                {
                    let pad = width.clamp(1, 8);
                    let num = ctx.seq;
                    out.push_str(&format!("{num:0pad$}"));
                } else {
                    out.push('{');
                    out.push_str(token);
                    out.push('}');
                }
            }
        }
        rest = &after_open[close + 1..];
    }
    out.push_str(rest);
    out
}

/// Computes a live preview of renamed names for `sources` under `rule`, validating
/// filenames, intra-batch duplicate collisions, and existing-file collisions.
#[must_use]
pub fn preview_batch_rename(
    sources: &[PathBuf],
    rule: &BatchRenameRule,
) -> Vec<BatchRenamePreviewItem> {
    let source_set: HashSet<String> = sources.iter().map(|p| normalize_cmp_path(p)).collect();
    let pad = rule.numbering_pad.clamp(1, 8);
    let now = Local::now();
    let today = now.format("%Y-%m-%d").to_string();
    let now_time = now.format("%H-%M-%S").to_string();
    let explicit_seq_token = rule.replace.contains("{seq")
        || rule.prefix.contains("{seq")
        || rule.suffix.contains("{seq");

    let compiled_regex = if rule.use_regex && !rule.find.is_empty() {
        Some(
            RegexBuilder::new(&rule.find)
                .case_insensitive(!rule.case_sensitive)
                .build(),
        )
    } else {
        None
    };

    let mut items: Vec<BatchRenamePreviewItem> = sources
        .iter()
        .enumerate()
        .map(|(idx, src)| {
            let old_name = src
                .file_name()
                .map(|n| n.to_string_lossy().into_owned())
                .unwrap_or_default();
            if old_name.is_empty() {
                return BatchRenamePreviewItem {
                    source: src.clone(),
                    old_name,
                    new_name: String::new(),
                    changed: false,
                    error: Some("Invalid source filename".to_string()),
                };
            }

            if let Some(Err(err)) = &compiled_regex {
                return BatchRenamePreviewItem {
                    source: src.clone(),
                    old_name,
                    new_name: String::new(),
                    changed: false,
                    error: Some(format!("Invalid regex: {err}")),
                };
            }

            let meta = fs::symlink_metadata(src).ok();
            let is_dir = meta.as_ref().is_some_and(fs::Metadata::is_dir);
            let (base, ext) = split_stem_and_ext(&old_name, is_dir, rule.include_extension);
            let raw_ext = if is_dir {
                ""
            } else {
                src.extension().and_then(|e| e.to_str()).unwrap_or_default()
            };
            let parent_name = src
                .parent()
                .and_then(Path::file_name)
                .map(|n| n.to_string_lossy().into_owned())
                .unwrap_or_default();
            let mtime_str = meta
                .as_ref()
                .and_then(|m| m.modified().ok())
                .map_or_else(|| today.clone(), format_local_date);
            let short_uuid = short_fnv1a_hex(src, idx);
            let seq_num = rule
                .numbering_start
                .unwrap_or(1)
                .saturating_add(u32::try_from(idx).unwrap_or(0));

            let token_ctx = RenameTokenContext {
                name: base,
                ext: raw_ext,
                parent: &parent_name,
                date: &today,
                time: &now_time,
                mtime: &mtime_str,
                seq: seq_num,
                default_pad: pad,
                short_uuid: &short_uuid,
            };

            let expanded_replace = expand_rename_tokens(&rule.replace, &token_ctx);
            let expanded_prefix = expand_rename_tokens(&rule.prefix, &token_ctx);
            let expanded_suffix = expand_rename_tokens(&rule.suffix, &token_ctx);

            let replaced = if rule.find.is_empty() {
                base.to_string()
            } else if let Some(Ok(re)) = &compiled_regex {
                re.replace_all(base, expanded_replace.as_str()).into_owned()
            } else if rule.case_sensitive {
                base.replace(&rule.find, &expanded_replace)
            } else {
                replace_case_insensitive(base, &rule.find, &expanded_replace)
            };

            let transformed = apply_case_transform(&replaced, rule.case_transform);
            let mut stem_out = format!("{expanded_prefix}{transformed}{expanded_suffix}");
            if !explicit_seq_token && let Some(start) = rule.numbering_start {
                let num = start.saturating_add(u32::try_from(idx).unwrap_or(0));
                if !stem_out.is_empty() && !stem_out.ends_with(['_', '-', ' ']) {
                    stem_out.push('_');
                }
                stem_out.push_str(&format!("{num:0pad$}"));
            }

            let new_name = match ext {
                Some(ext) => format!("{stem_out}.{ext}"),
                None => stem_out,
            };
            let changed = new_name != old_name;
            let error = validate_item_name(&new_name).err().map(|e| e.to_string());

            BatchRenamePreviewItem {
                source: src.clone(),
                old_name,
                new_name,
                changed,
                error,
            }
        })
        .collect();

    // Detect target collisions within the batch and against non-batch items on disk.
    let mut target_counts: HashMap<String, usize> = HashMap::new();
    for item in &items {
        if item.error.is_some() {
            continue;
        }
        if let Some(parent) = item.source.parent() {
            let target = parent.join(&item.new_name);
            *target_counts
                .entry(normalize_cmp_path(&target))
                .or_insert(0) += 1;
        }
    }

    for item in &mut items {
        if item.error.is_some() {
            continue;
        }
        let Some(parent) = item.source.parent() else {
            item.error = Some("Missing parent directory".to_string());
            continue;
        };
        let target = parent.join(&item.new_name);
        let key = normalize_cmp_path(&target);
        if target_counts.get(&key).copied().unwrap_or(0) > 1 {
            item.error = Some("Duplicate target name in batch".to_string());
            continue;
        }
        if item.changed && !source_set.contains(&key) && path_exists_any(&target) {
            item.error = Some("A file or folder with this name already exists".to_string());
        }
    }

    items
}

fn rename_no_replace(src: &Path, dst: &Path) -> std::io::Result<()> {
    #[cfg(windows)]
    {
        onyx_windows::rename_without_replace(src, dst)
    }
    #[cfg(not(windows))]
    {
        if path_exists_any(dst) && normalize_cmp_path(src) != normalize_cmp_path(dst) {
            return Err(std::io::Error::new(
                std::io::ErrorKind::AlreadyExists,
                format!("Destination already exists: {}", dst.display()),
            ));
        }
        fs::rename(src, dst)
    }
}

/// Applies validated batch renames using two-phase temporary staging when any target
/// overlaps another source in the batch (supporting swaps like `a <-> b` cleanly),
/// and records [`UndoAction::ReverseMoves`] on `OperationReport`.
pub fn apply_batch_rename_blocking(pairs: &[(PathBuf, String)]) -> OnyxResult<OperationReport> {
    apply_batch_rename_blocking_with(pairs, rename_no_replace)
}

fn apply_batch_rename_blocking_with<F>(
    pairs: &[(PathBuf, String)],
    mut rename_fn: F,
) -> OnyxResult<OperationReport>
where
    F: FnMut(&Path, &Path) -> std::io::Result<()>,
{
    if pairs.is_empty() {
        return Ok(OperationReport::default());
    }

    let mut report = OperationReport::default();
    let mut pending: Vec<(PathBuf, PathBuf)> = Vec::new();
    let mut seen_targets: HashSet<String> = HashSet::new();

    for (src, new_name) in pairs {
        validate_item_name(new_name)?;
        if !path_exists_any(src) {
            return Err(OnyxError::NotFound { path: src.clone() });
        }
        let parent = src.parent().ok_or_else(|| OnyxError::InvalidPath {
            message: format!("Cannot determine parent directory of '{}'", src.display()),
        })?;
        let target = parent.join(new_name);
        if src
            .file_name()
            .is_some_and(|existing| existing.to_string_lossy() == *new_name)
        {
            report.skipped.push(src.clone());
            continue;
        }
        let key = normalize_cmp_path(&target);
        if !seen_targets.insert(key) {
            return Err(OnyxError::AlreadyExists { path: target });
        }
        pending.push((src.clone(), target));
    }

    if pending.is_empty() {
        return Ok(report);
    }

    let source_keys: HashSet<String> = pending
        .iter()
        .map(|(src, _)| normalize_cmp_path(src))
        .collect();
    let target_keys: HashSet<String> = pending
        .iter()
        .map(|(_, dst)| normalize_cmp_path(dst))
        .collect();
    let has_overlap = pending
        .iter()
        .any(|(_, dst)| source_keys.contains(&normalize_cmp_path(dst)));

    // Verify no non-batch destination already exists on disk.
    for (_, dst) in &pending {
        if !source_keys.contains(&normalize_cmp_path(dst)) && path_exists_any(dst) {
            return Err(OnyxError::AlreadyExists { path: dst.clone() });
        }
    }

    let pid = std::process::id();
    let mut reverse_moves: Vec<(PathBuf, PathBuf)> = Vec::with_capacity(pending.len());

    if !has_overlap {
        for (src, dst) in pending {
            match rename_fn(&src, &dst) {
                Ok(()) => {
                    reverse_moves.push((dst.clone(), src));
                    report.succeeded.push(dst);
                }
                Err(err) => {
                    report.failed.push((src, err.to_string()));
                }
            }
        }
    } else {
        // Two-phase staging: move sources into collision-free temp names first, then final targets.
        let mut staged: Vec<(PathBuf, PathBuf, PathBuf)> = Vec::with_capacity(pending.len());
        for (idx, (src, dst)) in pending.into_iter().enumerate() {
            let parent = src.parent().ok_or_else(|| OnyxError::InvalidPath {
                message: format!("Cannot determine parent directory of '{}'", src.display()),
            })?;
            let mut tmp_name = format!(".onyx_batch_tmp_{pid}_{idx}");
            let mut attempt = 0u32;
            while {
                let candidate = parent.join(&tmp_name);
                let key = normalize_cmp_path(&candidate);
                path_exists_any(&candidate)
                    || source_keys.contains(&key)
                    || target_keys.contains(&key)
            } {
                attempt += 1;
                tmp_name = format!(".onyx_batch_tmp_{pid}_{idx}_{attempt}");
            }
            let tmp_path = parent.join(tmp_name);
            if let Err(err) = rename_fn(&src, &tmp_path) {
                let mut rollback_errors = Vec::new();
                for (orig, tmp, _) in staged.into_iter().rev() {
                    if let Err(rb_err) = rename_fn(&tmp, &orig) {
                        rollback_errors.push(format!(
                            "'{}' -> '{}': {rb_err}",
                            tmp.display(),
                            orig.display()
                        ));
                    }
                }
                if rollback_errors.is_empty() {
                    return Err(OnyxError::Io(err));
                }
                return Err(OnyxError::OperationFailed {
                    message: format!(
                        "Batch rename staging failed ({err}); rollback errors: {}",
                        rollback_errors.join("; ")
                    ),
                });
            }
            staged.push((src, tmp_path, dst));
        }

        for (idx, (orig, tmp, dst)) in staged.iter().enumerate() {
            if let Err(err) = rename_fn(tmp, dst) {
                let mut rollback_errors = Vec::new();
                // Phase-2 rollback must first vacate committed targets back to their staging
                // paths before restoring every staged item to its original path so cycles never clobber.
                for (_, done_tmp, done_dst) in staged[..idx].iter().rev() {
                    if let Err(rb_err) = rename_fn(done_dst, done_tmp) {
                        rollback_errors.push(format!(
                            "'{}' -> '{}': {rb_err}",
                            done_dst.display(),
                            done_tmp.display()
                        ));
                    }
                }
                for (all_orig, all_tmp, _) in staged.iter().rev() {
                    if let Err(rb_err) = rename_fn(all_tmp, all_orig) {
                        rollback_errors.push(format!(
                            "'{}' -> '{}': {rb_err}",
                            all_tmp.display(),
                            all_orig.display()
                        ));
                    }
                }
                if rollback_errors.is_empty() {
                    return Err(OnyxError::Io(err));
                }
                return Err(OnyxError::OperationFailed {
                    message: format!(
                        "Batch rename failed ({err}); rollback errors: {}",
                        rollback_errors.join("; ")
                    ),
                });
            }
            reverse_moves.push((dst.clone(), orig.clone()));
            report.succeeded.push(dst.clone());
        }
    }

    if !reverse_moves.is_empty() {
        report.undo_action = Some(UndoAction::ReverseMoves(reverse_moves));
    }

    Ok(report)
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use super::*;
    use tempfile::TempDir;

    #[test]
    fn preview_supports_find_replace_case_numbering_and_preserves_extension() {
        let tmp = TempDir::new().unwrap();
        let a = tmp.path().join("IMG_Holiday_One.JPG");
        let b = tmp.path().join("IMG_Holiday_Two.JPG");
        fs::write(&a, b"a").unwrap();
        fs::write(&b, b"b").unwrap();

        let rule = BatchRenameRule {
            find: "img_".to_string(),
            replace: String::new(),
            case_sensitive: false,
            use_regex: false,
            prefix: "2026_".to_string(),
            suffix: String::new(),
            numbering_start: Some(1),
            numbering_pad: 2,
            case_transform: CaseTransform::Lowercase,
            include_extension: false,
        };

        let preview = preview_batch_rename(&[a, b], &rule);
        assert_eq!(preview.len(), 2);
        assert_eq!(preview[0].new_name, "2026_holiday_one_01.JPG");
        assert_eq!(preview[1].new_name, "2026_holiday_two_02.JPG");
        assert!(preview.iter().all(|p| p.error.is_none() && p.changed));
    }

    #[test]
    fn preview_detects_duplicate_and_existing_disk_collisions() {
        let tmp = TempDir::new().unwrap();
        let a = tmp.path().join("alpha.txt");
        let b = tmp.path().join("beta.txt");
        let existing = tmp.path().join("taken.txt");
        fs::write(&a, b"a").unwrap();
        fs::write(&b, b"b").unwrap();
        fs::write(&existing, b"taken").unwrap();

        // Duplicate within batch
        let dup_rule = BatchRenameRule {
            find: "alpha".to_string(),
            replace: "beta".to_string(),
            ..Default::default()
        };
        let dup_preview = preview_batch_rename(&[a.clone(), b], &dup_rule);
        assert!(dup_preview.iter().all(|p| p.error.is_some()));

        // Existing non-batch file on disk
        let taken_rule = BatchRenameRule {
            find: "alpha".to_string(),
            replace: "taken".to_string(),
            ..Default::default()
        };
        let taken_preview = preview_batch_rename(&[a], &taken_rule);
        assert!(taken_preview[0].error.is_some());
    }

    #[test]
    fn apply_batch_rename_handles_cyclic_swap_cleanly() {
        let tmp = TempDir::new().unwrap();
        let a = tmp.path().join("a.txt");
        let b = tmp.path().join("b.txt");
        fs::write(&a, b"content-A").unwrap();
        fs::write(&b, b"content-B").unwrap();

        let report = apply_batch_rename_blocking(&[
            (a.clone(), "b.txt".to_string()),
            (b.clone(), "a.txt".to_string()),
        ])
        .unwrap();

        assert_eq!(report.succeeded.len(), 2);
        assert!(report.failed.is_empty());
        assert_eq!(fs::read_to_string(&a).unwrap(), "content-B");
        assert_eq!(fs::read_to_string(&b).unwrap(), "content-A");
        assert!(matches!(
            report.undo_action,
            Some(UndoAction::ReverseMoves(_))
        ));
    }

    #[test]
    fn apply_batch_rename_executes_case_only_rename() {
        let tmp = TempDir::new().unwrap();
        let src = tmp.path().join("alpha.txt");
        fs::write(&src, b"hello").unwrap();

        let report = apply_batch_rename_blocking(&[(src, "ALPHA.txt".to_string())]).unwrap();
        assert_eq!(report.succeeded.len(), 1);
        assert!(report.skipped.is_empty());

        let names: Vec<String> = fs::read_dir(tmp.path())
            .unwrap()
            .filter_map(|e| e.ok())
            .map(|e| e.file_name().to_string_lossy().into_owned())
            .collect();
        assert_eq!(names, vec!["ALPHA.txt".to_string()]);
        assert!(matches!(
            report.undo_action,
            Some(UndoAction::ReverseMoves(_))
        ));
    }

    #[test]
    fn preview_supports_regex_captures_and_invalid_regex_error() {
        let tmp = TempDir::new().unwrap();
        let a = tmp.path().join("photo_2026_01.jpg");
        let b = tmp.path().join("photo_2026_02.jpg");
        fs::write(&a, b"a").unwrap();
        fs::write(&b, b"b").unwrap();

        let regex_rule = BatchRenameRule {
            find: r"^photo_(\d+)_(\d+)$".to_string(),
            replace: "shot_$2-$1".to_string(),
            use_regex: true,
            ..Default::default()
        };
        let preview = preview_batch_rename(&[a.clone(), b], &regex_rule);
        assert_eq!(preview[0].new_name, "shot_01-2026.jpg");
        assert_eq!(preview[1].new_name, "shot_02-2026.jpg");
        assert!(preview.iter().all(|p| p.error.is_none()));

        let invalid_rule = BatchRenameRule {
            find: "[unclosed".to_string(),
            use_regex: true,
            ..Default::default()
        };
        let invalid = preview_batch_rename(&[a], &invalid_rule);
        assert!(
            invalid[0]
                .error
                .as_deref()
                .is_some_and(|e| e.starts_with("Invalid regex:"))
        );
    }

    #[test]
    fn preview_expands_tokens_deterministically_without_double_seq() {
        let tmp = TempDir::new().unwrap();
        let sub = tmp.path().join("vacation");
        fs::create_dir_all(&sub).unwrap();
        let a = sub.join("clip.mp4");
        let b = sub.join("raw.mp4");
        fs::write(&a, b"a").unwrap();
        fs::write(&b, b"b").unwrap();

        let rule = BatchRenameRule {
            prefix: "{parent}_{seq:03}_".to_string(),
            suffix: "_{uuid}_{date}_{mtime}_{ext}".to_string(),
            numbering_start: Some(5),
            ..Default::default()
        };
        let p1 = preview_batch_rename(&[a.clone(), b.clone()], &rule);
        let p2 = preview_batch_rename(&[a, b], &rule);
        assert_eq!(p1, p2);
        assert!(p1[0].new_name.starts_with("vacation_005_clip_"));
        assert!(p1[1].new_name.starts_with("vacation_006_raw_"));
        assert!(p1[0].new_name.ends_with("_mp4.mp4"));
        assert!(!p1[0].new_name.contains("_005_mp4_5"));
    }

    #[test]
    fn replace_case_insensitive_handles_non_ascii_characters() {
        assert_eq!(
            replace_case_insensitive("Äpfel und Birnen", "äpfel", "Orangen"),
            "Orangen und Birnen"
        );
        assert_eq!(
            replace_case_insensitive("straße", "STRASSE", "weg"),
            "straße"
        );

        let tmp = TempDir::new().unwrap();
        let apple = tmp.path().join("Äpfel.txt");
        fs::write(&apple, b"fruit").unwrap();
        let rule = BatchRenameRule {
            find: "äpfel".to_string(),
            replace: "äpfel_neu".to_string(),
            case_sensitive: false,
            ..Default::default()
        };
        let preview = preview_batch_rename(&[apple], &rule);
        assert_eq!(preview.len(), 1);
        assert_eq!(preview[0].new_name, "äpfel_neu.txt");
        assert!(preview[0].error.is_none());
    }

    #[test]
    fn apply_batch_rename_phase2_rollback_preserves_cyclic_targets_without_clobbering() {
        // 2-cycle: a.txt <-> b.txt where the second Phase-2 rename fails.
        let tmp = TempDir::new().unwrap();
        let a = tmp.path().join("a.txt");
        let b = tmp.path().join("b.txt");
        fs::write(&a, b"content-A").unwrap();
        fs::write(&b, b"content-B").unwrap();

        let mut phase2_commits = 0usize;
        let err = apply_batch_rename_blocking_with(
            &[
                (a.clone(), "b.txt".to_string()),
                (b.clone(), "a.txt".to_string()),
            ],
            |src, dst| {
                let src_is_tmp = src
                    .file_name()
                    .is_some_and(|n| n.to_string_lossy().starts_with(".onyx_batch_tmp_"));
                let dst_is_tmp = dst
                    .file_name()
                    .is_some_and(|n| n.to_string_lossy().starts_with(".onyx_batch_tmp_"));
                if src_is_tmp && !dst_is_tmp && dst == a && phase2_commits == 0 {
                    phase2_commits += 1;
                    return Err(std::io::Error::new(
                        std::io::ErrorKind::PermissionDenied,
                        "simulated phase-2 failure",
                    ));
                }
                rename_no_replace(src, dst)
            },
        )
        .unwrap_err();
        assert!(matches!(err, OnyxError::Io(_)));
        assert_eq!(phase2_commits, 1);
        assert_eq!(fs::read_to_string(&a).unwrap(), "content-A");
        assert_eq!(fs::read_to_string(&b).unwrap(), "content-B");
        let leftover: Vec<_> = fs::read_dir(tmp.path())
            .unwrap()
            .filter_map(|e| e.ok())
            .filter(|e| {
                e.file_name()
                    .to_string_lossy()
                    .starts_with(".onyx_batch_tmp_")
            })
            .collect();
        assert!(leftover.is_empty());

        // 3-cycle: c1 -> c2 -> c3 -> c1 where the third Phase-2 rename fails.
        let c1 = tmp.path().join("c1.txt");
        let c2 = tmp.path().join("c2.txt");
        let c3 = tmp.path().join("c3.txt");
        fs::write(&c1, b"one").unwrap();
        fs::write(&c2, b"two").unwrap();
        fs::write(&c3, b"three").unwrap();

        let mut failed_3cycle = false;
        let err3 = apply_batch_rename_blocking_with(
            &[
                (c1.clone(), "c2.txt".to_string()),
                (c2.clone(), "c3.txt".to_string()),
                (c3.clone(), "c1.txt".to_string()),
            ],
            |src, dst| {
                let src_is_tmp = src
                    .file_name()
                    .is_some_and(|n| n.to_string_lossy().starts_with(".onyx_batch_tmp_"));
                let dst_is_tmp = dst
                    .file_name()
                    .is_some_and(|n| n.to_string_lossy().starts_with(".onyx_batch_tmp_"));
                if src_is_tmp && !dst_is_tmp && dst == c1 && !failed_3cycle {
                    failed_3cycle = true;
                    return Err(std::io::Error::new(
                        std::io::ErrorKind::PermissionDenied,
                        "simulated 3-cycle phase-2 failure",
                    ));
                }
                rename_no_replace(src, dst)
            },
        )
        .unwrap_err();
        assert!(matches!(err3, OnyxError::Io(_)));
        assert_eq!(fs::read_to_string(&c1).unwrap(), "one");
        assert_eq!(fs::read_to_string(&c2).unwrap(), "two");
        assert_eq!(fs::read_to_string(&c3).unwrap(), "three");

        // Rollback failure reports OnyxError::OperationFailed with rollback error details.
        let rb_err = apply_batch_rename_blocking_with(
            &[
                (a.clone(), "b.txt".to_string()),
                (b.clone(), "a.txt".to_string()),
            ],
            |src, dst| {
                let src_is_tmp = src
                    .file_name()
                    .is_some_and(|n| n.to_string_lossy().starts_with(".onyx_batch_tmp_"));
                let dst_is_tmp = dst
                    .file_name()
                    .is_some_and(|n| n.to_string_lossy().starts_with(".onyx_batch_tmp_"));
                if src_is_tmp && !dst_is_tmp && dst == a {
                    return Err(std::io::Error::new(
                        std::io::ErrorKind::PermissionDenied,
                        "phase-2 failure",
                    ));
                }
                if !src_is_tmp && dst_is_tmp && src == b {
                    return Err(std::io::Error::new(
                        std::io::ErrorKind::PermissionDenied,
                        "rollback failure",
                    ));
                }
                rename_no_replace(src, dst)
            },
        )
        .unwrap_err();
        assert!(matches!(
            rb_err,
            OnyxError::OperationFailed { ref message } if message.contains("rollback failure")
        ));
    }
}
