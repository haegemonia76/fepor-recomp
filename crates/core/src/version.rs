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
];

#[derive(Debug, thiserror::Error, PartialEq, Eq)]
pub enum VersionError {
    #[error("unsupported game ID {0:?} (supported: GFEP01, GFEJ01)")]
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn table_rows_are_well_formed_and_unique() {
        for v in VERSIONS {
            assert_eq!(v.game_id.len(), 6, "{}", v.game_id);
            assert_eq!(v.dol_sha1.len(), 40, "{}", v.game_id);
            assert!(v.dol_sha1.bytes().all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b)));
            // the built-in analysis config of every row parses
            let _ = v.analysis_defaults();
        }
        for (i, a) in VERSIONS.iter().enumerate() {
            for b in &VERSIONS[i + 1..] {
                assert_ne!(a.game_id, b.game_id);
                assert_ne!(a.dol_sha1, b.dol_sha1);
            }
        }
    }

    #[test]
    fn lookup_knows_eu_and_jp_only() {
        assert_eq!(lookup("GFEP01").unwrap().game_id, "GFEP01");
        assert_eq!(lookup("GFEJ01").unwrap().game_id, "GFEJ01");
        assert!(lookup("GFEE01").is_none());
        assert!(lookup("").is_none());
    }

    #[test]
    fn check_rejects_unknown_id_and_wrong_hash() {
        assert_eq!(check("GFEE01", b"x").unwrap_err(), VersionError::Unsupported("GFEE01".into()));
        // the EU dol hash is not accepted under the Japanese id (and the other way round)
        match check("GFEJ01", b"not a dol").unwrap_err() {
            VersionError::HashMismatch { game_id, expected, found } => {
                assert_eq!(game_id, "GFEJ01");
                assert_eq!(expected, lookup("GFEJ01").unwrap().dol_sha1);
                assert_eq!(found, sha1_hex(b"not a dol"));
            }
            e => panic!("{e:?}"),
        }
    }

    #[test]
    fn sha1_of_known_input() {
        assert_eq!(sha1_hex(b"abc"), "a9993e364706816aba3e25717850c26c9cd0d89d");
    }

    #[test]
    fn jp_analysis_names_the_two_sdk_functions() {
        let jp = lookup("GFEJ01").unwrap().analysis_defaults();
        let eu = lookup("GFEP01").unwrap().analysis_defaults();
        assert_eq!(jp.hle.len(), eu.hle.len());
        assert!(jp.hle.iter().any(|h| h.name == "OSLoadContext" && h.unwinds));
        // the addresses are per version: the EU ones must not be applied to the Japanese game
        assert!(jp.hle.iter().all(|j| eu.hle.iter().all(|e| e.addr != j.addr)));
    }
}
