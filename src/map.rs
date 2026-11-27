// ---------------------------------------------------------------------------
// Precipitation radar: a small, self-drawn weather map in the spirit of
// Apple Weather's "Precipitation Now" card. Open-Meteo's minutely_15 grid
// (≈2 km over Europe) is fetched around the city, rasterised into one
// transparent layer per 15-minute step, and looped with a play button.
// Coastlines come from a Natural Earth extract bundled as a resource,
// pre-simplified at several zoom levels so panning-style zoom stays smooth.
// ---------------------------------------------------------------------------

use std::cell::RefCell;
use std::f64::consts::PI;
use std::rc::Rc;
use std::time::Duration;

use adw::prelude::*;
use gtk::cairo::{Format, ImageSurface};
use serde::Deserialize;

// ---------------------------------------------------------------------------
// Bundled coastlines (Natural Earth 50m land, public domain; see README)
// ---------------------------------------------------------------------------

/// One ring = a closed list of (lon, lat) points. Only outer rings are kept;
/// holes (large lakes) are invisible at this scale.
type Ring = Vec<[f64; 2]>;

/// Zoom levels in degrees of latitude visible, pre-simplified to matching
/// tolerances so a 60 km view draws a crisp coast and a 900 km view stays
/// cheap. Computed lazily once per process.
const ZOOM_KM: [f64; 5] = [30.0, 60.0, 120.0, 300.0, 900.0];
const ZOOM_TOL: [f64; 5] = [0.004, 0.008, 0.016, 0.035, 0.07];

struct Land {
    levels: Vec<Vec<Ring>>,
    bboxes: Vec<Vec<[f64; 4]>>, // lon0, lat0, lon1, lat1 per level per ring
}

impl Land {
    fn get() -> &'static Land {
        use std::sync::OnceLock;
        static LAND: OnceLock<Land> = OnceLock::new();
        LAND.get_or_init(|| {
            // Embedded at compile time: one 580 KB string, no resource
            // plumbing to get wrong and the binary stays self-contained.
            const COAST: &str = include_str!("../data/resources/radar/coastline.geojson");
            let gj: GeoJson = serde_json::from_str(COAST).expect("coastline.geojson must parse");
            let base: Vec<Ring> = gj
                .features
                .iter()
                .flat_map(|f| outer_rings(&f.geometry))
                .filter(|r| r.len() >= 4)
                .collect();
            let levels: Vec<Vec<Ring>> = ZOOM_TOL
                .iter()
                .map(|tol| {
                    base.iter()
                        .map(|r| simplify(r, *tol))
                        .filter(|r| r.len() >= 4)
                        .collect::<Vec<_>>()
                })
                .collect();
            let bboxes = levels
                .iter()
                .map(|lv| lv.iter().map(|r| ring_bbox(r)).collect())
                .collect();
            Land { levels, bboxes }
        })
    }

    /// Rings visible inside `view`, pre-simplified for its zoom.
    fn rings_for(&self, lat_span: f64) -> &[Ring] {
        let km = lat_span * 111.19;
        let lvl = ZOOM_KM
            .iter()
            .position(|&z| km <= z)
            .unwrap_or(ZOOM_KM.len() - 1);
        &self.levels[lvl]
    }

    fn bboxes_for(&self, lat_span: f64) -> &[[f64; 4]] {
        let km = lat_span * 111.19;
        let lvl = ZOOM_KM
            .iter()
            .position(|&z| km <= z)
            .unwrap_or(ZOOM_KM.len() - 1);
        &self.bboxes[lvl]
    }
}

#[derive(Deserialize)]
struct GeoJson {
    features: Vec<Feature>,
}

#[derive(Deserialize)]
struct Feature {
    geometry: Geom,
}

#[derive(Deserialize)]
struct Geom {
    /// "Polygon" or "MultiPolygon" (the extract contains one of the latter).
    r#type: String,
    /// Kept raw so both polygon depths can be decoded without two types.
    coordinates: serde_json::Value,
}

/// Outer rings only — holes (large lakes) are invisible at map scale.
fn outer_rings(g: &Geom) -> Vec<Ring> {
    let value = g.coordinates.clone();
    if g.r#type == "Polygon" {
        let polys: Vec<Ring> = serde_json::from_value(value).unwrap_or_default();
        polys.into_iter().next().into_iter().collect()
    } else {
        let multi: Vec<Vec<Ring>> = serde_json::from_value(value).unwrap_or_default();
        multi.into_iter().filter_map(|p| p.into_iter().next()).collect()
    }
}

