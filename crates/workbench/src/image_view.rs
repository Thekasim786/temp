//! A picture in a tab: fitted to the tab, or zoomed (Ctrl+wheel, `+`, `-`, `0`, `1`,
//! double-click) and moved around by dragging or the wheel.
//!
//! - **Off the UI thread:** the file is read and decoded in the background, again when
//!   it changes on disk. The old picture stays until the new one is ready.
//! - **Untrusted and bounded:** only regular files up to [`MAX_FILE`] are read, a
//!   picture's claimed size is checked before anything is decoded, and one with more
//!   than [`MAX_SHOWN`] pixels is made smaller, so no picture keeps more than 64 MB
//!   of pixels. SVG files open as text: they can refer to other files.
//! - **Moving pictures** play while they are in view, a frame at a time; Space stops them.
//! - **Freed with the tab:** the graphics memory too.

mod animation;

use std::cell::Cell;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::Arc;
use std::time::{Instant, SystemTime};

use gpui::{
    App, Bounds, Context, Corners, FocusHandle, Focusable, KeyDownEvent, MouseButton,
    MouseDownEvent, MouseMoveEvent, Pixels, Point, RenderImage, ScrollEvent, SharedString, Task,
    Window, canvas, div, fill, point, prelude::*, px, size,
};
use image::{DynamicImage, ImageDecoder, ImageFormat, ImageReader, Limits};
use ui::theme::{self, scaled};

const MB: u64 = 1024 * 1024;
/// The largest file that is read.
const MAX_FILE: u64 = 64 * MB;
/// The most pixels a picture may have, and the longest side.
const MAX_PIXELS: u64 = 100_000_000;
const MAX_SIDE: u32 = 65_535;
/// Memory for decoding: 100 million pixels of 4 bytes, and some room to work.
const MAX_DECODING: u64 = 512 * MB;
/// The most pixels kept to show, and the longest side graphics cards take.
const MAX_SHOWN: u64 = 16_777_216;
const MAX_SHOWN_SIDE: u32 = 8192;

/// How far one can zoom, in screen pixels per pixel of the picture.
const MIN_SCALE: f32 = 0.02;
const MAX_SCALE: f32 = 32.;
/// What a zoom step multiplies by, and what an arrow key moves by.
const ZOOM_STEP: f32 = 1.25;
const STEP: f32 = 48.;

/// Whether a file with this name opens as a picture.
pub fn is_image(path: &Path) -> bool {
    const EXTENSIONS: [&str; 8] = ["png", "jpg", "jpeg", "jpe", "jfif", "webp", "gif", "bmp"];
    (path.extension().and_then(|e| e.to_str()))
        .is_some_and(|e| EXTENSIONS.iter().any(|known| known.eq_ignore_ascii_case(e)))
}

/// A decoded picture, ready to draw.
struct Picture {
    pixels: Arc<RenderImage>,
    /// The size in the file (what is drawn may be smaller).
    width: u32,
    height: u32,
    reduced: bool,
    format: ImageFormat,
    bytes: u64,
    motion: Motion,
}

/// Whether a picture moves.
enum Motion {
    Still,
    /// The file, to play it from.
    Moves(Arc<[u8]>),
    /// It would, but its frames are too large to play.
    TooLarge,
}

/// How far a moving picture is.
#[derive(Default)]
enum Play {
    /// Not started.
    #[default]
    Ready,
    /// Waiting for the next frame and for its time.
    Waiting(#[expect(dead_code, reason = "ends with this")] Task<()>),
    /// A frame is shown until then; the next one is asked for when it has been drawn.
    Shown(animation::Frames, Instant),
    /// The last frame stays.
    Over,
}

/// Tells whether a file changed since it was read.
type Stamp = (u64, Option<SystemTime>);

pub struct ImageView {
    path: PathBuf,
    picture: Option<Picture>,
    problem: Option<SharedString>,
    stamp: Option<Stamp>,
    /// Screen pixels per pixel of the picture; `None` fits it to the tab.
    zoom: Option<f32>,
    /// The point of the picture (0 to 1 on both axes) in the middle of the tab.
    center: Point<f32>,
    /// Where the picture was last drawn: what mouse positions refer to.
    area: Rc<Cell<Bounds<Pixels>>>,
    drag: Option<Point<Pixels>>,
    play: Play,
    paused: bool,
    focus_handle: FocusHandle,
    task: Option<Task<()>>,
}

impl Focusable for ImageView {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus_handle.clone()
    }
}

