//! The LV2 interface as Nova's LV2 host and its LV2 plugin backend both speak it, declared
//! once so the two can't drift:
//!
//! - [`ffi`]: the C structs and function types of `lv2.h` and the extensions Nova uses;
//! - [`ui`]: the same for user interfaces (`ui.h`);
//! - [`uris`]: the URIs of the LV2 vocabulary (and the RDF terms it builds on);
//! - [`atom`]: atom sequences and objects, read and written in place without allocating;
//! - [`time`]: `time:Position` objects, read leniently and written in one fixed shape;
//! - [`names`]: the plugin URI derived from a plugin's ID, and file names;
//! - [`ports`]: the port indices of a Nova plugin built as LV2, for its Turtle and its
//!   binary alike;
//! - [`turtle`]: Turtle literals and preset descriptions, for the build and the binary.
//!
//! The headers change rarely and Nova needs little of them, so nothing is generated and
//! nothing depends on system LV2 packages.

pub mod atom;
pub mod ffi;
pub mod names;
pub mod ports;
pub mod time;
pub mod turtle;
pub mod ui;
pub mod uris;
