//! Filename parsing with auto-detection across multiple dashcam formats.
//!
//! We try each parser in order (Wolf Box G930 → Wolf Box → Thinkware → Miltona → 70mai → VIOFO → Wolfcam → GM → Generic4Channel)
//! and use the first one that recognizes the filename. This lets the app
//! accept footage from any supported dashcam without the user having to
//! configure anything or rename files.

use crate::error::AppError;
use crate::model::{
    LABEL_FRONT, LABEL_INTERIOR, LABEL_LEFT_MIRROR, LABEL_REAR, LABEL_RIGHT_MIRROR,
};
use chrono::NaiveDateTime;
use serde::{Deserialize, Serialize};
use std::path::Path;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EventMode {
    Normal,
    Event,
    Parking,
    ParkingEvent,
    Other(u8),
}

/// Which dashcam produced a file. Derived from the filename shape by the
/// parser that matched. Flows through to `Segment` so the frontend can
/// make brand-aware decisions (notably: hide the map panel for cameras
/// that don't record GPS).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum CameraKind {
    WolfBox,
    Thinkware,
    Miltona,
    /// 70mai (4K T800 and likely other models using the same `NO…`/`EV…`
    /// naming). Serialized as `"mai70"`. Also accepts the legacy `"seventyMai"`
    /// name from older fork data, without ever writing that name back.
    #[serde(alias = "seventyMai")]
    Mai70,
    /// VIOFO / Novatek files, serialized as `"viofo"`.
    Viofo,
    /// GM Surround Vision Recorder, serialized as `"gm"`.
    Gm,
    Generic,
}

impl CameraKind {
    /// Do this camera's filenames or folders tell which clips are events?
    /// Spelled out for every camera, because an events-only import of a camera
    /// that doesn't would import nothing.
    pub fn marks_events(self) -> bool {
        match self {
            CameraKind::WolfBox
            | CameraKind::Thinkware
            | CameraKind::Mai70
            | CameraKind::Viofo
            | CameraKind::Gm => true,
            CameraKind::Miltona | CameraKind::Generic => false,
        }
    }

