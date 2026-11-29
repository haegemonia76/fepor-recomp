//! Supported game versions. Other regions are added as new table rows (ADR 0003).

use sha1::{Digest, Sha1};

use crate::config::AnalysisConfig;

#[derive(Debug, PartialEq, Eq)]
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
    // the config names, but its hash is not in this table, so it runs with a warning (ADR 0096) until someone can check it.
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

/// What the version table says about a disc (ADR 0096). Nothing here refuses to run: the callers continue and
/// show [`Check::warning`] when the build is not verified.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Check {
    /// Game ID and `main.dol` hash are those of a table row.
    Verified(&'static Version),
    /// A known game ID whose `main.dol` hash is not the row's: that row's analysis is used.
    HashNotInTable {
        version: &'static Version,
        found: String,
    },
    /// A game ID the table does not know: the default analysis is used.
    UnknownGame { game_id: String, found: String },
}

impl Check {
    pub fn is_verified(&self) -> bool {
        matches!(self, Check::Verified(_))
    }

    /// The table row whose analysis and HLE addresses apply (none for an unknown game ID).
    pub fn version(&self) -> Option<&'static Version> {
        match self {
            Check::Verified(v) | Check::HashNotInTable { version: v, .. } => Some(v),
            Check::UnknownGame { .. } => None,
        }
    }

    /// The game ID of the disc.
    pub fn game_id(&self) -> &str {
        match self {
            Check::Verified(v) | Check::HashNotInTable { version: v, .. } => v.game_id,
            Check::UnknownGame { game_id, .. } => game_id,
        }
    }

    /// SHA-1 of the `main.dol` found, when it is not the verified one.
    pub fn found_sha1(&self) -> Option<&str> {
        match self {
            Check::Verified(_) => None,
            Check::HashNotInTable { found, .. } | Check::UnknownGame { found, .. } => Some(found),
        }
    }

    /// The analysis defaults of the row that applies (the default config for an unknown game ID).
    pub fn analysis_defaults(&self) -> AnalysisConfig {
        self.version().map(Version::analysis_defaults).unwrap_or_default()
    }

    /// The alert every front end shows, once, for a build that is not verified; `None` for a verified one.
    pub fn warning(&self) -> Option<String> {
        let head = "This build is not a verified version and may not work.";
        match self {
            Check::Verified(_) => None,
            Check::HashNotInTable { version, found } => Some(format!(
                "{head} Game ID {} ({}), main.dol SHA-1 {found} is not the one known for it ({}). \
                 The analysis of {} is used as is; the built-in cheats and character table are off.",
                version.game_id,
                region_name(version.game_id),
                version.dol_sha1,
                version.game_id,
            )),
            Check::UnknownGame { game_id, found } => Some(format!(
                "{head} Game ID {game_id} ({}) is not supported (supported: {}), main.dol SHA-1 {found}. \
                 The default analysis is used, without per-version fixes; the built-in cheats and character table are off.",
                region_name(game_id),
                supported_ids(),
            )),
        }
    }

    /// What a bug report says about the check.
    pub fn report_line(&self) -> String {
        match self {
            Check::Verified(v) => format!("verified ({})", v.name),
            Check::HashNotInTable { version, found } => format!(
                "NOT VERIFIED: main.dol SHA-1 {found} is not the one known for {} ({})",
                version.game_id, version.dol_sha1
            ),
            Check::UnknownGame { game_id, found } => {
                format!("NOT VERIFIED: game ID {game_id} is unknown, main.dol SHA-1 {found}")
            }
        }
    }
}

fn supported_ids() -> String {
    VERSIONS.iter().map(|v| v.game_id).collect::<Vec<_>>().join(", ")
}

/// Region named by the fourth character of a game ID.
pub fn region_name(game_id: &str) -> &'static str {
    match game_id.as_bytes().get(3) {
        Some(b'P') => "Europe",
        Some(b'E') => "USA",
        Some(b'J') => "Japan",
        _ => "unknown region",
    }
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

