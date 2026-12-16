//! Core domain types shared by every MultiDive AI crate.
//!
//! Coordinates are normalised to `0..=1000` so planners never depend on
//! resolution, DPI scaling or monitor layout.

use serde::{Deserialize, Serialize};
use thiserror::Error;

pub mod parser;

pub use parser::{parse_actions, ActionStreamParser};

pub const NORMALIZED_MAX: u16 = 1000;

/// A point in normalised desktop coordinates (`0..=1000`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct NormalizedPoint {
    pub x: u16,
    pub y: u16,
}

impl NormalizedPoint {
    pub fn new(x: u16, y: u16) -> Result<Self, CoreError> {
        if x > NORMALIZED_MAX || y > NORMALIZED_MAX {
            return Err(CoreError::CoordinateOutOfRange { x, y });
        }
        Ok(Self { x, y })
    }

    /// Convert to absolute pixels for a monitor of `width` x `height`.
    pub fn to_pixels(self, width: u32, height: u32) -> (u32, u32) {
        if width == 0 || height == 0 {
            return (0, 0);
        }
        let px = (u64::from(self.x) * u64::from(width) + 500) / 1000;
        let py = (u64::from(self.y) * u64::from(height) + 500) / 1000;
        (
            px.min(u64::from(width - 1)) as u32,
            py.min(u64::from(height - 1)) as u32,
        )
    }
}

#[derive(Debug, Error, PartialEq, Eq)]
pub enum CoreError {
    #[error("coordinate ({x}, {y}) is outside the normalised 0..=1000 range")]
    CoordinateOutOfRange { x: u16, y: u16 },
    #[error("unknown action kind: {0}")]
    UnknownActionKind(String),
    #[error("action `{kind}` requires field `{field}`")]
    MissingField { kind: String, field: &'static str },
    #[error("no valid actions found in model output")]
    NoActionsFound,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ActionKind {
    Click,
    DoubleClick,
    RightClick,
    Move,
    Type,
    Key,
    Hotkey,
    Scroll,
    Wait,
    Done,
    Ask,
}

impl ActionKind {
    pub fn parse(raw: &str) -> Result<Self, CoreError> {
        let normalized = raw.trim().to_ascii_lowercase().replace(['-', ' '], "_");
        let kind = match normalized.as_str() {
            "click" | "left_click" => Self::Click,
            "double_click" => Self::DoubleClick,
            "right_click" | "context_click" => Self::RightClick,
            "move" | "move_mouse" | "hover" => Self::Move,
            "type" | "type_text" | "write" => Self::Type,
            "key" | "press" | "press_key" => Self::Key,
            "hotkey" | "combo" | "shortcut" => Self::Hotkey,
            "scroll" => Self::Scroll,
            "wait" | "sleep" => Self::Wait,
            "done" | "finish" | "complete" => Self::Done,
            "ask" | "question" | "clarify" => Self::Ask,
            _ => return Err(CoreError::UnknownActionKind(raw.to_string())),
        };
        Ok(kind)
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Click => "click",
            Self::DoubleClick => "double_click",
            Self::RightClick => "right_click",
            Self::Move => "move",
            Self::Type => "type",
            Self::Key => "key",
            Self::Hotkey => "hotkey",
            Self::Scroll => "scroll",
            Self::Wait => "wait",
            Self::Done => "done",
            Self::Ask => "ask",
        }
    }

    /// Whether this kind changes the desktop (and therefore needs safety review).
    pub fn mutates_desktop(self) -> bool {
        matches!(
            self,
            Self::Click
                | Self::DoubleClick
                | Self::RightClick
                | Self::Type
                | Self::Key
                | Self::Hotkey
                | Self::Scroll
        )
    }
}

/// A single executable step produced by a planner.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Action {
    pub kind: ActionKind,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub point: Option<NormalizedPoint>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub text: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub key: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub amount: Option<i32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
}

impl Action {
    pub fn click(point: NormalizedPoint) -> Self {
        Self::with_point(ActionKind::Click, point)
    }

    pub fn with_point(kind: ActionKind, point: NormalizedPoint) -> Self {
        Self {
            kind,
            point: Some(point),
            text: None,
            key: None,
            amount: None,
            reason: None,
        }
    }

    pub fn type_text(text: impl Into<String>) -> Self {
        Self {
            kind: ActionKind::Type,
            point: None,
            text: Some(text.into()),
            key: None,
            amount: None,
            reason: None,
        }
    }

    pub fn done(reason: impl Into<String>) -> Self {
        Self {
            kind: ActionKind::Done,
            point: None,
            text: None,
            key: None,
            amount: None,
            reason: Some(reason.into()),
        }
    }

