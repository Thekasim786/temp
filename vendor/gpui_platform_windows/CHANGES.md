# Changes made by Knurl

This is `gpui_platform_windows` 0.3.0 from crates.io (Apache-2.0, see `LICENSE-APACHE`),
with one change. Every changed place is marked `knurl:`.

**The vsync thread sleeps while no window needs a frame.** It used to invalidate every
window on every refresh of the screen, so a window that had nothing to draw was asked 120
times a second. GPUI 0.3.0 already lets a platform draw on demand
(`PlatformWindow::frame_waker` and `schedule_frame`); this backend did not offer it.

- `src/demand.rs` (new): the counter the thread waits on, with tests.
- `src/platform.rs`: the thread waits there before each frame.
- `src/window.rs`: `frame_waker` and `schedule_frame`.
- `src/events.rs`: messages that show, size or move a window to another screen ask for
  frames, and so do postponed draws and a lost graphics device.
- `src/direct_manipulation.rs`: touchpad gestures and their inertia ask for frames.
- Left out: `Cargo.lock`, `Cargo.toml.orig` and cargo's own marker files.

Test it with `cargo test -p gpui_platform_windows demand`. To move to a new version of
GPUI: if its Windows backend draws on demand, delete this folder and the
`[patch.crates-io]` entry; else copy the new source and make these changes again.
The reasons are in ADR-039.
