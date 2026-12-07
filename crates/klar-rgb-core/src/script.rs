use std::fs;
use std::path::{Path, PathBuf};
use std::time::Duration;

use rhai::{AST, Dynamic, Engine, Scope};

use crate::error::CoreError;
use crate::led::{LedStrip, hsv_to_rgb};

/// Default interval when a script's `tick(t, leds)` returns `()` (30 FPS).
pub const DEFAULT_TICK_INTERVAL: Duration = Duration::from_millis(33);
const MIN_TICK_SECS: f64 = 1.0 / 120.0; // 120 FPS safety ceiling
const MAX_TICK_SECS: f64 = 60.0;

/// Built-in starter scripts seeded into the user's scripts directory on first launch.
/// `tick(t, leds)` can return the delay in seconds until the next tick (e.g. `1.0 / 30.0`),
/// or `0.0` for static frames (zero CPU/USB traffic until reloaded).
pub const STARTER_SCRIPTS: &[(&str, &str)] = &[
    (
        "rainbow.rhai",
        r#"// Smooth rainbow wave across all LEDs
// Return seconds until next tick (e.g. 1.0 / 30.0 for 30 FPS)
fn tick(t, leds) {
    let n = leds.len();
    for i in 0..n {
        let hue = (t * 60.0 + i * 14.0) % 360.0;
        leds.set_hsv(i, hue, 1.0, 0.75);
    }
    1.0 / 30.0
}
"#,
    ),
    (
        "breathe.rhai",
        r#"// Soft cyan breathing glow (25 FPS)
fn tick(t, leds) {
    let v = 0.15 + 0.65 * (0.5 + 0.5 * sin(t * 2.0));
    leds.fill_hsv(195.0, 0.85, v);
    0.04
}
"#,
    ),
    (
        "comet.rhai",
        r#"// Multi-color chasing comets with smooth tails (40 FPS)
fn tick(t, leds) {
    let n = leds.len();
    if n == 0 { return 0.0; }
    let comets = 3;
    let tail = n / 4.0;
    if tail < 2.5 { tail = 2.5; }
    if tail > 7.0 { tail = 7.0; }
    let base_head = (t * 12.0) % n;

    for i in 0..n {
        let r = 0;
        let g = 0;
        let b = 0;
        for c in 0..comets {
            let head = (base_head + (c * n) / comets) % n;
            let d = (head - i + n) % n;
            if d < tail {
                let f = 1.0 - d / tail;
                let v = f * f * 0.9;
                let hue = (c * 120.0 + t * 20.0) % 360.0;
                r += hsv_r(hue, 0.95, v);
                g += hsv_g(hue, 0.95, v);
                b += hsv_b(hue, 0.95, v);
            }
        }
        leds.set(i, r, g, b);
    }
    1.0 / 40.0
}
"#,
    ),
    (
        "solid.rhai",
        r#"// Clean warm white static light (returns 0.0 = static, no further ticks)
fn tick(t, leds) {
    leds.fill(255, 210, 165);
    0.0
}
"#,
    ),
    (
        "off.rhai",
        r#"// Turn all LEDs off (returns 0.0 = static)
fn tick(t, leds) {
    leds.clear();
    0.0
}
"#,
    ),
];

/// Default directory for user `.rhai` lighting scripts.
pub fn default_scripts_dir() -> PathBuf {
    #[cfg(target_os = "windows")]
    {
        std::env::var_os("APPDATA")
            .map(PathBuf::from)
            .unwrap_or_else(|| PathBuf::from("."))
            .join("klar-rgb")
            .join("scripts")
    }
    #[cfg(not(target_os = "windows"))]
    {
        std::env::var_os("XDG_CONFIG_HOME")
            .map(PathBuf::from)
            .or_else(|| std::env::var_os("HOME").map(|h| PathBuf::from(h).join(".config")))
            .unwrap_or_else(|| PathBuf::from("."))
            .join("klar-rgb")
            .join("scripts")
    }
}

/// Ensure `dir` exists and seed starter scripts if no `.rhai` files exist yet.
pub fn ensure_scripts_dir(dir: &Path) -> Result<Vec<PathBuf>, CoreError> {
    fs::create_dir_all(dir)?;
    let mut existing = list_scripts(dir);
    if existing.is_empty() {
        for (name, body) in STARTER_SCRIPTS {
            let p = dir.join(name);
            if !p.exists() {
                let _ = fs::write(&p, body);
            }
        }
        existing = list_scripts(dir);
    }
    Ok(existing)
}

