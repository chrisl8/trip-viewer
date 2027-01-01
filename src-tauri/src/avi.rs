//! Makes an MP4 of an AVI recording, because browsers can't play AVI.
//!
//! Nothing is re-encoded: the MP4 holds the same H.264 data, only packaged
//! differently, so it doesn't need ffmpeg. The finished file is read back and
//! compared with the AVI before it gets its name. Whatever can't be carried
//! over exactly, such as sound, is refused instead of left out.
//!
//! The chunks are read in order without the index at the end, so a file that was
//! cut off works up to the cut. If the order breaks although there is an index,
//! only a part in the middle is damaged, and the index finds the frames after
//! it. An empty chunk means that the picture before it stays on screen for
//! another frame.
//!
//! GM's recorder loses power when the car is switched off. The file it was
//! writing can then go on with old data from the card: from some block on it
//! holds part of another recording, maybe from another camera. The frame where
//! that starts is part one, part the other, so the MP4 ends before it.

use crate::error::AppError;
use crate::repair::{atom, build_moov, nums, with_suffix, Sample, Track};
use std::fs::{self, File};
use std::io::{BufReader, BufWriter, Read, Seek, SeekFrom, Write};
use std::path::Path;

const FTYP: &[u8] = b"\0\0\0\x20ftypisom\0\0\x02\0isomiso2avc1mp41";
/// After `FTYP`, followed by the SHA-256 of the AVI. Players skip a `free` box.
const SOURCE: &[u8] = b"\0\0\0\x38freetripviewer-avi-2";
/// The same in videos made by v0.9.1, which stopped at the first damaged spot
/// without saying so.
const OLD_SOURCE: &[u8] = b"\0\0\0\x38freetripviewer-avi-1";
const MDAT: usize = FTYP.len() + SOURCE.len() + 32;
/// Far above any dashcam picture.
const MAX_FRAME: u32 = 32_000_000;
/// Enough for 4 million frames.
const MAX_INDEX: u64 = 64_000_000;

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Converted {
    pub duration_s: f64,
    /// The recording was cut short or is damaged, so the MP4 lacks a part of it.
    pub incomplete: bool,
}

struct Avi {
    width: u32,
    height: u32,
    /// `rate / scale` is frames per second.
    rate: u32,
    scale: u32,
    /// Position and size of each frame. Size 0 repeats the one before.
    frames: Vec<(u64, u32)>,
    incomplete: bool,
}

fn unsupported(why: &str) -> AppError {
    AppError::Internal(format!("This AVI can't be converted: {why}."))
}

fn le32(b: &[u8], at: usize) -> u32 {
    u32::from_le_bytes(b[at..at + 4].try_into().unwrap())
}

// ── Reading the AVI ──