    /// Does this camera record GPS data we know how to decode? Used to
    /// decide whether to render the map panel or collapse it with a caption.
    ///
    /// Thinkware is `false` here because only some models record GPS. The
    /// scanner turns it on for each clip that has it (see `gps/thinkware.rs`).
    pub fn gps_supported(self) -> bool {
        match self {
            CameraKind::WolfBox => true,
            CameraKind::Miltona => true,
            CameraKind::Thinkware => false,
            // 70mai: GPS decoded from the per-frame telemetry track
            // (see `gps/mai70.rs`).
            CameraKind::Mai70 => true,
            CameraKind::Viofo => true,
            // No GPS in the files (checked on a 2023 Escalade).
            CameraKind::Gm => false,
            // Unknown cameras: optimistically try — we'll get empty points
            // if there's nothing to extract and the UI will show "No GPS data"
            // (which correctly reflects our uncertainty).
            CameraKind::Generic => true,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ParsedName {
    pub start_time: NaiveDateTime,
    pub event_mode: EventMode,
    /// Free-form channel label ("Front", "Rear", "Channel A", etc.).
    pub channel_label: String,
    /// All channels of the same segment share this key. Used for grouping.
    pub group_key: String,
    /// Which dashcam brand matched this file.
    pub camera_kind: CameraKind,
}

/// A filename-format recognizer. Each parser knows one vendor's convention
/// (or a generic fallback). Returns `None` if the filename doesn't match
/// this format.
trait FilenameParser: Send + Sync {
    fn parse(&self, filename: &str) -> Option<ParsedName>;
}

/// Try each parser in order. The first one to match wins.
/// Returns `Err(InvalidFilename)` if no parser matches.
pub fn parse(filename: &str) -> Result<ParsedName, AppError> {
    // First, because `…_F_1.MP4` also looks like a generic camera's channel 1.
    if let Some((original, copy)) = split_copy_number(filename) {
        if let Ok(mut parsed) = parse_original(&original) {
            // A different recording from the original, so its own segment.
            parsed.group_key.push_str(&format!(":copy{copy}"));
            return Ok(parsed);
        }
    }
    parse_original(filename)
}

/// Split the number an import adds when a different file already has the name:
/// `NO…F_1.MP4` → (`NO…F.MP4`, 1). Only goes by the shape, so a generic
/// camera's `…_1.MP4` splits too; check that the original name parses.
pub(crate) fn split_copy_number(filename: &str) -> Option<(String, u32)> {
    let (stem, ext) = filename.rsplit_once('.')?;
    let (original, number) = stem.rsplit_once('_')?;
    if number.starts_with('0') || !number.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    Some((format!("{original}.{ext}"), number.parse().ok()?))
}

/// Which import copy a clip is, or 0 for a clip with its own name.
pub(crate) fn copy_number(path: &std::path::Path) -> u32 {
    path.file_name()
        .and_then(|n| n.to_str())
        .and_then(split_copy_number)
        .filter(|(original, _)| parse_original(original).is_ok())
        .map_or(0, |(_, copy)| copy)
}

fn parse_original(filename: &str) -> Result<ParsedName, AppError> {
    for parser in parsers() {
        if let Some(p) = parser.parse(filename) {
            return Ok(p);
        }
    }
    Err(AppError::InvalidFilename(filename.into()))
}

fn parsers() -> Vec<Box<dyn FilenameParser>> {
    // Order matters: put the most specific formats first, most generic last.
    // Wolf Box, Thinkware, and Miltona all have very distinct shapes so they
    // can't conflict; the generic 4-channel parser runs last so it only
    // catches leftovers.
    vec![
        Box::new(WolfBoxG930Parser),
        Box::new(WolfBoxParser),
        Box::new(ThinkwareParser),
        Box::new(MiltonaParser),
        Box::new(Mai70Parser),
        Box::new(ViofoParser),
        Box::new(WolfcamParser),
        Box::new(GmParser),
        Box::new(Generic4ChannelParser),
    ]
}

/// Strip a recognized video extension (`.mp4` / `.MP4` / `.mov` / `.MOV`)
/// and return the stem. Returns `None` if the extension isn't one we accept.
fn strip_video_ext(filename: &str) -> Option<&str> {
    for ext in [".MP4", ".mp4", ".MOV", ".mov"] {
        if let Some(stem) = filename.strip_suffix(ext) {
            return Some(stem);
        }
    }
    None
}

/// Is this a clip from a Wolf Box G930? It shares `CameraKind::WolfBox` but
/// stores GPS differently (see `gps/g930.rs`).
pub fn is_g930(clip: &Path) -> bool {
    let matches = |name: &str| WolfBoxG930Parser.parse(name).is_some();
    clip.file_name().and_then(|name| name.to_str()).is_some_and(|name| {
        matches(name) || split_copy_number(name).is_some_and(|(original, _)| matches(&original))
    })
}

// ── Wolf Box ────────────────────────────────────────────────────────────────
//
// Format: `YYYY_MM_DD_HHMMSS_EE_C.MP4`
// Example: `2026_03_15_173951_02_F.MP4`
//   EE = event code (00 = Normal, 02 = Event, other 2-digit values allowed)
//   C  = channel letter (F=Front, I=Interior, R=Rear)

struct WolfBoxParser;

impl FilenameParser for WolfBoxParser {
    fn parse(&self, filename: &str) -> Option<ParsedName> {
        let stem = strip_video_ext(filename)?;
        let parts: Vec<&str> = stem.split('_').collect();
        if parts.len() != 6 {
            return None;
        }

        let (year, month, day, hms, event_code, chan) =
            (parts[0], parts[1], parts[2], parts[3], parts[4], parts[5]);

        let dt_str = format!("{year}_{month}_{day}_{hms}");
        let start_time = NaiveDateTime::parse_from_str(&dt_str, "%Y_%m_%d_%H%M%S").ok()?;

        let event_mode = match event_code {
            "00" => EventMode::Normal,
            "02" => EventMode::Event,
            other => EventMode::Other(other.parse().ok()?),
        };

        let channel_label = match chan {
            "F" => LABEL_FRONT.to_string(),
            "I" => LABEL_INTERIOR.to_string(),
            "R" => LABEL_REAR.to_string(),
            _ => return None,
        };

        let group_key = format!("wb:{year}_{month}_{day}_{hms}_{event_code}");

        Some(ParsedName {
            start_time,
            event_mode,
            channel_label,
            group_key,
            camera_kind: CameraKind::WolfBox,
        })
    }
}

// ── Wolf Box G930 ───────────────────────────────────────────────────────────
//
// Format: `CHn-YYYYMMDD-HHMMSS.mp4`, with `[G]` at the end for g-sensor events
// Examples: `CH1-20261226-194319.mp4`, `CH2-20261223-080040[G].mp4`
//   CH1 = Front, CH2 = Rear

struct WolfBoxG930Parser;

impl FilenameParser for WolfBoxG930Parser {
    fn parse(&self, filename: &str) -> Option<ParsedName> {
        let stem = strip_video_ext(filename)?;
        let (stem, event_mode, event_code) = match stem.strip_suffix("[G]") {
            Some(stem) => (stem, EventMode::Event, "02"),
            None => (stem, EventMode::Normal, "00"),
        };
        let (channel, date_time) = stem.split_once('-')?;
        let channel_label = match channel {
            "CH1" => LABEL_FRONT,
            "CH2" => LABEL_REAR,
            _ => return None,
        };
        // chrono also accepts numbers without their leading zeros.
        if date_time.len() != 15 {
            return None;
        }
        let start_time = NaiveDateTime::parse_from_str(date_time, "%Y%m%d-%H%M%S").ok()?;

        Some(ParsedName {
            start_time,
            event_mode,
            channel_label: channel_label.to_string(),
            group_key: format!("wb:{}_{event_code}", start_time.format("%Y_%m_%d_%H%M%S")),
            camera_kind: CameraKind::WolfBox,
        })
    }
}

// ── Thinkware ───────────────────────────────────────────────────────────────
//
// Format: `XXX_YYYY_MM_DD_HH_MM_SS_C.MP4`
// Example: `REC_2026_03_06_07_25_52_F.MP4`
//   C = channel letter (F=Front, R=Rear; Thinkware F200 Pro is 2-channel)
//
// The U3000 Pro writes the date and time without inner underscores:
// `XXX_YYYYMMDD_HHMMSS_C.MP4`, e.g. `REC_20261003_102442_F.MP4` (issue #15).
// It can take a third camera. We haven't seen a name from one, so `I` for
// interior is a guess, accepted in the compact form only.
//
// Known 3-letter prefixes:
//   REC — continuous driving (cont_rec/ folder)
//   EVT — g-sensor event (evt_rec/ folder)
//   MAN — manual user-triggered (manual_rec/ folder)
//   Parking and motion-timelapse prefixes are unconfirmed. The filename
//   shape is distinctive enough that any 3-letter uppercase prefix is
//   safely assumed to be Thinkware; unknown prefixes default to Normal
//   event mode until we learn what Thinkware uses.

struct ThinkwareParser;

impl FilenameParser for ThinkwareParser {
    fn parse(&self, filename: &str) -> Option<ParsedName> {
        let stem = strip_video_ext(filename)?;
        let parts: Vec<&str> = stem.split('_').collect();
        let digits = |s: &str, len: usize| s.len() == len && s.bytes().all(|b| b.is_ascii_digit());
        // `date` is YYYYMMDD and `time` is HHMMSS for both shapes, so the
        // group key doesn't depend on which one the camera uses.
        let (prefix, date, time, chan, compact) = match parts.as_slice() {
            [prefix, year, month, day, hh, mm, ss, chan] => (
                *prefix,
                format!("{year}{month}{day}"),
                format!("{hh}{mm}{ss}"),
                *chan,
                false,
            ),
            [prefix, date, time, chan] => {
                (*prefix, date.to_string(), time.to_string(), *chan, true)
            }
            _ => return None,
        };
        if !digits(&date, 8) || !digits(&time, 6) {
            return None;
        }

        // Prefix must be 3 uppercase ASCII letters. This keeps us from
        // eagerly matching unrelated formats that happen to have 8 parts.
        if prefix.len() != 3 || !prefix.chars().all(|c| c.is_ascii_uppercase()) {
            return None;
        }

        let event_mode = match prefix {
            "EVT" => EventMode::Event,
            // REC, MAN, and unknown prefixes (parking, motion-timelapse)
            // all classified as Normal — not g-sensor incidents.
            _ => EventMode::Normal,
        };

        let start_time =
            NaiveDateTime::parse_from_str(&format!("{date}{time}"), "%Y%m%d%H%M%S").ok()?;

        let channel_label = match chan {
            "F" => LABEL_FRONT.to_string(),
            "R" => LABEL_REAR.to_string(),
            "I" if compact => LABEL_INTERIOR.to_string(),
            _ => return None,
        };

        let group_key = format!("tw:{date}_{time}_{prefix}");

        Some(ParsedName {
            start_time,
            event_mode,
            channel_label,
            group_key,
            camera_kind: CameraKind::Thinkware,
        })
    }
}

// ── Miltona ─────────────────────────────────────────────────────────────────
//
// Format: `FILE{YYMMDD}-{HHMMSS}-{SSSSSSS}{C}.MOV`
// Example: `FILE211202-151504-000406F.MOV`
//   YY = two-digit year (2000-based — the brand launched well after 2000)
//   SSSSSSS = 6-digit monotonic serial (disambiguates same-second clips)
//   C = channel letter (F observed; the MNCD60 is a single-channel dashcam
//       but we accept R/I defensively for hypothetical future dual-channel
//       variants)
//
// Container is QuickTime (.MOV) — the `mp4` crate handles it.

struct MiltonaParser;

impl FilenameParser for MiltonaParser {
    fn parse(&self, filename: &str) -> Option<ParsedName> {
        let stem = strip_video_ext(filename)?;
        // Must start with "FILE" and have three `-`-separated parts after it.
        let rest = stem.strip_prefix("FILE")?;
        let parts: Vec<&str> = rest.split('-').collect();
        if parts.len() != 3 {
            return None;
        }

        let date = parts[0];
        let time = parts[1];
        let tail = parts[2];

        // Date: 6 digits YYMMDD.
        if date.len() != 6 || !date.chars().all(|c| c.is_ascii_digit()) {
            return None;
        }
        // Time: 6 digits HHMMSS.
        if time.len() != 6 || !time.chars().all(|c| c.is_ascii_digit()) {
            return None;
        }
        // Tail: one or more digits + one channel letter.
        if tail.len() < 2 {
            return None;
        }
        let (serial, chan) = tail.split_at(tail.len() - 1);
        if serial.is_empty() || !serial.chars().all(|c| c.is_ascii_digit()) {
            return None;
        }

        // YY → 20YY. The brand's first firmware-dated recordings are from
        // ~2021; two-digit years won't wrap until 2100.
        let yy: i32 = date[0..2].parse().ok()?;
        let mo: u32 = date[2..4].parse().ok()?;
        let da: u32 = date[4..6].parse().ok()?;
        let hh: u32 = time[0..2].parse().ok()?;
        let mi: u32 = time[2..4].parse().ok()?;
        let se: u32 = time[4..6].parse().ok()?;

        let dt_str = format!(
            "{:04}-{:02}-{:02}T{:02}:{:02}:{:02}",
            2000 + yy,
            mo,
            da,
            hh,
            mi,
            se
        );
        let start_time = NaiveDateTime::parse_from_str(&dt_str, "%Y-%m-%dT%H:%M:%S").ok()?;

        let channel_label = match chan {
            "F" => LABEL_FRONT.to_string(),
            "R" => LABEL_REAR.to_string(),
            "I" => LABEL_INTERIOR.to_string(),
            _ => return None,
        };

        // Include the serial in the group_key so two clips at the exact same
        // second (hypothetical — Miltona writes one clip per ≥1-minute window)
        // don't collide. Different channels of the same recording share the
        // serial by design.
        let group_key = format!("mt:{date}_{time}_{serial}");

        Some(ParsedName {
            start_time,
            event_mode: EventMode::Normal,
            channel_label,
            group_key,
            camera_kind: CameraKind::Miltona,
        })
    }
}

// ── 70mai ───────────────────────────────────────────────────────────────────
//
// Format: `PPYYYYMMDD-HHMMSS-NNNNNNC.MP4`
// Example: `NO20261018-221543-000352F.MP4`
//   PP      = 2-letter recording type. `NO` = normal (seen on a 4K T800).
//             `EV` = event is assumed from 70mai's convention but not yet
//             confirmed against a real sample; any other prefix is treated
//             as Normal, like unknown Thinkware prefixes.
//   NNNNNN  = 6-digit counter shared by every channel of the same minute
//   C       = channel letter (F = Front, R or B = Rear, C = Cabin → Interior).
//             The T800 uses `R` for the rear camera, the A410 uses `B` (back).
//
// The T800 writes each channel to its own folder (`Front/`, `Rear/`,
// `Cabin/`), so one segment's files live in different directories. That is
// fine: the walker recurses and grouping uses only `group_key`, never the
// directory.

struct Mai70Parser;

impl FilenameParser for Mai70Parser {
    fn parse(&self, filename: &str) -> Option<ParsedName> {
        let stem = strip_video_ext(filename)?;
        let (prefix, rest) = stem.split_at_checked(2)?;
        if !prefix.chars().all(|c| c.is_ascii_uppercase()) {
            return None;
        }

        let parts: Vec<&str> = rest.split('-').collect();
        if parts.len() != 3 {
            return None;
        }
        let (date, time, tail) = (parts[0], parts[1], parts[2]);

        // Date: 8 digits YYYYMMDD. Time: 6 digits HHMMSS.
        if date.len() != 8 || !date.chars().all(|c| c.is_ascii_digit()) {
            return None;
        }
        if time.len() != 6 || !time.chars().all(|c| c.is_ascii_digit()) {
            return None;
        }
        // Tail: digits + one channel letter.
        if tail.len() < 2 || !tail.is_char_boundary(tail.len() - 1) {
            return None;
        }
        let (serial, chan) = tail.split_at(tail.len() - 1);
        if !serial.chars().all(|c| c.is_ascii_digit()) {
            return None;
        }

        let start_time =
            NaiveDateTime::parse_from_str(&format!("{date}{time}"), "%Y%m%d%H%M%S").ok()?;

        let channel_label = match chan {
            "F" => LABEL_FRONT.to_string(),
            "R" | "B" => LABEL_REAR.to_string(),
            "C" => LABEL_INTERIOR.to_string(),
            _ => return None,
        };

        let event_mode = match prefix {
            "EV" => EventMode::Event,
            _ => EventMode::Normal,
        };

        // The prefix is part of the key so a normal and an event clip that
        // happen to reuse the same counter never merge.
        let group_key = format!("m70:{prefix}{date}_{time}_{serial}");

        Some(ParsedName {
            start_time,
            event_mode,
            channel_label,
            group_key,
            camera_kind: CameraKind::Mai70,
        })
    }
}

// ── Wolfcam ─────────────────────────────────────────────────────────────────
//
// Format: `YYYYMMDDHHMMSS_NNNNNNC.MP4`
// Example: `20260830154425_000001F.MP4` (Wolfcam X5, issue #14)
//   NNNNNN = per-file counter. Each channel of a recording gets its own
//            number, and not always in the same order, so grouping uses the
//            timestamp only.
//   C      = channel letter (F = Front, I = Interior; R = Rear is assumed)
//
// Each channel has its own folder (`Novatek/MOVIE/Front/`, `.../Inside/`).
// Novatek firmware suggests GPS like VIOFO's, but we have no sample to check,
// so these stay `Generic` rather than claim a decoder.

struct WolfcamParser;

impl FilenameParser for WolfcamParser {
    fn parse(&self, filename: &str) -> Option<ParsedName> {
        let (stamp, tail) = strip_video_ext(filename)?.split_once('_')?;
        if stamp.len() != 14 || !stamp.bytes().all(|b| b.is_ascii_digit()) {
            return None;
        }
        let (channel_label, serial) = if let Some(n) = tail.strip_suffix('F') {
            (LABEL_FRONT, n)
        } else if let Some(n) = tail.strip_suffix('I') {
            (LABEL_INTERIOR, n)
        } else {
            (LABEL_REAR, tail.strip_suffix('R')?)
        };
        if serial.is_empty() || !serial.bytes().all(|b| b.is_ascii_digit()) {
            return None;
        }
        let start_time = NaiveDateTime::parse_from_str(stamp, "%Y%m%d%H%M%S").ok()?;

        Some(ParsedName {
            start_time,
            event_mode: EventMode::Normal,
            channel_label: channel_label.to_string(),
            group_key: format!("wc:{stamp}"),
            camera_kind: CameraKind::Generic,
        })
    }
}

// ── GM Surround Vision Recorder ─────────────────────────────────────────────
//
// Format: `NNNNN_YYYYMMDDTHHMMSS_CC_MMMM_PP.avi`
// Example: `19068_20261230T102353_FR_NRML_NP.avi` (2023 Escalade, issue #7)
//   NNNNN = counter shared by the four cameras
//   CC    = camera (FR = front, RR = rear, ML / MR = left / right mirror)
//   MMMM  = NRML (normal), SECY (security) or THFT (theft)
//   PP    = PR if the camera protected the clip from being overwritten, or NP
//
// Without a clock, the camera writes 19800000T000000, which is no date.
//
// Browsers can't play AVI, so an import makes an MP4 with the same name (see
// `avi.rs`), and that is what the scanner finds.

struct GmParser;

impl FilenameParser for GmParser {
    fn parse(&self, filename: &str) -> Option<ParsedName> {
        let stem = strip_video_ext(filename)?;
        let parts: Vec<&str> = stem.split('_').collect();
        let [serial, stamp, camera, mode, tail] = parts.as_slice() else {
            return None;
        };
        let capitals = |s: &str| !s.is_empty() && s.bytes().all(|b| b.is_ascii_uppercase());
        if serial.is_empty()
            || !serial.bytes().all(|b| b.is_ascii_digit())
            || stamp.len() != 15
            || !capitals(mode)
            || !capitals(tail)
        {
            return None;
        }
        let start_time = NaiveDateTime::parse_from_str(stamp, "%Y%m%dT%H%M%S")
            .ok()
            .or_else(|| gm_time_without_clock(serial, stamp))?;
        let channel_label = match *camera {
            "FR" => LABEL_FRONT,
            "RR" => LABEL_REAR,
            "ML" => LABEL_LEFT_MIRROR,
            "MR" => LABEL_RIGHT_MIRROR,
            _ => return None,
        };
        Some(ParsedName {
            start_time,
            event_mode: match (*mode, *tail) {
                ("SECY" | "THFT", "PR") => EventMode::ParkingEvent,
                ("SECY" | "THFT", _) => EventMode::Parking,
                (_, "PR") => EventMode::Event,
                _ => EventMode::Normal,
            },
            channel_label: channel_label.to_string(),
            group_key: format!("gm:{serial}_{stamp}_{mode}_{tail}"),
            camera_kind: CameraKind::Gm,
        })
    }
}

/// Clips recorded without a clock all have the same time, so space them by the
/// camera's counter. That keeps them apart and in order. Clips are 5 minutes
/// long at most, and the counter's 5 digits stay within the year.
fn gm_time_without_clock(serial: &str, stamp: &str) -> Option<NaiveDateTime> {
    let year = stamp.strip_suffix("0000T000000")?.parse().ok()?;
    let start = chrono::NaiveDate::from_ymd_opt(year, 1, 1)?.and_hms_opt(0, 0, 0)?;
    let serial: u32 = serial.parse().ok()?;
    start.checked_add_signed(chrono::Duration::minutes(5 * i64::from(serial)))
}

/// An AVI from a camera we know. Other AVIs are left to the user.
pub(crate) fn parse_avi(filename: &str) -> Option<ParsedName> {
    let (stem, ext) = filename.rsplit_once('.')?;
    if !ext.eq_ignore_ascii_case("avi") {
        return None;
    }
    let parsed = parse(&format!("{stem}.mp4")).ok()?;
    (parsed.camera_kind == CameraKind::Gm).then_some(parsed)
}

// ── Generic 4-channel fallback ──────────────────────────────────────────────
//
// Best-effort catch-all for 4-channel dashcams. Looks for a timestamp anywhere
// in the filename followed by a single channel letter (A/B/C/D) or digit (1-4)
// as the last underscore-separated component before the extension.
//
// Example formats that should match:
//   `2026_03_06_072552_A.MP4`
//   `2026_03_06_072552_1.MP4`
//   `CAM_2026_03_06_072552_B.MP4`
//
// No real sample files yet — this will be tuned when a 4-channel user tries it.

struct Generic4ChannelParser;

impl FilenameParser for Generic4ChannelParser {
    fn parse(&self, filename: &str) -> Option<ParsedName> {
        let stem = strip_video_ext(filename)?;
        let parts: Vec<&str> = stem.split('_').collect();
        if parts.len() < 2 {
            return None;
        }

        // Channel suffix: last part must be a single char A-D or 1-4.
        let chan = parts.last()?;
        let channel_label = match *chan {
            "A" | "a" => "Channel A".to_string(),
            "B" | "b" => "Channel B".to_string(),
            "C" | "c" => "Channel C".to_string(),
            "D" | "d" => "Channel D".to_string(),
            "1" => "Channel 1".to_string(),
            "2" => "Channel 2".to_string(),
            "3" => "Channel 3".to_string(),
            "4" => "Channel 4".to_string(),
            _ => return None,
        };

        // Look for a date + time in the earlier parts. Accept two shapes:
        //   YYYY MM DD HHMMSS (4 consecutive parts)
        //   YYYY MM DD HH MM SS (6 consecutive parts)
        let earlier = &parts[..parts.len() - 1];
        let (start_time, ts_key) = find_timestamp(earlier)?;

        let group_key = format!("g4:{ts_key}");

        Some(ParsedName {
            start_time,
            event_mode: EventMode::Normal,
            channel_label,
            group_key,
            camera_kind: CameraKind::Generic,
        })
    }
}

/// Scan `parts` for an embedded timestamp. Returns the parsed time plus
/// a stable key derived from the matched slice (so all channels from the
/// same recording produce the same key).
fn find_timestamp(parts: &[&str]) -> Option<(NaiveDateTime, String)> {
    // Try YYYY_MM_DD_HHMMSS (4 parts in a row).
    for i in 0..parts.len().saturating_sub(3) {
        let window = &parts[i..i + 4];
        let dt_str = format!("{}_{}_{}_{}", window[0], window[1], window[2], window[3]);
        if let Ok(dt) = NaiveDateTime::parse_from_str(&dt_str, "%Y_%m_%d_%H%M%S") {
            return Some((dt, dt_str));
        }
    }
    // Try YYYY_MM_DD_HH_MM_SS (6 parts in a row).
    for i in 0..parts.len().saturating_sub(5) {
        let window = &parts[i..i + 6];
        let dt_str = format!(
            "{}_{}_{}_{}_{}_{}",
            window[0], window[1], window[2], window[3], window[4], window[5]
        );
        if let Ok(dt) = NaiveDateTime::parse_from_str(&dt_str, "%Y_%m_%d_%H_%M_%S") {
            return Some((dt, dt_str));
        }
    }
    None
}

struct ViofoParser;
impl FilenameParser for ViofoParser {
    fn parse(&self, filename: &str) -> Option<ParsedName> {
        super::viofo::parse(filename)
    }
}

/// Folder context is evidence for VIOFO protected clips; filename parsing alone
/// deliberately stays independent of where the file happens to be opened.
pub fn parse_path(path: &std::path::Path) -> Result<ParsedName, AppError> {
    let name = path
        .file_name()
        .and_then(|name| name.to_str())
        .unwrap_or_default();
    let parsed = parse(name)?;
    Ok(super::viofo::apply_path_context(parsed, path))
}

#[cfg(test)]
mod viofo_integration_tests {
    use super::*;

    #[test]
    fn viofo_does_not_collide_with_other_parsers() {
        for (name, kind) in [
            ("2020_01_01_120000_00_F.MP4", CameraKind::WolfBox),
            ("REC_2020_01_01_12_00_00_F.MP4", CameraKind::Thinkware),
            ("FILE200101-120000-000001F.MOV", CameraKind::Miltona),
            ("NO20200101-120000-000001F.MP4", CameraKind::Mai70),
            ("sample_2020_01_01_120000_1.MP4", CameraKind::Generic),
        ] {
            assert!(
                super::super::viofo::parse(name).is_none(),
                "VIOFO must reject {name}"
            );
            assert_eq!(parse(name).unwrap().camera_kind, kind);
        }
    }

    #[test]
    fn dispatcher_selects_viofo_and_groups_channels_across_firmware_naming() {
        for names in [
            ["2025_0706_201953_F.MP4", "2025_0706_201953_I.MP4"],
            [
                "2026_0831_065229_000646F.MP4",
                "2026_0831_065229_000647I.MP4",
            ],
            ["2023_0821_180010_062PF.MP4", "2023_0821_180010_063PI.MP4"],
        ] {
            let front = parse(names[0]).unwrap();
            let interior = parse(names[1]).unwrap();
            assert_eq!(front.camera_kind, CameraKind::Viofo);
            assert_eq!(interior.camera_kind, CameraKind::Viofo);
            assert_eq!(front.group_key, interior.group_key);
            assert_eq!(front.channel_label, LABEL_FRONT);
            assert_eq!(interior.channel_label, LABEL_INTERIOR);
            assert_eq!(
                serde_json::to_string(&front.camera_kind).unwrap(),
                "\"viofo\""
            );
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn gm_surround_vision_cameras_share_a_recording() {
        let names = ["FR", "ML", "MR", "RR"].map(|c| format!("19068_20261230T102353_{c}_NRML_NP"));
        let parsed = names.clone().map(|n| parse(&format!("{n}.mp4")).unwrap());
        let labels = parsed.clone().map(|p| p.channel_label);
        assert_eq!(labels, ["Front", "Left mirror", "Right mirror", "Rear"]);
        for p in &parsed {
            assert_eq!(p.camera_kind, CameraKind::Gm);
            assert_eq!(p.group_key, parsed[0].group_key);
            assert_eq!(p.start_time.to_string(), "2026-12-30 10:23:53");
        }

        // The AVI itself can't be played, so scans must not list it.
        let avi = format!("{}.avi", names[0]);
        assert!(parse(&avi).is_err());
        assert_eq!(parse_avi(&avi).as_ref(), Some(&parsed[0]));
        assert!(parse_avi("00015_20250422T123240_FR_NRML_PR.AVI").is_some());
        assert!(parse_avi("19068_20261230T102353_FR_NRML_NP_1.avi").is_some());
        assert!(parse_avi("holiday.avi").is_none());
        assert!(parse_avi("2026_03_15_173951_02_F.avi").is_none());
        assert!(parse_avi(&format!("{}.mp4", names[0])).is_none());

        for (kind, mode) in [
            ("NRML_NP", EventMode::Normal),
            ("NRML_PR", EventMode::Event),
            ("SECY_NP", EventMode::Parking),
            ("SECY_PR", EventMode::ParkingEvent),
            ("THFT_PR", EventMode::ParkingEvent),
        ] {
            let clip = parse(&format!("01085_20250603T144213_FR_{kind}.mp4")).unwrap();
            assert_eq!(clip.event_mode, mode, "{kind}");
        }
        assert!(parse("00001_20260101T000000_XX_NRML_NP.mp4").is_err());
        assert!(parse("00001_20261301T000000_FR_NRML_NP.mp4").is_err());
    }

    #[test]
    fn gm_clips_without_a_clock_stay_apart_and_in_order() {
        let clip = |name: &str| parse_avi(&format!("{name}.avi")).unwrap();
        let front = clip("02463_19800000T000000_FR_SECY_PR");
        let mirror = clip("02463_19800000T000000_ML_SECY_PR");
        assert_eq!(front.group_key, mirror.group_key);
        assert_eq!(front.start_time, mirror.start_time);
        assert_eq!(front.start_time.to_string(), "1980-01-09 13:15:00");
        let next = clip("02464_19800000T000000_FR_SECY_PR");
        assert_eq!((next.start_time - front.start_time).num_minutes(), 5);
        let last = clip("99999_19800000T000000_FR_NRML_NP");
        assert!(last.start_time.to_string().starts_with("1980-"));
    }
    use chrono::NaiveDate;

    // ── Wolf Box ────────────────────────────────────────────────────────────

    #[test]
    fn parses_normal_front() {
        let p = parse("2026_03_23_094634_00_F.MP4").unwrap();
        assert_eq!(p.channel_label, LABEL_FRONT);
        assert_eq!(p.event_mode, EventMode::Normal);
        assert_eq!(p.camera_kind, CameraKind::WolfBox);
        assert_eq!(
            p.start_time,
            NaiveDate::from_ymd_opt(2026, 3, 23)
                .unwrap()
                .and_hms_opt(9, 46, 34)
                .unwrap()
        );
        assert!(p.group_key.starts_with("wb:"));
    }

    #[test]
    fn parses_event_interior() {
        let p = parse("2026_03_15_173951_02_I.MP4").unwrap();
        assert_eq!(p.channel_label, LABEL_INTERIOR);
        assert_eq!(p.event_mode, EventMode::Event);
    }

    #[test]
    fn parses_wolfbox_g930() {
        let p = parse("CH1-20261226-194319.mp4").unwrap();
        assert_eq!(p.camera_kind, CameraKind::WolfBox);
        assert_eq!(p.channel_label, LABEL_FRONT);
        assert_eq!(p.event_mode, EventMode::Normal);
        let start = NaiveDate::from_ymd_opt(2026, 12, 26).unwrap().and_hms_opt(19, 43, 19);
        assert_eq!(p.start_time, start.unwrap());
    }

    #[test]
    fn g930_events_pair_up_apart_from_normal_clips() {
        let front = parse("CH1-20261223-080040[G].mp4").unwrap();
        let rear = parse("CH2-20261223-080040[G].mp4").unwrap();
        let normal = parse("CH1-20261223-080040.mp4").unwrap();
        assert_eq!(front.event_mode, EventMode::Event);
        assert_eq!(rear.channel_label, LABEL_REAR);
        assert_eq!(front.group_key, rear.group_key);
        assert_ne!(front.group_key, normal.group_key);
    }

    #[test]
    fn recognizes_g930_clips_by_name() {
        for name in [
            "CH1-20261226-194319.mp4",
            "CH2-20261223-080040[G].MP4",
            "CH1-20261226-194319_1.mp4",
            "CH2-20261223-080040[G]_12.mp4",
        ] {
            assert!(is_g930(&Path::new("/Normal/CH1").join(name)), "{name}");
        }
        for name in [
            "CH3-20261226-194319.mp4",
            "CH1-20261326-194319.mp4",
            "CH1-20261226-19431.mp4",
            "CH1-20261226-194319[X].mp4",
            "CH1-20261226-194319.NMEA",
            "2026_03_15_173951_02_F.MP4",
        ] {
            assert!(!is_g930(Path::new(name)), "{name}");
        }
    }

    #[test]
    fn parses_rear_lowercase_extension() {
        let p = parse("2026_04_10_162529_00_R.mp4").unwrap();
        assert_eq!(p.channel_label, LABEL_REAR);
    }

    #[test]
    fn triplet_shares_group_key() {
        let f = parse("2026_03_15_173951_02_F.MP4").unwrap();
        let i = parse("2026_03_15_173951_02_I.MP4").unwrap();
        let r = parse("2026_03_15_173951_02_R.MP4").unwrap();
        assert_eq!(f.group_key, i.group_key);
        assert_eq!(i.group_key, r.group_key);
    }

    #[test]
    fn accepts_other_event_code() {
        let p = parse("2026_03_23_094634_05_F.MP4").unwrap();
        assert_eq!(p.event_mode, EventMode::Other(5));
    }

    #[test]
    fn accepts_three_digit_event_code() {
        let p = parse("2026_03_23_094634_001_F.MP4").unwrap();
        assert_eq!(p.event_mode, EventMode::Other(1));

        let p = parse("2026_03_23_094634_002_F.MP4").unwrap();
        assert_eq!(p.event_mode, EventMode::Other(2));
    }

    // ── Thinkware ──────────────────────────────────────────────────────────

    #[test]
    fn parses_thinkware_rec_front() {
        let p = parse("REC_2026_03_06_07_25_52_F.MP4").unwrap();
        assert_eq!(p.channel_label, LABEL_FRONT);
        assert_eq!(p.event_mode, EventMode::Normal);
        assert_eq!(p.camera_kind, CameraKind::Thinkware);
        assert_eq!(
            p.start_time,
            NaiveDate::from_ymd_opt(2026, 3, 6)
                .unwrap()
                .and_hms_opt(7, 25, 52)
                .unwrap()
        );
        assert!(p.group_key.starts_with("tw:"));
    }

    #[test]
    fn parses_thinkware_rec_rear() {
        let p = parse("REC_2026_03_06_07_25_52_R.MP4").unwrap();
        assert_eq!(p.channel_label, LABEL_REAR);
    }

    #[test]
    fn thinkware_pair_shares_group_key() {
        let f = parse("REC_2026_03_06_07_25_52_F.MP4").unwrap();
        let r = parse("REC_2026_03_06_07_25_52_R.MP4").unwrap();
        assert_eq!(f.group_key, r.group_key);
    }

    #[test]
    fn parses_thinkware_event_prefix() {
        let p = parse("EVT_2026_03_06_07_25_52_F.MP4").unwrap();
        assert_eq!(p.event_mode, EventMode::Event);
    }

    #[test]
    fn parses_thinkware_manual_prefix() {
        let p = parse("MAN_2023_11_03_06_43_39_F.MP4").unwrap();
        assert_eq!(p.channel_label, LABEL_FRONT);
        assert_eq!(p.event_mode, EventMode::Normal);
        assert!(p.group_key.starts_with("tw:"));
    }

    #[test]
    fn parses_thinkware_unknown_prefix_defaults_to_normal() {
        // Parking and motion-timelapse prefixes aren't confirmed, but any
        // 3-letter uppercase prefix with the Thinkware shape should parse
        // (and not land in scan errors). Default event mode is Normal.
        let p = parse("PKG_2026_03_06_07_25_52_F.MP4").unwrap();
        assert_eq!(p.event_mode, EventMode::Normal);
        assert!(p.group_key.contains("_PKG"));
    }

    #[test]
    fn parses_thinkware_u3000_compact_names() {
        let f = parse("REC_20261003_102442_F.MP4").unwrap();
        let r = parse("REC_20261003_102442_R.MP4").unwrap();
        assert_eq!(f.camera_kind, CameraKind::Thinkware);
        assert_eq!(f.channel_label, LABEL_FRONT);
        assert_eq!(r.channel_label, LABEL_REAR);
        assert_eq!(f.group_key, r.group_key);
        assert_eq!(f.start_time.to_string(), "2026-10-03 10:24:42");
        assert_eq!(
            parse("EVT_20261003_102442_F.MP4").unwrap().event_mode,
            EventMode::Event
        );
        for bad in [
            "REC_20261303_102442_F.MP4",
            "REC_2026103_102442_F.MP4",
            "rec_20261003_102442_F.MP4",
            "REC_20261003_102442_X.MP4",
        ] {
            assert!(parse(bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn thinkware_long_names_keep_their_group_key() {
        let p = parse("REC_2026_03_06_07_25_52_F.MP4").unwrap();
        assert_eq!(p.group_key, "tw:20260306_072552_REC");
    }

    // ── Wolfcam ────────────────────────────────────────────────────────────

    #[test]
    fn parses_wolfcam_and_pairs_by_time_not_counter() {
        let f = parse("20260830161915_000034F.MP4").unwrap();
        let i = parse("20260830161915_000033I.MP4").unwrap();
        assert_eq!(f.channel_label, LABEL_FRONT);
        assert_eq!(i.channel_label, LABEL_INTERIOR);
        assert_eq!(f.group_key, i.group_key);
        assert_eq!(f.start_time.to_string(), "2026-08-30 16:19:15");
        // Two clips only three seconds apart, as seen on the real card.
        assert_ne!(
            parse("20260830154632_000009F.MP4").unwrap().group_key,
            parse("20260830154635_000011F.MP4").unwrap().group_key
        );
        for bad in [
            "20261330154425_000001F.MP4",
            "20260830154425_F.MP4",
            "20260830154425_000001X.MP4",
            "20260830154425_00é.MP4",
        ] {
            assert!(parse(bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn thinkware_rejects_non_uppercase_prefix() {
        // Guard rail: don't accept random 3-char prefixes that aren't
        // clearly Thinkware-style.
        assert!(parse("rec_2026_03_06_07_25_52_F.MP4").is_err());
        assert!(parse("12x_2026_03_06_07_25_52_F.MP4").is_err());
    }

    #[test]
    fn thinkware_does_not_collide_with_wolfbox() {
        // Both parsers have distinct shapes — no file should match both.
        assert!(WolfBoxParser
            .parse("REC_2026_03_06_07_25_52_F.MP4")
            .is_none());
        assert!(ThinkwareParser
            .parse("2026_03_15_173951_02_F.MP4")
            .is_none());
    }

    // ── Miltona ────────────────────────────────────────────────────────────

    #[test]
    fn parses_miltona_front_mov() {
        let p = parse("FILE211202-151504-000406F.MOV").unwrap();
        assert_eq!(p.channel_label, LABEL_FRONT);
        assert_eq!(p.event_mode, EventMode::Normal);
        assert_eq!(p.camera_kind, CameraKind::Miltona);
        assert_eq!(
            p.start_time,
            NaiveDate::from_ymd_opt(2021, 12, 2)
                .unwrap()
                .and_hms_opt(15, 15, 4)
                .unwrap()
        );
        assert!(p.group_key.starts_with("mt:"));
    }

    #[test]
    fn parses_miltona_lowercase_mov_extension() {
        let p = parse("FILE211202-151504-000406F.mov").unwrap();
        assert_eq!(p.camera_kind, CameraKind::Miltona);
    }

    #[test]
    fn miltona_serial_distinguishes_same_second_clips() {
        let a = parse("FILE211202-151504-000406F.MOV").unwrap();
        let b = parse("FILE211202-151504-000407F.MOV").unwrap();
        assert_ne!(
            a.group_key, b.group_key,
            "different serials must produce different group keys"
        );
    }

    #[test]
    fn miltona_future_2100_boundary_documented() {
        // Two-digit year is interpreted as 20YY. This will wrap at 2100 —
        // not a realistic concern for this brand. The test documents the
        // decision so it shows up if someone greps for "2100".
        let p = parse("FILE991202-151504-000406F.MOV").unwrap();
        assert_eq!(
            p.start_time.date(),
            NaiveDate::from_ymd_opt(2099, 12, 2).unwrap()
        );
    }

    #[test]
    fn miltona_rejects_malformed() {
        // Missing FILE prefix
        assert!(parse("211202-151504-000406F.MOV").is_err());
        // Wrong segment count
        assert!(parse("FILE211202-000406F.MOV").is_err());
        // Non-digit date
        assert!(parse("FILExxxxxx-151504-000406F.MOV").is_err());
        // No channel letter
        assert!(parse("FILE211202-151504-000406.MOV").is_err());
    }

    #[test]
    fn miltona_does_not_collide_with_other_parsers() {
        assert!(WolfBoxParser
            .parse("FILE211202-151504-000406F.MOV")
            .is_none());
        assert!(ThinkwareParser
            .parse("FILE211202-151504-000406F.MOV")
            .is_none());
        assert!(MiltonaParser.parse("2026_03_15_173951_02_F.MP4").is_none());
        assert!(MiltonaParser
            .parse("REC_2026_03_06_07_25_52_F.MP4")
            .is_none());
    }

    #[test]
    fn import_copies_keep_their_camera_but_not_their_group() {
        for name in [
            "2026_03_15_173951_02_F",
            "REC_2020_01_01_12_00_00_F",
            "FILE200101-120000-000001F",
            "NO20200101-120000-000001F",
            "2025_0706_201953_F",
            "20260830154425_000001F",
            "2026_03_06_072552_A",
            "CH1-20261226-194319",
            "CH2-20261223-080040[G]",
        ] {
            let original = parse(&format!("{name}.MP4")).unwrap();
            let copy = parse(&format!("{name}_1.MP4")).unwrap();
            assert_eq!(copy.camera_kind, original.camera_kind, "{name}");
            assert_eq!(copy.channel_label, original.channel_label, "{name}");
            assert_eq!(copy.start_time, original.start_time, "{name}");
            assert_ne!(copy.group_key, original.group_key, "{name}");
            assert_eq!(copy_number(std::path::Path::new(&format!("{name}_12.MP4"))), 12);
        }
    }

    #[test]
    fn a_generic_channel_number_is_not_a_copy_number() {
        let name = "2026_03_06_072552_1.MP4";
        assert_eq!(parse(name).unwrap().channel_label, "Channel 1");
        assert_eq!(copy_number(std::path::Path::new(name)), 0);
    }

    // ── 70mai ──────────────────────────────────────────────────────────────

    #[test]
    fn parses_70mai_t800_front() {
        let p = parse("NO20261018-221543-000352F.MP4").unwrap();
        assert_eq!(p.channel_label, LABEL_FRONT);
        assert_eq!(p.event_mode, EventMode::Normal);
        assert_eq!(p.camera_kind, CameraKind::Mai70);
        assert_eq!(
            p.start_time,
            NaiveDate::from_ymd_opt(2026, 10, 18)
                .unwrap()
                .and_hms_opt(22, 15, 43)
                .unwrap()
        );
        assert!(p.group_key.starts_with("m70:"));
    }

    #[test]
    fn parses_70mai_rear_and_cabin() {
        let r = parse("NO20261018-221543-000352R.MP4").unwrap();
        let c = parse("NO20261018-221543-000352C.MP4").unwrap();
        assert_eq!(r.channel_label, LABEL_REAR);
        assert_eq!(c.channel_label, LABEL_INTERIOR);
    }

    #[test]
    fn mai70_three_channels_share_group_key() {
        let f = parse("NO20261018-221543-000352F.MP4").unwrap();
        let r = parse("NO20261018-221543-000352R.MP4").unwrap();
        let c = parse("NO20261018-221543-000352C.MP4").unwrap();
        assert_eq!(f.group_key, r.group_key);
        assert_eq!(r.group_key, c.group_key);
    }

    #[test]
    fn parses_70mai_a410_rear_and_pairs_it_with_front() {
        let f = parse("NO20261224-111040-000012F.MP4").unwrap();
        let b = parse("NO20261224-111040-000012B.MP4").unwrap();
        assert_eq!(b.channel_label, LABEL_REAR);
        assert_eq!(b.camera_kind, CameraKind::Mai70);
        assert_eq!(f.group_key, b.group_key);
    }

    #[test]
    fn mai70_next_minute_is_a_different_segment() {
        let a = parse("NO20261018-221543-000352F.MP4").unwrap();
        let b = parse("NO20261018-221643-000353F.MP4").unwrap();
        assert_ne!(a.group_key, b.group_key);
    }

    #[test]
    fn mai70_event_prefix_is_event_and_never_merges_with_normal() {
        let ev = parse("EV20261018-221543-000352F.MP4").unwrap();
        let no = parse("NO20261018-221543-000352F.MP4").unwrap();
        assert_eq!(ev.event_mode, EventMode::Event);
        assert_ne!(ev.group_key, no.group_key);
    }

    #[test]
    fn mai70_rejects_malformed() {
        // No channel letter
        assert!(parse("NO20261018-221543-000352.MP4").is_err());
        // Unknown channel letter
        assert!(parse("NO20261018-221543-000352X.MP4").is_err());
        // Impossible date
        assert!(parse("NO20261340-221543-000352F.MP4").is_err());
        // Lowercase prefix
        assert!(parse("no20261018-221543-000352F.MP4").is_err());
        // Short date
        assert!(parse("NO261018-221543-000352F.MP4").is_err());
        // Multi-byte characters must not panic
        assert!(parse("é20261018-221543-000352F.MP4").is_err());
    }

    #[test]
    fn mai70_does_not_collide_with_other_parsers() {
        let name = "NO20261018-221543-000352F.MP4";
        assert!(WolfBoxParser.parse(name).is_none());
        assert!(ThinkwareParser.parse(name).is_none());
        assert!(MiltonaParser.parse(name).is_none());
        assert!(Generic4ChannelParser.parse(name).is_none());
        assert!(Mai70Parser.parse("FILE211202-151504-000406F.MOV").is_none());
        assert!(Mai70Parser.parse("2026_03_15_173951_02_F.MP4").is_none());
    }

    // ── Generic 4-channel ──────────────────────────────────────────────────

    #[test]
    fn parses_generic_4channel_letter() {
        let p = parse("2026_03_06_072552_A.MP4").unwrap();
        assert_eq!(p.channel_label, "Channel A");
        assert_eq!(p.camera_kind, CameraKind::Generic);
        assert!(p.group_key.starts_with("g4:"));
    }

    #[test]
    fn parses_generic_4channel_digit() {
        let p = parse("2026_03_06_072552_3.MP4").unwrap();
        assert_eq!(p.channel_label, "Channel 3");
    }

    #[test]
    fn generic_4channel_shares_group_key() {
        let a = parse("2026_03_06_072552_A.MP4").unwrap();
        let b = parse("2026_03_06_072552_B.MP4").unwrap();
        let c = parse("2026_03_06_072552_C.MP4").unwrap();
        let d = parse("2026_03_06_072552_D.MP4").unwrap();
        assert_eq!(a.group_key, b.group_key);
        assert_eq!(b.group_key, c.group_key);
        assert_eq!(c.group_key, d.group_key);
    }

    // ── Rejection ──────────────────────────────────────────────────────────

    #[test]
    fn rejects_bad_extension() {
        assert!(parse("2026_03_23_094634_00_F.avi").is_err());
    }

    #[test]
    fn rejects_gibberish() {
        assert!(parse("hello.mp4").is_err());
        assert!(parse("VID_20200101.MP4").is_err());
    }

    #[test]
    fn rejects_bad_timestamp() {
        // Invalid month — Wolf Box parser rejects, generic parser also fails
        // because no timestamp substring parses.
        assert!(parse("2026_13_40_994634_00_F.MP4").is_err());
    }
}
