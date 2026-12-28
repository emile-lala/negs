//! Cameras that aren't drives. Many, like Ricoh's GR, only speak PTP over
//! USB: no folder appears, and their photographs have to be asked for.
//! macOS does that through ImageCaptureCore (`camera/mac.rs`). Nothing here
//! writes to a camera or deletes from it.
//!
//! On Windows and Linux no camera is listed yet. Linux desktops mount one as
//! a folder themselves, which **Choose Folders…** opens.

#[cfg(target_os = "macos")]
#[path = "camera/mac.rs"]
mod backend;
#[cfg(not(target_os = "macos"))]
#[path = "camera/none.rs"]
mod backend;

/// Whether this system's cameras are listed at all.
pub const LISTED: bool = cfg!(target_os = "macos");

pub use backend::{Catalog, connected, open, start};

/// A camera that is plugged in and on.
#[derive(Clone, Debug, PartialEq)]
pub struct Connected {
    pub id: usize,
    pub name: String,
}