fn read_avi<R: Read + Seek>(file: &mut R) -> Result<Avi, AppError> {
    let end = file.seek(SeekFrom::End(0))?;
    let mut head = [0u8; 12];
    file.seek(SeekFrom::Start(0))?;
    file.read_exact(&mut head)
        .map_err(|_| unsupported("it is too short"))?;
    if &head[..4] != b"RIFF" || &head[8..] != b"AVI " {
        return Err(unsupported("it isn't an AVI file"));
    }

    let mut streams = 0u32;
    let mut in_video_header = false;
    // Stream number and format of the video.
    let mut video: Option<(u32, Avi)> = None;
    let mut cut_off = false;
    let mut movi_end = None;
    let mut first_frame = None;
    let mut pos = 0;
    while pos < end {
        let mut h = [0u8; 8];
        file.seek(SeekFrom::Start(pos))?;
        if pos + 8 > end || file.read_exact(&mut h).is_err() {
            cut_off = true;
            break;
        }
        let (id, size) = (&h[..4], le32(&h, 4));
        // Nothing sensible follows a frame that swallowed other frames, so its
        // size doesn't belong to the data after it. Sometimes a damaged frame is
        // followed by good ones; then it stays, because the rest is worth having.
        if !is_known_chunk(id) {
            if let Some((_, avi)) = &mut video {
                if let Some(&last) = avi.frames.last() {
                    if holds_other_frames(&read_frame(file, last)?) {
                        avi.frames.pop();
                        cut_off = true;
                        break;
                    }
                }
            }
        }
        if !id.iter().all(|b| (0x20..0x7f).contains(b)) {
            cut_off = true;
            break;
        }
        let data = pos + 8;
        if id == b"RIFF" || id == b"LIST" {
            let mut kind = [0u8; 4];
            if file.read_exact(&mut kind).is_err() {
                cut_off = true;
                break;
            }
            if &kind == b"movi" && size > 0 {
                movi_end = Some(data + u64::from(size));
            }
            // Go on inside these. Their size may never have been filled in.
            if id == b"RIFF" || [b"hdrl", b"strl", b"movi", b"rec "].contains(&&kind) {
                pos = data + 4;
                continue;
            }
        }
        let next = data + u64::from(size) + u64::from(size & 1);
        if data + u64::from(size) > end {
            // GM's recorder says its index is 8 bytes longer than it is. The
            // index isn't needed, so nothing is lost.
            cut_off = id != b"idx1";
            break;
        }
        let stream = match id {
            [a @ b'0'..=b'9', b @ b'0'..=b'9', ..] => Some(u32::from(a - b'0') * 10 + u32::from(b - b'0')),
            _ => None,
        };
        if id == b"strh" {
            let b = read_chunk(file, size.min(56), 28)?;
            in_video_header = &b[..4] == b"vids";
            if in_video_header {
                if video.is_some() {
                    return Err(unsupported("it holds more than one video"));
                }
                let avi = Avi {
                    width: 0,
                    height: 0,
                    scale: le32(&b, 20),
                    rate: le32(&b, 24),
                    frames: Vec::new(),
                    incomplete: false,
                };
                video = Some((streams, avi));
            }
            streams += 1;
        } else if id == b"strf" && in_video_header {
            let b = read_chunk(file, size.min(40), 20)?;
            if !b[16..20].eq_ignore_ascii_case(b"H264") {
                return Err(unsupported("its video isn't H.264"));
            }
            if let Some((_, avi)) = &mut video {
                avi.width = le32(&b, 4);
                // Negative for pictures stored from the top down.
                avi.height = (le32(&b, 8) as i32).unsigned_abs();
            }
        } else if let Some(stream) = stream {
            match &mut video {
                Some((n, avi)) if *n == stream && matches!(&id[2..], b"dc" | b"db") => {
                    if size > MAX_FRAME {
                        return Err(unsupported("it is damaged"));
                    }
                    first_frame.get_or_insert(data);
                    avi.frames.push((data, size));
                }
                _ if size > 0 => {
                    return Err(unsupported("it holds more than video, such as sound"));
                }
                _ => {}
            }
        }
        pos = next;
    }

    let (_, mut avi) = video.ok_or_else(|| unsupported("it has no video"))?;
    avi.incomplete = cut_off;
    if let (true, Some(first), Some(movi_end)) = (cut_off, first_frame, movi_end) {
        let found = frames_from_index(file, first, movi_end)?.unwrap_or_default();
        let count = |frames: &[(u64, u32)]| frames.iter().filter(|f| f.1 > 0).count();
        if count(&found) > count(&avi.frames) {
            avi.frames = found;
        }
    }
    let fps = f64::from(avi.rate) / f64::from(avi.scale);
    let sizes = 1..=u32::from(u16::MAX);
    if !(1.0..=240.0).contains(&fps) || !sizes.contains(&avi.width) || !sizes.contains(&avi.height) {
        return Err(unsupported("its header isn't readable"));
    }
    Ok(avi)
}

/// The frames according to the index, for a file with damage in the middle.
/// `first` is where the first frame's data starts. A frame that isn't where the
/// index says it is counts as an empty one, so the time stays right.
fn frames_from_index<R: Read + Seek>(
    file: &mut R,
    first: u64,
    movi_end: u64,
) -> Result<Option<Vec<(u64, u32)>>, AppError> {
    let end = file.seek(SeekFrom::End(0))?;
    // GM's recorder counts 4 bytes too many for the list before the index.
    for at in [movi_end, movi_end.saturating_sub(4)] {
        let mut h = [0u8; 8];
        file.seek(SeekFrom::Start(at))?;
        if at + 8 > end || file.read_exact(&mut h).is_err() || &h[..4] != b"idx1" {
            continue;
        }
        let size = u64::from(le32(&h, 4)).min(end - at - 8).min(MAX_INDEX) as usize / 16 * 16;
        let mut index = vec![0u8; size];
        file.read_exact(&mut index)?;
        let Some(start) = (size > 0).then(|| le32(&index, 8)) else {
            return Ok(None);
        };
        let mut frames = Vec::new();
        for entry in index.as_chunks::<16>().0 {
            let (offset, size) = (le32(entry, 8), le32(entry, 12));
            let (Some(offset), b"dc" | b"db") = (offset.checked_sub(start), &entry[2..4]) else {
                return Ok(None);
            };
            let data = first + u64::from(offset);
            file.seek(SeekFrom::Start(data - 8))?;
            // GM's recorder rounds sizes in the index up to an even number.
            let there = file.read_exact(&mut h).is_ok()
                && h[..4] == entry[..4]
                && [le32(&h, 4), le32(&h, 4).saturating_add(1) & !1].contains(&size)
                && size <= MAX_FRAME
                && data + u64::from(size) <= at;
            frames.push((data, if there { le32(&h, 4) } else { 0 }));
        }
        let last = frames.iter().rposition(|f| f.1 > 0);
        frames.truncate(last.map_or(0, |n| n + 1));
        return Ok(Some(frames));
    }
    Ok(None)
}

