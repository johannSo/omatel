// SPDX-License-Identifier: GPL-3.0-or-later
//! Takes the metadata out of a picture or video before it is sent: where
//! and when it was taken, with which phone, and by whom.
//!
//! What can be cleaned is recognized by its content, never by its name or
//! type, and the image data is copied as it is, not encoded again:
//!
//! - **JPEG:** every application segment and comment goes, but JFIF, the
//!   color profile and Adobe's color transform. Whatever follows the end of
//!   the picture (a motion photo's video, a second picture) goes too.
//! - **PNG, WebP, GIF:** only what decides how the picture looks stays.
//! - **MP4, MOV, 3GP:** the metadata boxes are blanked in place, so the
//!   offsets into the media data still hold, and the times the video and
//!   its tracks were made are zeroed. A track of its own with positions
//!   (some action cameras) is not recognized.
//! - **HEIF, AVIF, JPEG XL, TIFF** (camera raw files too), **WebM,
//!   Matroska and AVI** can hold a location that can't be cut out this
//!   simply: refused.
//! - **Any other picture or video**, by the type it is sent as: refused,
//!   as nothing here knows what it holds.
//!
//! How the picture is turned is kept, as the only thing left in its Exif
//! data: without it, a phone's portrait photos would arrive on their side.

/// The file can hold a location and it couldn't be taken out, or it is a
/// picture or video of a kind not known here.
#[derive(Debug, PartialEq, Eq)]
pub struct Unclean;

/// `bytes` without its metadata. `mime` is the type the file is sent as, in
/// lower case: a picture or video that isn't recognized is refused, and
/// files of any other kind come back as they are.
pub fn strip(mut bytes: Vec<u8>, mime: &str) -> Result<Vec<u8>, Unclean> {
    let b = bytes.as_slice();
    if b.starts_with(&[0xff, 0xd8, 0xff]) {
        return jpeg(b).ok_or(Unclean);
    }
    if b.starts_with(PNG) {
        return png(b).ok_or(Unclean);
    }
    if b.starts_with(b"RIFF") && b.get(8..12) == Some(b"WEBP") {
        return webp(b).ok_or(Unclean);
    }
    if b.starts_with(b"GIF87a") || b.starts_with(b"GIF89a") {
        return gif(b).ok_or(Unclean);
    }
    let raw = RAW.iter().any(|magic| b.starts_with(magic)) || b.get(6..14) == Some(b"HEAPCCDR");
    let matroska = b.starts_with(b"\x1a\x45\xdf\xa3"); // WebM too
    let avi = b.starts_with(b"RIFF") && b.get(8..12) == Some(b"AVI ");
    if raw || matroska || avi || b.starts_with(b"\0\0\0\x0cJXL ") || is_heif(b) {
        return Err(Unclean);
    }
    if matches!(
        b.get(4..8),
        Some(b"ftyp" | b"moov" | b"mdat" | b"wide" | b"free" | b"skip")
    ) {
        // A picture in an MP4's boxes is a relative of HEIF.
        if mime.starts_with("image/") {
            return Err(Unclean);
        }
        let end = bytes.len();
        return match blank_boxes(&mut bytes, 0, end, 0) {
            Some(()) => Ok(bytes),
            None => Err(Unclean),
        };
    }
    if mime.starts_with("image/") || mime.starts_with("video/") {
        return Err(Unclean);
    }
    Ok(bytes)
}

/// How TIFF and the camera raw files start: TIFF itself (DNG, NEF, ARW and
/// CR2 too), Olympus, Panasonic, Fujifilm, Sigma and Minolta. Canon's older
/// one has its mark further in.
const RAW: &[&[u8]] = &[
    b"II*\0",
    b"MM\0*",
    b"IIRO",
    b"IIRS",
    b"MMOR",
    b"IIU\0",
    b"FUJIFILMCCD-RAW",
    b"FOVb",
    b"\0MRM",
];

