use std::sync::{Arc, Mutex};

/// Single 8-bit RGB LED color.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Rgb {
    pub r: u8,
    pub g: u8,
    pub b: u8,
}

impl Rgb {
    pub const BLACK: Self = Self { r: 0, g: 0, b: 0 };

    pub const fn new(r: u8, g: u8, b: u8) -> Self {
        Self { r, g, b }
    }
}

/// Convert HSV (`h` in degrees, `s` and `v` in `0.0..=1.0`) to `Rgb`.
pub fn hsv_to_rgb(h: f64, s: f64, v: f64) -> Rgb {
    let h = h.rem_euclid(360.0);
    let s = s.clamp(0.0, 1.0);
    let v = v.clamp(0.0, 1.0);
    let c = v * s;
    let x = c * (1.0 - ((h / 60.0) % 2.0 - 1.0).abs());
    let m = v - c;
    let (r, g, b) = if h < 60.0 {
        (c, x, 0.0)
    } else if h < 120.0 {
        (x, c, 0.0)
    } else if h < 180.0 {
        (0.0, c, x)
    } else if h < 240.0 {
        (0.0, x, c)
    } else if h < 300.0 {
        (x, 0.0, c)
    } else {
        (c, 0.0, x)
    };
    Rgb {
        r: ((r + m) * 255.0).round().clamp(0.0, 255.0) as u8,
        g: ((g + m) * 255.0).round().clamp(0.0, 255.0) as u8,
        b: ((b + m) * 255.0).round().clamp(0.0, 255.0) as u8,
    }
}

/// Shared LED buffer passed into Rhai scripts so `tick(t, leds)` can mutate LEDs in place.
#[derive(Debug, Clone)]
pub struct LedStrip {
    leds: Arc<Mutex<Vec<Rgb>>>,
}

impl LedStrip {
    pub fn new(count: usize) -> Self {
        Self {
            leds: Arc::new(Mutex::new(vec![Rgb::BLACK; count])),
        }
    }

    pub fn resize(&self, count: usize) {
        if let Ok(mut guard) = self.leds.lock() {
            guard.resize(count, Rgb::BLACK);
        }
    }

    pub fn snapshot(&self) -> Vec<Rgb> {
        self.leds.lock().map(|g| g.clone()).unwrap_or_default()
    }

    pub fn len(&self) -> usize {
        self.leds.lock().map(|g| g.len()).unwrap_or(0)
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    pub fn clear(&self) {
        if let Ok(mut guard) = self.leds.lock() {
            guard.fill(Rgb::BLACK);
        }
    }

    pub fn fill(&self, r: u8, g: u8, b: u8) {
        if let Ok(mut guard) = self.leds.lock() {
            guard.fill(Rgb::new(r, g, b));
        }
    }

    pub fn fill_hsv(&self, h: f64, s: f64, v: f64) {
        let color = hsv_to_rgb(h, s, v);
        self.fill(color.r, color.g, color.b);
    }

    pub fn set(&self, index: usize, r: u8, g: u8, b: u8) {
        if let Ok(mut guard) = self.leds.lock()
            && let Some(slot) = guard.get_mut(index)
        {
            *slot = Rgb::new(r, g, b);
        }
    }

    pub fn set_hsv(&self, index: usize, h: f64, s: f64, v: f64) {
        let color = hsv_to_rgb(h, s, v);
        self.set(index, color.r, color.g, color.b);
    }

    pub fn scale(&self, factor: f64) {
        let f = factor.clamp(0.0, 1.0);
        if let Ok(mut guard) = self.leds.lock() {
            for px in guard.iter_mut() {
                px.r = (px.r as f64 * f).round().clamp(0.0, 255.0) as u8;
                px.g = (px.g as f64 * f).round().clamp(0.0, 255.0) as u8;
                px.b = (px.b as f64 * f).round().clamp(0.0, 255.0) as u8;
            }
        }
    }
}
