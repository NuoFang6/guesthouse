//! The Windows app's own pages of a machine, and what they share.

pub(crate) use crate::tab_hardware::render_hardware;
pub(crate) use crate::tab_network::render_network;
pub(crate) use crate::tab_sharing::render_sharing;
pub(crate) use crate::tab_storage::render_storage;

use gpui::{AnyElement, Div, IntoElement, ParentElement, Styled, div, px};

/// The space between a page's sections, as Settings has it.
const BETWEEN: f32 = 18.0;

/// A page's sections under each other.
pub(crate) fn page_column() -> Div {
    div().w_full().min_w_0().flex().flex_col().gap(px(BETWEEN))
}

/// `control` at the start of its line and no wider than it is, where a column would stretch it.
pub(crate) fn start(control: Div) -> AnyElement {
    div().w_full().flex().child(control).into_any_element()
}
