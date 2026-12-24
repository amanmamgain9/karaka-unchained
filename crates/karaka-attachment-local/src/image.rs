//! What an image is, read from its bytes: the type, the size a viewer sees,
//! and whether the file is whole. (dsh: `detectImage`,
//! `attachment-local/src/image.ts:116`, which decodes every pixel with
//! sharp.)
//!
//! Nothing is decoded here. A file is walked from its signature to its last
//! block, so one cut short is refused; one damaged inside a block isn't
//! noticed. A crate that reads headers would give the size alone, and
//! finding the end needs this same walk, so there is none.
//!
//! Every read is bounds-checked: anything out of place is `None`.

use karaka_attachment::ImageMediaType;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Detected {
    pub media_type: ImageMediaType,
    /// With EXIF orientation applied, as a viewer shows it.
    pub width: u32,
    pub height: u32,
}

/// `None` for anything but a whole PNG, JPEG, WebP or GIF. Bytes after the
/// image's end are allowed, as some cameras write them.
pub fn detect(data: &[u8]) -> Option<Detected> {
    let media_type = ImageMediaType::detect(data)?;
    let (width, height, exif) = match media_type {
        ImageMediaType::Png => png(data)?,
        ImageMediaType::Jpeg => jpeg(data)?,
        ImageMediaType::Webp => webp(data)?,
        ImageMediaType::Gif => gif(data)?,
    };
    if width == 0 || height == 0 {
        return None;
    }
    // Orientations 5 to 8 turn the picture on its side.
    let turned = matches!(exif.and_then(orientation), Some(5..=8));
    let (width, height) = if turned {
        (height, width)
    } else {
        (width, height)
    };
    Some(Detected {
        media_type,
        width,
        height,
    })
}

/// The stored width and height, and the EXIF data if there is any.
type Parts<'a> = Option<(u32, u32, Option<&'a [u8]>)>;

/// Chunks of a length, a name, data and a checksum, from `IHDR` to `IEND`.
fn png(data: &[u8]) -> Parts<'_> {
    let mut at = 8;
    let mut size = None;
    let mut exif = None;
    let mut has_pixels = false;
    loop {
        let length = u32_be(data, at)? as usize;
        let name = slice(data, at + 4, 4)?;
        let body = slice(data, at + 8, length)?;
        at = at.checked_add(length)?.checked_add(12)?;
        if at > data.len() || (size.is_none() && name != b"IHDR") {
            return None;
        }
        match name {
            b"IHDR" if length == 13 => size = Some((u32_be(body, 0)?, u32_be(body, 4)?)),
            b"IHDR" => return None,
            b"IDAT" => has_pixels = true,
            b"eXIf" => exif = Some(body),
            b"IEND" => {
                let (width, height) = size.filter(|_| has_pixels)?;
                return Some((width, height, exif));
            }
            _ => {}
        }
    }
}

/// Marked segments, with coded pixels after each scan's header, up to the
/// end marker.
fn jpeg(data: &[u8]) -> Parts<'_> {
    let mut at = 2;
    let mut size = None;
    let mut exif = None;
    let mut has_pixels = false;
    loop {
        if *data.get(at)? != 0xFF {
            return None;
        }
        // Any number of 0xFF may come before a marker.
        while *data.get(at)? == 0xFF {
            at += 1;
        }
        let marker = data[at];
        at += 1;
        match marker {
            0xD9 => {
                let (width, height) = size.filter(|_| has_pixels)?;
                return Some((width, height, exif));
            }
            // These have no body.
            0x01 | 0xD0..=0xD7 => continue,
            0x00 | 0xD8 => return None,
            _ => {}
        }
        let length = usize::from(u16_be(data, at)?);
        let body = slice(data, at + 2, length.checked_sub(2)?)?;
        at += length;
        match marker {
            // A frame header: the precision, the height, the width.
            0xC0..=0xC3 | 0xC5..=0xC7 | 0xC9..=0xCB | 0xCD..=0xCF if size.is_none() => {
                size = Some((u16_be(body, 3)?.into(), u16_be(body, 1)?.into()));
            }
            0xE1 if exif.is_none() => exif = body.strip_prefix(b"Exif\0\0"),
            0xDA => {
                has_pixels = true;
                at = scan_end(data, at)?;
            }
            _ => {}
        }
    }
}

/// Where the coded pixels that start at `at` give way to a marker. In them
/// 0xFF is followed by a 0, or by a restart marker.
fn scan_end(data: &[u8], mut at: usize) -> Option<usize> {
    loop {
        at += data.get(at..)?.iter().position(|byte| *byte == 0xFF)?;
        match data.get(at + 1)? {
            0x00 | 0xD0..=0xD7 => at += 2,
            _ => return Some(at),
        }
    }
}

