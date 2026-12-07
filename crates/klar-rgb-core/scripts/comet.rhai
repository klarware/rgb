// Multi-color chasing comets with smooth tails (40 FPS)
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