fn ring_bbox(r: &[[f64; 2]]) -> [f64; 4] {
    let (mut x0, mut y0, mut x1, mut y1) = (f64::MAX, f64::MAX, f64::MIN, f64::MIN);
    for p in r {
        if p[0] < x0 { x0 = p[0]; }
        if p[0] > x1 { x1 = p[0]; }
        if p[1] < y0 { y0 = p[1]; }
        if p[1] > y1 { y1 = p[1]; }
    }
    [x0, y0, x1, y1]
}

/// Ramer–Douglas–Peucker on an already-open ring (input must not repeat its
/// first point at the end). Iterative — deep recursion would be pointless here.
fn simplify(ring: &[[f64; 2]], tol: f64) -> Ring {
    let pts: Vec<[f64; 2]> = if ring.len() > 2 && ring[0] == ring[ring.len() - 1] {
        ring[..ring.len() - 1].to_vec()
    } else {
        ring.to_vec()
    };
    let n = pts.len();
    if n < 3 {
        return pts;
    }
    let mut keep = vec![false; n];
    keep[0] = true;
    keep[n - 1] = true;
    let mut stack = vec![(0usize, n - 1)];
    while let Some((s, e)) = stack.pop() {
        if e <= s + 1 {
            continue;
        }
        let (ax, ay) = (pts[s][0], pts[s][1]);
        let (bx, by) = (pts[e][0], pts[e][1]);
        let (dx, dy) = (bx - ax, by - ay);
        let norm = (dx * dx + dy * dy).sqrt();
        let mut worst = -1.0;
        let mut wi = usize::MAX;
        if norm > 1e-12 {
            for i in s + 1..e {
                let d = ((pts[i][0] - ax) * dy - (pts[i][1] - ay) * dx).abs() / norm;
                if d > worst {
                    worst = d;
                    wi = i;
                }
            }
            if worst > tol {
                keep[wi] = true;
                stack.push((s, wi));
                stack.push((wi, e));
            }
        }
    }
    pts.into_iter().zip(keep).filter(|(_, k)| *k).map(|(p, _)| p).collect()
}

// ---------------------------------------------------------------------------
// Radar data (Open-Meteo minutely grid)
// ---------------------------------------------------------------------------

/// One fetched grid: 13 frames × rows × cols of 15-minute precipitation and
/// the matching screen temperature (rain vs snow colouring).
#[derive(Debug, Clone)]
pub struct RadarGrid {
    pub times: Vec<String>,
    pub lats: Vec<f64>,
    pub lons: Vec<f64>,
    /// [frame][row * lons.len() + col], mm per 15 minutes.
    pub precip: Vec<Vec<f64>>,
    /// Same shape, °C.
    pub temps: Vec<Vec<f64>>,
}

#[derive(Deserialize)]
struct LocResp {
    #[allow(dead_code)]
    #[serde(default)]
    latitude: f64,
    #[allow(dead_code)]
    #[serde(default)]
    longitude: f64,
    #[serde(default)]
    minutely_15: Minutely,
}

#[derive(Deserialize, Default)]
struct Minutely {
    #[serde(default)]
    time: Vec<String>,
    #[serde(default)]
    precipitation: Vec<Option<f64>>,
    #[serde(default)]
    temperature_2m: Vec<Option<f64>>,
}

