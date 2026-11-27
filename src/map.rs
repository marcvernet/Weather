// ---------------------------------------------------------------------------
// Precipitation radar: a small, self-drawn weather map in the spirit of
// Apple Weather's "Precipitation Now" card. Open-Meteo's minutely_15 grid
// (≈2 km over Europe) is fetched around the city, rasterised into one
// transparent layer per 15-minute step, and looped with a play button.
// The view zooms (wheel / pinch / double-click, 8–72 km across) and pans
// (drag); zooming out swaps in a coarser, wider data tier fetched on demand.
// Coastlines come from a Natural Earth extract bundled as a resource,
// pre-simplified at several zoom levels so zooming and panning stay smooth.
// ---------------------------------------------------------------------------

use std::cell::{Cell, RefCell};
use std::f64::consts::PI;
use std::rc::Rc;
use std::time::{Duration, Instant};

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
/// tolerances so a 30 km view draws a crisp coast and a 900 km view stays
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

/// One fetched grid: up to 13 frames × rows × cols of 15-minute precipitation
/// and the matching screen temperature (rain vs snow colouring).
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

/// Data tiers: fine for street-scale views, coarse for regional ones.
/// Both are single multi-location requests (81 and 169 lattice points).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Tier {
    Fine,
    Coarse,
}

impl Tier {
    fn dims(self) -> (i32, f64) {
        match self {
            Tier::Fine => (9, 0.015),
            Tier::Coarse => (13, 0.05),
        }
    }
    /// How far the view centre may drift from a cached tier's centre before
    /// the rain layer would visibly run out of data and a refetch is due.
    fn drift_limit(self) -> f64 {
        match self {
            Tier::Fine => 0.05,
            Tier::Coarse => 0.15,
        }
    }
}

/// A fetched tier plus when and where it was fetched, for staleness checks.
struct Cached {
    grid: RadarGrid,
    center: (f64, f64),
    at: Instant,
}

const DATA_TTL: Duration = Duration::from_secs(9 * 60);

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

