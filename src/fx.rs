// ---------------------------------------------------------------------------
// Subtle animated background effects (stars, drifting clouds, rain, snow,
// fog) painted on a transparent overlay above the condition gradient.
//
// Everything is deliberately understated: low alphas, slow motion, no
// cartoon shapes. Coordinates are normalised (0..1) so the field keeps its
// composition while the window is resized.
// ---------------------------------------------------------------------------

use std::cell::RefCell;
use std::f64::consts::TAU;
use std::rc::Rc;
use std::time::Instant;

use adw::prelude::*;

use crate::api::Theme;

// ---------------------------------------------------------------------------
// Tiny inline RNG (xorshift64*) — avoids vendoring the rand crate.
// ---------------------------------------------------------------------------

pub struct Rng(u64);

impl Rng {
    fn new() -> Self {
        Rng(0x9E37_79B9_7F4A_7C15)
    }

    /// A field seeded from the place it shows. xorshift wants a seed with
    /// live bits in it, so the position is mixed first. The point is that no
    /// two cities ever wear the same sky, and that coming back to a city
    /// brings its own weather back with it.
    fn with_seed(seed: u64) -> Self {
        let mixed = seed
            .wrapping_mul(0x2545_F491_4F6C_DD1D)
            .rotate_left(29)
            .wrapping_add(0x9E37_79B9_7F4A_7C15);
        Rng(if mixed == 0 {
            0x9E37_79B9_7F4A_7C15
        } else {
            mixed
        })
    }
    fn next_u64(&mut self) -> u64 {
        let mut x = self.0;
        x ^= x << 13;
        x ^= x >> 7;
        x ^= x << 17;
        self.0 = x;
        x
    }
    fn f(&mut self) -> f64 {
        (self.next_u64() >> 11) as f64 / (1u64 << 53) as f64
    }
    fn range(&mut self, lo: f64, hi: f64) -> f64 {
        lo + (hi - lo) * self.f()
    }
}

// ---------------------------------------------------------------------------
// Effect model
// ---------------------------------------------------------------------------

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Effect {
    None,
    Stars,
    Clouds,
    Rain,
    Thunder,
    Snow,
    Fog,
}

impl Effect {
    fn for_theme(t: Theme) -> Self {
        match t {
            // A daytime clear sky is already bright; animating it reads as
            // gimmicky. Only the night sky gets stars.
            Theme::ClearDay => Effect::None,
            Theme::ClearNight => Effect::Stars,
            Theme::CloudyDay | Theme::CloudyNight => Effect::Clouds,
            Theme::RainDay | Theme::RainNight => Effect::Rain,
            Theme::Thunder => Effect::Thunder,
            Theme::SnowDay | Theme::SnowNight => Effect::Snow,
            Theme::Fog => Effect::Fog,
        }
    }

    /// Preview override from WEATHER_TEST_FX, e.g. "rain", "cloudy", "snow".
    fn from_name(name: &str) -> Option<Self> {
        Some(match name.trim().to_ascii_lowercase().as_str() {
            "clear" | "clear-day" | "none" => Effect::None,
            "stars" | "clear-night" => Effect::Stars,
            "clouds" | "cloudy" | "cloudy-day" | "cloudy-night" => Effect::Clouds,
            "rain" | "rain-day" | "rain-night" => Effect::Rain,
            "thunder" | "lightning" => Effect::Thunder,
            "snow" | "snow-day" | "snow-night" => Effect::Snow,
            "fog" => Effect::Fog,
            _ => return None,
        })
    }
}

#[derive(Clone)]
struct Particle {
    x: f64,   // 0..1
    y: f64,   // 0..1
    vx: f64,  // width fractions per second
    vy: f64,  // height fractions per second
    size: f64,
    alpha: f64,
    phase: f64, // twinkle / sway phase
    drift: f64, // sway frequency, and the stroke width of a rain streak
    /// How far back in the sky this is: 0.0 at the glass, 1.0 at the back.
    /// Size, weight and speed follow it — see `depth`.
    z: f64,
}

/// The moon in the night sky: the same NASA texture the moon card uses,
/// masked to tonight's phase and hung at the angle the moon actually
/// tilts to. The maria and the terminator hang independently — the tilt
/// turns the face, the sun angle turns the shadow. The disc is static, so
/// the composited result is cached and only rebuilt when the phase, the
/// two angles or the size really changed.
struct SkyMoon {
    tex: gtk::cairo::ImageSurface,
    phase: f64,
    /// clockwise rotation of the maria (selenographic north)
    tilt: f64,
    /// clockwise rotation putting +x on the sun, so the terminator follows
    sun: f64,
    /// Cached feathered disc: (radius, phase, tilt, sun buckets, surface).
    disc: RefCell<Option<(i32, i32, i32, i32, gtk::cairo::ImageSurface)>>,
}

#[derive(Clone, Copy)]
struct BoltSeg {
    x1: f64,
    y1: f64,
    x2: f64,
    y2: f64,
    w: f64, // main stroke vs fork
}

/// Strike duration; long enough to read, short enough to feel real.
const FLASH_TOTAL: f64 = 0.18;

struct FxState {
    effect: Effect,
    forced: Option<Effect>,
    particles: Vec<Particle>,
    rng: Rng,
    t: f64,
    last: Instant,
    seeded: bool,
    flash: f64,
    next_flash: f64,
    bolt: Vec<BoltSeg>,
    /// Pre-rendered puff sprite: blitting this is many times cheaper than
    /// evaluating a radial gradient per pixel on every frame.
    puff: gtk::cairo::ImageSurface,
    /// Pre-blurred streak sprite for the drops nearest the window.
    streak: gtk::cairo::ImageSurface,
    /// The city's wind, −1 left … +1 right, and what the forecast asked for.
    /// `wind` eases toward `wind_target`, so an hourly refresh that changes
    /// the wind turns the sky over in a few seconds instead of snapping every
    /// streak to a new angle at once — the sky evolves, it does not restart.
    wind: f64,
    wind_target: f64,
    /// Offset into the gust's sines, so no two cities gust in step.
    gust_seed: f64,
    /// What place this sky is the sky of, and the seed derived from it.
    loc_seed: Option<u64>,
    /// height / width of the window, taken from the last draw. Rain falls at
    /// an angle in *pixels*, so the sideways speed has to be converted.
    aspect: f64,
    /// Longest full-window paint since the last report, and the number of
    /// frames drawn: this animation is only allowed to be cheap.
    worst_ms: f64,
    frames: u32,
    /// How hard it is falling, 0.0 drizzle … 1.0 downpour. Scales the density,
    /// weight and speed of the precipitation field.
    intensity: f64,
    /// Honour the desktop's "Reduce motion" setting.
    animated: bool,
    /// Tonight's moon, `None` until the forecast hands us a phase.
    moon: Option<SkyMoon>,
    /// True while the theme is a night sky. Clouds share their field with
    /// the daytime overcast; the moon must know the difference.
    night: bool,
}

/// Milliseconds between repaints, per effect. Every repaint costs a
/// full-window render, and cloud drift, fog and star twinkle are far below
/// the frame rate where extra frames read as motion — only falling
/// precipitation needs 30 fps.
fn frame_interval(effect: Effect) -> u32 {
    match effect {
        Effect::Rain | Effect::Thunder => 33, // 30 fps
        Effect::Snow => 50,                    // 20 fps
        Effect::Clouds | Effect::Fog => 66,    // 15 fps
        Effect::Stars => 100,                  // 10 fps
        Effect::None => u32::MAX,
    }
}

// ---------------------------------------------------------------------------
// Depth and wind — the arithmetic behind "this is coming at you"
//
// None of this needs a renderer or a third dimension. What makes a particle
// field read as weather rather than as a screensaver is that everything in it
// agrees: the same wind leans every streak, the same depth that makes a drop
// bright makes it long and fast, and a drop falls at the angle it is drawn.
// ---------------------------------------------------------------------------

/// How much of itself a falling drop shows at a given depth: close to the
/// glass a drop crosses more of the window in the same instant, so it is
/// longer, heavier and faster; far back it is a hairline. `z` is 0 at the
/// glass, 1 at the back of the sky.
fn depth(z: f64) -> f64 {
    0.78 + 0.44 * (1.0 - z.clamp(0.0, 1.0)) // 1.22 near … 0.78 far
}

/// The city's wind as the field understands it: −1 driving left, +1 driving
/// right, saturated at a gale. Meteorological degrees name the direction the
/// wind comes *from*, so an easterly (90°) pushes everything to the left.
fn wind_lateral(speed_kmh: f64, from_deg: f64) -> f64 {
    let strength = (speed_kmh / 45.0).clamp(0.0, 1.0);
    -(from_deg.to_radians()).sin() * strength
}

/// The most the wind may slant the rain. Apple's rain stays near vertical in
/// weather that is far from calm; a heavy slant reads as a cartoon storm. The
/// wind is allowed to lean the sky, never to lay it down.
const MAX_LEAN: f64 = 0.15;

/// The sky's vanishing point, in window heights above the top edge. Rain that
/// falls towards the viewer diverges as it comes down — streaks at the left
/// edge tip left, those at the right tip right — and the eye reads a wall of
/// parallel lines as a photograph rather than as a sky.
const VP_Y: f64 = -2.4;
const PERSP: f64 = 0.24;