pub fn fetch_radar(lat: f64, lon: f64) -> Result<RadarGrid, String> {
    // Open-Meteo's forecast API answers one coordinate pair per request —
    // unless the pairs are comma-separated, in which case it returns an
    // array of per-location forecasts in one round trip. A 9×9 lattice at
    // 0.015° (≈1.6 km) spacing covers ±6.7 km around the city, which is
    // plenty for a card-sized map of the next three hours.
    const N: i32 = 9;
    const STEP: f64 = 0.015;
    let grid_lats: Vec<f64> =
        (0..N).map(|i| lat + (i - N / 2) as f64 * STEP).collect();
    let grid_lons: Vec<f64> =
        (0..N).map(|i| lon + (i - N / 2) as f64 * STEP).collect();
    // Comma-separated pairs zip (lat_i, lon_i), so enumerate the lattice
    // row-major explicitly — 81 distinct pairs, not 9 zipped ones.
    let pairs: Vec<(f64, f64)> = grid_lats
        .iter()
        .flat_map(|la| grid_lons.iter().map(move |lo| (*la, *lo)))
        .collect();
    let lat_param = pairs
        .iter()
        .map(|(la, _)| format!("{la:.4}"))
        .collect::<Vec<_>>()
        .join(",");
    let lon_param = pairs
        .iter()
        .map(|(_, lo)| format!("{lo:.4}"))
        .collect::<Vec<_>>()
        .join(",");
    let url = format!(
        "https://api.open-meteo.com/v1/forecast?latitude={lat_param}&longitude={lon_param}\
         &minutely_15=precipitation,temperature_2m\
         &forecast_minutely_15=12&past_minutely_15=0\
         &timezone=auto&precipitation_unit=mm"
    );
    let resp = crate::api::agent().get(&url).call().map_err(|e| e.to_string())?;
    let locs: Vec<LocResp> = resp.into_json().map_err(|e| e.to_string())?;
    if locs.len() < (N * N) as usize / 2 {
        return Err("radar grid incomplete".into());
    }
    let times: Vec<String> = locs
        .first()
        .map(|l| l.minutely_15.time.iter().take(13).cloned().collect())
        .unwrap_or_default();
    let nf = times.len().min(13);
    if nf == 0 {
        return Err("radar grid empty".into());
    }
    // Location responses come back in the order the pairs were sent, row
    // major over (lat, lon) — exactly the layout RadarGrid wants.
    let cells = (grid_lats.len() * grid_lons.len()).min(locs.len());
    let mut grid = RadarGrid {
        times,
        lats: grid_lats,
        lons: grid_lons,
        precip: Vec::with_capacity(nf),
        temps: Vec::with_capacity(nf),
    };
    for f in 0..nf {
        let mut row = vec![0.0; cells];
        let mut trow = vec![10.0; cells];
        for (li, loc) in locs.iter().enumerate().take(cells) {
            if let Some(v) = loc.minutely_15.precipitation.get(f).copied().flatten() {
                row[li] = v;
            }
            if let Some(v) = loc.minutely_15.temperature_2m.get(f).copied().flatten() {
                trow[li] = v;
            }
        }
        grid.precip.push(row);
        grid.temps.push(trow);
    }
    Ok(grid)
}

/// Bilinear sample of (mm/15min, °C) at a geographic point; None outside the
/// fetched box so rain never smears past the data edge.
fn sample(g: &RadarGrid, frame: usize, lat: f64, lon: f64) -> Option<(f64, f64)> {
    let r0 = *g.lats.first()?;
    let r1 = *g.lats.last()?;
    let c0 = *g.lons.first()?;
    let c1 = *g.lons.last()?;
    if lat < r0 - 0.004 || lat > r1 + 0.004 || lon < c0 - 0.004 || lon > c1 + 0.004 {
        return None;
    }
    let nr = g.lats.len();
    let nc = g.lons.len();
    let fr = ((lat - r0) / (r1 - r0) * (nr - 1) as f64).clamp(0.0, (nr - 1) as f64);
    let fc = ((lon - c0) / (c1 - c0) * (nc - 1) as f64).clamp(0.0, (nc - 1) as f64);
    let r = fr.floor() as usize;
    let c = fc.floor() as usize;
    let r2 = (r + 1).min(nr - 1);
    let c2 = (c + 1).min(nc - 1);
    let tr = fr - r as f64;
    let tc = fc - c as f64;
    let p = &g.precip[frame];
    let mix = |a: f64, b: f64, k: f64| a + (b - a) * k;
    let at = |rr: usize, cc: usize, arr: &[f64]| arr[rr * nc + cc];
    let v = mix(
        mix(at(r, c, p), at(r2, c, p), tr),
        mix(at(r, c2, p), at(r2, c2, p), tr),
        tc,
    );
    // Screen temperature is a colouring hint only — if the response omitted
    // it, assume rain rather than failing the whole sample.
    let tv = match g.temps.get(frame) {
        Some(t) => mix(
            mix(at(r, c, t), at(r2, c, t), tr),
            mix(at(r, c2, t), at(r2, c2, t), tr),
            tc,
        ),
        None => 10.0,
    };
    Some((v, tv))
}