fn be16(b: &[u8], at: usize) -> Option<usize> {
    let v = b.get(at..at + 2)?;
    Some(u16::from_be_bytes([v[0], v[1]]) as usize)
}

fn be32(b: &[u8], at: usize) -> Option<usize> {
    let v = b.get(at..at.checked_add(4)?)?;
    Some(u32::from_be_bytes([v[0], v[1], v[2], v[3]]) as usize)
}

// ---- Exif's orientation --------------------------------------------------

/// How the picture is turned (2 to 8), from Exif's TIFF data. `None` when
/// it stands as stored.
fn orientation(tiff: &[u8]) -> Option<u8> {
    let little = match tiff.get(..4)? {
        b"II*\0" => true,
        b"MM\0*" => false,
        _ => return None,
    };
    let u16_at = |at: usize| {
        let v = tiff.get(at..at.checked_add(2)?)?;
        let v = [v[0], v[1]];
        Some(if little {
            u16::from_le_bytes(v)
        } else {
            u16::from_be_bytes(v)
        })
    };
    let v = tiff.get(4..8)?;
    let v = [v[0], v[1], v[2], v[3]];
    let ifd = if little {
        u32::from_le_bytes(v)
    } else {
        u32::from_be_bytes(v)
    } as usize;
    for i in 0..u16_at(ifd)? as usize {
        let entry = ifd.checked_add(2 + i * 12)?;
        if u16_at(entry)? == 0x0112 {
            let turned = u16_at(entry + 8)?;
            return (2..=8).contains(&turned).then_some(turned as u8);
        }
    }
    None
}

/// Exif's TIFF data with the orientation and nothing else.
fn only_orientation(turned: u8) -> Vec<u8> {
    let mut t = b"MM\0*\0\0\0\x08".to_vec();
    t.extend_from_slice(&[0, 1]); // one entry
    t.extend_from_slice(&[0x01, 0x12, 0, 3, 0, 0, 0, 1, 0, turned, 0, 0]);
    t.extend_from_slice(&[0; 4]); // no further directory
    t
}

const EXIF: &[u8] = b"Exif\0\0";

// ---- JPEG ----------------------------------------------------------------

fn jpeg(b: &[u8]) -> Option<Vec<u8>> {
    let mut out = vec![0xff, 0xd8];
    let mut turned = false;
    let mut at = 2;
    let mut pictured = false;
    loop {
        if at >= b.len() {
            // Cut short: what there is of the picture, properly ended.
            out.extend_from_slice(&[0xff, 0xd9]);
            return pictured.then_some(out);
        }
        if b[at] != 0xff {
            return None;
        }
        // Any number of 0xff may come before a marker.
        while b.get(at + 1) == Some(&0xff) {
            at += 1;
        }
        let marker = *b.get(at + 1)?;
        match marker {
            0xd9 => {
                out.extend_from_slice(&[0xff, 0xd9]);
                return pictured.then_some(out);
            }
            0x01 | 0xd0..=0xd7 => {
                out.extend_from_slice(&[0xff, marker]);
                at += 2;
                continue;
            }
            0x00 | 0xd8 => return None,
            _ => {}
        }
        let len = be16(b, at + 2)?;
        let segment = b.get(at..at + 2 + len)?;
        let data = segment.get(4..)?;
        let keep = match marker {
            0xe0 => data.starts_with(b"JFIF\0"),
            0xe1 => {
                if let Some(o) = data.strip_prefix(EXIF).and_then(orientation) {
                    if !turned {
                        turned = true;
                        let tiff = only_orientation(o);
                        out.extend_from_slice(&[0xff, 0xe1]);
                        out.extend_from_slice(
                            &((2 + EXIF.len() + tiff.len()) as u16).to_be_bytes(),
                        );
                        out.extend_from_slice(EXIF);
                        out.extend_from_slice(&tiff);
                    }
                }
                false
            }
            0xe2 => data.starts_with(b"ICC_PROFILE\0"),
            0xee => data.starts_with(b"Adobe"),
            0xe3..=0xef | 0xfe => false,
            _ => true,
        };
        if keep {
            out.extend_from_slice(segment);
        }
        at += segment.len();
        if marker == 0xda {
            // The picture data runs to the next marker that isn't a
            // stuffed 0xff or a restart.
            pictured = true;
            let start = at;
            while at < b.len() {
                if b[at] == 0xff && !matches!(b.get(at + 1), Some(0x00 | 0xff | 0xd0..=0xd7) | None)
                {
                    break;
                }
                at += 1;
            }
            out.extend_from_slice(&b[start..at]);
        }
    }
}

