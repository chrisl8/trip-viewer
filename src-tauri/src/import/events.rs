//! Picks what an "Only import events" import takes from a card: every event,
//! and the ordinary clips just before and after it.
//!
//! Nothing here can lose a clip by itself, because an import only ever deletes
//! what it copied. But the camera records over what stays on the card, so when
//! in doubt this takes more, not less.

use crate::import::logger::ImportLogger;
use crate::import::types::FileEntry;
use crate::scan::grouping::{self, GroupingInput};
use crate::scan::naming::{self, CameraKind, ParsedName};
use chrono::Duration;
use std::collections::HashSet;
use std::path::Path;

/// How far apart an event and the clip before or after it may start. Clips
/// can be up to 10 minutes long (a VIOFO setting), so with a shorter limit
/// the clip that led up to an event could stay on the card.
const MAX_GAP_MINUTES: i64 = 11;

/// What to import, and what stays on the card.
pub(crate) struct Selection {
    pub selected: Vec<FileEntry>,
    pub clips_left: u32,
    pub photos_left: u32,
}

/// Recognize clips using the same relative-path context that import uses to
/// preserve protected recordings. GM records AVI originals, which the normal
/// video parser deliberately doesn't read.
fn parse_clip(rel_path: &str) -> Option<ParsedName> {
    let path = Path::new(rel_path);
    naming::parse_path(path)
        .ok()
        .or_else(|| naming::parse_avi(path.file_name()?.to_str()?))
}

fn is_photo(rel_path: &str) -> bool {
    let ext = Path::new(rel_path).extension().map(|e| e.to_string_lossy().to_lowercase());
    matches!(ext.as_deref(), Some("jpg" | "jpeg" | "png"))
}