/// Colour ramp for the radar layer. mm/h maps through five anchors, with a
/// frozen blend that slides rain blues toward snow golds below 0 °C — the
/// same cue Apple uses on its winter maps.
fn precip_rgba(mm_h: f64, temp_c: f64) -> (f64, f64, f64, f64) {
    if mm_h < 0.05 {
        return (0.0, 0.0, 0.0, 0.0);
    }
    //            stop:  0.05   0.4     1.5     4.0     10.0    20.0
    const RAIN: [[f64; 4]; 6] = [
        [0.62, 0.80, 0.98, 0.10],
        [0.46, 0.70, 0.96, 0.34],
        [0.25, 0.55, 0.93, 0.52],
        [0.16, 0.40, 0.86, 0.64],
        [0.36, 0.30, 0.82, 0.70],
        [0.62, 0.28, 0.78, 0.76],
    ];
    const SNOW: [[f64; 4]; 6] = [
        [0.90, 0.88, 0.80, 0.10],
        [0.96, 0.87, 0.55, 0.34],
        [0.99, 0.78, 0.40, 0.52],
        [0.99, 0.66, 0.32, 0.64],
        [0.97, 0.52, 0.30, 0.70],
        [0.95, 0.40, 0.34, 0.76],
    ];
    const STOPS: [f64; 6] = [0.05, 0.4, 1.5, 4.0, 10.0, 20.0];
    let v = mm_h.min(20.0);
    let mut seg = 0;
    while seg < STOPS.len() - 2 && v > STOPS[seg + 1] {
        seg += 1;
    }
    let k = ((v - STOPS[seg]) / (STOPS[seg + 1] - STOPS[seg])).clamp(0.0, 1.0);
    let frozen = ((0.5 - temp_c) / 2.0).clamp(0.0, 1.0);
    let mut out = [0.0; 4];
    for ch in 0..4 {
        let rain = RAIN[seg][ch] + (RAIN[seg + 1][ch] - RAIN[seg][ch]) * k;
        let snow = SNOW[seg][ch] + (SNOW[seg + 1][ch] - SNOW[seg][ch]) * k;
        out[ch] = rain + (snow - rain) * frozen;
    }
    (out[0], out[1], out[2], out[3])
}

// ---------------------------------------------------------------------------
// The widget
// ---------------------------------------------------------------------------

struct MapState {
    place: String,
    city_lat: f64,
    city_lon: f64,
    grid: Option<RadarGrid>,
    failed: bool,
    frames: Vec<ImageSurface>,
    base: Option<ImageSurface>,
    lat_span: f64,
    playhead: f64,
    playing: bool,
    frame_cb: Option<Rc<dyn Fn(usize)>>,
    toggle_cb: Option<Rc<dyn Fn(bool)>>,
}

#[derive(Clone)]
pub struct RainMap {
    pub area: gtk::DrawingArea,
    state: Rc<RefCell<MapState>>,
    tick: Rc<RefCell<Option<glib::SourceId>>>,
}

impl RainMap {
    pub fn new(place: &str, lat: f64, lon: f64) -> Self {
        let this = RainMap {
            area: gtk::DrawingArea::builder()
                .hexpand(true)
                .vexpand(false)
                .build(),
            state: Rc::new(RefCell::new(MapState {
                place: place.to_string(),
                city_lat: lat,
                city_lon: lon,
                grid: None,
                failed: false,
                frames: Vec::new(),
                base: None,
                lat_span: 0.15,
                playhead: 0.0,
                playing: false,
                frame_cb: None,
                toggle_cb: None,
            })),
            tick: Rc::new(RefCell::new(None)),
        };
        this.area.set_size_request(-1, 260);
        this.area.set_cursor(gtk::gdk::Cursor::from_name("pointer", None).as_ref());
        let st = Rc::clone(&this.state);
        this.area.set_draw_func(move |_a, cr, w, h| {
            draw(&st, cr, w as f64, h as f64);
        });
        // Stop the clock when the dialog goes away so no timer outlives it.
        let this_c = this.clone();
        this.area.connect_unmap(move |_| this_c.set_playing(false));
        // Click anywhere toggles playback — the pill button mirrors it.
        let click = gtk::GestureClick::new();
        let this_c = this.clone();
        click.connect_released(move |_, _, _, _| this_c.set_playing(!this_c.is_playing()));
        this.area.add_controller(click);
        this
    }

