//! Just enough MP4 reading to find where a data track's samples are in the
//! file. Used by decoders whose track the `mp4` crate doesn't expose.

use crate::error::AppError;
use std::fs::File;
use std::io::{Read, Seek, SeekFrom};

/// Refuse absurd box sizes / sample counts from corrupt files.
const MAX_MOOV_BYTES: u64 = 64 * 1024 * 1024;
const MAX_SAMPLES: usize = 500_000;
/// Real GPS samples are about 140 bytes. Anything huge is a corrupt size.
const MAX_SAMPLE_LEN: u32 = 4096;

pub(super) struct TimedSample {
    pub time_s: f64,
    pub offset: u64,
    pub size: u32,
}

/// Walk top-level boxes and return the body of `moov`.
pub(super) fn read_moov(file: &mut File) -> Result<Option<Vec<u8>>, AppError> {
    let file_len = file.metadata()?.len();
    let mut pos: u64 = 0;
    while pos + 8 <= file_len {
        file.seek(SeekFrom::Start(pos))?;
        let mut hdr = [0u8; 8];
        file.read_exact(&mut hdr)?;
        let mut size = u32::from_be_bytes([hdr[0], hdr[1], hdr[2], hdr[3]]) as u64;
        let typ = [hdr[4], hdr[5], hdr[6], hdr[7]];
        let mut header_len = 8u64;
        if size == 1 {
            let mut ext = [0u8; 8];
            file.read_exact(&mut ext)?;
            size = u64::from_be_bytes(ext);
            header_len = 16;
        } else if size == 0 {
            size = file_len - pos;
        }
        if size < header_len {
            return Ok(None);
        }
        if &typ == b"moov" {
            let body_len = size - header_len;
            if body_len > MAX_MOOV_BYTES || pos + size > file_len {
                return Ok(None);
            }
            let mut body = vec![0u8; body_len as usize];
            file.read_exact(&mut body)?;
            return Ok(Some(body));
        }
        pos += size;
    }
    Ok(None)
}

/// Iterate the child boxes of a container body as `(type, body)`.
fn children(buf: &[u8]) -> Vec<([u8; 4], &[u8])> {
    let mut out = Vec::new();
    let mut pos = 0usize;
    while pos + 8 <= buf.len() {
        let mut size = u32::from_be_bytes([buf[pos], buf[pos + 1], buf[pos + 2], buf[pos + 3]]) as u64;
        let typ = [buf[pos + 4], buf[pos + 5], buf[pos + 6], buf[pos + 7]];
        let mut header_len = 8usize;
        if size == 1 {
            if pos + 16 > buf.len() {
                break;
            }
            size = u64::from_be_bytes(buf[pos + 8..pos + 16].try_into().unwrap());
            header_len = 16;
        } else if size == 0 {
            size = (buf.len() - pos) as u64;
        }
        let end = pos as u64 + size;
        if size < header_len as u64 || end > buf.len() as u64 {
            break;
        }
        out.push((typ, &buf[pos + header_len..end as usize]));
        pos = end as usize;
    }
    out
}

fn child<'a>(buf: &'a [u8], typ: &[u8; 4]) -> Option<&'a [u8]> {
    children(buf).into_iter().find(|(t, _)| t == typ).map(|(_, b)| b)
}

fn be_u32(b: &[u8], off: usize) -> Option<u32> {
    Some(u32::from_be_bytes(b.get(off..off + 4)?.try_into().ok()?))
}

fn be_u64(b: &[u8], off: usize) -> Option<u64> {
    Some(u64::from_be_bytes(b.get(off..off + 8)?.try_into().ok()?))
}

pub(super) fn movie_duration_s(moov: &[u8]) -> Option<f64> {
    let mvhd = child(moov, b"mvhd")?;
    let (timescale, duration) = if *mvhd.first()? == 1 {
        (be_u32(mvhd, 20)? as f64, be_u64(mvhd, 24)? as f64)
    } else {
        (be_u32(mvhd, 12)? as f64, be_u32(mvhd, 16)? as f64)
    };
    if timescale > 0.0 && duration > 0.0 {
        Some(duration / timescale)
    } else {
        None
    }
}

/// Find the first track with this handler type (`hint`, `text`…) and return
/// `(file_offset, size)` per sample.
pub(super) fn track_samples(moov: &[u8], handler: &[u8; 4]) -> Option<Vec<(u64, u32)>> {
    for (typ, trak) in children(moov) {
        if &typ != b"trak" {
            continue;
        }
        if let Some(samples) = samples_if_handler(trak, handler) {
            return Some(samples);
        }
    }
    None
}

