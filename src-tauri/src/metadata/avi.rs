//! Read GM Surround Vision AVI headers and repackage H.264 as MP4 for playback.
//! Pure Rust, lossless, and read-only with respect to the original recordings.

use crate::error::AppError;
use crate::model::ChannelMeta;
use sha2::{Digest, Sha256};
use std::fs::{self, File};
use std::io::{BufReader, BufWriter, Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

const MAX_FRAME: u32 = 32 * 1024 * 1024;
const CACHE_LIMIT: u64 = 1536 * 1024 * 1024;

#[derive(Default)]
struct Info {
    width: u32,
    height: u32,
    timescale: u32,
    delta: u32,
    frames: u32,
    codec: String,
    extra: Vec<u8>,
    stream: usize,
    found_video: bool,
}

struct Frame {
    offset: u64,
    size: u32,
}

fn bad(message: &str) -> AppError {
    AppError::Parse(format!("AVI: {message}"))
}

pub fn is_avi(path: &Path) -> bool {
    path.extension()
        .and_then(|e| e.to_str())
        .is_some_and(|e| e.eq_ignore_ascii_case("avi"))
}

fn le(data: &[u8], at: usize) -> u32 {
    data.get(at..at + 4)
        .map(|b| u32::from_le_bytes([b[0], b[1], b[2], b[3]]))
        .unwrap_or(0)
}

fn codec_name(code: &[u8]) -> Option<&'static str> {
    match code.to_ascii_lowercase().as_slice() {
        b"h264" | b"x264" | b"avc1" | b"davc" => Some("h264"),
        b"hevc" | b"h265" | b"hvc1" | b"hev1" => Some("hevc"),
        _ => None,
    }
}

fn read_chunk(file: &mut BufReader<File>, at: u64, size: u64) -> Result<Vec<u8>, AppError> {
    file.seek(SeekFrom::Start(at))?;
    let mut data = vec![0; size as usize];
    file.read_exact(&mut data)?;
    Ok(data)
}

#[derive(Clone, Copy, PartialEq)]
enum Region {
    Root,
    Other,
    Header,
    Stream(usize),
    Odml,
    Movie,
}

struct Level {
    at: u64,
    end: u64,
    region: Region,
}