/// List `.rhai` script files in `dir`, sorted by filename.
pub fn list_scripts(dir: &Path) -> Vec<PathBuf> {
    let Ok(entries) = fs::read_dir(dir) else {
        return Vec::new();
    };
    let mut out: Vec<PathBuf> = entries
        .flatten()
        .map(|e| e.path())
        .filter(|p| {
            p.is_file()
                && p.extension()
                    .and_then(|e| e.to_str())
                    .is_some_and(|ext| ext.eq_ignore_ascii_case("rhai"))
        })
        .collect();
    out.sort();
    out
}

/// Compiled Rhai lighting script with a sandboxed execution budget.
pub struct ScriptRunner {
    engine: Engine,
    ast: AST,
}

impl ScriptRunner {
    pub fn compile(source: &str) -> Result<Self, CoreError> {
        let engine = build_engine();
        let ast = engine
            .compile(source)
            .map_err(|e| CoreError::ScriptCompile(e.to_string()))?;
        Ok(Self { engine, ast })
    }

    /// Invoke `fn tick(t, leds)` for the given elapsed time `t` in seconds.
    ///
    /// Return value of `tick(t, leds)` controls scheduling:
    /// - Positive float/int (`secs`): sleep `secs` (clamped to `1/120..=60.0` s) before next tick.
    /// - `<= 0` or NaN/Inf: static frame — returns `Ok(None)` (no further ticks needed).
    /// - `()` (no return value): falls back to `DEFAULT_TICK_INTERVAL` (30 FPS).
    pub fn tick(&self, t: f64, leds: &LedStrip) -> Result<Option<Duration>, CoreError> {
        let mut scope = Scope::new();
        scope.push_constant("PI", std::f64::consts::PI);
        let ret = self
            .engine
            .call_fn::<Dynamic>(&mut scope, &self.ast, "tick", (t, leds.clone()))
            .map_err(|e| CoreError::ScriptRuntime(e.to_string()))?;

        if ret.is_unit() {
            return Ok(Some(DEFAULT_TICK_INTERVAL));
        }
        let secs = if let Ok(f) = ret.as_float() {
            f
        } else if let Ok(i) = ret.as_int() {
            i as f64
        } else {
            return Ok(Some(DEFAULT_TICK_INTERVAL));
        };
        if !secs.is_finite() || secs <= 0.0 {
            return Ok(None);
        }
        Ok(Some(Duration::from_secs_f64(
            secs.clamp(MIN_TICK_SECS, MAX_TICK_SECS),
        )))
    }
}