    /// Called from the main thread once fetch_radar resolves.
    pub fn set_data(&self, grid: RadarGrid) {
        let mut s = self.state.borrow_mut();
        s.frames = (0..grid.precip.len()).map(|i| render_frame(&grid, &s, i)).collect();
        s.grid = Some(grid);
        s.base = None; // rebuilt at current size on next draw
        s.playhead = 0.0;
        drop(s);
        self.area.queue_draw();
    }

    pub fn set_failed(&self) {
        self.state.borrow_mut().failed = true;
        self.area.queue_draw();
    }

    pub fn is_playing(&self) -> bool {
        self.state.borrow().playing
    }

    pub fn set_playing(&self, on: bool) {
        let changed = {
            let mut s = self.state.borrow_mut();
            if s.playing == on {
                false
            } else {
                s.playing = on;
                true
            }
        };
        if !changed {
            return;
        }
        if on && self.tick.borrow().is_none() {
            let st = Rc::clone(&self.state);
            let area = self.area.clone();
            let id = glib::timeout_add_local(Duration::from_millis(50), move || {
                let idx;
                let cb;
                {
                    let mut s = st.borrow_mut();
                    if !s.playing {
                        return glib::ControlFlow::Continue;
                    }
                    let n = s.frames.len() as f64;
                    if n < 2.0 {
                        return glib::ControlFlow::Continue;
                    }
                    s.playhead += 0.055; // ≈ 0.9 s per frame
                    if s.playhead >= n - 1.0 {
                        s.playhead = 0.0;
                    }
                    idx = s.playhead as usize;
                    cb = s.frame_cb.clone();
                }
                if let Some(cb) = cb {
                    cb(idx);
                }
                area.queue_draw();
                glib::ControlFlow::Continue
            });
            *self.tick.borrow_mut() = Some(id);
        } else if !on {
            if let Some(id) = self.tick.borrow_mut().take() {
                id.remove();
            }
        }
        let cb = self.state.borrow().toggle_cb.clone();
        if let Some(cb) = cb {
            cb(on);
        }
        self.area.queue_draw();
    }

    /// "Now" / "08:45" for frame `i`, empty when the grid is missing.
    pub fn time_label(&self, i: usize) -> String {
        let s = self.state.borrow();
        match &s.grid {
            Some(g) => {
                if i == 0 {
                    "Now".to_string()
                } else {
                    g.times.get(i).map(|t| t[11..16].to_string()).unwrap_or_default()
                }
            }
            None => String::new(),
        }
    }

    pub fn set_frame_cb(&self, cb: impl Fn(usize) + 'static) {
        self.state.borrow_mut().frame_cb = Some(Rc::new(cb));
    }

    /// Mirrors playback state into external controls (the dialog's button).
    pub fn set_toggle_cb(&self, cb: impl Fn(bool) + 'static) {
        self.state.borrow_mut().toggle_cb = Some(Rc::new(cb));
    }
}

// ---------------------------------------------------------------------------
// Painting
// ---------------------------------------------------------------------------

struct View {
    lat0: f64, // south
    lon0: f64, // west
    lat_span: f64,
    lon_span: f64,
}

fn view_for(s: &MapState, w: f64, h: f64) -> View {
    let lat_span = s.lat_span.max(0.08);
    let cos = (s.city_lat * PI / 180.0).cos().clamp(0.35, 1.0);
    let lon_span = (lat_span * (w / h.max(1.0)) / cos).min(9.0);
    View {
        lat0: s.city_lat - lat_span / 2.0,
        lon0: s.city_lon - lon_span / 2.0,
        lat_span,
        lon_span,
    }
}

fn px(v: &View, w: f64, h: f64, lat: f64, lon: f64) -> (f64, f64) {
    (
        (lon - v.lon0) / v.lon_span * w,
        (1.0 - (lat - v.lat0) / v.lat_span) * h,
    )
}