/// The slope of one streak at one spot: pixels of x per pixel of y, from the
/// wind and the vanishing point together. `advance` moves the drop with this
/// same number, which is what keeps a streak pointing the way it travels.
fn rain_lean(x: f64, y: f64, wind: f64) -> f64 {
    let perspective = (x - 0.5) / (y - VP_Y) * PERSP;
    (wind * MAX_LEAN + perspective).clamp(-0.30, 0.30)
}

/// A gust: slow, shared by the whole sky, back and forth. Two incommensurate
/// sines so it never visibly repeats, bounded by ±1 by construction, and slow
/// enough that the field seems to breathe rather than shake. Everything
/// leaning together and recovering is most of what reads as weather.
fn gust(t: f64, seed: f64) -> f64 {
    0.6 * (t * 0.23 + seed).sin() + 0.4 * (t * 0.061 + seed * 1.7).sin()
}

/// A raindrop caught mid-fall: a soft vertical streak, full through its
/// middle, frayed at both ends and blurred across its width, brighter at the
/// leading (lower) edge. The nearest drops blit this instead of being stroked:
/// that is what a drop crossing the window actually looks like, and Cairo will
/// not blur a line for free. Built once, like the puff.
fn make_streak() -> gtk::cairo::ImageSurface {
    const W: usize = 12;
    const H: usize = 96;
    let mut buf = vec![0u8; W * H * 4];
    for y in 0..H {
        let v = y as f64 / (H - 1) as f64;
        // Tapered over most of its length rather than shouldered: a drop
        // smeared across the window has no ends, and a sprite with shoulders
        // blits as a rectangle with a bright bar down its middle.
        let along = (v * 1.8).min(1.0) * ((1.0 - v) * 2.2).min(1.0);
        for x in 0..W {
            let u = (x as f64 - (W - 1) as f64 / 2.0) / 2.4;
            let a = (along * (-u * u * 1.3).exp() * 0.9).clamp(0.0, 1.0);
            let i = (y * W + x) * 4;
            // ARgb32 is *premultiplied*, so the colour has to be scaled by the
            // alpha it travels with. Writing straight 240,226,214 next to a
            // half alpha asks cairo for a colour brighter than white, and the
            // drop blits as a hard white board instead of a soft grey streak.
            let (r, g, b) = (240.0 * a, 226.0 * a, 214.0 * a);
            buf[i] = b as u8; // B
            buf[i + 1] = g as u8; // G
            buf[i + 2] = r as u8; // R
            buf[i + 3] = (a * 255.0) as u8;
        }
    }
    gtk::cairo::ImageSurface::create_for_data(
        buf,
        gtk::cairo::Format::ARgb32,
        W as i32,
        H as i32,
        (W * 4) as i32,
    )
    .expect("image surface for a rain streak")
}

/// Build the reusable soft puff: a white radial falloff on a transparent
/// 96x96 tile, drawn once and then scaled per blob.
fn make_puff() -> gtk::cairo::ImageSurface {
    const N: i32 = 96;
    let surf = gtk::cairo::ImageSurface::create(gtk::cairo::Format::ARgb32, N, N)
        .expect("image surface for the cloud sprite");
    if let Ok(cr) = gtk::cairo::Context::new(&surf) {
        let c = N as f64 / 2.0;
        let g = gtk::cairo::RadialGradient::new(c, c, 0.0, c, c, c);
        let _ = g.add_color_stop_rgba(0.0, 1.0, 1.0, 1.0, 1.0);
        let _ = g.add_color_stop_rgba(0.6, 1.0, 1.0, 1.0, 0.55);
        let _ = g.add_color_stop_rgba(1.0, 1.0, 1.0, 1.0, 0.0);
        let _ = cr.set_source(g);
        let _ = cr.paint();
    }
    surf
}

/// The NASA photo was spot-metered for the sunlit highlands: a brutal
/// 77-point standard deviation of crater and mare contrast. The moon you
/// actually look up at is a soft silver disc with barely-there mottling,
/// so the sky compresses the texture toward its own mean exposure (the
/// measured mean of moon.jpg) and lifts it slightly towards silver. The
/// moon card keeps the full-contrast photo — up close, detail is the point.
/// Takes the surface by value: cairo only hands out pixel data to the one
/// Rust handle that owns the buffer.
fn soften_moon(tex: gtk::cairo::ImageSurface) -> gtk::cairo::ImageSurface {
    const MEAN: f64 = 137.0; // measured mean of the texture
    const KEEP: f64 = 0.32; // how much crater contrast survives
    const SILVER: f64 = 0.18; // a lift towards white, like earthshine
    let (w, h) = (tex.width(), tex.height());
    let mut src = tex;
    let sw = src.stride() as usize;
    let owned: Option<Vec<u8>> = src.data().ok().map(|d| d.to_vec());
    let src_data = match owned {
        Some(d) => d,
        None => return src,
    };
    let (wu, hu) = (w as usize, h as usize);
    let dw = wu * 4;
    let mut buf = vec![255u8; wu * hu * 4];
    for y in 0..hu {
        for x in 0..wu {
            let s = y * sw + x * 4;
            let d = y * dw + x * 4;
            for c in 0..3 {
                let v = src_data[s + c] as f64;
                let v = MEAN + (v - MEAN) * KEEP;
                let v = v + (255.0 - v) * SILVER;
                buf[d + c] = v.clamp(0.0, 255.0) as u8;
            }
            buf[d + 3] = 255;
        }
    }
    match gtk::cairo::ImageSurface::create_for_data(buf, gtk::cairo::Format::ARgb32, w, h, dw as i32)
    {
        Ok(surf) => surf,
        Err(_) => src,
    }
}

impl FxState {
    fn animations_enabled() -> bool {
        gtk::Settings::default()
            .map(|s| glib::object::ObjectExt::property::<bool>(&s, "gtk-enable-animations"))
            .unwrap_or(true)
    }

    /// How long to wait between repaints for the current effect.
    fn frame_interval(&self) -> u32 {
        frame_interval(self.effect)
    }

    /// Particle count for a precipitation field at the current intensity.
    /// Kept well above zero: drizzle must still read as rain, not as nothing.
    fn dense(&self, base: usize) -> usize {
        let f = 0.45 + 0.55 * self.intensity.clamp(0.0, 1.0);
        ((base as f64) * f).round() as usize
    }

    fn seed(&mut self) {
        self.particles.clear();
        if self.effect == Effect::None {
            self.seeded = true;
            return;
        }
        let n = match self.effect {
            Effect::Stars => 140,
            Effect::Clouds => 26,
            // precipitation scales with the data: a drizzle should not look
            // like a cloudburst, but it must still be clearly visible
            Effect::Rain => self.dense(210),
            Effect::Thunder => self.dense(230),
            Effect::Snow => self.dense(140),
            Effect::Fog => 7,
            Effect::None => 0,
        };
        let weight = 0.75 + 0.25 * self.intensity.clamp(0.0, 1.0);
        for _ in 0..n {
            let p = match self.effect {
                Effect::Stars => Particle {
                    x: self.rng.f(),
                    y: self.rng.range(0.0, 0.92),
                    vx: 0.0,
                    vy: 0.0,
                    size: self.rng.range(0.7, 2.1),
                    alpha: self.rng.range(0.35, 0.95),
                    phase: self.rng.range(0.0, TAU),
                    drift: self.rng.range(0.35, 1.4),
                    // every star is at the back of the sky
                    z: 1.0,
                },
                Effect::Clouds => {
                    let layer = self.rng.f(); // depth: far blobs slower/smaller
                    Particle {
                        x: self.rng.range(-0.25, 1.25),
                        y: self.rng.range(0.02, 0.75),
                        vx: 0.004 + layer * 0.014,
                        vy: 0.0,
                        size: 0.09 + layer * 0.14,
                        alpha: 0.028 + layer * 0.045,
                        phase: self.rng.range(0.0, TAU),
                        drift: self.rng.range(0.05, 0.18),
                        z: 1.0 - layer,
                    }
                }
                Effect::Rain | Effect::Thunder => {
                    // Depth: a handful of long, bright, heavy streaks near the
                    // window and many short faint ones behind them. Uniform
                    // 1 px lines at 20 % alpha read as dust, not rain.
                    let z = self.rng.f();
                    let near = 1.0 - z;
                    Particle {
                        x: self.rng.range(-0.15, 1.15),
                        y: self.rng.range(-1.0, 1.0),
                        // no sideways speed of its own: rain goes where the
                        // wind says, and every drop's drift comes from the one
                        // shared lean in `advance`
                        vx: 0.0,
                        // nearer drops have further to cross, so they fall
                        // faster; a downpour falls faster still
                        vy: (0.85 + near * 0.35 + self.rng.range(-0.05, 0.05))
                            * weight
                            * (0.92 + 0.16 * self.intensity),
                        size: 0.016 + near * 0.028, // streak length, height frac
                        alpha: (0.10 + near * 0.24) * weight,
                        phase: 0.0,
                        drift: 0.7 + near * 1.4, // stroke width, px
                        z,
                    }
                }
                Effect::Snow => {
                    // Same depth idea as rain: bigger flakes are nearer, so
                    // they are brighter and fall faster. Tiny uniform dots
                    // vanished against the gradient.
                    let near = self.rng.f();
                    Particle {
                        x: self.rng.range(-0.05, 1.05),
                        y: self.rng.range(-1.0, 1.0),
                        vx: 0.0,
                        vy: (0.026 + near * 0.055) * weight,
                        size: 1.5 + near * 2.9,
                        alpha: (0.48 + near * 0.44) * weight,
                        phase: self.rng.range(0.0, TAU),
                        drift: self.rng.range(0.3, 0.9),
                        z: 1.0 - near,
                    }
                }
                Effect::Fog => Particle {
                    x: self.rng.range(-0.4, 1.4),
                    y: self.rng.range(0.1, 0.9),
                    vx: self.rng.range(0.003, 0.008) * if self.rng.f() > 0.5 { 1.0 } else { -1.0 },
                    vy: 0.0,
                    size: self.rng.range(0.22, 0.40),
                    alpha: self.rng.range(0.045, 0.095),
                    phase: self.rng.range(0.0, TAU),
                    drift: self.rng.range(0.03, 0.08),
                    z: 1.0 - self.rng.f(),
                },
                Effect::None => unreachable!(),
            };
            self.particles.push(p);
        }
        self.seeded = true;
    }

