//! Just enough MP4 reading to find where a data track's samples are in the
//! file. Used by decoders whose track the `mp4` crate doesn't expose.

use crate::error::AppError;
use std::fs::File;
use std::io::{Read, Seek, SeekFrom};

/// Refuse absurd box sizes / sample counts from corrupt files.
const MAX_MOOV_BYTES: u64 = 64 * 1024 * 1024;
const MAX_SAMPLES: usize = 500_000;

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

    fn build_moov(handler: &[u8; 4], sizes: &[u32], duration_ms: u32, data_offset: u32) -> Vec<u8> {
        let mut mvhd = vec![0u8; 100];
        mvhd[12..16].copy_from_slice(&1000u32.to_be_bytes()); // timescale
        mvhd[16..20].copy_from_slice(&duration_ms.to_be_bytes());

        let mut hdlr = vec![0u8; 24];
        hdlr[8..12].copy_from_slice(handler);

        let sample_count = sizes.len() as u32;
        let mut stsz = vec![0u8; 8]; // uniform size 0: one size per sample
        stsz.extend_from_slice(&sample_count.to_be_bytes());
        stsz.extend(sizes.iter().flat_map(|s| s.to_be_bytes()));

        let mut stsc = vec![0u8; 8];
        stsc[4..8].copy_from_slice(&1u32.to_be_bytes());
        stsc.extend_from_slice(&1u32.to_be_bytes()); // first_chunk
        stsc.extend_from_slice(&sample_count.to_be_bytes()); // samples per chunk
        stsc.extend_from_slice(&1u32.to_be_bytes()); // description

        let mut stco = vec![0u8; 8];
        stco[4..8].copy_from_slice(&1u32.to_be_bytes());
        stco.extend_from_slice(&data_offset.to_be_bytes());

        let stbl = mp4_box(
            b"stbl",
            &[mp4_box(b"stsz", &stsz), mp4_box(b"stsc", &stsc), mp4_box(b"stco", &stco)].concat(),
        );
        let minf = mp4_box(b"minf", &stbl);
        let mdia = mp4_box(b"mdia", &[mp4_box(b"hdlr", &hdlr), minf].concat());
        let trak = mp4_box(b"trak", &mdia);
        mp4_box(b"moov", &[mp4_box(b"mvhd", &mvhd), trak].concat())
    }

    /// A minimal MP4 with one data track holding `samples`.
    pub(crate) fn write_clip(
        handler: &[u8; 4],
        samples: &[Vec<u8>],
        duration_ms: u32,
    ) -> tempfile::NamedTempFile {
        let sizes: Vec<u32> = samples.iter().map(|s| s.len() as u32).collect();
        let moov_len = build_moov(handler, &sizes, duration_ms, 0).len();
        let moov = build_moov(handler, &sizes, duration_ms, moov_len as u32);
        let mut f = tempfile::NamedTempFile::new().unwrap();
        f.write_all(&moov).unwrap();
        for s in samples {
            f.write_all(s).unwrap();
        }
        f.flush().unwrap();
        f
    }
}
