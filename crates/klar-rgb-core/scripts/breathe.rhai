// Soft cyan breathing glow (25 FPS)
fn tick(t, leds) {
    let v = 0.15 + 0.65 * (0.5 + 0.5 * sin(t * 2.0));
    leds.fill_hsv(195.0, 0.85, v);
    0.04
}