fn is_known_chunk(id: &[u8]) -> bool {
    matches!(id, b"RIFF" | b"LIST" | b"JUNK" | b"idx1")
        || matches!(id, [b'0'..=b'9', b'0'..=b'9', b'd', b'b' | b'c'])
}

/// Whether there is a chunk header with a frame behind it inside this frame.
fn holds_other_frames(frame: &[u8]) -> bool {
    frame
        .windows(12)
        .any(|w| w[..2].iter().all(u8::is_ascii_digit) && &w[2..4] == b"dc" && w[8..] == [0, 0, 0, 1])
}

fn read_chunk<R: Read>(file: &mut R, size: u32, needed: usize) -> Result<Vec<u8>, AppError> {
    let mut b = vec![0u8; size as usize];
    file.read_exact(&mut b)?;
    if b.len() < needed {
        return Err(unsupported("its header isn't readable"));
    }
    Ok(b)
}

fn read_frame<R: Read + Seek>(file: &mut R, (at, size): (u64, u32)) -> Result<Vec<u8>, AppError> {
    let mut b = vec![0u8; size as usize];
    file.seek(SeekFrom::Start(at))?;
    file.read_exact(&mut b)?;
    Ok(b)
}

// ── H.264 ──

/// Split a frame at its start codes (`00 00 01`). `None` if it isn't in that
/// form. Zeros before a start code and at the end are only padding.
fn units(frame: &[u8]) -> Option<Vec<&[u8]>> {
    let mut starts = Vec::new();
    let mut i = 0;
    while i + 3 <= frame.len() {
        if frame[i..i + 3] == [0, 0, 1] {
            starts.push(i);
            i += 3;
        } else {
            i += 1;
        }
    }
    if frame[..*starts.first()?].iter().any(|b| *b != 0) {
        return None;
    }
    let ends = starts.iter().skip(1).copied().chain([frame.len()]);
    starts
        .iter()
        .zip(ends)
        .map(|(start, end)| {
            let unit = &frame[start + 3..end];
            let len = unit.iter().rposition(|b| *b != 0)? + 1;
            Some(&unit[..len])
        })
        .collect()
}

const SLICE: u8 = 1;
const KEYFRAME: u8 = 5;
const SPS: u8 = 7;
const PPS: u8 = 8;

fn unit_type(unit: &[u8]) -> u8 {
    unit[0] & 0x1f
}

/// Reads bits, without the 03 bytes that keep start codes out of the data.
struct Bits {
    bytes: Vec<u8>,
    at: usize,
}

impl Bits {
    fn new(unit: &[u8]) -> Self {
        let mut bytes = Vec::new();
        // The fields read here are all near the start.
        for &b in unit.iter().skip(1).take(64) {
            if !(b == 3 && bytes.ends_with(&[0, 0])) {
                bytes.push(b);
            }
        }
        Bits { bytes, at: 0 }
    }

    fn bit(&mut self) -> Option<u32> {
        let byte = self.bytes.get(self.at / 8)?;
        let bit = byte >> (7 - self.at % 8) & 1;
        self.at += 1;
        Some(u32::from(bit))
    }

    /// An Exp-Golomb number.
    fn number(&mut self) -> Option<u32> {
        let mut zeros = 0;
        while self.bit()? == 0 {
            zeros += 1;
            if zeros > 31 {
                return None;
            }
        }
        let mut value = 1u32;
        for _ in 0..zeros {
            value = value << 1 | self.bit()?;
        }
        Some(value - 1)
    }
}

/// B-frames are stored in another order than they are shown in, and an AVI
/// doesn't say which.
fn is_b_slice(unit: &[u8]) -> bool {
    let mut bits = Bits::new(unit);
    let kind = bits.number().and_then(|_first_block| bits.number());
    kind.is_some_and(|k| k % 5 == 1)
}

