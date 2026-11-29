//! State shared by all subcommands: resolved options, the opened disc, the verified DOL.

use std::path::PathBuf;

use fepor_core::config::AnalysisConfig;
use fepor_core::dol::Dol;
use fepor_core::{open_disc, version, Config, Disc};

use crate::Cli;

/// Failure categories. The exit code is stable so launchers can map it to a message
/// (`exit_codes` in recomplauncher.json).
#[derive(Debug)]
pub enum Fail {
    Usage(String),
    /// The disc image is missing, unreadable or not a GameCube disc.
    Disc(String),
    /// cmake, ninja or clang++ is missing.
    Toolchain(String),
    Build(String),
    /// The game ran and exited with this code (`fepor-recomp run`).
    Game(i32, String),
    Other(String),
}

impl Fail {
    pub fn code(&self) -> u8 {
        match self {
            Fail::Other(_) => 1,
            Fail::Usage(_) => 2,
            Fail::Disc(_) => 10,
            Fail::Toolchain(_) => 20,
            Fail::Build(_) => 30,
            Fail::Game(c, _) => (*c).clamp(1, 255) as u8,
        }
    }
    pub fn message(&self) -> &str {
        match self {
            Fail::Usage(m)
            | Fail::Disc(m)
            | Fail::Toolchain(m)
            | Fail::Build(m)
            | Fail::Game(_, m)
            | Fail::Other(m) => m,
        }
    }
}

pub struct Options {
    disc: Option<PathBuf>,
    output: Option<PathBuf>,
    pub cfg: Config,
}

impl Options {
    pub fn new(cli: &Cli, cfg: Config) -> Options {
        Options {
            disc: cli.disc.clone().or(cfg.disc.clone()),
            output: cli.output.clone().or(cfg.output.clone()),
            cfg,
        }
    }

    pub fn disc(&self) -> Result<&PathBuf, Fail> {
        self.disc.as_ref().ok_or_else(|| {
            Fail::Usage("no disc given (use --disc/--game or `disc` in the config)".into())
        })
    }

    pub fn output(&self) -> Result<&PathBuf, Fail> {
        self.output.as_ref().ok_or_else(|| Fail::Usage("no output directory given (use --output/--data, RECOMPLAUNCHER_DATA or `output` in the config)".into()))
    }
}

pub struct Session {
    pub disc: Box<dyn Disc>,
    pub dol: Dol,
    pub analysis_cfg: AnalysisConfig,
}

/// The line printed on stderr for the version check: `verified: ...`, or the `warning:` of ADR 0096.
fn check_line(check: &version::Check) -> String {
    match (check, check.warning()) {
        (version::Check::Verified(v), _) => format!("verified: {} ({})", v.name, v.game_id),
        (_, Some(w)) => format!("warning: {w}"),
        (_, None) => unreachable!("an unverified check has a warning"),
    }
}

impl Session {
    /// Open the disc, check the game ID and `main.dol` hash against the version table (a build outside it only
    /// gets a warning, ADR 0096) and parse the DOL.
    pub fn open(opts: &Options) -> Result<Session, Fail> {
        let mut disc = open_disc(opts.disc()?).map_err(|e| Fail::Disc(e.to_string()))?;
        let bytes = disc.dol().map_err(|e| Fail::Disc(e.to_string()))?;
        let check = version::check(disc.game_id(), &bytes);
        eprintln!("{}", check_line(&check));
        let dol = Dol::parse(bytes).map_err(|e| Fail::Disc(e.to_string()))?;
        let defaults = check.analysis_defaults();
        Ok(Session {
            disc,
            dol,
            analysis_cfg: opts.cfg.analysis.clone().with_defaults(defaults),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn verified_builds_keep_their_line_and_others_get_a_warning() {
        let v = version::lookup("GFEP01").unwrap();
        assert_eq!(
            check_line(&version::Check::Verified(v)),
            "verified: Fire Emblem: Path of Radiance (EU) (GFEP01)"
        );
        let w = check_line(&version::check("GFEP01", b"changed"));
        assert!(w.starts_with("warning: This build is not a verified version and may not work."), "{w}");
        assert!(w.contains("GFEP01 (Europe)"), "{w}");
        let u = check_line(&version::check("GABC01", b"x"));
        assert!(u.starts_with("warning: ") && u.contains("not supported"), "{u}");
    }
}
