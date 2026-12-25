//! Moving pictures (GIF, WebP, PNG): one frame at a time.
//!
//! A thread decodes ahead by [`AHEAD`] frames and then waits, so a long recording takes
//! as much memory as a short one, and one that isn't in view takes no processor time. The
//! thread ends with the [`Frames`] it fills.

use std::io::Cursor;
use std::num::NonZeroU32;
use std::sync::Arc;
use std::time::Duration;

use futures::channel::mpsc;
use futures::{SinkExt, StreamExt, executor::block_on};
use gpui::RenderImage;
use image::codecs::{gif::GifDecoder, png::PngDecoder, webp::WebPDecoder};
use image::metadata::LoopCount;
use image::{AnimationDecoder, DynamicImage, ImageDecoder, ImageFormat, ImageResult, Limits};

/// Frames kept ready. The channel holds one more for its sender.
const AHEAD: usize = 1;
/// Files ask for no delay at all to mean "quick"; browsers take that as a tenth of a second.
const NO_DELAY: Duration = Duration::from_millis(10);
const USUAL_DELAY: Duration = Duration::from_millis(100);
const LONGEST_DELAY: Duration = Duration::from_secs(60);

pub(super) struct Frame {
    pub pixels: Arc<RenderImage>,
    /// How long it stays.
    pub delay: Duration,
}

/// The frames as they are to be shown, again and again if the file says so.
pub(super) struct Frames(mpsc::Receiver<Frame>);

impl Frames {
    /// `None` after the last one.
    pub async fn next(&mut self) -> Option<Frame> {
        self.0.next().await
    }
}

fn frames<'a>(
    bytes: &'a [u8],
    format: ImageFormat,
    limits: &Limits,
) -> ImageResult<Option<(image::Frames<'a>, LoopCount)>> {
    let bytes = Cursor::new(bytes);
    Ok(match format {
        ImageFormat::Gif => {
            let mut decoder = GifDecoder::new(bytes)?;
            decoder.set_limits(limits.clone())?;
            let loops = decoder.loop_count();
            Some((decoder.into_frames(), loops))
        }
        ImageFormat::WebP => {
            let mut decoder = WebPDecoder::new(bytes)?;
            decoder.set_limits(limits.clone())?;
            let loops = decoder.loop_count();
            (decoder.has_animation()).then(|| (decoder.into_frames(), loops))
        }
        ImageFormat::Png => {
            let decoder = PngDecoder::with_limits(bytes, limits.clone())?;
            if !decoder.is_apng()? {
                return Ok(None);
            }
            let decoder = decoder.apng()?;
            let loops = decoder.loop_count();
            Some((decoder.into_frames(), loops))
        }
        _ => None,
    })
}

/// Whether there is more than one frame.
pub(super) fn moves(bytes: &[u8], format: ImageFormat, limits: &Limits) -> bool {
    match frames(bytes, format, limits) {
        Ok(Some((frames, _))) => frames.take(2).filter(Result::is_ok).count() == 2,
        _ => false,
    }
}

/// Starts decoding. `shown` is the size to keep the frames in.
pub(super) fn play(
    bytes: Arc<[u8]>,
    format: ImageFormat,
    limits: Limits,
    shown: (u32, u32),
) -> std::io::Result<Frames> {
    let (sender, receiver) = mpsc::channel(AHEAD);
    std::thread::Builder::new()
        .name("animation".into())
        .spawn(move || decode_all(&bytes, format, &limits, shown, sender))?;
    Ok(Frames(receiver))
}