/// The `avc1` entry a player needs to decode the video.
fn video_entry(sps: &[u8], pps: &[u8], width: u32, height: u32) -> Option<Vec<u8>> {
    let mut config = vec![1, *sps.get(1)?, *sps.get(2)?, *sps.get(3)?, 0xff, 0xe1];
    config.extend(u16::try_from(sps.len()).ok()?.to_be_bytes());
    config.extend(sps);
    config.push(1);
    config.extend(u16::try_from(pps.len()).ok()?.to_be_bytes());
    config.extend(pps);
    if matches!(sps[1], 100 | 110 | 122 | 144) {
        let mut bits = Bits::new(sps);
        bits.at = 24;
        let _id = bits.number()?;
        let colour = bits.number()?;
        if colour == 3 {
            bits.bit()?;
        }
        let (luma, chroma) = (bits.number()?, bits.number()?);
        if colour > 3 || luma > 6 || chroma > 6 {
            return None;
        }
        config.extend([0xfc | colour as u8, 0xf8 | luma as u8, 0xf8 | chroma as u8, 0]);
    }
    Some(atom(
        b"avc1",
        &[
            &nums([0, 1, 0, 0, 0, 0]),
            &nums([width << 16 | height]),
            &nums([0x0048_0000, 0x0048_0000, 0]),
            &[0, 1],
            &[0; 32],
            &[0, 0x18, 0xff, 0xff],
            &atom(b"avcC", &[&config]),
        ],
    ))
}

// ── Writing the MP4 ──

/// Remember a setting. False if it isn't the same as before.
fn same_setting(slot: &mut Option<Vec<u8>>, unit: &[u8]) -> bool {
    slot.get_or_insert_with(|| unit.to_vec()) == unit
}

/// If the video format changes, `avi` is shortened to the frames before that:
/// an MP4 has one format, and the rest is most likely another recording.
fn write_mp4<R: Read + Seek>(
    avi: &mut Avi,
    input: &mut R,
    hash: &[u8; 32],
    dst: &Path,
) -> Result<(), AppError> {
    // Finer than one tick per frame, which some players round badly.
    let finer = if avi.rate < 1000 { 1000 } else { 1 };
    let frame_ticks = avi
        .scale
        .checked_mul(finer)
        .ok_or_else(|| unsupported("its header isn't readable"))?;

    let mut out = BufWriter::new(File::create(dst)?);
    out.write_all(FTYP)?;
    out.write_all(SOURCE)?;
    out.write_all(hash)?;
    out.write_all(b"\0\0\0\x01mdat\0\0\0\0\0\0\0\0")?;
    let mut offset = MDAT as u64 + 16;
    let (mut sps, mut pps) = (None, None);
    let mut samples: Vec<Sample> = Vec::new();
    let mut waiting = 0;
    for i in 0..avi.frames.len() {
        let frame = avi.frames[i];
        if frame.1 == 0 {
            match samples.last_mut() {
                Some(last) => last.delta += frame_ticks,
                None => waiting += frame_ticks,
            }
            continue;
        }
        let data = read_frame(input, frame)?;
        let units = units(&data).ok_or_else(|| unsupported("a frame isn't readable"))?;
        let same_format = units.iter().all(|unit| match unit_type(unit) {
            SPS => same_setting(&mut sps, unit),
            PPS => same_setting(&mut pps, unit),
            _ => true,
        });
        if !same_format {
            avi.frames.truncate(i);
            avi.incomplete = true;
            break;
        }
        let mut sample = Sample { offset, size: 0, delta: frame_ticks + waiting, keyframe: false };
        waiting = 0;
        for unit in units {
            match unit_type(unit) {
                KEYFRAME => sample.keyframe = true,
                SLICE if is_b_slice(unit) => {
                    return Err(unsupported("its frames aren't stored in order"));
                }
                _ => {}
            }
            out.write_all(&(unit.len() as u32).to_be_bytes())?;
            out.write_all(unit)?;
            sample.size += 4 + unit.len() as u32;
        }
        offset += u64::from(sample.size);
        samples.push(sample);
    }
    if offset > u64::from(u32::MAX) {
        return Err(unsupported("it is over 4 GB"));
    }
    if !samples.iter().any(|s| s.keyframe) {
        return Err(unsupported("it has no complete picture"));
    }
    let entry = sps
        .zip(pps)
        .and_then(|(sps, pps)| video_entry(&sps, &pps, avi.width, avi.height))
        .ok_or_else(|| unsupported("its video format isn't readable"))?;

    let track = Track::video(avi.rate * finer, avi.width, avi.height, samples);
    out.write_all(&build_moov(&[track], &entry))?;
    out.seek(SeekFrom::Start(MDAT as u64 + 8))?;
    out.write_all(&(offset - MDAT as u64).to_be_bytes())?;
    out.into_inner()
        .map_err(|e| AppError::Io(e.into_error()))?
        .sync_all()?;
    Ok(())
}