/// Read AVI headers and, when requested, locate every video frame.
/// Includes OpenDML AVIX continuations. Scanning itself skips frame data.
fn inspect(path: &Path, mut frames: Option<&mut Vec<Frame>>) -> Result<Info, AppError> {
    let mut file = BufReader::new(File::open(path)?);
    let len = file.get_ref().metadata()?.len();
    let mut signature = [0u8; 12];
    file.read_exact(&mut signature)?;
    if &signature[..4] != b"RIFF" || &signature[8..] != b"AVI " {
        return Err(bad("not an AVI file"));
    }

    let mut info = Info::default();
    let mut streams = 0usize;
    let mut avih = Vec::new();
    let mut strh = Vec::new();
    let mut strf = Vec::new();
    let mut odml_frames = 0;
    let mut counted_frames = 0u32;
    let mut stack = vec![Level {
        at: 0,
        end: len,
        region: Region::Root,
    }];

    while let Some(level) = stack.last_mut() {
        if level.at + 8 > level.end {
            stack.pop();
            continue;
        }
        let at = level.at;
        let end = level.end;
        let region = level.region;
        file.seek(SeekFrom::Start(at))?;
        let mut h = [0u8; 8];
        file.read_exact(&mut h)?;
        let id = [h[0], h[1], h[2], h[3]];
        let size = le(&h, 4);
        let data = at + 8;
        let mut chunk_end = data + u64::from(size);

        if &id == b"RIFF" || &id == b"LIST" {
            if size < 4 || data + 4 > end {
                return Err(bad("invalid RIFF list"));
            }
            let mut kind = [0u8; 4];
            file.read_exact(&mut kind)?;
            if &id == b"RIFF" && (size == 0 || size == u32::MAX) {
                chunk_end = end;
            }
            // Keep complete frames from a recording interrupted at its end.
            chunk_end = chunk_end.min(end);
            level.at = (chunk_end + u64::from(size & 1)).min(end);

            let nested = match &kind {
                b"AVI " | b"AVIX" if region == Region::Root && &id == b"RIFF" => Region::Other,
                b"hdrl" if region == Region::Other => Region::Header,
                b"strl" if region == Region::Header => {
                    streams += 1;
                    Region::Stream(streams - 1)
                }
                b"odml" if region == Region::Header => Region::Odml,
                b"movi" if region == Region::Other => Region::Movie,
                b"rec " if region == Region::Movie => Region::Movie,
                _ => continue,
            };
            if nested == Region::Movie && region != Region::Movie && frames.is_none() {
                // Normal files declare their length in the header.
                let stream_frames = le(&strh, 32);
                if stream_frames > 0 || le(&avih, 16) > 0 || odml_frames > 0 {
                    break;
                }
            }
            if stack.len() >= 16 {
                return Err(bad("RIFF lists are nested too deeply"));
            }
            stack.push(Level {
                at: data + 4,
                end: chunk_end,
                region: nested,
            });
            continue;
        }

        if chunk_end > end {
            // Don't read a truncated frame.
            stack.pop();
            continue;
        }
        level.at = (chunk_end + u64::from(size & 1)).min(end);
        match (region, &id) {
            (Region::Header, b"avih") if size >= 40 => {
                avih = read_chunk(&mut file, data, 40)?;
            }
            (Region::Stream(index), b"strh") if size >= 36 => {
                let value = read_chunk(&mut file, data, 36)?;
                if !info.found_video && &value[..4] == b"vids" {
                    info.found_video = true;
                    info.stream = index;
                    strh = value;
                }
            }
            (Region::Stream(index), b"strf") if info.found_video && info.stream == index => {
                if (40..=65536).contains(&size) {
                    strf = read_chunk(&mut file, data, u64::from(size))?;
                }
            }
            (Region::Odml, b"dmlh") if size >= 4 => {
                odml_frames = le(&read_chunk(&mut file, data, 4)?, 0);
            }
            (Region::Movie, _) if info.found_video => {
                let expected = format!("{:02}", info.stream);
                if &id[..2] == expected.as_bytes() && (&id[2..] == b"dc" || &id[2..] == b"db") {
                    counted_frames = counted_frames.saturating_add(1);
                    if let Some(out) = frames.as_deref_mut() {
                        if size > MAX_FRAME {
                            return Err(bad("video frame is too large"));
                        }
                        out.push(Frame { offset: data, size });
                    }
                }
            }
            _ => {}
        }
    }

    if !info.found_video {
        return Err(AppError::NotVideo(path.to_string_lossy().into_owned()));
    }
    let format_codec = strf.get(16..20).and_then(codec_name);
    let handler_codec = strh.get(4..8).and_then(codec_name);
    info.codec = format_codec
        .or(handler_codec)
        .unwrap_or("unknown")
        .to_string();
    info.width = le(&strf, 4);
    info.height = (le(&strf, 8) as i32).unsigned_abs();
    if info.width == 0 {
        info.width = le(&avih, 32);
    }
    if info.height == 0 {
        info.height = (le(&avih, 36) as i32).unsigned_abs();
    }
    if info.width == 0 || info.height == 0 || info.width > 65535 || info.height > 65535 {
        return Err(bad("invalid video dimensions"));
    }
    info.timescale = le(&strh, 24);
    info.delta = le(&strh, 20);
    if info.timescale == 0 || info.delta == 0 {
        info.timescale = 1_000_000;
        info.delta = le(&avih, 0);
    }
    if info.delta == 0 {
        return Err(bad("invalid frame rate"));
    }

    let declared = le(&strh, 32).max(le(&avih, 16)).max(odml_frames);
    info.frames = if let Some(out) = frames {
        out.len().min(u32::MAX as usize) as u32
    } else if declared > 0 {
        declared
    } else {
        counted_frames
    };
    if info.frames == 0 {
        return Err(bad("no video frames"));
    }
    if strf.len() > 40 {
        info.extra = strf[40..].to_vec();
    }
    Ok(info)
}

