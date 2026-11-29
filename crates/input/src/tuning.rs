//! The finer settings of one controller (ticket #85): a dead zone for each stick, where the L/R triggers
//! click, the shape of the stick gate, and the rumble. They are stored with the controller's profile in
//! `input.toml` (`[profiles.<guid>.tuning]`); `[tuning]` holds the shared ones that a new profile starts from
//! and that apply while no pad is plugged in. A file written before they existed loads with the defaults,
//! which are exactly what the code did before: nothing is written to the file until a value is changed.

use serde::{Deserialize, Serialize};

/// Where a trigger counts as clicked on the GameCube pad (after the dead zone, 0..1).
pub const TRIGGER_CLICK: f32 = 0.85;

/// The shape that limits what the stick can reach, as the plastic gate around a GameCube stick does.
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Gate {
    /// Each direction on its own, so a diagonal reaches the corner (what the pad always did here).
    #[default]
    Square,
    /// The stick stays inside the unit circle: a diagonal is as long as a cardinal.
    Circle,
    /// The GameCube's own gate: eight corners, at the cardinals and at the diagonals.
    Octagon,
}

impl Gate {
    pub const ALL: [Gate; 3] = [Gate::Square, Gate::Circle, Gate::Octagon];

    pub fn label(self) -> &'static str {
        match self {
            Gate::Square => "Square",
            Gate::Circle => "Circle",
            Gate::Octagon => "Octagon",
        }
    }

    /// The position of a stick pushed to `(x, y)` (each -1..1) once the gate has limited it.
    pub fn limit(self, x: f32, y: f32) -> (f32, f32) {
        let scale = match self {
            Gate::Square => 1.0,
            Gate::Circle => {
                let m = x.hypot(y);
                if m > 1.0 {
                    1.0 / m
                } else {
                    1.0
                }
            }
            Gate::Octagon => {
                // the regular octagon with a corner at each cardinal and diagonal: its sides are at 22.5
                // degrees, `APOTHEM` from the centre
                const APOTHEM: f32 = 0.923_879_5; // cos 22.5 degrees
                const SIDE: f32 = 0.382_683_43; // sin 22.5 degrees
                let (ax, ay) = (x.abs(), y.abs());
                let reach = (ax * APOTHEM + ay * SIDE).max(ax * SIDE + ay * APOTHEM);
                if reach > APOTHEM {
                    APOTHEM / reach
                } else {
                    1.0
                }
            }
        };
        (x * scale, y * scale)
    }
}

/// The settings of one controller model.
#[derive(Clone, Copy, PartialEq, Debug, Serialize, Deserialize)]
#[serde(default)]
pub struct Tuning {
    /// Dead zone of the left stick (the GameCube stick); the file's global `deadzone` when absent.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub deadzone_left: Option<f32>,
    /// Dead zone of the right stick (the C-stick); the file's global `deadzone` when absent.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub deadzone_right: Option<f32>,
    /// Where L and R click (0..1 of the trigger's travel after its dead zone).
    pub trigger_click: f32,
    pub gate: Gate,
    /// Whether the pad vibrates when the game asks for it.
    pub rumble: bool,
    /// How hard, 0..1 (the GameCube's motor only knows on and off).
    pub rumble_strength: f32,
}

impl Default for Tuning {
    fn default() -> Tuning {
        Tuning {
            deadzone_left: None,
            deadzone_right: None,
            trigger_click: TRIGGER_CLICK,
            gate: Gate::Square,
            rumble: true,
            rumble_strength: 1.0,
        }
    }
}

impl Tuning {
    pub fn is_default(&self) -> bool {
        *self == Tuning::default()
    }

    /// The same settings with every value in the range the controls offer.
    pub fn clamped(mut self) -> Tuning {
        let dz = |v: Option<f32>| v.map(|v| v.clamp(0.0, 0.9));
        self.deadzone_left = dz(self.deadzone_left);
        self.deadzone_right = dz(self.deadzone_right);
        self.trigger_click = self.trigger_click.clamp(0.5, 0.99);
        self.rumble_strength = self.rumble_strength.clamp(0.0, 1.0);
        self
    }

