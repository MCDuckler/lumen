//! Renders every Liquid Glass control in its states to a PNG, for checking the look.
//! cargo run -p lumen-shell --example liquid_sheet -- out.png

use lumen_shell::ui::{Canvas, Font};

fn main() {
    let out = std::env::args().nth(1).unwrap_or_else(|| "liquid-sheet.png".into());
    let font = Font::load("Geist").or_else(|| Font::load("sans")).unwrap();
    let (w, h) = (520u32, 430u32);
    let mut c = Canvas::new(w, h, 2);
    // A dark tinted backdrop like the glass slab.
    c.rounded_rect(0.0, 0.0, w as f32, h as f32, 0.0, [0.10, 0.16, 0.38, 1.0]);
    c.rounded_rect(300.0, 0.0, 220.0, h as f32, 0.0, [0.42, 0.12, 0.30, 1.0]);
    let label = |c: &mut Canvas, t: &str, y: f32| {
        c.text(&font, t, 16.0, y + 16.0, 12.0, [1.0, 1.0, 1.0, 0.7]);
    };
    for (i, held) in [0.0f32, 0.5, 1.0].iter().enumerate() {
        let x = 150.0 + i as f32 * 120.0;
        c.text(&font, &format!("held {held}"), x, 22.0, 11.0, [1.0, 1.0, 1.0, 0.5]);
        label(&mut c, "Switch off", 34.0);
        c.liquid_switch(x, 40.0, 0.0, *held);
        label(&mut c, "Switch on", 74.0);
        c.liquid_switch(x, 80.0, 1.0, *held);
        label(&mut c, "Switch half", 114.0);
        c.liquid_switch(x, 120.0, 0.5, *held);
        label(&mut c, "Slider", 160.0);
        c.liquid_slider(x - 10.0, 178.0, 100.0, 0.6, *held);
        // Segmented: labels, selection between "B" and "C".
        label(&mut c, "Segmented", 214.0);
        let sy = 220.0;
        c.rounded_rect(x - 10.0, sy, 104.0, 26.0, 13.0, [1.0, 1.0, 1.0, 0.10]);
        let sel_x = x - 8.0 + 33.0 * (1.0 + held);
        c.liquid_selection_under(sel_x, sy + 2.0, 34.0, 22.0, *held);
        for (k, t) in ["A", "B", "C"].iter().enumerate() {
            c.text(&font, t, x - 8.0 + 33.0 * k as f32 + 13.0, sy + 17.0, 12.0, [1.0, 1.0, 1.0, 0.9]);
        }
        c.liquid_selection(sel_x, sy + 2.0, 34.0, 22.0, *held);
        label(&mut c, "Button", 270.0);
        c.liquid_button(x - 10.0, 270.0, 100.0, 36.0, 18.0, *held, *held);
        c.text(&font, "Button", x + 20.0, 293.0, 12.0, [1.0, 1.0, 1.0, 0.95]);
        label(&mut c, "Lens", 330.0);
        c.text(&font, "Glass lens", x - 4.0, 364.0, 14.0, [1.0, 1.0, 1.0, 0.95]);
        c.rounded_rect(x - 20.0, 372.0, 110.0, 4.0, 2.0, [1.0, 0.8, 0.2, 1.0]);
        c.glass_lens(x - 10.0, 340.0, 90.0, 50.0, 25.0, 1.3, *held);
    }
    // Text under the lens rows so the magnification shows.
    c.pixmap.save_png(&out).unwrap();
}