pub fn probe(path: &Path) -> Result<ChannelMeta, AppError> {
    let info = inspect(path, None)?;
    Ok(ChannelMeta {
        duration_s: f64::from(info.frames) * f64::from(info.delta) / f64::from(info.timescale),
        width: info.width,
        height: info.height,
        fps_num: info.timescale,
        fps_den: info.delta,
        codec: info.codec,
        has_gpmd_track: false,
    })
}

fn start_code(data: &[u8], from: usize) -> Option<usize> {
    data.get(from..)?
        .windows(3)
        .position(|w| w == [0, 0, 1])
        .map(|p| p + from)
}

fn annex_b(data: &[u8]) -> Vec<&[u8]> {
    let mut out = Vec::new();
    let Some(mut start) = start_code(data, 0) else {
        return out;
    };
    loop {
        let begin = start + 3;
        let next = start_code(data, begin);
        let mut end = next.unwrap_or(data.len());
        while end > begin && data[end - 1] == 0 {
            end -= 1;
        }
        if end > begin {
            out.push(&data[begin..end]);
        }
        match next {
            Some(n) => start = n,
            None => break,
        }
    }
    out
}

/// AVI normally stores H.264 with Annex B start codes. Also accept
/// four-byte length-prefixed NAL units.
fn nal_units(data: &[u8]) -> Result<Vec<&[u8]>, AppError> {
    if data.starts_with(&[0, 0, 1]) || data.starts_with(&[0, 0, 0, 1]) {
        return Ok(annex_b(data));
    }
    let mut out = Vec::new();
    let mut rest = data;
    while rest.len() >= 4 {
        let len = u32::from_be_bytes([rest[0], rest[1], rest[2], rest[3]]) as usize;
        let nal = rest
            .get(4..)
            .and_then(|r| r.get(..len))
            .ok_or_else(|| bad("invalid H.264 frame"))?;
        if nal.is_empty() {
            return Err(bad("invalid H.264 frame"));
        }
        out.push(nal);
        rest = &rest[4 + len..];
    }
    if !rest.is_empty() {
        return Err(bad("invalid H.264 frame"));
    }
    Ok(out)
}

#[derive(Default)]
struct Parameters {
    sps: Vec<Vec<u8>>,
    pps: Vec<Vec<u8>>,
}

impl Parameters {
    fn collect(&mut self, nals: &[&[u8]]) -> Result<(), AppError> {
        for nal in nals {
            let list = match nal[0] & 0x1f {
                7 => &mut self.sps,
                8 => &mut self.pps,
                _ => continue,
            };
            if nal.len() > usize::from(u16::MAX) || (nal[0] & 0x1f == 7 && nal.len() < 4) {
                return Err(bad("invalid H.264 parameter set"));
            }
            if !list.iter().any(|p| p.as_slice() == *nal) {
                if list.len() >= 31 {
                    return Err(bad("too many H.264 parameter sets"));
                }
                list.push(nal.to_vec());
            }
        }
        Ok(())
    }

    fn video_entry(&self, width: u32, height: u32) -> Result<Vec<u8>, AppError> {
        let sps = self
            .sps
            .first()
            .ok_or_else(|| bad("H.264 SPS is missing"))?;
        if self.pps.is_empty() {
            return Err(bad("H.264 PPS is missing"));
        }
        let mut config = vec![1, sps[1], sps[2], sps[3], 0xff, 0xe0 | self.sps.len() as u8];
        for (i, list) in [&self.sps, &self.pps].into_iter().enumerate() {
            if i == 1 {
                config.push(list.len() as u8);
            }
            for p in list {
                config.extend((p.len() as u16).to_be_bytes());
                config.extend(p);
            }
        }
        let mut name = [0u8; 32];
        name[..11].copy_from_slice(b"\x0aAVC Coding");
        Ok(atom(
            b"avc1",
            &[
                &nums([0, 1, 0, 0, 0, 0]),
                &nums([width << 16 | height]),
                &nums([0x0048_0000, 0x0048_0000, 0]),
                &[0, 1],
                &name,
                &[0, 0x18, 0xff, 0xff],
                &atom(b"avcC", &[&config]),
            ],
        ))
    }
}