    fn advance(&mut self, dt: f64) {
        self.t += dt;
        // Hoisted out of the loop: the whole field shares one lean this frame,
        // and the drops are being moved while it is computed.
        let wind = self.wind_now();
        // The wind eases toward what the forecast reported: a refresh that
        // changes it turns the sky over over a few seconds rather than
        // snapping every streak to a new angle at once.
        let k = (dt / 4.0).min(1.0);
        self.wind += (self.wind_target - self.wind) * k;
        for p in &mut self.particles {
            match self.effect {
                Effect::Clouds | Effect::Fog => {
                    p.x += p.vx * dt;
                    // breathe: blobs gently swell and fade as they drift
                    p.y += (self.t * p.drift + p.phase).sin() * 0.0006;
                    if p.vx > 0.0 && p.x > 1.45 {
                        p.x = -0.45;
                    } else if p.vx < 0.0 && p.x < -0.45 {
                        p.x = 1.45;
                    }
                }
                Effect::Rain | Effect::Thunder => {
                    // One shared lean for the whole field — the wind, its
                    // gust, and the vanishing point — and `paint` draws the
                    // streak with this same slope, so a drop never falls at an
                    // angle it was not drawn at. `aspect` converts a slope in
                    // pixels into the window's own shape.
                    let lean = rain_lean(p.x, p.y, wind);
                    p.y += p.vy * dt;
                    p.x += p.vy * lean * self.aspect * dt;
                    if p.y > 1.05 {
                        p.y = -0.08 - self.rng.f() * 0.4;
                        p.x = self.rng.range(-0.15, 1.15);
                    }
                    // A hard wind carries a streak out to the side long before
                    // it reaches the bottom; it comes back at the other edge
                    // instead of dying off-screen and thinning the field.
                    if p.x < -0.3 {
                        p.x += 1.6;
                    } else if p.x > 1.3 {
                        p.x -= 1.6;
                    }
                }
                Effect::Snow => {
                    p.y += p.vy * dt;
                    p.x += ((self.t * p.drift + p.phase).sin() * 0.012 + 0.004) * dt;
                    if p.y > 1.05 {
                        p.y = -0.05 - self.rng.f() * 0.3;
                        p.x = self.rng.range(-0.05, 1.05);
                    }
                }
                _ => {}
            }
        }
        if self.effect == Effect::Thunder {
            if self.t >= self.next_flash {
                self.generate_bolt();
                self.flash = FLASH_TOTAL;
                self.next_flash = self.t + self.rng.range(6.0, 16.0);
            }
            if self.flash > 0.0 {
                self.flash = (self.flash - dt).max(0.0);
            }
        }
    }

    /// A jagged top-down stroke with one short fork.
    fn generate_bolt(&mut self) {
        self.bolt.clear();
        let step = 0.045;
        let segs = (self.rng.range(0.35, 0.7) / step) as usize;
        let mut x = self.rng.range(0.15, 0.85);
        let mut y = 0.0;
        for _ in 0..segs.max(4) {
            let (nx, ny) = (x + self.rng.range(-0.035, 0.035), y + step);
            self.bolt.push(BoltSeg { x1: x, y1: y, x2: nx, y2: ny, w: 1.0 });
            x = nx;
            y = ny;
        }
        // one fork off an upper-middle segment
        let idx = ((segs.max(4) as f64) * self.rng.range(0.3, 0.7)) as usize;
        if let Some(s) = self.bolt.get(idx) {
            let (mut bx, mut by) = (s.x2, s.y2);
            let dir = if self.rng.f() > 0.5 { 1.0 } else { -1.0 };
            for _ in 0..4 {
                let (nx, ny) =
                    (bx + dir * self.rng.range(0.012, 0.038), by + step * self.rng.range(0.6, 1.0));
                self.bolt.push(BoltSeg { x1: bx, y1: by, x2: nx, y2: ny, w: 0.55 });
                bx = nx;
                by = ny;
            }
        }
    }

    fn paint(&self, cr: &gtk::cairo::Context, w: f64, h: f64) {
        if let Some(m) = &self.moon {
            // The moon stays in the sky for now, but not in it: the disc
            // hung in the upper right competes with the condition icon
            // just below it, and the moon card carries the moon instead.
            // The whole mechanism is wired and waiting — `WEATHER_MOON=1`
            // hangs the moon again, and the moon card and dump hooks are
            // untouched either way.
            if std::env::var("WEATHER_MOON").is_ok() {
                self.paint_moon(cr, w, h, m);
            }
        }
        if matches!(self.effect, Effect::Rain | Effect::Thunder) {
            // droplets read as water with rounded ends rather than blunt ones
            cr.set_line_cap(gtk::cairo::LineCap::Round);
        }
        // The lean the whole field shares this frame, gust included.
        let wind = self.wind_now();
        for p in &self.particles {
            match self.effect {
                Effect::Stars => {
                    let tw = 0.62 + 0.38 * (self.t * p.drift + p.phase).sin();
                    let a = p.alpha * tw;
                    let (x, y, r) = (p.x * w, p.y * h, p.size);
                    // soft halo + crisp core, like a real pin-point star
                    cr.set_source_rgba(0.85, 0.9, 1.0, a * 0.16);
                    cr.arc(x, y, r * 2.6, 0.0, TAU);
                    let _ = cr.fill();
                    cr.set_source_rgba(1.0, 1.0, 1.0, a);
                    cr.arc(x, y, r, 0.0, TAU);
                    let _ = cr.fill();
                }
                Effect::Clouds | Effect::Fog => {
                    self.paint_blob(cr, p.x * w, p.y * h, p.size * w, p.alpha);
                }
                Effect::Rain | Effect::Thunder => {
                    // Length follows depth (a near drop shows more of itself)
                    // and intensity (a downpour falls harder than a drizzle),
                    // capped so a near drop never becomes a banner.
                    let len = (p.size
                        * h
                        * depth(p.z)
                        * (0.88 + 0.24 * self.intensity))
                        .min(h * 0.075);
                    let lean = rain_lean(p.x, p.y, wind);
                    let (x, y) = (p.x * w, p.y * h);
                    if p.z < 0.16 {
                        // Nearest of all: motion blur rather than a line.
                        // Softer than a stroked line of the same alpha: the
                        // sprite carries its own weight in soft pixels, and a
                        // near drop that outshines the whole field behind it
                        // is a white board, not rain.
                        self.paint_streak(cr, x, y, lean, len, p.drift * 2.0, p.alpha * 0.8);
                    } else {
                        cr.set_source_rgba(0.82, 0.88, 0.95, p.alpha);
                        cr.set_line_width(p.drift);
                        cr.move_to(x, y);
                        cr.line_to(x + lean * len, y + len);
                        let _ = cr.stroke();
                    }
                }
                Effect::Snow => {
                    // soft halo plus a brighter core: a flat white disc looks
                    // like a dot, this looks like a flake
                    let (x, y) = (p.x * w, p.y * h);
                    cr.set_source_rgba(1.0, 1.0, 1.0, p.alpha * 0.22);
                    cr.arc(x, y, p.size * 1.9, 0.0, TAU);
                    let _ = cr.fill();
                    cr.set_source_rgba(1.0, 1.0, 1.0, p.alpha);
                    cr.arc(x, y, p.size, 0.0, TAU);
                    let _ = cr.fill();
                }
                Effect::None => {}
            }
        }
        if self.effect == Effect::Thunder && self.flash > 0.0 {
            let p = 1.0 - self.flash / FLASH_TOTAL; // 0 at strike → 1 at fade-out
            // quick flicker riding on the decay reads as a real discharge
            let intensity = (1.0 - p) * (0.55 + 0.45 * (p * 24.0).sin().max(0.0));
            // sky brightening, strongest at the top
            let g = gtk::cairo::LinearGradient::new(0.0, 0.0, 0.0, h * 0.8);
            let _ = g.add_color_stop_rgba(0.0, 1.0, 1.0, 1.0, 0.10 * intensity);
            let _ = g.add_color_stop_rgba(1.0, 1.0, 1.0, 1.0, 0.0);
            let _ = cr.set_source(g);
            let _ = cr.paint();
            // the bolt: wide soft glow + bright thin core
            cr.set_line_cap(gtk::cairo::LineCap::Round);
            for s in &self.bolt {
                cr.set_line_width(7.0 * s.w);
                cr.set_source_rgba(0.72, 0.83, 1.0, 0.20 * intensity);
                cr.move_to(s.x1 * w, s.y1 * h);
                cr.line_to(s.x2 * w, s.y2 * h);
                let _ = cr.stroke();
            }
            for s in &self.bolt {
                cr.set_line_width(1.6 * s.w);
                cr.set_source_rgba(1.0, 1.0, 1.0, 0.95 * intensity);
                cr.move_to(s.x1 * w, s.y1 * h);
                cr.line_to(s.x2 * w, s.y2 * h);
                let _ = cr.stroke();
            }
        }
    }

