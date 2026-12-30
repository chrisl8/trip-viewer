//! Finds the clip a Wolf Box was still writing when its card was pulled out.
//!
//! The camera writes a clip's index (`moov`) last, so that clip can't be
//! played. It is usually about a second long and only clutters the Issues tab,
//! so the user can have it moved to the trash after an import (off by default).
//!
//! An unfinished clip is not always worthless: one real card ended with 64
//! seconds of recoverable video, and a crash can cut the power too. So every
//! check has to pass, and any doubt keeps the files.

use crate::app_settings::AppSettingsHandle;
use crate::error::AppError;
use crate::import::types::FileEntry;
use crate::scan::naming::{self, CameraKind, EventMode, ParsedName};
use std::fs;
use std::path::{Path, PathBuf};
use tauri::State;

/// About 2 seconds of front video. The leftovers seen so far were at most
/// 4.8 MB, and the clip worth keeping was 253 MB (40 MB for its smallest camera).
const MAX_BYTES: u64 = 10_000_000;

/// The cameras can start a clip a second apart.
const SAME_CLIP_SECS: i64 = 3;

/// The files of the card's last recording, if all of them are short and
/// unfinished. Otherwise empty.
///
/// `manifest` is everything that was on the card, and `placed` is where this
/// import put each video, by its path on the card.
pub(crate) fn find(manifest: &[FileEntry], placed: &[(String, PathBuf)]) -> Vec<PathBuf> {
    let clips: Vec<(&FileEntry, ParsedName)> = manifest
        .iter()
        .filter_map(|e| {
            let name = Path::new(&e.rel_path).file_name()?.to_str()?;
            Some((e, naming::parse(name).ok()?))
        })
        .collect();
    let Some(newest) = clips.iter().map(|(_, p)| p.start_time).max() else {
        return Vec::new();
    };

    let mut found = Vec::new();
    for (entry, parsed) in &clips {
        if (newest - parsed.start_time).num_seconds() > SAME_CLIP_SECS {
            continue;
        }
        // One file that doesn't fit means this isn't the case we know.
        let path = placed.iter().find(|(rel, _)| *rel == entry.rel_path);
        match path {
            Some((_, path))
                if parsed.camera_kind == CameraKind::WolfBox
                    && parsed.event_mode == EventMode::Normal
                    && entry.verified
                    && is_short_and_unfinished(path, entry.size) =>
            {
                found.push(path.clone());
            }
            _ => return Vec::new(),
        }
    }
    found
}

/// Empty, or a small MP4 without an index. A file that can't be read, changed
/// size, or isn't an MP4 at all is something else, so it doesn't count.
fn is_short_and_unfinished(path: &Path, size_on_card: u64) -> bool {
    if size_on_card > MAX_BYTES {
        return false;
    }
    let Ok(data) = fs::read(path) else {
        return false;
    };
    if data.len() as u64 != size_on_card {
        return false;
    }
    data.is_empty()
        || (data.get(4..8) == Some(b"ftyp") && !data.windows(4).any(|w| w == b"moov"))
}

#[tauri::command]
pub fn get_trash_unfinished_clips(settings: State<'_, AppSettingsHandle>) -> bool {
    settings.read().trash_unfinished_clips
}

#[tauri::command]
pub fn set_trash_unfinished_clips(
    enabled: bool,
    settings: State<'_, AppSettingsHandle>,
) -> Result<(), AppError> {
    settings.update(|s| s.trash_unfinished_clips = enabled)
}

#[cfg(test)]
mod tests {
    use super::*;

    const CUT: &[u8] = b"\0\0\0\x18ftypmp42\0\0\0\0mp42isom\0\0\0\x01mdat video";
    const GOOD: &[u8] = b"\0\0\0\x18ftypmp42\0\0\0\0mp42isom\0\0\0\x08mdat\0\0\0\x08moov";

    /// Runs `find` on a card with these files, and returns the names it picks.
    fn picked(files: &[(&str, &[u8])]) -> Vec<String> {
        picked_with(files, |_, _| {})
    }

    fn picked_with(
        files: &[(&str, &[u8])],
        change: impl Fn(&mut Vec<FileEntry>, &mut Vec<(String, PathBuf)>),
    ) -> Vec<String> {
        let dir = tempfile::tempdir().unwrap();
        let (mut manifest, mut placed) = (Vec::new(), Vec::new());
        for (name, data) in files {
            let path = dir.path().join(name);
            fs::write(&path, data).unwrap();
            let rel_path = format!("front_norm/{name}");
            manifest.push(FileEntry {
                rel_path: rel_path.clone(),
                size: data.len() as u64,
                source_hash: [0; 32],
                staged_path: PathBuf::new(),
                verified: true,
            });
            placed.push((rel_path, path));
        }
        change(&mut manifest, &mut placed);
        find(&manifest, &placed)
            .iter()
            .map(|p| p.file_name().unwrap().to_string_lossy().into_owned())
            .collect()
    }

    const EARLIER: (&str, &[u8]) = ("2026_12_29_154942_00_F.MP4", GOOD);
    const F: &str = "2026_12_29_155011_00_F.MP4";
    const I: &str = "2026_12_29_155011_00_I.MP4";
    const R: &str = "2026_12_29_155012_00_R.MP4";

    #[test]
    fn picks_the_last_recording_when_every_camera_was_cut_off() {
        assert_eq!(picked(&[EARLIER, (F, CUT), (I, CUT), (R, b"")]), [F, I, R]);
    }

    #[test]
    fn keeps_a_broken_clip_that_is_not_the_last_one() {
        let later = ("2026_12_29_160000_00_F.MP4", GOOD);
        assert!(picked(&[(F, CUT), (I, CUT), (R, b""), later]).is_empty());
    }

    #[test]
    fn keeps_everything_when_one_camera_finished() {
        assert!(picked(&[(F, GOOD), (I, CUT), (R, b"")]).is_empty());
    }

    #[test]
    fn keeps_everything_when_one_camera_has_real_footage() {
        let mut long = CUT.to_vec();
        long.resize(MAX_BYTES as usize + 1, 0);
        assert!(picked(&[(F, &long), (I, CUT), (R, b"")]).is_empty());
    }

    #[test]
    fn keeps_event_recordings() {
        assert!(picked(&[("2026_12_29_155011_02_F.MP4", CUT)]).is_empty());
    }

    #[test]
    fn keeps_other_cameras_clips() {
        assert!(picked(&[("NO20261229-155011-000001F.MP4", CUT)]).is_empty());
    }

    #[test]
    fn keeps_files_that_are_not_mp4_data() {
        assert!(picked(&[(F, b"not a video at all")]).is_empty());
    }

    #[test]
    fn keeps_files_that_were_not_verified_or_not_imported_now() {
        let card: &[(&str, &[u8])] = &[(F, CUT), (I, CUT)];
        assert!(picked_with(card, |m, _| m[0].verified = false).is_empty());
        assert!(picked_with(card, |_, p| drop(p.remove(0))).is_empty());
    }

    #[test]
    fn keeps_files_whose_size_changed_or_that_cannot_be_read() {
        let card: &[(&str, &[u8])] = &[(F, CUT)];
        assert!(picked_with(card, |m, _| m[0].size += 1).is_empty());
        assert!(picked_with(card, |_, p| p[0].1 = "/nonexistent".into()).is_empty());
    }
}
