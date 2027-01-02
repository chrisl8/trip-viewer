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
use crate::avi::{self, source, source_hash};
use crate::deletion::{ensure_archive_reachable, TrashFn};
use crate::error::AppError;
use crate::import::hasher::hash_file;
use crate::import::logger;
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
    /// v0.9.1 made that MP4 and it is much smaller than the AVI, so a part is
    /// probably missing. `remake` makes it again.
    pub too_short: bool,
}

/// An MP4 is only a little smaller than its AVI, by some bytes for each frame.
fn looks_too_short(video: u64, avi: u64) -> bool {
    avi.saturating_sub(video) > (avi / 20).min(500_000)
}

#[derive(Debug, PartialEq, Eq)]
enum Remade {
    /// The library has a new video of this AVI.
    Made,
    /// It has a good one already.
    NotNeeded,
    /// Nothing in the AVI can be played, and why. An old video stays.
    Unusable(String),
}

/// What happened to one AVI, for the page.
#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct RemakeReport {
    outcome: &'static str,
    /// Why there is no new video, if there should be one.
    reason: Option<String>,
    log_path: Option<PathBuf>,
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
    let mut videos: HashMap<String, Vec<(Entry, avi::Source)>> = HashMap::new();
    for video in files(&root.join("Videos"), "mp4")? {
        let base = base(&video.name);
        if !sharing.contains_key(&base) {
            continue;
        }
        if let Some(source) = source(&video.path) {
            videos.entry(base).or_default().push((video, source));
        }
    }
    avis.into_iter()
        .map(|avi| {
            let base = base(&avi.name);
            let video = match videos.get(&base).map(Vec::as_slice) {
                None => None,
                Some([only]) if sharing[&base] == 1 => Some(only),
                Some(several) => {
                    let hash = hash_file(&avi.path)?;
                    several.iter().find(|(_, s)| s.hash == hash)
                }
            };
            Ok(AviOriginal {
                name: avi.name,
                size_bytes: avi.size,
                video: video.map(|(v, _)| v.name.clone()),
                too_short: video.is_some_and(|(v, s)| s.old && looks_too_short(v.size, avi.size)),
            })
        })
        .collect()
}

/// Trash one AVI if the library has a readable video made from exactly this
/// file, with everything in it. Returns whether it is gone.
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
        if source == hash
            && crate::metadata::mp4_probe::probe(&video.path).is_ok()
            && avi::holds_everything(&video.path, &avi.path).unwrap_or(false)
        {
            trash(&avi.path).map_err(AppError::Internal)?;
            return Ok(true);
        }
    }
    Ok(false)
}

/// Make the video of one AVI again if v0.9.1 made it, or make it if there is
/// none. An old video is only replaced once the new one is finished and checked.
fn remake(name: &str, root: &Path) -> Result<Remade, AppError> {
    ensure_archive_reachable(root)?;
    let Some(avi) = avis(root)?.into_iter().find(|a| a.name == name) else {
        return Ok(Remade::NotNeeded);
    };
    let hash = hash_file(&avi.path)?;
    let videos = root.join("Videos");
    let base_name = base(name);
    let made: Vec<_> = files(&videos, "mp4")?
        .into_iter()
        .filter(|v| base(&v.name) == base_name)
        .filter_map(|v| source(&v.path).filter(|s| s.hash == hash).map(|s| (v.path, s.old)))
        .collect();
    if made.iter().any(|(_, old)| !old) {
        return Ok(Remade::NotNeeded);
    }
    let old = made.into_iter().next().map(|(path, _)| path);

    // Not an MP4 by name, so a scan doesn't take it for a clip.
    let new = videos.join(format!("{name}.remaking"));
    if new.try_exists()? {
        fs::remove_file(&new)?;
    }
    fs::create_dir_all(&videos)?;
    match avi::convert(&avi.path, &hash, &new) {
        Ok(_) => {}
        // The converter's own refusals. Anything else, such as a full disk, is
        // an error.
        Err(AppError::Internal(why)) => return Ok(Remade::Unusable(why)),
        Err(e) => return Err(e),
    }
    let result = match old {
        Some(old) => fs::rename(&new, old),
        None => free_name(&videos, &base_name).and_then(|free| fs::rename(&new, free)),
    };
    if result.is_err() {
        let _ = fs::remove_file(&new);
    }
    result?;
    Ok(Remade::Made)
}

fn remake_and_log(name: &str, root: &Path) -> Result<RemakeReport, AppError> {
    // Without its drive, this would make a log in the empty folder left behind.
    ensure_archive_reachable(root)?;
    let (outcome, reason) = match remake(name, root) {
        Ok(Remade::Made) => ("made", None),
        Ok(Remade::NotNeeded) => ("notNeeded", None),
        Ok(Remade::Unusable(why)) => ("unusable", Some(why)),
        Err(e) => ("failed", Some(e.to_string())),
    };
    let (level, text) = match &reason {
        Some(why) => ("ERROR", why.as_str()),
        None if outcome == "made" => ("INFO", "video made"),
        None => ("INFO", "already has a good video"),
    };
    let log_path = logger::append(&root.join(".logs"), "videos", level, &format!("{name}: {text}"));
    Ok(RemakeReport { outcome, reason, log_path: log_path.ok() })
}

