//! CloneCraft capture layer: turn an authorized source system into clone
//! inputs. Two ways in:
//!
//! - HAR ingestion (`har`): the exact exchange stream the craft-anything
//!   browser recording tools produce; also what browser devtools export.
//! - Site mirroring (`mirror`): a budgeted, robots-respecting crawler for
//!   same-origin pages and assets, gated behind an explicit authorization
//!   flag naming the host being cloned.

pub mod har;
pub mod mirror;
pub mod robots;
pub mod urlx;

pub use har::{ingest_har, ingest_hars, parse_har_str};
pub use mirror::{mirror_site, looks_like_html, scan_links, MirrorOptions, MirrorReport};
pub use robots::RobotsRules;
pub use urlx::Url;
