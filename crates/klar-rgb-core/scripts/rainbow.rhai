// Smooth rainbow wave across all LEDs
// Return seconds until next tick (e.g. 1.0 / 30.0 for 30 FPS)
fn tick(t, leds) {
    let n = leds.len();
    for i in 0..n {
        let hue = (t * 60.0 + i * 14.0) % 360.0;
        leds.set_hsv(i, hue, 1.0, 0.75);
    }
    1.0 / 30.0
}