    /// One drop near the window: the pre-blurred sprite, turned to the lean
    /// and stretched to the drop's length. Rotating rather than shearing keeps
    /// the streak's width honest as the lean grows, and the angle is negated
    /// because Cairo turns clockwise with y down — a positive lean means the
    /// bottom of the streak swings to the right.
    fn paint_streak(
        &self,
        cr: &gtk::cairo::Context,
        x: f64,
        y: f64,
        lean: f64,
        len: f64,
        wide: f64,
        alpha: f64,
    ) {
        let (sw, sh) = (
            self.streak.width() as f64,
            self.streak.height() as f64,
        );
        let _ = cr.save();
        cr.translate(x, y);
        cr.rotate(-lean.atan());
        let _ = cr.scale(wide / sw, len / sh);
        if cr.set_source_surface(&self.streak, -sw / 2.0, -sh / 2.0).is_ok() {
            let _ = cr.paint_with_alpha(alpha);
        }
        let _ = cr.restore();
    }

    /// The wind the field is leaning at right now: what the forecast said,
    /// easing, with the gust riding on it. The gust moves the whole sky
    /// together, and adds a little wander of its own so a calm day is not
    /// frozen to the vertical.
    fn wind_now(&self) -> f64 {
        let g = gust(self.t, self.gust_seed);
        (self.wind * (1.0 + 0.35 * g) + 0.05 * g).clamp(-1.0, 1.0)
    }

    /// Tonight's moon, parked in the upper-right sky: a moonlight bloom,
    /// then the phase-masked disc. It hides itself when the sky is wrong —
    /// rain, snow, thunder and fog put it away, daylight and a new moon
    /// leave nothing at all, and night clouds only let a ghost through.
    fn paint_moon(&self, cr: &gtk::cairo::Context, w: f64, h: f64, m: &SkyMoon) {
        let veil = match self.effect {
            Effect::Stars => 1.0,
            Effect::Clouds if self.night => 0.38,
            _ => return,
        };
        let illum = 0.5 * (1.0 - (TAU * m.phase).cos()); // 0 new … 1 full
        if illum < 0.05 {
            return; // a new moon is not a grey disc: it is nothing
        }
        let r = (w * 0.055).clamp(22.0, 46.0);
        let (cx, cy) = (w * 0.82, h * 0.13 + r);
        // Moonlight bleeding into the sky — the cloud puff sprite, round.
        let n = self.puff.width() as f64;
        let k = (r * 7.4) / n;
        let _ = cr.save();
        cr.translate(cx, cy);
        cr.scale(k, k);
        if cr.set_source_surface(&self.puff, -n / 2.0, -n / 2.0).is_ok() {
            let _ = cr.paint_with_alpha(veil * (0.035 + 0.075 * illum));
        }
        let _ = cr.restore();
        // The disc, pre-rendered once per size, phase and tilt: the moon
        // holds still, so this blit is all the per-frame cost there is.
        let surf = self.moon_disc(m, r);
        let half = surf.width() as f64 / 2.0;
        if cr.set_source_surface(&surf, cx - half, cy - half).is_ok() {
            // Fully opaque: its own night side keeps any star behind it.
            let _ = cr.paint_with_alpha(veil);
        }
    }

    /// Composite the moon once: the texture clipped to the disc, hung at
    /// the sky's tilt angle, dimmed by how little of it the sun lights;
    /// the night side shaded on top (opaque, fading across the terminator)
    /// and the rim feathered so the sky — not a hard sticker edge — comes
    /// through at the border.
    fn moon_disc(&self, m: &SkyMoon, r: f64) -> gtk::cairo::ImageSurface {
        let rb = r.round() as i32;
        let pb = (m.phase * 360.0).round() as i32;
        let tb = (m.tilt * 200.0).round() as i32;
        let sb = (m.sun * 200.0).round() as i32;
        if let Some((ob, op, ot, os, surf)) = &*m.disc.borrow() {
            if *ob == rb && *op == pb && *ot == tb && *os == sb {
                return surf.clone();
            }
        }
        let pad = 3i32;
        let n = 2 * rb + 2 * pad;
        let surf = gtk::cairo::ImageSurface::create(gtk::cairo::Format::ARgb32, n, n)
            .expect("image surface for the sky moon");
        let illum = 0.5 * (1.0 - (TAU * m.phase).cos());
        let dim = 0.55 + 0.42 * illum; // the lit terrain's share of daylight
        if let Ok(cr) = gtk::cairo::Context::new(&surf) {
            let c = n as f64 / 2.0;
            let r = rb as f64;
            // the texture, clipped to the disc and rotated as a whole
            let _ = cr.save();
            cr.arc(c, c, r, 0.0, TAU);
            let _ = cr.clip();
            let _ = cr.save();
            cr.translate(c, c);
            cr.rotate(m.tilt);
            let (tw, th) = (m.tex.width() as f64, m.tex.height() as f64);
            cr.scale((2.0 * r) / tw, (2.0 * r) / th);
            let _ = cr.set_source_surface(&m.tex, -tw / 2.0, -th / 2.0);
            let _ = cr.paint_with_alpha(dim);
            let _ = cr.restore();
            let _ = cr.restore();
            // the night side: shaded, never cut away — stars stay behind
            // it — in earthshine, the faint glow light bounces off the
            // Earth onto the moon's dark half: a shade *brighter* than the
            // sky around it, so it reads as a soft disc, not a black cut.
            // It turns to the sun on its own axis, not with the maria.
            let _ = cr.save();
            cr.translate(c, c);
            cr.rotate(m.sun);
            crate::window::shade_night_side(
                &cr,
                r,
                r * (TAU * m.phase).cos(),
                (0.16, 0.21, 0.30),
                1.0,
            );
            let _ = cr.restore();
            // feather the rim: fade the outer fifth of the disc to nothing
            let _ = cr.save();
            cr.set_operator(gtk::cairo::Operator::DestOut);
            let g = gtk::cairo::RadialGradient::new(c, c, r * 0.80, c, c, r);
            let _ = g.add_color_stop_rgba(0.0, 0.0, 0.0, 0.0, 0.0);
            let _ = g.add_color_stop_rgba(1.0, 0.0, 0.0, 0.0, 1.0);
            let _ = cr.set_source(g);
            let _ = cr.paint();
            let _ = cr.restore();
        }
        surf.flush();
        *m.disc.borrow_mut() = Some((rb, pb, tb, sb, surf.clone()));
        surf
    }

    /// A wispy stretched cloud puff: radial gradient, flattened vertically.
    fn paint_blob(&self, cr: &gtk::cairo::Context, cx: f64, cy: f64, r: f64, alpha: f64) {
        let _ = cr.save();
        cr.translate(cx, cy);
        cr.scale(1.0, 0.42);
        let n = self.puff.width().max(1) as f64;
        let k = (r * 2.0) / n;
        cr.scale(k, k);
        if cr
            .set_source_surface(&self.puff, -n / 2.0, -n / 2.0)
            .is_ok()
        {
            let _ = cr.paint_with_alpha(alpha);
        }
        let _ = cr.restore();
    }
}

// ---------------------------------------------------------------------------
// Public widget
// ---------------------------------------------------------------------------

#[derive(Clone)]
pub struct WeatherFx {
    pub area: gtk::DrawingArea,
    state: Rc<RefCell<FxState>>,
    /// Bumped whenever the painted field changes (a frame advanced, the sky
    /// switched), so the frosted-glass mini frame knows when to re-render.
    serial: Rc<std::cell::Cell<u32>>,
    mini: Rc<RefCell<Option<(gtk::cairo::ImageSurface, u32, i32, i32)>>>,
    /// Run after each repainted frame (frosted cards use this to keep their
    /// backdrop slice fresh while the field moves underneath them).
    hooks: Rc<RefCell<Vec<Rc<dyn Fn()>>>>,
}

