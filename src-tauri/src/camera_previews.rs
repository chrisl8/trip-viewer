//! Old previews in the library. A 70mai A410 makes a small copy of each front
//! clip (see `scan::is_camera_preview`). Versions up to 0.8.0 imported them
//! under the same name with a number, usually `…F_1.MP4`. Scans hide them, so
//! without this nobody could delete them in the app.
//!
//! A preview only goes if the full video is next to it and can be read.
//! Otherwise it may be all that is left of that recording.

use std::collections::HashMap;
use std::path::{Path, PathBuf};

use serde::Serialize;
use tauri::State;

use crate::archive::{require_db, ArchiveSlot};
use crate::deletion::{ensure_archive_reachable, DeleteFailure, TrashFn};
use crate::error::AppError;
use crate::metadata::{cache::MetadataCache, mp4_probe};
use crate::model::ChannelMeta;
use crate::scan::naming::{self, split_copy_number, CameraKind};
use crate::scan::{is_camera_preview, walker};

/// A preview is a fraction of a second shorter than its video.
const LENGTH_SLACK_S: f64 = 2.0;

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct CameraPreview {
    pub path: PathBuf,
    pub size_bytes: u64,
    /// The full video it is a copy of, if that is still there.
    pub video: Option<PathBuf>,
}

#[derive(Debug, Default, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct RemovedPreviews {
    pub removed: usize,
    pub failures: Vec<DeleteFailure>,
}

type Probe<'a> = &'a dyn Fn(&Path) -> Result<ChannelMeta, AppError>;

/// The name a 70mai clip has on the card, or `None` for any other file.
fn name_on_card(path: &Path) -> Option<String> {
    let parsed = naming::parse_path(path).ok()?;
    if parsed.camera_kind != CameraKind::Mai70 {
        return None;
    }
    let name = path.file_name()?.to_str()?;
    Some(match naming::copy_number(path) {
        0 => name.to_string(),
        _ => split_copy_number(name)?.0,
    })
}

/// Previews among files that share a folder and a name on the card.
fn among(files: &[PathBuf], probe: Probe) -> Vec<CameraPreview> {
    let (previews, others): (Vec<_>, Vec<_>) =
        files.iter().partition(|f| is_camera_preview(f, probe));
    let videos: Vec<_> = if previews.is_empty() {
        Vec::new()
    } else {
        others.into_iter().filter_map(|f| Some((f, probe(f).ok()?))).collect()
    };
    previews
        .into_iter()
        .filter_map(|path| {
            let meta = probe(path).ok()?;
            let video = videos.iter().find(|(_, video)| {
                video.height > meta.height && video.duration_s + LENGTH_SLACK_S >= meta.duration_s
            });
            Some(CameraPreview {
                path: path.clone(),
                size_bytes: std::fs::metadata(path).ok()?.len(),
                video: video.map(|(path, _)| path.to_path_buf()),
            })
        })
        .collect()
}

/// The previews of this video, which are of no use without it.
pub fn of_video(video: &Path) -> Result<Vec<PathBuf>, AppError> {
    let (Some(name), Some(folder)) = (name_on_card(video), video.parent()) else {
        return Ok(Vec::new());
    };
    let mut files = Vec::new();
    for entry in std::fs::read_dir(folder)? {
        let path = entry?.path();
        if name_on_card(&path).as_ref() == Some(&name) {
            files.push(path);
        }
    }
    if files.len() < 2 {
        return Ok(Vec::new());
    }
    files.sort();
    let previews = among(&files, &mp4_probe::probe);
    Ok(previews
        .into_iter()
        .filter(|p| p.video.as_deref() == Some(video))
        .map(|p| p.path)
        .collect())
}

fn list(root: &Path, probe: Probe) -> Vec<CameraPreview> {
    let mut groups: HashMap<(PathBuf, String), Vec<PathBuf>> = HashMap::new();
    for file in walker::find_video_files(root) {
        if let (Some(folder), Some(name)) = (file.parent(), name_on_card(&file)) {
            groups.entry((folder.to_path_buf(), name)).or_default().push(file);
        }
    }
    let mut out: Vec<CameraPreview> = groups
        .into_values()
        .flat_map(|mut files| {
            files.sort();
            among(&files, probe)
        })
        .collect();
    out.sort_by(|a, b| a.path.cmp(&b.path));
    out
}

/// Trash every preview whose full video is there.
fn remove_all(root: &Path, trash: TrashFn) -> Result<RemovedPreviews, AppError> {
    ensure_archive_reachable(root)?;
    let mut report = RemovedPreviews::default();
    // Not from the cache: the videos must be readable now.
    for preview in list(root, &mp4_probe::probe).into_iter().filter(|p| p.video.is_some()) {
        match trash(&preview.path) {
            Ok(()) => report.removed += 1,
            Err(message) => report.failures.push(DeleteFailure {
                path: preview.path.to_string_lossy().into_owned(),
                message,
            }),
        }
    }
    Ok(report)
}

