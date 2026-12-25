//! The pictures of extensions, read or fetched when they are on the screen.
//!
//! Only what is asked for is loaded, a few at a time, in the background. Those of the
//! registry are fetched only for results of a search the user made.

use std::collections::{HashMap, VecDeque};
use std::sync::Arc;

use extensions::{Picture, open_vsx};
use gpui::{AppContext as _, Context, RenderImage};
use image::DynamicImage;
use url::Url;

/// Most kept; each takes up to 64 KB.
const MAX_KEPT: usize = 256;
/// Most loaded at the same time.
const AT_ONCE: usize = 4;

/// Whose picture it is.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub(crate) enum PictureOf {
    /// An installed extension, by its id.
    Installed(String),
    /// One the registry offers.
    Found(Url),
}

enum State {
    Wanted,
    Loading,
    /// There is none, or it can't be shown.
    Missing,
    Ready(Arc<RenderImage>),
}

#[derive(Default)]
pub(crate) struct Pictures {
    known: HashMap<PictureOf, State>,
    /// What is in `known`, the oldest first.
    order: VecDeque<PictureOf>,
    loading: usize,
}

impl Pictures {
    /// The picture, if there is one and it is here. Asks for it the first time.
    pub fn get(&mut self, of: &PictureOf, cx: &mut Context<Self>) -> Option<Arc<RenderImage>> {
        match self.known.get(of) {
            Some(State::Ready(picture)) => return Some(picture.clone()),
            Some(_) => return None,
            None => {}
        }
        if self.order.len() >= MAX_KEPT
            && let Some(oldest) = self.order.pop_front()
        {
            self.drop_state(&oldest, cx);
        }
        self.known.insert(of.clone(), State::Wanted);
        self.order.push_back(of.clone());
        self.load_next(cx);
        None
    }

    /// Reads the pictures of installed extensions again: one was installed or removed.
    pub fn forget_installed(&mut self, cx: &mut Context<Self>) {
        self.forget(|of| matches!(of, PictureOf::Installed(_)), cx);
    }

    /// Forgets what no result needs any more, and what was not fetched yet.
    pub fn forget_found(&mut self, cx: &mut Context<Self>) {
        self.forget(|of| matches!(of, PictureOf::Found(_)), cx);
    }

    fn forget(&mut self, which: impl Fn(&PictureOf) -> bool, cx: &mut Context<Self>) {
        let (gone, kept) = self.order.drain(..).partition(which);
        self.order = kept;
        let gone: VecDeque<PictureOf> = gone;
        for of in &gone {
            self.drop_state(of, cx);
        }
        cx.notify();
    }

    fn drop_state(&mut self, of: &PictureOf, cx: &mut Context<Self>) {
        if let Some(State::Ready(picture)) = self.known.remove(of) {
            // The graphics memory too.
            cx.drop_image(picture, None);
        }
    }

    fn load_next(&mut self, cx: &mut Context<Self>) {
        while self.loading < AT_ONCE {
            // The newest first: that is what is on the screen now.
            let wanted = |of: &&PictureOf| matches!(self.known.get(of), Some(State::Wanted));
            let Some(of) = self.order.iter().rev().find(wanted).cloned() else {
                return;
            };
            self.known.insert(of.clone(), State::Loading);
            self.loading += 1;
            let load = {
                let of = of.clone();
                cx.background_spawn(async move { load(&of) })
            };
            cx.spawn(async move |this, cx| {
                let picture = load.await;
                this.update(cx, |this, cx| {
                    this.loading -= 1;
                    // Not if it was forgotten meanwhile.
                    if let Some(state @ State::Loading) = this.known.get_mut(&of) {
                        *state = picture.map_or(State::Missing, State::Ready);
                        cx.notify();
                    }
                    this.load_next(cx);
                })
                .ok();
            })
            .detach();
        }
    }
}

/// One that can't be read or fetched is like none: a drawn one stands in for it.
fn load(of: &PictureOf) -> Option<Arc<RenderImage>> {
    let picture: Picture = match of {
        PictureOf::Installed(id) => extensions::load_picture(&extensions::folder()?, id).ok()??,
        PictureOf::Found(url) => open_vsx::picture(url).ok()?,
    };
    let pixels = DynamicImage::ImageRgba8(picture.into_pixels());
    Some(crate::image_view::drawable(pixels))
}