/// Select events, and the nearest ordinary recordings of the same camera kind
/// before and after each. All channels of a selected recording are kept
/// together, by the same rules that the library uses to show them together.
/// Files that aren't selected are neither copied nor deleted from the card.
pub(crate) fn select_events(manifest: Vec<FileEntry>, logger: &mut ImportLogger) -> Selection {
    let parsed: Vec<Option<ParsedName>> =
        manifest.iter().map(|entry| parse_clip(&entry.rel_path)).collect();
    let clips = manifest.iter().zip(&parsed).filter_map(|(entry, parsed)| {
        Some(GroupingInput { path: entry.rel_path.clone().into(), parsed: parsed.clone()? })
    });
    let trips = grouping::group(clips.collect(), grouping::DEFAULT_TRIP_GAP_SECONDS, Path::new(""));
    let mut recordings: Vec<_> = trips.trips.into_iter().flat_map(|t| t.segments).collect();
    recordings.sort_by_key(|r| r.start_time);

    let mut keep = vec![false; recordings.len()];
    for (i, event) in recordings.iter().enumerate().filter(|(_, r)| r.is_event) {
        keep[i] = true;
        let ordinary = |kind: CameraKind| {
            recordings
                .iter()
                .enumerate()
                .filter(move |(_, r)| !r.is_event && r.camera_kind == kind)
        };
        // Other events in between don't count, so a burst of events still
        // gets the footage before and after it.
        let before = ordinary(event.camera_kind)
            .map(|(_, r)| r.start_time)
            .rfind(|start| *start < event.start_time);
        let after = ordinary(event.camera_kind)
            .map(|(_, r)| r.start_time)
            .find(|start| *start > event.start_time);
        for start in [before, after].into_iter().flatten() {
            let gap = (start - event.start_time).abs();
            if gap > Duration::minutes(MAX_GAP_MINUTES) {
                continue;
            }
            // Recordings that start at the same time are equally near.
            for (j, _) in ordinary(event.camera_kind).filter(|(_, r)| r.start_time == start) {
                keep[j] = true;
            }
        }
    }

    // Go back to the files by key, not by the grouped paths: grouping shows
    // only one of two files that claim to be the same camera's clip.
    let kept_paths: HashSet<&str> = recordings
        .iter()
        .zip(&keep)
        .filter(|(_, keep)| **keep)
        .flat_map(|(r, _)| r.channels.iter().map(|c| c.file_path.as_str()))
        .collect();
    let kept_keys: HashSet<&str> = manifest
        .iter()
        .zip(&parsed)
        .filter(|(entry, _)| kept_paths.contains(entry.rel_path.as_str()))
        .filter_map(|(_, parsed)| Some(parsed.as_ref()?.group_key.as_str()))
        .collect();

    let mut selection = Selection { selected: Vec::new(), clips_left: 0, photos_left: 0 };
    for (entry, parsed) in manifest.into_iter().zip(&parsed) {
        if parsed.as_ref().is_some_and(|p| kept_keys.contains(p.group_key.as_str())) {
            selection.selected.push(entry);
        } else if is_photo(&entry.rel_path) {
            selection.photos_left += 1;
        } else {
            selection.clips_left += 1;
        }
    }
    logger.info(&format!(
        "Events only: importing {} files from {} events and the clips around them; \
         {} clips and {} photos stay on the card",
        selection.selected.len(),
        recordings.iter().filter(|r| r.is_event).count(),
        selection.clips_left,
        selection.photos_left,
    ));
    selection
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    // Build a temporary card and use the same file listing as an SD import.
    fn card(files: &[&str]) -> tempfile::TempDir {
        let dir = tempfile::tempdir().unwrap();
        for file in files {
            let path = dir.path().join(file);
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(path, b"data").unwrap();
        }
        dir
    }

    fn normalized(path: &str) -> String {
        path.replace('\\', "/")
    }

    fn select(files: &[&str]) -> Vec<String> {
        let card = card(files);
        let logs = tempfile::tempdir().unwrap();
        let mut logger = ImportLogger::new(logs.path()).unwrap();
        let manifest = super::super::stage::list_for_event_tests(card.path());
        let mut names: Vec<String> = select_events(manifest, &mut logger)
            .selected
            .into_iter()
            .map(|e| normalized(&e.rel_path))
            .collect();
        names.sort();
        names
    }

    fn check(files: &[&str], expected: &[&str]) {
        let mut expected: Vec<String> = expected.iter().map(|s| s.to_string()).collect();
        expected.sort();
        assert_eq!(select(files), expected);
    }

    #[test]
    fn wolfbox_events_include_all_channels_and_the_clips_around_them() {
        let selected = [
            "front_norm/2026_03_15_120100_00_F.MP4",
            "rear_norm/2026_03_15_120100_00_R.MP4",
            "front_emer/2026_03_15_120200_02_F.MP4",
            "rear_emer/2026_03_15_120200_02_R.MP4",
            "front_norm/2026_03_15_120300_00_F.MP4",
            "rear_norm/2026_03_15_120300_00_R.MP4",
        ];
        let mut files = selected.to_vec();
        files.extend([
            "front_norm/2026_03_15_120000_00_F.MP4",
            "front_norm/2026_03_15_120400_00_F.MP4",
        ]);
        check(&files, &selected);
    }

    #[test]
    fn thinkware_imports_events_but_not_ordinary_manual_recordings() {
        check(
            &[
                "cont_rec/REC_2026_03_06_07_24_00_F.MP4",
                "cont_rec/REC_2026_03_06_07_24_00_R.MP4",
                "evt_rec/EVT_2026_03_06_07_25_00_F.MP4",
                "cont_rec/REC_2026_03_06_07_26_00_F.MP4",
                "manual_rec/MAN_2026_03_06_07_26_30_F.MP4",
                "cont_rec/REC_20260306_072700_F.MP4",
                "evt_rec/EVT_20260306_072800_F.MP4",
                "evt_rec/EVT_20260306_072800_R.MP4",
            ],
            &[
                "cont_rec/REC_2026_03_06_07_26_00_F.MP4",
                "cont_rec/REC_2026_03_06_07_24_00_F.MP4",
                "cont_rec/REC_2026_03_06_07_24_00_R.MP4",
                "evt_rec/EVT_2026_03_06_07_25_00_F.MP4",
                "cont_rec/REC_20260306_072700_F.MP4",
                "evt_rec/EVT_20260306_072800_F.MP4",
                "evt_rec/EVT_20260306_072800_R.MP4",
            ],
        );
    }

    #[test]
    fn mai70_event_burst_includes_the_clips_before_and_after_the_burst() {
        check(
            &[
                "Normal/Front/NO20260529-195200-000000F.MP4",
                "Normal/Front/NO20260529-195300-000001F.MP4",
                "Normal/Back/NO20260529-195300-000001B.MP4",
                "Event/Front/EV20260529-195756-000002F.MP4",
                "Event/Rear/EV20260529-195756-000002R.MP4",
                "Event/Front/EV20260529-195806-000003F.MP4",
                "Event/Front/EV20260529-195816-000004F.MP4",
                "Normal/Front/NO20260529-195900-000005F.MP4",
                "Lapse/Front/LA20260529-200911-000006F.MP4",
            ],
            &[
                "Normal/Front/NO20260529-195300-000001F.MP4",
                "Normal/Back/NO20260529-195300-000001B.MP4",
                "Event/Front/EV20260529-195756-000002F.MP4",
                "Event/Rear/EV20260529-195756-000002R.MP4",
                "Event/Front/EV20260529-195806-000003F.MP4",
                "Event/Front/EV20260529-195816-000004F.MP4",
                "Normal/Front/NO20260529-195900-000005F.MP4",
            ],
        );
    }

    #[test]
    fn viofo_detects_protected_events_from_the_ro_folder() {
        check(
            &[
                "DCIM/MOVIE/2025_0706_201000_001F.MP4",
                "DCIM/RO/2025_0706_201100_001F.MP4",
                "DCIM/RO/2025_0706_201100_002R.MP4",
                "DCIM/MOVIE/2025_0706_201200_002PF.MP4",
                "DCIM/RO/2025_0706_201300_003PR.MP4",
                "DCIM/ROAD/2025_0706_201400_004F.MP4",
            ],
            &[
                "DCIM/MOVIE/2025_0706_201000_001F.MP4",
                "DCIM/RO/2025_0706_201100_001F.MP4",
                "DCIM/RO/2025_0706_201100_002R.MP4",
                "DCIM/MOVIE/2025_0706_201200_002PF.MP4",
                "DCIM/RO/2025_0706_201300_003PR.MP4",
                "DCIM/ROAD/2025_0706_201400_004F.MP4",
            ],
        );
    }

    #[test]
    fn viofo_cameras_named_5_seconds_apart_are_imported_together() {
        let selected = [
            "DCIM/MOVIE/2025_0706_201000_001F.MP4",
            "DCIM/MOVIE/2025_0706_201005_002R.MP4",
            "DCIM/RO/2025_0706_201300_003F.MP4",
            "DCIM/RO/2025_0706_201305_004R.MP4",
            "DCIM/MOVIE/2025_0706_201600_005F.MP4",
            "DCIM/MOVIE/2025_0706_201605_006R.MP4",
        ];
        let mut files = selected.to_vec();
        files.push("DCIM/MOVIE/2025_0706_201900_007F.MP4");
        check(&files, &selected);
    }

    #[test]
    fn gm_avi_and_mp4_events_include_protected_parking_events() {
        check(
            &[
                "00001_20250603T140000_FR_NRML_NP.avi",
                "00002_20250603T140500_FR_NRML_PR.avi",
                "00002_20250603T140500_RR_NRML_PR.avi",
                "00003_20250603T141000_FR_SECY_NP.avi",
                "00004_20250603T141500_FR_THFT_PR.mp4",
                "00005_20250603T142000_FR_NRML_NP.mp4",
                "00006_20250603T142500_FR_NRML_NP.mp4",
            ],
            &[
                "00001_20250603T140000_FR_NRML_NP.avi",
                "00002_20250603T140500_FR_NRML_PR.avi",
                "00002_20250603T140500_RR_NRML_PR.avi",
                "00003_20250603T141000_FR_SECY_NP.avi",
                "00004_20250603T141500_FR_THFT_PR.mp4",
                "00005_20250603T142000_FR_NRML_NP.mp4",
            ],
        );
    }

    #[test]
    fn cameras_without_event_markers_import_nothing_in_events_only_mode() {
        // These parsers don't identify events, so none of their files are selected.
        check(
            &[
                "FILE200101-120000-000001F.MP4",
                "20260830154425_000001F.MP4",
                "sample_2020_01_01_120000_1.MP4",
                "front_photo/photo.jpg",
                "unknown.MP4",
            ],
            &[],
        );
    }

    #[test]
    fn neighbours_come_from_the_same_camera_kind() {
        check(
            &[
                "EV20260529-120000-000001F.MP4",
                "NO20260529-120000-000002F.MP4",
                "2026_05_29_120030_00_F.MP4",
                "EV20260529-120100-000003F.MP4",
                "NO20260529-120200-000004F.MP4",
                "NO20260529-120300-000005F.MP4",
            ],
            &[
                "NO20260529-120200-000004F.MP4",
                "EV20260529-120000-000001F.MP4",
                "NO20260529-120000-000002F.MP4",
                "EV20260529-120100-000003F.MP4",
            ],
        );
    }

    #[test]
    fn first_event_without_a_preceding_clip_is_still_imported() {
        check(
            &[
                "EV20260529-120000-000001F.MP4",
                "NO20260529-120100-000002F.MP4",
            ],
            &["EV20260529-120000-000001F.MP4", "NO20260529-120100-000002F.MP4"],
        );
    }

    /// Names from a real card: its cameras start up to a second apart.
    #[test]
    fn cameras_that_start_a_second_apart_stay_together() {
        let clips = [
            "2026_12_25_151828_02_F.MP4",
            "2026_12_25_151828_02_I.MP4",
            "2026_12_25_151829_02_R.MP4",
            "2026_12_25_151932_00_F.MP4",
            "2026_12_25_151932_00_I.MP4",
            "2026_12_25_151933_00_R.MP4",
            "2026_12_25_152232_02_F.MP4",
            "2026_12_25_152232_02_I.MP4",
            "2026_12_25_152233_02_R.MP4",
        ];
        check(&clips, &clips);
        check(&clips[3..], &clips[3..]); // as the clip before
        check(&clips[..6], &clips[..6]); // as the clip after
    }

    #[test]
    fn clips_long_before_or_after_an_event_stay_on_the_card() {
        check(
            &[
                "2026_03_15_114800_00_F.MP4",
                "2026_03_15_120000_02_F.MP4",
                "2026_03_15_121200_00_F.MP4",
            ],
            &["2026_03_15_120000_02_F.MP4"],
        );
        let ten_minute_clips = [
            "2025_0706_120000_001F.MP4",
            "RO/2025_0706_121000_002F.MP4",
            "2025_0706_122000_003F.MP4",
        ];
        check(&ten_minute_clips, &ten_minute_clips);
    }

    /// Two folders can hold a clip of the same name. The library shows one of
    /// them, but both have to be imported.
    #[test]
    fn both_files_of_the_same_name_are_taken() {
        let files = ["a/2026_03_15_120000_02_F.MP4", "b/2026_03_15_120000_02_F.MP4"];
        check(&files, &files);
    }

    #[test]
    fn what_stays_on_the_card_is_counted() {
        let card = card(&[
            "front_emer/2026_03_15_120000_02_F.MP4",
            "front_norm/2026_03_15_130000_00_F.MP4",
            "front_norm/2026_03_15_130300_00_F.MP4",
            "front_photo/2026_03_15_130000_00_F.JPG",
            "unknown.MP4",
            "settings.cfg",
        ]);
        let logs = tempfile::tempdir().unwrap();
        let mut logger = ImportLogger::new(logs.path()).unwrap();
        let manifest = super::super::stage::list_for_event_tests(card.path());
        let selection = select_events(manifest, &mut logger);
        assert_eq!(selection.selected.len(), 1);
        assert_eq!((selection.clips_left, selection.photos_left), (3, 1));
    }

    #[test]
    fn wiping_deletes_only_selected_copied_files() {
        let selected = [
            "Normal/Front/NO20260529-120000-000001F.MP4",
            "Event/Front/EV20260529-120100-000002F.MP4",
            "Normal/Front/NO20260529-120200-000003F.MP4",
        ];
        let unselected = [
            "Normal/Front/NO20260529-110000-000000F.MP4",
            "Normal/Front/NO20260529-120300-000004F.MP4",
            "photo/picture.jpg",
            "unknown.MP4",
            "GPSData000001.txt",
            "SETTING/user.cfg",
        ];
        let files: Vec<&str> = selected.iter().chain(unselected.iter()).copied().collect();
        let card = card(&files);
        let staging = tempfile::tempdir().unwrap();
        let logs = tempfile::tempdir().unwrap();
        let mut logger = ImportLogger::new(logs.path()).unwrap();

        // List, filter, copy and verify, then wipe exactly as an SD import does.
        let manifest = super::super::stage::list_for_event_tests(card.path());
        let manifest = select_events(manifest, &mut logger).selected;
        let copied = super::super::stage::copy_for_event_tests(
            card.path(),
            staging.path(),
            manifest,
            &mut logger,
        );
        assert_eq!(copied.len(), selected.len());
        assert!(super::super::wipe::delete_for_event_tests(card.path(), &copied, &mut logger).is_empty());
        for file in selected {
            assert!(!card.path().join(file).exists(), "{file} was imported");
            assert!(staging.path().join(file).exists(), "{file} must be copied");
        }
        for file in unselected {
            assert_eq!(
                fs::read(card.path().join(file)).unwrap(),
                b"data",
                "{file} must stay"
            );
            assert!(
                !staging.path().join(file).exists(),
                "{file} must not be copied"
            );
        }
    }

    #[test]
    fn no_events_means_nothing_is_wiped() {
        let files = [
            "Normal/Front/NO20260529-120000-000001F.MP4",
            "Normal/Rear/NO20260529-120000-000001R.MP4",
        ];
        let card = card(&files);
        let logs = tempfile::tempdir().unwrap();
        let mut logger = ImportLogger::new(logs.path()).unwrap();
        let manifest = super::super::stage::list_for_event_tests(card.path());
        let manifest = select_events(manifest, &mut logger).selected;
        assert!(manifest.is_empty());
        assert!(super::super::wipe::delete_for_event_tests(card.path(), &manifest, &mut logger).is_empty());
        for file in files {
            assert!(card.path().join(file).exists());
        }
    }
}
