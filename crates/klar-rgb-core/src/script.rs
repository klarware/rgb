use std::fs;
use std::path::{Path, PathBuf};

use rhai::{AST, Dynamic, Engine, Scope};

use crate::error::CoreError;
use crate::led::{LedStrip, hsv_to_rgb};

/// Built-in starter scripts seeded into the user's scripts directory on first launch.
pub const STARTER_SCRIPTS: &[(&str, &str)] = &[
    (
        "rainbow.rhai",
        r#"// Smooth rainbow wave across all LEDs
fn tick(t, leds) {
    let n = leds.len();
    for i in 0..n {
        let hue = (t * 60.0 + i * 14.0) % 360.0;
        leds.set_hsv(i, hue, 1.0, 0.75);
    }
}
"#,
    ),
    (
        "breathe.rhai",
        r#"// Soft cyan breathing glow
fn tick(t, leds) {
    let v = 0.15 + 0.65 * (0.5 + 0.5 * sin(t * 2.0));
    leds.fill_hsv(195.0, 0.85, v);
}
"#,
    ),
    (
        "comet.rhai",
        r#"// Orbiting comet with smooth tail
fn tick(t, leds) {
    let n = leds.len();
    leds.clear();
    if n == 0 { return; }
    let head = (t * 14.0) % n;
    for i in 0..n {
        let d = (head - i + n) % n;
        if d < 6.0 {
            let v = (1.0 - d / 6.0) * 0.9;
            leds.set_hsv(i, 210.0 + d * 12.0, 0.9, v);
        }
    }
}
"#,
    ),
    (
        "solid.rhai",
        r#"// Clean warm white static light
fn tick(t, leds) {
    leds.fill(255, 210, 165);
}
"#,
    ),
    (
        "off.rhai",
        r#"// Turn all LEDs off
fn tick(t, leds) {
    leds.clear();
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
    pub fn tick(&self, t: f64, leds: &LedStrip) -> Result<(), CoreError> {
        let mut scope = Scope::new();
        scope.push_constant("PI", std::f64::consts::PI);
        let _ = self
            .engine
            .call_fn::<Dynamic>(&mut scope, &self.ast, "tick", (t, leds.clone()))
            .map_err(|e| CoreError::ScriptRuntime(e.to_string()))?;
        Ok(())
    }
}

fn build_engine() -> Engine {
    let mut engine = Engine::new();
    // Guard against accidental infinite loops freezing the app
    engine.set_max_operations(250_000);
    engine.set_max_expr_depths(64, 64);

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
        runner.tick(1.0, &strip).unwrap();
        let snap = strip.snapshot();
        assert_eq!(snap[0], Rgb::new(255, 0, 128));
        assert_eq!(snap[1], Rgb::new(255, 0, 0));
        assert_eq!(snap[2], Rgb::new(10, 20, 30));
        assert_eq!(snap[3], Rgb::new(10, 20, 30));

        // Infinite loop must terminate cleanly with ScriptRuntime error
        let bad = ScriptRunner::compile("fn tick(t, leds) { loop {} }").unwrap();
        assert!(matches!(
            bad.tick(0.0, &strip),
            Err(CoreError::ScriptRuntime(_))
        ));
    }
}
