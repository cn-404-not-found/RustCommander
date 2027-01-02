//! Original directory comparison engine (`Shift+F2`) and sync checklist planner.

use std::collections::HashMap;
use std::path::PathBuf;
use std::time::{Duration, SystemTime};

use rc_vfs::FileEntry;

/// FAT filesystems store modification timestamps at 2-second granularity.
pub const DEFAULT_FAT_TIME_TOLERANCE: Duration = Duration::from_secs(2);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CompareStatus {
    /// Entry exists only in this pane.
    OnlyHere,
    /// Entry exists in both panes, and this pane's copy is newer (beyond tolerance).
    Newer,
    /// Entry exists in both panes, and this pane's copy is older (beyond tolerance).
    Older,
    /// Timestamps match within tolerance, but file sizes differ.
    SameTimeDiffSize,
    /// Entry matches on both sides.
    Same,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SyncDirection {
    LeftToRight,
    RightToLeft,
}

#[derive(Debug, Clone)]
pub struct SyncPlanItem {
    pub name: String,
    pub source_path: PathBuf,
    pub target_dir: PathBuf,
    pub direction: SyncDirection,
    pub reason: CompareStatus,
    pub size: u64,
    pub is_dir: bool,
    pub checked: bool,
}

#[derive(Debug, Clone, Default)]
pub struct DirCompareResult {
    pub left_statuses: HashMap<PathBuf, CompareStatus>,
    pub right_statuses: HashMap<PathBuf, CompareStatus>,
    pub sync_plan: Vec<SyncPlanItem>,
    pub diff_count: usize,
}

fn name_key(name: &str, case_insensitive: bool) -> String {
    if case_insensitive {
        name.to_lowercase()
    } else {
        name.to_string()
    }
}

fn compare_timestamps(
    a: Option<SystemTime>,
    b: Option<SystemTime>,
    tolerance: Duration,
) -> std::cmp::Ordering {
    match (a, b) {
        (Some(ta), Some(tb)) => {
            if let Ok(diff) = ta.duration_since(tb) {
                if diff > tolerance {
                    std::cmp::Ordering::Greater
                } else {
                    std::cmp::Ordering::Equal
                }
            } else if let Ok(diff) = tb.duration_since(ta) {
                if diff > tolerance {
                    std::cmp::Ordering::Less
                } else {
                    std::cmp::Ordering::Equal
                }
            } else {
                std::cmp::Ordering::Equal
            }
        }
        (Some(_), None) => std::cmp::Ordering::Greater,
        (None, Some(_)) => std::cmp::Ordering::Less,
        (None, None) => std::cmp::Ordering::Equal,
    }
}

pub fn compare_directories(
    left_dir: &std::path::Path,
    left_entries: &[FileEntry],
    right_dir: &std::path::Path,
    right_entries: &[FileEntry],
    case_insensitive: bool,
    tolerance: Duration,
) -> DirCompareResult {
    let left_map: HashMap<String, &FileEntry> = left_entries
        .iter()
        .map(|e| (name_key(&e.name, case_insensitive), e))
        .collect();
    let right_map: HashMap<String, &FileEntry> = right_entries
        .iter()
        .map(|e| (name_key(&e.name, case_insensitive), e))
        .collect();

    let mut result = DirCompareResult::default();

    for (key, le) in &left_map {
        match right_map.get(key) {
            None => {
                result
                    .left_statuses
                    .insert(le.path.clone(), CompareStatus::OnlyHere);
                result.sync_plan.push(SyncPlanItem {
                    name: le.name.clone(),
                    source_path: le.path.clone(),
                    target_dir: right_dir.to_path_buf(),
                    direction: SyncDirection::LeftToRight,
                    reason: CompareStatus::OnlyHere,
                    size: le.size,
                    is_dir: le.is_dir(),
                    checked: true,
                });
                result.diff_count += 1;
            }
            Some(re) => {
                if le.is_dir() && re.is_dir() {
                    result
                        .left_statuses
                        .insert(le.path.clone(), CompareStatus::Same);
                    result
                        .right_statuses
                        .insert(re.path.clone(), CompareStatus::Same);
                    continue;
                }
                let ord = compare_timestamps(le.modified, re.modified, tolerance);
                let (ls, rs) = match ord {
                    std::cmp::Ordering::Greater => (CompareStatus::Newer, CompareStatus::Older),
                    std::cmp::Ordering::Less => (CompareStatus::Older, CompareStatus::Newer),
                    std::cmp::Ordering::Equal => {
                        if le.size != re.size || le.is_dir() != re.is_dir() {
                            (
                                CompareStatus::SameTimeDiffSize,
                                CompareStatus::SameTimeDiffSize,
                            )
                        } else {
                            (CompareStatus::Same, CompareStatus::Same)
                        }
                    }
                };
                result.left_statuses.insert(le.path.clone(), ls);
                result.right_statuses.insert(re.path.clone(), rs);
                if ls != CompareStatus::Same {
                    result.diff_count += 1;
                }
                match ls {
                    CompareStatus::Newer => result.sync_plan.push(SyncPlanItem {
                        name: le.name.clone(),
                        source_path: le.path.clone(),
                        target_dir: right_dir.to_path_buf(),
                        direction: SyncDirection::LeftToRight,
                        reason: CompareStatus::Newer,
                        size: le.size,
                        is_dir: le.is_dir(),
                        checked: true,
                    }),
                    CompareStatus::Older => result.sync_plan.push(SyncPlanItem {
                        name: re.name.clone(),
                        source_path: re.path.clone(),
                        target_dir: left_dir.to_path_buf(),
                        direction: SyncDirection::RightToLeft,
                        reason: CompareStatus::Newer,
                        size: re.size,
                        is_dir: re.is_dir(),
                        checked: true,
                    }),
                    CompareStatus::SameTimeDiffSize => result.sync_plan.push(SyncPlanItem {
                        name: le.name.clone(),
                        source_path: le.path.clone(),
                        target_dir: right_dir.to_path_buf(),
                        direction: SyncDirection::LeftToRight,
                        reason: CompareStatus::SameTimeDiffSize,
                        size: le.size,
                        is_dir: le.is_dir(),
                        checked: false, // Ambiguous conflict: unchecked by default for safety.
                    }),
                    _ => {}
                }
            }
        }
    }

    for (key, re) in &right_map {
        if !left_map.contains_key(key) {
            result
                .right_statuses
                .insert(re.path.clone(), CompareStatus::OnlyHere);
            result.sync_plan.push(SyncPlanItem {
                name: re.name.clone(),
                source_path: re.path.clone(),
                target_dir: left_dir.to_path_buf(),
                direction: SyncDirection::RightToLeft,
                reason: CompareStatus::OnlyHere,
                size: re.size,
                is_dir: re.is_dir(),
                checked: true,
            });
            result.diff_count += 1;
        }
    }

    result.sync_plan.sort_by_key(|a| a.name.to_lowercase());
    result
}

#[cfg(test)]
mod tests {
    use super::*;
    use rc_vfs::{EntryKind, FileFlags};
    use std::path::Path;
    use std::time::UNIX_EPOCH;

    fn mk_entry(dir: &Path, name: &str, size: u64, secs: u64) -> FileEntry {
        FileEntry {
            name: name.into(),
            stem: name.into(),
            extension: String::new(),
            path: dir.join(name),
            kind: EntryKind::File,
            size,
            modified: Some(UNIX_EPOCH + Duration::from_secs(secs)),
            created: None,
            accessed: None,
            unix_mode: None,
            flags: FileFlags::empty(),
        }
    }

    #[test]
    fn classifies_all_diff_states_with_fat_tolerance() {
        let l = Path::new("/left");
        let r = Path::new("/right");
        let left = vec![
            mk_entry(l, "only_l.txt", 10, 100),
            mk_entry(l, "same.txt", 10, 100),
            mk_entry(l, "fat_same.txt", 10, 101), // within 2s tolerance
            mk_entry(l, "newer.txt", 10, 120),
            mk_entry(l, "older.txt", 10, 80),
            mk_entry(l, "diff_sz.txt", 12, 100),
        ];
        let right = vec![
            mk_entry(r, "only_r.txt", 10, 100),
            mk_entry(r, "same.txt", 10, 100),
            mk_entry(r, "fat_same.txt", 10, 100),
            mk_entry(r, "newer.txt", 10, 100),
            mk_entry(r, "older.txt", 10, 100),
            mk_entry(r, "diff_sz.txt", 20, 100),
        ];

        let res = compare_directories(l, &left, r, &right, true, DEFAULT_FAT_TIME_TOLERANCE);
        assert_eq!(
            res.left_statuses.get(&l.join("only_l.txt")),
            Some(&CompareStatus::OnlyHere)
        );
        assert_eq!(
            res.right_statuses.get(&r.join("only_r.txt")),
            Some(&CompareStatus::OnlyHere)
        );
        assert_eq!(
            res.left_statuses.get(&l.join("same.txt")),
            Some(&CompareStatus::Same)
        );
        assert_eq!(
            res.left_statuses.get(&l.join("fat_same.txt")),
            Some(&CompareStatus::Same)
        );
        assert_eq!(
            res.left_statuses.get(&l.join("newer.txt")),
            Some(&CompareStatus::Newer)
        );
        assert_eq!(
            res.right_statuses.get(&r.join("newer.txt")),
            Some(&CompareStatus::Older)
        );
        assert_eq!(
            res.left_statuses.get(&l.join("older.txt")),
            Some(&CompareStatus::Older)
        );
        assert_eq!(
            res.left_statuses.get(&l.join("diff_sz.txt")),
            Some(&CompareStatus::SameTimeDiffSize)
        );
        assert_eq!(res.diff_count, 5);
        // Ambiguous SameTimeDiffSize item must be unchecked by default.
        let diff_sz = res
            .sync_plan
            .iter()
            .find(|i| i.name == "diff_sz.txt")
            .unwrap();
        assert!(!diff_sz.checked);
    }
}
