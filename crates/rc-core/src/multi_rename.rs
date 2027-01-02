//! Original batch multi-rename engine (`Ctrl+M`) with live preview, conflict detection,
//! cycle/swap-safe two-phase renaming, rollback on failure, and undo support.

use std::collections::{HashMap, HashSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use rc_vfs::{normalize_long_path, split_name_ext};
use regex::Regex;
use uuid::Uuid;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum RenameCaseMode {
    #[default]
    Keep,
    Lower,
    Upper,
    Title,
    Sentence,
}

impl RenameCaseMode {
    pub const ALL: [Self; 5] = [
        Self::Keep,
        Self::Lower,
        Self::Upper,
        Self::Title,
        Self::Sentence,
    ];
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MultiRenameOptions {
    pub name_template: String,
    pub ext_template: String,
    pub find: String,
    pub replace: String,
    pub use_regex: bool,
    pub case_sensitive: bool,
    pub replace_all: bool,
    pub case_mode: RenameCaseMode,
    pub counter_start: i64,
    pub counter_step: i64,
    pub counter_digits: usize,
}

impl Default for MultiRenameOptions {
    fn default() -> Self {
        Self {
            name_template: "[N]".to_string(),
            ext_template: "[E]".to_string(),
            find: String::new(),
            replace: String::new(),
            use_regex: false,
            case_sensitive: false,
            replace_all: true,
            case_mode: RenameCaseMode::Keep,
            counter_start: 1,
            counter_step: 1,
            counter_digits: 3,
        }
    }
}

#[derive(Debug, Clone)]
pub struct RenameInputItem {
    pub path: PathBuf,
    pub name: String,
    pub is_dir: bool,
    pub modified: Option<SystemTime>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RenameStatus {
    Unchanged,
    Ok,
    ConflictEmpty,
    ConflictDotName,
    ConflictInvalidChars,
    ConflictReservedName,
    ConflictDuplicate,
    ConflictExistsOnDisk,
}

impl RenameStatus {
    pub fn is_conflict(self) -> bool {
        !matches!(self, Self::Unchanged | Self::Ok)
    }
}

#[derive(Debug, Clone)]
pub struct RenamePreviewItem {
    pub source_path: PathBuf,
    pub old_name: String,
    pub new_name: String,
    pub is_dir: bool,
    pub status: RenameStatus,
}

#[derive(Debug, Clone)]
pub struct RenamePreviewPlan {
    pub items: Vec<RenamePreviewItem>,
    pub regex_error: Option<String>,
}

impl RenamePreviewPlan {
    pub fn has_conflicts(&self) -> bool {
        self.regex_error.is_some() || self.items.iter().any(|i| i.status.is_conflict())
    }

    pub fn changed_count(&self) -> usize {
        self.items
            .iter()
            .filter(|i| i.status == RenameStatus::Ok)
            .count()
    }

    pub fn conflict_count(&self) -> usize {
        self.items.iter().filter(|i| i.status.is_conflict()).count()
    }
}

#[derive(Debug, Clone)]
pub struct RenameUndoPair {
    pub from: PathBuf,
    pub to: PathBuf,
}

#[derive(Debug, Clone)]
pub struct RenameUndoBatch {
    pub pairs: Vec<RenameUndoPair>,
}

#[derive(Debug, Clone)]
pub struct RenameExecutionReport {
    pub renamed_count: usize,
    pub undo_batch: Option<RenameUndoBatch>,
    pub error: Option<String>,
}

fn format_utc_datetime(ts: SystemTime) -> (String, String) {
    // Civil calendar conversion (Howard Hinnant's algorithm) avoids adding a chrono dependency.
    let secs = ts
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0);
    let days = secs.div_euclid(86_400);
    let sod = secs.rem_euclid(86_400);
    let hour = sod / 3_600;
    let min = (sod % 3_600) / 60;
    let sec = sod % 60;

    let z = days + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = (z - era * 146_097) as u64;
    let yoe = (doe - doe / 1_460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe as i64 + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = y + i64::from(m <= 2);

    (
        format!("{year:04}{m:02}{d:02}"),
        format!("{hour:02}{min:02}{sec:02}"),
    )
}

fn slice_chars_1based(s: &str, spec: &str) -> String {
    let chars: Vec<char> = s.chars().collect();
    let len = chars.len();
    if spec.is_empty() || len == 0 {
        return s.to_string();
    }
    if let Some((start_s, end_s)) = spec.split_once('-') {
        if start_s.is_empty() {
            // `[N-count]` -> last `count` chars
            let count = end_s.parse::<usize>().unwrap_or(len);
            let start = len.saturating_sub(count);
            chars[start..].iter().collect()
        } else if end_s.is_empty() {
            // `[Nstart-]` -> from 1-based `start` to end
            let start = start_s.parse::<usize>().unwrap_or(1).saturating_sub(1);
            if start >= len {
                String::new()
            } else {
                chars[start..].iter().collect()
            }
        } else {
            // `[Nstart-end]` -> 1-based inclusive range
            let start = start_s.parse::<usize>().unwrap_or(1).saturating_sub(1);
            let end = end_s.parse::<usize>().unwrap_or(len).min(len);
            if start >= end {
                String::new()
            } else {
                chars[start..end].iter().collect()
            }
        }
    } else if let Ok(pos) = spec.parse::<usize>() {
        let idx = pos.saturating_sub(1);
        chars.get(idx).map(|c| c.to_string()).unwrap_or_default()
    } else {
        s.to_string()
    }
}

fn format_counter(index: usize, opts: &MultiRenameOptions, inline_spec: &str) -> String {
    let (start, step, digits) = if inline_spec.is_empty() {
        (opts.counter_start, opts.counter_step, opts.counter_digits)
    } else {
        let parts: Vec<&str> = inline_spec.split(':').collect();
        let st = parts
            .first()
            .and_then(|s| s.parse::<i64>().ok())
            .unwrap_or(opts.counter_start);
        let sp = parts
            .get(1)
            .and_then(|s| s.parse::<i64>().ok())
            .unwrap_or(opts.counter_step);
        let dg = parts
            .get(2)
            .and_then(|s| s.parse::<usize>().ok())
            .unwrap_or(opts.counter_digits);
        (st, sp, dg)
    };
    let val = start.saturating_add(step.saturating_mul(index as i64));
    let width = digits.clamp(1, 12);
    if val < 0 {
        format!("-{:0width$}", val.unsigned_abs(), width = width)
    } else {
        format!("{val:0width$}", width = width)
    }
}

fn eval_template(
    template: &str,
    stem: &str,
    ext: &str,
    parent: &str,
    modified: Option<SystemTime>,
    index: usize,
    opts: &MultiRenameOptions,
) -> String {
    let (ymd, hms) = format_utc_datetime(modified.unwrap_or_else(SystemTime::now));
    let mut out = String::with_capacity(template.len() + stem.len());
    let bytes = template.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'[' {
            if let Some(rel_end) = template[i + 1..].find(']') {
                let token = &template[i + 1..i + 1 + rel_end];
                if token == "N" {
                    out.push_str(stem);
                } else if let Some(rest) = token.strip_prefix('N') {
                    out.push_str(&slice_chars_1based(stem, rest));
                } else if token == "E" {
                    out.push_str(ext);
                } else if let Some(rest) = token.strip_prefix('E') {
                    out.push_str(&slice_chars_1based(ext, rest));
                } else if token == "C" {
                    out.push_str(&format_counter(index, opts, ""));
                } else if let Some(rest) = token.strip_prefix("C:") {
                    out.push_str(&format_counter(index, opts, rest));
                } else if token == "YMD" {
                    out.push_str(&ymd);
                } else if token == "hms" {
                    out.push_str(&hms);
                } else if token == "P" {
                    out.push_str(parent);
                } else {
                    out.push('[');
                    out.push_str(token);
                    out.push(']');
                }
                i += rel_end + 2;
                continue;
            }
        }
        let ch = template[i..].chars().next().unwrap();
        out.push(ch);
        i += ch.len_utf8();
    }
    out
}

fn apply_find_replace(
    input: &str,
    opts: &MultiRenameOptions,
    compiled_re: Option<&Regex>,
) -> String {
    if opts.find.is_empty() {
        return input.to_string();
    }
    if let Some(re) = compiled_re {
        if opts.replace_all {
            re.replace_all(input, opts.replace.as_str()).into_owned()
        } else {
            re.replace(input, opts.replace.as_str()).into_owned()
        }
    } else if opts.case_sensitive {
        if opts.replace_all {
            input.replace(&opts.find, &opts.replace)
        } else {
            input.replacen(&opts.find, &opts.replace, 1)
        }
    } else {
        // Case-insensitive literal replacement preserving untouched casing.
        let needle_low = opts.find.to_lowercase();
        if needle_low.is_empty() {
            return input.to_string();
        }
        let mut out = String::with_capacity(input.len());
        let mut remaining = input;
        while let Some(pos) = remaining.to_lowercase().find(&needle_low) {
            // Map byte offset from lowercased string safely back by char count when lengths match.
            let prefix_chars = remaining.to_lowercase()[..pos].chars().count();
            let needle_chars = needle_low.chars().count();
            let byte_start = remaining
                .char_indices()
                .nth(prefix_chars)
                .map(|(b, _)| b)
                .unwrap_or(remaining.len());
            let byte_end = remaining[byte_start..]
                .char_indices()
                .nth(needle_chars)
                .map(|(b, _)| byte_start + b)
                .unwrap_or(remaining.len());
            out.push_str(&remaining[..byte_start]);
            out.push_str(&opts.replace);
            remaining = &remaining[byte_end..];
            if !opts.replace_all {
                break;
            }
        }
        out.push_str(remaining);
        out
    }
}

fn apply_case(s: &str, mode: RenameCaseMode) -> String {
    match mode {
        RenameCaseMode::Keep => s.to_string(),
        RenameCaseMode::Lower => s.to_lowercase(),
        RenameCaseMode::Upper => s.to_uppercase(),
        RenameCaseMode::Title => {
            let mut out = String::with_capacity(s.len());
            let mut word_start = true;
            for ch in s.chars() {
                if ch.is_alphanumeric() {
                    if word_start {
                        out.extend(ch.to_uppercase());
                        word_start = false;
                    } else {
                        out.extend(ch.to_lowercase());
                    }
                } else {
                    out.push(ch);
                    word_start = true;
                }
            }
            out
        }
        RenameCaseMode::Sentence => {
            let mut out = String::with_capacity(s.len());
            let mut first_done = false;
            for ch in s.chars() {
                if !first_done && ch.is_alphabetic() {
                    out.extend(ch.to_uppercase());
                    first_done = true;
                } else {
                    out.extend(ch.to_lowercase());
                }
            }
            out
        }
    }
}

fn has_invalid_filename_chars(name: &str) -> bool {
    if name.contains(['/', '\0']) {
        return true;
    }
    #[cfg(windows)]
    {
        if name.contains(['\\', ':', '*', '?', '"', '<', '>', '|'])
            || name.ends_with([' ', '.'])
            || name.chars().any(|c| (c as u32) < 0x20)
        {
            return true;
        }
    }
    #[cfg(not(windows))]
    {
        // Also reject backslashes/colons on Unix? No, macOS allows colons in POSIX names
        // (displayed as `/`), only forbid `/` and `\0` on Unix.
        let _ = name;
    }
    false
}

fn is_reserved_device_name(name: &str) -> bool {
    #[cfg(windows)]
    {
        let base = name.split('.').next().unwrap_or(name).to_ascii_uppercase();
        matches!(
            base.as_str(),
            "CON"
                | "PRN"
                | "AUX"
                | "NUL"
                | "COM1"
                | "COM2"
                | "COM3"
                | "COM4"
                | "COM5"
                | "COM6"
                | "COM7"
                | "COM8"
                | "COM9"
                | "LPT1"
                | "LPT2"
                | "LPT3"
                | "LPT4"
                | "LPT5"
                | "LPT6"
                | "LPT7"
                | "LPT8"
                | "LPT9"
        )
    }
    #[cfg(not(windows))]
    {
        let _ = name;
        false
    }
}

fn collision_key(parent: &Path, name: &str) -> String {
    let joined = parent.join(name).to_string_lossy().into_owned();
    if cfg!(any(windows, target_os = "macos")) {
        joined.to_lowercase()
    } else {
        joined
    }
}

pub fn preview_multi_rename(
    items: &[RenameInputItem],
    opts: &MultiRenameOptions,
    existing_sibling_names: &HashMap<PathBuf, HashSet<String>>,
) -> RenamePreviewPlan {
    let compiled_re = if opts.use_regex && !opts.find.is_empty() {
        let pattern = if opts.case_sensitive {
            opts.find.clone()
        } else {
            format!("(?i){}", opts.find)
        };
        match Regex::new(&pattern) {
            Ok(r) => Some(r),
            Err(e) => {
                return RenamePreviewPlan {
                    items: items
                        .iter()
                        .map(|it| RenamePreviewItem {
                            source_path: it.path.clone(),
                            old_name: it.name.clone(),
                            new_name: it.name.clone(),
                            is_dir: it.is_dir,
                            status: RenameStatus::Unchanged,
                        })
                        .collect(),
                    regex_error: Some(e.to_string()),
                };
            }
        }
    } else {
        None
    };

    let source_keys: HashSet<String> = items
        .iter()
        .map(|it| {
            let parent = it.path.parent().unwrap_or_else(|| Path::new(""));
            collision_key(parent, &it.name)
        })
        .collect();

    let mut preview: Vec<RenamePreviewItem> = Vec::with_capacity(items.len());
    let mut target_counts: HashMap<String, usize> = HashMap::new();

    for (idx, it) in items.iter().enumerate() {
        let (stem, ext) = split_name_ext(&it.name, it.is_dir);
        let parent_dir = it.path.parent().unwrap_or_else(|| Path::new(""));
        let parent_name = parent_dir
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_default();

        let new_stem = eval_template(
            &opts.name_template,
            &stem,
            &ext,
            &parent_name,
            it.modified,
            idx,
            opts,
        );
        let new_ext = if it.is_dir {
            String::new()
        } else {
            eval_template(
                &opts.ext_template,
                &stem,
                &ext,
                &parent_name,
                it.modified,
                idx,
                opts,
            )
        };

        let raw_combined = if new_ext.is_empty() {
            new_stem
        } else {
            format!("{new_stem}.{new_ext}")
        };
        let replaced = apply_find_replace(&raw_combined, opts, compiled_re.as_ref());
        let new_name = apply_case(&replaced, opts.case_mode);

        let key = collision_key(parent_dir, &new_name);
        *target_counts.entry(key).or_insert(0) += 1;

        preview.push(RenamePreviewItem {
            source_path: it.path.clone(),
            old_name: it.name.clone(),
            new_name,
            is_dir: it.is_dir,
            status: RenameStatus::Ok,
        });
    }

    for item in &mut preview {
        let parent_dir = item.source_path.parent().unwrap_or_else(|| Path::new(""));
        if item.new_name.is_empty() {
            item.status = RenameStatus::ConflictEmpty;
        } else if item.new_name == "." || item.new_name == ".." {
            item.status = RenameStatus::ConflictDotName;
        } else if has_invalid_filename_chars(&item.new_name) {
            item.status = RenameStatus::ConflictInvalidChars;
        } else if is_reserved_device_name(&item.new_name) {
            item.status = RenameStatus::ConflictReservedName;
        } else {
            let key = collision_key(parent_dir, &item.new_name);
            if target_counts.get(&key).copied().unwrap_or(0) > 1 {
                item.status = RenameStatus::ConflictDuplicate;
            } else if item.new_name == item.old_name {
                item.status = RenameStatus::Unchanged;
            } else {
                // Only treat an on-disk collision as fatal if the colliding entry is NOT
                // itself being renamed away in this batch (so `a <-> b` swaps are allowed!).
                let collides_external = existing_sibling_names.get(parent_dir).is_some_and(|set| {
                    set.iter().any(|existing| {
                        let ek = collision_key(parent_dir, existing);
                        ek == key && !source_keys.contains(&ek)
                    })
                });
                item.status = if collides_external {
                    RenameStatus::ConflictExistsOnDisk
                } else {
                    RenameStatus::Ok
                };
            }
        }
    }

    RenamePreviewPlan {
        items: preview,
        regex_error: None,
    }
}

fn execute_pairs_two_phase(pairs: &[(PathBuf, PathBuf)]) -> RenameExecutionReport {
    if pairs.is_empty() {
        return RenameExecutionReport {
            renamed_count: 0,
            undo_batch: None,
            error: None,
        };
    }

    let token = Uuid::new_v4().simple().to_string();
    let mut staged: Vec<(PathBuf, PathBuf, PathBuf)> = Vec::with_capacity(pairs.len());

    // Phase 1: move every source to a unique sibling temp name so swaps/chains never collide.
    for (idx, (from, to)) in pairs.iter().enumerate() {
        let Some(parent) = from.parent() else {
            return RenameExecutionReport {
                renamed_count: 0,
                undo_batch: None,
                error: Some(format!("missing parent directory for {}", from.display())),
            };
        };
        let tmp = parent.join(format!(".__rc_rename_tmp_{token}_{idx}"));
        if let Err(err) = fs::rename(normalize_long_path(from), normalize_long_path(&tmp)) {
            // Roll back already staged items.
            for (orig_from, orig_tmp, _) in staged.into_iter().rev() {
                let _ = fs::rename(
                    normalize_long_path(&orig_tmp),
                    normalize_long_path(&orig_from),
                );
            }
            return RenameExecutionReport {
                renamed_count: 0,
                undo_batch: None,
                error: Some(format!("{}: {err}", from.display())),
            };
        }
        staged.push((from.clone(), tmp, to.clone()));
    }

    // Phase 2: move every staged temp path to its final destination.
    let mut committed: Vec<(PathBuf, PathBuf)> = Vec::with_capacity(staged.len());
    for idx in 0..staged.len() {
        let (_, ref tmp, ref to) = staged[idx];
        if let Err(err) = fs::rename(normalize_long_path(tmp), normalize_long_path(to)) {
            let err_msg = Some(format!("{}: {err}", to.display()));
            // Roll back remaining staged temp files and already-committed final moves.
            for (orig_from, rem_tmp, _) in staged[idx..].iter().rev() {
                let _ = fs::rename(normalize_long_path(rem_tmp), normalize_long_path(orig_from));
            }
            for (orig_from, final_to) in committed.into_iter().rev() {
                let _ = fs::rename(
                    normalize_long_path(&final_to),
                    normalize_long_path(&orig_from),
                );
            }
            return RenameExecutionReport {
                renamed_count: 0,
                undo_batch: None,
                error: err_msg,
            };
        }
        committed.push((staged[idx].0.clone(), staged[idx].2.clone()));
    }

    let undo_pairs = committed
        .into_iter()
        .map(|(from, to)| RenameUndoPair { from: to, to: from })
        .collect::<Vec<_>>();
    let renamed_count = undo_pairs.len();
    RenameExecutionReport {
        renamed_count,
        undo_batch: Some(RenameUndoBatch { pairs: undo_pairs }),
        error: None,
    }
}

pub fn execute_multi_rename(plan: &RenamePreviewPlan) -> RenameExecutionReport {
    if plan.has_conflicts() {
        return RenameExecutionReport {
            renamed_count: 0,
            undo_batch: None,
            error: Some(
                plan.regex_error
                    .clone()
                    .unwrap_or_else(|| "cannot execute rename plan with conflicts".into()),
            ),
        };
    }
    let pairs: Vec<(PathBuf, PathBuf)> = plan
        .items
        .iter()
        .filter(|i| i.status == RenameStatus::Ok)
        .filter_map(|i| {
            let parent = i.source_path.parent()?;
            Some((i.source_path.clone(), parent.join(&i.new_name)))
        })
        .collect();
    execute_pairs_two_phase(&pairs)
}

pub fn undo_multi_rename(batch: &RenameUndoBatch) -> RenameExecutionReport {
    let pairs: Vec<(PathBuf, PathBuf)> = batch
        .pairs
        .iter()
        .map(|p| (p.from.clone(), p.to.clone()))
        .collect();
    execute_pairs_two_phase(&pairs)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn item(dir: &Path, name: &str) -> RenameInputItem {
        RenameInputItem {
            path: dir.join(name),
            name: name.to_string(),
            is_dir: false,
            modified: Some(UNIX_EPOCH),
        }
    }

    #[test]
    fn template_tokens_slices_counter_and_date() {
        let dir = Path::new("/work/photos");
        let items = vec![item(dir, "Vacation_01.JPG"), item(dir, "Vacation_02.JPG")];
        let opts = MultiRenameOptions {
            name_template: "[P]_[N1-8]_[C]_[YMD]_[hms]".into(),
            ext_template: "[E]".into(),
            case_mode: RenameCaseMode::Lower,
            counter_start: 10,
            counter_step: 5,
            counter_digits: 3,
            ..Default::default()
        };
        let plan = preview_multi_rename(&items, &opts, &HashMap::new());
        assert!(!plan.has_conflicts());
        assert_eq!(
            plan.items[0].new_name,
            "photos_vacation_010_19700101_000000.jpg"
        );
        assert_eq!(
            plan.items[1].new_name,
            "photos_vacation_015_19700101_000000.jpg"
        );
    }

    #[test]
    fn detects_duplicates_invalid_chars_and_external_collisions() {
        let dir = Path::new("/work");
        let items = vec![item(dir, "a.txt"), item(dir, "b.txt")];
        let opts = MultiRenameOptions {
            name_template: "same".into(),
            ..Default::default()
        };
        let dup_plan = preview_multi_rename(&items, &opts, &HashMap::new());
        assert!(dup_plan.has_conflicts());
        assert_eq!(dup_plan.items[0].status, RenameStatus::ConflictDuplicate);

        let opts_empty = MultiRenameOptions {
            name_template: "".into(),
            ext_template: "".into(),
            ..Default::default()
        };
        assert_eq!(
            preview_multi_rename(&items[..1], &opts_empty, &HashMap::new()).items[0].status,
            RenameStatus::ConflictEmpty
        );

        let mut siblings = HashMap::new();
        siblings.insert(
            dir.to_path_buf(),
            HashSet::from(["a.txt".into(), "taken.txt".into()]),
        );
        let opts_taken = MultiRenameOptions {
            name_template: "taken".into(),
            ..Default::default()
        };
        assert_eq!(
            preview_multi_rename(&items[..1], &opts_taken, &siblings).items[0].status,
            RenameStatus::ConflictExistsOnDisk
        );
    }

    #[test]
    fn swap_rename_and_undo_succeed_without_collision() {
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path();
        fs::write(dir.join("a.txt"), "content-a").unwrap();
        fs::write(dir.join("b.txt"), "content-b").unwrap();

        let items = vec![item(dir, "a.txt"), item(dir, "b.txt")];
        let mut siblings = HashMap::new();
        siblings.insert(
            dir.to_path_buf(),
            HashSet::from(["a.txt".into(), "b.txt".into()]),
        );
        // Swap a.txt <-> b.txt by reversing via inline counter/find-replace.
        let opts = MultiRenameOptions {
            name_template: "[N]".into(),
            find: "a".into(),
            replace: "b".into(),
            ..Default::default()
        };
        // First verify direct collision (`b.txt` and `b.txt`) is rejected.
        assert!(preview_multi_rename(&items, &opts, &siblings).has_conflicts());

        // Now execute an explicit swap plan (`a.txt -> b.txt`, `b.txt -> a.txt`).
        let swap_plan = RenamePreviewPlan {
            items: vec![
                RenamePreviewItem {
                    source_path: dir.join("a.txt"),
                    old_name: "a.txt".into(),
                    new_name: "b.txt".into(),
                    is_dir: false,
                    status: RenameStatus::Ok,
                },
                RenamePreviewItem {
                    source_path: dir.join("b.txt"),
                    old_name: "b.txt".into(),
                    new_name: "a.txt".into(),
                    is_dir: false,
                    status: RenameStatus::Ok,
                },
            ],
            regex_error: None,
        };
        let report = execute_multi_rename(&swap_plan);
        assert!(report.error.is_none());
        assert_eq!(report.renamed_count, 2);
        assert_eq!(fs::read_to_string(dir.join("a.txt")).unwrap(), "content-b");
        assert_eq!(fs::read_to_string(dir.join("b.txt")).unwrap(), "content-a");

        let undo = undo_multi_rename(report.undo_batch.as_ref().unwrap());
        assert!(undo.error.is_none());
        assert_eq!(fs::read_to_string(dir.join("a.txt")).unwrap(), "content-a");
        assert_eq!(fs::read_to_string(dir.join("b.txt")).unwrap(), "content-b");
    }

    #[test]
    fn regex_find_replace_and_error_handling() {
        let dir = Path::new("/work");
        let items = vec![item(dir, "img_001.png")];
        let opts = MultiRenameOptions {
            find: r"(\d+)".into(),
            replace: "v$1".into(),
            use_regex: true,
            ..Default::default()
        };
        let plan = preview_multi_rename(&items, &opts, &HashMap::new());
        assert_eq!(plan.items[0].new_name, "img_v001.png");

        let bad_opts = MultiRenameOptions {
            find: "[unclosed".into(),
            use_regex: true,
            ..Default::default()
        };
        let bad_plan = preview_multi_rename(&items, &bad_opts, &HashMap::new());
        assert!(bad_plan.has_conflicts());
        assert!(bad_plan.regex_error.is_some());
    }
}
