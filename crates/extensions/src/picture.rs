//! The picture an extension shows itself with.
//!
//! It comes from strangers: its size is checked before it is decoded, and what is kept is
//! a small picture we wrote ourselves, never the original file.

use std::io::Cursor;

use anyhow::{Context as _, Result, bail};
use image::{DynamicImage, ImageDecoder, ImageFormat, ImageReader, Limits, RgbaImage};

/// Largest file looked at. The Marketplace asks for 128 x 128 pixels.
pub(crate) const MAX_BYTES: u64 = 1024 * 1024;
/// Largest picture decoded, on each side.
const MAX_SIDE: u32 = 2048;
/// Most memory for decoding one: its pixels, and some room to work.
const MAX_DECODING: u64 = 32 * 1024 * 1024;
/// What is kept is at most this on each side.
const KEPT_SIDE: u32 = 128;

/// A small picture: at most 128 pixels on each side.
#[derive(Clone, Debug, PartialEq)]
pub struct Picture(RgbaImage);

impl Picture {
    /// Reads a PNG, JPEG, WebP or GIF (its first frame). The content says which it is.
    pub(crate) fn decode(bytes: &[u8]) -> Result<Self> {
        if bytes.len() as u64 > MAX_BYTES {
            bail!("the picture is too large");
        }
        let format = image::guess_format(bytes)?;
        if !matches!(
            format,
            ImageFormat::Png | ImageFormat::Jpeg | ImageFormat::WebP | ImageFormat::Gif
        ) {
            bail!("this kind of picture is not shown");
        }
        let mut limits = Limits::default();
        limits.max_image_width = Some(MAX_SIDE);
        limits.max_image_height = Some(MAX_SIDE);
        limits.max_alloc = Some(MAX_DECODING);
        let mut reader = ImageReader::with_format(Cursor::new(bytes), format);
        reader.limits(limits);
        let decoder = reader.into_decoder()?;
        // Not every decoder looks at the limits for the pixels themselves.
        let (width, height) = decoder.dimensions();
        if width == 0 || height == 0 || width > MAX_SIDE || height > MAX_SIDE {
            bail!("the picture has a size that is not shown");
        }
        if decoder.total_bytes() > MAX_DECODING {
            bail!("the picture is too large");
        }
        let mut picture = DynamicImage::from_decoder(decoder)?;
        if width.max(height) > KEPT_SIDE {
            picture = picture.thumbnail(KEPT_SIDE, KEPT_SIDE);
        }
        Ok(Self(picture.into_rgba8()))
    }

    pub(crate) fn to_png(&self) -> Result<Vec<u8>> {
        let mut bytes = Vec::new();
        self.0
            .write_to(&mut Cursor::new(&mut bytes), ImageFormat::Png)
            .context("the picture can't be kept")?;
        Ok(bytes)
    }

    /// Its pixels: red, green, blue, opacity.
    pub fn into_pixels(self) -> RgbaImage {
        self.0
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    pub(crate) fn png(width: u32, height: u32) -> Vec<u8> {
        let mut bytes = Vec::new();
        RgbaImage::from_pixel(width, height, image::Rgba([10, 20, 30, 255]))
            .write_to(&mut Cursor::new(&mut bytes), ImageFormat::Png)
            .unwrap();
        bytes
    }

    #[test]
    fn pictures_are_made_small_and_keep_their_shape() {
        let size = |w, h| {
            let kept = Picture::decode(&png(w, h)).unwrap();
            let again = Picture::decode(&kept.to_png().unwrap()).unwrap();
            assert_eq!(kept, again);
            kept.into_pixels().dimensions()
        };
        assert_eq!(size(512, 512), (128, 128));
        assert_eq!(size(400, 100), (128, 32));
        assert_eq!(size(2000, 1), (128, 1));
        assert_eq!(size(16, 16), (16, 16), "never made larger");
    }

    #[test]
    fn what_is_too_large_or_no_picture_is_refused() {
        assert!(Picture::decode(b"").is_err());
        assert!(Picture::decode(b"<svg xmlns=\"http://www.w3.org/2000/svg\"/>").is_err());
        assert!(Picture::decode(&png(MAX_SIDE + 1, 1)).is_err());
        assert!(Picture::decode(&vec![0; MAX_BYTES as usize + 1]).is_err());
        // Cut off.
        let whole = png(64, 64);
        assert!(Picture::decode(&whole[..whole.len() / 2]).is_err());
        // One that says it is enormous: 60000 x 60000, in the header alone.
        let mut lies = png(4, 4);
        lies[16..20].copy_from_slice(&60_000u32.to_be_bytes());
        lies[20..24].copy_from_slice(&60_000u32.to_be_bytes());
        assert!(Picture::decode(&lies).is_err());
    }
}