impl ImageView {
    pub fn new(path: PathBuf, cx: &mut Context<Self>) -> Self {
        cx.on_release(|this, cx| {
            if let Some(picture) = this.picture.take() {
                cx.drop_image(picture.pixels, None);
            }
        })
        .detach();
        let mut view = Self {
            path,
            picture: None,
            problem: None,
            stamp: None,
            zoom: None,
            center: point(0.5, 0.5),
            area: Rc::default(),
            drag: None,
            play: Play::default(),
            paused: false,
            focus_handle: cx.focus_handle(),
            task: None,
        };
        view.check_disk(cx);
        view
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    /// The file was renamed.
    pub fn set_path(&mut self, path: PathBuf, cx: &mut Context<Self>) {
        self.path = path;
        self.check_disk(cx);
        cx.notify();
    }

    /// Reads the file if it isn't the one shown. A later call replaces one that has not
    /// finished.
    pub fn check_disk(&mut self, cx: &mut Context<Self>) {
        let (path, known) = (self.path.clone(), self.stamp);
        self.task = Some(cx.spawn(async move |this, cx| {
            let read = cx.background_spawn(async move { read(&path, known) }).await;
            this.update(cx, |this, cx| {
                match read {
                    Ok(None) => return,
                    Ok(Some((picture, stamp))) => {
                        this.stamp = Some(stamp);
                        this.problem = None;
                        this.play = Play::default();
                        if let Some(old) = this.picture.replace(picture) {
                            cx.drop_image(old.pixels, None);
                        }
                    }
                    // What was read before stays in view, with the reason.
                    Err(problem) => {
                        this.stamp = None;
                        this.problem = Some(problem.into());
                    }
                }
                cx.notify();
            })
            .ok();
        }));
    }

    /// Called when the picture is drawn, so one that isn't in view stands still: waits
    /// for the next frame of a moving one.
    fn play_on(&mut self, cx: &mut Context<Self>) {
        if self.paused {
            return;
        }
        let Some(picture) = &self.picture else {
            return;
        };
        let Motion::Moves(file) = &picture.motion else {
            return;
        };
        let (mut frames, due) = match std::mem::take(&mut self.play) {
            Play::Ready => {
                let shown = picture.pixels.size(0);
                let shown = (shown.width.0 as u32, shown.height.0 as u32);
                match animation::play(file.clone(), picture.format, limits(), shown) {
                    Ok(frames) => (frames, Instant::now()),
                    Err(err) => {
                        eprintln!("could not play a picture: {err}");
                        self.play = Play::Over;
                        return;
                    }
                }
            }
            Play::Shown(frames, due) => (frames, due),
            other => {
                self.play = other;
                return;
            }
        };
        self.play = Play::Waiting(cx.spawn(async move |this, cx| {
            let wait = due.saturating_duration_since(Instant::now());
            cx.background_executor().timer(wait).await;
            let frame = frames.next().await;
            this.update(cx, |this, cx| {
                let (Some(frame), Some(picture)) = (frame, this.picture.as_mut()) else {
                    this.play = Play::Over;
                    return;
                };
                let old = std::mem::replace(&mut picture.pixels, frame.pixels);
                cx.drop_image(old, None);
                this.play = Play::Shown(frames, Instant::now() + frame.delay);
                cx.notify();
            })
            .ok();
        }));
    }

    /// The size of the area and of the picture, in screen pixels.
    fn sizes(&self, window: &Window) -> Option<(Point<f32>, Point<f32>)> {
        let picture = self.picture.as_ref()?;
        let (area, factor) = (self.area.get().size, window.scale_factor());
        Some((
            point(area.width.as_f32() * factor, area.height.as_f32() * factor),
            point(picture.width as f32, picture.height as f32),
        ))
    }

    /// Zooms by `factor`, keeping the point of the picture at `at` (in the window) where
    /// it is; the middle of the tab without one.
    fn zoom_by(
        &mut self,
        factor: f32,
        at: Option<Point<Pixels>>,
        window: &Window,
        cx: &mut Context<Self>,
    ) {
        let Some((area, picture)) = self.sizes(window) else {
            return;
        };
        let now = self.zoom.unwrap_or_else(|| fitting(area, picture));
        self.zoom_to((now * factor).clamp(MIN_SCALE, MAX_SCALE), at, window, cx);
    }

    fn zoom_to(
        &mut self,
        scale: f32,
        at: Option<Point<Pixels>>,
        window: &Window,
        cx: &mut Context<Self>,
    ) {
        let Some((area, picture)) = self.sizes(window) else {
            return;
        };
        let now = self.zoom.unwrap_or_else(|| fitting(area, picture));
        let factor = window.scale_factor();
        let at = at.map_or(point(area.x / 2., area.y / 2.), |at| {
            let at = at - self.area.get().origin;
            point(at.x.as_f32() * factor, at.y.as_f32() * factor)
        });
        self.center = center_after_zoom(area, picture, self.center, now, scale, at);
        self.zoom = Some(scale);
        cx.notify();
    }

    fn fit(&mut self, cx: &mut Context<Self>) {
        self.zoom = None;
        self.center = point(0.5, 0.5);
        cx.notify();
    }

    /// Moves the picture by `by`.
    fn pan(&mut self, by: Point<Pixels>, window: &Window, cx: &mut Context<Self>) {
        let Some((area, picture)) = self.sizes(window) else {
            return;
        };
        let scale = self.zoom.unwrap_or_else(|| fitting(area, picture));
        let factor = window.scale_factor();
        let moved = point(
            self.center.x - by.x.as_f32() * factor / (picture.x * scale),
            self.center.y - by.y.as_f32() * factor / (picture.y * scale),
        );
        let center = clamp_center(area, picture, moved, scale);
        if center != self.center {
            self.center = center;
            cx.notify();
        }
    }

    fn on_key(&mut self, event: &KeyDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        let keys = &event.keystroke;
        if keys.modifiers.control || keys.modifiers.alt || keys.modifiers.platform {
            return;
        }
        match keys.key.as_str() {
            "space" if self.moves() => {
                self.paused = !self.paused;
                cx.notify();
            }
            "+" | "=" => self.zoom_by(ZOOM_STEP, None, window, cx),
            "-" => self.zoom_by(1. / ZOOM_STEP, None, window, cx),
            "0" => self.fit(cx),
            "1" => self.zoom_to(1., None, window, cx),
            "left" => self.pan(point(px(STEP), px(0.)), window, cx),
            "right" => self.pan(point(px(-STEP), px(0.)), window, cx),
            "up" => self.pan(point(px(0.), px(STEP)), window, cx),
            "down" => self.pan(point(px(0.), px(-STEP)), window, cx),
            _ => return,
        }
        cx.stop_propagation();
    }

    fn on_wheel(&mut self, event: &ScrollEvent, window: &mut Window, cx: &mut Context<Self>) {
        let delta = event.delta.pixel_delta(px(STEP));
        if event.modifiers.control || event.modifiers.platform {
            // The same whether a notch comes as one event or as many small ones.
            let notches = (delta.y.as_f32() / (3. * STEP)).clamp(-4., 4.);
            self.zoom_by(ZOOM_STEP.powf(notches), Some(event.position), window, cx);
        } else if event.modifiers.shift && delta.x == px(0.) {
            self.pan(point(delta.y, px(0.)), window, cx);
        } else {
            self.pan(delta, window, cx);
        }
        cx.stop_propagation();
    }

    fn on_mouse_down(
        &mut self,
        event: &MouseDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        window.focus(&self.focus_handle, cx);
        if event.click_count == 2 {
            match self.zoom {
                None => self.zoom_to(1., Some(event.position), window, cx),
                Some(_) => self.fit(cx),
            }
        }
        self.drag = Some(event.position);
    }

    fn on_mouse_move(
        &mut self,
        event: &MouseMoveEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(from) = self.drag else {
            return;
        };
        // The button may have been let go of outside the window.
        if event.pressed_button != Some(MouseButton::Left) {
            self.drag = None;
            return;
        }
        self.drag = Some(event.position);
        self.pan(event.position - from, window, cx);
    }

    fn moves(&self) -> bool {
        let motion = self.picture.as_ref().map(|p| &p.motion);
        matches!(motion, Some(Motion::Moves(_)))
    }

    /// What the line under the picture says.
    fn facts(&self, window: &Window) -> Vec<SharedString> {
        let Some(picture) = &self.picture else {
            return Vec::new();
        };
        let scale = self.zoom.or_else(|| {
            let (area, picture) = self.sizes(window)?;
            (area.x > 0. && area.y > 0.).then(|| fitting(area, picture))
        });
        let mut facts: Vec<SharedString> = vec![
            format!("{} × {}", picture.width, picture.height).into(),
            format_name(picture.format).into(),
            file_size(picture.bytes).into(),
        ];
        if let Some(scale) = scale {
            facts.push(format!("{}%", (scale * 100.).round()).into());
        }
        if picture.reduced {
            facts.push("Very large: shown with less detail".into());
        }
        match picture.motion {
            Motion::Still => {}
            Motion::Moves(_) if self.paused => facts.push("Stopped: Space plays it".into()),
            Motion::Moves(_) => facts.push("Space stops it".into()),
            Motion::TooLarge => facts.push("Too large to play: its first frame".into()),
        }
        facts
    }
}

impl Render for ImageView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        self.play_on(cx);
        let picture = self.picture.as_ref().map(|p| {
            let (pixels, area) = (p.pixels.clone(), self.area.clone());
            let (width, height) = (p.width as f32, p.height as f32);
            let (zoom, center) = (self.zoom, self.center);
            let this = cx.entity().downgrade();
            canvas(
                move |bounds, window, _| {
                    // The line below says the scale, which follows from the size.
                    if area.replace(bounds).size != bounds.size {
                        window.on_next_frame(move |_, cx| {
                            this.update(cx, |_, cx| cx.notify()).ok();
                        });
                    }
                },
                move |bounds, _, window, _| {
                    let factor = window.scale_factor();
                    let area = point(
                        bounds.size.width.as_f32() * factor,
                        bounds.size.height.as_f32() * factor,
                    );
                    let picture = point(width, height);
                    let scale = zoom.unwrap_or_else(|| fitting(area, picture));
                    let corner = corner(area, picture, center, scale);
                    let place = Bounds {
                        origin: bounds.origin + point(px(corner.x / factor), px(corner.y / factor)),
                        size: size(px(width * scale / factor), px(height * scale / factor)),
                    };
                    // Transparent parts show squares.
                    let squares = gpui::checkerboard(theme::muted_foreground().opacity(0.15), 8.);
                    window.paint_quad(fill(place.intersect(&bounds), squares));
                    if let Err(err) =
                        window.paint_image(place, place, Corners::default(), pixels, 0, false)
                    {
                        eprintln!("could not draw a picture: {err:#}");
                    }
                },
            )
            .size_full()
        });
        let empty = picture.is_none();
        let problem = self.problem.clone().map(|problem| match empty {
            true => problem,
            false => format!("{problem} This is the picture as it was.").into(),
        });
        div()
            .key_context("ImageView")
            .track_focus(&self.focus_handle)
            .on_key_down(cx.listener(Self::on_key))
            .size_full()
            .flex()
            .flex_col()
            .bg(theme::background())
            .text_color(theme::muted_foreground())
            .child(
                div()
                    .flex_1()
                    .min_h_0()
                    .overflow_hidden()
                    .on_scroll(cx.listener(Self::on_wheel))
                    .on_mouse_down(MouseButton::Left, cx.listener(Self::on_mouse_down))
                    .on_mouse_move(cx.listener(Self::on_mouse_move))
                    .on_mouse_up(
                        MouseButton::Left,
                        cx.listener(|this, _, _, _| this.drag = None),
                    )
                    .children(picture)
                    .when(empty, |d| {
                        let says = problem.clone().unwrap_or_else(|| "Opening\u{2026}".into());
                        d.p_8().child(says)
                    }),
            )
            .when(!empty, |d| {
                d.child(
                    div()
                        .flex_none()
                        .flex()
                        .flex_wrap()
                        .gap_x_4()
                        .px_3()
                        .py_1()
                        .text_size(scaled(12.))
                        .children(self.facts(window))
                        .children(problem),
                )
            })
    }
}