/// Read the MP4 the way the rest of the app does, and compare every frame with
/// the AVI, including how long it is shown. Returns its length in seconds.
fn check<R: Read + Seek>(avi: &Avi, input: &mut R, mp4: &Path) -> Result<f64, AppError> {
    let failed = || AppError::Internal("The MP4 didn't match the AVI, so it wasn't kept.".into());
    let mut reader =
        mp4::read_mp4(File::open(mp4)?).map_err(|e| AppError::Parse(e.to_string()))?;
    let (&id, track) = reader.tracks().iter().next().ok_or_else(failed)?;
    let (count, timescale) = (track.sample_count(), f64::from(track.timescale()));
    let frame_s = f64::from(avi.scale) / f64::from(avi.rate);

    let mut n = 0;
    for (i, &frame) in avi.frames.iter().enumerate().filter(|(_, f)| f.1 > 0) {
        n += 1;
        let sample = reader
            .read_sample(id, n)
            .map_err(|e| AppError::Parse(e.to_string()))?
            .ok_or_else(failed)?;
        let data = read_frame(input, frame)?;
        let mut rest: &[u8] = &sample.bytes;
        for unit in units(&data).ok_or_else(failed)? {
            let len = (unit.len() as u32).to_be_bytes();
            rest = rest
                .strip_prefix(&len)
                .and_then(|r| r.strip_prefix(unit))
                .ok_or_else(failed)?;
        }
        // The first frame also covers any empty ones before it.
        let shown_at = if n == 1 { 0.0 } else { i as f64 * frame_s };
        if !rest.is_empty() || (sample.start_time as f64 / timescale - shown_at).abs() > 0.001 {
            return Err(failed());
        }
    }
    let duration_s = crate::metadata::mp4_probe::probe(mp4)?.duration_s;
    let expected_s = avi.frames.len() as f64 * frame_s;
    if n != count || (duration_s - expected_s).abs() > 0.1 {
        return Err(failed());
    }
    Ok(duration_s)
}

pub struct Source {
    /// The SHA-256 of the AVI.
    pub hash: [u8; 32],
    /// Made by v0.9.1, so it may stop at a damaged spot.
    pub old: bool,
}

/// What `convert` made this file from. `None` for any other file, also an MP4
/// that someone made of the same AVI.
pub fn source(mp4: &Path) -> Option<Source> {
    let mut head = [0u8; MDAT];
    File::open(mp4).ok()?.read_exact(&mut head).ok()?;
    let rest = head.strip_prefix(FTYP)?;
    let old = rest.starts_with(OLD_SOURCE);
    let hash = rest.strip_prefix(if old { OLD_SOURCE } else { SOURCE })?;
    Some(Source { hash: hash.try_into().ok()?, old })
}

pub fn source_hash(mp4: &Path) -> Option<[u8; 32]> {
    source(mp4).map(|s| s.hash)
}

/// Whether the MP4 has every picture of the AVI, so that nothing is lost
/// without the AVI. Counts them; `convert` already compared them.
pub fn holds_everything(mp4: &Path, avi: &Path) -> Result<bool, AppError> {
    let avi = read_avi(&mut BufReader::new(File::open(avi)?))?;
    let frames = avi.frames.iter().filter(|f| f.1 > 0).count();
    let mp4 = mp4::read_mp4(File::open(mp4)?).map_err(|e| AppError::Parse(e.to_string()))?;
    let samples = mp4.tracks().values().next().map_or(0, |t| t.sample_count());
    Ok(!avi.incomplete && frames == samples as usize)
}