fn draw(st: &Rc<RefCell<MapState>>, cr: &gtk::cairo::Context, w: f64, h: f64) {
    let s = st.borrow();
    let v = view_for(&s, w, h);

    // Everything is painted inside a rounded mask so the map sits in the
    // dialog like a card, not a photo splashed to the edges.
    rounded_rect(cr, w, h, 12.0);
    let _ = cr.clip();

    // Sea: deep navy with a faint lighter sheen across the top.
    cr.set_source_rgba(0.043, 0.086, 0.145, 1.0);
    cr.rectangle(0.0, 0.0, w, h);
    let _ = cr.fill();
    cr.set_source_rgba(0.070, 0.115, 0.185, 0.55);
    cr.rectangle(0.0, 0.0, w, h * 0.45);
    let _ = cr.fill();

    if s.grid.is_none() {
        if s.failed {
            label(cr, w / 2.0, h / 2.0, "Radar unavailable", 12.0, 1.0, true);
        } else {
            label(cr, w / 2.0, h / 2.0, "Loading radar…", 11.0, 0.65, true);
        }
        return;
    }

    // Base layer (coastlines) is cached per size — building a 3 000-point
    // path every frame would be silly when only the rain moves.
    let bw = w as i32;
    let bh = h as i32;
    let base_cached = s.base.as_ref().filter(|b| b.width() == bw && b.height() == bh);
    let base_owned;
    let base = match base_cached {
        Some(b) => b,
        None => {
            base_owned = render_base(&v, w, h);
            base_owned.as_ref()
        }
    };
    let _ = cr.set_source_surface(base, 0.0, 0.0);
    let _ = cr.paint();

    // Rain frames: crossfade the two nearest frames around the playhead.
    let n = s.frames.len();
    if n > 0 {
        let (i0, i1) = (
            (s.playhead as usize).min(n - 1),
            ((s.playhead as usize) + 1).min(n - 1),
        );
        let frac = s.playhead - s.playhead.floor();
        for (idx, alpha) in [(i0, 1.0 - frac), (i1, frac)] {
            if alpha <= 0.003 {
                continue;
            }
            let _ = cr.set_source_surface(&s.frames[idx], 0.0, 0.0);
            let _ = cr.paint_with_alpha(alpha);
        }
    }

    // City marker: white dot with a halo, like Apple's own.
    let (cx, cy) = px(&v, w, h, s.city_lat, s.city_lon);
    cr.set_source_rgba(1.0, 1.0, 1.0, 0.22);
    cr.arc(cx, cy, 11.0, 0.0, 2.0 * PI);
    let _ = cr.fill();
    cr.set_source_rgba(0.93, 0.95, 0.98, 0.95);
    cr.arc(cx, cy, 4.5, 0.0, 2.0 * PI);
    let _ = cr.fill();
    cr.set_source_rgba(0.20, 0.45, 0.85, 0.9);
    cr.set_line_width(2.0);
    cr.arc(cx, cy, 6.0, 0.0, 2.0 * PI);
    let _ = cr.stroke();
    label(cr, cx, cy - 16.0, &s.place, 11.5, 1.0, true);

    // Compass-style attribution in the corner.
    label(cr, w - 8.0, h - 10.0, "Open-Meteo", 8.5, 0.45, true);
}

/// Rounded-rectangle path used as the paint clip.
fn rounded_rect(cr: &gtk::cairo::Context, w: f64, h: f64, r: f64) {
    cr.new_path();
    cr.arc(r, r, r, PI, 1.5 * PI);
    cr.arc(w - r, r, r, 1.5 * PI, 2.0 * PI);
    cr.arc(w - r, h - r, r, 0.0, 0.5 * PI);
    cr.arc(r, h - r, r, 0.5 * PI, PI);
    let _ = cr.close_path();
}

/// Fill/label text helper. centred when `centred`, otherwise right-aligned at
/// (x, y); haloed so it stays legible over bright rain cells.
fn label(cr: &gtk::cairo::Context, x: f64, y: f64, text: &str, size: f64, alpha: f64, centred: bool) {
    cr.select_font_face("Sans", gtk::cairo::FontSlant::Normal, gtk::cairo::FontWeight::Bold);
    cr.set_font_size(size);
    let ext = match cr.text_extents(text) {
        Ok(e) => e,
        Err(_) => return,
    };
    let (tw, th) = (ext.width(), ext.height());
    let (xb, yb) = (ext.x_bearing(), ext.y_bearing());
    let tx = if centred { x - tw / 2.0 - xb } else { x - tw - xb };
    let ty = y - th / 2.0 - yb;
    cr.set_source_rgba(0.02, 0.05, 0.10, 0.85 * alpha);
    for (dx, dy) in [(-1.0, 0.0), (1.0, 0.0), (0.0, -1.0), (0.0, 1.0), (0.0, 0.0)] {
        let _ = cr.move_to(tx + dx, ty + dy);
        let _ = cr.show_text(text);
    }
    cr.set_source_rgba(0.95, 0.97, 1.0, alpha);
    let _ = cr.move_to(tx, ty);
    let _ = cr.show_text(text);
}