// -------------------------------------------------------------------- where it goes
//
// All in screen pixels. `center` is the point of the picture in the middle of the area.

/// The scale at which the whole picture is in view: never enlarged.
fn fitting(area: Point<f32>, picture: Point<f32>) -> f32 {
    (area.x / picture.x).min(area.y / picture.y).clamp(0., 1.)
}

/// `center` moved so that there is no empty space beside a picture larger than the area;
/// a smaller one is in the middle.
fn clamp_center(
    area: Point<f32>,
    picture: Point<f32>,
    center: Point<f32>,
    scale: f32,
) -> Point<f32> {
    let axis = |area: f32, picture: f32, center: f32| {
        let half = area / (picture * scale) / 2.;
        match half < 0.5 {
            true => center.clamp(half, 1. - half),
            false => 0.5,
        }
    };
    point(
        axis(area.x, picture.x, center.x),
        axis(area.y, picture.y, center.y),
    )
}

/// Where the picture's top left corner goes, from the area's.
fn corner(area: Point<f32>, picture: Point<f32>, center: Point<f32>, scale: f32) -> Point<f32> {
    let center = clamp_center(area, picture, center, scale);
    // On whole pixels, so that a picture at 100% is sharp.
    point(
        (area.x / 2. - center.x * picture.x * scale).round(),
        (area.y / 2. - center.y * picture.y * scale).round(),
    )
}

