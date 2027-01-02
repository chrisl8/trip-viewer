//! Hides the tracks of an MP4 that aren't video or sound from the player.
//!
//! A Wolf Box records one GPS entry a second but stamps them 0.2 s apart, so
//! the entry marked 7.8 s sits next to the video of second 39. GStreamer reads
//! all tracks in time order. After a seek it hopped between those two places
//! for every entry, and each hop is a new request to `video_server`. The first
//! 25 seconds of a clip then played at about half speed.
//!
//! The player has no use for such tracks: the map reads GPS from the file
//! itself. So `video_server` changes the type of their `trak` box to `free`,
//! which players must skip, in the bytes it sends. The size stays the same and
//! the file on disk is never written to. If anything about the file is
//! unexpected, it is sent as it is.

use std::io::{self, Read, Seek, SeekFrom};

/// Far more boxes than any camera writes at one level.
const MAX_BOXES: usize = 1000;

struct Mp4Box {
    kind: [u8; 4],
    start: u64,
    body: u64,
    end: u64,
}

/// Where in the file a `trak` has to read `free` instead.
pub fn find<F: Read + Seek>(file: &mut F, len: u64) -> Vec<u64> {
    try_find(file, len).unwrap_or_default()
}

/// Apply `hidden` to the part of the file that starts at `offset`.
pub fn apply(hidden: &[u64], buf: &mut [u8], offset: u64) {
    for &at in hidden {
        for (i, byte) in b"free".iter().enumerate() {
            let position = at + i as u64;
            if let Some(b) = position
                .checked_sub(offset)
                .and_then(|p| buf.get_mut(usize::try_from(p).ok()?))
            {
                *b = *byte;
            }
        }
    }
}

fn try_find<F: Read + Seek>(file: &mut F, len: u64) -> io::Result<Vec<u64>> {
    let moov = child(file, 0, len, b"moov")?;
    let parts = boxes(file, moov.body, moov.end)?;
    // In a fragmented file, later boxes refer to the tracks.
    if parts.iter().any(|b| &b.kind == b"mvex") {
        return Ok(Vec::new());
    }
    let mut hidden = Vec::new();
    let mut has_video = false;
    for track in parts.iter().filter(|b| &b.kind == b"trak") {
        let mdia = child(file, track.body, track.end, b"mdia")?;
        let hdlr = child(file, mdia.body, mdia.end, b"hdlr")?;
        // Version and flags, a reserved field, then the kind of track.
        let mut fields = [0; 12];
        file.seek(SeekFrom::Start(hdlr.body))?;
        file.read_exact(&mut fields)?;
        match &fields[8..] {
            b"vide" => has_video = true,
            b"soun" => {}
            _ => hidden.push(track.start + 4),
        }
    }
    Ok(if has_video { hidden } else { Vec::new() })
}

/// Doesn't look past the box it finds: a Wolf Box G930 leaves old data after
/// the end of its videos.
fn child<F: Read + Seek>(file: &mut F, from: u64, to: u64, kind: &[u8; 4]) -> io::Result<Mp4Box> {
    boxes_until(file, from, to, Some(kind))?
        .pop()
        .filter(|b| &b.kind == kind)
        .ok_or_else(|| io::ErrorKind::InvalidData.into())
}

fn boxes<F: Read + Seek>(file: &mut F, from: u64, to: u64) -> io::Result<Vec<Mp4Box>> {
    boxes_until(file, from, to, None)
}

/// The boxes up to and including the first one of kind `last`.
fn boxes_until<F: Read + Seek>(
    file: &mut F,
    from: u64,
    to: u64,
    last: Option<&[u8; 4]>,
) -> io::Result<Vec<Mp4Box>> {
    let mut found = Vec::new();
    let mut start = from;
    while to.saturating_sub(start) >= 8 {
        let mut header = [0; 8];
        file.seek(SeekFrom::Start(start))?;
        file.read_exact(&mut header)?;
        let [a, b, c, d, kind @ ..] = header;
        let mut body = start + 8;
        let size = match u32::from_be_bytes([a, b, c, d]) {
            0 => to - start,
            1 => {
                let mut large = [0; 8];
                file.read_exact(&mut large)?;
                body += 8;
                u64::from_be_bytes(large)
            }
            size => size.into(),
        };
        let end = start.checked_add(size).filter(|&end| end >= body && end <= to);
        let Some(end) = end.filter(|_| found.len() < MAX_BOXES) else {
            return Err(io::ErrorKind::InvalidData.into());
        };
        found.push(Mp4Box { kind, start, body, end });
        if last == Some(&kind) {
            break;
        }
        start = end;
    }
    Ok(found)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Cursor;

    fn mp4_box(kind: &[u8; 4], body: &[u8]) -> Vec<u8> {
        let mut b = (body.len() as u32 + 8).to_be_bytes().to_vec();
        b.extend(kind);
        b.extend(body);
        b
    }

    fn track(handler: &[u8; 4]) -> Vec<u8> {
        let hdlr = mp4_box(b"hdlr", &[&[0; 8], &handler[..], &[0; 13]].concat());
        let mdia = mp4_box(b"mdia", &[mp4_box(b"mdhd", &[0; 24]), hdlr].concat());
        mp4_box(b"trak", &[mp4_box(b"tkhd", &[0; 84]), mdia].concat())
    }

    /// Like a Wolf Box clip, with the index after the video.
    fn clip(moov: &[Vec<u8>]) -> Vec<u8> {
        [
            mp4_box(b"ftyp", b"isom"),
            mp4_box(b"mdat", b"..trak.."),
            mp4_box(b"moov", &moov.concat()),
        ]
        .concat()
    }

    fn hidden(clip: &[u8]) -> Vec<u64> {
        find(&mut Cursor::new(clip), clip.len() as u64)
    }

    #[test]
    fn hides_only_the_gps_track_whatever_the_read_boundaries() {
        let clip_with = |last| clip(&[track(b"vide"), track(b"soun"), last]);
        let original = clip_with(track(b"meta"));
        let mut gps = track(b"meta");
        gps[4..8].copy_from_slice(b"free");
        let expected = clip_with(gps);

        let found = hidden(&original);
        assert_eq!(found.len(), 1);
        for size in 1..=original.len() {
            let mut sent = original.clone();
            for (i, part) in sent.chunks_mut(size).enumerate() {
                apply(&found, part, (i * size) as u64);
            }
            assert_eq!(sent, expected, "in parts of {size}");
        }
    }

    /// A Wolf Box G930 leaves old data after the end of its videos.
    #[test]
    fn hides_tracks_when_old_data_follows_the_video() {
        let original = clip(&[track(b"vide"), track(b"meta"), track(b"meta")]);
        let found = hidden(&original);
        assert_eq!(found.len(), 2);
        assert_eq!(hidden(&[&original[..], &[0xff; 30]].concat()), found);
    }

    #[test]
    fn leaves_other_files_alone() {
        assert!(hidden(&clip(&[track(b"vide"), track(b"soun")])).is_empty());
        // Nothing would be left to play.
        assert!(hidden(&clip(&[track(b"meta")])).is_empty());
        let fragmented = clip(&[track(b"vide"), track(b"meta"), mp4_box(b"mvex", &[])]);
        assert!(hidden(&fragmented).is_empty());
        assert!(hidden(b"not an mp4 at all").is_empty());
        assert!(hidden(&[]).is_empty());
        let whole = clip(&[track(b"vide"), track(b"meta")]);
        for len in 0..whole.len() {
            assert!(hidden(&whole[..len]).is_empty(), "cut off at {len}");
        }
    }
}
