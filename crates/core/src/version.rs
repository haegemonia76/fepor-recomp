//! Supported game versions. Other regions are added as new table rows (ADR 0003).

use sha1::{Digest, Sha1};

use crate::config::AnalysisConfig;

#[derive(Debug)]
pub struct Version {
    pub game_id: &'static str,
    pub name: &'static str,
    /// SHA-1 of `main.dol`, lowercase hex.
    pub dol_sha1: &'static str,
    /// Built-in analysis corrections (TOML, same keys as the config's `[analysis]` table).
    pub analysis: &'static str,
}

pub const VERSIONS: &[Version] = &[
    Version {
        game_id: "GFEP01",
        name: "Fire Emblem: Path of Radiance (EU)",
        dol_sha1: "1cf18d42d52c745d533715895c3a6649802324e9",
        analysis: include_str!("../data/GFEP01.toml"),
    },
    // Only the fan-translated Japanese disc ("Souen no Kiseki", T-En by Shadowofchaos v0.1) has been seen: its
    // main.dol is the one hashed here. The original Japanese main.dol is not known to differ in the SDK code
    // the config names, but its hash is not in this table, so it is refused until someone can check it.
    Version {
        game_id: "GFEJ01",
        name: "Fire Emblem: Souen no Kiseki (JP, T-En v0.1 fan translation)",
        dol_sha1: "9ef55736e1c0968f00aeeafbee5a34ffdb7bba88",
        analysis: include_str!("../data/GFEJ01.toml"),
    },
    // The American disc (ADR 0072), main.dol 2 776 512 bytes.
    Version {
        game_id: "GFEE01",
        name: "Fire Emblem: Path of Radiance (US)",
        dol_sha1: "9d00d7d407750b82cb1cfccc56f8aa8a89cc8851",
        analysis: include_str!("../data/GFEE01.toml"),
    },
];

#[derive(Debug, thiserror::Error, PartialEq, Eq)]
pub enum VersionError {
    #[error("unsupported game ID {0:?} (supported: GFEP01, GFEJ01, GFEE01)")]
    Unsupported(String),
    #[error("main.dol hash mismatch for {game_id}: expected {expected}, found {found}")]
    HashMismatch {
        game_id: String,
        expected: &'static str,
        found: String,
    },
}

impl Version {
    pub fn analysis_defaults(&self) -> AnalysisConfig {
        toml::from_str(self.analysis).expect("built-in analysis config is valid")
    }
}

pub fn lookup(game_id: &str) -> Option<&'static Version> {
    VERSIONS.iter().find(|v| v.game_id == game_id)
}

pub fn sha1_hex(data: &[u8]) -> String {
    Sha1::digest(data)
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect()
}

/// Check the disc's game ID and `main.dol` hash against the version table.
pub fn check(game_id: &str, dol: &[u8]) -> Result<&'static Version, VersionError> {
    let v = lookup(game_id).ok_or_else(|| VersionError::Unsupported(game_id.into()))?;
    let found = sha1_hex(dol);
    if found != v.dol_sha1 {
        return Err(VersionError::HashMismatch {
            game_id: game_id.into(),
            expected: v.dol_sha1,
            found,
        });
    }
    Ok(v)
}