/// The new center when the scale goes from `old` to `new` and what is at `at` stays.
fn center_after_zoom(
    area: Point<f32>,
    picture: Point<f32>,
    center: Point<f32>,
    old: f32,
    new: f32,
    at: Point<f32>,
) -> Point<f32> {
    if old <= 0. {
        return point(0.5, 0.5);
    }
    let center = clamp_center(area, picture, center, old);
    let axis = |area: f32, picture: f32, center: f32, at: f32| {
        let from_middle = (at - area / 2.) / picture;
        center + from_middle / old - from_middle / new
    };
    let moved = point(
        axis(area.x, picture.x, center.x, at.x),
        axis(area.y, picture.y, center.y, at.y),
    );
    clamp_center(area, picture, moved, new)
}

// -------------------------------------------------------------------- reading

/// Reads and decodes the picture at `path`; `None` if it is still the one `known` is of.
fn read(path: &Path, known: Option<Stamp>) -> Result<Option<(Picture, Stamp)>, String> {
    let unreadable = |err: std::io::Error| match err.kind() {
        std::io::ErrorKind::NotFound => "The file is gone.".to_string(),
        _ => format!("The file can't be read: {err}."),
    };
    // Before opening it: opening a pipe would wait for its other end.
    let found = std::fs::metadata(path).map_err(unreadable)?;
    if !found.is_file() {
        return Err("This is not a file.".into());
    }
    let stamp = (found.len(), found.modified().ok());
    if known == Some(stamp) {
        return Ok(None);
    }
    let too_large = || {
        format!(
            "The picture is too large to show (over {} MB).",
            MAX_FILE / MB
        )
    };
    if found.len() > MAX_FILE {
        return Err(too_large());
    }
    let mut bytes = Vec::with_capacity(found.len() as usize);
    std::fs::File::open(path)
        .and_then(|file| file.take(MAX_FILE + 1).read_to_end(&mut bytes))
        .map_err(unreadable)?;
    if bytes.len() as u64 > MAX_FILE {
        return Err(too_large());
    }
    Ok(Some((decode(&bytes)?, stamp)))
}

