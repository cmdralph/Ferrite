//! CSSOM View and Geometry Interfaces: element boxes and sizes
//! ([`element`]), scrolling and the scroll and resize events
//! ([`scroll`]), and `DOMRect` and friends ([`rect`]).
//!
//! The engine reaches this area through the functions re-exported here:
//! [`take_root_scroll_request`] (a script scrolled the root),
//! [`note_root_scrolled`], [`note_element_scrolled`] and [`note_resized`]
//! (something scrolled or resized), [`steps_pending`] and [`run_steps`]
//! (the events due at the next rendering update).

mod element;
mod rect;
mod scroll;

use std::cell::RefCell;
use std::rc::Rc;

use ferrite_script::{Realm, Throw};

pub(crate) use scroll::{
    note_element_scrolled, note_resized, note_root_scrolled, run_steps, scroll_element_into_view,
    scroll_to_top, steps_pending, take_root_scroll_request,
};

/// This area's per-realm state ([`super::State`]).
#[derive(Default)]
pub(crate) struct GeometryState {
    /// The geometry of the last layout a script measured.
    index: RefCell<Option<Rc<element::Index>>>,
    scroll: scroll::ScrollState,
}

/// Define `DOMRectReadOnly`, `DOMRect` and `DOMRectList`, and the CSSOM
/// View members of `Element`, `HTMLElement`, `Document` and the Window.
pub(crate) fn install(realm: &mut dyn Realm) -> Result<(), Throw> {
    rect::install(realm)?;
    element::install(realm)?;
    scroll::install(realm)
}
