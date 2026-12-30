//! Repairs a clip a Wolf Box was still writing when it lost its card or power.
//!
//! The camera writes the MP4 index (`moov`) last, so such a clip can't be
//! played, but the video, sound and GPS in it are complete up to the cut. The
//! repair copies the file and adds the index the camera would have written.
//! Nothing is re-encoded, so it doesn't need ffmpeg.
//!
//! The layout was reverse-engineered from finished and unfinished clips. All
//! numbers are big-endian unless noted:
//!
//! - `ftyp` (24 bytes), then `mdat` with a 64-bit size. The size is 42 until
//!   the clip is finished.
//! - At 40: a header with its length, `camb`, the number of tracks (at 62) and
//!   one entry per track: length, kind (1 video, 2 sound, 3 GPS), track number,
//!   ticks per second. Parking clips have no sound, so there GPS is track 2.
//! - Then packets: track number, keyframe flag, time in µs (64 bits), length,
//!   and the data. Track 0 is the thumbnail.
//! - Every 20 MiB the camera skips to the boundary and writes a `tbgp` box
//!   there with what belongs in the index so far. Packets go on after it. Those
//!   boxes also let us carry on after a damaged part.

use crate::archive::{require_db, ArchiveSlot};
use crate::error::AppError;
use serde::Serialize;
use std::fs::{self, File};
use std::io::{BufReader, BufWriter, Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use tauri::State;

const MDAT: u64 = 24;
const HEADER: u64 = 40;
const TRACK_COUNT: usize = 62;
const FIRST_TRACK: usize = 66;
const UNFINISHED_SIZE: u64 = 42;
const PACKET_HEADER: u64 = 20;
const CHECKPOINT_EVERY: u64 = 20 * 1024 * 1024;
/// Far above the largest packet seen (2.2 MB).
const MAX_PACKET: u32 = 32_000_000;

const MOVIE_TIMESCALE: u32 = 120_000;

/// The camera's own description of its sound (AAC-LC, 48 kHz, mono).
const MP4A: &[u8] = b"\0\0\0\x5amp4a\0\0\0\0\0\0\0\x01\0\0\0\0\0\0\0\0\0\x01\0\x10\xff\xfe\0\0\
\xbb\x80\0\0\0\0\0\x36esds\0\0\0\0\x03\x80\x80\x80\x25\0\x02\0\x04\x80\x80\x80\x17\x40\x15\0\x20\0\
\0\x01\xe9\xbe\0\x01\xe9\xbe\x05\x80\x80\x80\x05\x11\x88\0\0\0\x06\x80\x80\x80\x01\x02";
const GPMD: &[u8] = b"\0\0\0\x14gpmd\0\0\0\0\0\0\0\x01\0\0\0\0";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Kind {
    Video,
    Sound,
    Gps,
}

pub(crate) struct Track {
    kind: Kind,
    number: u32,
    timescale: u32,
    /// Ticks per sample. Constant, like in the camera's own index.
    delta: u32,
    width: u32,
    height: u32,
    samples: Vec<Sample>,
    last_time_us: Option<u64>,
    /// Time between packets, which isn't `delta` in a time-lapse parking clip.
    interval_us: Option<u64>,
    /// Data was skipped since this track's last packet.
    after_damage: bool,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) struct Sample {
    pub offset: u64,
    pub size: u32,
    pub delta: u32,
    pub keyframe: bool,
}

struct Contents {
    tracks: Vec<Track>,
    /// Where the last whole packet ends.
    end: u64,
}

fn be32(b: &[u8], at: usize) -> u32 {
    u32::from_be_bytes(b[at..at + 4].try_into().unwrap())
}

fn unusable(why: &str) -> AppError {
    AppError::Internal(format!("This clip can't be repaired: {why}."))
}

/// Is this a Wolf Box clip that was never finished? Only reads the start.
pub(crate) fn is_unfinished(path: &Path) -> bool {
    let mut head = [0u8; 48];
    File::open(path)
        .and_then(|mut f| f.read_exact(&mut head))
        .is_ok_and(|()| {
            &head[4..8] == b"ftyp"
                && &head[28..32] == b"mdat"
                && u64::from_be_bytes(head[32..40].try_into().unwrap()) == UNFINISHED_SIZE
                && &head[44..48] == b"camb"
        })
}

fn read_tracks(header: &[u8]) -> Option<Vec<Track>> {
    // `header` starts at the start of the file, so the offsets match.
    let count = be32(header.get(..FIRST_TRACK)?, TRACK_COUNT);
    let mut tracks = Vec::new();
    let mut at = FIRST_TRACK;
    for _ in 0..count {
        let len = be32(header.get(at..at + 4)?, 0) as usize;
        let e = header.get(at..at + len)?;
        if len < 36 {
            return None;
        }
        let timescale = be32(e, 12);
        let (kind, delta) = match be32(e, 4) {
            1 => {
                let fps = f32::from_le_bytes(e[32..36].try_into().ok()?);
                if !(1.0..=240.0).contains(&fps) {
                    return None;
                }
                (Kind::Video, (timescale as f32 / fps).round() as u32)
            }
            2 => (Kind::Sound, 1024),
            // The camera stores one position a second, but labels it 5 a second.
            3 => (Kind::Gps, timescale / 5),
            _ => return None,
        };
        if timescale == 0 || delta == 0 {
            return None;
        }
        tracks.push(Track {
            kind,
            number: be32(e, 8),
            timescale,
            delta,
            width: be32(e, 20),
            height: be32(e, 24),
            samples: Vec::new(),
            last_time_us: None,
            interval_us: None,
            after_damage: false,
        });
        at += len;
    }
    Some(tracks)
}

/// Find every whole packet. `end` is where the clip's data ends.
fn read_contents<R: Read + Seek>(file: &mut R, end: u64) -> Result<Contents, AppError> {
    let mut head = [0u8; 48];
    file.seek(SeekFrom::Start(0))?;
    file.read_exact(&mut head)
        .map_err(|_| unusable("it is too short"))?;
    let header_len = be32(&head, HEADER as usize);
    if &head[44..48] != b"camb" || !(26..4096).contains(&header_len) {
        return Err(unusable("it isn't an unfinished Wolf Box clip"));
    }
    let mut pos = HEADER + u64::from(header_len);
    let mut header = vec![0u8; pos as usize];
    file.seek(SeekFrom::Start(0))?;
    file.read_exact(&mut header)
        .map_err(|_| unusable("it is too short"))?;
    let mut tracks =
        read_tracks(&header).ok_or_else(|| unusable("its list of tracks isn't readable"))?;

    let mut last_end = pos;
    while pos + PACKET_HEADER <= end {
        let mut h = [0u8; PACKET_HEADER as usize];
        file.seek(SeekFrom::Start(pos))?;
        file.read_exact(&mut h)?;
        let (number, flag, size) = (be32(&h, 0), be32(&h, 4), be32(&h, 16));
        let time_us = u64::from_be_bytes(h[8..16].try_into().unwrap());
        let track = tracks.iter_mut().find(|t| t.number == number);
        let known = track.is_some() || number == 0;
        if !known || flag > 1 || size == 0 || size > MAX_PACKET {
            // Filler is zeros up to the next boundary. Anything else is damage.
            let (next, skipped) = next_checkpoint(file, pos, end)?;
            if skipped || h.iter().any(|b| *b != 0) {
                tracks.iter_mut().for_each(|t| t.after_damage = true);
            }
            let Some(next) = next else { break };
            pos = next;
            continue;
        }
        let data = pos + PACKET_HEADER;
        pos = data + u64::from(size);
        if pos > end {
            break; // cut off in the middle
        }
        last_end = pos;
        if let Some(track) = track {
            track.add(data, size, flag == 1, time_us);
        }
    }
    Ok(Contents { tracks, end: last_end })
}

/// Where packets go on after the next `tbgp` box, and whether a boundary
/// without one was passed on the way.
fn next_checkpoint<R: Read + Seek>(
    file: &mut R,
    pos: u64,
    end: u64,
) -> Result<(Option<u64>, bool), AppError> {
    let mut at = pos.next_multiple_of(CHECKPOINT_EVERY);
    let mut skipped = false;
    while at + 8 <= end {
        let mut b = [0u8; 8];
        file.seek(SeekFrom::Start(at))?;
        file.read_exact(&mut b)?;
        if &b[4..] == b"tbgp" {
            return Ok((Some(at + u64::from(be32(&b, 0)).max(8)), skipped));
        }
        skipped = true;
        at += CHECKPOINT_EVERY;
    }
    Ok((None, skipped))
}

impl Track {
    /// A finished video track, for `avi.rs`.
    pub(crate) fn video(timescale: u32, width: u32, height: u32, samples: Vec<Sample>) -> Self {
        Track {
            kind: Kind::Video,
            number: 1,
            timescale,
            delta: 0,
            width,
            height,
            samples,
            last_time_us: None,
            interval_us: None,
            after_damage: false,
        }
    }

    fn add(&mut self, offset: u64, size: u32, keyframe: bool, time_us: u64) {
        // Nothing can be shown before the first keyframe.
        if self.kind == Kind::Video && self.samples.is_empty() && !keyframe {
            return;
        }
        let passed = self.last_time_us.map(|t| time_us.saturating_sub(t));
        if self.after_damage {
            if let (Some(passed), Some(interval)) = (passed, self.interval_us) {
                self.fill_gap((passed + interval / 2) / interval.max(1));
            }
        } else if self.interval_us.is_none() {
            self.interval_us = match self.kind {
                Kind::Video => passed,
                Kind::Sound => Some(21_333),
                Kind::Gps => Some(1_000_000),
            };
        }
        self.after_damage = false;
        self.last_time_us = Some(time_us);
        self.samples.push(Sample { offset, size, delta: self.delta, keyframe });
    }

    /// Keep the tracks in step when packets were lost, `steps` being how many
    /// samples later the next one is.
    fn fill_gap(&mut self, steps: u64) {
        let missing = steps.saturating_sub(1).min(3600 * 60) as u32;
        let Some(last) = self.samples.last_mut() else {
            return;
        };
        if self.kind == Kind::Gps {
            // The GPS reader counts samples as seconds, so repeat the last one.
            let last = *last;
            self.samples.extend((0..missing).map(|_| last));
        } else {
            last.delta = last.delta.saturating_add(missing.saturating_mul(self.delta));
        }
    }

    pub(crate) fn ticks(&self) -> u64 {
        self.samples.iter().map(|s| u64::from(s.delta)).sum()
    }

    fn movie_ticks(&self) -> u32 {
        let ticks = self.ticks() * u64::from(MOVIE_TIMESCALE) / u64::from(self.timescale);
        ticks.min(u64::from(u32::MAX)) as u32
    }
}

// ── The index ──

pub(crate) fn atom(name: &[u8; 4], parts: &[&[u8]]) -> Vec<u8> {
    let len = 8 + parts.iter().map(|p| p.len()).sum::<usize>();
    let mut out = Vec::with_capacity(len);
    out.extend((len as u32).to_be_bytes());
    out.extend(name);
    parts.iter().for_each(|p| out.extend(*p));
    out
}

pub(crate) fn nums(values: impl IntoIterator<Item = u32>) -> Vec<u8> {
    values.into_iter().flat_map(u32::to_be_bytes).collect()
}

/// Version and flags, the number of rows, and the rows.
fn table(name: &[u8; 4], rows: usize, values: impl IntoIterator<Item = u32>) -> Vec<u8> {
    atom(name, &[&nums([0, rows as u32]), &nums(values)])
}

const MATRIX: [u32; 9] = [0x10000, 0, 0, 0, 0x10000, 0, 0, 0, 0x4000_0000];

pub(crate) fn build_moov(tracks: &[Track], video_entry: &[u8]) -> Vec<u8> {
    let duration = tracks.iter().map(Track::movie_ticks).max().unwrap_or(0);
    let next_id = tracks.iter().map(|t| t.number).max().unwrap_or(0) + 1;
    let mvhd = nums(
        [0, 0, 0, MOVIE_TIMESCALE, duration, 0x10000, 0x0100_0000, 0, 0]
            .into_iter()
            .chain(MATRIX)
            .chain([0; 6])
            .chain([next_id]),
    );
    let mut parts = vec![atom(b"mvhd", &[&mvhd])];
    parts.extend(tracks.iter().map(|t| build_trak(t, video_entry)));
    let parts: Vec<&[u8]> = parts.iter().map(Vec::as_slice).collect();
    atom(b"moov", &parts)
}

fn build_trak(t: &Track, video_entry: &[u8]) -> Vec<u8> {
    let (volume, width, height) = match t.kind {
        Kind::Video => (0, t.width << 16, t.height << 16),
        _ => (0x0100_0000, 0, 0),
    };
    let tkhd = nums(
        [3, 0, 0, t.number, 0, t.movie_ticks(), 0, 0, 0, volume]
            .into_iter()
            .chain(MATRIX)
            .chain([width, height]),
    );
    let ticks = t.ticks().min(u64::from(u32::MAX)) as u32;
    let mdhd = nums([0, 0, 0, t.timescale, ticks, 0x55c4_0000]);
    let (handler, media_header, entry): (&[u8; 4], Vec<u8>, &[u8]) = match t.kind {
        Kind::Video => (b"vide", atom(b"vmhd", &[&nums([1, 0, 0])]), video_entry),
        Kind::Sound => (b"soun", atom(b"smhd", &[&nums([0, 0])]), MP4A),
        Kind::Gps => {
            let gmin = atom(b"gmin", &[&nums([0, 0, 0, 0])]);
            (b"meta", atom(b"gmhd", &[&gmin]), GPMD)
        }
    };
    let hdlr = atom(b"hdlr", &[&nums([0, 0]), handler, &nums([0, 0, 0]), b"\0"]);
    let url = atom(b"url ", &[&nums([1])]);
    let dinf = atom(b"dinf", &[&atom(b"dref", &[&nums([0, 1]), &url])]);

    // Runs of samples that last equally long.
    let mut runs: Vec<(u32, u32)> = Vec::new();
    for s in &t.samples {
        match runs.last_mut() {
            Some((n, delta)) if *delta == s.delta => *n += 1,
            _ => runs.push((1, s.delta)),
        }
    }
    let n = t.samples.len();
    let mut stbl = vec![
        atom(b"stsd", &[&nums([0, 1]), entry]),
        table(b"stts", runs.len(), runs.iter().flat_map(|r| [r.0, r.1])),
        table(b"stsc", 1, [1, 1, 1]),
        atom(
            b"stsz",
            &[&nums([0, 0, n as u32]), &nums(t.samples.iter().map(|s| s.size))],
        ),
        // `read_and_check` refuses files whose offsets don't fit.
        table(b"stco", n, t.samples.iter().map(|s| s.offset as u32)),
    ];
    if t.kind == Kind::Video {
        let keys: Vec<u32> = (1..)
            .zip(&t.samples)
            .filter(|(_, s)| s.keyframe)
            .map(|(i, _)| i)
            .collect();
        stbl.push(table(b"stss", keys.len(), keys.iter().copied()));
    }
    let stbl: Vec<&[u8]> = stbl.iter().map(Vec::as_slice).collect();
    let minf = atom(b"minf", &[&media_header, &dinf, &atom(b"stbl", &stbl)]);
    let mdia = atom(b"mdia", &[&atom(b"mdhd", &[&mdhd]), &hdlr, &minf]);
    atom(b"trak", &[&atom(b"tkhd", &[&tkhd]), &mdia])
}

/// The `hvc1` entry a player needs to decode the video. The camera repeats the
/// settings it is made of at the start of every keyframe.
fn video_entry(keyframe: &[u8], width: u32, height: u32) -> Option<Vec<u8>> {
    let (mut vps, mut sps, mut pps) = (None, None, None);
    let mut rest = keyframe;
    while rest.len() > 4 {
        let len = be32(rest, 0) as usize;
        let Some(nal) = rest.get(4..4 + len).filter(|n| n.len() > 2) else {
            break;
        };
        match (nal[0] >> 1) & 0x3f {
            32 => vps = vps.or(Some(nal)),
            33 => sps = sps.or(Some(nal)),
            34 => pps = pps.or(Some(nal)),
            _ => {}
        }
        rest = &rest[4 + len..];
    }
    let (vps, sps, pps) = (vps?, sps?, pps?);

    // Profile and level: 12 bytes after the first three, once the 03 bytes
    // that keep start codes out of the data are removed.
    let mut plain: Vec<u8> = Vec::new();
    for &b in sps.iter().take(32) {
        if b == 3 && plain.ends_with(&[0, 0]) {
            continue;
        }
        plain.push(b);
    }
    let profile = plain.get(3..15)?;
    // Everything below is for 8-bit 4:2:0, which is what profile 1 (Main) is.
    if profile[0] & 0x1f != 1 {
        return None;
    }
    let mut config = vec![1];
    config.extend(profile);
    config.extend([0xf0, 0, 0xfc, 0xfd, 0xf8, 0xf8, 0, 0, 0x0f, 3]);
    for (kind, nal) in [(32u8, vps), (33, sps), (34, pps)] {
        config.push(kind);
        config.extend([0, 1]);
        config.extend((nal.len() as u16).to_be_bytes());
        config.extend(nal);
    }
    let mut name = [0u8; 32];
    name[..12].copy_from_slice(b"\x0bHEVC Coding");
    let size = nums([width << 16 | height]);
    Some(atom(
        b"hvc1",
        &[
            &nums([0, 1, 0, 0, 0, 0]),
            &size,
            &nums([0x0048_0000, 0x0048_0000, 0]),
            &[0, 1],
            &name,
            &[0, 0x18, 0xff, 0xff],
            &atom(b"hvcC", &[&config]),
        ],
    ))
}

// ── Repairing a file ──

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct RepairedClip {
    pub duration_s: f64,
    /// Where the unfinished file is now.
    pub original_path: String,
}

/// Write a playable copy of `src` to `dst`. Returns its length in seconds.
fn write_repaired(src: &Path, dst: &Path) -> Result<f64, AppError> {
    let mut input = BufReader::new(File::open(src)?);
    let len = input.get_ref().metadata()?.len();
    let mut contents = read_contents(&mut input, len)?;
    contents.tracks.retain(|t| !t.samples.is_empty());
    if contents.end > u64::from(u32::MAX) {
        return Err(unusable("it is over 4 GB"));
    }
    let video = contents
        .tracks
        .iter()
        .find(|t| t.kind == Kind::Video)
        .ok_or_else(|| unusable("it has no complete video frame"))?;

    let mut keyframe = vec![0u8; video.samples[0].size as usize];
    input.seek(SeekFrom::Start(video.samples[0].offset))?;
    input.read_exact(&mut keyframe)?;
    let entry = video_entry(&keyframe, video.width, video.height)
        .ok_or_else(|| unusable("its video format isn't one the app knows"))?;
    let expected_s = video.ticks() as f64 / f64::from(video.timescale);

    let mut out = BufWriter::new(File::create(dst)?);
    input.seek(SeekFrom::Start(0))?;
    let copied = std::io::copy(&mut input.take(contents.end), &mut out)?;
    if copied != contents.end {
        return Err(unusable("it changed while it was being read"));
    }
    out.write_all(&build_moov(&contents.tracks, &entry))?;
    out.seek(SeekFrom::Start(MDAT + 8))?;
    out.write_all(&(contents.end - MDAT).to_be_bytes())?;
    out.into_inner()
        .map_err(|e| AppError::Io(e.into_error()))?
        .sync_all()?;

    // The original is only replaced by a file the app itself can read.
    let meta = crate::metadata::mp4_probe::probe(dst)?;
    if (meta.duration_s - expected_s).abs() > 0.1 {
        return Err(unusable("the repaired file didn't pass the check"));
    }
    Ok(meta.duration_s)
}

pub(crate) fn with_suffix(path: &Path, suffix: &str) -> PathBuf {
    let mut name = path.as_os_str().to_owned();
    name.push(suffix);
    name.into()
}

/// Repair a clip in place. The unfinished file stays next to it under another
/// name, which scans ignore.
fn repair_in_place(path: &Path) -> Result<RepairedClip, AppError> {
    if !is_unfinished(path) {
        return Err(unusable("it isn't an unfinished Wolf Box clip"));
    }
    let original = with_suffix(path, ".original");
    if original.try_exists()? {
        return Err(AppError::Internal(format!(
            "{} already exists. Move or delete it first.",
            original.display()
        )));
    }
    let meta = fs::metadata(path)?;
    if let Some(Ok(free)) = path.parent().map(crate::import::diskspace::free_disk_space) {
        if free < meta.len() + 50_000_000 {
            return Err(AppError::Internal(
                "There isn't enough free space to write the repaired clip.".into(),
            ));
        }
    }

    let new = with_suffix(path, ".repairing");
    let result = write_repaired(path, &new).and_then(|duration_s| {
        // Keep the recording's date.
        if let Ok(modified) = meta.modified() {
            let _ = File::options()
                .write(true)
                .open(&new)
                .and_then(|f| f.set_modified(modified));
        }
        fs::rename(path, &original)?;
        if let Err(e) = fs::rename(&new, path) {
            fs::rename(&original, path)?;
            return Err(e.into());
        }
        Ok(RepairedClip {
            duration_s,
            original_path: original.to_string_lossy().into_owned(),
        })
    });
    if result.is_err() {
        let _ = fs::remove_file(&new);
    }
    result
}

/// What was saved about the clip came from a file that couldn't be read, so
/// let the next scan look again, and the trip's route be read again.
fn forget_results(conn: &rusqlite::Connection, master_path: &str) -> Result<(), AppError> {
    conn.execute(
        "DELETE FROM scan_runs WHERE segment_id IN
            (SELECT id FROM segments WHERE master_path = ?1)",
        [master_path],
    )?;
    conn.execute(
        "UPDATE trip_gps SET parser_version = 0 WHERE trip_id IN
            (SELECT trip_id FROM segments WHERE master_path = ?1)",
        [master_path],
    )?;
    Ok(())
}

#[tauri::command]
pub async fn repair_clip(
    path: String,
    slot: State<'_, ArchiveSlot>,
) -> Result<RepairedClip, AppError> {
    let db = require_db(&slot)?;
    let file = PathBuf::from(&path);
    let relative = crate::paths::to_archive_relative(&file, db.archive_root())?;
    let repaired = tauri::async_runtime::spawn_blocking(move || repair_in_place(&file))
        .await
        .map_err(|e| AppError::Internal(format!("repair stopped: {e}")))??;
    // The clip is fine either way, so a failure here isn't one of the repair.
    if let Ok(conn) = db.lock() {
        if let Err(e) = forget_results(&conn, &relative) {
            eprintln!("[repair] couldn't reset results for {relative}: {e}");
        }
    }
    Ok(repaired)
}

#[cfg(test)]
mod tests {
    use super::*;

    // Settings of a real 4K front camera.
    const VPS: &[u8] = b"\x40\x01\x0c\x01\xff\xff\x01\x60\0\0\x03\0\xa0\0\0\x03\0\0\x03\0\x99\xac\x09";
    const SPS: &[u8] = b"\x42\x01\x01\x01\x60\0\0\x03\0\xa0\0\0\x03\0\0\x03\0\x99\xa0\x01\xe0\x20\x02\x1c\x58\xd2\xee\x45\x2f\xcd\xc0\x40\x40\x40\x20";
    const PPS: &[u8] = b"\x44\x01\xc0\xf2\x8e\x70\x3b\x34\x27";

    fn track_entry(kind: u32, number: u32, timescale: u32, extra: &[u8]) -> Vec<u8> {
        let mut e = nums([(16 + extra.len()) as u32, kind, number, timescale]);
        e.extend(extra);
        e
    }

    /// An unfinished clip without packets.
    fn start(tracks: &[Vec<u8>]) -> Vec<u8> {
        let mut f = b"\0\0\0\x18ftypmp42\0\0\0\0mp42isom\0\0\0\x01mdat".to_vec();
        f.extend(UNFINISHED_SIZE.to_be_bytes());
        let len = 26 + tracks.iter().map(Vec::len).sum::<usize>();
        f.extend((len as u32).to_be_bytes());
        f.extend(b"camb");
        f.extend([0; 14]);
        f.extend((tracks.len() as u32).to_be_bytes());
        tracks.iter().for_each(|t| f.extend(t));
        f
    }

    fn video_track() -> Vec<u8> {
        let mut extra = nums([1, 3840, 2160, 0]);
        extra.extend(30f32.to_le_bytes());
        track_entry(1, 1, 120_000, &extra)
    }

    fn packet(f: &mut Vec<u8>, track: u32, keyframe: bool, time_us: u64, data: &[u8]) {
        f.extend(nums([track, keyframe as u32]));
        f.extend(time_us.to_be_bytes());
        f.extend((data.len() as u32).to_be_bytes());
        f.extend(data);
    }

    fn keyframe() -> Vec<u8> {
        [VPS, SPS, PPS, b"\x26\x01picture"]
            .iter()
            .flat_map(|n| [&(n.len() as u32).to_be_bytes()[..], n].concat())
            .collect()
    }

    fn gps_sample(lat: i32) -> Vec<u8> {
        let mut s = vec![0u8; 1000];
        let mut put = |at: usize, v: i32| s[at..at + 4].copy_from_slice(&v.to_le_bytes());
        put(0, 1);
        put(0x28, lat);
        put(0x30, 100_000);
        put(0x38, -930_000_000);
        put(0x40, 100_000);
        s
    }

    /// Three seconds of video with sound and GPS, cut off in the last packet.
    fn normal_clip() -> Vec<u8> {
        let mut f = start(&[
            video_track(),
            track_entry(2, 2, 48_000, &[0; 37]),
            track_entry(3, 3, 120_000, &[0; 36]),
        ]);
        packet(&mut f, 0, false, 0, b"thumbnail");
        for i in 0..90u64 {
            let data = if i % 30 == 0 { keyframe() } else { b"\0\0\0\x03\x02\x01x".to_vec() };
            packet(&mut f, 1, i % 30 == 0, 5_000_000 + i * 33_333, &data);
            packet(&mut f, 2, false, 5_000_000 + i * 21_333, b"sound");
            if i % 30 == 0 {
                packet(&mut f, 3, false, 5_000_000 + i * 33_333, &gps_sample(450_000_000));
            }
        }
        packet(&mut f, 1, false, 8_000_000, &[7; 500]);
        f.truncate(f.len() - 100);
        f
    }

    fn write(dir: &Path, data: &[u8]) -> PathBuf {
        let path = dir.join("2026_12_25_154746_00_F.MP4");
        fs::write(&path, data).unwrap();
        path
    }

    #[test]
    fn a_repaired_clip_has_video_sound_and_gps() {
        let dir = tempfile::tempdir().unwrap();
        let data = normal_clip();
        let path = write(dir.path(), &data);
        assert!(is_unfinished(&path));
        assert!(crate::metadata::mp4_probe::probe(&path).is_err());

        let done = repair_in_place(&path).unwrap();
        assert!((done.duration_s - 3.0).abs() < 0.001, "{}", done.duration_s);
        assert_eq!(fs::read(&done.original_path).unwrap(), data);
        assert!(!is_unfinished(&path));

        let meta = crate::metadata::mp4_probe::probe(&path).unwrap();
        assert_eq!((meta.width, meta.height, meta.fps_num), (3840, 2160, 30));
        assert_eq!(crate::gps::shenshu::extract(&path).unwrap().len(), 3);

        let mut mp4 = mp4::read_mp4(File::open(&path).unwrap()).unwrap();
        assert_eq!(mp4.sample_count(1).unwrap(), 90);
        assert_eq!(mp4.sample_count(2).unwrap(), 90);
        assert_eq!(&mp4.read_sample(1, 1).unwrap().unwrap().bytes[..], keyframe());
        assert_eq!(&mp4.read_sample(2, 90).unwrap().unwrap().bytes[..], b"sound");
        // No leftovers besides the original.
        assert_eq!(fs::read_dir(dir.path()).unwrap().count(), 2);
    }

    #[test]
    fn gps_is_track_two_in_a_parking_clip() {
        let mut f = start(&[video_track(), track_entry(3, 2, 120_000, &[0; 36])]);
        for i in 0..3u64 {
            packet(&mut f, 1, i == 0, i * 1_000_000, &keyframe());
            packet(&mut f, 2, false, i * 1_000_000, &gps_sample(450_000_000));
        }
        let dir = tempfile::tempdir().unwrap();
        let path = write(dir.path(), &f);
        // A time-lapse: a second apart when recorded, 30 a second when played.
        let done = repair_in_place(&path).unwrap();
        assert!((done.duration_s - 0.1).abs() < 0.001);
        assert_eq!(crate::gps::shenshu::extract(&path).unwrap().len(), 3);
    }

    /// Video at 30 fps with a checkpoint box at the first boundary. `before`
    /// goes where the filler starts, and `resume` is the first frame after it.
    fn with_checkpoint(before: &[u8], resume: u64) -> Vec<u8> {
        let mut f = start(&[video_track(), track_entry(3, 3, 120_000, &[0; 36])]);
        let frame = |f: &mut Vec<u8>, i: u64| packet(f, 1, true, i * 33_333, &keyframe());
        (0..30).for_each(|i| frame(&mut f, i));
        packet(&mut f, 3, false, 0, &gps_sample(450_000_000));
        f.extend(before);
        f.resize(CHECKPOINT_EVERY as usize, 0);
        f.extend(atom(b"tbgp", &[b"index so far"]));
        (resume..resume + 30).for_each(|i| frame(&mut f, i));
        packet(&mut f, 3, false, resume * 33_333, &gps_sample(450_000_000));
        f
    }

    #[test]
    fn filler_before_a_checkpoint_is_stepped_over() {
        let f = with_checkpoint(&[], 30);
        let c = read_contents(&mut std::io::Cursor::new(&f), f.len() as u64).unwrap();
        assert_eq!(c.tracks[0].samples.len(), 60);
        assert!(c.tracks[0].samples.iter().all(|s| s.delta == 4000));
        assert_eq!(c.tracks[1].samples.len(), 2);
    }

    #[test]
    fn time_lost_to_damage_is_kept_so_the_cameras_stay_in_step() {
        let f = with_checkpoint(&[0xee; 100], 120);
        let c = read_contents(&mut std::io::Cursor::new(&f), f.len() as u64).unwrap();
        assert_eq!(c.tracks[0].samples.len(), 60);
        assert_eq!(c.tracks[0].ticks(), 150 * 4000);
        // One position a second: 0, then the repeats, then second 4.
        assert_eq!(c.tracks[1].samples.len(), 5);
    }

    #[test]
    fn a_clip_that_cannot_be_repaired_is_left_alone() {
        let dir = tempfile::tempdir().unwrap();
        let mut only_part_of_a_frame = start(&[video_track()]);
        packet(&mut only_part_of_a_frame, 1, true, 0, &keyframe());
        only_part_of_a_frame.pop();
        let finished = {
            let mut f = normal_clip();
            f[39] = 99;
            f
        };
        for data in [b"".to_vec(), b"not a video".to_vec(), finished, only_part_of_a_frame] {
            let path = write(dir.path(), &data);
            assert!(repair_in_place(&path).is_err());
            assert_eq!(fs::read(&path).unwrap(), data);
            assert_eq!(fs::read_dir(dir.path()).unwrap().count(), 1);
        }
    }

    #[test]
    fn an_earlier_original_is_never_overwritten() {
        let dir = tempfile::tempdir().unwrap();
        let path = write(dir.path(), &normal_clip());
        let original = with_suffix(&path, ".original");
        fs::write(&original, b"earlier").unwrap();
        assert!(repair_in_place(&path).is_err());
        assert_eq!(fs::read(&original).unwrap(), b"earlier");
        assert_eq!(fs::read(&path).unwrap(), normal_clip());
    }

    /// Real finished clips: the index made from their packets has to match the
    /// one the camera wrote. Needs the maintainer's footage. Run with
    /// `cargo test --release -- --ignored matches_the_cameras_own_index`.
    #[test]
    #[ignore]
    fn matches_the_cameras_own_index() {
        use rayon::prelude::*;
        let root = std::env::var("TRIPVIEWER_TEST_DATA")
            .unwrap_or_else(|_| "/mnt/storage/tripviewer-test-data".into());
        let mut clips: Vec<PathBuf> = Vec::new();
        for set in ["short-merge", "event-day", "edge-cases"] {
            let dir = Path::new(&root).join("master/wolfbox").join(set);
            let files = fs::read_dir(dir).unwrap().map(|e| e.unwrap().path());
            clips.extend(files.filter(|p| p.extension().is_some_and(|e| e == "MP4")));
        }
        assert!(!clips.is_empty());
        let problems: Vec<String> = clips.par_iter().filter_map(|p| compare(p).err()).collect();
        assert!(problems.is_empty(), "{} clips\n{}", clips.len(), problems.join("\n"));
        println!("{} clips match", clips.len());
    }

    /// Cut real finished clips short, as if they had been interrupted, and
    /// compare what the app reads from the repaired file. Also repairs the
    /// real unfinished ones, and leaves the results in `$REPAIR_OUT`.
    #[test]
    #[ignore]
    fn repairs_real_clips() {
        let root = std::env::var("TRIPVIEWER_TEST_DATA")
            .unwrap_or_else(|_| "/mnt/storage/tripviewer-test-data".into());
        let sets = Path::new(&root).join("master/wolfbox");
        let temp = tempfile::tempdir().unwrap();
        let out = std::env::var("REPAIR_OUT").map_or(temp.path().to_path_buf(), PathBuf::from);
        for name in ["2026_12_25_154503_02_F", "2026_12_25_154503_02_I", "2026_12_25_130939_00_F"] {
            let real = sets.join("event-day").join(format!("{name}.MP4"));
            let cut = out.join(format!("cut_{name}.MP4"));
            let mut data = Vec::new();
            File::open(&real).unwrap().take(90_000_000).read_to_end(&mut data).unwrap();
            data[32..40].copy_from_slice(&UNFINISHED_SIZE.to_be_bytes());
            fs::write(&cut, data).unwrap();
            write_repaired(&cut, &cut.with_extension("fixed.MP4")).unwrap();
            let probe = |p: &Path| crate::metadata::mp4_probe::probe(p).unwrap();
            let (a, b) = (probe(&real), probe(&cut.with_extension("fixed.MP4")));
            assert_eq!(
                (a.width, a.height, a.fps_num, a.fps_den, a.codec, a.has_gpmd_track),
                (b.width, b.height, b.fps_num, b.fps_den, b.codec, b.has_gpmd_track)
            );
            let gps = |p: &Path| crate::gps::shenshu::extract_complete(p).unwrap();
            let (a, b) = (gps(&real), gps(&cut.with_extension("fixed.MP4")));
            assert!(!b.is_empty());
            for (x, y) in a.iter().zip(&b) {
                assert_eq!((x.t_offset_s, x.lat, x.lon, x.speed_mps), (y.t_offset_s, y.lat, y.lon, y.speed_mps));
            }
        }
        for entry in fs::read_dir(sets.join("unfinished")).unwrap() {
            let src = entry.unwrap().path();
            let dst = out.join(src.file_name().unwrap());
            match write_repaired(&src, &dst) {
                Ok(s) => println!("{} {s:.2} s", src.display()),
                Err(e) => println!("{} {e}", src.display()),
            }
        }
    }

    fn compare(path: &Path) -> Result<(), String> {
        let name = path.file_name().unwrap().to_string_lossy();
        let mut file = BufReader::new(File::open(path).unwrap());
        let mut head = [0u8; 40];
        file.read_exact(&mut head).unwrap();
        let end = MDAT + u64::from_be_bytes(head[32..40].try_into().unwrap());
        let ours = read_contents(&mut file, end).map_err(|e| format!("{name}: {e}"))?;
        let camera = mp4::read_mp4(File::open(path).unwrap()).unwrap();
        for t in ours.tracks {
            let stbl = &camera.tracks()[&t.number].trak.mdia.minf.stbl;
            let offsets = &stbl.stco.as_ref().unwrap().entries;
            let same = t.samples.len() == offsets.len()
                && t.samples.iter().zip(offsets).all(|(s, o)| s.offset == u64::from(*o))
                && t.samples.iter().map(|s| s.size).eq(stbl.stsz.sample_sizes.iter().copied())
                && stbl.stts.entries.iter().all(|e| e.sample_delta == t.delta)
                && t.ticks() == t.samples.len() as u64 * u64::from(t.delta);
            if !same {
                return Err(format!(
                    "{name}: {:?} has {} samples, the camera's index {}",
                    t.kind,
                    t.samples.len(),
                    offsets.len()
                ));
            }
        }
        Ok(())
    }
}