/// A RIFF file: its own length, then chunks of a name, a length and data,
/// each padded to an even length.
fn webp(data: &[u8]) -> Parts<'_> {
    let data = slice(data, 8, u32_le(data, 4)? as usize)?;
    let mut at = 4;
    let mut size = None;
    let mut exif = None;
    let mut has_pixels = false;
    while at < data.len() {
        let name = slice(data, at, 4)?;
        let length = u32_le(data, at + 4)? as usize;
        let body = slice(data, at + 8, length)?;
        at = at.checked_add(8)?.checked_add(length)?;
        at += at % 2;
        let found = match name {
            // The canvas: each side less 1, in 24 bits.
            b"VP8X" => Some((1 + u24_le(body, 4)?, 1 + u24_le(body, 7)?)),
            // A key frame's tag and start code, then 14 bits a side.
            b"VP8 " => {
                if body.first()? % 2 != 0 || slice(body, 3, 3)? != b"\x9D\x01\x2A" {
                    return None;
                }
                let side = |at| Some(u32::from(u16_le(body, at)? & 0x3FFF));
                Some((side(6)?, side(8)?))
            }
            // A signature byte, then each side less 1, in 14 bits.
            b"VP8L" => {
                let bits = u32_le(body, 1).filter(|_| body[0] == 0x2F)?;
                Some((1 + (bits & 0x3FFF), 1 + ((bits >> 14) & 0x3FFF)))
            }
            _ => None,
        };
        size = size.or(found);
        has_pixels |= matches!(name, b"VP8 " | b"VP8L" | b"ANMF");
        if name == b"EXIF" {
            exif = Some(body.strip_prefix(b"Exif\0\0").unwrap_or(body));
        }
    }
    let (width, height) = size.filter(|_| has_pixels)?;
    Some((width, height, exif))
}

/// The screen's size, then extensions and frames made of sub-blocks, up to
/// the trailer.
fn gif(data: &[u8]) -> Parts<'_> {
    /// The length of the color table a flags byte tells of.
    fn table(flags: u8) -> usize {
        if flags & 0x80 == 0 {
            0
        } else {
            3 << ((flags & 7) + 1)
        }
    }
    /// Past the sub-blocks at `at`, each a length and its data, the last
    /// one empty.
    fn blocks(data: &[u8], mut at: usize) -> Option<usize> {
        loop {
            let length = usize::from(*data.get(at)?);
            at += 1 + length;
            if length == 0 {
                return Some(at);
            }
        }
    }
    let (width, height) = (u16_le(data, 6)?, u16_le(data, 8)?);
    let mut at = 13 + table(*data.get(10)?);
    let mut has_pixels = false;
    loop {
        match data.get(at)? {
            0x21 => at = blocks(data, at + 2)?,
            0x2C => {
                let flags = *data.get(at + 9)?;
                // The descriptor, its colors, and the code size.
                at = blocks(data, at + 10 + table(flags) + 1)?;
                has_pixels = true;
            }
            0x3B if has_pixels => return Some((width.into(), height.into(), None)),
            _ => return None,
        }
    }
}

/// The orientation tag in EXIF data's first directory.
fn orientation(exif: &[u8]) -> Option<u16> {
    let little = match exif.get(..4)? {
        b"II*\0" => true,
        b"MM\0*" => false,
        _ => return None,
    };
    let short = |at| {
        if little {
            u16_le(exif, at)
        } else {
            u16_be(exif, at)
        }
    };
    let directory = if little {
        u32_le(exif, 4)
    } else {
        u32_be(exif, 4)
    }? as usize;
    (0..usize::from(short(directory)?))
        .map(|entry| directory + 2 + entry * 12)
        .find(|at| short(*at) == Some(0x0112))
        .and_then(|at| short(at + 8))
}

fn slice(data: &[u8], at: usize, length: usize) -> Option<&[u8]> {
    data.get(at..at.checked_add(length)?)
}

fn array<const N: usize>(data: &[u8], at: usize) -> Option<[u8; N]> {
    slice(data, at, N)?.try_into().ok()
}

fn u16_be(data: &[u8], at: usize) -> Option<u16> {
    array(data, at).map(u16::from_be_bytes)
}

fn u16_le(data: &[u8], at: usize) -> Option<u16> {
    array(data, at).map(u16::from_le_bytes)
}

fn u32_be(data: &[u8], at: usize) -> Option<u32> {
    array(data, at).map(u32::from_be_bytes)
}

fn u32_le(data: &[u8], at: usize) -> Option<u32> {
    array(data, at).map(u32::from_le_bytes)
}

