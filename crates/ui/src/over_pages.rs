//! Which parts of the window lie above web pages.
//!
//! A page of an extension is a window of its own inside ours, so the system draws it above
//! everything GPUI draws. Menus, popups and tooltips say here where they are, and the page
//! is cut out there.

use std::cell::RefCell;

use gpui::{
    AnyElement, App, Bounds, Element, ElementId, GlobalElementId, InspectorElementId, IntoElement,
    LayoutId, Pixels, Window,
};

thread_local! {
    /// In this frame. A process has one window, so one list is enough.
    static ABOVE: RefCell<Vec<Bounds<Pixels>>> = const { RefCell::new(Vec::new()) };
}

/// A new frame begins.
pub fn begin_frame() {
    ABOVE.with_borrow_mut(Vec::clear);
}

/// What lay above pages in the last frame drawn.
pub fn parts_above_pages() -> Vec<Bounds<Pixels>> {
    ABOVE.with_borrow(Clone::clone)
}

/// `child`, seen and clicked also where a web page is. For everything that floats.
pub fn over_pages(child: impl IntoElement) -> OverPages {
    OverPages(child.into_any_element())
}

pub struct OverPages(AnyElement);

impl Element for OverPages {
    type RequestLayoutState = ();
    type PrepaintState = ();

    fn id(&self) -> Option<ElementId> {
        None
    }

    fn source_location(&self) -> Option<&'static std::panic::Location<'static>> {
        None
    }

    /// The child's own place in the layout: this adds nothing around it.
    fn request_layout(
        &mut self,
        _: Option<&GlobalElementId>,
        _: Option<&InspectorElementId>,
        window: &mut Window,
        cx: &mut App,
    ) -> (LayoutId, ()) {
        (self.0.request_layout(window, cx), ())
    }

    fn prepaint(
        &mut self,
        _: Option<&GlobalElementId>,
        _: Option<&InspectorElementId>,
        bounds: Bounds<Pixels>,
        _: &mut (),
        window: &mut Window,
        cx: &mut App,
    ) {
        self.0.prepaint(window, cx);
        let bounds = bounds.intersect(&window.content_mask().bounds);
        ABOVE.with_borrow_mut(|above| above.push(bounds));
    }

    fn paint(
        &mut self,
        _: Option<&GlobalElementId>,
        _: Option<&InspectorElementId>,
        _: Bounds<Pixels>,
        _: &mut (),
        _: &mut (),
        window: &mut Window,
        cx: &mut App,
    ) {
        self.0.paint(window, cx);
    }
}
