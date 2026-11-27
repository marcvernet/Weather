//! Headless regression test for the moon disc rendering approach used by the
//! Moon card: lit shape filled with fill_preserve, clipped, then craters
//! painted on top. Guards against cairo path/clip semantics regressions
//! (plain fill() clears the path, which would clip everything away).

#[test]
fn craters_survive_the_lit_region_clip() {
    use gtk::cairo::{Context, Format, ImageSurface};
    const TAU: f64 = std::f64::consts::TAU;
    const HP: f64 = std::f64::consts::FRAC_PI_2;

    let mut surface = ImageSurface::create(Format::ARgb32, 100, 100).unwrap();
    let cr = Context::new(&surface).unwrap();
    cr.set_source_rgba(0.0, 0.0, 0.0, 1.0);
    cr.paint().unwrap();

    let _ = cr.save();
    cr.translate(50.0, 50.0);
    let r = 40.0;
    cr.set_source_rgba(1.0, 1.0, 1.0, 1.0);
    cr.new_path();
    cr.arc(0.0, 0.0, r, -HP, HP); // right (lit) half
    cr.line_to(0.0, -r); // straight terminator (quarter moon)
    cr.close_path();
    cr.fill_preserve().unwrap();
    cr.clip();
    // one crater inside the lit half
    cr.set_source_rgba(0.35, 0.38, 0.46, 0.5);
    cr.new_path();
    cr.arc(0.2 * r, 0.0, 0.08 * r, 0.0, TAU);
    cr.fill().unwrap();
    // one crater deliberately outside the clip (left half) — must not paint
    cr.new_path();
    cr.arc(-0.4 * r, 0.0, 0.08 * r, 0.0, TAU);
    cr.fill().unwrap();
    let _ = cr.restore();
    drop(cr); // release the extra surface reference so data() can take exclusive access
    surface.flush();

    let data = surface.data().unwrap();
    let px = |x: i32, y: i32| -> u32 {
        let i = (y * 100 + x) as usize * 4;
        data[i + 2] as u32 // blue channel of premultiplied ARGB (white → B high)
    };
    let crater = px(58, 50); // crater centre on the lit side
    let plain = px(75, 30); // lit disc without crater
    let outside = px(30, 50); // dark (unlit) side

    println!("crater={crater} plain={plain} outside={outside}");
    assert!(plain > 200, "lit area should be white, got {plain}");
    assert!(crater < plain, "crater must darken the lit area ({crater} vs {plain})");
    assert!(outside < 30, "unlit side must stay dark, got {outside}");
}
