# Klar RGB

A lightweight, scriptable, zero-telemetry RGB controller written in Rust.

- **Script-driven (`Rhai`)**: Write a simple `fn tick(t, leds)` in a `.rhai` file on disk. Edit inline or in `klar-edit` with live hot-reload.
- **Safe user-space USB HID only**: No kernel drivers (`WinRing0`), no SMBus/RAM writes, no flash/EEPROM writes — volatile Direct Mode only (`0xEC 0x35` + `0xEC 0x40` for ASUS Aura USB controllers like `0B05:19AF`).
- **GUI + CLI + `--dry-run`**: Live LED strip preview canvas, script selector & inline editor, plus headless CLI runner (`klar-rgb run`, `klar-rgb list`).

## Script Example

```rhai
fn tick(t, leds) {
    for i in 0..leds.len() {
        let hue = (t * 60.0 + i * 14.0) % 360.0;
        leds.set_hsv(i, hue, 1.0, 0.75);
    }
}
```

## Quick Start

```bash
just install                    # Build & install release binary
klar-rgb                        # Open GUI (seeds starter scripts automatically)
klar-rgb --dry-run              # Preview without touching hardware
klar-rgb list                   # List detected USB HID RGB devices
klar-rgb run rainbow.rhai       # Run a script headlessly (hot-reloads on save)
```