impl WeatherFx {
    pub fn new() -> Self {
        let forced = std::env::var("WEATHER_TEST_FX").ok().and_then(|s| Effect::from_name(&s));
        let state = Rc::new(RefCell::new(FxState {
            effect: Effect::None,
            forced,
            particles: Vec::new(),
            rng: Rng::new(),
            t: 0.0,
            last: Instant::now(),
            seeded: false,
            flash: 0.0,
            next_flash: 5.0,
            bolt: Vec::new(),
            puff: make_puff(),
            streak: make_streak(),
            wind: 0.0,
            wind_target: 0.0,
            gust_seed: 0.0,
            loc_seed: None,
            aspect: 1.6,
            worst_ms: 0.0,
            frames: 0,
            intensity: 1.0,
            animated: FxState::animations_enabled(),
            moon: None,
            night: false,
        }));

        let area = gtk::DrawingArea::builder()
            .can_focus(false)
            .hexpand(true)
            .vexpand(true)
            .build();

        let st = state.clone();
        area.set_draw_func(move |_a, cr, w, h| {
            {
                let mut s = st.borrow_mut();
                if s.effect == Effect::None || s.particles.is_empty() {
                    return;
                }
                // The window's shape belongs to the field: rain falls at an
                // angle in pixels, so its sideways speed has to know how tall
                // the window is next to how wide.
                s.aspect = (h as f64 / w as f64).clamp(0.35, 3.0);
                let t0 = Instant::now();
                s.paint(cr, w as f64, h as f64);
                let ms = t0.elapsed().as_secs_f64() * 1000.0;
                if ms > s.worst_ms {
                    s.worst_ms = ms;
                }
                s.frames += 1;
            }
        });

        // Wakes at 16 ms but only repaints on the effect's own cadence (see
        // `frame_interval`), and never while the window is unmapped, so a
        // hidden window costs nothing. dt is clamped so returning from the
        // background never teleports particles.
        let (st2, area2) = (state.clone(), area.clone());
        let ser2 = Rc::new(std::cell::Cell::new(0u32));
        let serial = ser2.clone();
        let hooks = Rc::new(RefCell::new(Vec::<Rc<dyn Fn()>>::new()));
        let hooks2 = hooks.clone();
        glib::timeout_add_local(std::time::Duration::from_millis(16), move || {
            let mut s = st2.borrow_mut();
            if s.effect == Effect::None || !area2.is_mapped() {
                s.last = Instant::now();
                return glib::ControlFlow::Continue;
            }
            if !s.animated {
                // "Reduce motion": draw the field once, then hold it still.
                if !s.seeded {
                    s.seed();
                    area2.queue_draw();
                    ser2.set(ser2.get().wrapping_add(1));
                }
                s.last = Instant::now();
                return glib::ControlFlow::Continue;
            }
            let now = Instant::now();
            let elapsed = now.duration_since(s.last).as_millis() as u32;
            if elapsed < s.frame_interval() {
                return glib::ControlFlow::Continue;
            }
            let dt = (elapsed as f64 / 1000.0).clamp(0.0, 0.25);
            s.last = now;
            if !s.seeded {
                s.seed();
            }
            s.advance(dt);
            ser2.set(ser2.get().wrapping_add(1));
            area2.queue_draw();
            drop(s);
            for h in hooks2.borrow().iter() {
                h();
            }
            glib::ControlFlow::Continue
        });

        let this = Self {
            area,
            state,
            serial,
            mini: Rc::new(RefCell::new(None)),
            hooks,
        };

        // Debug hook: report what the field actually contains and paints, so
        // the animation layer can be verified without a screenshot.
        if std::env::var("WEATHER_TEST_FX_STATS").is_ok() {
            for delay in [1_500, 4_000] {
                let fx = this.clone();
                glib::timeout_add_local_once(std::time::Duration::from_millis(delay), move || {
                    fx.dump_stats();
                });
            }
        }

        // Preview hook: let `WEATHER_MOON=1 WEATHER_TEST_FX=stars WEATHER_TEST_MOON_PHASE=0.5`
        // light the sky moon with no forecast in hand, for offline previews.
        // (The moon needs both: the phase to hang by, and the `WEATHER_MOON`
        // switch that `paint` puts away by default to be set.)
        if this.state.borrow().forced == Some(Effect::Stars) {
            if let Some(p) = std::env::var("WEATHER_TEST_MOON_PHASE")
                .ok()
                .and_then(|s| s.parse::<f64>().ok())
            {
                this.set_moon(
                    p,
                    0.0,
                    if p <= 0.5 { 0.0 } else { std::f64::consts::PI },
                    45.0,
                );
            }
        }

        this
    }

    /// `WEATHER_TEST_FX_STATS=1`: print the effect, its particle count and
    /// how many pixels it really covers (lit of the sampled area).
    fn dump_stats(&self) {
        let s = self.state.borrow();
        let (w, h) = (400i32, 300i32);
        let mut lit = 0usize;
        if let Ok(mut surf) = gtk::cairo::ImageSurface::create(gtk::cairo::Format::ARgb32, w, h) {
            let stride;
            {
                match gtk::cairo::Context::new(&surf) {
                    Ok(cr) => s.paint(&cr, w as f64, h as f64),
                    Err(_) => return,
                }
                stride = surf.stride() as usize;
            }
            if let Ok(data) = surf.data() {
                for y in 0..h as usize {
                    for x in 0..w as usize {
                        if data[y * stride + x * 4 + 3] > 4 {
                            lit += 1;
                        }
                    }
                }
            }
        }
        eprintln!(
            "[fx] {:?} particles={} seeded={} animated={} mapped={} t={:.2} wind={:+.2} lit={}/{} worst={:.1}ms frames={}",
            s.effect,
            s.particles.len(),
            s.seeded,
            s.animated,
            self.area.is_mapped(),
            s.t,
            s.wind_now(),
            lit,
            (w * h) as usize,
            s.worst_ms,
            s.frames
        );
    }

    /// Switch the animation for the given weather condition (or the
    /// WEATHER_TEST_FX override). `intensity` says how hard the precipitation
    /// is falling — 0.1 for drizzle, 1.0 for a cloudburst — and is ignored by
    /// the fields that do not fall.
    pub fn set_sky(&self, theme: Theme, intensity: f64) {
        let want = match self.state.borrow().forced {
            Some(f) => f,
            None => Effect::for_theme(theme),
        };
        let intensity = intensity.clamp(0.0, 1.0);
        let mut s = self.state.borrow_mut();
        s.animated = FxState::animations_enabled();
        s.night = matches!(
            theme,
            Theme::ClearNight | Theme::CloudyNight | Theme::RainNight | Theme::SnowNight
        );
        // re-seeding shuffles the field, so only do it when the rain really
        // changed character rather than by a whisker
        let reshuffle = (intensity - s.intensity).abs() >= 0.15;
        if s.effect != want || (reshuffle && want != Effect::None) {
            s.effect = want;
            s.intensity = intensity;
            s.seeded = false;
            s.flash = 0.0;
            s.bolt.clear();
            s.next_flash = s.t + s.rng.range(3.0, 8.0);
            self.area.queue_draw();
            self.serial.set(self.serial.get().wrapping_add(1));
        }
    }

    /// The city's own wind: km/h and the meteorological degrees it comes
    /// *from*. Nothing is re-seeded — the field eases to the new lean — so the
    /// hourly refresh turns the sky over instead of restarting it. One vector
    /// drives the whole sky: the rain leans with it, and so will the clouds
    /// and the snow.
    pub fn set_wind(&self, speed_kmh: f64, direction_deg: f64) {
        let want = wind_lateral(speed_kmh, direction_deg);
        let mut s = self.state.borrow_mut();
        if (s.wind_target - want).abs() < 0.02 {
            return;
        }
        s.wind_target = want;
        if std::env::var("WEATHER_TEST_FX_STATS").is_ok() {
            eprintln!(
                "[fx] wind {:.0} km/h from {:.0}° -> lateral {:+.2}",
                speed_kmh, direction_deg, want
            );
        }
        drop(s);
        // A still field (Reduce motion) never repaints by itself, and a wind
        // the window cannot show is a wind nobody sees.
        self.area.queue_draw();
        self.serial.set(self.serial.get().wrapping_add(1));
    }

    /// Which place this sky is the sky *of*. Seeds the field from the
    /// coordinates: no two cities wear the same rain, and coming back to a
    /// city brings its own weather back with it rather than a new shuffle.
    pub fn set_location(&self, latitude: f64, longitude: f64) {
        // Quantised, because a re-fetch of the same city must not reshuffle
        // the sky; 1e-4° is about eleven metres.
        let key = (((latitude * 1e4) as i64 as u64)
            .wrapping_mul(0x9E37_79B9_7F4A_7C15))
            ^ (((longitude * 1e4) as i64 as u64).rotate_left(32));
        let mut s = self.state.borrow_mut();
        if s.loc_seed == Some(key) {
            return;
        }
        s.loc_seed = Some(key);
        s.rng = Rng::with_seed(key);
        s.gust_seed = (key % 1000) as f64 / 1000.0 * TAU;
        s.seeded = false;
        drop(s);
        self.area.queue_draw();
        self.serial.set(self.serial.get().wrapping_add(1));
    }

    /// Run `f` after each animation frame that actually repainted.
    pub fn add_frame_hook(&self, f: impl Fn() + 'static) {
        self.hooks.borrow_mut().push(Rc::new(f));
    }

