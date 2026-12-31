use crate::import::logger::ImportLogger;
use crate::import::types::FileEntry;
use crate::scan::naming::{self, CameraKind, EventMode, ParsedName};
use chrono::NaiveDateTime;
use std::collections::{HashMap, HashSet};
use std::path::Path;

struct Segment {
    start: NaiveDateTime,
    camera: CameraKind,
    is_event: bool,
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

/// Select events and the nearest earlier non-event recording from the same
/// camera kind. All channels of a selected recording are kept together.
/// Files removed from this manifest are neither copied nor deleted from the card.
pub(crate) fn filter_to_events(
    manifest: Vec<FileEntry>,
    logger: &mut ImportLogger,
) -> Vec<FileEntry> {
    let parsed: Vec<Option<ParsedName>> = manifest
        .iter()
        .map(|entry| parse_clip(&entry.rel_path))
        .collect();

    let mut segments: HashMap<&str, Segment> = HashMap::new();
    for clip in parsed.iter().flatten() {
        // Match the library's event classification, including protected parking events.
        let is_event = matches!(clip.event_mode, EventMode::Event | EventMode::ParkingEvent);
        segments
            .entry(clip.group_key.as_str())
            .and_modify(|segment| {
                // Include the whole recording if any channel marks it as an event.
                segment.is_event |= is_event;
                segment.start = segment.start.min(clip.start_time);
            })
            .or_insert(Segment {
                start: clip.start_time,
                camera: clip.camera_kind,
                is_event,
            });
    }

    let mut ordered: Vec<(&str, &Segment)> = segments
        .iter()
        .map(|(key, segment)| (*key, segment))
        .collect();
    ordered.sort_unstable_by(|a, b| a.1.start.cmp(&b.1.start).then_with(|| a.0.cmp(b.0)));

    let mut keep: HashSet<&str> = HashSet::new();
    // Latest earlier non-event recordings for each camera kind.
    let mut previous: Vec<(CameraKind, NaiveDateTime, Vec<&str>)> = Vec::new();
    let mut index = 0;
    while index < ordered.len() {
        let start = ordered[index].1.start;
        let mut end = index + 1;
        while end < ordered.len() && ordered[end].1.start == start {
            end += 1;
        }
        let same_time = &ordered[index..end];

        // Process all events at this time before recording any non-event clips
        // at the same time: the lead-in must be strictly earlier.
        for (key, segment) in same_time {
            if !segment.is_event {
                continue;
            }
            keep.insert(key);
            if let Some((_, previous_start, keys)) = previous
                .iter()
                .find(|(camera, _, _)| *camera == segment.camera)
            {
                // Events don't replace the previous non-event recording, so a
                // burst of consecutive events still gets the footage before it.
                keep.extend(keys.iter().copied());
                logger.info(&format!(
                    "Events-only: event {key} — lead-in {} ({}s earlier)",
                    keys.join(", "),
                    (segment.start - *previous_start).num_seconds()
                ));
            } else {
                logger.info(&format!(
                    "Events-only: event {key} has no earlier non-event clip; copying the event alone"
                ));
            }
        }

        for (key, segment) in same_time {
            if segment.is_event {
                continue;
            }
            if let Some((_, previous_start, keys)) = previous
                .iter_mut()
                .find(|(camera, _, _)| *camera == segment.camera)
            {
                if *previous_start != start {
                    // Keep every non-event recording at the latest timestamp;
                    // none of them is more recent than the others.
                    keys.clear();
                    *previous_start = start;
                }
                keys.push(key);
            } else {
                previous.push((segment.camera, start, vec![key]));
            }
        }
        index = end;
    }

    let before = manifest.len();
    let selected: Vec<bool> = parsed
        .iter()
        .map(|clip| {
            clip.as_ref()
                .is_some_and(|clip| keep.contains(clip.group_key.as_str()))
        })
        .collect();
    let mut selected = selected.into_iter();
    // Preserve the original order. Unrecognized footage and photos stay on the card.
    let filtered: Vec<FileEntry> = manifest
        .into_iter()
        .filter(|_| selected.next().unwrap_or(false))
        .collect();
    logger.info(&format!(
        "Events-only: selected {} of {} footage files; leaving the rest on the card",
        filtered.len(),
        before
    ));
    filtered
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
        let mut names: Vec<String> = filter_to_events(manifest, &mut logger)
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
    fn wolfbox_events_include_all_channels_and_the_preceding_clip() {
        let selected = [
            "front_norm/2026_03_15_120100_00_F.MP4",
            "rear_norm/2026_03_15_120100_00_R.MP4",
            "front_emer/2026_03_15_120200_02_F.MP4",
            "rear_emer/2026_03_15_120200_02_R.MP4",
        ];
        let mut files = selected.to_vec();
        files.extend([
            "front_norm/2026_03_15_120000_00_F.MP4",
            "front_norm/2026_03_15_120300_00_F.MP4",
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
                "manual_rec/MAN_2026_03_06_07_26_00_F.MP4",
                "cont_rec/REC_20260306_072700_F.MP4",
                "evt_rec/EVT_20260306_072800_F.MP4",
                "evt_rec/EVT_20260306_072800_R.MP4",
            ],
            &[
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
    fn mai70_event_burst_includes_the_normal_clip_before_the_burst() {
        check(
            &[
                "Normal/Front/NO20260529-195200-000000F.MP4",
                "Normal/Front/NO20260529-195300-000001F.MP4",
                "Normal/Back/NO20260529-195300-000001B.MP4",
                "Event/Front/EV20260529-195756-000002F.MP4",
                "Event/Rear/EV20260529-195756-000002R.MP4",
                "Event/Front/EV20260529-195806-000003F.MP4",
                "Event/Front/EV20260529-195816-000004F.MP4",
                "Lapse/Front/LA20260529-200911-000005F.MP4",
            ],
            &[
                "Normal/Front/NO20260529-195300-000001F.MP4",
                "Normal/Back/NO20260529-195300-000001B.MP4",
                "Event/Front/EV20260529-195756-000002F.MP4",
                "Event/Rear/EV20260529-195756-000002R.MP4",
                "Event/Front/EV20260529-195806-000003F.MP4",
                "Event/Front/EV20260529-195816-000004F.MP4",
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
            ],
        );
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
            ],
            &[
                "00001_20250603T140000_FR_NRML_NP.avi",
                "00002_20250603T140500_FR_NRML_PR.avi",
                "00002_20250603T140500_RR_NRML_PR.avi",
                "00003_20250603T141000_FR_SECY_NP.avi",
                "00004_20250603T141500_FR_THFT_PR.mp4",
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
    fn lead_in_must_be_strictly_earlier_and_from_the_same_camera_kind() {
        check(
            &[
                "EV20260529-120000-000001F.MP4",
                "NO20260529-120000-000002F.MP4",
                "2026_05_29_120030_00_F.MP4",
                "EV20260529-120100-000003F.MP4",
                "NO20260529-120200-000004F.MP4",
            ],
            &[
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
            &["EV20260529-120000-000001F.MP4"],
        );
    }

    #[test]
    fn wiping_deletes_only_selected_copied_files() {
        let selected = [
            "Normal/Front/NO20260529-120000-000001F.MP4",
            "Event/Front/EV20260529-120100-000002F.MP4",
        ];
        let unselected = [
            "Normal/Front/NO20260529-110000-000000F.MP4",
            "Normal/Front/NO20260529-120200-000003F.MP4",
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
        let manifest = filter_to_events(manifest, &mut logger);
        let copied = super::super::stage::copy_for_event_tests(
            card.path(),
            staging.path(),
            manifest,
            &mut logger,
        );
        assert_eq!(copied.len(), selected.len());
        assert_eq!(
            super::super::wipe::delete_for_event_tests(card.path(), &copied, &mut logger),
            0
        );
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
        let manifest = filter_to_events(manifest, &mut logger);
        assert!(manifest.is_empty());
        assert_eq!(
            super::super::wipe::delete_for_event_tests(card.path(), &manifest, &mut logger),
            0
        );
        for file in files {
            assert!(card.path().join(file).exists());
        }
    }
}