// ---- PNG -----------------------------------------------------------------

const PNG: &[u8] = b"\x89PNG\r\n\x1a\n";

/// PNG's checksum (CRC-32).
fn crc(b: &[u8]) -> u32 {
    !b.iter().fold(!0u32, |mut c, x| {
        c ^= *x as u32;
        for _ in 0..8 {
            c = (c >> 1) ^ (0xedb8_8320 & (c & 1).wrapping_neg());
        }
        c
    })
}

fn png(b: &[u8]) -> Option<Vec<u8>> {
    const LOOKS: &[&[u8]] = &[
        b"tRNS", b"cHRM", b"gAMA", b"iCCP", b"sBIT", b"sRGB", b"cICP", b"mDCV", b"cLLI", b"bKGD",
        b"hIST", b"pHYs", b"sPLT", b"acTL", b"fcTL", b"fdAT",
    ];
    let mut out = PNG.to_vec();
    let mut at = PNG.len();
    loop {
        let len = be32(b, at)?;
        let chunk = b.get(at..at.checked_add(len)?.checked_add(12)?)?;
        let kind = &chunk[4..8];
        // An upper-case first letter marks a chunk a decoder needs.
        if kind[0].is_ascii_uppercase() || LOOKS.contains(&kind) {
            out.extend_from_slice(chunk);
        } else if kind == b"eXIf" {
            if let Some(o) = orientation(&chunk[8..8 + len]) {
                let tiff = only_orientation(o);
                let mut body = b"eXIf".to_vec();
                body.extend_from_slice(&tiff);
                out.extend_from_slice(&(tiff.len() as u32).to_be_bytes());
                out.extend_from_slice(&body);
                out.extend_from_slice(&crc(&body).to_be_bytes());
            }
        }
        if kind == b"IEND" {
            return Some(out);
        }
        at += chunk.len();
    }
}

// ---- WebP ----------------------------------------------------------------

fn webp(b: &[u8]) -> Option<Vec<u8>> {
    const HAS_EXIF: u8 = 0x08;
    const HAS_XMP: u8 = 0x04;
    let size = u32::from_le_bytes(b.get(4..8)?.try_into().ok()?) as usize;
    let b = b.get(..size.checked_add(8)?)?;
    let mut out = b.get(..12)?.to_vec();
    let mut flags = None;
    let mut at = 12;
    while at < b.len() {
        let len = u32::from_le_bytes(b.get(at + 4..at + 8)?.try_into().ok()?) as usize;
        let end = at.checked_add(8)?.checked_add(len)?;
        let data = b.get(at + 8..end)?;
        match &b[at..at + 4] {
            b"EXIF" => {
                // Some writers put JPEG's prefix in front of the TIFF data.
                let tiff = data.strip_prefix(EXIF).unwrap_or(data);
                if let (Some(o), Some(f)) = (orientation(tiff), flags) {
                    let tiff = only_orientation(o); // of even length
                    out.extend_from_slice(b"EXIF");
                    out.extend_from_slice(&(tiff.len() as u32).to_le_bytes());
                    out.extend_from_slice(&tiff);
                    out[f] |= HAS_EXIF;
                }
            }
            kind @ (b"VP8 " | b"VP8L" | b"VP8X" | b"ALPH" | b"ANIM" | b"ANMF" | b"ICCP") => {
                let start = out.len();
                out.extend_from_slice(&b[at..end]);
                if len % 2 == 1 {
                    out.push(0);
                }
                if kind == b"VP8X" {
                    data.first()?;
                    out[start + 8] &= !(HAS_EXIF | HAS_XMP);
                    flags = Some(start + 8);
                }
            }
            _ => {}
        }
        at = end + len % 2;
    }
    let size = (out.len() - 8) as u32;
    out[4..8].copy_from_slice(&size.to_le_bytes());
    Some(out)
}