/// Every track with this handler type, with each sample's time in the video.
pub(super) fn timed_tracks(moov: &[u8], handler: &[u8; 4]) -> Vec<Vec<TimedSample>> {
    children(moov)
        .into_iter()
        .filter(|(typ, _)| typ == b"trak")
        .filter_map(|(_, trak)| {
            let samples = samples_if_handler(trak, handler)?;
            let times = sample_times(trak, samples.len())?;
            let timed = samples.into_iter().zip(times);
            Some(timed.map(|((offset, size), time_s)| TimedSample { time_s, offset, size }).collect())
        })
        .collect()
}

fn sample_times(trak: &[u8], count: usize) -> Option<Vec<f64>> {
    let mdia = child(trak, b"mdia")?;
    let mdhd = child(mdia, b"mdhd")?;
    let timescale = be_u32(mdhd, if *mdhd.first()? == 1 { 20 } else { 12 })?;
    if timescale == 0 {
        return None;
    }
    let stts = child(child(child(mdia, b"minf")?, b"stbl")?, b"stts")?;
    let mut times = Vec::with_capacity(count);
    let (mut ticks, mut entry) = (0u64, 8);
    while times.len() < count {
        let (run, delta) = (be_u32(stts, entry)?, be_u32(stts, entry + 4)?);
        for _ in 0..(run as usize).min(count - times.len()) {
            times.push(ticks as f64 / f64::from(timescale));
            ticks += u64::from(delta);
        }
        entry += 8;
    }
    Some(times)
}

pub(super) fn read_sample(file: &mut File, offset: u64, size: u32) -> std::io::Result<Vec<u8>> {
    let mut buf = vec![0u8; size.min(MAX_SAMPLE_LEN) as usize];
    file.seek(SeekFrom::Start(offset))?;
    file.read_exact(&mut buf)?;
    Ok(buf)
}

fn samples_if_handler(trak: &[u8], handler: &[u8; 4]) -> Option<Vec<(u64, u32)>> {
    let mdia = child(trak, b"mdia")?;
    let hdlr = child(mdia, b"hdlr")?;
    if hdlr.get(8..12)? != handler {
        return None;
    }
    let stbl = child(child(mdia, b"minf")?, b"stbl")?;

    // Sample sizes.
    let stsz = child(stbl, b"stsz")?;
    let uniform = be_u32(stsz, 4)?;
    let count = be_u32(stsz, 8)? as usize;
    if count == 0 || count > MAX_SAMPLES {
        return None;
    }
    let mut sizes: Vec<u32> = Vec::with_capacity(count);
    if uniform != 0 {
        sizes.resize(count, uniform);
    } else {
        for i in 0..count {
            sizes.push(be_u32(stsz, 12 + 4 * i)?);
        }
    }

    // Sample → chunk mapping.
    let stsc = child(stbl, b"stsc")?;
    let entry_count = be_u32(stsc, 4)? as usize;
    let mut stsc_entries: Vec<(u32, u32)> = Vec::with_capacity(entry_count.min(1024));
    for i in 0..entry_count.min(1024) {
        let base = 8 + 12 * i;
        stsc_entries.push((be_u32(stsc, base)?, be_u32(stsc, base + 4)?));
    }
    if stsc_entries.is_empty() {
        return None;
    }

    // Chunk offsets (32- or 64-bit).
    let chunk_offsets: Vec<u64> = if let Some(stco) = child(stbl, b"stco") {
        let n = be_u32(stco, 4)? as usize;
        if n > MAX_SAMPLES {
            return None;
        }
        (0..n).map(|i| be_u32(stco, 8 + 4 * i).map(u64::from)).collect::<Option<_>>()?
    } else {
        let co64 = child(stbl, b"co64")?;
        let n = be_u32(co64, 4)? as usize;
        if n > MAX_SAMPLES {
            return None;
        }
        (0..n).map(|i| be_u64(co64, 8 + 8 * i)).collect::<Option<_>>()?
    };

    let mut out: Vec<(u64, u32)> = Vec::with_capacity(count);
    let mut sample_idx = 0usize;
    for (chunk_idx, &chunk_off) in chunk_offsets.iter().enumerate() {
        let chunk_no = chunk_idx as u32 + 1;
        let per_chunk = stsc_entries
            .iter()
            .rev()
            .find(|(first, _)| *first <= chunk_no)
            .map(|(_, spc)| *spc)?;
        let mut offset = chunk_off;
        for _ in 0..per_chunk {
            if sample_idx >= count {
                return Some(out);
            }
            let size = sizes[sample_idx];
            out.push((offset, size));
            offset += size as u64;
            sample_idx += 1;
        }
    }
    Some(out)
}

