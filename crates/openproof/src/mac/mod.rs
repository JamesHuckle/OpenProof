//! macOS desktop integration.

pub mod app;
pub use app::screen_of;
mod ax;
mod keys;
mod overlay;
mod track;
mod underline;
pub use overlay::{every_frame, main_display_height};