fn limits() -> Limits {
    let mut limits = Limits::default();
    limits.max_image_width = Some(MAX_SIDE);
    limits.max_image_height = Some(MAX_SIDE);
    limits.max_alloc = Some(MAX_DECODING);
    limits
}

/// A picture as the graphics card takes it: blue first.
pub(crate) fn drawable(picture: DynamicImage) -> Arc<RenderImage> {
    let mut pixels = picture.into_rgba8();
    for pixel in pixels.as_chunks_mut::<4>().0 {
        pixel.swap(0, 2);
    }
    Arc::new(RenderImage::new(vec![image::Frame::new(pixels)]))
}

/// Decodes a picture. Its content says what it is, whatever its name.
fn decode(bytes: &[u8]) -> Result<Picture, String> {
    if bytes.is_empty() {
        return Err("The file is empty.".into());
    }
    let format = image::guess_format(bytes)
        .ok()
        .filter(ImageFormat::reading_enabled)
        .ok_or("What the file holds is not a picture of a kind that can be shown.")?;
    let damaged = |err: image::ImageError| match err {
        image::ImageError::Limits(_) => "The picture is too large to show.".to_string(),
        err => format!("The picture can't be shown. {err}"),
    };
    let mut reader = ImageReader::with_format(std::io::Cursor::new(bytes), format);
    reader.limits(limits());
    let mut decoder = reader.into_decoder().map_err(damaged)?;
    let (width, height) = decoder.dimensions();
    if width == 0 || height == 0 {
        return Err("The picture is empty.".into());
    }
    // (`from_decoder` doesn't look at the limits for the pixels themselves.)
    let too_many = u64::from(width) * u64::from(height) > MAX_PIXELS;
    if too_many || decoder.total_bytes() > MAX_DECODING {
        return Err(format!(
            "The picture is too large to show ({width} × {height})."
        ));
    }
    // Cameras store how they were held beside the picture.
    let turned = decoder.orientation().ok();
    let mut picture = DynamicImage::from_decoder(decoder).map_err(damaged)?;
    let shown = shown_size(width, height);
    if shown != (width, height) {
        picture = picture.thumbnail_exact(shown.0, shown.1);
    }
    let (mut width, mut height) = (width, height);
    if let Some(turned) = turned {
        let before = (picture.width(), picture.height());
        picture.apply_orientation(turned);
        if (picture.width(), picture.height()) != before {
            (width, height) = (height, width);
        }
    }
    // Each frame is made whole at the full size before it is made smaller.
    let motion = match animation::moves(bytes, format, &limits()) {
        false => Motion::Still,
        true if u64::from(width) * u64::from(height) > MAX_SHOWN => Motion::TooLarge,
        true => Motion::Moves(bytes.into()),
    };
    Ok(Picture {
        pixels: drawable(picture),
        motion,
        reduced: shown.0.max(shown.1) < width.max(height),
        width,
        height,
        format,
        bytes: bytes.len() as u64,
    })
}

