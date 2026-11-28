//! Where the player is, as far as it can be told reliably (ADR 0045): the disc file the game last started
//! from. When a chapter starts the game reads its script `Scripts/Cnn.cmb` from the disc, and the title screen
//! reads `title.cmp`. The DVD interface sees both reads (`fepor_runtime::di`), so nothing is read from guest
//! memory and nothing is guessed from addresses.
//!
//! Checked headless on a new game (`C01`, the prologue) and on the first save (`C02`, "Ch. 1: The Battle
//! Begins" on the game's own victory-terms screen); the title screen reads `title.cmp`. Later scripts follow
//! the same numbering (chapter = script number - 1) but were not played through.

use std::sync::atomic::{AtomicU32, Ordering};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Scene {
    /// The title screen or the menus before a chapter.
    Title,
    Prologue,
    /// `Chapter(n)` is chapter `n` of the story (script `C<n+1>`).
    Chapter(u32),
}

/// The scene a disc file stands for, by its path on the disc.
pub fn of_path(path: &str) -> Option<Scene> {
    if path == "title.cmp" {
        return Some(Scene::Title);
    }
    let digits = path.strip_prefix("Scripts/C")?.strip_suffix(".cmb")?;
    if digits.len() != 2 {
        return None;
    }
    match digits.parse::<u32>().ok()? {
        1 => Some(Scene::Prologue),
        // C80 and up are not story chapters (the ending, extras): no label rather than a wrong one
        n @ 2..=31 => Some(Scene::Chapter(n - 1)),
        _ => None,
    }
}

impl Scene {
    pub fn label(self) -> String {
        match self {
            Scene::Title => "In the menus".to_string(),
            Scene::Prologue => "Prologue".to_string(),
            Scene::Chapter(n) => format!("Chapter {n}"),
        }
    }

    fn code(self) -> u32 {
        match self {
            Scene::Title => 1,
            Scene::Prologue => 2,
            Scene::Chapter(n) => 2 + n,
        }
    }

    fn from_code(code: u32) -> Option<Scene> {
        match code {
            0 => None,
            1 => Some(Scene::Title),
            2 => Some(Scene::Prologue),
            n => Some(Scene::Chapter(n - 2)),
        }
    }
}

static CURRENT: AtomicU32 = AtomicU32::new(0);

/// Written by the DVD interface when the game starts a chapter or returns to the title.
pub fn set(scene: Scene) {
    CURRENT.store(scene.code(), Ordering::Relaxed);
}

/// The last scene seen, `None` before the game has read any.
pub fn current() -> Option<Scene> {
    Scene::from_code(CURRENT.load(Ordering::Relaxed))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn scripts_map_to_chapters_and_other_files_to_nothing() {
        assert_eq!(of_path("Scripts/C01.cmb"), Some(Scene::Prologue));
        assert_eq!(of_path("Scripts/C02.cmb"), Some(Scene::Chapter(1)));
        assert_eq!(of_path("Scripts/C31.cmb"), Some(Scene::Chapter(30)));
        assert_eq!(of_path("title.cmp"), Some(Scene::Title));
        for p in ["Scripts/C00.cmb", "Scripts/C80.cmb", "Scripts/ending.cmb", "Scripts/startup.cmb", "Mess/c01.m", "system.cmp"] {
            assert_eq!(of_path(p), None, "{p}");
        }
    }

    #[test]
    fn labels_and_the_shared_value_round_trip() {
        assert_eq!(Scene::Prologue.label(), "Prologue");
        assert_eq!(Scene::Chapter(1).label(), "Chapter 1");
        assert_eq!(Scene::Title.label(), "In the menus");
        for s in [Scene::Title, Scene::Prologue, Scene::Chapter(1), Scene::Chapter(30)] {
            set(s);
            assert_eq!(current(), Some(s));
        }
    }
}
