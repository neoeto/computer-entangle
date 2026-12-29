//! Cross-platform input injection, keymap translation, DPI coordinate mapping, and clipboard sync.

pub mod clipboard;
pub mod cursor;
pub mod gestures;
pub mod injector;
pub mod keymap;
pub mod lock_screen;
pub mod privacy;

pub use clipboard::*;
pub use cursor::*;
pub use gestures::*;
pub use injector::*;
pub use keymap::*;
pub use lock_screen::*;
pub use privacy::*;

#[derive(Debug, thiserror::Error)]
pub enum InputError {
    #[error("input injection error: {0}")]
    Inject(String),
    #[error("clipboard error: {0}")]
    Clipboard(String),
    #[error("image codec error: {0}")]
    Image(String),
}