// ---- GIF -----------------------------------------------------------------

fn gif(b: &[u8]) -> Option<Vec<u8>> {
    // Past a run of sub-blocks, which a zero length ends.
    let past_blocks = |mut at: usize| loop {
        let len = *b.get(at)? as usize;
        at += 1 + len;
        if len == 0 {
            return Some(at);
        }
    };
    let table = |flags: u8| match flags & 0x80 {
        0 => 0,
        _ => 3usize << ((flags & 7) + 1),
    };
    let mut at = 13 + table(*b.get(10)?);
    let mut out = b.get(..at)?.to_vec();
    loop {
        let start = at;
        let keep = match *b.get(at)? {
            0x3b => {
                out.push(0x3b);
                return Some(out);
            }
            0x2c => {
                at = past_blocks(at + 10 + table(*b.get(at + 9)?) + 1)?;
                true
            }
            0x21 => {
                let label = *b.get(at + 1)?;
                let name = b.get(at + 3..at + 14);
                at = past_blocks(at + 2)?;
                match label {
                    0xf9 | 0x01 => true,
                    0xff => matches!(name, Some(b"NETSCAPE2.0" | b"ANIMEXTS1.0" | b"ICCRGBG1012")),
                    _ => false,
                }
            }
            _ => return None,
        };
        if keep {
            out.extend_from_slice(b.get(start..at)?);
        }
    }
}

// ---- MP4 and its relatives -------------------------------------------------

fn is_heif(b: &[u8]) -> bool {
    if b.get(4..8) != Some(b"ftyp") {
        return false;
    }
    let end = be32(b, 0).unwrap_or(0).clamp(8, 256).min(b.len());
    b[8..end].chunks_exact(4).any(|brand| {
        matches!(
            brand,
            b"heic"
                | b"heix"
                | b"heim"
                | b"heis"
                | b"hevc"
                | b"hevx"
                | b"mif1"
                | b"mif2"
                | b"msf1"
                | b"avif"
                | b"avis"
                | b"crx " // Canon's newer raw files
        )
    })
}

/// Turn the metadata boxes between `at` and `end` into free space of the
/// same size, zeroed, and zero the times in the headers. Real files nest
/// three deep here; one made to nest without end is refused before it uses
/// up the stack.
fn blank_boxes(b: &mut [u8], mut at: usize, end: usize, depth: u8) -> Option<()> {
    if depth > 4 {
        return None;
    }
    while at < end {
        let mut header = 8;
        let kind: [u8; 4] = b.get(at + 4..at + 8)?.try_into().ok()?;
        let size = match be32(b, at)? {
            0 => end - at,
            1 => {
                header = 16;
                let high = be32(b, at + 8)?;
                if high != 0 {
                    return None;
                }
                be32(b, at + 12)?
            }
            n => n,
        };
        let next = at.checked_add(size)?;
        if size < header || next > end {
            return None;
        }
        match &kind {
            b"moov" | b"trak" | b"mdia" | b"moof" | b"traf" => {
                blank_boxes(b, at + header, next, depth + 1)?
            }
            // When it was made and last changed: two times of 32 bits, or
            // of 64 in version 1. Zero is "not set".
            b"mvhd" | b"tkhd" | b"mdhd" => {
                let times = at + header + 4;
                let len = match b[at + header..next].first()? {
                    0 => 8,
                    1 => 16,
                    _ => return None,
                };
                b[..next].get_mut(times..times + len)?.fill(0);
            }
            // A compressed header: what is in it can't be seen here.
            b"cmov" => return None,
            // `prft` is the clock of whoever wrote a live video.
            b"udta" | b"meta" | b"uuid" | b"prft" => {
                b[at + 4..at + 8].copy_from_slice(b"free");
                b[at + header..next].fill(0);
            }
            _ => {}
        }
        at = next;
    }
    Some(())
}

