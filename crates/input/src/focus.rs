//! Whether the game window has the focus, and whether input is to be ignored while it has not (ADR 0075).
//!
//! One `Focus` is shared by the controls and the overlay; both read it without locking. The window thread
//! writes it through [`crate::Controls::set_window_focused`] and the settings through
//! [`crate::Controls::set_ignore_unfocused`], so that the release and the regain rule run on every change.
//! A run without a window never reports a focus change: the window counts as focused and nothing is ignored.

use std::sync::atomic::{AtomicBool, Ordering};

pub struct Focus {
    focused: AtomicBool,
    ignore: AtomicBool,
}

impl Default for Focus {
    fn default() -> Focus {
        Focus {
            focused: AtomicBool::new(true),
            ignore: AtomicBool::new(true),
        }
    }
}

impl Focus {
    /// Whether the window has the focus (`true` until a window says otherwise).
    pub fn focused(&self) -> bool {
        self.focused.load(Ordering::Acquire)
    }

    /// Whether input is ignored while the window has no focus (`input.ignore_when_unfocused`).
    pub fn ignoring(&self) -> bool {
        self.ignore.load(Ordering::Acquire)
    }

    /// Input from every source is to be dropped right now.
    pub fn blocked(&self) -> bool {
        self.ignoring() && !self.focused()
    }

    pub(crate) fn set_focused(&self, focused: bool) {
        self.focused.store(focused, Ordering::Release);
    }

    pub(crate) fn set_ignoring(&self, ignore: bool) {
        self.ignore.store(ignore, Ordering::Release);
    }
}