    /// Tonight's moon for the night sky: Open-Meteo's lunar phase (0/1 =
    /// new, 0.25 = first quarter, 0.5 = full, >0.5 = waning), the angle the
    /// maria hang at, the angle of the sun that the terminator turns to and
    /// the moon's altitude above this city's horizon — all four from
    /// `window::moon_geometry`. The field decides on its own when to show
    /// it: clear nights in full, a faint ghost behind night clouds, and not
    /// at all when it is raining, snowing, thundering, foggy, daylight, or
    /// simply below the horizon (the moon card still shows the phase).
    pub fn set_moon(&self, phase: f64, tilt: f64, sun: f64, altitude: f64) {
        let phase = phase.rem_euclid(1.0);
        let mut s = self.state.borrow_mut();
        if altitude <= 0.0 {
            // The moon is under. A crescent that has already set, or has
            // not risen yet, is not in tonight's sky — painting it anyway
            // was the old celestial-pole model's other tell.
            if s.moon.take().is_some() {
                drop(s);
                self.area.queue_draw();
                self.serial.set(self.serial.get().wrapping_add(1));
            }
            return;
        }
        if let Some(m) = &s.moon {
            // The same night at the same hour (an hourly refetch of a still
            // moon) — keep the cached disc, paint nothing new.
            if (m.phase - phase).abs() < 0.004
                && (m.tilt - tilt).abs() < 0.01
                && (m.sun - sun).abs() < 0.01
            {
                return;
            }
        }
        let Some(tex) = crate::window::moon_texture() else {
            return;
        };
        s.moon = Some(SkyMoon {
            tex: soften_moon(tex),
            phase,
            tilt,
            sun,
            disc: RefCell::new(None),
        });
        drop(s);
        self.area.queue_draw();
        self.serial.set(self.serial.get().wrapping_add(1));
    }

    /// A heavily downscaled copy of the current frame — the diffused
    /// backdrop that frosted-glass cards paint behind their content. Cached
    /// per (serial, window size); `None` when no effect is painted, so
    /// callers can cheaply skip the whole frost path on clear nights.
    pub fn mini(&self) -> Option<gtk::cairo::ImageSurface> {
        use gtk::cairo::{Context, Format, ImageSurface};
        let (aw, ah) = (self.area.width(), self.area.height());
        if aw < 60 || ah < 60 {
            return None;
        }
        let serial = self.serial.get();
        {
            let cache = self.mini.borrow();
            if let Some((surf, s, w, h)) = cache.as_ref() {
                if *s == serial && *w == aw && *h == ah {
                    return Some(surf.clone());
                }
            }
        }
        let st = self.state.borrow();
        if st.effect == Effect::None || st.particles.is_empty() {
            return None;
        }
        // One pixel per ~6 screen pixels: upscaled with a blur on top, every
        // rain streak becomes a soft cloud of light — a frosted pane.
        let mw = (aw / 6).clamp(12, 300);
        let mh = (ah / 6).clamp(12, 300);
        let surf = ImageSurface::create(Format::ARgb32, mw, mh).ok()?;
        {
            let cr = Context::new(&surf).ok()?;
            let k = mw as f64 / aw as f64;
            let _ = cr.scale(k, k);
            st.paint(&cr, aw as f64, ah as f64);
        }
        surf.flush();
        drop(st);
        *self.mini.borrow_mut() = Some((surf.clone(), serial, aw, ah));
        Some(surf)
    }
}