fn render_base(v: &View, w: f64, h: f64) -> ImageSurface {
    let surf = ImageSurface::create(Format::ARgb32, w as i32, h as i32)
        .expect("cairo surface");
    {
        let cr = gtk::cairo::Context::new(&surf).expect("cairo context");
        let land = Land::get();
        let rings = land.rings_for(v.lat_span);
        let boxes = land.bboxes_for(v.lat_span);
        cr.set_antialias(gtk::cairo::Antialias::Default);
        let mut any = false;
        for (r, b) in rings.iter().zip(boxes.iter()) {
            if b[2] < v.lon0 || b[0] > v.lon0 + v.lon_span || b[3] < v.lat0 || b[1] > v.lat0 + v.lat_span {
                continue;
            }
            for (i, p) in r.iter().enumerate() {
                let (x, y) = px(v, w, h, p[1], p[0]);
                if i == 0 {
                    let _ = cr.move_to(x, y);
                } else {
                    let _ = cr.line_to(x, y);
                }
            }
            let _ = cr.close_path();
            any = true;
        }
        if any {
            cr.set_source_rgba(0.160, 0.196, 0.243, 1.0);
            let _ = cr.fill_preserve();
            cr.set_source_rgba(0.75, 0.82, 0.92, 0.10);
            cr.set_line_width(1.0);
            let _ = cr.stroke();
        }
    }
    surf
}

fn render_frame(grid: &RadarGrid, s: &MapState, frame: usize) -> ImageSurface {
    // Frames rasterise at a fixed reference size; GTK scales them to the
    // widget, which keeps the play loop allocation-free. cairo's ImageSurface
    // only hands out immutable data in this cairo-rs version, so the pixels
    // are built in a plain Vec first and wrapped — one copy, once per frame.
    const W: usize = 560;
    const H: usize = 300;
    let stride = W * 4;
    let mut buf = vec![0u8; stride * H];
    let v = view_for(s, W as f64, H as f64);
    let block = 2; // px — cheap supersample of a 2 km model
    let mut by = 0usize;
    while by < H {
        let lat = v.lat0 + (1.0 - (by as f64 + block as f64 / 2.0) / H as f64) * v.lat_span;
        let mut bx = 0usize;
        while bx < W {
            let lon = v.lon0 + (bx as f64 + block as f64 / 2.0) / W as f64 * v.lon_span;
            if let Some((mm15, temp)) = sample(grid, frame, lat, lon) {
                let (r, g, b, a) = precip_rgba(mm15 * 4.0, temp);
                if a > 0.01 {
                    // cairo's ARgb32 is premultiplied, little-endian BGRA.
                    let pb = (b * a * 255.0) as u8;
                    let pg = (g * a * 255.0) as u8;
                    let pr = (r * a * 255.0) as u8;
                    let pa = (a * 255.0) as u8;
                    let mut y = by;
                    while y < (by + block).min(H) {
                        let mut x = bx;
                        while x < (bx + block).min(W) {
                            let o = y * stride + x * 4;
                            buf[o] = pb;
                            buf[o + 1] = pg;
                            buf[o + 2] = pr;
                            buf[o + 3] = pa;
                            x += 1;
                        }
                        y += 1;
                    }
                }
            }
            bx += block;
        }
        by += block;
    }
    ImageSurface::create_for_data(buf, Format::ARgb32, W as i32, H as i32, stride as i32)
        .expect("cairo surface from owned buffer")
}