#[cfg(test)]
mod tests {
    use super::*;

    const SECRET: &[u8] = b"GPS 40.6892,-74.0445";

    /// As a file whose type says nothing: what is recognized is so by its
    /// content.
    fn strip(b: Vec<u8>) -> Result<Vec<u8>, Unclean> {
        super::strip(b, "application/octet-stream")
    }

    fn holds(b: &[u8], what: &[u8]) -> bool {
        b.windows(what.len()).any(|w| w == what)
    }

    /// Exif's TIFF data, little-endian: a tag before the orientation, the
    /// orientation, and the location after the directory.
    fn exif(turned: u8) -> Vec<u8> {
        let mut t = b"II*\0\x08\0\0\0".to_vec();
        t.extend_from_slice(&[2, 0]);
        t.extend_from_slice(&[0x0f, 0x01, 2, 0, 1, 0, 0, 0, b'X', 0, 0, 0]);
        t.extend_from_slice(&[0x12, 0x01, 3, 0, 1, 0, 0, 0, turned, 0, 0, 0]);
        t.extend_from_slice(&[0; 4]);
        t.extend_from_slice(SECRET);
        t
    }

    fn segment(marker: u8, data: &[u8]) -> Vec<u8> {
        let mut s = vec![0xff, marker];
        s.extend_from_slice(&((data.len() + 2) as u16).to_be_bytes());
        s.extend_from_slice(data);
        s
    }

    fn a_jpeg(turned: u8) -> Vec<u8> {
        let mut b = vec![0xff, 0xd8];
        b.extend(segment(0xe0, b"JFIF\0\x01\x02\0\0\x01\0\x01\0\0"));
        b.extend(segment(0xe1, &[EXIF, &exif(turned)].concat()));
        b.extend(segment(
            0xe1,
            &[b"http://ns.adobe.com/xap/1.0/\0", SECRET].concat(),
        ));
        b.extend(segment(0xe2, b"ICC_PROFILE\0\x01\x01profile"));
        b.extend(segment(0xe2, &[b"MPF\0", SECRET].concat()));
        b.extend(segment(0xed, SECRET));
        b.extend(segment(0xfe, SECRET));
        b.extend(segment(0xdb, b"tables"));
        // Two scans, as in a progressive picture, with a stuffed 0xff and
        // a restart marker in the data.
        b.extend(segment(0xda, b"scan"));
        b.extend_from_slice(b"one\xff\0data\xff\xd0more");
        b.extend(segment(0xc4, b"huffman"));
        b.extend(segment(0xda, b"scan"));
        b.extend_from_slice(b"two");
        b.extend_from_slice(&[0xff, 0xd9]);
        b
    }

    #[test]
    fn a_jpeg_keeps_its_picture_and_how_it_is_turned() {
        let mut b = a_jpeg(6);
        // A motion photo's video, after the picture.
        b.extend_from_slice(b"\0\0\0\x08ftyp");
        b.extend_from_slice(SECRET);
        let out = strip(b).unwrap();
        assert!(!holds(&out, SECRET));
        assert!(!holds(&out, b"ftyp"));
        for kept in [
            &b"JFIF"[..],
            b"ICC_PROFILE\0\x01\x01profile",
            b"tables",
            b"one\xff\0data\xff\xd0more",
            b"huffman",
            b"two\xff\xd9",
        ] {
            assert!(holds(&out, kept), "{kept:?}");
        }
        let at = out.windows(6).position(|w| w == EXIF).unwrap();
        assert_eq!(orientation(&out[at + 6..]), Some(6));
        // Nothing is left to take out the second time.
        assert_eq!(strip(out.clone()).unwrap(), out);
    }

