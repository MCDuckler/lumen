//! Times the Canvas primitives at Control Center size (scale 2).
use lumen_shell::ui::{Canvas, Font};

fn time(name: &str, n: u32, mut f: impl FnMut(&mut Canvas)) {
    let mut c = Canvas::new(340, 516, 2);
    let t = std::time::Instant::now();
    for _ in 0..n {
        f(&mut c);
    }
    println!("{name:<16} {:.3} ms", t.elapsed().as_secs_f64() * 1000.0 / n as f64);
}

fn main() {
    let font = Font::load("Geist").or_else(|| Font::load("sans")).unwrap();
    time("new canvas", 50, |_| {
        let _ = Canvas::new(340, 516, 2);
    });
    time("rounded_rect", 200, |c| c.rounded_rect(20.0, 20.0, 150.0, 64.0, 20.0, [1.0, 1.0, 1.0, 0.1]));
    time("glass_rim", 200, |c| c.glass_rim(20.0, 20.0, 150.0, 64.0, 20.0, 0.5));
    time("liquid_button", 200, |c| c.liquid_button(20.0, 20.0, 150.0, 64.0, 20.0, 0.0, 0.0));
    time("soft_shadow", 100, |c| c.soft_shadow(20.0, 20.0, 150.0, 64.0, 20.0, 8.0, 0.3));
    time("text 10 chars", 200, |c| {
        c.text(&font, "Bluetooth!", 20.0, 40.0, 13.0, [1.0, 1.0, 1.0, 1.0]);
    });
    time("circle", 200, |c| c.circle(50.0, 50.0, 14.0, [1.0, 1.0, 1.0, 0.5]));
    time("liquid_slider", 100, |c| c.liquid_slider(20.0, 100.0, 300.0, 0.5, 0.0));
    time("glass_lens", 50, |c| c.glass_lens(20.0, 20.0, 60.0, 30.0, 15.0, 1.2, 1.0));
    time("fade", 50, |c| c.fade(0.5));
    let mut icon = resvg::tiny_skia::Pixmap::new(148, 148).unwrap();
    icon.fill(resvg::tiny_skia::Color::from_rgba8(200, 100, 50, 255));
    time("image 148->120", 100, |c| c.image(&icon, 20.3, 20.7, 60.0, 1.0));
    time("image fast", 100, |c| c.image_fast(&icon, 20.3, 20.7, 60.0, 1.0));
}