#[tauri::command]
pub async fn list_camera_previews(
    slot: State<'_, ArchiveSlot>,
) -> Result<Vec<CameraPreview>, AppError> {
    let db = require_db(&slot)?;
    let root = db.archive_root();
    Ok(match MetadataCache::load(root) {
        Some(cache) => list(root, &|path| cache.probe(path)),
        None => list(root, &mp4_probe::probe),
    })
}

#[tauri::command]
pub async fn remove_camera_previews(
    slot: State<'_, ArchiveSlot>,
) -> Result<RemovedPreviews, AppError> {
    remove_all(require_db(&slot)?.archive_root(), &crate::flatpak::move_to_trash)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::deletion::trash_files;
    use crate::scan::tests::{h264, write_clip};

    const VIDEO: &str = "NO20260103-120010-000001F.MP4";
    const PREVIEW: &str = "NO20260103-120010-000001F_1.MP4";

    fn library(files: &[(&str, u16)]) -> tempfile::TempDir {
        let dir = tempfile::tempdir().unwrap();
        std::fs::create_dir(dir.path().join("Videos")).unwrap();
        for &(name, height) in files {
            write_clip(&dir.path().join("Videos").join(name), h264(height * 16 / 9, height));
        }
        dir
    }

    fn names(dir: &tempfile::TempDir) -> Vec<String> {
        let mut names: Vec<String> = std::fs::read_dir(dir.path().join("Videos"))
            .unwrap()
            .map(|e| e.unwrap().file_name().into_string().unwrap())
            .collect();
        names.sort();
        names
    }

    fn delete(path: &Path) -> Result<(), String> {
        std::fs::remove_file(path).map_err(|e| e.to_string())
    }

    /// Deletes one clip's file as the app does. Returns whether it is gone.
    fn delete_clip(dir: &tempfile::TempDir, name: &str, trash: TrashFn) -> bool {
        let files = [dir.path().join("Videos").join(name)];
        trash_files(&files, dir.path(), trash, &mut 0, &mut Vec::new())
    }

    #[test]
    fn deleting_a_clip_deletes_its_preview() {
        let other = "NO20260103-120110-000002F_1.MP4";
        let files = [
            (VIDEO, 1440),
            (PREVIEW, 360),
            ("NO20260103-120010-000001B.MP4", 1080),
            ("NO20260103-120110-000002F.MP4", 1440),
            (other, 360),
        ];
        let dir = library(&files);
        // While the preview can't go, the video stays, because it leads to it.
        assert!(!delete_clip(&dir, VIDEO, &|p| {
            assert!(p.ends_with(PREVIEW));
            Err("locked".into())
        }));
        assert_eq!(names(&dir).len(), files.len());

        assert!(delete_clip(&dir, VIDEO, &delete));
        assert_eq!(
            names(&dir),
            ["NO20260103-120010-000001B.MP4", "NO20260103-120110-000002F.MP4", other]
        );
    }

    #[test]
    fn the_preview_can_have_the_name_without_a_number() {
        let dir = library(&[(VIDEO, 360), (PREVIEW, 1440)]);
        assert!(delete_clip(&dir, PREVIEW, &delete));
        assert!(names(&dir).is_empty());
    }

    #[test]
    fn a_real_clip_with_the_same_name_stays() {
        let dir = library(&[(VIDEO, 1440), (PREVIEW, 1080)]);
        assert!(delete_clip(&dir, VIDEO, &delete));
        assert_eq!(names(&dir), [PREVIEW]);
    }

    #[test]
    fn only_previews_with_a_readable_full_video_are_removed() {
        let (alone, damaged) =
            ("NO20260103-120110-000002F_1.MP4", "NO20260103-120210-000003F_1.MP4");
        let dir = library(&[
            (VIDEO, 1440),
            (PREVIEW, 360),
            (alone, 360),
            (damaged, 360),
            // Another brand's clips can be this small.
            ("2026_01_03_130010_00_F.MP4", 360),
            ("2026_01_03_130010_00_F_1.MP4", 360),
        ]);
        let unreadable = "NO20260103-120210-000003F.MP4";
        std::fs::write(dir.path().join("Videos").join(unreadable), b"cut short").unwrap();

        let found: Vec<_> = list(dir.path(), &mp4_probe::probe)
            .into_iter()
            .map(|p| (p.path, p.video))
            .collect();
        let at = |name: &str| dir.path().join("Videos").join(name);
        assert_eq!(
            found,
            [(at(PREVIEW), Some(at(VIDEO))), (at(alone), None), (at(damaged), None)]
        );

        let mut left = names(&dir);
        let report = remove_all(dir.path(), &delete).unwrap();
        assert_eq!((report.removed, report.failures.len()), (1, 0));
        left.retain(|n| n != PREVIEW);
        assert_eq!(names(&dir), left);
    }
}
