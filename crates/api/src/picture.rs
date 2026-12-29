//! Pictures at a size that models take and that does not fill their memory.
use std::io::Cursor;

use anyhow::{Context, Result};
use image::{DynamicImage, ImageDecoder, ImageFormat, ImageReader, Limits, imageops::FilterType, metadata::Orientation};

/// Models shrink larger pictures themselves.
const SIDE: u32 = 1568;
const BYTES: usize = 1_500_000;

/// Whether the bytes begin like a picture that models know.
pub fn kind(data: &[u8]) -> Option<&'static str> {
    match data {
        [0x89, b'P', b'N', b'G', ..] => Some("image/png"),
        [0xff, 0xd8, 0xff, ..] => Some("image/jpeg"),
        [b'G', b'I', b'F', b'8', ..] => Some("image/gif"),
        [b'R', b'I', b'F', b'F', _, _, _, _, b'W', b'E', b'B', b'P', ..] => Some("image/webp"),
        _ => None,
    }
}

/// Type and bytes of the picture, made smaller and turned upright if needed.
pub fn fit(data: Vec<u8>) -> Result<(&'static str, Vec<u8>)> {
    let mut limits = Limits::default();
    limits.max_alloc = Some(256 * 1024 * 1024);
    let mut reader = ImageReader::new(Cursor::new(&data)).with_guessed_format()?;
    reader.limits(limits);
    let mut decoder = reader.into_decoder().context("this is no picture")?;
    let turned = decoder.orientation().unwrap_or(Orientation::NoTransforms);
    let mut picture = DynamicImage::from_decoder(decoder).context("the picture cannot be read")?;
    let large = picture.width().max(picture.height()) > SIDE;
    // Not every server knows the other types.
    if let Some(kind @ ("image/png" | "image/jpeg")) = kind(&data)
        && !large
        && data.len() <= BYTES
        && turned == Orientation::NoTransforms
    {
        return Ok((kind, data));
    }
    picture.apply_orientation(turned);
    let picture = if large { picture.resize(SIDE, SIDE, FilterType::Triangle) } else { picture };
    let write = |picture: &DynamicImage, format| {
        let mut out = Vec::new();
        picture.write_to(&mut Cursor::new(&mut out), format).map(|()| out)
    };
    // Text on a screen stays sharp only without losses.
    let png = write(&picture, ImageFormat::Png)?;
    if png.len() <= BYTES {
        return Ok(("image/png", png));
    }
    Ok(("image/jpeg", write(&picture.to_rgb8().into(), ImageFormat::Jpeg)?))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn large_pictures_become_smaller() {
        let mut data = Vec::new();
        DynamicImage::new_rgb8(3000, 1000).write_to(&mut Cursor::new(&mut data), ImageFormat::Png).unwrap();
        let (kind, small) = fit(data.clone()).unwrap();
        let picture = image::load_from_memory(&small).unwrap();
        assert_eq!((kind, picture.width(), picture.height()), ("image/png", 1568, 523));
        let same = fit(small.clone()).unwrap().1;
        assert_eq!(same, small);
        assert!(fit(b"text".to_vec()).is_err());
    }
}
