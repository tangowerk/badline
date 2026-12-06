//! Gamepads (gilrs) as C64 joysticks: d-pad or left stick = directions, A (south) =
//! fire. Pads are numbered in connection order; pad 1 → port 2, pad 2 → port 1
//! (swapped with F9).

use badline_core::c64::input::{JOY_DOWN, JOY_FIRE, JOY_LEFT, JOY_RIGHT, JOY_UP};
use gilrs::{Axis, Button, GamepadId, Gilrs};

/// Stick deflection that counts as a direction.
const STICK_THRESHOLD: f32 = 0.5;

pub struct Pads {
    gilrs: Option<Gilrs>,
    /// Connected pads in connection order.
    order: Vec<GamepadId>,
    /// Buttons pressed since the last [`Pads::take_pressed`] (any pad).
    pressed: Vec<Button>,
    pub error: Option<String>,
}

impl Pads {
    pub fn new() -> Pads {
        match Gilrs::new() {
            Ok(g) => {
                let order = g.gamepads().map(|(id, _)| id).collect();
                Pads {
                    gilrs: Some(g),
                    order,
                    pressed: Vec::new(),
                    error: None,
                }
            }
            Err(e) => Pads {
                gilrs: None,
                order: Vec::new(),
                pressed: Vec::new(),
                error: Some(format!("gamepads unavailable: {e}")),
            },
        }
    }

    /// Process pending events; returns whether anything changed.
    pub fn poll(&mut self) -> bool {
        let Some(g) = &mut self.gilrs else {
            return false;
        };
        let mut changed = false;
        while let Some(ev) = g.next_event() {
            changed = true;
            match ev.event {
                gilrs::EventType::Connected => {
                    if !self.order.contains(&ev.id) {
                        self.order.push(ev.id);
                    }
                }
                gilrs::EventType::Disconnected => self.order.retain(|&id| id != ev.id),
                gilrs::EventType::ButtonPressed(b, _) => self.pressed.push(b),
                _ => {}
            }
        }
        changed
    }

    /// Buttons pressed since the last call (hotkeys, binding capture).
    pub fn take_pressed(&mut self) -> Vec<Button> {
        std::mem::take(&mut self.pressed)
    }

    /// Joystick bits of pad `n` (0 = pad 1).
    pub fn bits(&self, n: usize) -> u8 {
        let (Some(g), Some(&id)) = (&self.gilrs, self.order.get(n)) else {
            return 0;
        };
        let pad = g.gamepad(id);
        let mut b = 0;
        let x = pad.value(Axis::LeftStickX);
        let y = pad.value(Axis::LeftStickY);
        if pad.is_pressed(Button::DPadUp) || y > STICK_THRESHOLD {
            b |= JOY_UP;
        }
        if pad.is_pressed(Button::DPadDown) || y < -STICK_THRESHOLD {
            b |= JOY_DOWN;
        }
        if pad.is_pressed(Button::DPadLeft) || x < -STICK_THRESHOLD {
            b |= JOY_LEFT;
        }
        if pad.is_pressed(Button::DPadRight) || x > STICK_THRESHOLD {
            b |= JOY_RIGHT;
        }
        if pad.is_pressed(Button::South) {
            b |= JOY_FIRE;
        }
        b
    }

    /// Names of the mappable buttons pad `n` holds (`padmap::BUTTONS` names) and
    /// its left stick (x right, y up).
    pub fn held(&self, n: usize) -> (Vec<&'static str>, (f32, f32)) {
        let (Some(g), Some(&id)) = (&self.gilrs, self.order.get(n)) else {
            return (Vec::new(), (0.0, 0.0));
        };
        let pad = g.gamepad(id);
        let held = super::padmap::BUTTONS
            .iter()
            .filter(|(_, b)| pad.is_pressed(*b))
            .map(|(name, _)| *name)
            .collect();
        (
            held,
            (pad.value(Axis::LeftStickX), pad.value(Axis::LeftStickY)),
        )
    }

    /// Names of the connected pads in order.
    pub fn names(&self) -> Vec<String> {
        let Some(g) = &self.gilrs else {
            return Vec::new();
        };
        self.order
            .iter()
            .map(|&id| g.gamepad(id).name().to_string())
            .collect()
    }
}

impl Default for Pads {
    fn default() -> Self {
        Self::new()
    }
}

/// Port index (0 = port 1) pad `n` drives.
pub fn port_of_pad(n: usize, swapped: bool) -> usize {
    let p = if n == 0 { 1 } else { 0 };
    if swapped { 1 - p } else { p }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pad_ports() {
        assert_eq!(port_of_pad(0, false), 1); // pad 1 → port 2
        assert_eq!(port_of_pad(1, false), 0);
        assert_eq!(port_of_pad(0, true), 0);
        assert_eq!(port_of_pad(1, true), 1);
    }
}