    #[test]
    fn an_upright_or_cut_short_jpeg() {
        let out = strip(a_jpeg(1)).unwrap();
        assert!(!holds(&out, EXIF));
        let mut cut = a_jpeg(1);
        cut.truncate(cut.len() - 4);
        let out = strip(cut).unwrap();
        assert!(!holds(&out, SECRET));
        assert!(out.ends_with(&[0xff, 0xd9]));
        // Cut before the picture starts, or not a JPEG inside: refused.
        assert_eq!(strip(a_jpeg(1)[..40].to_vec()), Err(Unclean));
        assert_eq!(strip(b"\xff\xd8\xffnonsense".to_vec()), Err(Unclean));
    }

    fn chunk(kind: &[u8; 4], data: &[u8]) -> Vec<u8> {
        let body = [&kind[..], data].concat();
        [
            &(data.len() as u32).to_be_bytes()[..],
            &body,
            &crc(&body).to_be_bytes(),
        ]
        .concat()
    }

    #[test]
    fn a_png_keeps_what_it_looks_like() {
        assert_eq!(crc(b"IEND"), 0xae42_6082);
        let b = [
            PNG.to_vec(),
            chunk(b"IHDR", &[0; 13]),
            chunk(b"gAMA", &[0; 4]),
            chunk(b"eXIf", &exif(3)),
            chunk(b"tEXt", SECRET),
            chunk(b"iTXt", SECRET),
            chunk(b"IDAT", b"pixels"),
            chunk(b"IEND", b""),
            SECRET.to_vec(),
        ]
        .concat();
        let want = [
            PNG.to_vec(),
            chunk(b"IHDR", &[0; 13]),
            chunk(b"gAMA", &[0; 4]),
            chunk(b"eXIf", &only_orientation(3)),
            chunk(b"IDAT", b"pixels"),
            chunk(b"IEND", b""),
        ]
        .concat();
        assert_eq!(strip(b.clone()).unwrap(), want);
        assert_eq!(strip(b[..60].to_vec()), Err(Unclean));
    }

    fn riff(chunks: &[(&[u8; 4], &[u8])]) -> Vec<u8> {
        let mut body = b"WEBP".to_vec();
        for (kind, data) in chunks {
            body.extend_from_slice(*kind);
            body.extend_from_slice(&(data.len() as u32).to_le_bytes());
            body.extend_from_slice(data);
            if data.len() % 2 == 1 {
                body.push(0);
            }
        }
        [b"RIFF", &(body.len() as u32).to_le_bytes()[..], &body].concat()
    }

    #[test]
    fn a_webp_keeps_what_it_looks_like() {
        let vp8x = |flags: u8| [flags, 0, 0, 0, 9, 0, 0, 9, 0, 0];
        let b = riff(&[
            (b"VP8X", &vp8x(0x2c)),
            (b"ICCP", b"profile"),
            (b"VP8 ", b"pixel"),
            (b"EXIF", &[EXIF, &exif(8)].concat()),
            (b"XMP ", SECRET),
        ]);
        let want = riff(&[
            (b"VP8X", &vp8x(0x28)),
            (b"ICCP", b"profile"),
            (b"VP8 ", b"pixel"),
            (b"EXIF", &only_orientation(8)),
        ]);
        assert_eq!(strip(b).unwrap(), want);
        let upright = riff(&[
            (b"VP8X", &vp8x(0x08)),
            (b"VP8L", b"px"),
            (b"EXIF", &exif(1)),
        ]);
        let want = riff(&[(b"VP8X", &vp8x(0)), (b"VP8L", b"px")]);
        assert_eq!(strip(upright).unwrap(), want);
    }