fn decode_all(
    bytes: &[u8],
    format: ImageFormat,
    limits: &Limits,
    shown: (u32, u32),
    mut sender: mpsc::Sender<Frame>,
) {
    let mut passes = 0;
    loop {
        let Ok(Some((frames, loops))) = frames(bytes, format, limits) else {
            return;
        };
        let mut count = 0;
        // What comes after damage is left out.
        for frame in frames.map_while(Result::ok) {
            count += 1;
            let delay = delay(Duration::from(frame.delay()));
            let mut picture = DynamicImage::ImageRgba8(frame.into_buffer());
            if (picture.width(), picture.height()) != shown {
                picture = picture.thumbnail_exact(shown.0, shown.1);
            }
            let pixels = super::drawable(picture);
            if block_on(sender.send(Frame { pixels, delay })).is_err() {
                return; // Not wanted any more.
            }
        }
        passes += 1;
        if count < 2 || finished(loops, passes) {
            return;
        }
    }
}

fn finished(loops: LoopCount, passes: u32) -> bool {
    match loops {
        LoopCount::Infinite => false,
        LoopCount::Finite(times) => passes >= NonZeroU32::get(times),
    }
}

fn delay(asked: Duration) -> Duration {
    if asked <= NO_DELAY {
        return USUAL_DELAY;
    }
    asked.min(LONGEST_DELAY)
}

#[cfg(test)]
mod tests {
    use image::codecs::gif::{GifEncoder, Repeat};
    use image::{Delay, RgbaImage};

    use super::*;

    fn gif(frames: u8, repeat: Repeat) -> Vec<u8> {
        let mut bytes = Vec::new();
        let mut encoder = GifEncoder::new(&mut bytes);
        encoder.set_repeat(repeat).unwrap();
        for i in 0..frames {
            let picture = RgbaImage::from_pixel(8, 6, image::Rgba([i * 40, 0, 0, 255]));
            let delay = Delay::from_numer_denom_ms(50, 1);
            (encoder.encode_frame(image::Frame::from_parts(picture, 0, 0, delay))).unwrap();
        }
        drop(encoder);
        bytes
    }

    fn all(bytes: Vec<u8>, most: usize) -> Vec<(u8, Duration)> {
        let frames = play(bytes.into(), ImageFormat::Gif, Limits::default(), (8, 6)).unwrap();
        // Blue first: red is the third byte.
        let red = |f: Frame| (f.pixels.as_bytes(0).unwrap()[2], f.delay);
        block_on(frames.0.take(most).map(red).collect())
    }

    #[test]
    fn frames_come_in_order_and_as_often_as_the_file_says() {
        let wait = Duration::from_millis(50);
        let once = [(0, wait), (40, wait), (80, wait)];
        assert_eq!(all(gif(3, Repeat::Infinite), 7)[..3], once);
        assert_eq!(all(gif(3, Repeat::Infinite), 7).len(), 7);
        let twice = all(gif(3, Repeat::Finite(2)), 100).len();
        assert!((6..=9).contains(&twice), "{twice}");
    }

    #[test]
    fn a_damaged_file_ends_or_starts_again() {
        let whole = gif(4, Repeat::Infinite);
        for length in 0..whole.len() {
            // It must never hang without giving a frame.
            all(whole[..length].to_vec(), 5);
        }
    }

    #[test]
    fn only_what_has_more_than_one_frame_moves() {
        let limits = Limits::default();
        assert!(moves(&gif(2, Repeat::Infinite), ImageFormat::Gif, &limits));
        assert!(!moves(&gif(1, Repeat::Infinite), ImageFormat::Gif, &limits));
        assert!(!moves(b"GIF89a", ImageFormat::Gif, &limits));
        let mut still = Cursor::new(Vec::new());
        let picture = RgbaImage::new(4, 4);
        picture.write_to(&mut still, ImageFormat::Png).unwrap();
        assert!(!moves(still.get_ref(), ImageFormat::Png, &limits));
    }

    #[test]
    fn delays_make_sense() {
        assert_eq!(delay(Duration::ZERO), USUAL_DELAY);
        assert_eq!(delay(NO_DELAY), USUAL_DELAY);
        let twentieth = Duration::from_millis(20);
        assert_eq!(delay(twentieth), twentieth);
        assert_eq!(delay(Duration::from_secs(9999)), LONGEST_DELAY);
    }
}