fn build_engine() -> Engine {
    let mut engine = Engine::new();
    // Guard against accidental infinite loops, stack overflow, or OOM freezing/crashing the app
    engine.set_max_operations(250_000);
    engine.set_max_expr_depths(64, 64);
    engine.set_max_call_levels(32);
    engine.set_max_string_size(64 * 1024);
    engine.set_max_array_size(4096);
    engine.set_max_map_size(1024);

    engine.register_type_with_name::<LedStrip>("LedStrip");
    engine.register_fn("len", |s: &mut LedStrip| s.len() as i64);
    engine.register_fn("clear", |s: &mut LedStrip| s.clear());
    engine.register_fn("fill", |s: &mut LedStrip, r: i64, g: i64, b: i64| {
        s.fill(
            r.clamp(0, 255) as u8,
            g.clamp(0, 255) as u8,
            b.clamp(0, 255) as u8,
        );
    });
    engine.register_fn("fill_hsv", |s: &mut LedStrip, h: f64, sat: f64, v: f64| {
        s.fill_hsv(h, sat, v);
    });
    engine.register_fn(
        "set",
        |s: &mut LedStrip, idx: i64, r: i64, g: i64, b: i64| {
            if idx >= 0 {
                s.set(
                    idx as usize,
                    r.clamp(0, 255) as u8,
                    g.clamp(0, 255) as u8,
                    b.clamp(0, 255) as u8,
                );
            }
        },
    );
    engine.register_fn(
        "set_hsv",
        |s: &mut LedStrip, idx: i64, h: f64, sat: f64, v: f64| {
            if idx >= 0 {
                s.set_hsv(idx as usize, h, sat, v);
            }
        },
    );
    engine.register_fn("scale", |s: &mut LedStrip, factor: f64| {
        s.scale(factor);
    });

    // Convenience math helpers
    engine.register_fn("sin", f64::sin);
    engine.register_fn("cos", f64::cos);
    engine.register_fn("abs", f64::abs);
    engine.register_fn("clamp", |x: f64, lo: f64, hi: f64| x.clamp(lo, hi));
    engine.register_fn("lerp", |a: f64, b: f64, t: f64| a + (b - a) * t);
    engine.register_fn("hsv_r", |h: f64, s: f64, v: f64| {
        hsv_to_rgb(h, s, v).r as i64
    });
    engine.register_fn("hsv_g", |h: f64, s: f64, v: f64| {
        hsv_to_rgb(h, s, v).g as i64
    });
    engine.register_fn("hsv_b", |h: f64, s: f64, v: f64| {
        hsv_to_rgb(h, s, v).b as i64
    });

    engine
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::led::Rgb;

    #[test]
    fn rhai_tick_updates_led_strip_and_enforces_op_limit() {
        let runner = ScriptRunner::compile(
            r#"
            fn tick(t, leds) {
                leds.fill(10, 20, 30);
                leds.set(0, 255, 0, 128);
                leds.set_hsv(1, 0.0, 1.0, 1.0);
            }
            "#,
        )
        .unwrap();
        let strip = LedStrip::new(4);
        let next = runner.tick(1.0, &strip).unwrap();
        assert_eq!(next, Some(DEFAULT_TICK_INTERVAL));
        let snap = strip.snapshot();
        assert_eq!(snap[0], Rgb::new(255, 0, 128));
        assert_eq!(snap[1], Rgb::new(255, 0, 0));
        assert_eq!(snap[2], Rgb::new(10, 20, 30));
        assert_eq!(snap[3], Rgb::new(10, 20, 30));

        let static_runner = ScriptRunner::compile("fn tick(t, leds) { 0.0 }").unwrap();
        assert_eq!(static_runner.tick(0.0, &strip).unwrap(), None);
        let paced_runner = ScriptRunner::compile("fn tick(t, leds) { 0.1 }").unwrap();
        assert_eq!(
            paced_runner.tick(0.0, &strip).unwrap(),
            Some(Duration::from_millis(100))
        );

        // Infinite loop must terminate cleanly with ScriptRuntime error
        let bad = ScriptRunner::compile("fn tick(t, leds) { loop {} }").unwrap();
        assert!(matches!(
            bad.tick(0.0, &strip),
            Err(CoreError::ScriptRuntime(_))
        ));

        // Exponential string growth must be caught before OOM
        let oom = ScriptRunner::compile(
            r#"fn tick(t, leds) { let s = "aaaaaaaaaaaaaaaa"; for i in 0..20 { s += s; } }"#,
        )
        .unwrap();
        assert!(matches!(
            oom.tick(0.0, &strip),
            Err(CoreError::ScriptRuntime(_))
        ));
    }

    #[test]
    fn all_starter_scripts_compile_and_tick_cleanly() {
        let strip_small = LedStrip::new(3);
        let strip_large = LedStrip::new(30);
        for (name, src) in STARTER_SCRIPTS {
            let runner = ScriptRunner::compile(src)
                .unwrap_or_else(|e| panic!("starter script {name} failed to compile: {e}"));
            runner
                .tick(0.5, &strip_small)
                .unwrap_or_else(|e| panic!("starter script {name} failed on 3 LEDs: {e}"));
            runner
                .tick(1.25, &strip_large)
                .unwrap_or_else(|e| panic!("starter script {name} failed on 30 LEDs: {e}"));
        }
    }

    #[test]
    fn hsv_to_rgb_and_led_strip_bounds_and_resize() {
        assert_eq!(hsv_to_rgb(0.0, 1.0, 1.0), Rgb::new(255, 0, 0));
        assert_eq!(hsv_to_rgb(120.0, 1.0, 1.0), Rgb::new(0, 255, 0));
        assert_eq!(hsv_to_rgb(240.0, 1.0, 1.0), Rgb::new(0, 0, 255));
        assert_eq!(hsv_to_rgb(-120.0, 1.0, 1.0), Rgb::new(0, 0, 255));
        assert_eq!(hsv_to_rgb(0.0, 0.0, 0.5), Rgb::new(128, 128, 128));

        let strip = LedStrip::new(2);
        strip.set(0, 1, 2, 3);
        strip.set(99, 9, 9, 9); // out-of-bounds is safely ignored
        assert_eq!(strip.snapshot(), vec![Rgb::new(1, 2, 3), Rgb::BLACK]);
        strip.resize(4);
        assert_eq!(strip.len(), 4);
        assert_eq!(strip.snapshot()[0], Rgb::new(1, 2, 3));
        assert_eq!(strip.snapshot()[3], Rgb::BLACK);
    }
}