// ---------------------------------------------------------------------------
// Tests: the animation must keep moving, and keep doing it cheaply.
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;

    fn state(effect: Effect) -> FxState {
        FxState {
            effect,
            forced: None,
            particles: Vec::new(),
            rng: Rng::new(),
            t: 0.0,
            last: Instant::now(),
            seeded: false,
            flash: 0.0,
            next_flash: 5.0,
            bolt: Vec::new(),
            puff: make_puff(),
            streak: make_streak(),
            wind: 0.0,
            wind_target: 0.0,
            gust_seed: 0.0,
            loc_seed: None,
            aspect: 1.6,
            worst_ms: 0.0,
            frames: 0,
            intensity: 1.0,
            animated: true,
            moon: None,
            night: false,
        }
    }

    /// The night-sky moon: visible on clear nights, a ghost behind night
    /// clouds, and gone for daytime clouds, storms and new moons.
    #[test]
    fn the_moon_only_wears_the_night_sky() {
        use gtk::cairo::{Context, Format, ImageSurface};
        // The sky's moon is put away by default — hang it for the test.
        std::env::set_var("WEATHER_MOON", "1");
        fn moon(effect: Effect, night: bool, phase: f64) -> FxState {
            let mut s = state(effect);
            s.night = night;
            let tex = ImageSurface::create(Format::ARgb32, 8, 8).unwrap();
            {
                let c = Context::new(&tex).unwrap();
                c.set_source_rgb(1.0, 1.0, 1.0);
                let _ = c.paint();
            }
            tex.flush();
            s.moon = Some(SkyMoon {
                tex,
                phase,
                tilt: 0.0,
                sun: 0.0,
                disc: RefCell::new(None),
            });
            s
        }
        // Where the disc lands at this window size, and how bright it must
        // be. The field is left unseeded on purpose: only the moon should
        // paint, so every lit pixel here is moonlight.
        let box_lit = |s: &FxState, alpha_min: u8| -> usize {
            let mut surf = ImageSurface::create(Format::ARgb32, 400, 300).unwrap();
            {
                let cr = Context::new(&surf).unwrap();
                s.paint(&cr, 400.0, 300.0);
            }
            surf.flush();
            let stride = surf.stride() as usize;
            let data = surf.data().unwrap();
            let mut lit = 0;
            for y in 38..88 {
                for x in 305..355 {
                    if data[y * stride + x * 4 + 3] >= alpha_min {
                        lit += 1;
                    }
                }
            }
            lit
        };
        // clear night, full moon: a fat bright disc
        let s = moon(Effect::Stars, true, 0.5);
        assert!(box_lit(&s, 140) > 300, "full moon should light up the corner");
        // the same moon behind daytime clouds: nothing
        let s = moon(Effect::Clouds, false, 0.5);
        assert_eq!(box_lit(&s, 140), 0, "daylight hides the moon");
        // behind night clouds: a ghost, faint but present
        let s = moon(Effect::Clouds, true, 0.5);
        assert!(box_lit(&s, 60) > 100, "night clouds keep a lunar ghost");
        // a storm puts it away entirely
        let s = moon(Effect::Rain, true, 0.5);
        assert_eq!(box_lit(&s, 140), 0, "rain hides the moon");
        // a new moon is not a grey disc: it is nothing at all
        let s = moon(Effect::Stars, true, 0.02);
        assert_eq!(box_lit(&s, 40), 0, "new moons do not show");
    }

    /// The night side is shaded, not cut away: opaque enough that a star
    /// behind the moon stays behind the moon, and dark enough to read as
    /// night — while the sunlit side stays bright.
    #[test]
    fn the_night_side_blocks_the_stars() {
        use gtk::cairo::{Context, Format, ImageSurface};
        let mut s = state(Effect::Stars);
        s.night = true;
        let tex = ImageSurface::create(Format::ARgb32, 8, 8).unwrap();
        {
            let c = Context::new(&tex).unwrap();
            c.set_source_rgb(1.0, 1.0, 1.0);
            let _ = c.paint();
        }
        tex.flush();
        // first quarter (right side lit), no tilt: predictable samples
        s.moon = Some(SkyMoon {
            tex,
            phase: 0.25,
            tilt: 0.0,
            sun: 0.0, // +x on the sun: the right side is lit
            disc: RefCell::new(None),
        });
        let mut surf = ImageSurface::create(Format::ARgb32, 400, 300).unwrap();
        {
            let cr = Context::new(&surf).unwrap();
            s.paint(&cr, 400.0, 300.0);
        }
        surf.flush();
        let stride = surf.stride() as usize;
        let d = surf.data().unwrap();
        let px = |x: usize, y: usize, c: usize| -> u32 { d[y * stride + x * 4 + c] as u32 };
        // disc: centre (328, 61), r 22. ARgb32 stores B,G,R,A on little-endian.
        let lit = px(339, 61, 1); // sunlit side, green channel
        let night_a = px(317, 61, 3); // night side, alpha
        let night_b = px(317, 61, 0); // night side, blue
        let night_r = px(317, 61, 2); // night side, red
        assert!(lit > 120, "lit terrain stays bright: {lit}");
        assert!(
            night_a >= 245,
            "the night side must hide stars behind it: alpha {night_a}"
        );
        // earthshine: a dim blue-grey slate — dark, but not a black crescent
        assert!(night_b < 110, "the night side stays dim: {night_b}");
        assert!(
            night_b > night_r + 12 && night_r > 20,
            "the night side carries earthshine, not black: {night_r}/{night_b}"
        );
    }

    /// The sky moon is spot-metered down: the photo's brutal crater contrast
    /// must flatten to a soft silver disc's gentle mottling, but the mottling
    /// must survive — a flat grey coin would be wrong too.
    #[test]
    fn the_sky_moon_is_spot_metered_down() {
        use gtk::cairo::{Context, Format, ImageSurface};
        let tex = ImageSurface::create(Format::ARgb32, 2, 1).unwrap();
        {
            let cr = Context::new(&tex).unwrap();
            cr.set_source_rgb(20.0 / 255.0, 20.0 / 255.0, 20.0 / 255.0);
            let _ = cr.paint(); // a dark mare
            cr.set_source_rgb(250.0 / 255.0, 250.0 / 255.0, 250.0 / 255.0);
            cr.rectangle(1.0, 0.0, 1.0, 1.0);
            let _ = cr.fill(); // a bright highland
        }
        tex.flush();
        let mut soft = soften_moon(tex);
        let d = soft.data().unwrap().to_vec();
        let (mare, high) = (d[0] as i32, d[4] as i32);
        assert!(high - mare < 110, "craters should soften: {mare}->{high}");
        assert!(mare > 90 && high > 150, "the disc must stay silver: {mare}/{high}");
        assert!(high > mare, "mottling survives: {mare} vs {high}");
        assert_eq!(d[3], 255, "the disc stays opaque");
    }

    /// A field that quietly stops moving is a cheap but invisible regression.
    #[test]
    fn drifting_effects_actually_drift() {
        for effect in [Effect::Rain, Effect::Snow, Effect::Clouds, Effect::Fog] {
            let mut s = state(effect);
            s.seed();
            assert!(!s.particles.is_empty(), "{effect:?} should have particles");
            let before: Vec<f64> = s.particles.iter().map(|p| p.x + p.y).collect();
            for _ in 0..30 {
                s.advance(0.033);
            }
            let moved = s
                .particles
                .iter()
                .zip(&before)
                .filter(|(p, b)| (p.x + p.y - *b).abs() > 1e-9)
                .count();
            assert!(
                moved > s.particles.len() / 2,
                "{effect:?}: only {moved} of {} particles moved",
                s.particles.len()
            );
        }
    }

    /// Recycled precipitation must come back over the window instead of
    /// drifting away for good.
    #[test]
    fn precipitation_recycles_into_view() {
        let mut s = state(Effect::Rain);
        s.seed();
        for _ in 0..600 {
            s.advance(0.033);
        }
        assert!(
            s.particles.iter().all(|p| p.y < 1.1),
            "rain escaped the window"
        );
        assert!(
            s.particles.iter().any(|p| p.y > 0.5),
            "rain all stacked up above the top edge"
        );
    }

    #[test]
    fn thunder_strikes_and_fades() {
        let mut s = state(Effect::Thunder);
        s.seed();
        let mut fired = false;
        for _ in 0..600 {
            s.advance(0.05); // up to 30 s of simulated sky
            if !s.bolt.is_empty() {
                fired = true;
                break;
            }
        }
        assert!(fired, "no bolt within 30 s");
        assert!(s.flash > 0.0, "the strike should leave a flash");
        for _ in 0..20 {
            s.advance(0.05);
        }
        assert_eq!(s.flash, 0.0, "the flash must fade out, not stick");
    }

    /// Clouds and fog blit a cached puff instead of evaluating a gradient per
    /// pixel; a failing blit would leave the sky blank with no error.
    #[test]
    fn puff_blits_onto_the_target() {
        use gtk::cairo::{Context, Format, ImageSurface};
        let mut target = ImageSurface::create(Format::ARgb32, 64, 64).unwrap();
        {
            let cr = Context::new(&target).unwrap();
            state(Effect::Clouds).paint_blob(&cr, 32.0, 32.0, 26.0, 1.0);
        }
        let stride = target.stride() as usize;
        let data = target.data().unwrap();
        let alpha = |x: usize, y: usize| data[y * stride + x * 4 + 3];
        assert!(alpha(32, 32) > 120, "puff core too faint: {}", alpha(32, 32));
        assert_eq!(alpha(1, 1), 0, "the puff must not bleed into the corner");
    }

    /// Fraction of a small canvas an effect actually paints.
    fn lit_fraction(s: &FxState, w: i32, h: i32) -> f64 {
        let mut surf = gtk::cairo::ImageSurface::create(gtk::cairo::Format::ARgb32, w, h).unwrap();
        {
            let cr = gtk::cairo::Context::new(&surf).unwrap();
            s.paint(&cr, w as f64, h as f64);
        }
        let stride = surf.stride() as usize;
        let data = surf.data().unwrap();
        let mut lit = 0usize;
        for y in 0..h as usize {
            for x in 0..w as usize {
                if data[y * stride + x * 4 + 3] > 4 {
                    lit += 1;
                }
            }
        }
        lit as f64 / (w * h) as f64
    }

    /// The regression this guards: rain and snow used to cover well under 1%
    /// of the window at a quarter alpha, so they were invisible on screen even
    /// while the animation happily ran. An effect nobody can see is a bug.
    #[test]
    fn every_effect_is_visible() {
        for effect in [
            Effect::Stars,
            Effect::Clouds,
            Effect::Rain,
            Effect::Thunder,
            Effect::Snow,
            Effect::Fog,
        ] {
            let mut s = state(effect);
            s.seed();
            let lit = lit_fraction(&s, 400, 300);
            assert!(
                lit > 0.005,
                "{effect:?} paints only {:.3}% of the window",
                lit * 100.0
            );
        }
    }

    /// Heavier than the background field, and thick enough to read as water.
    #[test]
    fn rain_paints_more_than_specks() {
        let mut s = state(Effect::Rain);
        s.seed();
        assert!(s.particles.len() >= 200, "rain should be a downpour");
        assert!(
            s.particles.iter().any(|p| p.drift > 1.5 && p.alpha > 0.3),
            "rain needs near-window streaks with some weight to them"
        );
        assert!(lit_fraction(&s, 400, 300) > 0.01, "rain is too faint");
    }

    /// Thinning the field for drizzle must not thin it into nothing.
    #[test]
    fn light_drizzle_is_still_rain() {
        let mut s = state(Effect::Rain);
        s.intensity = 0.1;
        s.seed();
        let mut downpour = state(Effect::Rain);
        downpour.seed();
        let heavy = lit_fraction(&downpour, 400, 300);
        let drizzle = lit_fraction(&s, 400, 300);
        assert!(
            drizzle < heavy * 0.8,
            "drizzle ({drizzle:.4}) should be lighter than a downpour ({heavy:.4})"
        );
        assert!(
            drizzle > 0.005,
            "drizzle paints only {:.3}% of the window",
            drizzle * 100.0
        );
    }

    /// Cost contract: nearly-static effects repaint far less often than
    /// falling precipitation, and an idle field never repaints at all.
    #[test]
    fn frame_cadence_matches_motion() {
        assert!(frame_interval(Effect::Stars) > frame_interval(Effect::Rain));
        assert!(frame_interval(Effect::Clouds) > frame_interval(Effect::Rain));
        assert!(frame_interval(Effect::Fog) > frame_interval(Effect::Snow));
        assert_eq!(frame_interval(Effect::None), u32::MAX);
    }

    /// The card's night side is a veil, not a blackout: laid over a bright
    /// texture it must stay blue-silver (the maria still visible), never
    /// the black crescent that made the disc read as a hole.
    /// The near side of the moon never flips: a waning moon keeps its
    /// geography and simply loses the other half of its light. This
    /// regression test draws a fake mare into the top-left of the texture
    /// and demands it stays top-left — at full and at a waning gibbous —
    /// with the shadow, not the maria, changing sides.
    #[test]
    fn the_moon_never_shows_its_far_side() {
        use gtk::cairo::{Context, Format, ImageSurface};
        let s = state(Effect::Stars);
        let tex = ImageSurface::create(Format::ARgb32, 20, 20).unwrap();
        {
            let c = Context::new(&tex).unwrap();
            c.set_source_rgb(1.0, 1.0, 1.0);
            let _ = c.paint();
            c.set_source_rgb(0.1, 0.1, 0.1);
            let _ = c.rectangle(0.0, 0.0, 9.0, 9.0); // a Mare Imbrium stand-in
            let _ = c.fill();
        }
        tex.flush();
        // disc r 30 → surface 66², centre 33; texture maps onto [3, 63]
        let disc = |phase: f64| {
            let m = SkyMoon {
                tex: tex.clone(),
                phase,
                tilt: 0.0,
                // the waxing side (+x) faces the sun; waning turns it left
                sun: if phase <= 0.5 {
                    0.0
                } else {
                    std::f64::consts::PI
                },
                disc: RefCell::new(None),
            };
            let surf = s.moon_disc(&m, 30.0);
            let n = surf.width();
            // bake onto black: the cached disc holds another Rust handle,
            // and cairo only lends pixel data to the unique one
            let mut bg = ImageSurface::create(Format::ARgb32, n, n).unwrap();
            {
                let cr = Context::new(&bg).unwrap();
                cr.set_source_rgb(0.0, 0.0, 0.0);
                let _ = cr.paint();
                let _ = cr.set_source_surface(&surf, 0.0, 0.0);
                let _ = cr.paint();
            }
            bg.flush();
            let stride = bg.stride() as usize;
            let d = bg.data().unwrap().to_vec();
            move |x: i32, y: i32| -> (u32, u32, u32) {
                let i = (y as usize) * stride + (x as usize) * 4;
                (d[i + 2] as u32, d[i + 1] as u32, d[i + 0] as u32) // R,G,B
            }
        };
        // full moon: the mare sits top left, highlands top right
        let px = disc(0.5);
        let (mare, _, _) = px(18, 18);
        let (high, _, _) = px(48, 18);
        assert!(
            high > mare + 90,
            "the mare must sit top left, north up: {mare} vs {high}"
        );
        // waning third quarter: the shadow takes the right side, but the
        // mare — now on the lit side — is still exactly where it was
        let px = disc(0.75);
        let (mare, _, _) = px(18, 18);
        let (lit, _, _) = px(18, 48);
        let (sh_r, _, sh_b) = px(48, 48);
        assert!(mare < 80 && lit > 140, "lit side keeps its geography: {mare}/{lit}");
        assert!(
            sh_r < 90 && sh_b < 110,
            "the right side, not the maria, is in shadow: {sh_r}/{sh_b}"
        );
    }

    #[test]
    fn the_card_veil_lets_the_moon_show_through() {
        use gtk::cairo::{Context, Format, ImageSurface};
        let mut surf = ImageSurface::create(Format::ARgb32, 100, 100).unwrap();
        {
            let cr = Context::new(&surf).unwrap();
            cr.set_source_rgb(1.0, 1.0, 1.0); // the lit texture
            let _ = cr.paint();
            cr.translate(50.0, 50.0);
            crate::window::shade_night_side(&cr, 45.0, 0.0, (0.05, 0.08, 0.16), 0.62);
        }
        surf.flush();
        let stride = surf.stride() as usize;
        let d = surf.data().unwrap();
        let px = |x: usize, y: usize, c: usize| -> u32 { d[y * stride + x * 4 + c] as u32 };
        // dark side of the terminator (terminator is vertical at e = 0);
        // ARgb32 stores B,G,R,A on little-endian
        let (r, g, b) = (px(15, 50, 2), px(15, 50, 1), px(15, 50, 0));
        assert!(b > 90, "the veiled side stays moon-bright, not black: {b}");
        assert!(b > r + 12 && g > r, "and it dims towards midnight blue: {r}/{g}/{b}");
        // the lit side is untouched
        assert_eq!((px(85, 50, 0), px(85, 50, 1), px(85, 50, 2)), (255, 255, 255));
    }


    // -- depth and wind: the maths the whole field is built from ----------

    /// Depth has to be monotonic and bounded: a far drop that came out bigger
    /// or brighter than a near one would put the sky inside out, and a
    /// multiplier that wandered far from 1 would turn subtlety into a cartoon.
    #[test]
    fn near_things_are_bigger_than_far_ones() {
        assert!(depth(0.0) > depth(0.5) && depth(0.5) > depth(1.0));
        assert!((depth(0.5) - 1.0).abs() < 0.02, "mid-depth is the base size");
        assert_eq!(depth(-1.0), depth(0.0), "clamped, not extrapolated");
        assert_eq!(depth(3.0), depth(1.0));
        assert!(depth(0.0) < 1.3 && depth(1.0) > 0.7, "never a caricature");
    }

    /// The wind is a *lateral* push, and the degrees say where it comes from:
    /// an easterly drives the sky left, a westerly right, a northerly straight
    /// down the window, and a calm day leaves the rain vertical. Getting the
    /// sign wrong here is the difference between rain and rain-on-the-wrong-side.
    #[test]
    fn the_wind_pushes_the_way_it_blows() {
        assert!(wind_lateral(20.0, 90.0) < -0.3, "an easterly pushes left");
        assert!(wind_lateral(20.0, 270.0) > 0.3, "a westerly pushes right");
        assert!(wind_lateral(20.0, 0.0).abs() < 1e-9, "a northerly falls straight");
        assert_eq!(wind_lateral(0.0, 210.0), 0.0, "calm is calm");
        assert!(wind_lateral(400.0, 90.0) >= -1.0, "saturated, not silly");
        assert!(
            (wind_lateral(60.0, 90.0) - wind_lateral(45.0, 90.0)).abs() < 1e-9,
            "a gale is as hard a push as a gale"
        );
    }

    /// Streaks converge upwards, the wind leans the whole field as one, and it
    /// is allowed to tilt the rain but never to lay it down.
    #[test]
    fn rain_converges_and_the_wind_leans_it_as_one() {
        assert!(
            rain_lean(0.5, 0.5, 0.0).abs() < 1e-9,
            "the middle of a calm sky stays vertical"
        );
        assert!(rain_lean(0.05, 0.6, 0.0) < 0.0, "left of centre tips left");
        assert!(rain_lean(0.95, 0.6, 0.0) > 0.0, "right of centre tips right");
        // Barely changes on the way down: the vanishing point is well above the
        // window, so the field diverges a little rather than fanning out.
        let (a, b) = (rain_lean(0.05, 0.05, 0.0), rain_lean(0.05, 0.95, 0.0));
        assert!((a - b).abs() < 0.05, "the sky does not fan out: {a} vs {b}");
        // A gale to the right leans every streak right, everywhere, bounded.
        for x in [0.0, 0.3, 0.7, 1.0] {
            for y in [0.0, 0.5, 1.0] {
                let l = rain_lean(x, y, 1.0);
                assert!(l > 0.05 && l <= 0.30, "bounded and with a will: {l}");
            }
        }
        assert!(
            rain_lean(0.5, 0.5, 1.0) <= MAX_LEAN + 1e-9,
            "the wind may lean the rain, not flatten it"
        );
    }

    /// A gust bounded by ±1 by construction, that actually goes somewhere, and
    /// that is slow enough to read as the sky breathing rather than shaking.
    #[test]
    fn gusts_are_bounded_and_slow() {
        let (mut lo, mut hi) = (1.0f64, -1.0f64);
        for i in 0..4_000 {
            let v = gust(i as f64 * 0.1, 2.7);
            assert!(v >= -1.0 && v <= 1.0, "gust out of range: {v}");
            lo = lo.min(v);
            hi = hi.max(v);
        }
        assert!(lo < -0.4 && hi > 0.4, "a gust that goes nowhere: {lo}..{hi}");
        let (a, b) = (gust(30.0, 2.7), gust(31.0, 2.7));
        assert!((a - b).abs() < 0.35, "gusts have to be slow: {a} vs {b}");
    }

    /// The pre-blurred streak is a sprite, not a live blur: a solid soft core,
    /// frayed at both ends, nothing at the tile's edge, and brighter at the
    /// leading edge of the fall. A blank sprite would paint the nearest drops
    /// as nothing at all, quietly.
    #[test]
    fn the_streak_sprite_is_soft_and_frayed() {
        let mut surf = make_streak();
        surf.flush();
        let (w, h) = (surf.width() as usize, surf.height() as usize);
        let stride = surf.stride() as usize;
        let d = surf.data().unwrap();
        let a = |x: usize, y: usize| d[y * stride + x * 4 + 3] as u32;
        let mid = h / 2;
        assert!(a(w / 2, mid) > 180, "core must be solid: {}", a(w / 2, mid));
        assert!(a(0, mid) < 24, "soft across, never a hard edge: {}", a(0, mid));
        assert!(a(w / 2, 0) < 24, "frayed at the top");
        assert!(a(w / 2, h - 1) < 24, "frayed at the bottom");
        assert!(
            a(w / 2, mid + mid / 3) > a(w / 2, mid / 3),
            "the leading edge of a falling drop leads"
        );
    }

    /// The wind the forecast reports has to reach the field, and reach it
    /// slowly: an hourly refresh that snapped every streak to a new angle at
    /// once would be a visible glitch, not a change of weather.
    #[test]
    fn the_field_eases_to_the_wind() {
        let mut s = state(Effect::Rain);
        s.seed();
        s.wind_target = 0.9;
        for _ in 0..10 {
            s.advance(0.05); // half a second
        }
        assert!(s.wind > 0.05, "the field starts to turn");
        assert!(s.wind < 0.3, "but never snaps: {}", s.wind);
        for _ in 0..150 {
            s.advance(0.05); // eight seconds more
        }
        assert!(
            (s.wind - 0.9).abs() < 0.15,
            "and gets there in the end: {}",
            s.wind
        );
    }

    /// The regression this whole change is about: a streak has to point the way
    /// it travels. Before, every streak was drawn at a fixed 0.16 slant while
    /// the particle itself fell almost straight down, so the field was a
    /// drawing of rain rather than rain coming at you.
    #[test]
    fn rain_falls_the_way_it_is_drawn() {
        let mut s = state(Effect::Rain);
        s.seed();
        s.wind = 0.9; // straight to the point: a hard wind to the right
        let was: Vec<f64> = s.particles.iter().map(|p| p.x).collect();
        // Short enough that no drop recycles at the bottom edge, so nothing is
        // counted that was teleported to the other side of the window.
        for _ in 0..6 {
            s.advance(0.005);
        }
        let drift: f64 = s
            .particles
            .iter()
            .zip(&was)
            .map(|(p, w)| p.x - w)
            .sum::<f64>()
            / s.particles.len() as f64;
        assert!(
            drift > 0.003,
            "a wind to the right must carry every drop right: {drift}"
        );
        // And the streak's drawn slope is the same number the motion used.
        let lean = rain_lean(0.5, 0.5, s.wind_now());
        assert!(lean > 0.1 && lean <= 0.3, "drawn the way it fell: {lean}");
    }

    /// Coverage floor, measured in this harness: the old rain — fixed 0.16
    /// slant, no depth, no blur — covered 2135 of a 400x300 sample, and the
    /// field with depth in it covers 2205. Depth and blur may make rain read
    /// better; they may not make it fainter than what they replaced.
    #[test]
    fn rain_keeps_the_coverage_it_had() {
        let mut s = state(Effect::Rain);
        s.seed();
        let lit = lit_fraction(&s, 400, 300) * 120_000.0;
        assert!(
            lit > 2_100.0,
            "the rain this replaced covered 2135 lit pixels, now {lit:.0}"
        );
    }
}