/// Make an MP4 of `src` at `dst`, which must not exist yet. `src` is only read.
/// `hash` is its SHA-256, which the MP4 remembers.
pub fn convert(src: &Path, hash: &[u8; 32], dst: &Path) -> Result<Converted, AppError> {
    if dst.try_exists()? {
        return Err(AppError::Internal(format!("{} already exists.", dst.display())));
    }
    let mut input = BufReader::new(File::open(src)?);
    let mut avi = read_avi(&mut input)?;
    let new = with_suffix(dst, ".converting");
    let result = write_mp4(&mut avi, &mut input, hash, &new)
        .and_then(|()| check(&avi, &mut input, &new))
        .and_then(|duration_s| {
            // Keep the recording's date.
            if let Ok(modified) = input.get_ref().metadata().and_then(|m| m.modified()) {
                let _ = File::options()
                    .write(true)
                    .open(&new)
                    .and_then(|f| f.set_modified(modified));
            }
            fs::rename(&new, dst)?;
            Ok(Converted { duration_s, incomplete: avi.incomplete })
        });
    if result.is_err() {
        let _ = fs::remove_file(&new);
    }
    result
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use std::path::PathBuf;

    // Settings of a real GM Surround Vision Recorder clip (960x540).
    const REAL_SPS: &[u8] = b"\x27\x64\0\x28\xac\x17\x2a\x03\xc0\x45\xfb\x80\x20";
    const REAL_PPS: &[u8] = b"\x28\xfe\x1e\x2c";
    // First block 0, then the slice type: 7 (I) or 5 (P) or 6 (B).
    const I_SLICE: &[u8] = b"\x25\x88\x80\x10picture";
    const P_SLICE: &[u8] = b"\x21\x9a\x10change";
    const B_SLICE: &[u8] = b"\x01\x9e\x10change";

    fn chunk(id: &[u8; 4], data: &[u8]) -> Vec<u8> {
        let mut c = id.to_vec();
        c.extend((data.len() as u32).to_le_bytes());
        c.extend(data);
        c.resize(c.len() + data.len() % 2, 0);
        c
    }

    fn list(kind: &[u8; 4], parts: &[Vec<u8>]) -> Vec<u8> {
        chunk(b"LIST", &[kind.to_vec(), parts.concat()].concat())
    }

    fn stream(kind: &[u8; 4], format: &[u8; 4]) -> Vec<u8> {
        let mut h = [0u8; 56];
        h[..4].copy_from_slice(kind);
        h[20..24].copy_from_slice(&1u32.to_le_bytes());
        h[24..28].copy_from_slice(&30u32.to_le_bytes());
        let mut f = [0u8; 40];
        f[4..8].copy_from_slice(&960u32.to_le_bytes());
        f[8..12].copy_from_slice(&540u32.to_le_bytes());
        f[16..20].copy_from_slice(format);
        list(b"strl", &[chunk(b"strh", &h), chunk(b"strf", &f)])
    }

    fn avi_with(streams: &[Vec<u8>], chunks: &[Vec<u8>]) -> Vec<u8> {
        let body = [
            b"AVI ".to_vec(),
            list(b"hdrl", &[chunk(b"avih", &[0; 56]), streams.concat()]),
            chunk(b"JUNK", b"odd"),
            list(b"movi", chunks),
            chunk(b"idx1", b"not used"),
        ];
        chunk(b"RIFF", &body.concat())
    }

    fn frame(units: &[&[u8]]) -> Vec<u8> {
        let data: Vec<u8> = units.iter().flat_map(|u| [b"\0\0\0\x01", *u].concat()).collect();
        chunk(b"00dc", &data)
    }

    fn keyframe() -> Vec<u8> {
        frame(&[REAL_SPS, REAL_PPS, I_SLICE])
    }

    fn avi(chunks: &[Vec<u8>]) -> Vec<u8> {
        avi_with(&[stream(b"vids", b"H264")], chunks)
    }

    /// A short clip that converts. `n` makes it different from others.
    pub(crate) fn sample(n: u8) -> Vec<u8> {
        avi(&[keyframe(), frame(&[&[P_SLICE, &[n + 1]].concat()])])
    }

    /// A longer clip. Two of them start the same way.
    pub(crate) fn long_sample(frames: usize) -> Vec<u8> {
        let more = std::iter::repeat_n(frame(&[P_SLICE]), frames - 1);
        avi(&std::iter::once(keyframe()).chain(more).collect::<Vec<_>>())
    }

    /// Make a video look as if v0.9.1 had made it.
    pub(crate) fn mark_old(mp4: &Path) {
        let mut bytes = fs::read(mp4).unwrap();
        bytes[FTYP.len()..][..OLD_SOURCE.len()].copy_from_slice(OLD_SOURCE);
        fs::write(mp4, bytes).unwrap();
        assert!(source(mp4).unwrap().old);
    }

    fn run(bytes: &[u8]) -> (tempfile::TempDir, PathBuf, Result<Converted, AppError>) {
        let dir = tempfile::tempdir().unwrap();
        let (src, dst) = (dir.path().join("a.avi"), dir.path().join("a.mp4"));
        fs::write(&src, bytes).unwrap();
        let result = convert(&src, &[7; 32], &dst);
        assert_eq!(fs::read(&src).unwrap(), bytes, "the AVI must never change");
        let files = fs::read_dir(dir.path()).unwrap().count();
        assert_eq!(files, if result.is_ok() { 2 } else { 1 }, "no leftovers");
        (dir, dst, result)
    }

    fn refusal(bytes: &[u8]) -> String {
        run(bytes).2.unwrap_err().to_string()
    }

    #[test]
    fn makes_a_playable_mp4_and_keeps_empty_frames_as_time() {
        let short_codes = chunk(b"00dc", &[b"\0\0\x01", P_SLICE, b"\0\0\x01", P_SLICE, b"\0\0"].concat());
        let empty = chunk(b"00dc", b"");
        let clip = avi(&[
            empty.clone(),
            keyframe(),
            empty.clone(),
            empty,
            frame(&[P_SLICE]),
            short_codes,
            keyframe(),
        ]);
        let (_dir, dst, result) = run(&clip);
        let made = result.unwrap();
        assert_eq!(source_hash(&dst), Some([7; 32]));
        assert!(!made.incomplete);
        assert!((made.duration_s - 7.0 / 30.0).abs() < 0.001);
        let meta = crate::metadata::mp4_probe::probe(&dst).unwrap();
        assert_eq!((meta.width, meta.height, meta.codec.as_str()), (960, 540, "h264"));
        let mut mp4 = mp4::read_mp4(File::open(&dst).unwrap()).unwrap();
        let samples: Vec<_> = (1..=4).map(|n| mp4.read_sample(1, n).unwrap().unwrap()).collect();
        let shown: Vec<_> = samples.iter().map(|s| (s.start_time, s.is_sync)).collect();
        assert_eq!(shown, [(0, true), (4000, false), (5000, false), (6000, true)]);
    }

    #[test]
    fn a_file_that_was_cut_off_works_up_to_the_cut() {
        let whole = avi(&[keyframe(), frame(&[P_SLICE]), frame(&[P_SLICE])]);
        let end = whole.windows(4).rposition(|w| w == b"00dc").unwrap() + 12;
        let made = run(&whole[..end]).2.unwrap();
        assert!(made.incomplete);
        assert!((made.duration_s - 2.0 / 30.0).abs() < 0.001);
    }

    #[test]
    fn knows_whether_the_mp4_holds_everything() {
        let dir = tempfile::tempdir().unwrap();
        let [whole, cut, mp4, short] = ["a.avi", "b.avi", "a.mp4", "b.mp4"].map(|n| dir.path().join(n));
        let clip = long_sample(5);
        fs::write(&whole, &clip).unwrap();
        fs::write(&cut, &clip[..clip.len() - 40]).unwrap();
        convert(&whole, &[7; 32], &mp4).unwrap();
        convert(&cut, &[7; 32], &short).unwrap();
        assert!(holds_everything(&mp4, &whole).unwrap());
        assert!(!holds_everything(&short, &whole).unwrap());
        // As good as it gets, but the AVI ends with a part of a frame.
        assert!(!holds_everything(&short, &cut).unwrap());
    }

    #[test]
    fn an_index_that_claims_to_be_longer_is_not_a_cut() {
        let mut clip = avi(&[keyframe(), frame(&[P_SLICE])]);
        let at = clip.windows(4).rposition(|w| w == b"idx1").unwrap() + 4;
        clip[at] += 8;
        assert!(!run(&clip).2.unwrap().incomplete);
    }

    #[test]
    fn refuses_what_it_cannot_keep() {
        let sound = [stream(b"vids", b"H264"), stream(b"auds", b"\0\0\0\0")];
        let with_sound = avi_with(&sound, &[keyframe(), chunk(b"01wb", b"beep")]);
        assert!(refusal(&with_sound).contains("sound"));
        // A sound track without any sound in it loses nothing.
        assert!(run(&avi_with(&sound, &[keyframe()])).2.is_ok());

        let other = avi_with(&[stream(b"vids", b"MJPG")], &[keyframe()]);
        assert!(refusal(&other).contains("H.264"));
        assert!(refusal(&avi(&[keyframe(), frame(&[B_SLICE])])).contains("order"));
        assert!(refusal(&avi(&[keyframe(), chunk(b"00dc", b"junk")])).contains("frame"));
        assert!(refusal(&avi(&[frame(&[P_SLICE])])).contains("picture"));
        assert!(refusal(&avi(&[])).contains("picture"));
        assert!(refusal(b"RIFF\0\0\0\0WAVEfmt ").contains("AVI"));
        assert!(refusal(b"").contains("short"));
    }

    #[test]
    fn stops_where_the_video_format_changes() {
        let changed = frame(&[REAL_SPS, b"\x28\xfe\x1e\x2d", I_SLICE]);
        let clip = avi(&[keyframe(), frame(&[P_SLICE]), changed.clone(), keyframe()]);
        let (_dir, dst, result) = run(&clip);
        let made = result.unwrap();
        assert!(made.incomplete);
        assert!((made.duration_s - 2.0 / 30.0).abs() < 0.001);
        let mp4 = mp4::read_mp4(File::open(&dst).unwrap()).unwrap();
        assert_eq!(mp4.sample_count(1).unwrap(), 2);

        // Two formats in the first frame leave nothing to keep.
        let both = frame(&[REAL_SPS, REAL_PPS, I_SLICE, b"\x28\xfe\x1e\x2d", I_SLICE]);
        assert!(refusal(&avi(&[both, keyframe()])).contains("picture"));
    }

    #[test]
    fn leaves_out_the_frame_where_another_recording_starts() {
        // The frame says how long it was meant to be, but another recording
        // with the same format takes over inside it.
        let spliced = |after: &[u8]| {
            let mut clip = avi(&[keyframe(), frame(&[P_SLICE])]);
            clip.truncate(clip.windows(4).rposition(|w| w == b"idx1").unwrap());
            let inside = [frame(&[P_SLICE]), keyframe(), b"half a fra".to_vec()].concat();
            clip.extend(chunk(b"00dc", &[b"\0\0\0\x01", P_SLICE, &inside[..]].concat()));
            clip.extend(after);
            clip
        };
        // What follows can look like a chunk by accident.
        for after in [&b"\xa1Z*_me, and so on"[..], b"abcd\x04\0\0\0me, "] {
            let made = run(&spliced(after)).2.unwrap();
            assert!(made.incomplete);
            assert!((made.duration_s - 2.0 / 30.0).abs() < 0.001);
        }
        // Good frames follow, so only this one is damaged.
        let made = run(&spliced(&keyframe())).2.unwrap();
        assert!(!made.incomplete);
        assert!((made.duration_s - 4.0 / 30.0).abs() < 0.001);
    }

    #[test]
    fn the_index_finds_the_frames_after_a_damaged_part() {
        let p = |n: u8| frame(&[&[P_SLICE, &[n]].concat()]);
        let frames = [keyframe(), p(1), p(2), p(3), keyframe(), p(4)];
        let mut index = Vec::new();
        let mut offset = 4u32;
        for f in &frames {
            let size = le32(f, 4);
            index.extend(b"00dc\0\0\0\0");
            index.extend(offset.to_le_bytes());
            index.extend((size + size % 2).to_le_bytes());
            offset += f.len() as u32;
        }
        let mut clip = avi(&frames);
        let movi = clip.windows(4).position(|w| w == b"movi").unwrap();
        clip.truncate(movi + offset as usize);
        clip.extend(chunk(b"idx1", &index));
        assert!(!run(&clip).2.unwrap().incomplete);

        // Garbage over the headers of the second and third frames.
        let at = movi + 4 + frames[0].len();
        clip[at + 4..at + frames[1].len() + 12].fill(0xa5);
        for list_size_off_by in [0, 4] {
            let mut clip = clip.clone();
            let size = le32(&clip, movi - 4) + list_size_off_by;
            clip[movi - 4..movi].copy_from_slice(&size.to_le_bytes());
            let (_dir, dst, result) = run(&clip);
            let made = result.unwrap();
            assert!(made.incomplete);
            assert!((made.duration_s - 6.0 / 30.0).abs() < 0.001);
            let mut mp4 = mp4::read_mp4(File::open(&dst).unwrap()).unwrap();
            let starts: Vec<_> = (1..=mp4.sample_count(1).unwrap())
                .map(|n| mp4.read_sample(1, n).unwrap().unwrap().start_time)
                .collect();
            assert_eq!(starts, [0, 3000, 4000, 5000]);
        }
    }

    #[test]
    fn never_replaces_a_file() {
        let dir = tempfile::tempdir().unwrap();
        let (src, dst) = (dir.path().join("a.avi"), dir.path().join("a.mp4"));
        fs::write(&src, avi(&[keyframe()])).unwrap();
        fs::write(&dst, b"mine").unwrap();
        assert!(convert(&src, &[7; 32], &dst).is_err());
        assert_eq!(source_hash(&dst), None);
        assert_eq!(fs::read(&dst).unwrap(), b"mine");
    }

    #[test]
    fn the_check_notices_a_single_changed_byte() {
        let dir = tempfile::tempdir().unwrap();
        let (src, dst) = (dir.path().join("a.avi"), dir.path().join("a.mp4"));
        fs::write(&src, avi(&[keyframe(), frame(&[P_SLICE])])).unwrap();
        convert(&src, &[7; 32], &dst).unwrap();
        let mut bytes = fs::read(&dst).unwrap();
        let at = bytes.windows(6).position(|w| w == b"change").unwrap();
        bytes[at] ^= 1;
        fs::write(&dst, bytes).unwrap();
        let mut input = File::open(&src).unwrap();
        let avi = read_avi(&mut input).unwrap();
        assert!(check(&avi, &mut input, &dst).is_err());
    }

    /// AVI_CLIPS=<folder> cargo test … avi:: -- --ignored --nocapture
    /// Writes the MP4s to AVI_OUT, to compare them with ffmpeg.
    #[test]
    #[ignore]
    fn converts_real_clips() {
        let folder = std::env::var("AVI_CLIPS").expect("set AVI_CLIPS");
        let out = PathBuf::from(std::env::var("AVI_OUT").expect("set AVI_OUT"));
        for entry in fs::read_dir(folder).unwrap() {
            let src = entry.unwrap().path();
            if src.extension().is_some_and(|e| e.eq_ignore_ascii_case("avi")) {
                let dst = out.join(src.file_stem().unwrap()).with_extension("mp4");
                let start = std::time::Instant::now();
                let hash = crate::import::hasher::hash_file(&src).unwrap();
                // Damaged clips may be refused.
                let made = convert(&src, &hash, &dst).map_err(|e| e.to_string());
                println!("{} {made:?} in {:?}", dst.display(), start.elapsed());
            }
        }
    }
}
