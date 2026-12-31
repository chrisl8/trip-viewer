//! The untouched AVI files that an import keeps next to the MP4s it makes of
//! them (see `import::distribute::place_avi`).
//!
//! Each MP4 names the SHA-256 of its AVI, so an AVI only counts as a video's
//! original, or as safe to remove, if its contents match. File names alone
//! aren't enough: two recordings can share one, and an AVI that couldn't be
//! converted is the only copy.

use std::collections::HashMap;
use std::fs;
use std::io::ErrorKind;
use std::path::{Path, PathBuf};

use serde::Serialize;
use tauri::State;

use crate::archive::{require_db, ArchiveSlot};
use crate::avi::source_hash;
use crate::deletion::{ensure_archive_reachable, TrashFn};
use crate::error::AppError;
use crate::import::hasher::hash_file;
use crate::scan::naming::split_copy_number;

/// AVIs go here, unchanged. Not scanned, since the player can't show them.
pub(crate) const AVI_FOLDER: &str = "AVI originals";

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct AviOriginal {
    pub name: String,
    pub size_bytes: u64,
    /// File name of the MP4 made from it, if the library has it.
    pub video: Option<String>,
}

struct Entry {
    name: String,
    path: PathBuf,
    size: u64,
}

/// Files directly in `dir` with this extension, by name. A missing folder is
/// an empty one.
fn files(dir: &Path, extension: &str) -> Result<Vec<Entry>, AppError> {
    let listing = match fs::read_dir(dir) {
        Err(e) if e.kind() == ErrorKind::NotFound => return Ok(Vec::new()),
        listing => listing?,
    };
    let mut out = Vec::new();
    for entry in listing {
        let entry = entry?;
        let path = entry.path();
        let matches = path
            .extension()
            .is_some_and(|e| e.eq_ignore_ascii_case(extension));
        let meta = entry.metadata()?;
        if let (true, true, Ok(name)) = (matches, meta.is_file(), entry.file_name().into_string()) {
            out.push(Entry { name, path, size: meta.len() });
        }
    }
    out.sort_by(|a, b| a.name.cmp(&b.name));
    Ok(out)
}

fn avis(root: &Path) -> Result<Vec<Entry>, AppError> {
    files(&root.join(AVI_FOLDER), "avi")
}

/// The name without extension and copy number. An AVI and its MP4 share it,
/// but can have different numbers.
fn base(name: &str) -> String {
    let original = split_copy_number(name).map_or_else(|| name.to_string(), |(n, _)| n);
    original
        .rsplit_once('.')
        .map_or(original.as_str(), |(stem, _)| stem)
        .to_string()
}

/// The AVI that this video was made from, if it is still there.
pub fn original_of(video: &Path, root: &Path) -> Result<Option<PathBuf>, AppError> {
    let Some(hash) = source_hash(video) else {
        return Ok(None);
    };
    let name = base(&video.file_name().unwrap_or_default().to_string_lossy());
    for avi in avis(root)?.into_iter().filter(|a| base(&a.name) == name) {
        if hash_file(&avi.path)? == hash {
            return Ok(Some(avi.path));
        }
    }
    Ok(None)
}

/// Every AVI and its video. Goes by name where that is clear, to avoid reading
/// every file; `remove` checks the contents.
fn list(root: &Path) -> Result<Vec<AviOriginal>, AppError> {
    let avis = avis(root)?;
    if avis.is_empty() {
        return Ok(Vec::new());
    }
    let mut sharing: HashMap<String, usize> = HashMap::new();
    for avi in &avis {
        *sharing.entry(base(&avi.name)).or_default() += 1;
    }
    let mut videos: HashMap<String, Vec<(String, [u8; 32])>> = HashMap::new();
    for video in files(&root.join("Videos"), "mp4")? {
        let base = base(&video.name);
        if !sharing.contains_key(&base) {
            continue;
        }
        if let Some(hash) = source_hash(&video.path) {
            videos.entry(base).or_default().push((video.name, hash));
        }
    }
    avis.into_iter()
        .map(|avi| {
            let base = base(&avi.name);
            let video = match videos.get(&base).map(Vec::as_slice) {
                None => None,
                Some([(name, _)]) if sharing[&base] == 1 => Some(name.clone()),
                Some(several) => {
                    let hash = hash_file(&avi.path)?;
                    several.iter().find(|(_, h)| *h == hash).map(|(n, _)| n.clone())
                }
            };
            Ok(AviOriginal { name: avi.name, size_bytes: avi.size, video })
        })
        .collect()
}