#[cfg(test)]
pub(super) mod test_support {
    use std::io::Write;

    fn mp4_box(typ: &[u8; 4], body: &[u8]) -> Vec<u8> {
        let mut v = Vec::with_capacity(8 + body.len());
        v.extend_from_slice(&((8 + body.len()) as u32).to_be_bytes());
        v.extend_from_slice(typ);
        v.extend_from_slice(body);
        v
    }

    /// Handler type, samples, and how long each sample lasts in ms.
    type Track<'a> = (&'a [u8; 4], &'a [Vec<u8>], &'a [u32]);

    fn build_trak((handler, samples, durations_ms): Track, data_offset: u32) -> Vec<u8> {
        let mut mdhd = vec![0u8; 24];
        mdhd[12..16].copy_from_slice(&1000u32.to_be_bytes()); // timescale

        let mut hdlr = vec![0u8; 24];
        hdlr[8..12].copy_from_slice(handler);

        let sample_count = samples.len() as u32;
        let mut stts = vec![0u8; 4];
        stts.extend_from_slice(&(durations_ms.len() as u32).to_be_bytes());
        for ms in durations_ms {
            stts.extend_from_slice(&1u32.to_be_bytes()); // one entry per sample
            stts.extend_from_slice(&ms.to_be_bytes());
        }

        let mut stsz = vec![0u8; 8]; // uniform size 0: one size per sample
        stsz.extend_from_slice(&sample_count.to_be_bytes());
        stsz.extend(samples.iter().flat_map(|s| (s.len() as u32).to_be_bytes()));

        let mut stsc = vec![0u8; 8];
        stsc[4..8].copy_from_slice(&1u32.to_be_bytes());
        stsc.extend_from_slice(&1u32.to_be_bytes()); // first_chunk
        stsc.extend_from_slice(&sample_count.to_be_bytes()); // samples per chunk
        stsc.extend_from_slice(&1u32.to_be_bytes()); // description

        let mut stco = vec![0u8; 8];
        stco[4..8].copy_from_slice(&1u32.to_be_bytes());
        stco.extend_from_slice(&data_offset.to_be_bytes());

        let tables = [(b"stts", stts), (b"stsz", stsz), (b"stsc", stsc), (b"stco", stco)];
        let stbl: Vec<u8> = tables.iter().flat_map(|(typ, body)| mp4_box(typ, body)).collect();
        let minf = mp4_box(b"minf", &mp4_box(b"stbl", &stbl));
        let mdia = [mp4_box(b"mdhd", &mdhd), mp4_box(b"hdlr", &hdlr), minf].concat();
        mp4_box(b"trak", &mp4_box(b"mdia", &mdia))
    }

    fn build_moov(tracks: &[Track], duration_ms: u32, mut data_offset: u32) -> Vec<u8> {
        let mut mvhd = vec![0u8; 100];
        mvhd[12..16].copy_from_slice(&1000u32.to_be_bytes()); // timescale
        mvhd[16..20].copy_from_slice(&duration_ms.to_be_bytes());

        let mut body = mp4_box(b"mvhd", &mvhd);
        for &track in tracks {
            body.extend(build_trak(track, data_offset));
            data_offset += track.1.iter().map(|s| s.len() as u32).sum::<u32>();
        }
        mp4_box(b"moov", &body)
    }

    fn write(tracks: &[Track], duration_ms: u32) -> tempfile::NamedTempFile {
        let moov_len = build_moov(tracks, duration_ms, 0).len();
        let mut f = tempfile::NamedTempFile::new().unwrap();
        f.write_all(&build_moov(tracks, duration_ms, moov_len as u32)).unwrap();
        for sample in tracks.iter().flat_map(|(_, samples, _)| *samples) {
            f.write_all(sample).unwrap();
        }
        f.flush().unwrap();
        f
    }

    /// A minimal MP4 with several data tracks.
    pub(crate) fn write_tracks(tracks: &[Track]) -> tempfile::NamedTempFile {
        let length = |(_, _, durations): &Track| durations.iter().sum();
        write(tracks, tracks.iter().map(length).max().unwrap_or(0))
    }

    /// A minimal MP4 with one data track holding `samples`, evenly spaced.
    pub(crate) fn write_clip(
        handler: &[u8; 4],
        samples: &[Vec<u8>],
        duration_ms: u32,
    ) -> tempfile::NamedTempFile {
        let each = vec![duration_ms / samples.len().max(1) as u32; samples.len()];
        write(&[(handler, samples, &each)], duration_ms)
    }
}
