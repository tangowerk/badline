//! Host mouse → C64 POT devices (#20, M16). While the pointer is captured, relative
//! host motion drives the device in the captured port:
//! - 1351: host pixels → mouse steps (× speed), host y down = 1351 y down;
//!   left button = fire, right = Up (the 1351's own mapping).
//! - Paddles: x → paddle A, y → paddle B ([`PADDLE_PER_PIXEL`] counts per pixel ×
//!   speed, clamped 0-255); left/right button = fire A/B. Moving right lowers the
//!   POT value (turning the knob clockwise lowers the resistance – the bat moves
//!   right in paddle games).
//!
//! Other devices (Koala Pad, none) are not driven by the mouse. Pure: fractional
//! motion is carried in [`Motion`], so slow moves still arrive.

use badline_core::c64::input::PotDevice;

/// Paddle counts per host pixel at speed 1 (256 counts over ~512 pixels).
pub const PADDLE_PER_PIXEL: f64 = 0.5;

/// Whether the device in a port is driven by the host mouse.
pub fn drives(dev: &PotDevice) -> bool {
    matches!(dev, PotDevice::Mouse1351 { .. } | PotDevice::Paddles { .. })
}

/// Accumulated host motion not yet applied (fractions carry over).
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Motion {
    acc: [f64; 2],
}

impl Motion {
    pub fn add(&mut self, dx: f64, dy: f64) {
        self.acc[0] += dx;
        self.acc[1] += dy;
    }

    /// Take the whole device units of the accumulated motion for `dev` at `speed`
    /// (units per host pixel scale), keeping the remainder.
    pub fn take(&mut self, dev: &PotDevice, speed: f64) -> (i32, i32) {
        let k = match dev {
            PotDevice::Paddles { .. } => PADDLE_PER_PIXEL * speed,
            _ => speed,
        };
        let mut out = [0i32; 2];
        for (o, a) in out.iter_mut().zip(self.acc.iter_mut()) {
            let units = (*a * k).trunc();
            *o = units as i32;
            *a -= units / k;
        }
        (out[0], out[1])
    }

    pub fn is_zero(&self) -> bool {
        self.acc == [0.0, 0.0]
    }
}

/// `dev` after host motion `(dx, dy)` in device units (from [`Motion::take`]) and
/// the host buttons `[left, right]`.
pub fn apply(dev: PotDevice, (dx, dy): (i32, i32), buttons: [bool; 2]) -> PotDevice {
    match dev {
        PotDevice::Mouse1351 { x, y, .. } => PotDevice::Mouse1351 {
            x: x.wrapping_add(dx as u16),
            // The 1351 counts y up; host y grows downwards.
            y: y.wrapping_sub(dy as u16),
            left: buttons[0],
            right: buttons[1],
        },
        PotDevice::Paddles { pos, .. } => {
            let mv = |p: u8, d: i32| (p as i32 - d).clamp(0, 255) as u8;
            PotDevice::Paddles {
                pos: [mv(pos[0], dx), mv(pos[1], dy)],
                fire: buttons,
            }
        }
        other => other,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn mouse() -> PotDevice {
        PotDevice::by_name("mouse").unwrap()
    }

    #[test]
    fn mouse_moves_by_steps_and_carries_fractions() {
        let mut m = Motion::default();
        let dev = mouse();
        m.add(0.4, -2.6);
        assert_eq!(m.take(&dev, 1.0), (0, -2));
        m.add(0.7, 0.0);
        assert_eq!(m.take(&dev, 1.0), (1, 0));
        let PotDevice::Mouse1351 { x: x0, y: y0, .. } = dev else {
            unreachable!()
        };
        let moved = apply(dev, (3, -2), [true, false]);
        let PotDevice::Mouse1351 { x, y, left, right } = moved else {
            unreachable!()
        };
        assert_eq!((x, y), (x0.wrapping_add(3), y0.wrapping_add(2)));
        assert!(left && !right);
    }

    #[test]
    fn paddles_clamp_and_take_buttons() {
        let dev = PotDevice::Paddles {
            pos: [10, 250],
            fire: [false, false],
        };
        let mut m = Motion::default();
        m.add(10.0, -30.0);
        let units = m.take(&dev, 1.0);
        assert_eq!(units, (5, -15));
        assert!(m.is_zero());
        let PotDevice::Paddles { pos, fire } = apply(dev, (40, -40), [false, true]) else {
            unreachable!()
        };
        assert_eq!(pos, [0, 255]);
        assert_eq!(fire, [false, true]);
    }

    #[test]
    fn koala_and_none_are_not_driven() {
        let k = PotDevice::by_name("koala").unwrap();
        assert!(!drives(&k) && !drives(&PotDevice::None));
        assert_eq!(apply(k, (5, 5), [true, true]), k);
    }
}