/// Trash one AVI if the library has a readable video made from exactly this
/// file. Returns whether it is gone.
fn remove(name: &str, root: &Path, trash: TrashFn) -> Result<bool, AppError> {
    ensure_archive_reachable(root)?;
    // The name comes from outside, so only accept what the folder lists.
    let Some(avi) = avis(root)?.into_iter().find(|a| a.name == name) else {
        return Ok(true);
    };
    let base_name = base(name);
    let mut hash = None;
    for video in files(&root.join("Videos"), "mp4")? {
        if base(&video.name) != base_name {
            continue;
        }
        let Some(source) = source_hash(&video.path) else { continue };
        let hash = match hash {
            Some(hash) => hash,
            None => *hash.insert(hash_file(&avi.path)?),
        };
        // The index is at the end of the file, so a video that was cut short
        // can't be read.
        if source == hash && crate::metadata::mp4_probe::probe(&video.path).is_ok() {
            trash(&avi.path).map_err(AppError::Internal)?;
            return Ok(true);
        }
    }
    Ok(false)
}

/// Sizes of the AVIs, for the storage summary.
#[derive(Default)]
pub struct AviSizes {
    pub total: i64,
    by_moment: HashMap<String, i64>,
}

/// What the four cameras' files of one moment have in common: counter and time.
fn moment(name: &str) -> Option<String> {
    let mut parts = name.split('_');
    Some(format!("{}_{}", parts.next()?, parts.next()?))
}

impl AviSizes {
    /// Unreadable folders count as empty: this is only for display.
    pub fn read(root: &Path) -> Self {
        let mut sizes = AviSizes::default();
        for avi in avis(root).unwrap_or_default() {
            sizes.total += avi.size as i64;
            if let Some(moment) = moment(&avi.name) {
                *sizes.by_moment.entry(moment).or_default() += avi.size as i64;
            }
        }
        sizes
    }

    /// AVIs recorded at the same moment as this clip.
    pub fn beside(&self, master: &str) -> i64 {
        let name = master.rsplit('/').next().unwrap_or(master);
        moment(name).and_then(|m| self.by_moment.get(&m)).copied().unwrap_or(0)
    }
}

#[tauri::command]
pub async fn list_avi_originals(slot: State<'_, ArchiveSlot>) -> Result<Vec<AviOriginal>, AppError> {
    list(require_db(&slot)?.archive_root())
}