    #[test]
    fn a_gif_keeps_its_frames_and_loop() {
        let head = b"GIF89a\x01\0\x01\0\x80\0\0AAABBB";
        let looped = b"\x21\xff\x0bNETSCAPE2.0\x03\x01\0\0\0";
        let frame = b"\x21\xf9\x04\0\0\0\0\0\x2c\0\0\0\0\x01\0\x01\0\0\x02\x02ab\0";
        let comment = [&b"\x21\xfe"[..], &[SECRET.len() as u8], SECRET, &[0]].concat();
        let xmp = [
            &b"\x21\xff\x0bXMP DataXMP"[..],
            &[SECRET.len() as u8],
            SECRET,
            &[0],
        ]
        .concat();
        let b = [&head[..], looped, &comment, frame, &xmp, frame, b"\x3b"].concat();
        let want = [&head[..], looped, frame, frame, b"\x3b"].concat();
        assert_eq!(strip(b).unwrap(), want);
    }

    fn boxed(kind: &[u8; 4], data: &[u8]) -> Vec<u8> {
        [&((data.len() + 8) as u32).to_be_bytes()[..], kind, data].concat()
    }

    /// A header box's data: its version, no flags, the two times, the rest.
    fn times(version: u8, time: &[u8], rest: &[u8]) -> Vec<u8> {
        [&[version, 0, 0, 0], time, time, rest].concat()
    }

    #[test]
    fn a_video_keeps_its_offsets() {
        let mdia = [
            boxed(b"mdhd", &times(1, b"TIMETIME", b"scale")),
            boxed(b"minf", b"tables"),
        ]
        .concat();
        let trak = [
            boxed(b"tkhd", &times(0, b"TIME", b"track")),
            boxed(b"mdia", &mdia),
            boxed(b"udta", SECRET),
        ]
        .concat();
        let moov = [
            boxed(b"mvhd", &times(0, b"TIME", b"movie")),
            boxed(b"trak", &trak),
            boxed(b"udta", SECRET),
            boxed(b"meta", SECRET),
        ]
        .concat();
        let b = [
            boxed(b"ftyp", b"isom\0\0\0\0mp42"),
            boxed(b"moov", &moov),
            boxed(b"uuid", SECRET),
            boxed(b"prft", b"TIME"),
            boxed(b"mdat", b"frames"),
        ]
        .concat();
        let out = strip(b.clone()).unwrap();
        assert_eq!(out.len(), b.len());
        assert!(!holds(&out, SECRET));
        assert!(!holds(&out, b"TIME"));
        for kept in [
            boxed(b"mvhd", &times(0, &[0; 4], b"movie")),
            boxed(b"tkhd", &times(0, &[0; 4], b"track")),
            boxed(b"mdhd", &times(1, &[0; 8], b"scale")),
            boxed(b"minf", b"tables"),
        ] {
            assert!(holds(&out, &kept), "{kept:?}");
        }
        assert!(out.ends_with(&boxed(b"mdat", b"frames")));
        assert_eq!(super::strip(b.clone(), "video/mp4").unwrap(), out);
        // A box that claims more than there is.
        assert_eq!(strip(b[..b.len() - 3].to_vec()), Err(Unclean));
        // Headers that can't be read: cut short, of a later version, or
        // compressed.
        for bad in [
            boxed(b"mvhd", b""),
            boxed(b"mvhd", b"\0\0\0\0TIME"),
            boxed(b"mvhd", &times(2, b"TIMETIME", b"")),
            boxed(b"cmov", SECRET),
        ] {
            // Another box follows: a short one's times aren't taken there.
            let moov = boxed(b"moov", &[bad, boxed(b"free", &[1; 16])].concat());
            assert_eq!(strip(moov), Err(Unclean));
        }
    }