    /// The rumble strength as a percentage, 0 when the rumble is off.
    pub fn rumble_percent(&self) -> u8 {
        if self.rumble {
            (self.rumble_strength.clamp(0.0, 1.0) * 100.0).round() as u8
        } else {
            0
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_square_gate_leaves_the_stick_alone() {
        for (x, y) in [(1.0, 1.0), (-1.0, 0.3), (0.0, 0.0), (0.5, -1.0)] {
            assert_eq!(Gate::Square.limit(x, y), (x, y));
        }
    }

    #[test]
    fn the_circle_pulls_a_diagonal_back_to_the_unit_length() {
        let (x, y) = Gate::Circle.limit(1.0, 1.0);
        assert!(
            (x - 0.7071).abs() < 1e-3 && (y - 0.7071).abs() < 1e-3,
            "{x} {y}"
        );
        // cardinals and anything already inside stay
        assert_eq!(Gate::Circle.limit(1.0, 0.0), (1.0, 0.0));
        assert_eq!(Gate::Circle.limit(0.5, 0.5), (0.5, 0.5));
        let (x, y) = Gate::Circle.limit(-1.0, 1.0);
        assert!(x < 0.0 && y > 0.0 && (x.hypot(y) - 1.0).abs() < 1e-5);
    }

    #[test]
    fn the_octagon_reaches_the_cardinals_and_the_diagonal_corners_and_cuts_between() {
        // cardinals: the full travel
        for (x, y) in [(1.0, 0.0), (0.0, -1.0), (-1.0, 0.0), (0.0, 1.0)] {
            let (gx, gy) = Gate::Octagon.limit(x, y);
            assert!((gx - x).abs() < 1e-4 && (gy - y).abs() < 1e-4, "{gx} {gy}");
        }
        // the square's corner lands on the diagonal corner of the octagon, (0.707, 0.707)
        let (x, y) = Gate::Octagon.limit(1.0, 1.0);
        assert!(
            (x - 0.7071).abs() < 1e-3 && (y - 0.7071).abs() < 1e-3,
            "{x} {y}"
        );
        // midway between a cardinal and a diagonal (22.5 degrees) the gate is its side, 0.924 from the centre:
        // closer than the circle's 1.0, the octagon cuts that corner of the square
        let (x, y) = (0.9239_f32 * 1.2, 0.3827_f32 * 1.2);
        let (gx, gy) = Gate::Octagon.limit(x, y);
        assert!((gx.hypot(gy) - 0.9239).abs() < 1e-3, "{gx} {gy}");
        // inside is untouched
        assert_eq!(Gate::Octagon.limit(0.5, 0.2), (0.5, 0.2));
    }

    #[test]
    fn the_defaults_are_what_the_code_did_before() {
        let t = Tuning::default();
        assert!(t.is_default());
        assert_eq!((t.deadzone_left, t.deadzone_right), (None, None));
        assert_eq!(t.trigger_click, 0.85);
        assert_eq!(t.gate, Gate::Square);
        assert_eq!(t.rumble_percent(), 100);
        // and an empty table is the default
        assert_eq!(toml::from_str::<Tuning>("").unwrap(), t);
    }

    #[test]
    fn values_stay_in_the_range_of_the_controls_and_off_is_zero() {
        let t = Tuning {
            deadzone_left: Some(2.0),
            deadzone_right: Some(-1.0),
            trigger_click: 0.1,
            rumble_strength: 3.0,
            ..Tuning::default()
        }
        .clamped();
        assert_eq!((t.deadzone_left, t.deadzone_right), (Some(0.9), Some(0.0)));
        assert_eq!((t.trigger_click, t.rumble_strength), (0.5, 1.0));
        let off = Tuning { rumble: false, ..t };
        assert_eq!(off.rumble_percent(), 0);
        let half = Tuning {
            rumble_strength: 0.5,
            ..Tuning::default()
        };
        assert_eq!(half.rumble_percent(), 50);
    }
}