fn free_name(videos: &Path, base: &str) -> std::io::Result<PathBuf> {
    let mut path = videos.join(format!("{base}.mp4"));
    let mut n = 0;
    while path.try_exists()? {
        n += 1;
        path = videos.join(format!("{base}_{n}.mp4"));
    }
    Ok(path)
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

/// One at a time, like `remove_avi_original`.
#[tauri::command]
pub async fn remake_avi_video(name: String, slot: State<'_, ArchiveSlot>) -> Result<RemakeReport, AppError> {
    remake_and_log(&name, require_db(&slot)?.archive_root())
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use crate::avi::tests::{long_sample, mark_old, sample};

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

    fn frames(video: &Path) -> u32 {
        let mp4 = mp4::read_mp4(fs::File::open(video).unwrap()).unwrap();
        mp4.sample_count(1).unwrap()
    }

    /// An AVI of 300 frames, and a video of the first two as v0.9.1 made it.
    fn too_short(root: &Path) -> (String, PathBuf) {
        let name = format!("{NAME}.avi");
        let (avi, video) = (root.join(AVI_FOLDER).join(&name), root.join(format!("Videos/{NAME}.mp4")));
        add(root, &name, None, 1);
        fs::write(&avi, long_sample(300)).unwrap();
        let start = root.join("start.avi");
        fs::write(&start, long_sample(2)).unwrap();
        avi::convert(&start, &hash_file(&avi).unwrap(), &video).unwrap();
        mark_old(&video);
        (name, video)
    }

    #[test]
    fn a_video_that_is_too_short_is_made_again_and_its_avi_stays_until_then() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let (name, video) = too_short(root);
        assert!(list(root).unwrap()[0].too_short);
        assert!(!remove(&name, root, &delete).unwrap());

        assert_eq!(remake(&name, root).unwrap(), Remade::Made);
        assert_eq!(frames(&video), 300);
        assert_eq!(fs::read_dir(root.join("Videos")).unwrap().count(), 1);
        assert_eq!(videos(root), [Some(format!("{NAME}.mp4"))]);
        assert!(!list(root).unwrap()[0].too_short);
        assert_eq!(remake(&name, root).unwrap(), Remade::NotNeeded);
        assert!(remove(&name, root, &delete).unwrap());
    }

    #[test]
    fn a_whole_video_from_the_old_version_is_not_too_short() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let (name, video) = too_short(root);
        remake(&name, root).unwrap();
        mark_old(&video);
        assert!(!list(root).unwrap()[0].too_short);
        assert!(!looks_too_short(74_470_000, 74_614_732));
        assert!(looks_too_short(73_000_000, 74_614_732));
    }

    #[test]
    fn an_old_video_stays_if_a_new_one_cannot_be_made() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let (name, video) = too_short(root);
        let avi = root.join(AVI_FOLDER).join(&name);
        fs::write(&avi, b"damaged").unwrap();
        let start = root.join("start.avi");
        fs::remove_file(&video).unwrap();
        avi::convert(&start, &hash_file(&avi).unwrap(), &video).unwrap();
        mark_old(&video);
        let before = fs::read(&video).unwrap();
        assert!(matches!(remake(&name, root).unwrap(), Remade::Unusable(_)));
        assert_eq!(fs::read(&video).unwrap(), before);
        assert_eq!(fs::read_dir(root.join("Videos")).unwrap().count(), 1);
    }

    #[test]
    fn the_log_says_which_videos_failed_and_why() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let good = format!("{NAME}.avi");
        add(root, &good, None, 1);
        fs::write(root.join(AVI_FOLDER).join("bad.avi"), b"damaged").unwrap();

        let made = remake_and_log(&good, root).unwrap();
        assert_eq!((made.outcome, &made.reason), ("made", &None));
        let bad = remake_and_log("bad.avi", root).unwrap();
        assert_eq!(bad.outcome, "unusable");
        let reason = bad.reason.unwrap();
        assert!(reason.starts_with("This AVI can't be converted: "), "{reason}");

        let path = bad.log_path.unwrap();
        assert_eq!(Some(&path), made.log_path.as_ref());
        assert_eq!(path.parent(), Some(root.join(".logs").as_path()));
        let log = fs::read_to_string(path).unwrap();
        let lines: Vec<_> = log.lines().collect();
        assert_eq!(lines.len(), 2, "{log}");
        assert!(lines[0].ends_with(&format!("[INFO] {good}: video made")), "{log}");
        assert!(lines[1].ends_with(&format!("[ERROR] bad.avi: {reason}")), "{log}");
    }

    #[test]
    fn the_log_has_other_errors_too() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let name = format!("{NAME}.avi");
        add(root, &name, None, 1);
        fs::remove_dir(root.join("Videos")).unwrap();
        fs::write(root.join("Videos"), b"not a folder").unwrap();
        let report = remake_and_log(&name, root).unwrap();
        assert_eq!(report.outcome, "failed");
        let log = fs::read_to_string(report.log_path.unwrap()).unwrap();
        assert!(log.contains(&report.reason.unwrap()), "{log}");
    }

    #[test]
    fn a_log_that_cannot_be_written_does_not_stop_the_video() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let name = format!("{NAME}.avi");
        add(root, &name, None, 1);
        fs::write(root.join(".logs"), b"not a folder").unwrap();
        let report = remake_and_log(&name, root).unwrap();
        assert_eq!((report.outcome, report.log_path), ("made", None));
    }

    #[test]
    fn an_avi_without_a_video_gets_one_beside_another_of_the_same_name() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        add(root, &format!("{NAME}.avi"), None, 1);
        let other = root.join(format!("Videos/{NAME}.mp4"));
        fs::write(&other, b"made with ffmpeg").unwrap();
        assert_eq!(remake(&format!("{NAME}.avi"), root).unwrap(), Remade::Made);
        assert_eq!(fs::read(&other).unwrap(), b"made with ffmpeg");
        assert_eq!(videos(root), [Some(format!("{NAME}_1.mp4"))]);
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