fn atom(name: &[u8; 4], parts: &[&[u8]]) -> Vec<u8> {
    let len = 8 + parts.iter().map(|p| p.len()).sum::<usize>();
    let mut out = Vec::with_capacity(len);
    out.extend((len as u32).to_be_bytes());
    out.extend(name);
    parts.iter().for_each(|p| out.extend(*p));
    out
}

fn nums(values: impl IntoIterator<Item = u32>) -> Vec<u8> {
    values.into_iter().flat_map(u32::to_be_bytes).collect()
}

struct Sample {
    /// Relative to the beginning of the media data.
    offset: u64,
    size: u32,
    delta: u32,
    keyframe: bool,
}

fn make_moov(
    info: &Info,
    samples: &[Sample],
    entry: &[u8],
    base: u64,
) -> Result<Vec<u8>, AppError> {
    let table = |name: &[u8; 4], rows: usize, values: Vec<u8>| {
        atom(name, &[&nums([0, rows as u32]), &values])
    };
    let ticks: u64 = samples.iter().map(|s| u64::from(s.delta)).sum();
    let ticks = u32::try_from(ticks).map_err(|_| bad("video is too long"))?;
    let matrix = [0x10000, 0, 0, 0, 0x10000, 0, 0, 0, 0x4000_0000];
    let mvhd = nums(
        [0, 0, 0, info.timescale, ticks, 0x10000, 0x0100_0000, 0, 0]
            .into_iter()
            .chain(matrix)
            .chain([0; 6])
            .chain([2]),
    );
    let tkhd = nums(
        [3, 0, 0, 1, 0, ticks, 0, 0, 0, 0]
            .into_iter()
            .chain(matrix)
            .chain([info.width << 16, info.height << 16]),
    );
    let mdhd = nums([0, 0, 0, info.timescale, ticks, 0x55c4_0000]);
    let hdlr = atom(b"hdlr", &[&nums([0, 0]), b"vide", &nums([0, 0, 0]), b"\0"]);
    let dinf = atom(
        b"dinf",
        &[&atom(
            b"dref",
            &[&nums([0, 1]), &atom(b"url ", &[&nums([1])])],
        )],
    );
    let mut runs: Vec<(u32, u32)> = Vec::new();
    for s in samples {
        match runs.last_mut() {
            Some((n, delta)) if *delta == s.delta => *n += 1,
            _ => runs.push((1, s.delta)),
        }
    }
    let offsets: Vec<u8> = samples
        .iter()
        .flat_map(|s| (base + s.offset).to_be_bytes())
        .collect();
    let keys: Vec<u32> = (1u32..)
        .zip(samples)
        .filter(|(_, s)| s.keyframe)
        .map(|(i, _)| i)
        .collect();
    let n = samples.len();
    let stbl = [
        atom(b"stsd", &[&nums([0, 1]), entry]),
        table(
            b"stts",
            runs.len(),
            nums(runs.iter().flat_map(|r| [r.0, r.1])),
        ),
        table(b"stsc", 1, nums([1, 1, 1])),
        atom(
            b"stsz",
            &[
                &nums([0, 0, n as u32]),
                &nums(samples.iter().map(|s| s.size)),
            ],
        ),
        table(b"co64", n, offsets),
        table(b"stss", keys.len(), nums(keys.iter().copied())),
    ];
    let stbl: Vec<&[u8]> = stbl.iter().map(Vec::as_slice).collect();
    let minf = atom(
        b"minf",
        &[
            &atom(b"vmhd", &[&nums([1, 0, 0])]),
            &dinf,
            &atom(b"stbl", &stbl),
        ],
    );
    let mdia = atom(b"mdia", &[&atom(b"mdhd", &[&mdhd]), &hdlr, &minf]);
    let trak = atom(b"trak", &[&atom(b"tkhd", &[&tkhd]), &mdia]);
    Ok(atom(b"moov", &[&atom(b"mvhd", &[&mvhd]), &trak]))
}