    /// Parse a flexible JSON object emitted by a model into a validated action.
    pub fn from_value(value: &serde_json::Value) -> Result<Self, CoreError> {
        let obj = value
            .as_object()
            .ok_or_else(|| CoreError::UnknownActionKind("non-object".to_string()))?;

        let raw_kind = ["kind", "action", "type", "tool"]
            .iter()
            .find_map(|key| obj.get(*key).and_then(|v| v.as_str()))
            .ok_or_else(|| CoreError::UnknownActionKind("<missing>".to_string()))?;
        let kind = ActionKind::parse(raw_kind)?;
        let kind_name = kind.as_str().to_string();

        let mut point = None;
        if let Some(p) = obj.get("point").and_then(|v| v.as_object()) {
            if let (Some(x), Some(y)) = (p.get("x").and_then(as_u16), p.get("y").and_then(as_u16)) {
                point = Some(NormalizedPoint::new(x, y)?);
            }
        }
        if point.is_none() {
            if let (Some(x), Some(y)) =
                (obj.get("x").and_then(as_u16), obj.get("y").and_then(as_u16))
            {
                point = Some(NormalizedPoint::new(x, y)?);
            }
        }
        if let Some(p) = point {
            if p.x > NORMALIZED_MAX || p.y > NORMALIZED_MAX {
                return Err(CoreError::CoordinateOutOfRange { x: p.x, y: p.y });
            }
        }
        // NormalizedPoint::new already validates bounds; this guard keeps
        // future deserialisation paths honest.

        let text = ["text", "value", "content", "message"]
            .iter()
            .find_map(|key| obj.get(*key).and_then(|v| v.as_str()))
            .map(str::to_string);
        let key = obj
            .get("key")
            .and_then(|v| v.as_str())
            .map(str::to_string)
            .or_else(|| {
                obj.get("keys").and_then(|v| v.as_array()).map(|arr| {
                    arr.iter()
                        .filter_map(|k| k.as_str())
                        .collect::<Vec<_>>()
                        .join("+")
                })
            });
        let raw_amount = ["amount", "delta", "steps"]
            .iter()
            .find_map(|key| obj.get(*key).and_then(|v| v.as_i64()))
            .map(|v| v.clamp(i64::from(i32::MIN), i64::from(i32::MAX)) as i32);
        let direction = obj.get("direction").and_then(|v| v.as_str());
        let amount = match (direction, raw_amount) {
            (Some(dir), Some(existing)) => {
                let magnitude = existing.unsigned_abs().min(i32::MAX as u32) as i32;
                Some(if dir.eq_ignore_ascii_case("down") {
                    -magnitude
                } else {
                    magnitude
                })
            }
            (Some(dir), None) => Some(if dir.eq_ignore_ascii_case("down") {
                -3
            } else {
                3
            }),
            (None, existing) => existing,
        };
        let reason = ["reason", "explanation"]
            .iter()
            .find_map(|key| obj.get(*key).and_then(|v| v.as_str()))
            .map(str::to_string);

        let needs_point = matches!(
            kind,
            ActionKind::Click | ActionKind::DoubleClick | ActionKind::RightClick | ActionKind::Move
        );
        if needs_point && point.is_none() {
            return Err(CoreError::MissingField {
                kind: kind_name,
                field: "point",
            });
        }

        if matches!(kind, ActionKind::Type) && text.as_deref().is_none_or(str::is_empty) {
            return Err(CoreError::MissingField {
                kind: kind_name,
                field: "text",
            });
        }

        if matches!(kind, ActionKind::Key | ActionKind::Hotkey)
            && key.as_deref().is_none_or(str::is_empty)
        {
            return Err(CoreError::MissingField {
                kind: kind_name,
                field: "key",
            });
        }

        if matches!(kind, ActionKind::Ask) && text.is_none() && reason.is_none() {
            return Err(CoreError::MissingField {
                kind: kind_name,
                field: "text",
            });
        }

        Ok(Self {
            kind,
            point,
            text,
            key,
            amount,
            reason,
        })
    }
}

fn as_u16(value: &serde_json::Value) -> Option<u16> {
    value
        .as_u64()
        .and_then(|n| u16::try_from(n).ok())
        .or_else(|| {
            value
                .as_f64()
                .filter(|n| n.is_finite() && *n >= 0.0)
                .map(|n| n.round() as u16)
        })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn normalized_point_converts_and_clamps() {
        let p = NormalizedPoint::new(500, 500).unwrap();
        assert_eq!(p.to_pixels(1920, 1080), (960, 540));
        let edge = NormalizedPoint::new(1000, 1000).unwrap();
        assert_eq!(edge.to_pixels(1920, 1080), (1919, 1079));
    }

    #[test]
    fn normalized_point_rejects_out_of_range() {
        assert_eq!(
            NormalizedPoint::new(1001, 10),
            Err(CoreError::CoordinateOutOfRange { x: 1001, y: 10 })
        );
    }

    #[test]
    fn scroll_direction_overrides_amount_sign() {
        let down = Action::from_value(
            &serde_json::json!({"action": "scroll", "direction": "down", "amount": 3}),
        )
        .unwrap();
        assert_eq!(down.amount, Some(-3));
        let up = Action::from_value(
            &serde_json::json!({"action": "scroll", "direction": "up", "amount": -4}),
        )
        .unwrap();
        assert_eq!(up.amount, Some(4));
        let negative = Action::from_value(
            &serde_json::json!({"action": "scroll", "direction": "down", "amount": -5}),
        )
        .unwrap();
        assert_eq!(negative.amount, Some(-5));
        let plain =
            Action::from_value(&serde_json::json!({"action": "scroll", "amount": 7})).unwrap();
        assert_eq!(plain.amount, Some(7));
    }

    #[test]
    fn mutating_kinds_are_classified() {
        assert!(ActionKind::Click.mutates_desktop());
        assert!(ActionKind::Hotkey.mutates_desktop());
        assert!(!ActionKind::Done.mutates_desktop());
        assert!(!ActionKind::Wait.mutates_desktop());
    }
}
