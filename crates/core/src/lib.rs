//! Core library shared by the CLI and GUI: configuration, disc reading, extraction.

pub mod analysis;
pub mod anonymise;
pub mod applog;
pub mod bugreport;
pub mod capture;
pub mod widecam;
pub mod character;
pub mod cheats;
pub mod config;
pub mod disc;
pub mod dol;
pub mod extract;
pub mod image;
pub mod memcard;
pub mod memwatch;
pub mod mods;
pub mod native;
pub mod paths;
pub mod playtime;
pub mod scene;
pub mod settings;
pub mod snap;
pub mod speed;
pub mod states;
pub mod stall;
pub mod stats;
pub mod text;
pub mod version;

pub use config::Config;
pub use disc::{open_disc, Disc, DiscError, FileEntry};