fn u24_le(data: &[u8], at: usize) -> Option<u32> {
    let [a, b, c] = array(data, at)?;
    Some(u32::from_le_bytes([a, b, c, 0]))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Whole images of 3 by 2 pixels, made with Pillow. EXIF turns two of
    /// them on their side.
    const SAMPLES: [(&[u8], Detected); 8] = [
        (
            include_bytes!("../tests/samples/3x2.png"),
            sized(ImageMediaType::Png, 3, 2),
        ),
        (
            include_bytes!("../tests/samples/3x2.jpg"),
            sized(ImageMediaType::Jpeg, 3, 2),
        ),
        (
            include_bytes!("../tests/samples/progressive.jpg"),
            sized(ImageMediaType::Jpeg, 3, 2),
        ),
        (
            include_bytes!("../tests/samples/lossy.webp"),
            sized(ImageMediaType::Webp, 3, 2),
        ),
        (
            include_bytes!("../tests/samples/lossless.webp"),
            sized(ImageMediaType::Webp, 3, 2),
        ),
        (
            include_bytes!("../tests/samples/turned.jpg"),
            sized(ImageMediaType::Jpeg, 2, 3),
        ),
        (
            include_bytes!("../tests/samples/turned.webp"),
            sized(ImageMediaType::Webp, 2, 3),
        ),
        (
            include_bytes!("../tests/samples/animated.gif"),
            sized(ImageMediaType::Gif, 3, 2),
        ),
    ];

    const fn sized(media_type: ImageMediaType, width: u32, height: u32) -> Detected {
        Detected {
            media_type,
            width,
            height,
        }
    }

    #[test]
    fn each_kind_of_image_is_read_and_one_cut_anywhere_is_refused() {
        for (data, whole) in SAMPLES {
            assert_eq!(detect(data), Some(whole));
            for end in 0..data.len() {
                assert_eq!(detect(&data[..end]), None, "{whole:?} cut at {end}");
            }
            assert_eq!(detect(&[data, b"more"].concat()), Some(whole));
        }
    }

    /// No byte, whatever it becomes, makes a read go out of bounds or on
    /// for ever.
    #[test]
    fn a_changed_byte_never_panics() {
        for (data, _) in SAMPLES {
            for at in 0..data.len() {
                for value in [0, 1, 0x7F, 0x80, 0xC0, 0xD9, 0xFE, 0xFF] {
                    let mut data = data.to_vec();
                    data[at] = value;
                    let _ = detect(&data);
                }
            }
        }
    }

    #[test]
    fn lengths_that_lie_and_missing_parts_are_refused() {
        let png = |chunks: &[(&[u8; 4], u32, &[u8])]| {
            let mut data = b"\x89PNG\r\n\x1a\n".to_vec();
            for (name, length, body) in chunks {
                data.extend(length.to_be_bytes());
                data.extend(*name);
                data.extend(*body);
                data.extend([0; 4]);
            }
            data
        };
        let header = b"\0\0\0\x03\0\0\0\x02\x08\x02\0\0\0";
        let flat = b"\0\0\0\0\0\0\0\x02\x08\x02\0\0\0";
        assert!(
            detect(&png(&[
                (b"IHDR", 13, header),
                (b"IDAT", 1, b"x"),
                (b"IEND", 0, b"")
            ]))
            .is_some()
        );
        for (name, data) in [
            ("nothing", Vec::new()),
            ("text", b"<svg xmlns=".to_vec()),
            (
                "no pixels",
                png(&[(b"IHDR", 13, header), (b"IEND", 0, b"")]),
            ),
            ("no header", png(&[(b"IDAT", 1, b"x"), (b"IEND", 0, b"")])),
            (
                "no width",
                png(&[(b"IHDR", 13, flat), (b"IDAT", 1, b"x"), (b"IEND", 0, b"")]),
            ),
            (
                "an endless chunk",
                png(&[(b"IHDR", 13, header), (b"IDAT", u32::MAX, b"x")]),
            ),
            (
                "a short segment",
                b"\xFF\xD8\xFF\xE0\0\x01\xFF\xD9".to_vec(),
            ),
            ("an empty jpeg", b"\xFF\xD8\xFF\xD9".to_vec()),
            (
                "a short webp",
                b"RIFF\xFF\xFF\xFF\xFFWEBPVP8 \0\0\0\0".to_vec(),
            ),
            ("an empty webp", b"RIFF\x04\0\0\0WEBP".to_vec()),
            ("an empty gif", b"GIF89a\x03\0\x02\0\0\0\0\x3B".to_vec()),
        ] {
            assert_eq!(detect(&data), None, "{name}");
        }
    }
}