fn write_media(
    src: &Path,
    info: &Info,
    frames: &[Frame],
    out: &mut BufWriter<File>,
    collect: &mut Parameters,
) -> Result<Vec<Sample>, AppError> {
    let mut input = BufReader::new(File::open(src)?);
    let mut samples: Vec<Sample> = Vec::new();
    let mut offset = 0u64;
    let mut leading = 0u32;
    for frame in frames {
        let mut converted = Vec::new();
        let mut keyframe = false;
        if frame.size > 0 {
            let data = read_chunk(&mut input, frame.offset, u64::from(frame.size))?;
            let nals = nal_units(&data)?;
            collect.collect(&nals)?;
            for nal in nals {
                match nal[0] & 0x1f {
                    5 => keyframe = true,
                    // Access unit delimiters aren't needed in MP4.
                    9 => continue,
                    _ => {}
                }
                converted.extend((nal.len() as u32).to_be_bytes());
                converted.extend(nal);
            }
        }
        if converted.is_empty() {
            // Empty AVI chunks hold the previous frame; preserve their time.
            if let Some(last) = samples.last_mut() {
                last.delta = last
                    .delta
                    .checked_add(info.delta)
                    .ok_or_else(|| bad("video is too long"))?;
            } else {
                leading = leading
                    .checked_add(info.delta)
                    .ok_or_else(|| bad("video is too long"))?;
            }
            continue;
        }
        if leading > 0 {
            out.write_all(&converted)?;
            samples.push(Sample {
                offset,
                size: converted.len() as u32,
                delta: leading,
                keyframe,
            });
            offset += converted.len() as u64;
            leading = 0;
        }
        out.write_all(&converted)?;
        samples.push(Sample {
            offset,
            size: converted.len() as u32,
            delta: info.delta,
            keyframe,
        });
        offset += converted.len() as u64;
    }
    out.flush()?;
    if samples.is_empty() {
        return Err(bad("no video frames"));
    }
    Ok(samples)
}

/// Remove temporary files even when conversion fails.
struct TempFile(PathBuf);

impl Drop for TempFile {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.0);
    }
}

fn remux(src: &Path, dst: &Path, temp: &Path) -> Result<(), AppError> {
    let mut frames = Vec::new();
    let info = inspect(src, Some(&mut frames))?;
    if info.codec != "h264" {
        return Err(bad("only H.264 video is supported for AVI playback"));
    }
    let temp_file = TempFile(temp.to_path_buf());
    let mut params = Parameters::default();
    if !info.extra.is_empty() {
        // Some AVI writers put the parameter sets in the stream format.
        // Ignore extradata in other encodings; the frames may contain them.
        let header_nals = nal_units(&info.extra).unwrap_or_default();
        params.collect(&header_nals)?;
    }
    let mut media = BufWriter::new(File::create(&temp_file.0)?);
    let samples = write_media(src, &info, &frames, &mut media, &mut params)?;
    drop(media);

    let entry = params.video_entry(info.width, info.height)?;
    let ftyp = atom(b"ftyp", &[b"isom", &nums([512]), b"isomiso2avc1mp41"]);
    let moov_len = make_moov(&info, &samples, &entry, 0)?.len() as u64;
    let base = ftyp.len() as u64 + moov_len + 16;
    let moov = make_moov(&info, &samples, &entry, base)?;
    let last = samples.last().ok_or_else(|| bad("no video frames"))?;
    let media_len = last.offset + u64::from(last.size);

    let output_temp = TempFile(dst.with_extension(format!("{}.tmp", uuid::Uuid::new_v4())));
    let mut out = BufWriter::new(File::create(&output_temp.0)?);
    out.write_all(&ftyp)?;
    out.write_all(&moov)?;
    out.write_all(&nums([1]))?;
    out.write_all(b"mdat")?;
    out.write_all(&(media_len + 16).to_be_bytes())?;
    let copied = std::io::copy(&mut File::open(&temp_file.0)?, &mut out)?;
    if copied != media_len {
        return Err(bad("converted media is incomplete"));
    }
    out.into_inner()
        .map_err(|e| AppError::Io(e.into_error()))?
        .flush()?;
    if let Err(e) = fs::rename(&output_temp.0, dst) {
        // Another request may have finished the same conversion first.
        if !dst.is_file() {
            return Err(e.into());
        }
    }
    Ok(())
}