/// One at a time, so the frontend can show progress and stop in between.
#[tauri::command]
pub async fn remove_avi_original(name: String, slot: State<'_, ArchiveSlot>) -> Result<bool, AppError> {
    remove(&name, require_db(&slot)?.archive_root(), &crate::flatpak::move_to_trash)
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use crate::avi::tests::sample;

    pub const NAME: &str = "19068_20261230T102353_FR_NRML_NP";

    /// Keep `sample(n)` as an AVI, and make the video of it if named.
    pub fn add(root: &Path, avi: &str, video: Option<&str>, n: u8) {
        let path = root.join(AVI_FOLDER).join(avi);
        fs::create_dir_all(root.join(AVI_FOLDER)).unwrap();
        fs::create_dir_all(root.join("Videos")).unwrap();
        fs::write(&path, sample(n)).unwrap();
        if let Some(video) = video {
            let hash = hash_file(&path).unwrap();
            crate::avi::convert(&path, &hash, &root.join("Videos").join(video)).unwrap();
        }
    }

    fn delete(p: &Path) -> Result<(), String> {
        fs::remove_file(p).map_err(|e| e.to_string())
    }

    fn videos(root: &Path) -> Vec<Option<String>> {
        list(root).unwrap().into_iter().map(|a| a.video).collect()
    }

    #[test]
    fn a_library_without_avis_has_none() {
        let dir = tempfile::tempdir().unwrap();
        assert!(list(dir.path()).unwrap().is_empty());
        assert_eq!(AviSizes::read(dir.path()).total, 0);
    }

    #[test]
    fn only_an_avi_with_its_own_video_is_removed() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let [avi, mp4] = ["avi", "mp4"].map(|e| format!("{NAME}.{e}"));
        add(root, &avi, Some(&mp4), 1);
        assert_eq!(videos(root), [Some(mp4.clone())]);

        // Another recording with the same name, that couldn't be converted.
        let other = format!("{NAME}_1.avi");
        add(root, &other, None, 2);
        assert_eq!(videos(root), [Some(mp4.clone()), None]);
        assert!(!remove(&other, root, &delete).unwrap());

        assert!(remove(&avi, root, &delete).unwrap());
        assert!(!root.join(AVI_FOLDER).join(&avi).exists());
        assert!(root.join("Videos").join(&mp4).exists());
        // Now the names look like a pair, but the contents still don't match.
        assert!(!remove(&other, root, &delete).unwrap());
        assert!(root.join(AVI_FOLDER).join(&other).exists());
        assert_eq!(original_of(&root.join("Videos").join(&mp4), root).unwrap(), None);
    }

    #[test]
    fn matches_across_different_copy_numbers() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let (one, two) = (format!("{NAME}.avi"), format!("{NAME}_1.avi"));
        add(root, &one, Some(&format!("{NAME}_1.mp4")), 1);
        add(root, &two, Some(&format!("{NAME}.mp4")), 2);
        assert_eq!(videos(root), [Some(format!("{NAME}_1.mp4")), Some(format!("{NAME}.mp4"))]);
        let original = original_of(&root.join("Videos").join(format!("{NAME}.mp4")), root);
        assert_eq!(original.unwrap(), Some(root.join(AVI_FOLDER).join(two)));
    }

    #[test]
    fn a_broken_video_or_a_failing_trash_keeps_the_avi() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let (avi, mp4) = (format!("{NAME}.avi"), root.join(format!("Videos/{NAME}.mp4")));
        add(root, &avi, Some(&format!("{NAME}.mp4")), 1);
        assert!(remove(&avi, root, &|_| Err("locked".into())).is_err());

        let whole = fs::read(&mp4).unwrap();
        fs::write(&mp4, &whole[..whole.len() / 2]).unwrap();
        assert!(!remove(&avi, root, &delete).unwrap());
        assert!(root.join(AVI_FOLDER).join(&avi).exists());
    }

    #[test]
    fn never_leaves_the_folder() {
        let dir = tempfile::tempdir().unwrap();
        add(dir.path(), &format!("{NAME}.avi"), None, 1);
        fs::write(dir.path().join("x.avi"), b"x").unwrap();
        remove("../x.avi", dir.path(), &|_| panic!("must not delete")).unwrap();
    }

    #[test]
    fn sizes_are_found_by_moment() {
        let dir = tempfile::tempdir().unwrap();
        add(dir.path(), &format!("{NAME}.avi"), None, 1);
        add(dir.path(), "19068_20261230T102353_ML_NRML_NP.avi", None, 1);
        add(dir.path(), "19069_20261230T102853_FR_NRML_NP.avi", None, 1);
        let one = sample(1).len() as i64;
        let sizes = AviSizes::read(dir.path());
        assert_eq!(sizes.total, 3 * one);
        assert_eq!(sizes.beside(&format!("Videos/{NAME}.mp4")), 2 * one);
        assert_eq!(sizes.beside("Videos/2026_03_15_173951_02_F.MP4"), 0);
    }
}