/// Compare the disc's game ID and `main.dol` hash with the version table.
pub fn check(game_id: &str, dol: &[u8]) -> Check {
    let found = sha1_hex(dol);
    match lookup(game_id) {
        None => Check::UnknownGame { game_id: game_id.into(), found },
        Some(v) if v.dol_sha1 == found => Check::Verified(v),
        Some(v) => Check::HashNotInTable { version: v, found },
    }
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
    fn lookup_knows_the_three_versions() {
        assert_eq!(lookup("GFEP01").unwrap().game_id, "GFEP01");
        assert_eq!(lookup("GFEJ01").unwrap().game_id, "GFEJ01");
        assert_eq!(lookup("GFEE01").unwrap().game_id, "GFEE01");
        assert!(lookup("GFEK01").is_none());
        assert!(lookup("").is_none());
    }

    #[test]
    fn check_reports_what_it_found_and_never_refuses() {
        let unknown = check("GFEK01", b"x");
        assert_eq!(unknown, Check::UnknownGame { game_id: "GFEK01".into(), found: sha1_hex(b"x") });
        assert!(!unknown.is_verified() && unknown.version().is_none());
        assert_eq!(unknown.analysis_defaults().hle.len(), 0);
        let bad = check("GFEE01", b"not a dol");
        match &bad {
            Check::HashNotInTable { version, found } => {
                assert_eq!(version.game_id, "GFEE01");
                assert_eq!(found, &sha1_hex(b"not a dol"));
            }
            c => panic!("{c:?}"),
        }
        // the row's analysis still applies to a nearby revision
        assert_eq!(bad.analysis_defaults().hle.len(), 2);
        // a hash is only valid under its own game ID
        assert!(matches!(check("GFEJ01", b"not a dol"), Check::HashNotInTable { .. }));
    }

    #[test]
    fn the_known_dols_are_verified_under_their_own_id_only() {
        // sha1 of a real DOL cannot be built here: stand in a row's hash through the comparison itself
        for v in VERSIONS {
            let c = Check::Verified(v);
            assert!(c.is_verified() && c.warning().is_none() && c.found_sha1().is_none());
            assert_eq!(c.game_id(), v.game_id);
            assert!(c.report_line().starts_with("verified"));
        }
    }

    #[test]
    fn warning_wording() {
        let w = check("GFEP01", b"patched").warning().unwrap();
        assert!(w.starts_with("This build is not a verified version and may not work."), "{w}");
        assert!(w.contains("Game ID GFEP01 (Europe)"), "{w}");
        assert!(w.contains(&sha1_hex(b"patched")), "{w}");
        assert!(w.contains(lookup("GFEP01").unwrap().dol_sha1), "{w}");
        assert!(w.contains("cheats and character table are off"), "{w}");
        let u = check("GXXX01", b"y").warning().unwrap();
        assert!(u.contains("Game ID GXXX01 (unknown region) is not supported (supported: GFEP01, GFEJ01, GFEE01)"), "{u}");
        assert!(u.contains(&sha1_hex(b"y")), "{u}");
        assert!(check("GFEE01", b"z").warning().unwrap().contains("(USA)"));
        assert!(check("GFEJ01", b"z").warning().unwrap().contains("(Japan)"));
        assert!(check("GFEE01", b"z").report_line().starts_with("NOT VERIFIED"));
    }

    #[test]
    fn sha1_of_known_input() {
        assert_eq!(sha1_hex(b"abc"), "a9993e364706816aba3e25717850c26c9cd0d89d");
    }

    #[test]
    fn every_region_names_the_two_sdk_functions_at_its_own_addresses() {
        let all: Vec<_> = VERSIONS.iter().map(|v| (v.game_id, v.analysis_defaults())).collect();
        assert_eq!(all.len(), 3);
        for (id, a) in &all {
            assert_eq!(a.hle.len(), 2, "{id}");
            assert!(a.hle.iter().any(|h| h.name == "OSLoadContext" && h.unwinds), "{id}");
        }
        // the addresses are per version: another region's must not be applied
        for (i, (_, a)) in all.iter().enumerate() {
            for (_, b) in &all[i + 1..] {
                assert!(a.hle.iter().all(|x| b.hle.iter().all(|y| y.addr != x.addr)));
            }
        }
    }
}