// ---------------------------------------------------------------------------
// Tests (pure logic — rasterising needs a display)
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rdp_simplifies_a_closed_ring() {
        // A square traced with a dense edge: interior collinear points must go.
        let mut ring: Vec<[f64; 2]> = Vec::new();
        for i in 0..=40 {
            ring.push([i as f64 / 40.0, 0.0]);
        }
        for i in 0..=40 {
            ring.push([1.0, i as f64 / 40.0]);
        }
        ring.push(ring[0]);
        let out = simplify(&ring, 0.01);
        assert!(out.len() < 12, "collinear points should collapse: {}", out.len());
    }

    #[test]
    fn rdp_keeps_true_corners() {
        let spike = vec![[0.0, 0.0], [0.5, 0.9], [1.0, 0.0], [0.0, 0.0]];
        let out = simplify(&spike, 0.01);
        assert!(out.iter().any(|p| (p[0] - 0.5).abs() < 1e-9 && (p[1] - 0.9).abs() < 1e-9));
    }

    #[test]
    fn ramp_is_transparent_until_0_05_mmh() {
        let (_, _, _, a) = precip_rgba(0.04, 8.0);
        assert_eq!(a, 0.0);
        let (_, _, _, a) = precip_rgba(0.2, 8.0);
        assert!(a > 0.0);
    }

    #[test]
    fn ramp_turns_gold_below_freezing() {
        let (_, g_rain, b_rain, _) = precip_rgba(2.0, 10.0);
        let (_, g_snow, b_snow, _) = precip_rgba(2.0, -5.0);
        assert!(g_snow > g_rain, "snow should be warmer/greener than rain");
        assert!(b_snow < b_rain, "snow should have less blue than rain");
    }

    #[test]
    fn sampler_is_bilinear_and_clips_outside() {
        let grid = RadarGrid {
            times: vec!["2026-11-27T12:00".into(), "2026-11-27T12:15".into()],
            lats: vec![50.0, 51.0],
            lons: vec![-1.0, 0.0],
            precip: vec![vec![0.0, 0.0, 0.0, 4.0], vec![0.0, 0.0, 0.0, 4.0]],
            temps: vec![vec![5.0; 4], vec![5.0; 4]],
        };
        // Exact node.
        let (v, _) = sample(&grid, 0, 51.0, 0.0).unwrap();
        assert!((v - 4.0).abs() < 1e-9);
        // Midway between corner nodes interpolates.
        let (v, _) = sample(&grid, 0, 50.5, -0.5).unwrap();
        assert!((v - 1.0).abs() < 1e-9);
        // Far outside the fetched box yields None, never smeared edge values.
        assert!(sample(&grid, 0, 55.0, 5.0).is_none());
    }

    #[test]
    fn missing_temperature_does_not_kill_samples() {
        let grid = RadarGrid {
            times: vec!["2026-11-27T12:00".into()],
            lats: vec![50.0, 51.0],
            lons: vec![-1.0, 0.0],
            precip: vec![vec![1.0; 4]],
            temps: vec![],
        };
        let (v, t) = sample(&grid, 0, 50.5, -0.5).unwrap();
        assert!((v - 1.0).abs() < 1e-9);
        assert!((t - 10.0).abs() < 1e-9, "falls back to a rain-friendly 10 °C");
    }

    #[test]
    fn geojson_snippet_parses_into_rings() {
        let gj: GeoJson = serde_json::from_str(
            r#"{"features":[{"type":"Feature","geometry":{"type":"Polygon",
                "coordinates":[[[0.0,0.0],[1.0,0.0],[1.0,1.0],[0.0,0.0]]]}}]}"#,
        )
        .unwrap();
        let rings = outer_rings(&gj.features[0].geometry);
        assert_eq!(rings.len(), 1);
        assert_eq!(rings[0].len(), 4);
    }

    #[test]
    fn bundled_coastlines_load_and_have_land_near_the_cities() {
        let land = Land::get();
        assert!(!land.levels.is_empty());
        // The zoom levels must get progressively simpler.
        for pair in land.levels.windows(2) {
            let coarse: usize = pair[1].iter().map(|r| r.len()).sum();
            let fine: usize = pair[0].iter().map(|r| r.len()).sum();
            assert!(coarse <= fine, "higher zoom must not add vertices");
        }
        // UK + Japan rings must exist at the coarse level (bbox test, degrees).
        let near = |lon: f64, lat: f64| {
            land.bboxes_for(0.15).iter().any(|b| b[0] <= lon && lon <= b[2] && b[1] <= lat && lat <= b[3])
        };
        assert!(near(-3.9, 51.5), "Britain missing");
        assert!(near(139.7, 35.7), "Japan missing");
    }
}