static CACHE_LOCK: Mutex<()> = Mutex::new(());

fn cache_dir(app: &tauri::AppHandle) -> Result<PathBuf, AppError> {
    use tauri::Manager;
    let dir = app
        .path()
        .app_cache_dir()
        .map_err(|e| AppError::Internal(e.to_string()))?
        .join("gm-avi-playback-v1");
    fs::create_dir_all(&dir)?;
    Ok(dir)
}

fn prune(dir: &Path, keep: &Path, limit: u64, max_age: Option<Duration>) {
    let _guard = CACHE_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let Ok(entries) = fs::read_dir(dir) else {
        return;
    };
    let now = SystemTime::now();
    let mut files = Vec::new();
    for entry in entries.flatten() {
        let path = entry.path();
        let ext = path.extension().and_then(|e| e.to_str());
        let Ok(meta) = entry.metadata() else {
            continue;
        };
        if !meta.is_file() {
            continue;
        }
        let modified = meta.modified().unwrap_or(UNIX_EPOCH);
        let age = now.duration_since(modified).unwrap_or_default();
        if ext == Some("tmp") {
            // Leftovers from a crash; don't touch conversions in progress.
            if age > Duration::from_secs(24 * 60 * 60) {
                let _ = fs::remove_file(path);
            }
        } else if ext == Some("mp4") && path != keep {
            files.push((modified, meta.len(), path, age));
        }
    }
    files.sort_by_key(|f| f.0);
    let kept_size = fs::metadata(keep).map(|m| m.len()).unwrap_or(0);
    let mut total = kept_size + files.iter().map(|f| f.1).sum::<u64>();
    for (_, size, path, age) in files {
        let expired = max_age.is_some_and(|max| age > max);
        // Give recently used files time to start playing in another channel.
        let recent = age < Duration::from_secs(30);
        if (expired || (total > limit && !recent)) && fs::remove_file(&path).is_ok() {
            total = total.saturating_sub(size);
        }
    }
}

fn playback_copy(src: &Path, dir: &Path) -> Result<PathBuf, AppError> {
    if !is_avi(src)
        || !src
            .file_name()
            .and_then(|n| n.to_str())
            .and_then(|n| crate::scan::naming::parse(n).ok())
            .is_some_and(|p| p.camera_kind == crate::scan::naming::CameraKind::Gm)
    {
        return Err(AppError::NotVideo(src.to_string_lossy().into_owned()));
    }
    let meta = fs::metadata(src)?;
    let mut hash = Sha256::new();
    hash.update(src.to_string_lossy().as_bytes());
    hash.update(meta.len().to_le_bytes());
    if let Ok(modified) = meta.modified().and_then(|m| {
        m.duration_since(UNIX_EPOCH)
            .map_err(|e| std::io::Error::new(std::io::ErrorKind::Other, e))
    }) {
        hash.update(modified.as_nanos().to_le_bytes());
    }
    let key: String = hash.finalize().iter().map(|b| format!("{b:02x}")).collect();
    let dst = dir.join(format!("{key}.mp4"));
    {
        let _guard = CACHE_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        if dst.is_file() {
            if let Ok(file) = fs::OpenOptions::new().write(true).open(&dst) {
                let _ = file.set_modified(SystemTime::now());
            }
            return Ok(dst);
        }
    }
    let temp = dir.join(format!("{}.media.tmp", uuid::Uuid::new_v4()));
    remux(src, &dst, &temp)?;
    prune(
        dir,
        &dst,
        CACHE_LIMIT,
        Some(Duration::from_secs(7 * 24 * 60 * 60)),
    );
    Ok(dst)
}

#[tauri::command]
pub async fn prepare_avi_playback(app: tauri::AppHandle, path: String) -> Result<String, AppError> {
    let dir = cache_dir(&app)?;
    tauri::async_runtime::spawn_blocking(move || {
        playback_copy(Path::new(&path), &dir).map(|p| p.to_string_lossy().into_owned())
    })
    .await
    .map_err(|e| AppError::Internal(e.to_string()))?
}
