//! The page-to-native commands every WebView editor window shares, so no plugin defines
//! these command names and payload shapes for itself.

mod cursor;
mod resize;

pub use cursor::register_native_cursor_bridge_commands;
pub use resize::register_resize_commands;