/// The size a picture is kept in: its own, unless that is a lot of memory.
fn shown_size(width: u32, height: u32) -> (u32, u32) {
    let pixels = f64::from(width) * f64::from(height);
    let by = (MAX_SHOWN as f64 / pixels)
        .sqrt()
        .min(f64::from(MAX_SHOWN_SIDE) / f64::from(width.max(height)));
    if by >= 1. {
        return (width, height);
    }
    let side = |s: u32| ((f64::from(s) * by) as u32).max(1);
    (side(width), side(height))
}

fn format_name(format: ImageFormat) -> &'static str {
    match format {
        ImageFormat::Png => "PNG",
        ImageFormat::Jpeg => "JPEG",
        ImageFormat::WebP => "WebP",
        ImageFormat::Gif => "GIF",
        ImageFormat::Bmp => "BMP",
        _ => "Picture",
    }
}

fn file_size(bytes: u64) -> String {
    match bytes {
        0..1024 => format!("{bytes} B"),
        1024..MB => format!("{:.1} KB", bytes as f64 / 1024.),
        _ => format!("{:.1} MB", bytes as f64 / MB as f64),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn encoded(width: u32, height: u32, format: ImageFormat) -> Vec<u8> {
        let mut bytes = std::io::Cursor::new(Vec::new());
        let red = image::RgbImage::from_pixel(width, height, image::Rgb([200, 10, 20]));
        red.write_to(&mut bytes, format).unwrap();
        bytes.into_inner()
    }

    #[test]
    fn pictures_are_decoded_whatever_their_name_says() {
        use ImageFormat::*;
        for format in [Png, Jpeg, WebP, Gif, Bmp] {
            let picture = decode(&encoded(30, 20, format)).unwrap();
            assert_eq!((picture.width, picture.height), (30, 20), "{format:?}");
            assert_eq!(picture.format, format);
            assert!(!picture.reduced);
            // Blue first.
            let pixel = &picture.pixels.as_bytes(0).unwrap()[..4];
            assert!(pixel[0] < 40 && pixel[2] > 180, "{format:?}: {pixel:?}");
        }
    }

    #[test]
    fn what_is_no_picture_is_refused() {
        let png = encoded(30, 20, ImageFormat::Png);
        for bytes in [&b""[..], b"hello", &png[..20], &png[..png.len() / 2]] {
            assert!(decode(bytes).is_err());
        }
    }

    #[test]
    fn a_small_file_claiming_a_huge_picture_is_refused_before_decoding() {
        // A bitmap's header holds the size; no pixels follow it.
        let mut bomb = encoded(1, 1, ImageFormat::Bmp);
        bomb[18..22].copy_from_slice(&60_000i32.to_le_bytes());
        bomb[22..26].copy_from_slice(&60_000i32.to_le_bytes());
        let refused = decode(&bomb).err().unwrap();
        assert!(refused.contains("too large"), "{refused}");
    }

    #[test]
    fn very_large_pictures_are_kept_smaller() {
        assert_eq!(shown_size(4096, 4096), (4096, 4096));
        assert_eq!(shown_size(8192, 8192), (4096, 4096));
        assert_eq!(shown_size(60_000, 1), (8192, 1));
        let (width, height) = shown_size(10_000, 9_000);
        assert!(u64::from(width) * u64::from(height) <= MAX_SHOWN);
        let picture = decode(&encoded(9000, 10, ImageFormat::Png)).unwrap();
        assert!(picture.reduced);
        assert_eq!((picture.width, picture.height), (9000, 10));
        assert_eq!(picture.pixels.size(0).width.0, 8192);
    }

    #[test]
    fn only_changed_files_are_read_again() {
        let path = std::env::temp_dir().join(format!("image-view-{}.png", std::process::id()));
        std::fs::write(&path, encoded(3, 3, ImageFormat::Png)).unwrap();
        let (_, stamp) = read(&path, None).unwrap().unwrap();
        assert!(read(&path, Some(stamp)).unwrap().is_none());
        std::fs::write(&path, encoded(300, 3, ImageFormat::Png)).unwrap();
        assert_eq!(read(&path, Some(stamp)).unwrap().unwrap().0.width, 300);
        std::fs::remove_file(&path).unwrap();
        assert!(read(&path, Some(stamp)).is_err());
        assert!(read(&std::env::temp_dir(), None).is_err());
    }

    #[test]
    fn names_decide_what_opens_as_a_picture() {
        for name in ["a.png", "b.JPG", "c.d.webp"] {
            assert!(is_image(Path::new(name)), "{name}");
        }
        for name in ["png", "a.svg", "a.png.txt", ""] {
            assert!(!is_image(Path::new(name)), "{name}");
        }
    }

    #[test]
    fn small_pictures_are_centered_and_large_ones_leave_no_gap() {
        let (area, small, large) = (point(100., 100.), point(20., 10.), point(400., 50.));
        assert_eq!(fitting(area, small), 1.);
        assert_eq!(fitting(area, large), 0.25);
        assert_eq!(corner(area, small, point(0., 1.), 1.), point(40., 45.));
        // Its left edge, then its right edge, is at the area's.
        assert_eq!(corner(area, large, point(0., 0.), 1.), point(0., 25.));
        assert_eq!(corner(area, large, point(1., 0.), 1.), point(-300., 25.));
        // An area with no size yet.
        assert_eq!(fitting(point(0., 0.), large), 0.);
        assert!(
            corner(point(0., 0.), large, point(0.5, 0.5), 0.)
                .x
                .is_finite()
        );
    }

    #[test]
    fn zooming_keeps_the_point_under_the_mouse() {
        let (area, picture) = (point(100., 100.), point(1000., 1000.));
        let at = point(70., 20.);
        let (old, new) = (0.5, 2.);
        let center = point(0.4, 0.6);
        let under = |center: Point<f32>, scale: f32| {
            let corner = corner(area, picture, center, scale);
            (at.x - corner.x) / scale
        };
        let after = center_after_zoom(area, picture, center, old, new, at);
        assert!((under(center, old) - under(after, new)).abs() < 2.);
        assert_eq!(
            center_after_zoom(area, picture, center, 0., new, at),
            point(0.5, 0.5)
        );
    }
}