    #[test]
    fn what_cannot_be_cleaned_is_refused_and_the_rest_left_alone() {
        assert_eq!(strip(boxed(b"ftyp", b"mif1\0\0\0\0heic")), Err(Unclean));
        assert_eq!(strip(b"II*\0raw".to_vec()), Err(Unclean));
        assert_eq!(strip(b"\x1a\x45\xdf\xa3webm".to_vec()), Err(Unclean));
        assert_eq!(strip(b"RIFF\0\0\0\0AVI LIST".to_vec()), Err(Unclean));
        let nested = (0..100_000).fold(boxed(b"ftyp", b"isom\0\0\0\0"), |mut f, i| {
            f.extend_from_slice(&((100_000 - i) * 8u32).to_be_bytes());
            f.extend_from_slice(b"moov");
            f
        });
        assert_eq!(strip(nested), Err(Unclean));
        for raw in [
            &b"IIRO\x08\0"[..],
            b"IIRS\x08\0",
            b"MMOR\0\0",
            b"IIU\0\x18\0",
            b"FUJIFILMCCD-RAW 0201",
            b"FOVb\0\0",
            b"\0MRM\0\0",
            b"II\x1a\0\0\0HEAPCCDR\x02\0",
        ] {
            assert_eq!(strip(raw.to_vec()), Err(Unclean), "{raw:?}");
        }
        assert_eq!(strip(boxed(b"ftyp", b"crx \0\0\0\x01")), Err(Unclean));
        for other in [&b"BEGIN:VCARD"[..], b"%PDF-1.7", b"", b"\xff"] {
            assert_eq!(strip(other.to_vec()).unwrap(), other);
        }
    }

    #[test]
    fn a_picture_or_video_of_another_kind_is_refused_by_its_type() {
        for (mime, b) in [
            ("image/bmp", &b"BM\x3a\0\0\0"[..]),
            ("image/svg+xml", b"<svg/>"),
            ("image/x-unknown", b""),
            ("video/mpeg", b"\0\0\x01\xba"),
            ("video/x-ms-wmv", b"\x30\x26\xb2\x75"),
            // Boxes, but a picture.
            ("image/x-canon-cr3", b"\0\0\0\x08free"),
        ] {
            assert_eq!(super::strip(b.to_vec(), mime), Err(Unclean), "{mime}");
        }
        // Neither a picture nor a video, and a picture under a wrong type.
        for mime in ["text/vcard", "audio/ogg", "application/pdf", ""] {
            assert_eq!(super::strip(b"data".to_vec(), mime).unwrap(), b"data");
        }
        let clean = strip(a_jpeg(6)).unwrap();
        assert_eq!(super::strip(a_jpeg(6), "image/png").unwrap(), clean);
    }

    /// Damaged files end in an answer, never in a panic.
    #[test]
    fn damaged_files_do_not_panic() {
        let samples = [
            a_jpeg(6),
            [PNG.to_vec(), chunk(b"eXIf", &exif(3)), chunk(b"IEND", b"")].concat(),
            riff(&[(b"VP8X", &[0x0c; 10]), (b"EXIF", &exif(8))]),
            b"GIF89a\x01\0\x01\0\x80\0\0AAABBB\x21\xfe\x02ab\0\x3b".to_vec(),
            [
                boxed(b"ftyp", b"isom"),
                boxed(
                    b"moov",
                    &[
                        boxed(b"mvhd", &times(0, b"TIME", b"")),
                        boxed(b"udta", SECRET),
                    ]
                    .concat(),
                ),
            ]
            .concat(),
        ];
        for s in samples {
            for i in 0..s.len() {
                let _ = strip(s[..i].to_vec());
                for v in [0, 1, 0x7f, 0xff] {
                    let mut d = s.clone();
                    d[i] = v;
                    let _ = strip(d);
                }
            }
        }
    }
}