/// Fetch an `n × n` precipitation lattice centred on (lat, lon) with the
/// given degree spacing in one multi-location round trip. Two tiers are
/// used: fine 9×9 @ 0.015° (±6 km) and, once the user zooms out, coarse
/// 13×13 @ 0.05° (±30 km).
pub fn fetch_radar(lat: f64, lon: f64, n: i32, step: f64) -> Result<RadarGrid, String> {
    let grid_lats: Vec<f64> = (0..n).map(|i| lat + (i - n / 2) as f64 * step).collect();
    let grid_lons: Vec<f64> = (0..n).map(|i| lon + (i - n / 2) as f64 * step).collect();
    // Comma-separated pairs zip (lat_i, lon_i), so enumerate the lattice
    // row-major explicitly — 169 distinct pairs, not 13 zipped ones.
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
    if locs.len() < (n * n) as usize / 2 {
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
    let pad = ((r1 - r0) / (g.lats.len().max(2) - 1) as f64 * 0.3).max(0.004);
    if lat < r0 - pad || lat > r1 + pad || lon < c0 - pad || lon > c1 + pad {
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

/// View geometry limits: ~9 km to ~72 km across.
const MIN_SPAN: f64 = 0.08;
const MAX_SPAN: f64 = 0.65;
/// The map never wanders more than this many degrees from the city.
const PAN_LIMIT: f64 = 0.45;
/// Above this visible span the coarse tier takes over (its 0.05° cells are
/// about the size of a pixel anyway at that scale).
const TIER_SWITCH: f64 = 0.24;

fn tier_for_span(span: f64) -> Tier {
    if span > TIER_SWITCH {
        Tier::Coarse
    } else {
        Tier::Fine
    }
}

fn zoom_step(span: f64, dy: f64) -> f64 {
    (span * (dy * 0.18).exp()).clamp(MIN_SPAN, MAX_SPAN)
}

struct MapState {
    place: String,
    city_lat: f64,
    city_lon: f64,
    center_lat: f64,
    center_lon: f64,
    lat_span: f64,
    fine: Option<Cached>,
    coarse: Option<Cached>,
    fetching_fine: bool,
    fetching_coarse: bool,
    failed: bool,
    frames: Vec<ImageSurface>,
    /// Geographic rectangle the frames were rasterised for, its tier, and
    /// the data generation at that moment. Frames are painted through this
    /// mapping, so panning/zooming within it costs a cairo transform only.
    rv: Option<View>,
    rv_tier: Option<Tier>,
    rv_gen: u32,
    gen: u32,
    panning: bool,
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
                center_lat: lat,
                center_lon: lon,
                lat_span: 0.15,
                fine: None,
                coarse: None,
                fetching_fine: false,
                fetching_coarse: false,
                failed: false,
                frames: Vec::new(),
                rv: None,
                rv_tier: None,
                rv_gen: 0,
                gen: 0,
                panning: false,
                playhead: 0.0,
                playing: false,
                frame_cb: None,
                toggle_cb: None,
            })),
            tick: Rc::new(RefCell::new(None)),
        };
        this.area.set_size_request(-1, 260);
        this.area.set_cursor(gtk::gdk::Cursor::from_name("grab", None).as_ref());
        let st = Rc::clone(&this.state);
        this.area.set_draw_func(move |_a, cr, w, h| {
            draw(&st, cr, w as f64, h as f64);
        });
        // Stop the clock when the dialog goes away so no timer outlives it.
        let this_c = this.clone();
        this.area.connect_unmap(move |_| this_c.set_playing(false));

        // --- Drag to pan -------------------------------------------------
        let drag = gtk::GestureDrag::new();
        let st = Rc::clone(&this.state);
        let area = this.area.clone();
        let start = Rc::new(Cell::new((0.0f64, 0.0f64)));
        let moved = Rc::new(Cell::new(false));
        let moved_b = Rc::clone(&moved);
        let start_u = Rc::clone(&start);
        drag.connect_drag_begin(move |_, _, _| {
            moved_b.set(false);
            let s = st.borrow();
            start.set((s.center_lat, s.center_lon));
        });
        let st = Rc::clone(&this.state);
        let area_u = area.clone();
        let moved_u = Rc::clone(&moved);
        drag.connect_drag_update(move |_, ox, oy| {
            if ox.hypot(oy) > 4.0 {
                moved_u.set(true);
            }
            let (w, h) = (area_u.width().max(1) as f64, area_u.height().max(1) as f64);
            let (s_lat, s_lon) = start_u.get();
            let mut s = st.borrow_mut();
            // Content follows the finger: drag right → view slides west.
            let lon_span = RainMap::lon_span_of(&s, w, h);
            s.center_lat = (s_lat + oy / h * s.lat_span).clamp(
                s.city_lat - PAN_LIMIT,
                s.city_lat + PAN_LIMIT,
            );
            s.center_lon = (s_lon - ox / w * lon_span).clamp(
                s.city_lon - PAN_LIMIT,
                s.city_lon + PAN_LIMIT,
            );
            s.panning = true;
            drop(s);
            area_u.queue_draw();
        });
        let st_e = Rc::clone(&this.state);
        let this_e = this.clone();
        let area_e = area.clone();
        drag.connect_drag_end(move |_, _, _| {
            st_e.borrow_mut().panning = false;
            let tier = tier_for_span(st_e.borrow().lat_span);
            this_e.ensure_tier(tier);
            area_e.queue_draw();
        });
        this.area.add_controller(drag);

        // --- Click: play/pause; double-click: zoom in ---------------------
        let click = gtk::GestureClick::new();
        let this_c = this.clone();
        let moved_c = Rc::clone(&moved);
        let st_c = Rc::clone(&this.state);
        let area_c = this.area.clone();
        click.connect_released(move |_, n_press, _, _| {
            if moved_c.get() {
                return; // a pan, not a tap
            }
            if n_press == 1 {
                this_c.set_playing(!this_c.is_playing());
            } else if n_press == 2 {
                let span = {
                    let s = st_c.borrow();
                    zoom_step(s.lat_span, -1.2)
                };
                this_c.set_span(span);
                area_c.queue_draw();
            }
        });
        this.area.add_controller(click);

        // --- Mouse wheel / two-finger scroll: zoom ------------------------
        let scroll = gtk::EventControllerScroll::new(gtk::EventControllerScrollFlags::VERTICAL);
        let st_s = Rc::clone(&this.state);
        let this_s = this.clone();
        let area_s = this.area.clone();
        let pinching = Rc::new(Cell::new(false));
        let pinching_s = Rc::clone(&pinching);
        scroll.connect_scroll(move |_c, _dx, dy| {
            // While a pinch gesture is active GTK also emits smooth scroll
            // events for it; the zoom gesture handles those, not us.
            if pinching_s.get() || dy.abs() < 0.02 {
                return glib::Propagation::Proceed;
            }
            let span = {
                let s = st_s.borrow();
                zoom_step(s.lat_span, dy)
            };
            this_s.set_span(span);
            area_s.queue_draw();
            glib::Propagation::Stop
        });
        this.area.add_controller(scroll);

        // --- Pinch: zoom ---------------------------------------------------
        let pinch = gtk::GestureZoom::new();
        let zbase = Rc::new(Cell::new(0.15f64));
        let st_z = Rc::clone(&this.state);
        let zbase_b = Rc::clone(&zbase);
        let pinching_b = Rc::clone(&pinching);
        pinch.connect_begin(move |_, _| {
            pinching_b.set(true);
            zbase_b.set(st_z.borrow().lat_span);
        });
        let this_z = this.clone();
        let area_z = this.area.clone();
        let zbase_c = Rc::clone(&zbase);
        pinch.connect_scale_changed(move |_, scale| {
            let span = (zbase_c.get() / scale.max(0.05)).clamp(MIN_SPAN, MAX_SPAN);
            this_z.set_span(span);
            area_z.queue_draw();
        });
        let pinching_f = Rc::clone(&pinching);
        let st_z4 = Rc::clone(&this.state);
        let this_z3 = this.clone();
        let end_pinch = move |_: &gtk::GestureZoom, _: Option<&gtk::gdk::EventSequence>| {
            pinching_f.set(false);
            let tier = tier_for_span(st_z4.borrow().lat_span);
            this_z3.ensure_tier(tier);
        };
        pinch.connect_cancel(end_pinch.clone());
        pinch.connect_end(end_pinch);
        this.area.add_controller(pinch);

        // Kick off the fine tier around the city.
        this.ensure_tier(Tier::Fine);
        this
    }

    /// Current view's longitude span, mirroring `view_for` for gesture maths.
    fn lon_span_of(s: &MapState, w: f64, h: f64) -> f64 {
        let cos = (s.city_lat * PI / 180.0).cos().clamp(0.35, 1.0);
        (s.lat_span * (w / h.max(1.0)) / cos).min(9.0)
    }

    fn set_span(&self, span: f64) {
        let span = span.clamp(MIN_SPAN, MAX_SPAN);
        {
            let mut s = self.state.borrow_mut();
            if (s.lat_span - span).abs() < 1e-6 {
                return;
            }
            s.lat_span = span;
        }
        self.ensure_tier(tier_for_span(span));
    }

    /// Fetch `tier` unless it is cached, fresh, and near the current centre.
    fn ensure_tier(&self, tier: Tier) {
        let (n, step) = tier.dims();
        let (clat, clon, go) = {
            let s = self.state.borrow();
            let cached = match tier {
                Tier::Fine => &s.fine,
                Tier::Coarse => &s.coarse,
            };
            let cached_ok = cached.as_ref().is_some_and(|c| {
                c.at.elapsed() < DATA_TTL
                    && (c.center.0 - s.center_lat).abs() < tier.drift_limit()
                    && (c.center.1 - s.center_lon).abs() < tier.drift_limit()
            });
            let fetching = match tier {
                Tier::Fine => s.fetching_fine,
                Tier::Coarse => s.fetching_coarse,
            };
            if cached_ok || fetching {
                (0.0, 0.0, false)
            } else {
                (s.center_lat, s.center_lon, true)
            }
        };
        if !go {
            return;
        }
        {
            let mut s = self.state.borrow_mut();
            match tier {
                Tier::Fine => s.fetching_fine = true,
                Tier::Coarse => s.fetching_coarse = true,
            }
        }
        let me = self.clone();
        crate::window::spawn_task(
            move || fetch_radar(clat, clon, n, step),
            move |res| {
                {
                    let mut s = me.state.borrow_mut();
                    match tier {
                        Tier::Fine => s.fetching_fine = false,
                        Tier::Coarse => s.fetching_coarse = false,
                    }
                }
                match res {
                    Ok(grid) => me.set_tier(tier, grid, (clat, clon)),
                    Err(_) => {
                        // Only shout when there is nothing to show at all.
                        let s = me.state.borrow();
                        if s.fine.is_none() && s.coarse.is_none() {
                            drop(s);
                            me.set_failed();
                        }
                    }
                }
            },
        );
    }

    /// Called from the main thread when a tier's fetch resolves.
    fn set_tier(&self, tier: Tier, grid: RadarGrid, center: (f64, f64)) {
        {
            let mut s = self.state.borrow_mut();
            let cached = Cached {
                grid,
                center,
                at: Instant::now(),
            };
            match tier {
                Tier::Fine => s.fine = Some(cached),
                Tier::Coarse => s.coarse = Some(cached),
            }
            s.failed = false;
            s.gen += 1;
            s.rv = None; // force a frame rebuild on the next draw
        }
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
        let tier = tier_for_span(s.lat_span);
        match grid_for(&s, tier) {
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

#[derive(Clone, Copy)]
struct View {
    lat0: f64, // south
    lon0: f64, // west
    lat_span: f64,
    lon_span: f64,
}

impl View {
    fn contains(&self, o: &View) -> bool {
        self.lat0 <= o.lat0 + 1e-9
            && self.lat0 + self.lat_span >= o.lat0 + o.lat_span - 1e-9
            && self.lon0 <= o.lon0 + 1e-9
            && self.lon0 + self.lon_span >= o.lon0 + o.lon_span - 1e-9
    }
}

fn view_with(s: &MapState, w: f64, h: f64, lat_span: f64) -> View {
    let cos = (s.city_lat * PI / 180.0).cos().clamp(0.35, 1.0);
    let lon_span = (lat_span * (w / h.max(1.0)) / cos).min(9.0);
    View {
        lat0: s.center_lat - lat_span / 2.0,
        lon0: s.center_lon - lon_span / 2.0,
        lat_span,
        lon_span,
    }
}

fn view_for(s: &MapState, w: f64, h: f64) -> View {
    view_with(s, w, h, s.lat_span.clamp(MIN_SPAN, MAX_SPAN))
}

/// The grid backing the active tier, falling back to the other tier while a
/// fetch is in flight so the map never goes blank mid-gesture.
fn grid_for(s: &MapState, tier: Tier) -> Option<&RadarGrid> {
    let first = match tier {
        Tier::Fine => s.fine.as_ref().map(|c| &c.grid),
        Tier::Coarse => s.coarse.as_ref().map(|c| &c.grid),
    };
    first.or_else(|| match tier {
        Tier::Fine => s.coarse.as_ref().map(|c| &c.grid),
        Tier::Coarse => s.fine.as_ref().map(|c| &c.grid),
    })
}

fn px(v: &View, w: f64, h: f64, lat: f64, lon: f64) -> (f64, f64) {
    (
        (lon - v.lon0) / v.lon_span * w,
        (1.0 - (lat - v.lat0) / v.lat_span) * h,
    )
}

fn draw(st: &Rc<RefCell<MapState>>, cr: &gtk::cairo::Context, w: f64, h: f64) {
    let mut s = st.borrow_mut();
    let v = view_for(&s, w, h);
    let tier = tier_for_span(s.lat_span);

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

    if grid_for(&s, tier).is_none() {
        if s.failed {
            label(cr, w / 2.0, h / 2.0, "Radar unavailable", 12.0, 1.0, true);
        } else {
            label(cr, w / 2.0, h / 2.0, "Loading radar…", 11.0, 0.65, true);
        }
        return;
    }

    // Coastlines are cheap enough to redraw inline (bbox-culled), so panning
    // slides them smoothly with zero cache invalidation.
    draw_coast(cr, &v, w, h);

    // Rain frames: rebuild when the rendered region no longer covers the
    // view, the tier changed, or new data arrived. While actively dragging
    // the old region is kept and simply transformed, so panning never stalls.
    let stale = match (&s.rv, s.rv_tier) {
        (Some(rv), Some(t)) => t != tier || s.rv_gen != s.gen || (!rv.contains(&v) && !s.panning),
        _ => true,
    };
    if stale {
        build_frames(&mut s, tier, w, h);
    }

    if let Some(rv) = s.rv {
        let n = s.frames.len();
        if n > 0 {
            let (sx, sy) = px(&v, w, h, rv.lat0 + rv.lat_span, rv.lon0);
            let (ex, ey) = px(&v, w, h, rv.lat0, rv.lon0 + rv.lon_span);
            let kx = (ex - sx) / REF_W as f64;
            let ky = (ey - sy) / REF_H as f64;
            let (i0, i1) = (
                (s.playhead as usize).min(n - 1),
                ((s.playhead as usize) + 1).min(n - 1),
            );
            let frac = s.playhead - s.playhead.floor();
            let _ = cr.save();
            let _ = cr.translate(sx, sy);
            let _ = cr.scale(kx, ky);
            for (idx, alpha) in [(i0, 1.0 - frac), (i1, frac)] {
                if alpha <= 0.003 {
                    continue;
                }
                let _ = cr.set_source_surface(&s.frames[idx], 0.0, 0.0);
                let _ = cr.paint_with_alpha(alpha);
            }
            let _ = cr.restore();
        }
    }

    // City marker: white dot with a halo, like Apple's own.
    let (cx, cy) = px(&v, w, h, s.city_lat, s.city_lon);
    if cx > -30.0 && cx < w + 30.0 && cy > -30.0 && cy < h + 30.0 {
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
    }

    // Compass-style attribution in the corner.
    label(cr, w - 8.0, h - 10.0, "Open-Meteo", 8.5, 0.45, true);
}

fn draw_coast(cr: &gtk::cairo::Context, v: &View, w: f64, h: f64) {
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

/// Reference rasterisation size for the rain layer.
const REF_W: usize = 560;
const REF_H: usize = 300;
/// Rain is rasterised for a region this much wider than the view, so small
/// pans and zoom-ins reuse the layers without re-sampling.
const OVERSIZE: f64 = 1.8;

fn build_frames(s: &mut MapState, tier: Tier, w: f64, h: f64) {
    let grid = match grid_for(s, tier) {
        Some(g) => g.clone(),
        None => return,
    };
    let span = s.lat_span.clamp(MIN_SPAN, MAX_SPAN);
    let rv = view_with(s, w, h, (span * OVERSIZE).min(3.0));
    s.frames = (0..grid.precip.len())
        .map(|f| render_frame(&grid, &rv, f))
        .collect();
    s.rv = Some(rv);
    s.rv_tier = Some(tier);
    s.rv_gen = s.gen;
}

fn render_frame(grid: &RadarGrid, rv: &View, frame: usize) -> ImageSurface {
    // Frames rasterise at a fixed reference size; GTK scales them to the
    // widget, which keeps the play loop allocation-free. cairo's ImageSurface
    // only hands out immutable data in this cairo-rs version, so the pixels
    // are built in a plain Vec first and wrapped — one copy, once per frame.
    let w = REF_W;
    let h = REF_H;
    let stride = w * 4;
    let mut buf = vec![0u8; stride * h];
    let block = 2; // px — cheap supersample of a 2 km model
    let mut by = 0usize;
    while by < h {
        let lat = rv.lat0 + (1.0 - (by as f64 + block as f64 / 2.0) / h as f64) * rv.lat_span;
        let mut bx = 0usize;
        while bx < w {
            let lon = rv.lon0 + (bx as f64 + block as f64 / 2.0) / w as f64 * rv.lon_span;
            if let Some((mm15, temp)) = sample(grid, frame, lat, lon) {
                let (r, g, b, a) = precip_rgba(mm15 * 4.0, temp);
                if a > 0.01 {
                    // cairo's ARgb32 is premultiplied, little-endian BGRA.
                    let pb = (b * a * 255.0) as u8;
                    let pg = (g * a * 255.0) as u8;
                    let pr = (r * a * 255.0) as u8;
                    let pa = (a * 255.0) as u8;
                    let mut y = by;
                    while y < (by + block).min(h) {
                        let mut x = bx;
                        while x < (bx + block).min(w) {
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
    ImageSurface::create_for_data(buf, Format::ARgb32, w as i32, h as i32, stride as i32)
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

    #[test]
    fn zoom_stays_inside_its_limits() {
        let mut span = 0.15;
        for _ in 0..40 {
            span = zoom_step(span, 1.0);
        }
        assert!((span - MAX_SPAN).abs() < 1e-9, "must stop at the regional view");
        for _ in 0..40 {
            span = zoom_step(span, -1.0);
        }
        assert!((span - MIN_SPAN).abs() < 1e-9, "must stop at the street view");
        // A pinch at scale 1.0 must not change anything.
        assert!((zoom_step(0.3, 0.0) - 0.3).abs() < 1e-9);
    }

    #[test]
    fn tier_switches_on_zoom() {
        assert_eq!(tier_for_span(0.15), Tier::Fine);
        assert_eq!(tier_for_span(0.24), Tier::Fine);
        assert_eq!(tier_for_span(0.25), Tier::Coarse);
        assert_eq!(tier_for_span(0.6), Tier::Coarse);
        let (fn_, fs) = Tier::Fine.dims();
        let (cn, cs) = Tier::Coarse.dims();
        assert!((fn_ as f64) * fs < (cn as f64) * cs, "coarse must cover more");
    }

    #[test]
    fn rendered_region_contains_visible_region() {
        let base = View { lat0: 51.3, lon0: -3.4, lat_span: 0.15, lon_span: 0.25 };
        let big = View { lat0: 51.3 - 0.06, lon0: -3.4 - 0.1, lat_span: 0.27, lon_span: 0.45 };
        assert!(big.contains(&base));
        // A pan that pokes past the rendered region must report as stale.
        let panned = View { lat0: base.lat0 + 0.1, ..base };
        assert!(!big.contains(&panned));
    }
}
