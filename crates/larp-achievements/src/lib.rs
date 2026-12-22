//! The title's achievements, kept on this PC.
//!
//! The title unlocks an achievement by asking Xbox Live to update it (an `update` request to
//! `achievements.xboxlive.com`); each time a save is loaded it sends the earned ones again, and how
//! far the ones it counts are. Offline that request went nowhere. [`request`] reads what it says, [`Progress`]
//! keeps it in a file beside the saves, and [`list`] names it.
//!
//! The file is `achievements.json` in the title's data folder, in the form Steam emulators use
//! (`{"1": {"earned": true, "earned_time": 1766361600}}`), with the definitions beside it, so
//! that programs that read those (Cinder Deck, Achievement Watcher) can show it too. The idea,
//! and the form of the files, are Cinder Deck's (Doug-metria/cinder-deck, Apache-2.0).

pub mod art;
pub mod list;
pub mod progress;
pub mod request;
pub mod sessions;

pub use list::{Achievement, Grade, LIST, Text, by_id};
pub use progress::{DEFINITIONS, Entry, FILE, Progress};
pub use request::{Update, is_achievements, updates};
pub use sessions::Sessions;
