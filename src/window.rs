//! Main application window: Apple-Weather-style layout on top of an
//! animated, condition-aware gradient background.

use std::cell::{Cell, RefCell};
use std::collections::{HashMap, HashSet};
use std::rc::Rc;

use adw::prelude::*;

use crate::api::{self, Forecast, Location, Theme};
use crate::config::Config;

// The detail dialog currently on screen, if any. An AdwDialog presents as
// its own native and is not torn down with the main window, so a dialog left
// open when the user quits would hold the application loop forever. Closing
// the window force-closes it (see the close-request/destroy handlers).
thread_local! {
    static OPEN_DETAIL: RefCell<Option<adw::Dialog>> = const { RefCell::new(None) };
}

// The animated weather field, so cards can frost themselves over it without
// every card-building helper having to thread the widget through by hand.
thread_local! {
    static FROST_FX: RefCell<Option<crate::fx::WeatherFx>> = const { RefCell::new(None) };
    static FROST_CARDS: RefCell<Vec<glib::WeakRef<gtk::Widget>>> = const { RefCell::new(Vec::new()) };
}

pub(crate) fn set_frost_source(fx: &crate::fx::WeatherFx) {
    FROST_FX.with(|f| *f.borrow_mut() = Some(fx.clone()));
    // GTK caches render nodes, so a card's frost would freeze the moment the
    // field starts moving — the field's frame timer re-queues the cards a
    // few times a second to keep the diffused backdrop alive.
    let tick = Rc::new(Cell::new(0u32));
    fx.add_frame_hook(move || {
        let n = tick.get().wrapping_add(1);
        tick.set(n);
        if n % 4 != 0 {
            return;
        }
        FROST_CARDS.with(|c| {
            c.borrow_mut().retain(|w| match w.upgrade() {
                Some(w) => {
                    w.queue_draw();
                    true
                }
                None => false,
            });
        });
    });
}

/// Paint this card's slice of the diffused weather field, clipped to its
/// rounded corners, before the widget's own background is drawn. GTK ships
/// no backdrop-blur widget API, so the blur is built from the field we
/// render ourselves: a ~40×25 px copy of the frame, stretched over the card
/// and gaussian-blurred by the GL renderer. With no effect on screen (clear
/// skies) nothing is painted and the card stays plain glass.
fn frost_paint(w: &gtk::Widget, snap: &gtk::Snapshot) {
    let Some(fx) = FROST_FX.with(|f| f.borrow().clone()) else { return };
    let Some(win) = w.root().and_then(|r| r.downcast::<gtk::Window>().ok()) else {
        return;
    };
    let Some(b) = w.compute_bounds(&win) else { return };
    let (ww, wh) = (win.width().max(1) as f64, win.height().max(1) as f64);
    let Some(mut mini) = fx.mini() else { return };
    let (mw, mh) = (mini.width().max(1), mini.height().max(1));
    // The card's window-space rect, in mini pixels.
    let sx = (b.x() as f64 / ww * mw as f64).round().clamp(0.0, (mw - 1) as f64) as i32;
    let sy = (b.y() as f64 / wh * mh as f64).round().clamp(0.0, (mh - 1) as f64) as i32;
    let sw = (b.width() as f64 / ww * mw as f64).round().max(1.0) as i32;
    let sh = (b.height() as f64 / wh * mh as f64).round().max(1.0) as i32;
    let (sw, sh) = (sw.min(mw - sx).max(1), sh.min(mh - sy).max(1));
    let stride = mini.stride() as usize;
    let Ok(data) = mini.data() else { return };
    let rowb = sw as usize * 4;
    let mut buf = vec![0u8; rowb * sh as usize];
    for row in 0..sh as usize {
        let o = (sy as usize + row) * stride + sx as usize * 4;
        buf[row * rowb..][..rowb].copy_from_slice(&data[o..o + rowb]);
    }
    let tex = gtk::gdk::MemoryTexture::new(
        sw,
        sh,
        gtk::gdk::MemoryFormat::B8g8r8a8Premultiplied,
        &glib::Bytes::from_owned(buf),
        rowb,
    );
    let rect = gtk::graphene::Rect::new(0.0, 0.0, b.width().max(1.0), b.height().max(1.0));
    snap.save();
    snap.push_rounded_clip(&gtk::gsk::RoundedRect::from_rect(rect, 16.0));
    snap.push_blur(26.0);
    snap.append_texture(&tex, &rect);
    snap.pop();
    snap.pop();
    snap.restore();
}

/// A Box whose background carries the frosted slice of the weather field.
/// Snapshot is a class vfunc in GTK 4, not a connectable signal, so the
/// cards use a subclass and paint the frost ahead of the CSS background.
mod glass {
    use adw::prelude::*;
    use gtk::subclass::prelude::*;

    #[derive(Default)]
    pub struct GlassBox;

    #[glib::object_subclass]
    impl ObjectSubclass for GlassBox {
        const NAME: &'static str = "WeatherGlassBox";
        type Type = super::GlassBox;
        type ParentType = gtk::Box;

        fn class_init(klass: &mut Self::Class) {
            // Style exactly like a plain box; the frost adds no new CSS hooks.
            klass.set_css_name("box");
        }
    }

    impl ObjectImpl for GlassBox {}

    impl WidgetImpl for GlassBox {
        fn snapshot(&self, snapshot: &gtk::Snapshot) {
            let w = self.obj();
            crate::window::frost_paint(w.upcast_ref(), snapshot);
            self.parent_snapshot(snapshot);
        }
    }

    impl BoxImpl for GlassBox {}
}

glib::wrapper! {
    pub struct GlassBox(ObjectSubclass<glass::GlassBox>) @extends gtk::Box, gtk::Widget;
}

/// A vertical glass card — same CSS contract as `weather-card`, plus frost.
fn glass_box(css: &[&str], spacing: i32) -> gtk::Box {
    let w: GlassBox = glib::Object::new();
    let b = w.upcast::<gtk::Box>();
    b.set_orientation(gtk::Orientation::Vertical);
    b.set_spacing(spacing);
    b.set_css_classes(css);
    let card_w = b.upcast_ref::<gtk::Widget>().downgrade();
    FROST_CARDS.with(|c| {
        let mut v = c.borrow_mut();
        if v.len() > 64 {
            // pages rebuild on every refresh; drop the dead tiles
            v.retain(|w| w.upgrade().is_some());
        }
        v.push(card_w);
    });
    b
}

// ---------------------------------------------------------------------------
// Per-location page
// ---------------------------------------------------------------------------

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum HourlyMode {
    Conditions,
    Precipitation,
    Wind,
}


impl HourlyMode {
    /// The word this face of the strip is called: the label the card wears,
    /// the string the `win.mode` action is keyed by, and the name the
    /// screen reader says. One word, so Ctrl+2 and the button under a mouse
    /// are the same gesture arriving by two doors.
    fn name(self) -> &'static str {
        match self {
            HourlyMode::Conditions => "conditions",
            HourlyMode::Precipitation => "precipitation",
            HourlyMode::Wind => "wind",
        }
    }

    fn from_name(s: &str) -> Option<Self> {
        match s {
            "conditions" => Some(HourlyMode::Conditions),
            "precipitation" => Some(HourlyMode::Precipitation),
            "wind" => Some(HourlyMode::Wind),
            _ => None,
        }
    }
}

/// The three faces, in the order their buttons stand.
const MODE_ORDER: [HourlyMode; 3] = [
    HourlyMode::Conditions,
    HourlyMode::Precipitation,
    HourlyMode::Wind,
];

/// One key the app answers to. `action` is what to activate — empty for the
/// keys a single widget keeps to itself, like the hour strip's arrows;
/// `accel` is what to press; `title` is what the shortcuts window says;
/// `section` and `id` group the rows of that window.
///
/// Every binding in the app comes from this table and only this table:
/// main.rs binds the accelerators from it and the shortcuts window is built
/// from it, so the window can no more promise a key the app ignores than the
/// app can answer a key nobody ever told the user about.
pub(crate) struct KeyBind {
    pub action: &'static str,
    pub accel: &'static str,
    pub title: &'static str,
    pub section: &'static str,
    pub id: &'static str,
}

pub(crate) const KEYS: &[KeyBind] = &[
    KeyBind {
        action: "win.refresh",
        accel: "<primary>r",
        title: "Refresh the weather",
        section: "Weather",
        id: "weather",
    },
    KeyBind {
        action: "win.locations",
        accel: "<primary>f",
        title: "Show or hide the saved places",
        section: "Weather",
        id: "weather",
    },
    KeyBind {
        action: "win.prev-city",
        accel: "<alt>Left",
        title: "Previous place",
        section: "Weather",
        id: "weather",
    },
    KeyBind {
        action: "win.next-city",
        accel: "<alt>Right",
        title: "Next place",
        section: "Weather",
        id: "weather",
    },
    KeyBind {
        action: "win.shortcuts",
        accel: "<primary>slash",
        title: "Keyboard shortcuts",
        section: "Weather",
        id: "weather",
    },
    KeyBind {
        action: "app.quit",
        accel: "<primary>q",
        title: "Quit",
        section: "Weather",
        id: "weather",
    },
    KeyBind {
        action: "win.mode::conditions",
        accel: "<primary>1",
        title: "Hours: conditions",
        section: "The hour strip",
        id: "strip",
    },
    KeyBind {
        action: "win.mode::precipitation",
        accel: "<primary>2",
        title: "Hours: precipitation",
        section: "The hour strip",
        id: "strip",
    },
    KeyBind {
        action: "win.mode::wind",
        accel: "<primary>3",
        title: "Hours: wind",
        section: "The hour strip",
        id: "strip",
    },
    // These four belong to the strip widget rather than to the window, so
    // they are listed for the reader and bound by no accelerator.
    KeyBind {
        action: "",
        accel: "Left",
        title: "Hour strip: one hour earlier",
        section: "The hour strip",
        id: "strip",
    },
    KeyBind {
        action: "",
        accel: "Right",
        title: "Hour strip: one hour later",
        section: "The hour strip",
        id: "strip",
    },
    KeyBind {
        action: "",
        accel: "Home",
        title: "Hour strip: first hour",
        section: "The hour strip",
        id: "strip",
    },
    KeyBind {
        action: "",
        accel: "End",
        title: "Hour strip: last hour",
        section: "The hour strip",
        id: "strip",
    },
];

/// The sections of the shortcuts window, in the order it shows them, each
/// with its rows — all of it derived from KEYS, which is the only list.
pub(crate) fn key_sections() -> Vec<(&'static str, &'static str, Vec<&'static KeyBind>)> {
    let mut out: Vec<(&'static str, &'static str, Vec<&'static KeyBind>)> = Vec::new();
    for k in KEYS {
        match out.iter_mut().find(|(id, _, _)| *id == k.id) {
            Some((_, _, rows)) => rows.push(k),
            None => out.push((k.id, k.section, vec![k])),
        }
    }
    out
}

/// Name a widget for the screen reader. Not a tooltip: a tooltip is for eyes
/// that happen to pass over the thing, this is for the person who asked the
/// computer what it is.
fn accessible(w: &impl IsA<gtk::Accessible>, label: &str) {
    w.update_property(&[gtk::accessible::Property::Label(label)]);
}

/// Which detail dialog to open when a glass card is tapped.
#[derive(Clone, Copy)]
enum CardKind {
    FeelsLike,
    Uv,
    AirQuality,
    Wind,
    Humidity,
    Pressure,
    Visibility,
    DewPoint,
    Sun,
    Moon,
    Rain,
}

impl CardKind {
    fn title(self) -> &'static str {
        match self {
            CardKind::FeelsLike => "Feels Like",
            CardKind::Uv => "UV Index",
            CardKind::AirQuality => "Air Quality",
            CardKind::Wind => "Wind",
            CardKind::Humidity => "Humidity",
            CardKind::Pressure => "Pressure",
            CardKind::Visibility => "Visibility",
            CardKind::DewPoint => "Dew Point",
            CardKind::Sun => "Sun",
            CardKind::Moon => "Moon",
            CardKind::Rain => "Chance of Rain",
        }
    }

    /// For the WEATHER_TEST_DETAIL preview hook.
    fn from_name(s: &str) -> Option<CardKind> {
        Some(match s.trim().to_ascii_lowercase().as_str() {
            "feels" | "feelslike" | "feels-like" => CardKind::FeelsLike,
            "uv" => CardKind::Uv,
            "air" | "airquality" | "aqi" => CardKind::AirQuality,
            "wind" => CardKind::Wind,
            "humidity" => CardKind::Humidity,
            "pressure" => CardKind::Pressure,
            "visibility" => CardKind::Visibility,
            "dew" | "dewpoint" | "dew-point" => CardKind::DewPoint,
            "sun" => CardKind::Sun,
            "moon" => CardKind::Moon,
            "rain" => CardKind::Rain,
            _ => return None,
        })
    }
}

#[derive(Clone)]
pub struct WeatherPage {
    pub location: Location,
    pub root: gtk::Box,
    loading_box: gtk::Box,
    error_label: gtk::Label,
    /// "Couldn't update · forecast at 3:12 PM": what the page wears when
    /// the screen is showing the last good sky rather than today's.
    stale: gtk::Box,
    stale_label: gtk::Label,
    scrolled: gtk::ScrolledWindow,
    /// What the keyboard needs from the hour strip once the page exists:
    /// see `StripCtl`. Filled by `populate`, empty while the page is still
    /// spinning.
    strip: Rc<RefCell<Option<StripCtl>>>,
    /// The ten-day list's own rebuild, per page: the ten days mirror the
    /// strip's mode, and fifteen cities are populated as their data arrives,
    /// so the last one to answer is not the one on screen.
    daily_rebuild: Rc<RefCell<Option<Rc<dyn Fn()>>>>,
}

/// Everything the keyboard keys need from one page's hour strip: what they
/// slide, what redraws it, and the three buttons whose pressed face they have
/// to keep honest.
#[derive(Clone)]
struct StripCtl {
    rebuild: Rc<dyn Fn()>,
    daily: Rc<dyn Fn()>,
    btns: [gtk::ToggleButton; 3],
    scroll: gtk::ScrolledWindow,
    slide: Slide,
    cells: Rc<Cell<usize>>,
}

impl WeatherPage {
    fn new(location: Location) -> Self {
        let loading_box = gtk::Box::builder()
            .orientation(gtk::Orientation::Vertical)
            .spacing(12)
            .valign(gtk::Align::Center)
            .halign(gtk::Align::Center)
            .vexpand(true)
            .build();
        let spinner = gtk::Spinner::builder().spinning(true).build();
        spinner.set_size_request(28, 28);
        let loading_label = gtk::Label::builder()
            .label("Loading weather…")
            .css_classes(["loading-label"])
            .build();
        loading_box.append(&spinner);
        loading_box.append(&loading_label);
        loading_box.set_visible(false);

        let error_label = gtk::Label::builder()
            .label("Couldn't load the weather.\nPress the refresh button to try again.")
            .justify(gtk::Justification::Center)
            .css_classes(["loading-label"])
            .valign(gtk::Align::Center)
            .vexpand(true)
            .build();
        error_label.set_visible(false);

        // The pill that admits the screen is wearing yesterday's sky. A
        // strip at the top of the page, not a page of its own: old data
        // is worth far more than an empty one, as long as it is honest
        // about its age.
        let stale_label = gtk::Label::builder()
            .css_classes(["alert-meta"])
            .xalign(0.0)
            .build();
        let stale = gtk::Box::builder()
            .orientation(gtk::Orientation::Horizontal)
            .spacing(8)
            .css_classes(["stale-pill"])
            .halign(gtk::Align::Start)
            .build();
        let warn = gtk::Image::from_icon_name("dialog-warning-symbolic");
        warn.set_pixel_size(14);
        warn.set_valign(gtk::Align::Center);
        stale.append(&warn);
        stale.append(&stale_label);
        stale.set_visible(false);

        let scrolled = gtk::ScrolledWindow::builder()
            .hscrollbar_policy(gtk::PolicyType::Never)
            .vscrollbar_policy(gtk::PolicyType::Automatic)
            .hexpand(true)
            .vexpand(true)
            .build();

        let root = gtk::Box::builder()
            .orientation(gtk::Orientation::Vertical)
            .hexpand(true)
            .vexpand(true)
            .build();
        // The stylesheet paints everything under .weather-page white; without
        // this class the labels that have no explicit colour (hourly times and
        // temperatures, day names, card values) fall back to the theme
        // foreground and turn black in a light desktop session.
        root.add_css_class("weather-page");
        root.append(&loading_box);
        root.append(&error_label);
        root.append(&stale);
        root.append(&scrolled);

        Self {
            location,
            root,
            loading_box,
            error_label,
            stale,
            stale_label,
            scrolled,
            strip: Rc::new(RefCell::new(None)),
            daily_rebuild: Rc::new(RefCell::new(None)),
        }
    }

    fn show_loading(&self) {
        self.loading_box.set_visible(true);
        self.error_label.set_visible(false);
        self.stale.set_visible(false);
        self.scrolled.set_visible(false);
    }

    fn show_error(&self) {
        self.loading_box.set_visible(false);
        self.error_label.set_visible(true);
        self.stale.set_visible(false);
        self.scrolled.set_visible(false);
    }

    /// Put the pill on — with what it should say — or take it off. The
    /// whole promise in three lines: data stays on screen, and the screen
    /// never lies about its age.
    fn set_stale(&self, text: Option<&str>) {
        match text {
            Some(t) => {
                self.stale_label.set_label(t);
                self.stale.set_visible(true);
            }
            None => self.stale.set_visible(false),
        }
    }

    fn show_content(&self) {
        self.loading_box.set_visible(false);
        self.error_label.set_visible(false);
        self.scrolled.set_visible(true);
    }

    fn set_content(&self, content: &impl IsA<gtk::Widget>) {
        self.scrolled.set_child(None::<&gtk::Widget>);
        self.scrolled.set_child(Some(content));
        self.show_content();
    }
}

fn clear_box(box_: &gtk::Box) {
    while let Some(c) = box_.first_child() {
        box_.remove(&c);
    }
}

/// Run a blocking closure on a worker thread and deliver the result on the
/// main context via a lightweight poll timer.
pub(crate) fn spawn_task<T, F, C>(f: F, on_done: C)
where
    T: Send + 'static,
    F: FnOnce() -> T + Send + 'static,
    C: FnOnce(T) + 'static,
{
    let (tx, rx) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let _ = tx.send(f());
    });
    let cb = Rc::new(RefCell::new(Some(on_done)));
    glib::timeout_add_local(std::time::Duration::from_millis(50), move || {
        match rx.try_recv() {
            Ok(v) => {
                if let Some(cb) = cb.borrow_mut().take() {
                    cb(v);
                }
                glib::ControlFlow::Break
            }
            Err(std::sync::mpsc::TryRecvError::Disconnected) => glib::ControlFlow::Break,
            Err(_) => glib::ControlFlow::Continue,
        }
    });
}

// ---------------------------------------------------------------------------
// Window state
// ---------------------------------------------------------------------------

pub struct WeatherWindow {
    window: adw::ApplicationWindow,
    title_label: gtk::Label,
    carousel: adw::Carousel,
    bg: [gtk::Box; 2],
    bg_stack: gtk::Stack,
    bg_slot: Rc<RefCell<usize>>,
    fx: crate::fx::WeatherFx,
    pages: Rc<RefCell<HashMap<String, WeatherPage>>>,
    order: Rc<RefCell<Vec<String>>>,
    unit: Rc<RefCell<String>>,
    cache: Rc<RefCell<HashMap<String, Forecast>>>,
    /// When each cached forecast was fetched; drives stale-on-navigate and
    /// the hourly auto-refresh.
    fetched: Rc<RefCell<HashMap<String, std::time::Instant>>>,
    loading: Rc<RefCell<HashSet<String>>>,
    /// Promises already shouted about, so one incoming rain is notified
    /// once per run rather than once per refresh.
    notified: Rc<RefCell<HashSet<String>>>,
    /// Bumped whenever the cache is invalidated wholesale (a unit switch).
    /// Fetches started before the bump carry the old unit, so their results
    /// are dropped instead of clobbering the freshly reloaded pages.
    gen: Rc<Cell<u64>>,
    /// Set once the initial page has been restored; until then page-changed
    /// signals from startup must not overwrite the remembered location.
    restored: Rc<Cell<bool>>,
    /// Instant of the last startup restore. Page changes in the moments right
    /// after it are the carousel settling, not the user navigating, and must
    /// not overwrite the remembered location (a stray page-0 event used to
    /// write "home" over the city we had just restored).
    settled_at: Rc<RefCell<Option<std::time::Instant>>>,
    config: Rc<RefCell<Config>>,
    saved_box: gtk::Box,
    pub(crate) results_box: gtk::Box,
    pub(crate) search_entry: gtk::SearchEntry,
    split: adw::OverlaySplitView,
    search_pending: Rc<RefCell<Option<glib::SourceId>>>,
    hourly_mode: Rc<RefCell<HourlyMode>>,
    /// The city the keyboard last asked for. The carousel's own position is
    /// a float caught mid-glide right after a keypress, and stepping from
    /// that makes the second of two quick presses re-step from the first's
    /// starting point: a key that must be pressed one at a time is a laggy
    /// key. This is where the next Alt+arrow counts from.
    wanted: Rc<Cell<Option<usize>>>,
    /// The shortcuts window, built the first time it is asked for and kept:
    /// a second Ctrl+/ raises the one already there rather than opening a
    /// second copy of the same list.
    shortcuts: Rc<RefCell<Option<gtk::ShortcutsWindow>>>,
}

impl WeatherWindow {
    pub fn new(app: &adw::Application) -> Rc<WeatherWindow> {
        let window = adw::ApplicationWindow::builder()
            .application(app)
            // A desktop window, wide enough to keep the location sidebar
            // pinned; 430 px (a phone width from the early design) opened as a
            // narrow strip with the sidebar folded away.
            .default_width(
                std::env::var("WEATHER_TEST_WIDTH")
                    .ok()
                    .and_then(|s| s.parse().ok())
                    .unwrap_or(1080),
            )
            .default_height(780)
            .title("Weather")
            .build();
        window.add_css_class("weather-window");

        // ----- condition gradient (two layers, crossfaded) -----
        let bg_a = gtk::Box::builder().css_classes(["weather-bg", "bg-clear-day"]).build();
        let bg_b = gtk::Box::builder().css_classes(["weather-bg", "bg-clear-day"]).build();
        let bg_stack = gtk::Stack::builder()
            .transition_type(gtk::StackTransitionType::Crossfade)
            .transition_duration(900)
            .hexpand(true)
            .vexpand(true)
            .build();
        bg_stack.add_named(&bg_a, Some("a"));
        bg_stack.add_named(&bg_b, Some("b"));
        bg_stack.set_visible_child_name("a");

        // ----- carousel of location pages -----
        let carousel = adw::Carousel::builder()
            .allow_scroll_wheel(false)
            .hexpand(true)
            .vexpand(true)
            .build();

        // ----- sidebar (search + saved locations), macOS-style -----
        let search_entry = gtk::SearchEntry::builder()
            .placeholder_text("Search for a city")
            .margin_start(10)
            .margin_end(10)
            .margin_top(10)
            .margin_bottom(4)
            .build();
        let results_box = gtk::Box::builder()
            .orientation(gtk::Orientation::Vertical)
            .spacing(2)
            .build();
        let results_scroll = gtk::ScrolledWindow::builder()
            .vscrollbar_policy(gtk::PolicyType::Automatic)
            .propagate_natural_height(true)
            .max_content_height(260)
            .build();
        results_scroll.set_child(Some(&results_box));

        let saved_box = gtk::Box::builder()
            .orientation(gtk::Orientation::Vertical)
            .spacing(2)
            .margin_start(10)
            .margin_end(10)
            .margin_bottom(10)
            .build();
        let saved_scroll = gtk::ScrolledWindow::builder()
            .vscrollbar_policy(gtk::PolicyType::Automatic)
            .vexpand(true)
            .build();
        saved_scroll.set_child(Some(&saved_box));

        let sidebar = gtk::Box::builder()
            .orientation(gtk::Orientation::Vertical)
            .spacing(4)
            .css_classes(["sidebar"])
            .build();
        sidebar.append(&search_entry);
        sidebar.append(&results_scroll);
        sidebar.append(&gtk::Separator::builder().margin_top(4).margin_bottom(4).build());
        sidebar.append(
            &gtk::Label::builder()
                .label("SAVED")
                .css_classes(["section-header"])
                .xalign(0.0)
                .margin_start(18)
                .margin_top(4)
                .build(),
        );
        sidebar.append(&saved_scroll);

        let split = adw::OverlaySplitView::builder()
            .min_sidebar_width(230.0)
            .max_sidebar_width(300.0)
            .sidebar(&sidebar)
            .content(&carousel)
            .build();
        // Start collapsed for phone-width; the resize handler decides later.
        split.set_collapsed(true);

        // The gradient spans the whole window (including behind the header
        // bar); the transparent toolbar + split view float above it in an
        // overlay at the window root.
        let toolbar = adw::ToolbarView::new();
        toolbar.set_content(Some(&split));

        // ----- header -----
        let title_label = gtk::Label::builder()
            .label("Weather")
            .css_classes(["city-label"])
            .build();

        let locations_button = gtk::Button::builder()
            .icon_name("view-list-symbolic")
            .css_classes(["flat"])
            .tooltip_text("Show Locations")
            .action_name("win.locations")
            .build();
        let refresh_button = gtk::Button::builder()
            .icon_name("view-refresh-symbolic")
            .css_classes(["flat"])
            .tooltip_text("Refresh")
            .build();

        accessible(&refresh_button, "Refresh the weather");
        accessible(&locations_button, "Saved places");

        let menu = gio::Menu::new();
        let refresh_section = gio::Menu::new();
        refresh_section.append(Some("Refresh"), Some("win.refresh"));
        menu.append_section(None, &refresh_section);
        let unit_section = gio::Menu::new();
        unit_section.append(Some("° Celsius"), Some("win.unit::celsius"));
        unit_section.append(Some("° Fahrenheit"), Some("win.unit::fahrenheit"));
        menu.append_section(None, &unit_section);
        let alert_section = gio::Menu::new();
        let alerts_item = gio::MenuItem::new(Some("Rain Alerts"), Some("win.alerts"));
        alerts_item.set_attribute_value("toggle-type", Some(&"checkmark".to_variant()));
        alert_section.append_item(&alerts_item);
        menu.append_section(None, &alert_section);
        let about_section = gio::Menu::new();
        about_section.append(Some("Keyboard Shortcuts"), Some("win.shortcuts"));
        about_section.append(Some("About Weather"), Some("app.about"));
        about_section.append(Some("Quit"), Some("app.quit"));
        menu.append_section(None, &about_section);

        let menu_button = gtk::MenuButton::builder()
            .icon_name("open-menu-symbolic")
            .menu_model(&menu)
            .build();

        let header = adw::HeaderBar::builder().build();
        header.pack_start(&locations_button);
        header.set_title_widget(Some(&title_label));
        // AdwHeaderBar renders window controls itself (libadwaita >= 1.6);
        // do not add a Gtk::WindowControls manually.
        header.pack_end(&menu_button);
        header.pack_end(&refresh_button);
        toolbar.add_top_bar(&header);

        let outer = gtk::Overlay::new();
        outer.set_child(Some(&bg_stack));
        // Animated particles sit above the gradient but below the UI; they
        // are click-through (pass_events) so they never block the widgets.
        let fx = crate::fx::WeatherFx::new();
        set_frost_source(&fx);
        outer.add_overlay(&fx.area);
        outer.add_overlay(&toolbar);
        window.set_content(Some(&outer));

        // ----- assemble state -----
        let config = Rc::new(RefCell::new(Config::load()));
        let unit = Rc::new(RefCell::new(config.borrow().unit.clone()));
        let state = Rc::new(WeatherWindow {
            window: window.clone(),
            title_label,
            carousel,
            bg: [bg_a, bg_b],
            bg_stack,
            bg_slot: Rc::new(RefCell::new(0)),
            fx: fx.clone(),
            pages: Rc::new(RefCell::new(HashMap::new())),
            order: Rc::new(RefCell::new(Vec::new())),
            unit,
            cache: Rc::new(RefCell::new(HashMap::new())),
            fetched: Rc::new(RefCell::new(HashMap::new())),
            loading: Rc::new(RefCell::new(HashSet::new())),
            gen: Rc::new(Cell::new(0)),
            restored: Rc::new(Cell::new(false)),
            settled_at: Rc::new(RefCell::new(None)),
            config,
            saved_box,
            results_box,
            search_entry: search_entry.clone(),
            split,
            search_pending: Rc::new(RefCell::new(None)),
            notified: Rc::new(RefCell::new(HashSet::new())),
            hourly_mode: Rc::new(RefCell::new(HourlyMode::Conditions)),
            wanted: Rc::new(Cell::new(None)),
            shortcuts: Rc::new(RefCell::new(None)),
        });

        state.setup_actions();
        state.setup_signals(&search_entry, &refresh_button);

        // Responsive breakpoint: wide window keeps the sidebar pinned;
        // phone-width collapses it to a toggled overlay. GTK4 exposes no
        // resize signal, so poll the surface size (no-op when unchanged).
        let st = state.clone();
        glib::timeout_add_local(std::time::Duration::from_millis(300), move || {
            if let Some(surface) = st.window.surface() {
                st.split.set_collapsed(surface.width() < 700);
            }
            glib::ControlFlow::Continue
        });

        // ----- initial locations -----
        let initial: Vec<Location> = state.config.borrow().locations.clone();
        if initial.is_empty() {
            state.detect_and_seed();
        } else {
            for loc in initial {
                state.add_page(loc, false);
            }
            // Open on the page the user was looking at last time, not always
            // the first. The flag is raised only after the jump, so this
            // initial page change is not mistaken for user navigation.
            state.update_saved_list();
            // Open on the page the user was looking at last time. Deferred to
            // the window's map signal: AdwCarousel ignores scroll_to while
            // unmapped, and the queued page-0 event that follows would then
            // overwrite the remembered city with the first one. The restored
            // flag gates persistence until this has actually happened.
            let st3 = state.clone();
            state.window.connect_map(move |_| {
                if st3.restored.get() {
                    return; // re-map after unmap: nothing to do
                }
                if std::env::var("WEATHER_TEST_DUMP").is_ok() {
                    eprintln!("[test] window mapped, restoring last page");
                }
                st3.restore_last_page();
                st3.restored.set(true);
                st3.update_saved_list();
                st3.update_title();
            });
            // Debug hook: jump to a location later, to exercise the
            // settle-and-remember path (pairs with WEATHER_TEST_DUMP).
            if let Ok(id) = std::env::var("WEATHER_TEST_SELECT") {
                let st2 = state.clone();
                glib::timeout_add_local_once(std::time::Duration::from_millis(6_000), move || {
                    eprintln!("[test] selecting {id}");
                    st2.select_location(&id);
                });
            }
        }
        state.window.present();
        state
    }

    /// Re-focus the window when the app is launched again from the shell.
    pub fn present(&self) {
        self.window.present();
    }

    // -- actions & signals --------------------------------------------------

    fn setup_actions(self: &Rc<Self>) {
        let st = self.clone();
        let refresh = gio::SimpleAction::new("refresh", None);
        refresh.connect_activate(move |_, _| {
            st.refresh_current();
        });
        self.window.add_action(&refresh);

        let st = self.clone();
        let unit_action = gio::SimpleAction::new_stateful(
            "unit",
            Some(&glib::VariantTy::STRING),
            &st.unit.borrow().clone().to_variant(),
        );
        unit_action.connect_activate(move |action, value| {
            let Some(v) = value.and_then(|v| v.str().map(|s| s.to_string())) else {
                return;
            };
            // The menu draws its radio from the action's state, and a
            // SimpleAction never changes that state by itself: without this
            // the tick stays on whichever unit the app started with.
            action.set_state(&v.clone().to_variant());
            if *st.unit.borrow() == v {
                return;
            }
            *st.unit.borrow_mut() = v.clone();
            st.config.borrow_mut().unit = v.clone();
            st.config.borrow().save();
            st.reload_all();
        });
        self.window.add_action(&unit_action);

        // Debug hook: switch to the given unit and report the action state,
        // which is what the menu draws its radio from. A stateful action left
        // untouched keeps the tick on whichever entry the app started with.
        if let Ok(want) = std::env::var("WEATHER_TEST_UNIT") {
            let act = unit_action.clone();
            let st2 = self.clone();
            glib::timeout_add_local_once(std::time::Duration::from_millis(4_000), move || {
                act.activate(Some(&want.as_str().to_variant()));
                eprintln!(
                    "[test] unit -> {want} state={:?} unit={:?}",
                    act.state().and_then(|v| v.str().map(|s| s.to_string())),
                    *st2.unit.borrow(),
                );
            });
        }

        let st = self.clone();
        let locations = gio::SimpleAction::new("locations", None);
        locations.connect_activate(move |_, _| {
            st.split.set_show_sidebar(!st.split.shows_sidebar());
        });
        self.window.add_action(&locations);

        // Rain alerts: the switch the metainfo promises. A SimpleAction
        // never changes its own state, so the checkmark is set by hand —
        // same lesson the unit radios learned.
        let st = self.clone();
        let alerts = gio::SimpleAction::new_stateful(
            "alerts",
            Some(&glib::VariantTy::BOOLEAN),
            &st.config.borrow().notify_enabled.to_variant(),
        );
        let alerts_state = alerts.clone();
        alerts.connect_activate(move |_, _| {
            let on = !alerts_state
                .state()
                .and_then(|v| v.get::<bool>())
                .unwrap_or(true);
            alerts_state.set_state(&on.to_variant());
            st.config.borrow_mut().notify_enabled = on;
            st.config.borrow().save();
            if !on {
                st.notified.borrow_mut().clear();
            }
        });
        self.window.add_action(&alerts);

        // The strip's three faces, on the keyboard. The words are the
        // buttons' own words, so Ctrl+2 and the button under a mouse are one
        // gesture arriving by two doors.
        let st = self.clone();
        let mode_action = gio::SimpleAction::new("mode", Some(&glib::VariantTy::STRING));
        mode_action.connect_activate(move |_, value| {
            let Some(want) = value.and_then(|v| v.str().map(|s| s.to_string())) else {
                return;
            };
            if let Some(m) = HourlyMode::from_name(&want) {
                st.set_hourly_mode(m);
            }
        });
        self.window.add_action(&mode_action);

        // Cities walk with Alt and an arrow, and wrap at both ends: a list
        // you have to look at in order to leave is not a list you can leave.
        for (name, dir) in [("prev-city", -1i64), ("next-city", 1i64)] {
            let st = self.clone();
            let a = gio::SimpleAction::new(name, None);
            a.connect_activate(move |_, _| st.step_city(dir));
            self.window.add_action(&a);
        }

        // The keys, on screen — built from the same table that binds them.
        let st = self.clone();
        let keys = gio::SimpleAction::new("shortcuts", None);
        keys.connect_activate(move |_, _| st.show_shortcuts());
        self.window.add_action(&keys);

        // Debug hook: drive the keyboard's own paths from a launch. The
        // accelerators are GTK's plumbing over these very actions, so
        // pressing them here is what a key would do.
        if std::env::var("WEATHER_TEST_KEYS").is_ok() {
            let st = self.clone();
            glib::timeout_add_local_once(std::time::Duration::from_millis(4_000), move || {
                match gtk::prelude::ActionMapExt::lookup_action(&st.window, "mode") {
                    Some(mode) => {
                        mode.activate(Some(&"wind".to_variant()));
                        eprintln!(
                            "[test] win.mode::wind -> {:?}",
                            *st.hourly_mode.borrow()
                        );
                        if let Some(page) = st
                            .current_id()
                            .and_then(|id| st.pages.borrow().get(&id).cloned())
                        {
                            match page.strip.borrow().as_ref() {
                                Some(ctl) => eprintln!(
                                    "[test] pressed buttons: {:?}",
                                    ctl.btns.iter().map(|b| b.is_active()).collect::<Vec<_>>()
                                ),
                                None => eprintln!("[test] the visible page has no strip"),
                            }
                        }
                    }
                    None => eprintln!("[test] no win.mode action to press"),
                }
            });
            let st = self.clone();
            glib::timeout_add_local_once(std::time::Duration::from_millis(5_500), move || {
                st.step_city(1);
                st.step_city(1);
                st.step_city(-1);
            });
            let st = self.clone();
            glib::timeout_add_local_once(std::time::Duration::from_millis(7_500), move || {
                eprintln!(
                    "[test] city keys: two forward and one back lands on {}",
                    st.carousel.position()
                );
            });
            // The strip's four keys, pressed the way the window's own
            // capture-phase controller presses them, with the strip measured
            // between each. This is the one thing no unit test can do: it
            // needs the adjustment GTK made, not one built in a test.
            let st = self.clone();
            glib::timeout_add_local_once(std::time::Duration::from_millis(8_600), move || {
                let geo = |st: &Rc<WeatherWindow>| -> String {
                    match st
                        .current_id()
                        .and_then(|id| st.pages.borrow().get(&id).cloned())
                        .and_then(|p| p.strip.borrow().clone())
                    {
                        Some(ctl) => {
                            let a = ctl.scroll.hadjustment();
                            format!(
                                "value={:.0} page={:.0} upper={:.0} cells={}",
                                a.value(),
                                a.page_size(),
                                a.upper(),
                                ctl.cells.get()
                            )
                        }
                        None => "no strip on this page".to_string(),
                    }
                };
                let who = |st: &Rc<WeatherWindow>| -> String {
                    GtkWindowExt::focus(&st.window)
                        .map(|w| {
                            w.clone()
                                .upcast::<glib::Object>()
                                .type_()
                                .name()
                                .to_string()
                        })
                        .unwrap_or_else(|| "nothing".to_string())
                        .rsplit("::")
                        .next()
                        .unwrap_or("?")
                        .to_string()
                };
                let steps: Vec<(&str, gtk::gdk::Key)> = vec![
                    ("Right", gtk::gdk::Key::Right),
                    ("Right", gtk::gdk::Key::Right),
                    ("Right", gtk::gdk::Key::Right),
                    ("Right", gtk::gdk::Key::Right),
                    ("End", gtk::gdk::Key::End),
                    ("Home", gtk::gdk::Key::Home),
                    ("Up", gtk::gdk::Key::Up),
                ];
                let done = Rc::new(Cell::new(0usize));
                let last = Rc::new(RefCell::new("start".to_string()));
                glib::timeout_add_local(std::time::Duration::from_millis(400), move || {
                    eprintln!(
                        "[test] after {:>5}: {} focus={}",
                        *last.borrow(),
                        geo(&st),
                        who(&st)
                    );
                    let i = done.get();
                    if i >= steps.len() {
                        // And with a text cursor in hand the same keys must be
                        // handed back: ← in the search box is a cursor.
                        st.search_entry.grab_focus();
                        let took = st.strip_keys(gtk::gdk::Key::Right);
                        eprintln!(
                            "[test] search box focused: strip took the key={} focus={}",
                            took,
                            who(&st)
                        );
                        return glib::ControlFlow::Break;
                    }
                    let (name, key) = steps[i];
                    let took = st.strip_keys(key);
                    *last.borrow_mut() = format!("{}{}", name, if took { "" } else { "?" });
                    done.set(i + 1);
                    glib::ControlFlow::Continue
                });
            });
        }

        // Debug hook: open the shortcuts window, report that GTK really
        // mapped it, and take it back down again the way a user would —
        // because "it opened" meant nothing the last time this was checked.
        if std::env::var("WEATHER_TEST_SHORTCUTS").is_ok() {
            let st = self.clone();
            glib::timeout_add_local_once(std::time::Duration::from_millis(4_000), move || {
                st.show_shortcuts();
            });
            let st = self.clone();
            glib::timeout_add_local_once(std::time::Duration::from_millis(7_000), move || {
                st.test_shortcuts();
            });
        }

        // Debug hook: prove the whole notifier path from a launch, portal
        // and all.
        if std::env::var("WEATHER_TEST_NOTIFY").is_ok() {
            let win = self.window.clone();
            glib::timeout_add_local_once(std::time::Duration::from_millis(4_000), move || {
                eprintln!("[test] firing a test notification");
                if let Some(app) = win.application() {
                    crate::notify::send(
                        &app,
                        "weather-test",
                        "Rain approaching",
                        "Test: light rain starting in 45 min  ·  from WEATHER_TEST_NOTIFY",
                    );
                }
            });
        }

        // App-level actions
        let win = self.window.clone();
        let about = gio::SimpleAction::new("about", None);
        // One About window at a time: re-activating the menu item raises the
        // existing one instead of stacking another on top of it.
        let shown: Rc<RefCell<Option<glib::WeakRef<adw::AboutWindow>>>> =
            Rc::new(RefCell::new(None));
        about.connect_activate(move |_, _| {
            if let Some(existing) = shown.borrow().as_ref().and_then(|w| w.upgrade()) {
                existing.present();
                return;
            }
            // AdwAboutWindow, not GtkAboutDialog: this is a libadwaita app, and
            // every fact here is a real builder method rather than a property
            // name spelled by hand (an unknown one used to abort the app).
            let dialog = adw::AboutWindow::builder()
                .transient_for(&win)
                .modal(true)
                .application_name("Weather")
                .application_icon("com.github.marcvernet.Weather")
                .version(env!("CARGO_PKG_VERSION"))
                .comments("Beautiful weather forecasts, in the style of Apple Weather.\n\nForecast & air-quality data by Open-Meteo.com. Location by ipwho.is. Coastlines from Natural Earth. Moon texture courtesy of NASA.")
                .developer_name("Marc Vernet")
                .developers(["Marc Vernet"])
                .copyright("Copyright © 2026 Marc Vernet")
                .license_type(gtk::License::MitX11)
                .website("https://github.com/marcvernet/Weather")
                .issue_url("https://github.com/marcvernet/Weather/issues")
                .build();
            let handle = glib::WeakRef::<adw::AboutWindow>::new();
            handle.set(Some(&dialog));
            *shown.borrow_mut() = Some(handle);
            dialog.present();
        });
        self.window.application().unwrap().add_action(&about);

        let win = self.window.clone();
        let quit = gio::SimpleAction::new("quit", None);
        quit.connect_activate(move |_, _| {
            // An open AdwDialog intercepts window closes (it closes itself
            // instead) and its animated path can stall, leaving the window
            // permanently unclosable. Dismiss it immediately first, then the
            // window closes like any dialog-free app.
            OPEN_DETAIL.with(|d| {
                if let Some(dlg) = d.borrow_mut().take() {
                    dlg.force_close();
                }
            });
            win.close();
        });
        self.window.application().unwrap().add_action(&quit);
    }

    fn setup_signals(
        self: &Rc<Self>,
        search_entry: &gtk::SearchEntry,
        refresh_button: &gtk::Button,
    ) {
        // The strip's keys, claimed at the top of the house: a capture-phase
        // controller on the window sees a key before any widget below it
        // does, which is the only way ← and → can be given to the strip while
        // the focus is wherever the user last left it.
        let strip_keys = gtk::EventControllerKey::new();
        strip_keys.set_propagation_phase(gtk::PropagationPhase::Capture);
        let st = self.clone();
        strip_keys.connect_key_pressed(move |_, key, _code, mods| {
            let held = gtk::gdk::ModifierType::ALT_MASK
                | gtk::gdk::ModifierType::CONTROL_MASK
                | gtk::gdk::ModifierType::SUPER_MASK
                | gtk::gdk::ModifierType::META_MASK
                | gtk::gdk::ModifierType::HYPER_MASK;
            if mods.intersects(held) {
                // Alt+arrow is the cities', Ctrl+something is somebody else's.
                return glib::Propagation::Proceed;
            }
            if st.strip_keys(key) {
                glib::Propagation::Stop
            } else {
                glib::Propagation::Proceed
            }
        });
        self.window.add_controller(strip_keys);

        let st = self.clone();
        self.carousel.connect_page_changed(move |_carousel, position| {
            // A swipe is the user picking a city too: the keyboard follows
            // it rather than the page it was on before the finger moved.
            st.wanted.set(Some(position as usize));
            st.update_title();
            st.update_saved_list();
            if let Some(id) = st.current_id() {
                st.ensure_loaded(&id);
            }
            // Remember where the user landed, but wait for the swipe to settle
            // so flinging past three cities stores only the one you stop on.
            if st.restored.get() {
                let st2 = st.clone();
                glib::timeout_add_local_once(std::time::Duration::from_millis(400), move || {
                    st2.remember_current_page(false);
                });
            }
        });

        let st = self.clone();
        refresh_button.connect_clicked(move |_| {
            st.refresh_current();
        });

        // The hourly pulse: the visible city is refetched in the background
        // once its data is an hour old, even if nobody presses refresh.
        // Checked every ten minutes (so worst case a refresh lands at 70
        // minutes), never while the window is hidden, and quietly — the
        // current page stays up until the new data is in hand.
        let st_h = self.clone();
        glib::timeout_add_local(std::time::Duration::from_secs(10 * 60), move || {
            // A hidden window fetches only when the user has asked to be
            // told about rain: a notification needs data fresher than the
            // last time the window happened to be open. Nobody asked for
            // background traffic they did not.
            if !st_h.window.is_mapped() && !st_h.config.borrow().notify_enabled {
                return glib::ControlFlow::Continue;
            }
            if let Some(id) = st_h.current_id() {
                if st_h.loading.borrow().contains(&id) {
                    return glib::ControlFlow::Continue;
                }
                let stale = st_h
                    .fetched
                    .borrow()
                    .get(&id)
                    .is_some_and(|t| t.elapsed() >= Self::HOURLY_STALE);
                if stale {
                    st_h.load(&id, true, false);
                }
            }
            glib::ControlFlow::Continue
        });

        // Flush the visible page to disk on quit, in case a swipe is still
        // inside the settle debounce above.
        let st = self.clone();
        self.window.connect_close_request(move |_| {
            st.remember_current_page(true);
            OPEN_DETAIL.with(|d| {
                if let Some(dlg) = d.borrow_mut().take() {
                    dlg.force_close();
                }
            });
            glib::Propagation::Proceed
        });
        // Belt and braces: quit paths that destroy the window without running
        // close-request must still not leave the dialog native alive.
        self.window.connect_destroy(|_| {
            OPEN_DETAIL.with(|d| {
                if let Some(dlg) = d.borrow_mut().take() {
                    dlg.force_close();
                }
            });
        });

        let st = self.clone();
        search_entry.connect_changed(move |e| {
            let text = e.text().to_string();
            if let Some(id) = st.search_pending.borrow_mut().take() {
                // The one-shot timer may already have fired; removing a dead
                // source id panics. Look it up first and destroy it safely.
                if let Some(src) = glib::MainContext::default().find_source_by_id(&id) {
                    src.destroy();
                }
            }
            let st2 = st.clone();
            let id = glib::timeout_add_local_once(
                std::time::Duration::from_millis(350),
                move || {
                    st2.run_search(&text);
                },
            );
            *st.search_pending.borrow_mut() = Some(id);
        });
    }

    // -- location management -------------------------------------------------

    fn detect_and_seed(self: &Rc<Self>) {
        let seed = Location {
            id: "seed-san-francisco".into(),
            name: "San Francisco".into(),
            admin: Some("California".into()),
            country: Some("United States".into()),
            latitude: 37.7749,
            longitude: -122.4194,
            is_home: false,
        };
        self.add_page(seed, false);
        self.update_saved_list();

        if self.config.borrow().geo_declined {
            return;
        }
        let st = self.clone();
        spawn_task(
            || api::detect_my_location(),
            move |loc: Option<Location>| {
                if let Some(loc) = loc {
                    let exists = st.order.borrow().iter().any(|id| id == "home");
                    if !exists {
                        st.insert_page(0, loc.clone());
                        {
                            let mut cfg = st.config.borrow_mut();
                            cfg.locations.insert(0, loc);
                        }
                        st.config.borrow().save();
                        st.update_title();
                        st.update_saved_list();
                    }
                }
            },
        );
    }

    fn add_page(self: &Rc<Self>, loc: Location, select: bool) {
        let id = loc.id.clone();
        if self.pages.borrow().contains_key(&id) {
            if select {
                self.select_location(&id);
            }
            return;
        }
        let page = WeatherPage::new(loc.clone());
        self.pages.borrow_mut().insert(id.clone(), page.clone());
        self.order.borrow_mut().push(id.clone());
        self.carousel.append(&page.root);
        if select {
            self.carousel.scroll_to(&page.root, true);
        }
        self.ensure_loaded(&id);
        self.update_title();
    }

    fn insert_page(self: &Rc<Self>, position: usize, loc: Location) {
        let id = loc.id.clone();
        let page = WeatherPage::new(loc.clone());
        self.pages.borrow_mut().insert(id.clone(), page.clone());
        let idx = position.min(self.order.borrow().len());
        self.order.borrow_mut().insert(idx, id.clone());
        self.carousel.insert(&page.root, idx as i32);
        self.ensure_loaded(&id);
    }

    fn remove_location(self: &Rc<Self>, id: &str) {
        if id == "home" {
            // The geolocated city is not removable — its sidebar button is a
            // refresh, and deleting it would only have the detector put it
            // straight back on the next start.
            return;
        }
        if self.order.borrow().len() <= 1 {
            return; // always keep at least one location
        }
        let Some(page) = self.pages.borrow().get(id).cloned() else { return };
        self.carousel.remove(&page.root);
        self.pages.borrow_mut().remove(id);
        self.cache.borrow_mut().remove(id);
        self.loading.borrow_mut().remove(id);
        // NOTE: compute `position` outside the `if let`. In edition 2021 the
        // temporary from the scrutinee (`self.order.borrow()`) lives until the
        // end of the whole `if let` statement — including its body — so the
        // borrow_mut() below used to trip "RefCell already borrowed" and abort.
        let position = self.order.borrow().iter().position(|x| x == id);
        if let Some(i) = position {
            self.order.borrow_mut().remove(i);
        }
        {
            let mut cfg = self.config.borrow_mut();
            cfg.locations.retain(|l| l.id != id);
            // Defensive: the list should never be without a home. (The
            // geolocated one cannot be deleted, so this only matters for
            // configs that somehow lack an is_home entry.)
            if !cfg.locations.iter().any(|l| l.is_home) {
                if let Some(first) = cfg.locations.first_mut() {
                    first.is_home = true;
                }
            }
        }
        self.config.borrow().save();
        self.update_saved_list();
        self.update_title();
    }

    fn add_search_result(self: &Rc<Self>, place: api::PlaceResult) {
        let id = format!("{:.4},{:.4}", place.latitude, place.longitude);
        let loc = Location {
            id: id.clone(),
            name: place.name.clone(),
            admin: place.admin1.clone(),
            country: place.country.clone(),
            latitude: place.latitude,
            longitude: place.longitude,
            is_home: false,
        };
        {
            let mut cfg = self.config.borrow_mut();
            if !cfg.locations.iter().any(|l| l.id == id) {
                cfg.locations.push(loc.clone());
            }
        }
        self.config.borrow().save();
        self.add_page(loc, true);
        self.update_saved_list();
        clear_box(&self.results_box);
        self.search_entry.set_text("");
        if self.split.is_collapsed() {
            self.split.set_show_sidebar(false);
        }
    }

    /// Scroll the carousel to the page that was visible when the app last
    /// closed. Falls back to home, then the first location, if the remembered
    /// id no longer exists (it was removed, or the config predates the field).
    fn restore_last_page(self: &Rc<Self>) {
        let want = self.config.borrow().last_location.clone();
        let target = want
            .as_deref()
            .filter(|id| self.pages.borrow().contains_key(*id))
            .map(|s| s.to_string())
            .or_else(|| {
                let cfg = self.config.borrow();
                cfg.locations
                    .iter()
                    .find(|l| l.is_home)
                    .map(|l| l.id.clone())
                    .or_else(|| cfg.locations.first().map(|l| l.id.clone()))
            });
        if let Some(id) = target {
            if let Some(page) = self.pages.borrow().get(&id).cloned() {
                // animate = false: the window is not visible yet, so this is
                // the initial position, not a navigation the user should watch.
                self.carousel.scroll_to(&page.root, false);
                self.ensure_loaded(&id);
                *self.settled_at.borrow_mut() = Some(std::time::Instant::now());
                // AdwCarousel applies an unanimated scroll on the next frame,
                // and a layout change landing in that gap (pages swapping
                // spinner→content, which is exactly what happens at startup)
                // can drop it. Re-assert a couple of times until settled.
                for delay in [150u64, 450] {
                    let carousel = self.carousel.clone();
                    let root = page.root.clone();
                    glib::timeout_add_local_once(std::time::Duration::from_millis(delay), move || {
                        carousel.scroll_to(&root, false);
                    });
                }
                if std::env::var("WEATHER_TEST_DUMP").is_ok() {
                    eprintln!(
                        "[test] restored to {id}, position={}",
                        self.carousel.position()
                    );
                }
            }
        }
    }

    /// Persist the page currently on screen so the next start reopens here.
    /// `force` (used at shutdown) bypasses the settle guard.
    fn remember_current_page(self: &Rc<Self>, force: bool) {
        // Ignore the carousel settling after the startup restore — a stray
        // page-0 event used to write "home" over the city just restored.
        if !force {
            if let Some(at) = *self.settled_at.borrow() {
                if at.elapsed() < std::time::Duration::from_millis(1_200) {
                    return;
                }
            }
        }
        if let Some(id) = self.current_id() {
            if self.config.borrow().last_location.as_deref() != Some(id.as_str()) {
                self.config.borrow_mut().last_location = Some(id);
                self.config.borrow().save();
            }
        }
    }

    fn select_location(self: &Rc<Self>, id: &str) {
        if let Some(page) = self.pages.borrow().get(id) {
            // Whatever the carousel says while it glides, this is the city
            // now asked for, and the place the arrow keys count from.
            self.wanted.set(self.order.borrow().iter().position(|o| o == id));
            self.carousel.scroll_to(&page.root, true);
            self.ensure_loaded(id);
        }
        // Close the overlay sidebar on phone-width after picking a city.
        if self.split.is_collapsed() {
            self.split.set_show_sidebar(false);
        }
    }

    fn current_id(&self) -> Option<String> {
        let pos = self.carousel.position();
        self.order.borrow().get(pos as usize).cloned()
    }

    fn update_title(&self) {
        if let Some(id) = self.current_id() {
            if let Some(page) = self.pages.borrow().get(&id) {
                self.title_label.set_text(&page.location.name);
                return;
            }
        }
        self.title_label.set_text("Weather");
    }

    /// Debug: print widget allocations (used by the WEATHER_TEST_DUMP hook).
    pub(crate) fn test_dump(&self) {
        let w = self.window.surface().map(|s| s.width()).unwrap_or(-1);
        let (cw, ch) = (self.carousel.width(), self.carousel.height());
        eprintln!(
            "[test] window width {w}, carousel {}x{}, collapsed={} shows={} position={}",
            cw,
            ch,
            self.split.is_collapsed(),
            self.split.shows_sidebar(),
            self.carousel.position(),
        );
        for id in self.order.borrow().iter() {
            if let Some(page) = self.pages.borrow().get(id) {
                eprintln!("[test]   page {id}: {}x{}", page.root.width(), page.root.height());
            }
        }
    }

    // -- fetching -------------------------------------------------------------

    /// Weather older than this is considered stale when the user navigates
    /// to a city: the screen keeps showing it while a silent refresh runs.
    const NAV_STALE: std::time::Duration = std::time::Duration::from_secs(30 * 60);
    /// The visible city is refreshed automatically once its data is this old.
    const HOURLY_STALE: std::time::Duration = std::time::Duration::from_secs(60 * 60);

    fn ensure_loaded(self: &Rc<Self>, id: &str) {
        if self.loading.borrow().contains(id) {
            return;
        }
        let cached = self.cache.borrow().get(id).cloned();
        if let Some(fc) = cached {
            if let Some(page) = self.pages.borrow().get(id) {
                self.populate(page, &fc);
            }
            // Stale-on-navigate: the city is on screen and its data is from
            // another era — fetch again quietly, swapping the content in when
            // it arrives (and keeping what's on screen if it does not).
            let stale = self
                .fetched
                .borrow()
                .get(id)
                .is_some_and(|t| t.elapsed() >= Self::NAV_STALE);
            if stale {
                self.load(id, true, false);
            }
            return;
        }
        self.load(id, false, true);
    }

    /// Fetch (re)load a city. `quiet` keeps the current content on screen —
    /// no spinner, no error page — for background refreshes; it only swaps
    /// the page when better data actually arrives. `serve_disk` lets the
    /// last good forecast on disk go up immediately, under the pill, in
    /// place of a spinner — the cold-start path, so a train with no signal
    /// opens on the truth from an hour ago rather than on nothing. A
    /// deliberate refresh passes false and earns its spinner honestly.
    fn load(self: &Rc<Self>, id: &str, quiet: bool, serve_disk: bool) {
        let Some(page) = self.pages.borrow().get(id).cloned() else { return };
        let unit = self.unit.borrow().clone();
        let key = api::cache_key(page.location.latitude, page.location.longitude, &unit);
        if !quiet {
            let served = serve_disk
                && !self.cache.borrow().contains_key(id)
                && self.serve_disk_copy(id, &key);
            if !served {
                page.show_loading();
            }
        }
        self.loading.borrow_mut().insert(id.to_string());
        let my_gen = self.gen.get();
        let loc = page.location.clone();
        let st = self.clone();
        let id2 = id.to_string();
        spawn_task(
            move || api::fetch_forecast(loc.latitude, loc.longitude, &unit),
            move |res: api::ApiResult<Forecast>| {
                // The cache was invalidated (unit switch) after this fetch
                // started, so its data is in the old unit — drop it.
                if st.gen.get() != my_gen {
                    return;
                }
                st.loading.borrow_mut().remove(&id2);
                match res {
                    Ok(fc) => {
                        // Today's truth goes to the disk before the screen:
                        // the next bad connection starts from here.
                        api::save_forecast(&key, &fc);
                        st.cache.borrow_mut().insert(id2.clone(), fc.clone());
                        st.fetched.borrow_mut().insert(id2.clone(), std::time::Instant::now());
                        // Populate whenever it lands — adjacent carousel pages
                        // are visible on wide windows and must not spin forever.
                        if let Some(page) = st.pages.borrow().get(&id2) {
                            page.set_stale(None);
                            st.populate(page, &fc);
                        }
                    }
                    Err(e) => {
                        eprintln!("weather: fetch failed for {id2}: {e}");
                        // The screen keeps whatever it can. A failed load
                        // serves the disk copy under the pill; a failed
                        // background refresh leaves the live data up and
                        // merely admits its age if it has one. The error
                        // page is what is left when there is nothing to
                        // keep at all.
                        if st.pages.borrow().contains_key(&id2) {
                            if !quiet {
                                if !st.serve_disk_copy(&id2, &key) {
                                    if let Some(page) = st.pages.borrow().get(&id2) {
                                        page.show_error();
                                    }
                                }
                            } else {
                                st.mark_age(&id2);
                            }
                        }
                    }
                }
            },
        );
    }

    /// Put the disk copy of a city's last good forecast on screen, pill
    /// included. False when there is no usable one: a forecast from
    /// before the working day is not a forecast.
    fn serve_disk_copy(self: &Rc<Self>, id: &str, key: &str) -> bool {
        let Some((at, fc)) = api::load_forecast(key) else {
            return false;
        };
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_secs() as i64)
            .unwrap_or(at);
        let age_min = (now - at).max(0) / 60;
        if age_min > 12 * 60 {
            return false;
        }
        let Some(page) = self.pages.borrow().get(id).cloned() else {
            return false;
        };
        self.cache.borrow_mut().insert(id.to_string(), fc.clone());
        self.fetched.borrow_mut().insert(
            id.to_string(),
            std::time::Instant::now() - std::time::Duration::from_secs(age_min as u64 * 60),
        );
        self.populate(&page, &fc);
        page.set_stale(Some(&stale_text(&fc.current.time, age_min)));
        true
    }

    /// A background refresh failed. Data young enough to still be the
    /// truth says nothing; data past the hour has earned the pill.
    fn mark_age(self: &Rc<Self>, id: &str) {
        let Some(age_min) = self
            .fetched
            .borrow()
            .get(id)
            .map(|t| t.elapsed().as_secs() as i64 / 60)
        else {
            return;
        };
        if age_min < Self::HOURLY_STALE.as_secs() as i64 / 60 {
            return;
        }
        let page = self.pages.borrow().get(id).cloned();
        let fc = self.cache.borrow().get(id).cloned();
        if let (Some(page), Some(fc)) = (page, fc) {
            page.set_stale(Some(&stale_text(&fc.current.time, age_min)));
        }
    }

    /// Press one of the strip's faces: the mode, its button, the cells and
    /// the ten-day list all follow, exactly as if the button had been
    /// clicked. A page still spinning has no strip to press yet — it is
    /// simply born in the mode asked for when its data arrives.
    fn set_hourly_mode(&self, mode: HourlyMode) {
        *self.hourly_mode.borrow_mut() = mode;
        let Some(id) = self.current_id() else { return };
        let Some(page) = self.pages.borrow().get(&id).cloned() else {
            return;
        };
        let Some(ctl) = page.strip.borrow().as_ref().cloned() else {
            return;
        };
        for (b, m) in ctl.btns.iter().zip(MODE_ORDER) {
            b.set_active(m == mode);
        }
        (ctl.rebuild)();
        (ctl.daily)();
    }

    /// Alt+← / Alt+→: the neighbouring city, wrapping at the ends.
    fn step_city(self: &Rc<Self>, dir: i64) {
        let order = self.order.borrow().clone();
        let here = self
            .wanted
            .get()
            .filter(|i| *i < order.len())
            .or_else(|| self.current_id().and_then(|id| order.iter().position(|o| *o == id)));
        if let Some(i) = city_step(order.len(), here, dir) {
            self.wanted.set(Some(i));
            let id = order[i].clone();
            drop(order);
            self.select_location(&id);
        }
    }

    /// What the shortcuts window is really made of, and whether it lets
    /// itself be put away. GTK assembles the inside of a GtkShortcutsWindow
    /// itself, so the only way to know what is in there — and whether the
    /// thing can still be closed — is to look and then close it.
    fn test_shortcuts(self: &Rc<Self>) {
        let held = self.shortcuts.borrow().clone();
        let Some(win) = held.as_ref() else {
            eprintln!("[test] no shortcuts window was ever built");
            return;
        };
        let w: &gtk::Widget = win.upcast_ref();
        let rows = find_widgets_in(w, &|x| x.downcast_ref::<gtk::ListBoxRow>().is_some());
        let switches = find_widgets_in(w, &|x| x.downcast_ref::<gtk::StackSwitcher>().is_some());
        let menus = find_widgets_in(w, &|x| x.downcast_ref::<gtk::MenuButton>().is_some());
        let secs = find_widgets_in(w, &|x| x.downcast_ref::<gtk::ShortcutsSection>().is_some());
        let shots = find_widgets_in(w, &|x| x.downcast_ref::<gtk::ShortcutsShortcut>().is_some());
        eprintln!(
            "[test] shortcuts {}x{} mapped={} sections={} rows={} shortcuts={} switchers={} menubuttons={}",
            w.width(),
            w.height(),
            w.is_mapped(),
            secs.len(),
            rows.len(),
            shots.len(),
            switches.len(),
            menus.len()
        );
        // Count the close requests, and let them through: answering "I
        // handled this" to a close request is itself one way to keep a
        // window stuck on screen, so the counter only watches.
        let seen = Rc::new(Cell::new(0u32));
        {
            let seen = Rc::clone(&seen);
            win.connect_close_request(move |_| {
                seen.set(seen.get() + 1);
                glib::Propagation::Proceed
            });
        }
        // The selector is what used to wedge this window: a popover in the
        // header whose rows you click, after which nothing was clickable any
        // more. With one section GTK has nothing to put in it.
        for m in &menus {
            let mut chain = String::new();
            let mut p = m.clone().upcast::<gtk::Widget>().parent();
            while let Some(q) = p {
                let name = q
                    .clone()
                    .upcast::<glib::Object>()
                    .type_()
                    .name()
                    .to_string();
                chain.push_str(&format!(" < {}", name.rsplit("::").next().unwrap_or("?")));
                p = q.parent();
            }
            eprintln!(
                "[test] selector-ish menu button: visible={} mapped={} sensitive={} can_focus={} at {}",
                m.is_visible(),
                m.is_mapped(),
                m.is_sensitive(),
                m.can_focus(),
                chain
            );
        }
        // The rows of that popover, if any, and the one row of the search
        // list: clicking into what used to be the trap must leave the window
        // mapped and still answer to being put away.
        for r in &rows {
            if let Some(row) = r.downcast_ref::<gtk::ListBoxRow>() {
                row.activate();
            }
        }
        eprintln!("[test] after clicking every row: mapped={}", w.is_mapped());
        // Whether the controls that put this window away can be reached at
        // all: GTK builds the cross with can-focus off, and a window whose
        // close button no key can reach is a window you must mouse away.
        for b in find_widgets_in(w, &|x| {
            x.downcast_ref::<gtk::Button>()
                .map(|b| b.action_name().is_some() || b.css_classes().iter().any(|c| c.as_str() == "close"))
                == Some(true)
        }) {
            let b = b.downcast_ref::<gtk::Button>().unwrap();
            eprintln!(
                "[test] control action={:?} can_focus={} visible={}",
                b.action_name(),
                b.can_focus(),
                b.is_visible()
            );
        }
        // The window's own cross, found by the action it carries. The tree
        // holds a second window-close-symbolic belonging to nothing, and
        // pressing that would prove only that the picture is there.
        let close = find_widgets_in(w, &|x| {
            x.downcast_ref::<gtk::Button>()
                .map(|b| b.action_name().map(|a| a.as_str() == "window.close") == Some(true))
                == Some(true)
        })
        .first()
        .and_then(|b| b.clone().downcast::<gtk::Button>().ok());
        // Three ways of putting the window away, each on a freshly opened
        // window and each given a moment to land: the cross a pointer
        // presses, Escape's own binding (which ends in gtk_window_close),
        // and reopening afterwards — a window that closes once and never
        // comes back is only half fixed.
        let st = self.clone();
        let win = win.clone();
        glib::timeout_add_local_once(std::time::Duration::from_millis(150), move || {
            match &close {
                Some(b) => {
                    eprintln!(
                        "[test] cross: action={:?} can_focus={}",
                        b.action_name(),
                        b.can_focus()
                    );
                    // The press a pointer makes: that is what reaches the
                    // button's action. activate() is a different signal and
                    // does not get there.
                    b.emit_clicked();
                }
                None => eprintln!("[test] no titlebar cross on this desktop"),
            }
            let (st, win) = (st.clone(), win.clone());
            let seen2 = Rc::clone(&seen);
            glib::timeout_add_local_once(std::time::Duration::from_millis(450), move || {
                let w: &gtk::Widget = win.upcast_ref();
                eprintln!(
                    "[test] closed by the cross: mapped={} requests={}",
                    w.is_mapped(),
                    seen2.get()
                );
                st.show_shortcuts();
                let (st, win) = (st.clone(), win.clone());
                glib::timeout_add_local_once(std::time::Duration::from_millis(450), move || {
                    let w: &gtk::Widget = win.upcast_ref();
                    eprintln!(
                        "[test] reopened: mapped={} {}x{}",
                        w.is_mapped(),
                        w.width(),
                        w.height()
                    );
                    GtkWindowExt::close(&win);
                    let seen3 = Rc::clone(&seen2);
                    glib::timeout_add_local_once(std::time::Duration::from_millis(450), move || {
                        let w: &gtk::Widget = win.upcast_ref();
                        eprintln!(
                            "[test] closed by Escape's path: mapped={} requests={} main_mapped={}",
                            w.is_mapped(),
                            seen3.get(),
                            st.window.is_mapped()
                        );
                        // And once more with the search bar up: it is the
                        // other thing GTK keeps in that window, and a search
                        // nobody can get out of is the same bug by another
                        // name.
                        st.show_shortcuts();
                        let find = find_widgets_in(
                            &win.clone().upcast::<gtk::Widget>(),
                            &|x| {
                                x.downcast_ref::<gtk::ToggleButton>()
                                    .map(|t| {
                                        t.child()
                                            .and_then(|c| c.downcast::<gtk::Image>().ok())
                                            .and_then(|i| i.icon_name())
                                            .map(|n| n.as_str() == "edit-find-symbolic")
                                            == Some(true)
                                    })
                                    == Some(true)
                            },
                        )
                        .first()
                        .and_then(|b| b.clone().downcast::<gtk::ToggleButton>().ok());
                        let (st, win) = (st.clone(), win.clone());
                        glib::timeout_add_local_once(std::time::Duration::from_millis(450), move || {
                            match &find {
                                Some(t) => t.emit_clicked(),
                                None => eprintln!("[test] no search button in that window"),
                            }
                            let seen4 = Rc::clone(&seen3);
                            glib::timeout_add_local_once(std::time::Duration::from_millis(450), move || {
                                GtkWindowExt::close(&win);
                                glib::timeout_add_local_once(
                                    std::time::Duration::from_millis(450),
                                    move || {
                                        let w: &gtk::Widget = win.upcast_ref();
                                        eprintln!(
                                            "[test] closed with the search up: mapped={} requests={} main_mapped={}",
                                            w.is_mapped(),
                                            seen4.get(),
                                            st.window.is_mapped()
                                        );
                                    },
                                );
                            });
                        });
                    });
                });
            });
        });
    }

    /// ← and → walk the visible strip one hour, Home and End go to its ends
    /// — from anywhere in the window, not only when the strip has the focus.
    /// A weather app's arrow keys have to answer the moment they are pressed:
    /// a strip that waits for someone to find it with Tab is a strip nobody
    /// moves. Three things keep their hands off the keys first: a dialog on
    /// screen, which is the top of the house and owns its own keys; a
    /// modifier, because Alt+arrow is the cities'; and a text cursor, because
    /// ← in the search box is a cursor and not a scroll.
    fn strip_keys(self: &Rc<Self>, key: gtk::gdk::Key) -> bool {
        if OPEN_DETAIL.with(|d| d.borrow().is_some()) {
            return false;
        }
        // Qualified: WidgetExt has a focus() of its own, and the two
        // cannot be told apart by name alone.
        if let Some(who) = GtkWindowExt::focus(&self.window) {
            let mut cur = Some(who);
            while let Some(w) = cur {
                if w.downcast_ref::<gtk::Entry>().is_some()
                    || w.downcast_ref::<gtk::Text>().is_some()
                    || w.downcast_ref::<gtk::TextView>().is_some()
                {
                    return false;
                }
                cur = w.parent();
            }
        }
        let Some(id) = self.current_id() else {
            return false;
        };
        let Some(page) = self.pages.borrow().get(&id).cloned() else {
            return false;
        };
        let Some(ctl) = page.strip.borrow().clone() else {
            return false;
        };
        strip_keys_against(&ctl.scroll, &ctl.slide, &ctl.cells, key)
    }

    /// The keys, on screen. Built once from the table that also binds them,
    /// and kept: a second Ctrl+/ raises the window that is already there
    /// instead of opening a second copy of the same list.
    fn show_shortcuts(self: &Rc<Self>) {
        // Bound before the match: a borrow taken in a match's scrutinee lives
        // for the whole match, and the build below takes its own borrow_mut.
        let held = self.shortcuts.borrow().clone();
        let win = match held {
            Some(w) => w,
            None => {
                let w = build_shortcuts(&self.window);
                *self.shortcuts.borrow_mut() = Some(w.clone());
                w
            }
        };
        win.present();
    }

    /// Say the promise out loud when nobody is looking: the banner
    /// already says it to whoever has the window in hand, so a
    /// notification on top of it would be an echo. Each promise is said
    /// once per run; `notify_plan` decides which promises count and
    /// `notified` remembers what was said. Being a window rather than a
    /// daemon, the app can only speak while it runs — the menu's own
    /// switch says as much.
    fn maybe_notify(self: &Rc<Self>, id: &str, name: &str, fc: &Forecast) {
        if !self.config.borrow().notify_enabled || self.window.is_active() {
            return;
        }
        if self.current_id().as_deref() != Some(id) {
            return; // only the city on screen asked to be heard
        }
        if !self
            .fetched
            .borrow()
            .get(id)
            .is_some_and(|t| t.elapsed() < Self::NAV_STALE)
        {
            return; // old data is kept off the screen and out of the mouth
        }
        let (alert, _) = forecast_alert(fc, self.hourly_start_index(fc));
        let Some(a) = alert else { return };
        let Some((key, summary, body)) = notify_plan(
            &a,
            name,
            api::city_minutes(fc.utc_offset_seconds),
            &fc.current.time,
        ) else {
            return;
        };
        let mut seen = self.notified.borrow_mut();
        if seen.contains(&key) {
            return; // said once, said enough
        }
        if seen.len() > 200 {
            seen.clear(); // a very long-running afternoon
        }
        seen.insert(key.clone());
        drop(seen);
        if let Some(app) = self.window.application() {
            crate::notify::send(&app, &key, &summary, &body);
        }
    }

    fn refresh_current(self: &Rc<Self>) {
        if let Some(id) = self.current_id() {
            self.refresh_location(&id);
        }
    }

    /// Drop the cached forecast for one location and fetch it again. Used by
    /// the header refresh and the home row's refresh button.
    fn refresh_location(self: &Rc<Self>, id: &str) {
        if !self.pages.borrow().contains_key(id) {
            return;
        }
        self.cache.borrow_mut().remove(id);
        self.fetched.borrow_mut().remove(id);
        self.load(id, false, false);
    }

    fn reload_all(self: &Rc<Self>) {
        // Invalidate every in-flight fetch (they carry the old unit), then
        // reload only the page on screen — the others re-fetch lazily as they
        // are visited, instead of firing a burst that trips the API's rate
        // limit.
        self.gen.set(self.gen.get() + 1);
        self.cache.borrow_mut().clear();
        self.fetched.borrow_mut().clear();
        self.loading.borrow_mut().clear();
        if let Some(id) = self.current_id() {
            self.load(&id, false, false);
        }
    }

    // -- background -----------------------------------------------------------

    fn set_bg(&self, theme: Theme, intensity: f64) {
        let mut slot = self.bg_slot.borrow_mut();
        let next = 1 - *slot;
        let widget = &self.bg[next];
        for class in widget.css_classes() {
            let s = class.as_str();
            if s.starts_with("bg-") {
                widget.remove_css_class(s);
            }
        }
        widget.add_css_class(theme.css_class());
        self.bg_stack.set_visible_child(widget);
        *slot = next;
        self.fx.set_sky(theme, intensity);
    }

    // -- search & lists ---------------------------------------------------------

    pub(crate) fn run_search(self: &Rc<Self>, query: &str) {
        clear_box(&self.results_box);
        if query.trim().is_empty() {
            return;
        }
        let q = query.trim().to_string();
        let st = self.clone();
        spawn_task(
            move || api::search_places(&q),
            move |res: api::ApiResult<Vec<api::PlaceResult>>| {
                clear_box(&st.results_box);
                if let Ok(results) = res {
                    for place in results {
                        let subtitle = {
                            let mut parts: Vec<String> = Vec::new();
                            if let Some(a) = place.admin1.as_ref().filter(|s| !s.is_empty()) {
                                parts.push(a.clone());
                            }
                            if let Some(c) = place.country.as_ref().filter(|s| !s.is_empty()) {
                                parts.push(c.clone());
                            }
                            parts.join(", ")
                        };
                        let row = Self::menu_row("system-search-symbolic", &place.name, &subtitle);
                        let st2 = st.clone();
                        row.connect_clicked(move |_| {
                            st2.add_search_result(place.clone());
                        });
                        st.results_box.append(&row);
                    }
                }
            },
        );
    }

    fn update_saved_list(self: &Rc<Self>) {
        clear_box(&self.saved_box);
        let current = self.current_id();
        // The pin follows the config, so deleting home moves it at once
        // instead of waiting for the next start.
        let home_id = self
            .config
            .borrow()
            .locations
            .iter()
            .find(|l| l.is_home)
            .map(|l| l.id.clone());
        let order = self.order.borrow().clone();
        let count = order.len();
        // Debug hook: WEATHER_TEST_DELETE=<row> fires that row's real
        // delete-button click after a moment, to exercise the removal path.
        let del_target: Option<usize> =
            std::env::var("WEATHER_TEST_DELETE").ok().and_then(|s| s.trim().parse().ok());
        thread_local! {
            static DEL_ARMED: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
            static REFRESH_ARMED: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
        }
        for (idx, id) in order.into_iter().enumerate() {
            let Some(page) = self.pages.borrow().get(&id).cloned() else { continue };
            let loc = page.location.clone();
            let is_current = current.as_deref() == Some(id.as_str());
            let icon = if is_current {
                "object-select-symbolic"
            } else if loc.is_home || home_id.as_deref() == Some(id.as_str()) {
                "mark-location-symbolic"
            } else {
                "globe-symbolic"
            };
            let row_box = gtk::Box::builder()
                .orientation(gtk::Orientation::Horizontal)
                .valign(gtk::Align::Center)
                .build();
            if is_current {
                row_box.add_css_class("sidebar-row-selected");
            }
            let row = Self::menu_row(icon, &loc.name, &loc.subtitle());
            row.set_hexpand(true);
            let st = self.clone();
            let id2 = id.clone();
            row.connect_clicked(move |_| {
                st.select_location(&id2);
            });
            row_box.append(&row);
            if id == "home" {
                // The geolocated city is where you are — deleting it would
                // only bring it back on the next start, so its button
                // refreshes instead: re-detects the position and re-fetches.
                let refresh = gtk::Button::builder()
                    .icon_name("view-refresh-symbolic")
                    .css_classes(["flat", "circular"])
                    .tooltip_text("Refresh")
                    .valign(gtk::Align::Center)
                    .margin_start(2)
                    .margin_end(6)
                    .build();
                let st2 = self.clone();
                refresh.connect_clicked(move |_| {
                    st2.refresh_location("home");
                });
                if std::env::var("WEATHER_TEST_REFRESH_HOME").is_ok() {
                    REFRESH_ARMED.with(|armed| {
                        if !armed.get() {
                            armed.set(true);
                            let b = refresh.clone();
                            glib::timeout_add_local_once(
                                std::time::Duration::from_millis(5_000),
                                move || {
                                    eprintln!("[test] emitting home refresh click");
                                    b.emit_clicked();
                                },
                            );
                        }
                    });
                }
                row_box.append(&refresh);
            } else if count > 1 {
                let del = gtk::Button::builder()
                    .icon_name("edit-delete-symbolic")
                    .css_classes(["flat", "circular"])
                    .tooltip_text("Remove")
                    .valign(gtk::Align::Center)
                    .margin_start(2)
                    .margin_end(6)
                    .build();
                let st2 = self.clone();
                let id3 = id.clone();
                del.connect_clicked(move |_| {
                    st2.remove_location(&id3);
                });
                if del_target == Some(idx) {
                    DEL_ARMED.with(|armed| {
                        if !armed.get() {
                            armed.set(true);
                            let b = del.clone();
                            glib::timeout_add_local_once(
                                std::time::Duration::from_millis(5_000),
                                move || {
                                    eprintln!("[test] emitting delete click on row {idx}");
                                    b.emit_clicked();
                                },
                            );
                        }
                    });
                }
                row_box.append(&del);
            }
            self.saved_box.append(&row_box);
        }
    }

    fn menu_row(icon: &str, title: &str, subtitle: &str) -> gtk::Button {
        let box_ = gtk::Box::builder()
            .orientation(gtk::Orientation::Horizontal)
            .spacing(10)
            .margin_start(6)
            .margin_end(6)
            .margin_top(6)
            .margin_bottom(6)
            .build();
        box_.append(&gtk::Image::from_icon_name(icon));
        let labels = gtk::Box::builder()
            .orientation(gtk::Orientation::Vertical)
            .hexpand(true)
            .build();
        labels.append(
            &gtk::Label::builder()
                .label(title)
                .xalign(0.0)
                .ellipsize(gtk::pango::EllipsizeMode::End)
                .build(),
        );
        if !subtitle.is_empty() {
            labels.append(
                &gtk::Label::builder()
                    .label(subtitle)
                    .xalign(0.0)
                    .ellipsize(gtk::pango::EllipsizeMode::End)
                    .css_classes(["dim-label"])
                    .build(),
            );
        }
        box_.append(&labels);
        gtk::Button::builder().css_classes(["flat"]).child(&box_).build()
    }

    // -- page building ------------------------------------------------------------

    fn populate(self: &Rc<Self>, page: &WeatherPage, fc: &Forecast) {
        let unit = self.unit.borrow().clone();
        let is_f = unit == "fahrenheit";
        let current = &fc.current;
        let is_day = current.is_day == 1;
        let cond = api::describe(current.weather_code, is_day);
        // The sky follows the wettest signal around now — the current-hour
        // row, the hour ahead and the 15-minute series — because
        // current.weather_code routinely reports "overcast" while the model
        // has water falling, which left real drizzle with no rain at all.
        let (sky, intensity) = api::sky_theme(fc, cond.theme);
        // Only the page on screen owns the sky and the gradient. At startup
        // every saved location loads at once, and whichever finished last used
        // to paint its weather behind the city you were actually looking at.
        if self.current_id().as_deref() == Some(page.location.id.as_str()) {
            self.set_bg(sky, intensity);
            // The sky belongs to the city on screen, so it wears that city's
            // weather: its wind decides which way the rain falls and how the
            // clouds run (and the field eases to it rather than snapping),
            // and its position seeds the field so no two cities show the same
            // sky and coming back brings the same one back.
            self.fx.set_wind(current.wind_speed_10m, current.wind_direction_10m);
            self.fx
                .set_location(page.location.latitude, page.location.longitude);
            // The visible city also owns the night-sky moon; the field hides
            // it itself for rain, snow, thunder, fog and daylight.
            let (mtilt, msun, malt) =
                moon_geometry(fc, page.location.latitude, page.location.longitude);
            self.fx
                .set_moon(moon_phase_of(fc), mtilt, msun, malt);
        }

        let inner = gtk::Box::builder()
            .orientation(gtk::Orientation::Vertical)
            .spacing(16)
            .margin_start(18)
            .margin_end(18)
            .margin_top(6)
            .margin_bottom(18)
            .build();

        // ----- header: condition, big temp, hi/lo, big icon -----
        let header = gtk::Box::builder()
            .orientation(gtk::Orientation::Horizontal)
            .spacing(8)
            .build();
        let head_text = gtk::Box::builder()
            .orientation(gtk::Orientation::Vertical)
            .spacing(0)
            .valign(gtk::Align::Start)
            .build();
        head_text.append(
            &gtk::Label::builder()
                .label(cond.text)
                .css_classes(["condition-label"])
                .xalign(0.0)
                .build(),
        );
        head_text.append(
            &gtk::Label::builder()
                .label(&format!("{}°", current.temperature_2m.round()))
                .css_classes(["current-temp"])
                .xalign(0.0)
                .build(),
        );
        let hi = fc.daily.temperature_2m_max.first().copied().unwrap_or(current.temperature_2m);
        let lo = fc.daily.temperature_2m_min.first().copied().unwrap_or(current.temperature_2m);
        head_text.append(
            &gtk::Label::builder()
                .label(&format!("H:{}°  L:{}°", hi.round(), lo.round()))
                .css_classes(["hilo-label", "dim"])
                .xalign(0.0)
                .build(),
        );
        let big_icon = gtk::Image::from_resource(&api::icon_resource(current.weather_code, is_day));
        big_icon.set_pixel_size(110);
        big_icon.set_valign(gtk::Align::Start);
        big_icon.set_margin_top(18);
        let spacer = gtk::Box::new(gtk::Orientation::Horizontal, 0);
        spacer.set_hexpand(true);
        header.append(&head_text);
        header.append(&spacer);
        header.append(&big_icon);
        inner.append(&header);

        let start = self.hourly_start_index(fc);

        // ----- Precipitation forecast banner (15-minute series) -----
        // Reads like "Rain starting in 45 min", "Snow around 16:30",
        // "Rain ending in 20 min" and appends "snow above 400 m" when wintry.
        let (alert, notes) = forecast_alert(fc, start);
        {
            match (&alert, notes.is_empty()) {
                (Some(a), _) => inner.append(&alert_banner(
                    a,
                    &fc.current.time,
                    fc.utc_offset_seconds,
                    &notes,
                )),
                (None, false) => {
                    // Nothing due, but the sky still has something to say.
                    let text = notes.join("  ·  ");
                    let a = Alert {
                        kind: "Snow",
                        phase: AlertPhase::Note,
                        target: None,
                        text,
                        icon: api::icon_resource(73, current.is_day == 1),
                    };
                    inner.append(&alert_banner(&a, &fc.current.time, fc.utc_offset_seconds, &[]));
                }
                (None, true) => {}
            }
            // The same promise, voiced when nobody is looking. The name
            // comes straight off the page: this runs under the pages
            // borrow, so maybe_notify must not reach for the map itself.
            self.maybe_notify(&page.location.id, &page.location.name, fc);
        }

        // ----- the forecast card: strip and ten days under one label -----
        // One card holds both halves, the toggle that drives them sits in
        // its title line, and the title is simply the data on show:
        // Conditions, Precipitation or Wind.
        let head = gtk::Box::builder()
            .orientation(gtk::Orientation::Horizontal)
            .spacing(7)
            .build();
        let card_glyph =
            gtk::Image::from_resource("/com/github/marcvernet/Weather/icons/pick-conditions.svg");
        card_glyph.set_pixel_size(14);
        card_glyph.set_opacity(0.82);
        head.append(&card_glyph);
        let card_title = gtk::Label::builder()
            .label("Conditions")
            .css_classes(["card-title"])
            .xalign(0.0)
            .hexpand(true)
            .build();
        head.append(&card_title);
        let toggle_group = gtk::Box::builder()
            .orientation(gtk::Orientation::Horizontal)
            .css_classes(["linked", "hourly-toggle"])
            .valign(gtk::Align::Center)
            .build();
        let mode_btn = |res: &str, word: &str, key: &str| -> gtk::ToggleButton {
            let b = gtk::ToggleButton::builder().build();
            let img = gtk::Image::from_resource(res);
            img.set_pixel_size(15);
            b.set_child(Some(&img));
            b.set_tooltip_text(Some(word));
            // A picture with no words on it has to be given its words twice:
            // once to the screen reader, once as the key that presses it,
            // since that is the key the shortcuts window promises.
            accessible(&b, word);
            b.update_property(&[gtk::accessible::Property::KeyShortcuts(key)]);
            b
        };
        let btn_conditions =
            mode_btn("/com/github/marcvernet/Weather/icons/pick-conditions.svg", "Conditions", "<ctrl>1");
        let btn_precip = mode_btn(
            "/com/github/marcvernet/Weather/icons/pick-precipitation.svg",
            "Precipitation",
            "<ctrl>2",
        );
        let btn_wind = mode_btn("/com/github/marcvernet/Weather/icons/pick-wind.svg", "Wind", "<ctrl>3");
        btn_precip.set_group(Some(&btn_conditions));
        btn_wind.set_group(Some(&btn_conditions));
        match *self.hourly_mode.borrow() {
            HourlyMode::Conditions => btn_conditions.set_active(true),
            HourlyMode::Precipitation => btn_precip.set_active(true),
            HourlyMode::Wind => btn_wind.set_active(true),
        }
        toggle_group.append(&btn_conditions);
        toggle_group.append(&btn_precip);
        toggle_group.append(&btn_wind);
        head.append(&toggle_group);

        let hourly_scroll = gtk::ScrolledWindow::builder()
            .hscrollbar_policy(gtk::PolicyType::Automatic)
            .vscrollbar_policy(gtk::PolicyType::Never)
            .propagate_natural_width(true)
            .propagate_natural_height(true)
            .css_classes(["hourly-scroll"])
            .build();
        let hourly_box = gtk::Box::builder()
            .orientation(gtk::Orientation::Horizontal)
            .spacing(2)
            .build();

        // Rebuild the strip cells for the active mode. All the data it needs
        // is cloned in so the closure can also run from the toggle handlers.
        let times = fc.hourly.time.clone();
        let temps = fc.hourly.temperature_2m.clone();
        let pops = fc.hourly.precipitation_probability.clone();
        let codes = fc.hourly.weather_code.clone();
        let days = fc.hourly.is_day.clone();
        let precs = fc.hourly.precipitation.clone();
        let wspd = fc.hourly.wind_speed_10m.clone();
        let wdir = fc.hourly.wind_direction_10m.clone();
        // Sunrise and sunset as (ISO time, word): the strip slips each one
        // in after the hour that contains it.
        let sun_events: Vec<(String, &'static str)> = fc
            .daily
            .sunrise
            .iter()
            .map(|t| (t.clone(), "Sunrise"))
            .chain(fc.daily.sunset.iter().map(|t| (t.clone(), "Sunset")))
            .collect();
        let mode_cell = self.hourly_mode.clone();
        let box_for_rebuild = hourly_box.clone();
        let precip_note = gtk::Label::builder()
            .label("Values in millimetres (mm)")
            .css_classes(["card-secondary", "hourly-note"])
            .xalign(0.0)
            .margin_start(6)
            .margin_bottom(2)
            .visible(false)
            .build();
        let note_for_rebuild = precip_note.clone();
        let title_for_rebuild = card_title.clone();
        let glyph_for_rebuild = card_glyph.clone();
        let cells_count = Rc::new(Cell::new(0usize));
        let cells_for_rebuild = cells_count.clone();
        let scroll_for_rebuild = hourly_scroll.clone();
        let rebuild: Rc<dyn Fn()> = Rc::new(move || {
            while let Some(c) = box_for_rebuild.first_child() {
                box_for_rebuild.remove(&c);
            }
            let mode = *mode_cell.borrow();
            // The card is called what it is showing — the label, the glyph
            // and the strip all say the same thing at the same time.
            let (word, res) = match mode {
                HourlyMode::Conditions => (
                    "Conditions",
                    "/com/github/marcvernet/Weather/icons/pick-conditions.svg",
                ),
                HourlyMode::Precipitation => (
                    "Precipitation",
                    "/com/github/marcvernet/Weather/icons/pick-precipitation.svg",
                ),
                HourlyMode::Wind => ("Wind", "/com/github/marcvernet/Weather/icons/pick-wind.svg"),
            };
            title_for_rebuild.set_text(word);
            glyph_for_rebuild.set_resource(Some(res));
            // What the strip is, and which of its faces is up — the words
            // the buttons carry, said out loud to a screen reader.
            accessible(
                &scroll_for_rebuild,
                &format!("Hourly forecast, {} view", mode.name()),
            );
            let count = times.len().min(start + 24);
            // How many cells the strip ends up holding — the hours plus the
            // sun's own, which the keyboard has to count too if an arrow key
            // is to move exactly one hour.
            let mut cells = 0usize;
            for i in start..count {
                let is_now = i == start;
                let time_label = if is_now {
                    "Now".to_string()
                } else {
                    times.get(i).map(|s| api::fmt_hour(s)).unwrap_or_default()
                };
                let mut classes = vec!["hourly-cell"];
                if is_now {
                    classes.push("now");
                }
                let cell = gtk::Box::builder()
                    .orientation(gtk::Orientation::Vertical)
                    .spacing(4)
                    .css_classes(classes)
                    .build();
                // What the cell says, said in words: the icons and the
                // numbers are for eyes, this is for the person asking the
                // screen what this hour is.
                let mut spoken = vec![if is_now {
                    "Now".to_string()
                } else {
                    times.get(i).map(|s| api::fmt_hour(s)).unwrap_or_default()
                }];
                cell.append(&centered_label(&time_label, &["hourly-time"]));
                match mode {
                    HourlyMode::Conditions => {
                        let cell_is_day = days.get(i).copied().unwrap_or(1) == 1;
                        let icon = gtk::Image::from_resource(&api::icon_resource(
                            *codes.get(i).unwrap_or(&0),
                            cell_is_day,
                        ));
                        icon.set_pixel_size(30);
                        cell.append(&icon);
                        let pop_text = pops
                            .get(i)
                            .and_then(|p| *p)
                            .filter(|p| *p >= 20.0)
                            .map(|p| format!("{}%", p.round()))
                            .unwrap_or_else(|| " ".into());
                        cell.append(&centered_label(&pop_text, &["hourly-pop"]));
                        let temp = temps.get(i).copied().unwrap_or(0.0);
                        cell.append(&centered_label(&format!("{}°", temp.round()), &["hourly-temp"]));
                        spoken.push(api::describe(*codes.get(i).unwrap_or(&0), cell_is_day).text.into());
                        if pop_text != " " {
                            spoken.push(format!("{} chance of rain", pop_text));
                        }
                        spoken.push(format!("{} degrees", temp.round()));
                    }
                    HourlyMode::Precipitation => {
                        let mm = precs.get(i).and_then(|v| *v).unwrap_or(0.0);
                        let pop = pops.get(i).and_then(|p| *p);
                        let is_snow = *codes.get(i).unwrap_or(&0) >= 71;
                        let mid: gtk::Widget = if mm > 0.04 || pop.unwrap_or(0.0) >= 30.0 {
                            let img = gtk::Image::from_resource(if is_snow {
                                "/com/github/marcvernet/Weather/icons/pick-snow.svg"
                            } else {
                                "/com/github/marcvernet/Weather/icons/pick-precipitation.svg"
                            });
                            img.set_pixel_size(17);
                            img.upcast()
                        } else {
                            // keep the row height with a blank spacer
                            centered_label(" ", &[]).upcast()
                        };
                        cell.append(&mid);
                        let pop_text = pop
                            .map(|p| format!("{}%", p.round()))
                            .unwrap_or_else(|| " ".into());
                        cell.append(&centered_label(&pop_text, &["hourly-pop"]));
                        let amt = if mm >= 0.05 {
                            format!("{:.1}", mm)
                        } else if mm > 0.0 {
                            "<0.1".to_string()
                        } else {
                            " ".into()
                        };
                        cell.append(&centered_label(&amt, &["hourly-temp"]));
                        if pop_text != " " {
                            spoken.push(format!("{} chance of rain", pop_text));
                        }
                        spoken.push(if amt == " " {
                            "no rain".into()
                        } else {
                            format!("{} millimetres", amt)
                        });
                    }
                    HourlyMode::Wind => {
                        let deg = *wdir.get(i).unwrap_or(&0.0);
                        let da = gtk::DrawingArea::builder().build();
                        da.set_size_request(30, 22);
                        // arrow points where the wind is blowing *to*
                        let rot = (deg + 180.0 - 90.0f64).to_radians();
                        da.set_draw_func(move |_a, cr, w, h| {
                            let _ = cr.save();
                            cr.translate(w as f64 / 2.0, h as f64 / 2.0);
                            cr.rotate(rot);
                            cr.set_source_rgba(1.0, 1.0, 1.0, 0.95);
                            cr.set_line_width(2.0);
                            cr.set_line_cap(gtk::cairo::LineCap::Round);
                            cr.move_to(-8.0, 0.0);
                            cr.line_to(4.0, 0.0);
                            let _ = cr.stroke();
                            cr.move_to(9.0, 0.0);
                            cr.line_to(3.0, -4.5);
                            cr.line_to(3.0, 4.5);
                            cr.close_path();
                            let _ = cr.fill();
                            let _ = cr.restore();
                        });
                        da.set_halign(gtk::Align::Center);
                        cell.append(&da);
                        let spd = wspd.get(i).copied().unwrap_or(0.0).round();
                        let unit_s = if is_f { "mph" } else { "km/h" };
                        cell.append(&centered_label(&format!("{} {}", spd, unit_s), &["hourly-pop"]));
                        cell.append(&centered_label(api::compass(deg), &["hourly-temp"]));
                        spoken.push(format!("wind {} {}", spd, unit_s));
                        spoken.push(format!("from the {}", api::compass(deg)));
                    }
                }
                accessible(&cell, &spoken.join(", "));
                box_for_rebuild.append(&cell);
                cells += 1;
                // The sun's own hours get a cell between the hours: only in
                // the conditions strip, where a picture and a word are what
                // a cell is made of. (The times are ISO and same-zone, so
                // comparing their strings orders them like instants.)
                if matches!(mode, HourlyMode::Conditions) {
                    if let (Some(t0), Some(t1)) = (times.get(i), times.get(i + 1)) {
                        for (t, kind) in sun_events
                            .iter()
                            .filter(|(t, _)| t.as_str() > t0.as_str() && t.as_str() <= t1.as_str())
                        {
                            box_for_rebuild.append(&sun_event_cell(t, kind));
                            cells += 1;
                        }
                    }
                }
            }
            cells_for_rebuild.set(cells);
            note_for_rebuild.set_visible(matches!(mode, HourlyMode::Precipitation));
        });
        let daily_cell = page.daily_rebuild.clone();
        let connect_mode = |btn: &gtk::ToggleButton,
                            mode: HourlyMode,
                            rebuild: Rc<dyn Fn()>,
                            cell: Rc<RefCell<HourlyMode>>| {
            let daily_cell = daily_cell.clone();
            btn.connect_clicked(move |_| {
                *cell.borrow_mut() = mode;
                rebuild();
                // the 10-day list mirrors the strip: same toggle, same mode
                if let Some(f) = daily_cell.borrow().as_ref() {
                    f();
                }
            });
        };
        connect_mode(
            &btn_conditions,
            HourlyMode::Conditions,
            rebuild.clone(),
            self.hourly_mode.clone(),
        );
        connect_mode(
            &btn_precip,
            HourlyMode::Precipitation,
            Rc::clone(&rebuild),
            self.hourly_mode.clone(),
        );
        connect_mode(
            &btn_wind,
            HourlyMode::Wind,
            Rc::clone(&rebuild),
            self.hourly_mode.clone(),
        );
        rebuild();
        hourly_scroll.set_child(Some(&hourly_box));

        // ----- the strip's arrows -----
        // A scrollbar across the foot of a card is a clumsy permanent
        // fixture, and the hours scroll with the wheel or a swipe anyway.
        // Two chevrons do the same work; they belong to the pointer, and are
        // only shown while it is over the card (see the motion controller
        // where the card is assembled).
        let strip_overlay = gtk::Overlay::new();
        strip_overlay.set_child(Some(&hourly_scroll));
        let back = strip_arrow(
            "/com/github/marcvernet/Weather/icons/scroll-left.svg",
            "Earlier hours",
        );
        back.set_halign(gtk::Align::Start);
        back.set_can_target(false);
        let on = strip_arrow(
            "/com/github/marcvernet/Weather/icons/scroll-right.svg",
            "Later hours",
        );
        on.set_halign(gtk::Align::End);
        on.set_can_target(false);
        strip_overlay.add_overlay(&back);
        strip_overlay.add_overlay(&on);
        // Both arrows share one slide, so pressing the second while the first
        // is still moving hands the strip over rather than tugging it two ways.
        let slide: Slide = Rc::new(RefCell::new(None));
        {
            let (sc, slide) = (hourly_scroll.clone(), Rc::clone(&slide));
            back.connect_clicked(move |_| slide_strip(&sc, Rc::clone(&slide), -1.0));
        }
        {
            let (sc, slide) = (hourly_scroll.clone(), Rc::clone(&slide));
            on.connect_clicked(move |_| slide_strip(&sc, Rc::clone(&slide), 1.0));
        }
        // …and an arrow is drawn only where there is somewhere to go: at the
        // first hour the left one is simply not there, at the last the right
        // one, and neither at all when the hours fit.
        {
            let a = hourly_scroll.hadjustment();
            let (s, b2, o2) = (hourly_scroll.clone(), back.clone(), on.clone());
            a.connect_value_changed(move |_| sync_arrows(&s, &b2, &o2));
            let (s, b2, o2) = (hourly_scroll.clone(), back.clone(), on.clone());
            a.connect_changed(move |_| sync_arrows(&s, &b2, &o2));
        }
        // ← → Home End drive the strip from anywhere in the window (see
        // WeatherWindow::strip_keys); all the strip has to do here is be a
        // place the Tab key can land on, and say what it answers to.
        hourly_scroll.set_can_focus(true);
        hourly_scroll.update_property(&[gtk::accessible::Property::KeyShortcuts("Left Right Home End")]);
        // No margins of its own: `inner` already keeps the page column at a
        // uniform inset, and cards that add their own drift out of line
        // with the labels above them and the detail cards below.
        let forecast_card = glass_box(&["weather-card"], 8);
        forecast_card.set_hexpand(true);
        // Over the card, the arrows fade in; the moment the pointer leaves,
        // they are put away again — and while they are invisible they take no
        // clicks either, so an arrow the eye cannot see cannot be pressed.
        let hover = gtk::EventControllerMotion::new();
        {
            let (card, b, o, sc) = (
                forecast_card.clone(),
                back.clone(),
                on.clone(),
                hourly_scroll.clone(),
            );
            hover.connect_motion(move |_, _, _| {
                if !card.has_css_class("strip-arrows") {
                    card.add_css_class("strip-arrows");
                    b.set_can_target(true);
                    o.set_can_target(true);
                    sync_arrows(&sc, &b, &o);
                }
            });
        }
        {
            let (card, b, o) = (forecast_card.clone(), back.clone(), on.clone());
            hover.connect_leave(move |_| {
                card.remove_css_class("strip-arrows");
                b.set_can_target(false);
                o.set_can_target(false);
            });
        }
        forecast_card.add_controller(hover);
        forecast_card.append(&head);
        // One title over two halves, and each half says what its time is
        // measured in: the hours, and the ten days.
        let hourly_half = gtk::Box::builder()
            .orientation(gtk::Orientation::Vertical)
            .spacing(4)
            .build();
        hourly_half.append(&section_caption("Hourly"));
        hourly_half.append(&strip_overlay);
        hourly_half.append(&precip_note);
        forecast_card.append(&hourly_half);
        // The hours above, the ten days below, one card between them.
        forecast_card.append(
            &gtk::Separator::builder()
                .css_classes(["forecast-split"])
                .build(),
        );
        let daily_rows = gtk::Box::builder()
            .orientation(gtk::Orientation::Vertical)
            .spacing(2)
            .build();
        let week_min =
            fc.daily.temperature_2m_min.iter().cloned().fold(f64::INFINITY, f64::min);
        let week_max =
            fc.daily.temperature_2m_max.iter().cloned().fold(f64::NEG_INFINITY, f64::max);
        let span = (week_max - week_min).max(1.0);
        let days = fc.daily.time.len().min(10);
        // Per-day data pre-sliced so the rebuild closure owns its clones.
        let names: Vec<String> = (0..days)
            .map(|i| {
                if i == 0 {
                    "Today".to_string()
                } else {
                    fc.daily
                        .time
                        .get(i)
                        .and_then(|s| api::fmt_weekday(s))
                        .unwrap_or_default()
                }
            })
            .collect();
        let mins: Vec<f64> = fc.daily.temperature_2m_min.iter().cloned().take(days).collect();
        let maxs: Vec<f64> = fc.daily.temperature_2m_max.iter().cloned().take(days).collect();
        let codes: Vec<u16> = fc.daily.weather_code.iter().cloned().take(days).collect();
        let pops: Vec<Option<f64>> =
            fc.daily.precipitation_probability_max.iter().cloned().take(days).collect();
        let sums: Vec<Option<f64>> =
            fc.daily.precipitation_sum.iter().cloned().take(days).collect();
        let winds: Vec<f64> = fc.daily.wind_speed_10m_max.iter().cloned().take(days).collect();
        let dirs: Vec<f64> =
            fc.daily.wind_direction_10m_dominant.iter().cloned().take(days).collect();
        let week_wind = winds.iter().cloned().fold(0.0f64, f64::max).max(1.0);
        let precip_hrs: Vec<f64> =
            fc.daily.precipitation_hours.iter().cloned().take(days).collect();
        let yesterday_max = fc.yesterday_max;
        let today_max = *maxs.first().unwrap_or(&0.0);
        let daily_mode_cell = self.hourly_mode.clone();
        let card_for_daily = daily_rows.clone();
        let daily_note = gtk::Label::builder()
            .label("Maximum wind speed, km/h")
            .css_classes(["card-secondary", "hourly-note"])
            .xalign(0.0)
            .margin_start(6)
            .margin_bottom(2)
            .visible(false)
            .build();
        let note_for_daily = daily_note.clone();
        // Rows follow the Conditions / Precipitation / Wind toggle, mirroring
        // the hourly strip: temperature bars, probability bars or wind bars.
        let daily_rebuild: Rc<dyn Fn()> = Rc::new(move || {
            while let Some(c) = card_for_daily.first_child() {
                card_for_daily.remove(&c);
            }
            let mode = *daily_mode_cell.borrow();
            // One caption line under the list, contextual to the active mode.
            let note: String = match mode {
                HourlyMode::Wind => {
                    if is_f { "Maximum wind speed, mph".to_string() } else { "Maximum wind speed, km/h".to_string() }
                }
                HourlyMode::Precipitation => {
                    let h = *precip_hrs.first().unwrap_or(&0.0);
                    if h >= 0.5 {
                        format!("Precipitation for {} h today", h.round())
                    } else {
                        "No precipitation expected today".to_string()
                    }
                }
                HourlyMode::Conditions => match yesterday_max {
                    Some(ym) => {
                        let d = today_max - ym;
                        if d.abs() < 0.5 {
                            "Today's high is the same as yesterday".to_string()
                        } else {
                            let dir = if d > 0.0 { "warmer" } else { "cooler" };
                            format!(
                                "Today's high is {:.0}° {} than yesterday",
                                d.abs(),
                                dir
                            )
                        }
                    }
                    None => String::new(),
                },
            };
            note_for_daily.set_visible(!note.is_empty());
            note_for_daily.set_label(&note);
            for i in 0..days {
                if i > 0 {
                    card_for_daily
                        .append(&gtk::Separator::builder().css_classes(["row-sep"]).build());
                }
                let d_min = *mins.get(i).unwrap_or(&0.0);
                let d_max = *maxs.get(i).unwrap_or(&0.0);
                let pop = pops.get(i).copied().flatten();
                let row = gtk::Box::builder()
                    .orientation(gtk::Orientation::Horizontal)
                    .spacing(10)
                    .margin_start(4)
                    .margin_end(4)
                    .margin_top(5)
                    .margin_bottom(5)
                    .build();
                // The row in words: a screen reader gets no picture, no
                // coloured range bar, and no column layout — it gets this.
                let mut spoken = vec![names
                    .get(i)
                    .map(|s| s.as_str())
                    .unwrap_or("")
                    .to_string()];
                row.append(
                    &gtk::Label::builder()
                        .label(names.get(i).map(|s| s.as_str()).unwrap_or(""))
                        .css_classes(["day-name"])
                        .xalign(0.0)
                        .build(),
                );
                let icon = gtk::Image::from_resource(&api::icon_resource(
                    *codes.get(i).unwrap_or(&0),
                    true,
                ));
                icon.set_pixel_size(24);
                row.append(&icon);
                let bar = gtk::DrawingArea::builder()
                    .height_request(12)
                    .valign(gtk::Align::Center)
                    .hexpand(true)
                    .build();
                match mode {
                    HourlyMode::Conditions => {
                        let pop_text = pop
                            .map(|p| {
                                if p >= 20.0 {
                                    format!("{}%", p.round())
                                } else {
                                    String::new()
                                }
                            })
                            .unwrap_or_default();
                        row.append(
                            &gtk::Label::builder()
                                .label(&pop_text)
                                .css_classes(["day-pop"])
                                .build(),
                        );
                        row.append(
                            &gtk::Label::builder()
                                .label(&format!("{}°", d_min.round()))
                                .css_classes(["day-temp", "dim"])
                                .xalign(1.0)
                                .build(),
                        );
                        // Range bar, coloured by the actual min/max temps.
                        let (wmin, wmx, dmin, dmax) = (week_min, week_min + span, d_min, d_max);
                        let to_c = |t: f64| if is_f { (t - 32.0) * 5.0 / 9.0 } else { t };
                        let c_lo = api::temp_color(to_c(dmin));
                        let c_hi = api::temp_color(to_c(dmax));
                        bar.set_draw_func(move |_area, cr, width, height| {
                            let w = width as f64;
                            let h = 5.0_f64; // fixed thin pill, Apple-style
                            let y = (height as f64 - h) / 2.0;
                            let r = h / 2.0;
                            // track
                            cr.set_source_rgba(1.0, 1.0, 1.0, 0.25);
                            rounded_rect(cr, 0.0, y, w, h, r);
                            let _ = cr.fill();
                            // day range fill, coloured by the actual min/max temps
                            let t1 = ((dmin - wmin) / (wmx - wmin)).clamp(0.0, 1.0) * w;
                            let t2 = ((dmax - wmin) / (wmx - wmin)).clamp(0.0, 1.0) * w;
                            let (x1, x2) = if t2 - t1 < 6.0 {
                                ((t1 + t2) / 2.0 - 3.0, (t1 + t2) / 2.0 + 3.0)
                            } else {
                                (t1, t2)
                            };
                            let g = gtk::cairo::LinearGradient::new(x1, 0.0, x2, 0.0);
                            let _ = g.add_color_stop_rgba(0.0, c_lo.0, c_lo.1, c_lo.2, 1.0);
                            let _ = g.add_color_stop_rgba(1.0, c_hi.0, c_hi.1, c_hi.2, 1.0);
                            let _ = cr.set_source(&g);
                            rounded_rect(cr, x1, y, x2 - x1, h, r);
                            let _ = cr.fill();
                        });
                        row.append(&bar);
                        row.append(
                            &gtk::Label::builder()
                                .label(&format!("{}°", d_max.round()))
                                .css_classes(["day-temp"])
                                .xalign(1.0)
                                .build(),
                        );
                        spoken.push(api::describe(*codes.get(i).unwrap_or(&0), true).text.into());
                        if !pop_text.is_empty() {
                            spoken.push(format!("{} chance of rain", pop_text));
                        }
                        spoken.push(format!(
                            "low {} degrees, high {}",
                            d_min.round(),
                            d_max.round()
                        ));
                    }
                    HourlyMode::Precipitation => {
                        row.append(
                            &gtk::Label::builder()
                                .label(" ")
                                .css_classes(["day-pop"])
                                .build(),
                        );
                        let mm = sums.get(i).copied().flatten().unwrap_or(0.0);
                        let mm_text = if mm >= 0.05 {
                            format!("{:.1} mm", mm)
                        } else if mm > 0.0 {
                            "<0.1 mm".to_string()
                        } else {
                            "—".to_string()
                        };
                        spoken.push(if mm == 0.0 {
                            "no rain".into()
                        } else {
                            mm_text.clone()
                        });
                        if let Some(p) = pop {
                            spoken.push(format!("{}% chance of rain", p.round()));
                        }
                        row.append(
                            &gtk::Label::builder()
                                .label(&mm_text)
                                .css_classes(["day-temp", "dim"])
                                .xalign(1.0)
                                .build(),
                        );
                        // Probability bar: fills from the left with the rain chance.
                        let p = pop.unwrap_or(0.0).clamp(0.0, 100.0) / 100.0;
                        bar.set_draw_func(move |_area, cr, width, height| {
                            let w = width as f64;
                            let h = 5.0_f64;
                            let y = (height as f64 - h) / 2.0;
                            let r = h / 2.0;
                            cr.set_source_rgba(1.0, 1.0, 1.0, 0.25);
                            rounded_rect(cr, 0.0, y, w, h, r);
                            let _ = cr.fill();
                            let x2 = (p * w).max(h);
                            let g = gtk::cairo::LinearGradient::new(0.0, 0.0, w, 0.0);
                            let _ = g.add_color_stop_rgba(0.0, 0.55, 0.80, 0.98, 1.0);
                            let _ = g.add_color_stop_rgba(1.0, 0.16, 0.42, 0.92, 1.0);
                            let _ = cr.set_source(&g);
                            rounded_rect(cr, 0.0, y, x2, h, r);
                            let _ = cr.fill();
                        });
                        row.append(&bar);
                        let pop_text = pop
                            .map(|p| format!("{}%", p.round()))
                            .unwrap_or_else(|| "—".to_string());
                        row.append(
                            &gtk::Label::builder()
                                .label(&pop_text)
                                .css_classes(["day-temp"])
                                .xalign(1.0)
                                .build(),
                        );
                    }
                    HourlyMode::Wind => {
                        row.append(
                            &gtk::Label::builder()
                                .label(" ")
                                .css_classes(["day-pop"])
                                .build(),
                        );
                        let deg = *dirs.get(i).unwrap_or(&0.0);
                        row.append(
                            &gtk::Label::builder()
                                .label(api::compass(deg))
                                .css_classes(["day-temp", "dim"])
                                .xalign(1.0)
                                .build(),
                        );
                        // Wind bar: speed relative to the week's windiest day.
                        let spd = *winds.get(i).unwrap_or(&0.0);
                        let f = (spd / week_wind).clamp(0.0, 1.0);
                        bar.set_draw_func(move |_area, cr, width, height| {
                            let w = width as f64;
                            let h = 5.0_f64;
                            let y = (height as f64 - h) / 2.0;
                            let r = h / 2.0;
                            cr.set_source_rgba(1.0, 1.0, 1.0, 0.25);
                            rounded_rect(cr, 0.0, y, w, h, r);
                            let _ = cr.fill();
                            let x2 = (f * w).max(h);
                            let g = gtk::cairo::LinearGradient::new(0.0, 0.0, w, 0.0);
                            let _ = g.add_color_stop_rgba(0.0, 0.62, 0.82, 0.92, 1.0);
                            let _ = g.add_color_stop_rgba(1.0, 0.35, 0.58, 0.95, 1.0);
                            let _ = cr.set_source(&g);
                            rounded_rect(cr, 0.0, y, x2, h, r);
                            let _ = cr.fill();
                        });
                        row.append(&bar);
                        row.append(
                            &gtk::Label::builder()
                                .label(&format!("{}", spd.round()))
                                .css_classes(["day-temp"])
                                .xalign(1.0)
                                .build(),
                        );
                        spoken.push(format!(
                            "wind {} {}",
                            spd.round(),
                            if is_f { "mph" } else { "km/h" }
                        ));
                        spoken.push(format!("from the {}", api::compass(deg)));
                    }
                }
                accessible(&row, &spoken.join(", "));
                card_for_daily.append(&row);
            }
        });
        *page.daily_rebuild.borrow_mut() = Some(Rc::clone(&daily_rebuild));
        daily_rebuild();
        // And now the keyboard keys can reach it: Ctrl+1/2/3 press its three
        // faces, ← → Home End slide it.
        *page.strip.borrow_mut() = Some(StripCtl {
            rebuild: Rc::clone(&rebuild),
            daily: Rc::clone(&daily_rebuild),
            btns: [
                btn_conditions.clone(),
                btn_precip.clone(),
                btn_wind.clone(),
            ],
            scroll: hourly_scroll.clone(),
            slide: Rc::clone(&slide),
            cells: cells_count.clone(),
        });
        let daily_half = gtk::Box::builder()
            .orientation(gtk::Orientation::Vertical)
            .spacing(4)
            .build();
        daily_half.append(&section_caption("10-Day Forecast"));
        daily_half.append(&daily_rows);
        daily_half.append(&daily_note);
        forecast_card.append(&daily_half);
        inner.append(&forecast_card);

        // ----- detail cards -----
        let flow = gtk::FlowBox::builder()
            .min_children_per_line(2)
            .max_children_per_line(4)
            .homogeneous(true)
            .row_spacing(12)
            .column_spacing(12)
            .selection_mode(gtk::SelectionMode::None)
            .build();
        // Tapping any card opens its detail dialog.
        let open_card: Rc<dyn Fn(CardKind)> = {
            let fc_c = fc.clone();
            let win_c = self.window.clone();
            let is_f_c = is_f;
            let start_c = start;
            let place_c = page.location.name.clone();
            let lat_c = page.location.latitude;
            let lon_c = page.location.longitude;
            Rc::new(move |kind| {
                show_detail(&win_c, kind, &fc_c, is_f_c, start_c, lat_c, lon_c, place_c.clone())
            })
        };
        // Debug hook: WEATHER_TEST_DETAIL=uv|wind|moon|... opens a dialog on load.
        if let Ok(k) = std::env::var("WEATHER_TEST_DETAIL") {
            if let Some(kind) = CardKind::from_name(&k) {
                let open = Rc::clone(&open_card);
                glib::timeout_add_local_once(std::time::Duration::from_millis(4000), move || {
                    open(kind);
                });
            }
        }

        // Feels like
        // ----- Feels Like: value + dual-marker thermometer scale -----
        let feels = current.apparent_temperature;
        let actual = current.temperature_2m;
        let feels_note = if feels <= actual - 1.0 {
            "Wind is making it feel colder."
        } else if feels >= actual + 1.0 {
            "Humidity is making it feel warmer."
        } else {
            "Similar to the actual temperature."
        };
        let feels_body = gtk::Box::builder()
            .orientation(gtk::Orientation::Vertical)
            .spacing(2)
            .build();
        feels_body.append(
            &gtk::Label::builder()
                .label(&format!("{}°", feels.round()))
                .css_classes(["card-value"])
                .xalign(0.0)
                .build(),
        );
        feels_body.append(
            &gtk::Label::builder()
                .label(&format!("Actual: {}°", actual.round()))
                .css_classes(["card-value-sm", "dim"])
                .xalign(0.0)
                .build(),
        );
        let feels_bar = gtk::DrawingArea::builder().build();
        feels_bar.set_size_request(-1, 22);
        feels_bar.set_margin_top(10);
        feels_bar.set_margin_bottom(8);
        feels_bar.set_hexpand(true);
        feels_bar.set_draw_func(move |_a, cr, w, h| {
            let w = w as f64;
            let h = h as f64;
            let y = h / 2.0;
            // scale spanning both readings with a little air
            let lo = feels.min(actual) - 1.5;
            let hi = feels.max(actual) + 1.5;
            let fx = |v: f64| 6.0 + ((v - lo) / (hi - lo)).clamp(0.07, 0.93) * (w - 12.0);
            // track
            cr.set_line_width(3.0);
            cr.set_line_cap(gtk::cairo::LineCap::Round);
            cr.set_source_rgba(1.0, 1.0, 1.0, 0.22);
            cr.move_to(6.0, y);
            cr.line_to(w - 6.0, y);
            let _ = cr.stroke();
            // The story of this card is the gap between the two readings,
            // so colour it: ice blue when the wind bites the number down,
            // warm amber when humidity or heat pushes it up.
            let delta = feels - actual;
            let (dr, dg, db) = if delta <= -0.5 {
                (0.40, 0.65, 0.95)
            } else if delta >= 0.5 {
                (0.98, 0.66, 0.35)
            } else {
                (0.85, 0.88, 0.92)
            };
            cr.set_line_width(4.5);
            cr.set_source_rgba(dr, dg, db, 0.95);
            cr.move_to(fx(actual), y);
            cr.line_to(fx(feels), y);
            let _ = cr.stroke();
            // tick marking the actual temperature
            cr.set_source_rgba(1.0, 1.0, 1.0, 0.9);
            cr.set_line_width(3.0);
            cr.move_to(fx(actual), y - 7.0);
            cr.line_to(fx(actual), y + 7.0);
            let _ = cr.stroke();
            // capsule at the feels-like position showing the offset
            let d = (feels - actual).round();
            let txt = if d < 0.0 {
                format!("↓ {}°", d.abs())
            } else if d > 0.0 {
                format!("↑ {}°", d)
            } else {
                "0°".to_string()
            };
            let _ = cr.select_font_face(
                "Sans",
                gtk::cairo::FontSlant::Normal,
                gtk::cairo::FontWeight::Bold,
            );
            cr.set_font_size(10.0);
            let (tw, th) = cr
                .text_extents(&txt)
                .ok()
                .map(|t| (t.width(), t.height()))
                .unwrap_or((24.0, 10.0));
            let cw = tw + 16.0;
            let chh = 16.0;
            let cx = (fx(feels) - cw / 2.0).clamp(2.0, (w - cw - 2.0).max(2.0));
            cr.set_source_rgba(dr, dg, db, 1.0);
            rounded_rect(cr, cx, y - chh / 2.0, cw, chh, chh / 2.0);
            let _ = cr.fill();
            cr.set_source_rgba(1.0, 1.0, 1.0, 1.0);
            if let Ok(te) = cr.text_extents(&txt) {
                cr.move_to(cx + cw / 2.0 - te.width() / 2.0 - te.x_bearing(), y - th / 2.0 - te.y_bearing());
                let _ = cr.show_text(&txt);
            }
        });
        feels_body.append(&feels_bar);
        feels_body.append(
            &gtk::Label::builder()
                .label(feels_note)
                .css_classes(["card-secondary"])
                .xalign(0.0)
                .wrap(true)
                .build(),
        );
        add_card(&flow, &card_widget("/com/github/marcvernet/Weather/icons/card-thermometer.svg", "Feels Like", &feels_body), CardKind::FeelsLike, &open_card);

        // UV Index (from hourly "now", falling back to daily max)
        let uv = fc
            .hourly
            .uv_index
            .get(start)
            .and_then(|v| *v)
            .or_else(|| fc.daily.uv_index_max.first().and_then(|v| *v))
            .unwrap_or(0.0);
        let (uv_text, _) = api::uv_label(uv);
        // What the rest of the day has in store, for the footnote.
        let remaining = fc
            .hourly
            .uv_index
            .iter()
            .skip(start)
            .filter_map(|v| *v)
            .fold(0.0f64, f64::max);
        let uv_note = if remaining <= 0.05 {
            if uv > 0.5 {
                format!("Peaked at {} earlier today.", uv_text)
            } else {
                "No UV expected today.".to_string()
            }
        } else if remaining - uv < 0.6 {
            format!("{} for the rest of the day.", api::uv_label(remaining).0)
        } else {
            format!("Getting {} later today.", api::uv_label(remaining).0)
        };
        let uv_body = gtk::Box::builder()
            .orientation(gtk::Orientation::Vertical)
            .spacing(2)
            .build();
        uv_body.append(
            &gtk::Label::builder()
                .label(&format!("{}", uv.round()))
                .css_classes(["card-value"])
                .xalign(0.0)
                .build(),
        );
        uv_body.append(
            &gtk::Label::builder()
                .label(uv_text)
                .css_classes(["card-value-sm"])
                .xalign(0.0)
                .build(),
        );
        // gradient scale bar with a marker at the current value
        let uv_bar = gtk::DrawingArea::builder().build();
        uv_bar.set_size_request(-1, 10);
        uv_bar.set_margin_top(8);
        uv_bar.set_margin_bottom(6);
        uv_bar.set_hexpand(true);
        uv_bar.set_draw_func(move |_a, cr, w, h| {
            const TAU: f64 = std::f64::consts::TAU;
            let w = w as f64;
            let h = h as f64;
            let r = h / 2.0;
            let g = gtk::cairo::LinearGradient::new(0.0, 0.0, w, 0.0);
            let _ = g.add_color_stop_rgba(0.00, 0.30, 0.85, 0.42, 1.0);
            let _ = g.add_color_stop_rgba(0.27, 0.98, 0.90, 0.30, 1.0);
            let _ = g.add_color_stop_rgba(0.50, 0.98, 0.58, 0.25, 1.0);
            let _ = g.add_color_stop_rgba(0.75, 0.95, 0.30, 0.30, 1.0);
            let _ = g.add_color_stop_rgba(1.00, 0.90, 0.20, 0.90, 1.0);
            let _ = cr.set_source(g);
            rounded_rect(cr, 0.0, 0.0, w, h, r);
            let _ = cr.fill();
            let frac = (uv / 11.0).clamp(0.0, 1.0);
            let x = r + frac * (w - 2.0 * r).max(0.0);
            cr.set_source_rgba(1.0, 1.0, 1.0, 1.0);
            cr.arc(x, h / 2.0, r - 1.0, 0.0, TAU);
            let _ = cr.fill();
        });
        uv_body.append(&uv_bar);
        uv_body.append(
            &gtk::Label::builder()
                .label(&uv_note)
                .css_classes(["card-secondary"])
                .xalign(0.0)
                .wrap(true)
                .build(),
        );
        add_card(&flow, &card_widget("/com/github/marcvernet/Weather/icons/card-uv.svg", "UV Index", &uv_body), CardKind::Uv, &open_card);

        // ----- Air Quality: European AQI from the air-quality endpoint -----
        if let Some(aqi) = fc.aqi.as_ref() {
            if let Some(v) = aqi.current.european_aqi {
                let aqi_body = gtk::Box::builder()
                    .orientation(gtk::Orientation::Vertical)
                    .spacing(2)
                    .build();
                aqi_body.append(
                    &gtk::Label::builder()
                        .label(aqi_band(v))
                        .css_classes(["card-value"])
                        .xalign(0.0)
                        .build(),
                );
                aqi_body.append(
                    &gtk::Label::builder()
                        .label(&format!("AQI {}", v.round()))
                        .css_classes(["card-value-sm"])
                        .xalign(0.0)
                        .build(),
                );
                let aqi_bar = gtk::DrawingArea::builder().build();
                aqi_bar.set_size_request(-1, 10);
                aqi_bar.set_margin_top(8);
                aqi_bar.set_margin_bottom(6);
                aqi_bar.set_hexpand(true);
                let frac = (v / 120.0).clamp(0.0, 1.0);
                aqi_bar.set_draw_func(move |_a, cr, w, h| {
                    const TAU: f64 = std::f64::consts::TAU;
                    let w = w as f64;
                    let h = h as f64;
                    let r = h / 2.0;
                    let g = gtk::cairo::LinearGradient::new(0.0, 0.0, w, 0.0);
                    let _ = g.add_color_stop_rgba(0.00, 0.30, 0.85, 0.42, 1.0);
                    let _ = g.add_color_stop_rgba(0.17, 0.98, 0.90, 0.30, 1.0);
                    let _ = g.add_color_stop_rgba(0.34, 0.98, 0.62, 0.25, 1.0);
                    let _ = g.add_color_stop_rgba(0.51, 0.95, 0.30, 0.30, 1.0);
                    let _ = g.add_color_stop_rgba(0.72, 0.65, 0.35, 0.80, 1.0);
                    let _ = g.add_color_stop_rgba(1.00, 0.55, 0.20, 0.25, 1.0);
                    let _ = cr.set_source(g);
                    rounded_rect(cr, 0.0, 0.0, w, h, r);
                    let _ = cr.fill();
                    let x = r + frac * (w - 2.0 * r).max(0.0);
                    cr.set_source_rgba(1.0, 1.0, 1.0, 1.0);
                    cr.arc(x, h / 2.0, r - 1.0, 0.0, TAU);
                    let _ = cr.fill();
                });
                aqi_body.append(&aqi_bar);
                let mut bits: Vec<String> = Vec::new();
                if let Some(p) = aqi.current.pm2_5 {
                    bits.push(format!("PM2.5 {:.0}", p));
                }
                if let Some(n) = aqi.current.nitrogen_dioxide {
                    bits.push(format!("NO\u{2082} {:.0}", n));
                }
                if !bits.is_empty() {
                    aqi_body.append(
                        &gtk::Label::builder()
                            .label(&format!("{} \u{00b5}g/m\u{00b3}", bits.join("  ·  ")))
                            .css_classes(["card-secondary"])
                            .xalign(0.0)
                            .build(),
                    );
                }
                add_card(
                    &flow,
                    &card_widget("/com/github/marcvernet/Weather/icons/card-air.svg", "Air Quality", &aqi_body),
                    CardKind::AirQuality,
                    &open_card,
                );
            }
        }

        // ----- Wind: rows + compass dial, sized to live in the card grid -----
        let unit_s = if is_f { "mph" } else { "km/h" };
        let wind_body = gtk::Box::builder()
            .orientation(gtk::Orientation::Horizontal)
            .spacing(14)
            .build();
        let wind_rows = gtk::Box::builder()
            .orientation(gtk::Orientation::Vertical)
            .hexpand(true)
            .valign(gtk::Align::Center)
            .build();
        let wind_row = |label: &str, value: String| -> gtk::Box {
            let row = gtk::Box::builder()
                .orientation(gtk::Orientation::Horizontal)
                .spacing(8)
                .margin_top(4)
                .margin_bottom(4)
                .build();
            row.append(
                &gtk::Label::builder()
                    .label(label)
                    .css_classes(["card-row-label"])
                    .xalign(0.0)
                    .hexpand(true)
                    .build(),
            );
            row.append(
                &gtk::Label::builder()
                    .label(value)
                    .css_classes(["card-row-value"])
                    .xalign(1.0)
                    .build(),
            );
            row
        };
        let sep = || -> gtk::Separator { gtk::Separator::builder().css_classes(["row-sep"]).build() };
        wind_rows.append(&wind_row(
            "Wind",
            format!("{} {}", current.wind_speed_10m.round(), unit_s),
        ));
        wind_rows.append(&sep());
        wind_rows.append(&wind_row(
            "Gusts",
            format!(
                "{} {}",
                current.wind_gusts_10m.unwrap_or(current.wind_speed_10m).round(),
                unit_s
            ),
        ));
        wind_rows.append(&sep());
        wind_rows.append(&wind_row(
            "Direction",
            format!(
                "{}° {}",
                current.wind_direction_10m.round(),
                api::compass(current.wind_direction_10m)
            ),
        ));
        wind_body.append(&wind_rows);

        // Compass dial. The needle is drawn as two segments with a clear gap
        // around the centre so it never crosses the speed readout.
        let deg = current.wind_direction_10m.to_radians();
        let speed_txt = format!("{}", current.wind_speed_10m.round());
        let compass = gtk::DrawingArea::builder().build();
        compass.set_size_request(118, 118);
        compass.set_valign(gtk::Align::Center);
        compass.set_draw_func(move |_a, cr, w, h| {
            const TAU: f64 = std::f64::consts::TAU;
            let (cx, cy) = (w as f64 / 2.0, h as f64 / 2.0);
            let r = (w.min(h) as f64) / 2.0 - 17.0;
            let ux = |bearing: f64| bearing.sin(); // screen x for meteorological bearing
            let uy = |bearing: f64| -bearing.cos(); // screen y (north = up)
            for i in 0..72 {
                let a = i as f64 * 5.0f64.to_radians();
                let cardinal = i % 18 == 0;
                let inter = i % 9 == 0;
                let len = if cardinal { 8.0 } else if inter { 5.5 } else { 3.0 };
                let alpha = if cardinal { 0.9 } else if inter { 0.55 } else { 0.32 };
                cr.set_source_rgba(1.0, 1.0, 1.0, alpha);
                cr.set_line_width(if cardinal { 1.6 } else { 1.0 });
                cr.move_to(cx + ux(a) * r, cy + uy(a) * r);
                cr.line_to(cx + ux(a) * (r - len), cy + uy(a) * (r - len));
                let _ = cr.stroke();
            }
            let _ = cr.select_font_face(
                "Sans",
                gtk::cairo::FontSlant::Normal,
                gtk::cairo::FontWeight::Bold,
            );
            cr.set_source_rgba(1.0, 1.0, 1.0, 0.95);
            cr.set_font_size(11.0);
            for (text, dx, dy) in [
                ("N", 0.0, -(r + 12.0)),
                ("E", r + 12.0, 0.0),
                ("S", 0.0, r + 12.0),
                ("W", -(r + 12.0), 0.0),
            ] {
                if let Ok(te) = cr.text_extents(text) {
                    cr.move_to(
                        cx + dx - te.width() / 2.0 - te.x_bearing(),
                        cy + dy - te.height() / 2.0 - te.y_bearing(),
                    );
                    let _ = cr.show_text(text);
                }
            }
            // centre speed over unit
            cr.set_font_size(17.0);
            if let Ok(te) = cr.text_extents(&speed_txt) {
                cr.move_to(cx - te.width() / 2.0 - te.x_bearing(), cy - 1.0);
                let _ = cr.show_text(&speed_txt);
            }
            cr.set_font_size(9.5);
            cr.set_source_rgba(1.0, 1.0, 1.0, 0.8);
            let unit_txt = if is_f { "mph" } else { "km/h" };
            if let Ok(te) = cr.text_extents(unit_txt) {
                cr.move_to(cx - te.width() / 2.0 - te.x_bearing(), cy + 13.0);
                let _ = cr.show_text(unit_txt);
            }
            // needle: two segments leaving a hole around the centre text
            let outer = r * 0.84;
            let inner = r * 0.52;
            let (fx, fy) = (cx + ux(deg) * outer, cy + uy(deg) * outer); // from-side (dot)
            let (tx, ty) = (cx - ux(deg) * outer, cy - uy(deg) * outer); // to-side (arrow)
            cr.set_source_rgba(1.0, 1.0, 1.0, 0.95);
            cr.set_line_width(2.0);
            cr.move_to(fx, fy);
            cr.line_to(cx + ux(deg) * inner, cy + uy(deg) * inner);
            let _ = cr.stroke();
            cr.move_to(cx - ux(deg) * inner, cy - uy(deg) * inner);
            cr.line_to(tx, ty);
            let _ = cr.stroke();
            // arrowhead on the "blowing to" end
            let vx = tx - cx;
            let vy = ty - cy;
            let vl = (vx * vx + vy * vy).sqrt().max(1.0);
            let (uxn, uyn) = (vx / vl, vy / vl);
            let (px, py) = (-uyn, uxn);
            cr.move_to(tx, ty);
            cr.line_to(tx - uxn * 9.0 + px * 5.0, ty - uyn * 9.0 + py * 5.0);
            cr.line_to(tx - uxn * 9.0 - px * 5.0, ty - uyn * 9.0 - py * 5.0);
            cr.close_path();
            let _ = cr.fill();
            // dot on the source side
            cr.arc(fx, fy, 5.0, 0.0, TAU);
            let _ = cr.fill();
        });
        wind_body.append(&compass);
        add_card(&flow, &card_widget("/com/github/marcvernet/Weather/icons/card-wind.svg", "Wind", &wind_body), CardKind::Wind, &open_card);

        // Wind card (full width, with compass) moved out of the grid below.

        // Humidity + dew point
        let dew = api::dew_point(current.temperature_2m, current.relative_humidity_2m);
        add_card(
            &flow,
            &card(
                "/com/github/marcvernet/Weather/icons/card-humidity.svg",
                "Humidity",
                &format!("{}%", current.relative_humidity_2m.round()),
                &format!("Dew point {}°", dew.round()),
            ),
            CardKind::Humidity,
            &open_card,
        );

        // ----- Pressure: gauge dial, styled like the wind compass -----
        let p_now = current.pressure_msl;
        let series: Vec<f64> = fc.hourly.pressure_msl.iter().filter_map(|v| *v).collect();
        let (p_lo_day, p_hi_day) = if series.is_empty() {
            (p_now, p_now)
        } else {
            (
                series.iter().cloned().fold(f64::INFINITY, f64::min),
                series.iter().cloned().fold(f64::NEG_INFINITY, f64::max),
            )
        };
        let past = fc.hourly.pressure_msl.get(start.saturating_sub(6)).and_then(|v| *v);
        let trend = match past {
            Some(p) if p_now - p > 0.6 => "Rising",
            Some(p) if p_now - p < -0.6 => "Falling",
            _ => "Steady",
        };
        let press_body = gtk::Box::builder()
            .orientation(gtk::Orientation::Horizontal)
            .spacing(14)
            .build();
        let press_rows = gtk::Box::builder()
            .orientation(gtk::Orientation::Vertical)
            .hexpand(true)
            .valign(gtk::Align::Center)
            .build();
        let press_row = |label: &str, value: String| -> gtk::Box {
            let row = gtk::Box::builder()
                .orientation(gtk::Orientation::Horizontal)
                .spacing(8)
                .margin_top(4)
                .margin_bottom(4)
                .build();
            row.append(
                &gtk::Label::builder()
                    .label(label)
                    .css_classes(["card-row-label"])
                    .xalign(0.0)
                    .hexpand(true)
                    .build(),
            );
            row.append(
                &gtk::Label::builder()
                    .label(value)
                    .css_classes(["card-row-value"])
                    .xalign(1.0)
                    .build(),
            );
            row
        };
        press_rows.append(&press_row("Trend", trend.to_string()));
        press_rows.append(&gtk::Separator::builder().css_classes(["row-sep"]).build());
        press_rows.append(&press_row(
            "Today",
            format!("{}–{} hPa", p_lo_day.round(), p_hi_day.round()),
        ));
        press_body.append(&press_rows);

        let gauge = gtk::DrawingArea::builder().build();
        gauge.set_size_request(118, 118);
        gauge.set_valign(gtk::Align::Center);
        gauge.set_draw_func(move |_a, cr, w, h| {
            let (cx, cy) = (w as f64 / 2.0, h as f64 / 2.0);
            let r = (w.min(h) as f64) / 2.0 - 14.0;
            let ux = |a: f64| a.sin();  // screen x for clockwise-from-top angle
            let uy = |a: f64| -a.cos(); // screen y (top = 0)
            // value → fraction of the 270° arc (gap centred at the bottom)
            let t = ((p_now - 960.0) / (1060.0 - 960.0)).clamp(0.0, 1.0);
            let needle = -135f64.to_radians() + t * 270f64.to_radians();
            // tick ring
            let n = 56;
            for i in 0..=n {
                let a = -135f64.to_radians() + (i as f64 / n as f64) * 270f64.to_radians();
                let near = (a - needle).abs() < 6f64.to_radians();
                let len = if near { 7.0 } else { 4.5 };
                cr.set_source_rgba(1.0, 1.0, 1.0, if near { 0.85 } else { 0.30 });
                cr.set_line_width(1.0);
                cr.move_to(cx + ux(a) * r, cy + uy(a) * r);
                cr.line_to(cx + ux(a) * (r - len), cy + uy(a) * (r - len));
                let _ = cr.stroke();
            }
            // needle: bright rounded dash, same footprint as a tick
            cr.set_source_rgba(1.0, 1.0, 1.0, 0.95);
            cr.set_line_width(3.5);
            cr.set_line_cap(gtk::cairo::LineCap::Round);
            cr.move_to(cx + ux(needle) * (r + 1.5), cy + uy(needle) * (r + 1.5));
            cr.line_to(cx + ux(needle) * (r - 7.0), cy + uy(needle) * (r - 7.0));
            let _ = cr.stroke();
            // centre value over unit
            let _ = cr.select_font_face(
                "Sans",
                gtk::cairo::FontSlant::Normal,
                gtk::cairo::FontWeight::Bold,
            );
            cr.set_source_rgba(1.0, 1.0, 1.0, 0.95);
            let v = p_now.round() as i64;
            let val_txt = if v >= 1000 {
                format!("{}{:03}", v / 1000, v % 1000)
            } else {
                v.to_string()
            };
            cr.set_font_size(17.0);
            if let Ok(te) = cr.text_extents(&val_txt) {
                cr.move_to(cx - te.width() / 2.0 - te.x_bearing(), cy - 1.0);
                let _ = cr.show_text(&val_txt);
            }
            cr.set_font_size(9.5);
            cr.set_source_rgba(1.0, 1.0, 1.0, 0.8);
            if let Ok(te) = cr.text_extents("hPa") {
                cr.move_to(cx - te.width() / 2.0 - te.x_bearing(), cy + 13.0);
                let _ = cr.show_text("hPa");
            }
            // Low / High below the arc ends
            cr.set_source_rgba(1.0, 1.0, 1.0, 0.65);
            cr.set_font_size(9.5);
            let d = std::f64::consts::FRAC_1_SQRT_2 * r;
            for (text, dx, dy) in [("Low", -d, d + 9.0), ("High", d, d + 9.0)] {
                if let Ok(te) = cr.text_extents(text) {
                    cr.move_to(
                        cx + dx - te.width() / 2.0 - te.x_bearing(),
                        cy + dy - te.height() / 2.0 - te.y_bearing(),
                    );
                    let _ = cr.show_text(text);
                }
            }
        });
        press_body.append(&gauge);
        add_card(&flow, &card_widget("/com/github/marcvernet/Weather/icons/card-pressure.svg", "Pressure", &press_body), CardKind::Pressure, &open_card);

        // Visibility
        let vis_m = fc.hourly.visibility.get(start).and_then(|v| *v).unwrap_or(16_000.0);
        let (vis_value, vis_note) = if is_f {
            let mi = vis_m * 0.000621371;
            (
                format!("{:.1} mi", mi),
                if mi >= 10.0 { "Perfectly clear" } else if mi >= 4.0 { "Clear" } else { "Moderate" },
            )
        } else {
            let km = vis_m / 1000.0;
            (
                if km >= 10.0 { format!("{} km", km.round()) } else { format!("{:.1} km", km) },
                if km >= 16.0 { "Perfectly clear" } else if km >= 8.0 { "Clear" } else { "Moderate" },
            )
        };
        add_card(&flow, &card("/com/github/marcvernet/Weather/icons/card-visibility.svg", "Visibility", &vis_value, vis_note), CardKind::Visibility, &open_card);

        // ----- Dew Point: absolute humidity comfort -----
        let dew = fc.current.dew_point_2m;
        let dew_c = if is_f { (dew - 32.0) * 5.0 / 9.0 } else { dew };
        let dew_note = dew_comfort(dew_c);
        add_card(
            &flow,
            &card("/com/github/marcvernet/Weather/icons/card-dew.svg", "Dew Point", &format!("{}°", dew.round()), dew_note),
            CardKind::DewPoint,
            &open_card,
        );

        // ----- Sunrise / Sunset arc tile -----
        // The primary time alternates with the sun's state: before sunrise and
        // after sunset the upcoming sunrise is featured; during the day the
        // upcoming sunset is featured. A sun marker rides the arc (below the
        // horizon when the sun is down).
        let hm = |s: &str| -> Option<u32> {
            let t = s.get(11..16)?;
            let h: u32 = t.get(0..2)?.parse().ok()?;
            let m: u32 = t.get(3..5)?.parse().ok()?;
            Some(h * 60 + m)
        };
        let fmt = |s: &Option<String>| s.as_deref().map(api::fmt_clock).unwrap_or_default();
        let sr = fc.daily.sunrise.first().and_then(|s| hm(s));
        let ss = fc.daily.sunset.first().and_then(|s| hm(s));
        let nowm = hm(&current.time);
        let (sun_title, sun_big, sun_note, t_frac) = match (sr, ss, nowm) {
            (Some(sr0), Some(_), Some(n)) if n < sr0 => (
                "Sunrise",
                fmt(&fc.daily.sunrise.first().cloned()),
                format!("Sunset: {}", fmt(&fc.daily.sunset.first().cloned())),
                -0.14f64,
            ),
            (Some(_), Some(ss0), Some(n)) if n >= ss0 => (
                "Sunrise",
                fmt(&fc.daily.sunrise.get(1).cloned()),
                format!("Sunset: {}", fmt(&fc.daily.sunset.first().cloned())),
                1.14,
            ),
            (Some(sr0), Some(ss0), Some(n)) => (
                "Sunset",
                fmt(&fc.daily.sunset.first().cloned()),
                format!("Sunrise: {}", fmt(&fc.daily.sunrise.first().cloned())),
                ((n - sr0) as f64 / (ss0 - sr0).max(1) as f64).clamp(0.0, 1.0),
            ),
            _ => ("Sun", String::new(), String::new(), 0.5),
        };
        let sun_body = gtk::Box::builder()
            .orientation(gtk::Orientation::Vertical)
            .spacing(2)
            .build();
        sun_body.append(
            &gtk::Label::builder()
                .label(&sun_big)
                .css_classes(["card-value"])
                .xalign(0.0)
                .build(),
        );
        let arc = sun_arc_widget(t_frac, 64);
        sun_body.append(&arc);
        sun_body.append(
            &gtk::Label::builder()
                .label(&sun_note)
                .css_classes(["card-secondary"])
                .xalign(0.0)
                .build(),
        );
        // Sunshine hours out of the available daylight.
        let sun_h = *fc.daily.sunshine_duration.first().unwrap_or(&0.0);
        let day_h = *fc.daily.daylight_duration.first().unwrap_or(&0.0);
        if sun_h > 0.0 && day_h > 0.0 {
            sun_body.append(
                &gtk::Label::builder()
                    .label(&format!(
                        "Sunshine: {:.1} h of {:.1} h daylight",
                        sun_h / 3600.0,
                        day_h / 3600.0
                    ))
                    .css_classes(["card-secondary"])
                    .xalign(0.0)
                    .build(),
            );
        }
        add_card(&flow, &card_widget("/com/github/marcvernet/Weather/icons/card-sun.svg", sun_title, &sun_body), CardKind::Sun, &open_card);

        // ----- Moon: rendered phase disc, next rise/set, visibility state -----
        let mi = moon_info(fc);
        let (moon_title, moon_ev, visible, moon_big, moon_sub) = (
            mi.title,
            mi.event.clone(),
            mi.visible,
            mi.big.clone(),
            mi.sub.clone(),
        );
        let illum = mi.illum;
        let moon_body = gtk::Box::builder()
            .orientation(gtk::Orientation::Horizontal)
            .spacing(14)
            .build();
        // WEATHER_MOON_STYLE=abstract for the flat vector moon; default raster
        let moon_style = std::env::var("WEATHER_MOON_STYLE").unwrap_or_else(|_| "raster".into());
        let tex = if moon_style == "raster" { moon_texture() } else { None };
        let (mtilt, msun, _) =
            moon_geometry(fc, page.location.latitude, page.location.longitude);
        let disc_widget = moon_disc_widget(mi.phase, 92, tex.is_some(), tex, mtilt, msun);
        moon_body.append(&disc_widget);
        let moon_info = gtk::Box::builder()
            .orientation(gtk::Orientation::Vertical)
            .spacing(2)
            .hexpand(true)
            .valign(gtk::Align::Center)
            .build();
        moon_info.append(
            &gtk::Label::builder()
                .label(&moon_big)
                .css_classes(["card-value"])
                .xalign(0.0)
                .build(),
        );
        moon_info.append(
            &gtk::Label::builder()
                .label(&moon_sub)
                .css_classes(["card-secondary"])
                .xalign(0.0)
                .build(),
        );
        moon_info.append(&gtk::Separator::builder().css_classes(["row-sep"]).build());
        let vis_row = gtk::Box::builder()
            .orientation(gtk::Orientation::Horizontal)
            .margin_top(4)
            .build();
        vis_row.append(
            &gtk::Label::builder()
                .label(if moon_ev.is_some() {
                    if visible {
                        "Visible now"
                    } else {
                        "Below horizon"
                    }
                } else {
                    ""
                })
                .css_classes(["card-value-sm"])
                .xalign(0.0)
                .hexpand(true)
                .build(),
        );
        vis_row.append(
            &gtk::Label::builder()
                .label(&format!("{}% illuminated", illum))
                .css_classes(["card-secondary"])
                .xalign(1.0)
                .build(),
        );
        moon_info.append(&vis_row);
        let full_label = mi.full_label();
        let name_row = gtk::Box::new(gtk::Orientation::Horizontal, 8);
        name_row.set_margin_top(2);
        name_row.append(
            &gtk::Label::builder()
                .label(mi.name)
                .css_classes(["card-secondary"])
                .xalign(0.0)
                .hexpand(true)
                .build(),
        );
        name_row.append(
            &gtk::Label::builder()
                .label(&full_label)
                .css_classes(["card-secondary"])
                .xalign(1.0)
                .build(),
        );
        moon_info.append(&name_row);
        moon_body.append(&moon_info);
        add_card(&flow, &card_widget("/com/github/marcvernet/Weather/icons/card-moon.svg", moon_title, &moon_body), CardKind::Moon, &open_card);

        // Chance of rain
        let rain_today = fc
            .daily
            .precipitation_probability_max
            .first()
            .and_then(|v| *v)
            .unwrap_or(0.0);
        add_card(
            &flow,
            &card("/com/github/marcvernet/Weather/icons/card-rain.svg", "Chance of Rain", &format!("{}%", rain_today.round()), "Today"),
            CardKind::Rain,
            &open_card,
        );

        inner.append(&flow);

        // Say where the numbers come from — like Apple Weather's source
        // credit, and tappable so people can see the provider for themselves.
        let source = gtk::LinkButton::builder()
            .uri("https://open-meteo.com/")
            .label("Weather data by Open-Meteo.com")
            .css_classes(["data-source"])
            .halign(gtk::Align::Center)
            .margin_top(20)
            .margin_bottom(4)
            .build();
        inner.append(&source);

        let clamp = adw::Clamp::builder()
            .maximum_size(880)
            .child(&inner)
            .halign(gtk::Align::Center)
            .hexpand(true)
            .build();
        page.set_content(&clamp);
    }

    fn hourly_start_index(&self, fc: &Forecast) -> usize {
        let now = &fc.current.time;
        match fc.hourly.time.iter().position(|t| t >= now) {
            Some(0) => 0,
            Some(i) => i.saturating_sub(1),
            None => 0,
        }
    }
}

// ---------------------------------------------------------------------------
// Small widget helpers
// ---------------------------------------------------------------------------

/// Path of the moon's illuminated region: the lit half-circle plus an
/// elliptical terminator through (e, 0). Drawn as a parametric polyline
/// because cairo re-transforms the stored path by the CTM active at fill
/// time, which would silently undo a nested scale(k, 1).
pub(crate) fn lit_path(cr: &gtk::cairo::Context, r: f64, e: f64) {
    const HP: f64 = std::f64::consts::FRAC_PI_2;
    cr.new_path();
    cr.arc(0.0, 0.0, r, -HP, HP); // right (lit) half
    for i in 1..=32i32 {
        let t = HP - (i as f64) * std::f64::consts::PI / 32.0;
        cr.line_to(e * t.cos(), r * t.sin());
    }
    cr.close_path();
}

/// Path of the moon's dark region — the same terminator, seen from the other
/// side: the unlit half-circle plus the elliptical boundary back through
/// (e, 0). Together with `lit_path` it tiles the disc for every phase, which
/// is why the shadow is drawn from this path rather than by subtracting lit
/// shapes from the disc: a gibbous moon's night side is a narrow lune, and
/// boolean arithmetic on nested lit paths loses it entirely.
pub(crate) fn dark_path(cr: &gtk::cairo::Context, r: f64, e: f64) {
    cr.new_path();
    dark_subpath(cr, r, e);
}

/// `dark_path` without the `new_path`, so two of them can be laid down as one
/// path — even-odd then fills exactly the strip between the two terminators.
fn dark_subpath(cr: &gtk::cairo::Context, r: f64, e: f64) {
    const TAU: f64 = std::f64::consts::TAU;
    const HP: f64 = std::f64::consts::FRAC_PI_2;
    cr.arc(0.0, 0.0, r, HP, TAU - HP); // left (dark) half
    for i in 1..=32i32 {
        let t = -HP + (i as f64) * std::f64::consts::PI / 32.0;
        cr.line_to(e * t.cos(), r * t.sin());
    }
    cr.close_path();
}

/// A sunrise or sunset standing between two hours of the strip: its exact
/// minute where the hours around it have room only for one, the sun at the
/// horizon with the arrow of its errand, and the word for what it is.
fn sun_event_cell(time: &str, kind: &str) -> gtk::Box {
    let cell = gtk::Box::builder()
        .orientation(gtk::Orientation::Vertical)
        .spacing(4)
        .css_classes(["hourly-cell", "sun-event"])
        .build();
    cell.append(&centered_label(
        &api::fmt_clock(time),
        &["hourly-time", "sun-event-time"],
    ));
    let icon = gtk::Image::from_resource(if kind == "Sunrise" {
        "/com/github/marcvernet/Weather/icons/hourly-sunrise.svg"
    } else {
        "/com/github/marcvernet/Weather/icons/hourly-sunset.svg"
    });
    icon.set_pixel_size(30);
    cell.append(&icon);
    cell.append(&centered_label(" ", &["hourly-pop"]));
    cell.append(&centered_label(kind, &["hourly-temp"]));
    cell
}

// ---------------------------------------------------------------------------
// The alert banner: the one promise the app makes about the future
// ---------------------------------------------------------------------------

/// The banner's mind, as data: reads the 15-minute series around now and
/// says what is coming and when — "Rain starting in 45 min", "Snow around
/// 16:30", "Rain ending in 20 min" — plus any note the sky adds ("snow
/// above 400 m"). The banner renders it; the notifier reads the very same
/// verdict, so a promise kept on screen is the promise heard elsewhere.
fn forecast_alert(fc: &Forecast, start: usize) -> (Option<Alert>, Vec<String>) {
    let current = &fc.current;
    let mt = &fc.minutely_15.time;
    let mp = &fc.minutely_15.precipitation;
    let mc = &fc.minutely_15.weather_code;
    let mut alert: Option<Alert> = None;
    let mut notes: Vec<String> = Vec::new();
    if mt.len() >= 2 && mp.len() == mt.len() {
        // Align to the first slot at or after "now" (the series is
        // requested with past_minutes_15=0 but be defensive).
        let base = fc
            .current
            .time
            .get(0..16)
            .and_then(|now| mt.iter().position(|t| t.as_str() >= now))
            .unwrap_or(0);
        let mins_at = |i: usize| -> Option<i64> {
            Some(api::iso_minutes(mt.get(i)?)? - api::iso_minutes(mt.get(base)?)?)
        };
        let kind = |c: u16| -> &'static str {
            if c >= 95 {
                // 95, 96, 99: thunder, with or without hail
                "Thunderstorm"
            } else if c >= 71 {
                "Snow"
            } else if (51..=67).contains(&c) {
                "Rain"
            } else {
                "Precipitation"
            }
        };
        // Is water falling in the minute we are standing in? The
        // rows disagree often enough that the banner asks them in
        // order rather than trusting one: real water in this minute
        // and it may promise an end, every row dry and it may
        // promise a start, and when the sky's own word says rain
        // while the amounts read dry it says nothing at all — the
        // header is already wearing that word. Getting this wrong is
        // what once printed "Rain starting in 40 min" over an
        // afternoon that was already raining.
        let now = now_falling(
            current.precipitation,
            current.weather_code,
            mp.get(base).copied().unwrap_or(0.0),
        );
        let horizon = (base + 17).min(mp.len()); // ~4 h ahead
        // The banner wears the condition's own icon, night or day,
        // so it says rain or snow before you read a word of it.
        let day = current.is_day == 1;
        let due = |i: usize,
                   k: &'static str,
                   phase: AlertPhase,
                   text: String,
                   code: u16| Alert {
            kind: k,
            phase,
            target: mt.get(i).cloned(),
            text,
            icon: api::icon_resource(code, day),
        };
        match now {
            Now::Stopping => {
                if let Some(i) = ((base + 1)..horizon).find(|&i| mp[i] < 0.05) {
                    if let Some(m) = mins_at(i) {
                        if m <= 120 {
                            let k = kind(current.weather_code);
                            // What is ending is what is falling now,
                            // so the banner wears today's sky, not
                            // the dry slot that ends it.
                            alert = Some(due(
                                i,
                                k,
                                AlertPhase::Ending,
                                format!("{} ending in {}", k, in_text(m)),
                                current.weather_code,
                            ));
                        }
                    }
                }
            }
            Now::Dry => {
                if let Some(i) = ((base + 1)..horizon).find(|&i| mp[i] >= 0.1) {
                    let code = *mc.get(i).unwrap_or(&61);
                    let k = kind(code);
                    match mins_at(i) {
                        // Two hours or less: a countdown. Further: a
                        // whole hour's forecast, which the banner
                        // still keeps the date of — and sharpens as
                        // it gets closer.
                        Some(m) if m <= 120 => alert = Some(due(
                            i,
                            k,
                            AlertPhase::Starting,
                            format!("{} starting in {}", k, in_text(m)),
                            code,
                        )),
                        Some(_) => alert = Some(due(
                            i,
                            k,
                            AlertPhase::Around,
                            format!("{} around {}", k, api::fmt_clock(&mt[i])),
                            code,
                        )),
                        None => {}
                    }
                }
            }
            Now::Undecided => {}
        }
    }
    let wintry = matches!(current.weather_code, 71..=77 | 85 | 86)
        || (current.precipitation >= 0.05 && current.temperature_2m <= 1.0);
    if wintry {
        if let Some(h) = fc.hourly.freezing_level_height.get(start).and_then(|v| *v) {
            if (100.0..3000.0).contains(&h) {
                notes.push(format!("snow above {} m", (h / 50.0).round() * 50.0));
            }
        }
    }
    (alert, notes)
}

/// Whether it is worth speaking up, and what to say: (dedup key, summary,
/// body). The caller only asks when nobody is looking at the window — the
/// banner is the notification for whoever is. A `Note` is a fact rather
/// than a promise and never earns a ping; anything more than three hours
/// off is still a rumour about the afternoon, and a minute the day
/// already had is not news (with the banner's own eight minutes of grace,
/// since the series is quarter-hours wide and may run a little late).
fn notify_plan(a: &Alert, city: &str, now_min: i64, said_at: &str) -> Option<(String, String, String)> {
    if a.phase == AlertPhase::Note {
        return None;
    }
    let target = api::iso_minutes(a.target.as_deref()?)?;
    let mins = target - now_min;
    let alive = match a.phase {
        AlertPhase::Ending => mins > 0 && mins <= 180,
        _ => mins >= -8 && mins <= 180,
    };
    if !alive {
        return None;
    }
    let ph = match a.phase {
        AlertPhase::Starting => "start",
        AlertPhase::Ending => "end",
        AlertPhase::Around => "around",
        AlertPhase::Note => "note",
    };
    let key = format!("{city}|{ph}|{}", a.target.as_deref().unwrap_or(""));
    let body = format!("{city}  ·  forecast at {}", api::fmt_clock(said_at));
    Some((key, a.text.clone(), body))
}

/// What the banner is waiting for.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum AlertPhase {
    /// dry now, wet at the minute it counts to
    Starting,
    /// wet now, dry at the minute it counts to
    Ending,
    /// two hours off or more, so named by its hour rather than a countdown
    Around,
    /// nothing due: a fact about the sky, "snow above 400 m"
    Note,
}

/// A promise kept as data — what is coming, which way it is going, the exact
/// minute it is due in the data's own clock, and the sentence it first
/// arrived as — so the banner can be said again later, in the present tense.
#[derive(Clone)]
struct Alert {
    kind: &'static str,
    phase: AlertPhase,
    target: Option<String>,
    text: String,
    icon: String,
}

/// "45 min", "1 h 5 min".
fn in_text(m: i64) -> String {
    if m < 60 {
        format!("{m} min")
    } else {
        format!("{} h {} min", m / 60, m % 60)
    }
}

/// What the rows say about the minute we are standing in, in the order they
/// are trusted. `mm_now` is the current row's rate, `code_now` its word for
/// the sky, and `mm_slot` the 15-minute series' mean for the interval under
/// our feet — the finest voice the model has.
enum Now {
    /// water in this minute: an end can be promised
    Stopping,
    /// every row dry: a start can be promised
    Dry,
    /// the sky's word says rain while the amounts say not yet
    Undecided,
}

fn now_falling(mm_now: f64, code_now: u16, mm_slot: f64) -> Now {
    // The model will call the minute "Light rain" with a dry gauge, and fill
    // a wet hour with slots that read dry; either way the amounts come first,
    // and the word for the sky only ever stops the banner talking.
    if mm_now >= 0.05 || mm_slot >= 0.05 {
        Now::Stopping
    } else if api::wet_code(code_now) {
        Now::Undecided
    } else {
        Now::Dry
    }
}

/// What the banner says about an event `mins` away, or `None` once the minute
/// is spent: a promise the day has already had is not news, and an alert that
/// goes on making it misrepresents the sky. Eight minutes of grace first,
/// since the series is fifteen minutes wide and a slot can run a few minutes
/// late without being a lie.
fn alert_text(a: &Alert, mins: i64) -> Option<String> {
    if a.phase == AlertPhase::Note {
        return Some(a.text.clone()); // a fact, not a countdown
    }
    if mins < -8 {
        return None;
    }
    match a.phase {
        AlertPhase::Note => Some(a.text.clone()),
        AlertPhase::Around if mins > 120 => Some(a.text.clone()),
        // close enough now to be worth counting
        AlertPhase::Around | AlertPhase::Starting if mins > 0 => {
            Some(format!("{} starting in {}", a.kind, in_text(mins)))
        }
        AlertPhase::Around | AlertPhase::Starting => Some(format!("{} now", a.kind)),
        AlertPhase::Ending if mins > 0 => {
            Some(format!("{} ending in {}", a.kind, in_text(mins)))
        }
        AlertPhase::Ending => Some(format!("{} clearing", a.kind)),
    }
}

/// The pill's sentence: what the screen is showing when the network
/// refused to say more. The minute the data was read, and how much older
/// that has since become — the same honesty the banner holds its promises
/// to, worn when the promises themselves are too old to make.
fn stale_text(said_at: &str, age_min: i64) -> String {
    let when = api::fmt_clock(said_at);
    if age_min < 10 {
        format!("Couldn't update · forecast at {when}")
    } else if age_min < 60 {
        format!("Couldn't update · forecast at {when} · {age_min} min old")
    } else {
        format!(
            "Couldn't update · forecast at {when} · {} h old",
            age_min / 60
        )
    }
}

/// The line under the promise: the minute the forecast was taken, how long
/// ago that has since become, and any note that came with the alert.
fn alert_meta(said_at: &str, offset: i64, notes: &[String]) -> String {
    let mut bits = vec![format!("Forecast at {}", api::fmt_clock(said_at))];
    if let Some(said) = api::iso_minutes(said_at) {
        let age = api::city_minutes(offset) - said;
        if age >= 10 {
            bits.push(if age < 60 {
                format!("{age} min old")
            } else {
                format!("{} h old", age / 60)
            });
        }
    }
    bits.extend_from_slice(notes);
    bits.join("  ·  ")
}

/// The banner: the promise, the condition's own icon, the minute the forecast
/// was read, and a cross to put it away until the next update. It also keeps
/// its own clock — the minutes are measured against the city's real minute,
/// not the minute the page happened to be built — so a window left open all
/// evening cannot go on promising rain that arrived an hour ago.
fn alert_banner(a: &Alert, said_at: &str, offset: i64, notes: &[String]) -> gtk::Box {
    let bar = glass_box(&["alert-banner"], 0);
    bar.set_orientation(gtk::Orientation::Horizontal);
    bar.set_spacing(12);

    let icon = gtk::Image::from_resource(&a.icon);
    icon.set_pixel_size(34);
    icon.set_valign(gtk::Align::Center);
    bar.append(&icon);

    let lines = gtk::Box::builder()
        .orientation(gtk::Orientation::Vertical)
        .spacing(1)
        .hexpand(true)
        .valign(gtk::Align::Center)
        .build();
    let title = gtk::Label::builder()
        .label(&a.text)
        .css_classes(["alert-title"])
        .xalign(0.0)
        .build();
    let meta = gtk::Label::builder()
        .label(alert_meta(said_at, offset, notes))
        .css_classes(["alert-meta"])
        .xalign(0.0)
        .build();
    lines.append(&title);
    lines.append(&meta);
    bar.append(&lines);

    let dismiss = gtk::Button::builder()
        .css_classes(["flat", "alert-dismiss"])
        .tooltip_text("Dismiss until the next update")
        .valign(gtk::Align::Center)
        .build();
    let cross =
        gtk::Image::from_resource("/com/github/marcvernet/Weather/icons/alert-dismiss.svg");
    cross.set_pixel_size(14);
    dismiss.set_child(Some(&cross));
    accessible(&dismiss, "Dismiss until the next update");
    let away = bar.clone();
    dismiss.connect_clicked(move |_| away.set_visible(false));
    bar.append(&dismiss);

    // Half a minute is finer than anyone reads a countdown by, and cheap
    // enough to run. The widgets are held weakly: when the page is rebuilt
    // for the next update, this timer simply has nothing left to say.
    let (t_w, m_w, b_w) = (title.downgrade(), meta.downgrade(), bar.downgrade());
    let (alert, said, notes) = (a.clone(), said_at.to_string(), notes.to_vec());
    glib::timeout_add_local(std::time::Duration::from_secs(30), move || {
        let (Some(t), Some(m), Some(b)) = (t_w.upgrade(), m_w.upgrade(), b_w.upgrade()) else {
            return glib::ControlFlow::Break;
        };
        let now = api::city_minutes(offset);
        if api::iso_minutes(&said).is_some_and(|s| now - s > 3 * 60) {
            b.set_visible(false); // three hours since the sky was read
            return glib::ControlFlow::Break;
        }
        if let Some(due) = alert.target.as_deref().and_then(api::iso_minutes) {
            match alert_text(&alert, due - now) {
                Some(text) => t.set_text(&text),
                None => {
                    b.set_visible(false); // the promised minute is spent
                    return glib::ControlFlow::Break;
                }
            }
        }
        m.set_text(&alert_meta(&said, offset, &notes));
        glib::ControlFlow::Continue
    });
    bar
}

/// One of the hour strip's two arrows: the condition card's own navy chevron
/// on a white disc, parked over the edge of the hours and faded in only while
/// the pointer is over the card.

/// The shortcuts window, built from `KEYS` — the same table the accelerators
/// are bound from, which is the only arrangement in which the window cannot
/// advertise a key the app ignores.
fn build_shortcuts(parent: &adw::ApplicationWindow) -> gtk::ShortcutsWindow {
    let win = gtk::ShortcutsWindow::builder()
        .title("Keyboard Shortcuts")
        // This window is kept and reopened, so a close request must hide it
        // rather than destroy it — said out loud instead of left to
        // GtkWindow's default, which the reader has to look up.
        .hide_on_close(true)
        .build();
    win.set_transient_for(Some(parent));
    win.set_modal(false);
    // GTK builds the header's cross with can-focus off, so Tab walked past
    // the one control that puts this window away. It is named by GTK itself,
    // so all that is missing is a place in the tab ring — and Escape, whose
    // binding the window carries, is no help to anyone who cannot see it.
    for b in find_widgets_in(win.upcast_ref(), &|x| {
        x.downcast_ref::<gtk::Button>()
            .map(|b| b.css_classes().iter().any(|c| c.as_str() == "close"))
            == Some(true)
    }) {
        b.set_can_focus(true);
    }
    // One section, several groups — and the reason is a bug, not tidiness.
    // GtkShortcutsWindow puts every section in a stack and, once that stack
    // has more than three children (its two private search pages count
    // towards it), grows a menu-button-and-popover section selector in the
    // header. Picking a row in that popover left the window impossible to
    // close: no click and no key reached it any more. With a single section
    // GTK never builds the selector, and nothing is lost — a shortcuts
    // window is read, not navigated, and the whole list is now on the one
    // page that is showing. The groups still say what each block is for.
    let section = gtk::ShortcutsSection::builder()
        .section_name("shortcuts")
        .title("Keyboard Shortcuts")
        .build();
    for (_id, title, rows) in key_sections() {
        // No view-name on the groups either, for the same reason: GTK hides
        // a group whose view the window does not ask for, and a shortcuts
        // window with nothing in it is a lie.
        let group = gtk::ShortcutsGroup::builder().title(title).build();
        for k in rows {
            group.add_shortcut(
                &gtk::ShortcutsShortcut::builder()
                    .accelerator(k.accel)
                    .title(k.title)
                    .shortcut_type(gtk::ShortcutType::Accelerator)
                    .build(),
            );
        }
        section.add_group(&group);
    }
    win.add_section(&section);
    // No scroller around the page, though the list is long: a ScrolledWindow
    // negotiates a minimum height of nothing and this window is not
    // resizable, so wrapping it gave us a 101-pixel-tall window holding 101
    // pixels of a 648-pixel list. Unwrapped, the page asks for its natural
    // height, which is under what even a small laptop has to give.
    win
}

/// Everything in a tree matching a test, deepest-first is good enough.
fn find_widgets_in(root: &gtk::Widget, want: &dyn Fn(&gtk::Widget) -> bool) -> Vec<gtk::Widget> {
    let mut out = Vec::new();
    let mut w = Some(root.clone());
    while let Some(cur) = w {
        if want(&cur) {
            out.push(cur.clone());
        }
        if let Some(kid) = cur.first_child() {
            out.extend(find_widgets_in(&kid, want));
        }
        w = cur.next_sibling();
    }
    out
}

fn strip_arrow(res: &str, tip: &str) -> gtk::Button {
    let b = gtk::Button::builder()
        .css_classes(["strip-arrow"])
        .tooltip_text(tip)
        .valign(gtk::Align::Center)
        .build();
    accessible(&b, tip);
    // Out of the tab ring on purpose: the arrows are the pointer's doing, and
    // only appear under it, so tabbing to a chevron nobody can see would lead
    // a keyboard visitor into the dark. The strip itself takes the keys.
    b.set_can_focus(false);
    let img = gtk::Image::from_resource(res);
    img.set_pixel_size(18);
    b.set_child(Some(&img));
    b
}

/// Where an arrow sends the strip: most of a screenful from where it stands
/// — or from where it is already on its way to, if it is mid-slide, so that a
/// second click adds another page instead of replaying the last one — clamped
/// to the two ends so it comes to rest on the first or last hour rather than
/// running past it.
/// The strip's four keys, run against one page's strip: whether it took the
/// key, and if so the arrows' own slide does the moving, so a key pressed
/// mid-glide hands over from where the strip is heading rather than tugging
/// it two ways.
fn strip_keys_against(
    scroll: &gtk::ScrolledWindow,
    slide: &Slide,
    cells: &Rc<Cell<usize>>,
    key: gtk::gdk::Key,
) -> bool {
    let a = scroll.hadjustment();
    let cell = if cells.get() > 0 {
        a.upper() / cells.get() as f64
    } else {
        a.page_size() * 0.5
    };
    let from = slide
        .borrow()
        .as_ref()
        .map(|(_, to)| *to)
        .unwrap_or_else(|| a.value());
    match strip_key(key, from, cell, a.page_size(), a.upper()) {
        Some(to) => {
            glide(scroll, Rc::clone(slide), to);
            true
        }
        None => false,
    }
}

fn slide_target(from: f64, page: f64, upper: f64, dir: f64) -> f64 {
    let page = page.max(1.0);
    let room = (upper - page).max(0.0);
    (from + page * 0.8 * dir).clamp(0.0, room)
}

/// Where the strip is `t` of the way through a slide, 0 at the start and 1 at
/// the end. An ease-out cubic: it leaves briskly and arrives gently, which is
/// how a flicked list behaves. Deliberately front-loaded — a slide that
/// spends half its time crossing the first half of the distance only feels
/// like it is taking its time.
fn slide_at(from: f64, to: f64, t: f64) -> f64 {
    if t <= 0.0 {
        from
    } else if t >= 1.0 {
        to
    } else {
        from + (to - from) * (1.0 - (1.0 - t).powi(3))
    }
}

/// A slide in flight: its timer and where it is bound for. One per strip,
/// shared by both arrows, so the second click ends the first rather than
/// fighting it over the adjustment.
type Slide = Rc<RefCell<Option<(glib::SourceId, f64)>>>;

/// Slide the strip a page in the direction asked for: -1 back through the
/// hours, +1 towards the ones still to come. GTK gives a ScrolledWindow no
/// animation of its own, so the position is stepped by the clock — sixty
/// times a second for a fifth of a second, long enough to read as motion and
/// short enough that nobody waits on it. A hop, or an app told not to
/// animate, simply arrives.
fn slide_strip(scroll: &gtk::ScrolledWindow, slide: Slide, dir: f64) {
    let a = scroll.hadjustment();
    let bound = slide.borrow().as_ref().map(|(_, to)| *to);
    let to = slide_target(
        bound.unwrap_or_else(|| a.value()),
        a.page_size(),
        a.upper(),
        dir,
    );
    glide(scroll, slide, to);
}

/// Where a key leaves the strip: ← and → one hour, Home and End the two
/// ends, clamped the way the arrows clamp so the strip comes to rest on an
/// hour rather than in the empty space past it. `None` is a key that is not
/// the strip's business, and carries on up to the window.
fn strip_key(key: gtk::gdk::Key, from: f64, cell: f64, page: f64, upper: f64) -> Option<f64> {
    let room = (upper - page.max(1.0)).max(0.0);
    // Every hour already in view: there is nowhere to go, so this is not the
    // strip's key and the window keeps it. The arrows are not drawn in that
    // case either — swallowing a key to achieve nothing is worse than
    // handing it to someone who could have used it.
    if room <= 0.5 {
        return None;
    }
    let one = |d: f64| (from + cell * d).clamp(0.0, room);
    if key == gtk::gdk::Key::Left {
        Some(one(-1.0))
    } else if key == gtk::gdk::Key::Right {
        Some(one(1.0))
    } else if key == gtk::gdk::Key::Home {
        Some(0.0)
    } else if key == gtk::gdk::Key::End {
        Some(room)
    } else {
        None
    }
}

/// Which city Alt+an arrow lands on: one step along the saved list,
/// wrapping at both ends, and the first city when nothing is on screen yet
/// (or when the page that was on screen has just been deleted).
fn city_step(len: usize, here: Option<usize>, dir: i64) -> Option<usize> {
    if len == 0 {
        return None;
    }
    Some(match here {
        Some(i) if i < len => ((i as i64 + dir).rem_euclid(len as i64)) as usize,
        _ => 0,
    })
}

/// Carry the strip to an absolute position, easing the way the arrows do.
/// Arrows and keyboard share this, so a key pressed mid-slide takes over
/// from where the strip is heading instead of fighting it back to the start.
fn glide(scroll: &gtk::ScrolledWindow, slide: Slide, to: f64) {
    let a = scroll.hadjustment();
    if let Some((id, _)) = slide.borrow_mut().take() {
        id.remove();
    }
    let (from, animate) = (
        a.value(),
        gtk::Settings::default().is_some_and(|s| s.is_gtk_enable_animations()),
    );
    if (to - from).abs() < 1.0 || !animate {
        a.set_value(to);
        return;
    }
    let started = std::time::Instant::now();
    let span = std::time::Duration::from_millis(200);
    let for_timer = Rc::clone(&slide);
    let id = glib::timeout_add_local(std::time::Duration::from_millis(16), move || {
        let t = started.elapsed().as_secs_f64() / span.as_secs_f64();
        a.set_value(slide_at(from, to, t));
        if t >= 1.0 {
            for_timer.borrow_mut().take();
            glib::ControlFlow::Break
        } else {
            glib::ControlFlow::Continue
        }
    });
    *slide.borrow_mut() = Some((id, to));
}

/// Which arrows have somewhere to go. An arrow that would scroll nothing is
/// not dimmed, it is simply not there: at the first hour the left one is
/// gone, at the last the right one, and when the hours all fit without
/// scrolling, both are.
fn sync_arrows(scroll: &gtk::ScrolledWindow, back: &gtk::Button, on: &gtk::Button) {
    let a = scroll.hadjustment();
    let page = a.page_size().max(1.0);
    let room = (a.upper() - page).max(0.0);
    back.set_visible(a.value() > 0.5);
    on.set_visible(room > 0.5 && a.value() < room - 0.5);
}

/// The name of a half, inside a card that holds two. The card's own title is
/// the data on show, so these only have to say which span of time is which.
fn section_caption(text: &str) -> gtk::Label {
    gtk::Label::builder()
        .label(text)
        .css_classes(["card-section"])
        .xalign(0.0)
        .build()
}

fn centered_label(text: &str, classes: &[&str]) -> gtk::Label {
    let l = gtk::Label::builder().label(text).build();
    for c in classes {
        l.add_css_class(c);
    }
    l
}

// ---------------------------------------------------------------------------
// Card detail dialogs: tapping a glass card opens an adw::Dialog with the
// 24-hour story behind its number.
// ---------------------------------------------------------------------------

/// 24 values from `start`; missing hours become NaN (skipped by charts).
fn take24(vals: &[f64], start: usize) -> Vec<f64> {
    vals.iter().skip(start).take(24).copied().collect()
}

fn take24_opt(vals: &[Option<f64>], start: usize) -> Vec<f64> {
    vals.iter()
        .skip(start)
        .take(24)
        .map(|v| v.unwrap_or(f64::NAN))
        .collect()
}

/// Simple auto-scaled 24 h line chart shared by the detail dialogs.
fn line_chart(series: &[(&str, Vec<f64>, (f64, f64, f64))], unit: &str) -> gtk::DrawingArea {
    let da = gtk::DrawingArea::builder().build();
    da.set_size_request(-1, 140);
    da.set_hexpand(true);
    let series: Vec<(String, Vec<f64>, (f64, f64, f64))> = series
        .iter()
        .map(|(name, vals, col)| (name.to_string(), vals.clone(), *col))
        .collect();
    let unit = unit.to_string();
    da.set_draw_func(move |_a, cr, w, h| {
        let (w, h) = (w as f64, h as f64);
        let (pl, pr, pt, pb) = (40.0, 8.0, 12.0, 18.0);
        let (mut lo, mut hi) = (f64::INFINITY, f64::NEG_INFINITY);
        for (_, vals, _) in &series {
            for &v in vals {
                if v.is_finite() {
                    lo = lo.min(v);
                    hi = hi.max(v);
                }
            }
        }
        if !lo.is_finite() || !hi.is_finite() {
            return;
        }
        if hi - lo < 1e-6 {
            hi += 1.0;
            lo -= 1.0;
        }
        let pad = (hi - lo) * 0.12;
        let (lo, hi) = (lo - pad, hi + pad);
        let x_at = |i: usize, n: usize| {
            pl + (w - pl - pr) * (i as f64 / (n.saturating_sub(1)).max(1) as f64)
        };
        let y_at = |v: f64| pt + (h - pt - pb) * (1.0 - (v - lo) / (hi - lo));
        // grid lines at the labelled levels
        cr.set_line_width(1.0);
        cr.set_source_rgba(1.0, 1.0, 1.0, 0.14);
        cr.move_to(pl, y_at(hi) + 0.5);
        cr.line_to(w - pr, y_at(hi) + 0.5);
        cr.move_to(pl, y_at(lo) - 0.5);
        cr.line_to(w - pr, y_at(lo) - 0.5);
        let _ = cr.stroke();
        // range + time labels
        cr.set_source_rgba(1.0, 1.0, 1.0, 0.55);
        cr.set_font_size(9.5);
        let fmt = |v: f64| {
            if unit == "°" || v.abs() >= 100.0 {
                format!("{}", v.round())
            } else {
                format!("{:.1}", v)
            }
        };
        cr.move_to(2.0, y_at(hi) + 3.0);
        let _ = cr.show_text(&fmt(hi));
        cr.move_to(2.0, y_at(lo) + 3.0);
        let _ = cr.show_text(&fmt(lo));
        cr.move_to(pl, h - 5.0);
        let _ = cr.show_text("now");
        let right = "24 h";
        let ext = match cr.text_extents(right) {
            Ok(e) => e,
            Err(_) => return,
        };
        cr.move_to(w - pr - ext.width(), h - 5.0);
        let _ = cr.show_text(right);
        // the series; the first one also gets a soft fill
        for (idx, (_, vals, col)) in series.iter().enumerate() {
            let n = vals.len();
            if n < 2 {
                continue;
            }
            if idx == 0 {
                cr.move_to(x_at(0, n), h - pb);
                for (i, &v) in vals.iter().enumerate() {
                    if v.is_finite() {
                        cr.line_to(x_at(i, n), y_at(v));
                    }
                }
                cr.line_to(x_at(n - 1, n), h - pb);
                cr.close_path();
                cr.set_source_rgba(col.0, col.1, col.2, 0.16);
                let _ = cr.fill();
            }
            cr.set_line_width(2.0);
            cr.set_line_join(gtk::cairo::LineJoin::Round);
            cr.set_source_rgb(col.0, col.1, col.2);
            let mut started = false;
            for (i, &v) in vals.iter().enumerate() {
                if v.is_finite() {
                    if started {
                        cr.line_to(x_at(i, n), y_at(v));
                    } else {
                        cr.move_to(x_at(i, n), y_at(v));
                        started = true;
                    }
                } else {
                    started = false;
                }
            }
            let _ = cr.stroke();
        }
    });
    da
}

/// Colour key for line charts.
fn legend_box(items: &[(&str, (f64, f64, f64))]) -> gtk::Box {
    let row = gtk::Box::builder()
        .orientation(gtk::Orientation::Horizontal)
        .spacing(14)
        .build();
    for (name, col) in items {
        let item = gtk::Box::builder()
            .orientation(gtk::Orientation::Horizontal)
            .spacing(5)
            .build();
        let sw = gtk::DrawingArea::builder().build();
        sw.set_size_request(12, 12);
        sw.set_valign(gtk::Align::Center);
        let col = *col;
        sw.set_draw_func(move |_a, cr, w, h| {
            cr.set_source_rgb(col.0, col.1, col.2);
            cr.arc(w as f64 / 2.0, h as f64 / 2.0, 4.0, 0.0, std::f64::consts::TAU);
            let _ = cr.fill();
        });
        item.append(&sw);
        item.append(
            &gtk::Label::builder()
                .label(*name)
                .css_classes(["card-secondary"])
                .build(),
        );
        row.append(&item);
    }
    row
}

/// Label/value row inside a detail dialog.
fn info_row(label: &str, value: &str) -> gtk::Box {
    let row = gtk::Box::builder()
        .orientation(gtk::Orientation::Horizontal)
        .margin_top(3)
        .margin_bottom(3)
        .build();
    row.append(
        &gtk::Label::builder()
            .label(label)
            .css_classes(["card-row-label"])
            .xalign(0.0)
            .hexpand(true)
            .build(),
    );
    row.append(
        &gtk::Label::builder()
            .label(value)
            .css_classes(["card-row-value"])
            .xalign(1.0)
            .build(),
    );
    row
}

/// Sunrise/sunset arc with the glowing sun marker; shared by the card and
/// the detail dialog.
fn sun_arc_widget(t_frac: f64, height: i32) -> gtk::DrawingArea {
    let arc = gtk::DrawingArea::builder().build();
    arc.set_size_request(-1, height);
    arc.set_hexpand(true);
    arc.set_draw_func(move |_a, cr, w, h| {
        let w = w as f64;
        let h = h as f64;
        let line_y = h * 0.52;
        let amp = h * 0.50;
        let (x0, x1) = (-0.18f64, 1.18f64); // sine extends past the events
        let px = |t: f64| (t - x0) / (x1 - x0) * w;
        let py = |t: f64| line_y - amp * (std::f64::consts::PI * t).sin();
        // the sun's path
        cr.set_line_width(3.0);
        cr.set_line_join(gtk::cairo::LineJoin::Round);
        cr.set_source_rgba(1.0, 1.0, 1.0, 0.38);
        let steps = 96.0;
        for i in 0..=steps as i32 {
            let t = x0 + (x1 - x0) * i as f64 / steps;
            if i == 0 {
                cr.move_to(px(t), py(t));
            } else {
                cr.line_to(px(t), py(t));
            }
        }
        let _ = cr.stroke();
        // horizon
        cr.set_line_width(1.0);
        cr.set_source_rgba(1.0, 1.0, 1.0, 0.5);
        cr.move_to(0.0, line_y);
        cr.line_to(w, line_y);
        let _ = cr.stroke();
        // sun marker: glowing dot above the horizon, hollow ring below
        let (sx, sy) = (px(t_frac), py(t_frac));
        let above = (0.0..=1.0).contains(&t_frac);
        if above {
            cr.set_source_rgba(1.0, 1.0, 1.0, 0.22);
            cr.arc(sx, sy, 9.5, 0.0, std::f64::consts::TAU);
            let _ = cr.fill();
            cr.set_source_rgba(1.0, 1.0, 1.0, 0.95);
            cr.arc(sx, sy, 5.0, 0.0, std::f64::consts::TAU);
            let _ = cr.fill();
        } else {
            cr.set_source_rgba(1.0, 1.0, 1.0, 0.8);
            cr.set_line_width(2.0);
            cr.arc(sx, sy, 5.0, 0.0, std::f64::consts::TAU);
            let _ = cr.stroke();
        }
    });
    arc
}

/// Photo texture of the moon as a cairo image surface (built once per call;
/// cheap at 260²).
pub(crate) fn moon_texture() -> Option<gtk::cairo::ImageSurface> {
    gdk_pixbuf::Pixbuf::from_resource("/com/github/marcvernet/Weather/moon/moon.jpg")
        .ok()
        .and_then(|pix| {
            let pw = pix.width() as usize;
            let ph = pix.height() as usize;
            let ch = pix.n_channels() as usize;
            let rs = pix.rowstride() as usize;
            let src = pix.read_pixel_bytes();
            let src = src.as_ref();
            // BGRA byte order for FORMAT_RGB24 (little-endian)
            let mut buf = vec![255u8; pw * ph * 4];
            for y in 0..ph {
                for x in 0..pw {
                    let i = y * rs + x * ch;
                    // The source scan is mirrored east-west (a view from
                    // "below" the Moon); the sky and the card want the
                    // northern-hemisphere view — Mare Crisium top right.
                    let o = (y * pw + (pw - 1 - x)) * 4;
                    buf[o] = src[i + 2]; // B
                    buf[o + 1] = src[i + 1]; // G
                    buf[o + 2] = src[i]; // R
                }
            }
            gtk::cairo::ImageSurface::create_for_data(
                buf,
                gtk::cairo::Format::Rgb24,
                pw as i32,
                ph as i32,
                (pw * 4) as i32,
            )
            .ok()
        })
}

/// The moon disc as a single cairo pass; `raster` paints the NASA texture
/// (shaded by phase) while the abstract style is a flat white phase shape.
/// `tilt` is the angle selenographic north hangs at (it rotates the maria);
/// `sun` is the angle of the sun (it rotates the terminator). They come
/// from `moon_geometry` and move independently — which is the whole
/// difference between a moon and a moon-coloured clock hand.
fn moon_disc_widget(
    phase: f64,
    size: i32,
    raster: bool,
    tex: Option<gtk::cairo::ImageSurface>,
    tilt: f64,
    sun: f64,
) -> gtk::Widget {
    let da = gtk::DrawingArea::builder().build();
    da.set_size_request(size, size);
    da.set_valign(gtk::Align::Center);
    da.set_halign(gtk::Align::Start);
    if raster {
        let tex = tex.unwrap();
        da.set_draw_func(move |_a, cr, w, h| {
            paint_moon_disc(cr, w as f64, h as f64, phase, tilt, sun, &tex);
            dump_moon_disc(&tex, w as f64, h as f64, phase, tilt, sun);
        });
    } else {
        da.set_draw_func(move |_a, cr, w, h| {
            const TAU: f64 = std::f64::consts::TAU;
            let (cx, cy) = (w as f64 / 2.0, h as f64 / 2.0);
            let r = (w.min(h) as f64) / 2.0 - 3.0;
            let theta = TAU * phase;
            cr.set_source_rgba(1.0, 1.0, 1.0, 0.30);
            cr.set_line_width(1.2);
            cr.arc(cx, cy, r, 0.0, TAU);
            let _ = cr.stroke();
            let _ = cr.save();
            cr.translate(cx, cy);
            cr.rotate(sun);
            lit_path(cr, r, r * theta.cos());
            cr.set_source_rgba(1.0, 1.0, 1.0, 0.92);
            let _ = cr.fill();
            let _ = cr.restore();
        });
    }
    da.upcast()
}

/// Paint the moon's night side in the disc-centred coordinate system the
/// caller has already rotated. One fill of `dark_path` carries the shadow at
/// the veil's full strength and is bounded by the true terminator; three
/// disjoint strips of `dark_path` pairs then step a penumbra across that line
/// into the lit side, each strip carrying its own alpha. The strips have to be
/// disjoint: cairo composites every fill, so overlapping copies of the same
/// region would multiply to `1 - (1 - veil/n)^n` and never reach the veil at
/// all — a night side that leaks stars. `tone` is the colour of the shadow
/// itself and `veil` how strongly it sits on the texture: the sky wants a full
/// opaque veil of earthshine (the real night side glows faintly with light
/// bounced off the Earth, and no star may shine through the moon), while the
/// card floats on glass and only needs a translucent slate veil — the moon
/// keeps its face, the dark side just dims towards midnight blue.
pub(crate) fn shade_night_side(
    cr: &gtk::cairo::Context,
    r: f64,
    e: f64,
    tone: (f64, f64, f64),
    veil: f64,
) {
    const TAU: f64 = std::f64::consts::TAU;
    let soft = (r * 0.085).max(1.0);
    let edge = |e: f64| e.clamp(-r * 0.999, r * 0.999);
    let _ = cr.save();
    cr.arc(0.0, 0.0, r, 0.0, TAU);
    cr.clip();
    dark_path(cr, r, edge(e));
    cr.set_source_rgba(tone.0, tone.1, tone.2, veil);
    let _ = cr.fill();
    cr.set_fill_rule(gtk::cairo::FillRule::EvenOdd);
    for (step, a) in [(0.0, 0.50), (1.0, 0.24), (2.0, 0.10)] {
        let (lo, hi) = (edge(e + soft * step), edge(e + soft * (step + 1.0)));
        if hi <= lo {
            continue;
        }
        dark_subpath(cr, r, hi);
        dark_subpath(cr, r, lo);
        cr.set_source_rgba(tone.0, tone.1, tone.2, veil * a);
        let _ = cr.fill();
    }
    let _ = cr.restore();
}

/// The moon card's disc, end to end: the mariae at their own angle, then the
/// shadow at the sun's. Each pass gets a frame of its own — the CTM that was
/// left open between these two is what flung the shadow out through the rim,
/// because the shadow pass began by centring itself on the widget while the
/// maria pass had already centred and rotated it, so the disc was painted
/// twice over and the night side landed a radius up and to the right of the
/// moon. Card and tests share this one function for the same reason: the
/// harness that once "proved" the shadow right had copied the drawing out by
/// hand, bugs and all.
pub(crate) fn paint_moon_disc(
    cr: &gtk::cairo::Context,
    w: f64,
    h: f64,
    phase: f64,
    tilt: f64,
    sun: f64,
    tex: &gtk::cairo::ImageSurface,
) {
    const TAU: f64 = std::f64::consts::TAU;
    let (cx, cy) = (w / 2.0, h / 2.0);
    let r = w.min(h) / 2.0 - 3.0;
    let (tex_w, tex_h) = (tex.width() as f64, tex.height() as f64);
    // The maria hang at their own angle: north points wherever the ecliptic
    // north points in this city's sky, never mirrored. The clip holds against
    // the scale, so one frame serves both.
    let _ = cr.save();
    cr.translate(cx, cy);
    cr.rotate(tilt);
    cr.arc(0.0, 0.0, r, 0.0, TAU);
    cr.clip();
    cr.scale((2.0 * r) / tex_w, (2.0 * r) / tex_h);
    let _ = cr.set_source_surface(tex, -tex_w / 2.0, -tex_h / 2.0);
    let _ = cr.paint();
    let _ = cr.restore();
    // The shadow turns to the sun on its own axis — the illuminated limb
    // faces the sun whatever the maria are doing. The night side is veiled,
    // never blacked out: the maria keep showing through like the reference
    // moon. No outline ring: an opaque textured disc draws its own edge.
    let _ = cr.save();
    cr.translate(cx, cy);
    cr.rotate(sun);
    shade_night_side(cr, r, r * (TAU * phase).cos(), (0.05, 0.08, 0.16), 0.62);
    let _ = cr.restore();
}

/// `WEATHER_TEST_MOON_DUMP=<name.ppm>` writes the moon card's disc into the
/// app's cache directory as a PPM, painted by the same `paint_moon_disc` the
/// widget just used — the way to see what the card really draws when a
/// screenshot of the window is not available. Every page of the carousel has
/// a moon card, so the first one to paint is not the one on screen: each
/// distinct phase-and-angle triple gets its own file (`disc-1.ppm`,
/// `disc-2.ppm`, …) with the numbers that produced it in a `.txt` beside it.
/// A disc without its numbers is a picture of an argument.
fn dump_moon_disc(
    tex: &gtk::cairo::ImageSurface,
    w: f64,
    h: f64,
    phase: f64,
    tilt: f64,
    sun: f64,
) {
    use std::sync::Mutex;
    static SEEN: Mutex<Vec<(i64, i64, i64)>> = Mutex::new(Vec::new());
    let Some(requested) = std::env::var("WEATHER_TEST_MOON_DUMP").ok() else {
        return;
    };
    let Some(name) = std::path::Path::new(&requested)
        .file_name()
        .filter(|n| n.to_string_lossy().ends_with(".ppm"))
        .map(|n| n.to_string_lossy().to_string())
    else {
        return;
    };
    // One file per distinct sky, quantised so a redraw of the same moon does
    // not fill the cache.
    let quant = |v: f64| (v * 1e4).round() as i64;
    let key = (quant(phase), quant(tilt), quant(sun));
    let index = {
        let Ok(mut seen) = SEEN.lock() else { return };
        if seen.contains(&key) {
            return;
        }
        seen.push(key);
        seen.len() - 1
    };
    let dir = std::env::var("XDG_CACHE_HOME")
        .ok()
        .filter(|d| !d.is_empty())
        .or_else(|| std::env::var("HOME").ok().map(|home| format!("{home}/.cache")))
        .unwrap_or_else(|| ".".to_string());
    let (wi, hi) = (w.max(1.0) as i32, h.max(1.0) as i32);
    let Ok(mut surface) = gtk::cairo::ImageSurface::create(gtk::cairo::Format::ARgb32, wi, hi)
    else {
        return;
    };
    {
        let Ok(cr) = gtk::cairo::Context::new(&surface) else { return };
        cr.set_source_rgb(0.09, 0.12, 0.17);
        let _ = cr.paint();
        paint_moon_disc(&cr, w, h, phase, tilt, sun, tex);
    }
    surface.flush();
    let Ok(pixels) = surface.data() else { return };
    let mut out = format!("P6\n{wi} {hi}\n255\n").into_bytes();
    for px in pixels.chunks_exact(4) {
        out.extend_from_slice(&[px[2], px[1], px[0]]);
    }
    let stem = name.trim_end_matches(".ppm");
    let file = if index == 0 {
        name.clone()
    } else {
        format!("{stem}-{index}.ppm")
    };
    let path = std::path::Path::new(&dir).join(file);
    let _ = std::fs::write(&path, out);
    let _ = std::fs::write(
        path.with_extension("txt"),
        format!("phase {phase}\ntilt {tilt}\nsun {sun}\nwidget {w}x{h}\n"),
    );
}

/// Everything derived from the lunar data, shared by card and dialog.
struct MoonInfo {
    title: &'static str,
    event: Option<(String, i64)>,
    visible: bool,
    big: String,
    sub: String,
    phase: f64,
    illum: i64,
    name: &'static str,
    full_in: i64,
    next_rise: Option<(String, i64)>,
    next_set: Option<(String, i64)>,
}

/// Tonight's lunar phase, shared by the moon card and the night-sky moon.
/// Honours `WEATHER_TEST_MOON_PHASE=<0..1>` for previews (0/1 = new,
/// 0.25 = first quarter, 0.5 = full, >0.5 = waning).
fn moon_phase_of(fc: &Forecast) -> f64 {
    match std::env::var("WEATHER_TEST_MOON_PHASE")
        .ok()
        .and_then(|s| s.parse::<f64>().ok())
    {
        Some(p) => p.clamp(0.0, 1.0),
        // Open-Meteo's daily moon_phase is the phase at *local noon*, and
        // the moon gets through a thirtieth of its cycle in a day: asking
        // what the moon looks like at ten at night and being shown noon's
        // was the last few degrees of error in the terminator.
        None => {
            let daily = fc.daily.moon_phase.first().copied().unwrap_or(0.0);
            let mins = api::iso_minutes(&fc.current.time).unwrap_or(12 * 60 * 60);
            let local_h =
                (mins.div_euclid(60)).rem_euclid(24) as f64 + mins.rem_euclid(60) as f64 / 60.0;
            phase_at(daily, local_h)
        }
    }
}

/// Runs the daily figure (noon's phase) forward to the hour you ask for.
/// The true rate wanders a few percent over a month; over twelve hours the
/// error is two thousandths of a phase, well under a pixel of terminator.
fn phase_at(daily_noon: f64, local_h: f64) -> f64 {
    (daily_noon + (local_h - 12.0) / (24.0 * 29.530_588)).rem_euclid(1.0)
}

/// How the moon hangs in a city's sky at the forecast's hour: two clockwise
/// cairo rotations plus the moon's altitude. `tilt` orients the maria
/// (selenographic north — ecliptic north to 1.5°, so it swings with the
/// *ecliptic*, not the celestial equator), `sun` orients the terminator (the
/// lit limb faces the sun), `alt` says whether the moon is above the
/// horizon at all. Deriving all three from true ecliptic geometry is what
/// makes the depiction right per city: the usual parallactic shortcut
/// `atan2(sin H, tan lat)` references the celestial pole, hangs a
/// November-evening gibbous some thirty degrees off in every city at the
/// same hour, and shows a moon that is under.
fn moon_geometry(fc: &Forecast, lat: f64, lon: f64) -> (f64, f64, f64) {
    let d = j2000_days(&fc.current.time, fc.utc_offset_seconds);
    moon_geometry_at(d, lat, lon, moon_phase_of(fc))
}

/// The forecast's local wall clock as J2000 days. `timezone=auto` hands the
/// times back in the city's own clock, and its UTC offset is the only thing
/// that turns that into the instant the sky is actually at — drop it and
/// Sydney's moon hangs as if it were eleven hours elsewhere.
fn j2000_days(local_time: &str, utc_offset_seconds: i64) -> f64 {
    let mins = api::iso_minutes(local_time).unwrap_or(12 * 60 * 60) as f64;
    mins / 1440.0 - utc_offset_seconds as f64 / 86400.0 - 10957.5
}

/// The pure astronomy behind `moon_geometry`: J2000 days, observer latitude
/// and longitude in degrees, and the lunar phase (Open-Meteo's 0..1). No
/// forecast, no GTK — testable.
fn moon_geometry_at(d: f64, lat: f64, lon: f64, phase: f64) -> (f64, f64, f64) {
    const D2R: f64 = std::f64::consts::FRAC_PI_2 / 90.0;
    const EPS: f64 = 23.4393 * D2R; // obliquity of the ecliptic
    // Sun: geometric mean longitude plus the equation of centre (Meeus,
    // truncated — a few hundredths of a degree, a tenth of a pixel here).
    let t = d / 36525.0;
    let g = (357.52911 + 35999.05029 * t).rem_euclid(360.0) * D2R;
    let lam_s = (280.46646
        + 36000.76983 * t
        + 1.9146 * g.sin()
        + 0.020 * (2.0 * g).sin())
        .rem_euclid(360.0)
        * D2R;
    // The moon rides the ecliptic at its true elongation from the sun
    // (its 5° of latitude moves the hang angles by well under a pixel).
    let lam_m = lam_s + phase * std::f64::consts::TAU;
    let gmst = (280.46061837 + 360.98564736629 * d).rem_euclid(360.0) * D2R;
    let lst = gmst + lon * D2R;
    let phi = lat * D2R;

    // Local horizon (east, north, up) unit vector for a point of the
    // ecliptic: rotate the ecliptic-frame vector into the equatorial frame
    // about the equinox axis, then into the horizon frame by the hour angle.
    let enu = |lam: f64, beta: f64| -> (f64, f64, f64) {
        let x = beta.cos() * lam.cos();
        let y = beta.cos() * lam.sin() * EPS.cos() - beta.sin() * EPS.sin();
        let z = beta.cos() * lam.sin() * EPS.sin() + beta.sin() * EPS.cos();
        let ra = y.atan2(x);
        let dec = z.clamp(-1.0, 1.0).asin();
        let h = lst - ra;
        (
            -dec.cos() * h.sin(),
            dec.sin() * phi.cos() - dec.cos() * h.cos() * phi.sin(),
            dec.sin() * phi.sin() + dec.cos() * h.cos() * phi.cos(),
        )
    };
    let (mx, my, mz) = enu(lam_m, 0.0); // towards the moon: the screen normal
    let sun = enu(lam_s, 0.0);
    // Ecliptic north: latitude +90°, whatever longitude you like.
    let north = enu(0.0, std::f64::consts::FRAC_PI_2);

    // The screen as the observer sees it when facing the moon: up is the
    // zenith projected onto the plane across the line of sight, right is
    // 90° clockwise from up.
    let az = mx.atan2(my);
    let (rx, ry) = (az.cos(), -az.sin());
    let (ux, uy, uz) = if (1.0 - mz * mz) < 1e-12 {
        (0.0, -1.0, 0.0) // moon at the zenith: no up remains; take south
    } else {
        let k = 1.0 / (1.0 - mz * mz).sqrt();
        (-mx * mz * k, -my * mz * k, (1.0 - mz * mz) * k)
    };
    let angle = |v: (f64, f64, f64)| -> f64 {
        (v.0 * rx + v.1 * ry).atan2(v.0 * ux + v.1 * uy + v.2 * uz)
    };
    // cairo's rotate() sends +x to (cos a, sin a); we want +x on the sun's
    // screen direction (sin θ, −cos θ): a = θ − 90°.
    (
        angle(north),
        angle(sun) - std::f64::consts::FRAC_PI_2,
        mz.clamp(-1.0, 1.0).asin(),
    )
}

fn moon_info(fc: &Forecast) -> MoonInfo {
    let now_m = api::iso_minutes(&fc.current.time).unwrap_or(0);
    let next_after = |list: &[Option<String>]| -> Option<(String, i64)> {
        list.iter().filter_map(|t| {
            let s = t.as_ref()?;
            let m = api::iso_minutes(s)?;
            if m > now_m {
                Some((s.clone(), m))
            } else {
                None
            }
        })
        .next()
    };
    let next_rise = next_after(&fc.daily.moonrise);
    let next_set = next_after(&fc.daily.moonset);
    let (title, event, visible) = match (&next_rise, &next_set) {
        (Some(r), Some(s)) => {
            if r.1 <= s.1 {
                ("Moonrise", Some(r), false)
            } else {
                ("Moonset", Some(s), true)
            }
        }
        (Some(r), None) => ("Moonrise", Some(r), false),
        (None, Some(s)) => ("Moonset", Some(s), true),
        (None, None) => ("Moon", None, false),
    };
    let big = event.as_ref().map(|(t, _)| api::fmt_clock(t)).unwrap_or_default();
    let sub = event
        .as_ref()
        .map(|(_, m)| {
            let d = (*m - now_m).max(0);
            format!("in {}h {:02}m", d / 60, d % 60)
        })
        .unwrap_or_default();
    // WEATHER_TEST_MOON_PHASE=<0..1> overrides the phase for previews
    // (0/1 = new, 0.25 = first quarter, 0.5 = full, >0.5 = waning).
    let phase = moon_phase_of(fc);
    let illum = (0.5 * (1.0 - (std::f64::consts::TAU * phase).cos()) * 100.0).round() as i64;
    // The next full moon, counted from the phase rather than searched for in
    // the daily table: the table is sixteen days long and a waning gibbous's
    // full moon is three weeks out, so asking it for the entry nearest 0.5
    // found whichever end of the table the phase had just left and named
    // *today* as the full moon. Counted in days because the phase advances
    // uniformly while the moon's real rate varies by seven per cent — the
    // count is sound, the boundary date is a coin toss.
    let full_in = days_to_full(phase);
    MoonInfo {
        title,
        event: event.cloned(),
        visible,
        big,
        sub,
        phase,
        illum,
        name: phase_name(phase),
        full_in,
        next_rise,
        next_set,
    }
}

impl MoonInfo {
    /// "Full moon in 24 days", or tonight's moon said plainly.
    fn full_label(&self) -> String {
        match self.full_in {
            0 => "Full moon tonight".to_string(),
            1 => "Full moon tomorrow".to_string(),
            n => format!("Full moon in {n} days"),
        }
    }
}

/// Days until the moon is full.
fn days_to_full(phase: f64) -> i64 {
    ((0.5 - phase).rem_euclid(1.0) * 29.530_588).floor() as i64
}

/// The phase's name, with the conventional one-day windows around the eight
/// principal phases. The card needs it: a disc that reads as a gibbous next
/// to a bare percentage leaves the number to be looked up by the eye.
fn phase_name(phase: f64) -> &'static str {
    const EDGE: f64 = 1.0 / 29.530_588; // a day either side of principal
    match phase {
        p if p < EDGE || p > 1.0 - EDGE => "New moon",
        p if p < 0.25 - EDGE => "Waxing crescent",
        p if p < 0.25 + EDGE => "First quarter",
        p if p < 0.5 - EDGE => "Waxing gibbous",
        p if p < 0.5 + EDGE => "Full moon",
        p if p < 0.75 - EDGE => "Waning gibbous",
        p if p < 0.75 + EDGE => "Last quarter",
        _ => "Waning crescent",
    }
}

/// European AQI band labels (same scale as the card's colour bar).
fn aqi_band(v: f64) -> &'static str {
    if v <= 20.0 {
        "Good"
    } else if v <= 40.0 {
        "Fair"
    } else if v <= 60.0 {
        "Moderate"
    } else if v <= 80.0 {
        "Poor"
    } else if v <= 100.0 {
        "Very poor"
    } else {
        "Extremely poor"
    }
}

fn dew_comfort(dew_c: f64) -> &'static str {
    if dew_c < 4.0 {
        "Very dry air"
    } else if dew_c < 10.0 {
        "A little dry"
    } else if dew_c < 13.0 {
        "Comfortable"
    } else if dew_c < 16.0 {
        "Moderately humid"
    } else if dew_c < 18.0 {
        "Getting humid"
    } else if dew_c < 21.0 {
        "Very humid"
    } else {
        "Muggy, oppressive"
    }
}

/// Append a card to the detail grid and make it tap-to-detail.
fn add_card<W: IsA<gtk::Widget>>(
    flow: &gtk::FlowBox,
    w: &W,
    kind: CardKind,
    open: &Rc<dyn Fn(CardKind) + 'static>,
) {
    let child = gtk::FlowBoxChild::builder().child(w).build();
    child.add_css_class("clickable-card");
    child.set_cursor_from_name(Some("pointer"));
    flow.append(&child);
    let open = Rc::clone(open);
    let g = gtk::GestureClick::new();
    g.set_button(1);
    g.connect_released(move |_g, _seq, _x, _y| open(kind));
    child.add_controller(g);
}

/// Present the detail dialog for one card.
fn show_detail(
    parent: &adw::ApplicationWindow,
    kind: CardKind,
    fc: &Forecast,
    is_f: bool,
    start: usize,
    lat: f64,
    lon: f64,
    place: String,
) {
    let dialog = adw::Dialog::builder()
        .title(kind.title())
        .content_width(560)
        .content_height(600)
        .build();
    OPEN_DETAIL.with(|d| *d.borrow_mut() = Some(dialog.clone()));
    // Once dismissed (✕, Escape or a forced close on quit) drop the registry
    // reference so a stale dialog never pins its widget tree.
    dialog.connect_closed(|_d| {
        OPEN_DETAIL.with(|d| d.borrow_mut().take());
    });
    let toolbar = adw::ToolbarView::new();
    let header = adw::HeaderBar::new();
    header.set_show_end_title_buttons(false);
    header.set_show_start_title_buttons(false);
    let close = gtk::Button::builder()
        .icon_name("window-close-symbolic")
        .tooltip_text("Close")
        .build();
    close.add_css_class("flat");
    accessible(&close, "Close");
    {
        let d = dialog.clone();
        close.connect_clicked(move |_| d.force_close());
    }
    header.pack_end(&close);
    toolbar.add_top_bar(&header);
    toolbar.add_css_class("detail-view");
    let clamp = adw::Clamp::builder()
        .maximum_size(520)
        .margin_start(14)
        .margin_end(14)
        .margin_top(10)
        .margin_bottom(18)
        .child(&detail_body(kind, fc, is_f, start, lat, lon, &place))
        .build();
    let scroller = gtk::ScrolledWindow::builder()
        .vexpand(true)
        .hscrollbar_policy(gtk::PolicyType::Never)
        .propagate_natural_height(true)
        .build();
    scroller.set_child(Some(&clamp));
    toolbar.set_content(Some(&scroller));
    dialog.set_child(Some(&toolbar));
    dialog.present(Some(parent));
}

/// The dialog contents: a 24 h chart plus contextual stat rows per card.
fn detail_body(
    kind: CardKind,
    fc: &Forecast,
    is_f: bool,
    start: usize,
    lat: f64,
    lon: f64,
    place: &str,
) -> gtk::Box {
    let body = gtk::Box::builder()
        .orientation(gtk::Orientation::Vertical)
        .spacing(8)
        .build();
    let spd_u = if is_f { "mph" } else { "km/h" };
    let vis_scale = if is_f { 1609.34 } else { 1000.0 };
    let vis_u = if is_f { "mi" } else { "km" };
    let fin_min = |v: &[f64]| {
        v.iter().cloned().filter(|x| x.is_finite()).fold(f64::INFINITY, f64::min)
    };
    let fin_max = |v: &[f64]| {
        v.iter().cloned().filter(|x| x.is_finite()).fold(f64::NEG_INFINITY, f64::max)
    };
    match kind {
        CardKind::FeelsLike => {
            body.append(&legend_box(&[
                ("Feels like", (0.98, 0.86, 0.40)),
                ("Actual", (0.72, 0.78, 0.88)),
            ]));
            body.append(&line_chart(
                &[
                    ("feels", take24(&fc.hourly.apparent_temperature, start), (0.98, 0.86, 0.40)),
                    ("actual", take24(&fc.hourly.temperature_2m, start), (0.72, 0.78, 0.88)),
                ],
                "°",
            ));
            body.append(&info_row(
                "Now feels like",
                &format!("{}°", fc.current.apparent_temperature.round()),
            ));
            body.append(&info_row("Actual", &format!("{}°", fc.current.temperature_2m.round())));
            body.append(&info_row(
                "Humidity",
                &format!("{}%", fc.current.relative_humidity_2m.round()),
            ));
            body.append(&info_row(
                "Wind",
                &format!("{} {}", fc.current.wind_speed_10m.round(), spd_u),
            ));
        }
        CardKind::Uv => {
            let peak = fc.daily.uv_index_max.first().copied().flatten().unwrap_or(0.0);
            body.append(&legend_box(&[("UV index", (0.98, 0.90, 0.30))]));
            body.append(&line_chart(
                &[("uv", take24_opt(&fc.hourly.uv_index, start), (0.98, 0.90, 0.30))],
                "",
            ));
            body.append(&info_row(
                "Now",
                &format!(
                    "{}",
                    fc.hourly.uv_index.get(start).copied().flatten().unwrap_or(0.0).round()
                ),
            ));
            body.append(&info_row("Peak today", &format!("{}", peak.round())));
            body.append(&info_row("Category", api::uv_label(peak).0));
        }
        CardKind::AirQuality => {
            if let Some(a) = fc.aqi.as_ref() {
                let now16 = fc.current.time.get(0..16).unwrap_or(fc.current.time.as_str());
                let base = a
                    .hourly
                    .time
                    .iter()
                    .position(|t| t.as_str() >= now16)
                    .unwrap_or(0);
                let series: Vec<f64> = a
                    .hourly
                    .european_aqi
                    .iter()
                    .skip(base)
                    .take(24)
                    .map(|v| v.unwrap_or(f64::NAN))
                    .collect();
                let has_series = series.iter().any(|v| v.is_finite());
                if has_series {
                    body.append(&legend_box(&[("European AQI", (0.55, 0.90, 0.50))]));
                    body.append(&line_chart(&[("aqi", series, (0.55, 0.90, 0.50))], ""));
                }
                let cur = &a.current;
                if let Some(v) = cur.european_aqi {
                    body.append(&info_row("Now", &format!("{} · {}", v.round(), aqi_band(v))));
                }
                if let Some(v) = cur.pm2_5 {
                    body.append(&info_row("PM2.5", &format!("{:.1} µg/m³", v)));
                }
                if let Some(v) = cur.pm10 {
                    body.append(&info_row("PM10", &format!("{:.1} µg/m³", v)));
                }
                if let Some(v) = cur.ozone {
                    body.append(&info_row("Ozone", &format!("{:.1} µg/m³", v)));
                }
                if let Some(v) = cur.nitrogen_dioxide {
                    body.append(&info_row("NO₂", &format!("{:.1} µg/m³", v)));
                }
                if !has_series && cur.european_aqi.is_none() {
                    body.append(
                        &gtk::Label::builder()
                            .label("Air quality data unavailable.")
                            .css_classes(["card-secondary"])
                            .xalign(0.0)
                            .build(),
                    );
                }
            } else {
                body.append(
                    &gtk::Label::builder()
                        .label("Air quality data unavailable.")
                        .css_classes(["card-secondary"])
                        .xalign(0.0)
                        .build(),
                );
            }
        }
        CardKind::Wind => {
            let gusts = take24_opt(&fc.hourly.wind_gusts_10m, start);
            body.append(&legend_box(&[
                ("Wind speed", (0.55, 0.85, 1.0)),
                ("Gusts", (0.98, 0.62, 0.30)),
            ]));
            body.append(&line_chart(
                &[
                    ("wind", take24(&fc.hourly.wind_speed_10m, start), (0.55, 0.85, 1.0)),
                    ("gusts", gusts.clone(), (0.98, 0.62, 0.30)),
                ],
                "",
            ));
            body.append(&info_row(
                "Now",
                &format!("{} {}", fc.current.wind_speed_10m.round(), spd_u),
            ));
            if let Some(g) = fc.current.wind_gusts_10m {
                body.append(&info_row("Gusting to", &format!("{} {}", g.round(), spd_u)));
            }
            body.append(&info_row(
                "Direction",
                &format!(
                    "{} ({}°)",
                    api::compass(fc.current.wind_direction_10m),
                    fc.current.wind_direction_10m.round()
                ),
            ));
            let hg = fin_max(&gusts);
            if hg.is_finite() {
                body.append(&info_row(
                    "Peak gusts, next 24 h",
                    &format!("{} {}", hg.round(), spd_u),
                ));
            }
        }
        CardKind::Humidity => {
            let rh = take24_opt(&fc.hourly.relative_humidity_2m, start);
            body.append(&legend_box(&[("Relative humidity", (0.55, 0.85, 1.0))]));
            body.append(&line_chart(
                &[("rh", rh.clone(), (0.55, 0.85, 1.0))],
                "%",
            ));
            body.append(&info_row(
                "Now",
                &format!("{}%", fc.current.relative_humidity_2m.round()),
            ));
            body.append(&info_row(
                "Dew point",
                &format!("{}°", fc.current.dew_point_2m.round()),
            ));
            let (lo, hi) = (fin_min(&rh), fin_max(&rh));
            if lo.is_finite() && hi.is_finite() {
                body.append(&info_row(
                    "Next 24 h",
                    &format!("{}–{}%", lo.round(), hi.round()),
                ));
            }
        }
        CardKind::Pressure => {
            let p = take24_opt(&fc.hourly.pressure_msl, start);
            body.append(&legend_box(&[("Pressure", (0.62, 0.80, 0.95))]));
            body.append(&line_chart(&[("pressure", p.clone(), (0.62, 0.80, 0.95))], " hPa"));
            body.append(&info_row(
                "Now",
                &format!("{} hPa", fc.current.pressure_msl.round()),
            ));
            let now_p = fc.hourly.pressure_msl.get(start).and_then(|v| *v);
            let then_p = fc.hourly.pressure_msl.get(start.saturating_sub(6)).and_then(|v| *v);
            if let (Some(n), Some(t)) = (now_p, then_p) {
                let d = n - t;
                let (arrow, word) = if d > 1.0 {
                    ("↑", "Rising")
                } else if d < -1.0 {
                    ("↓", "Falling")
                } else {
                    ("→", "Steady")
                };
                body.append(&info_row(
                    "Past 6 h",
                    &format!("{} {:+.0} hPa · {}", arrow, d, word),
                ));
            }
            let (lo, hi) = (fin_min(&p), fin_max(&p));
            if lo.is_finite() && hi.is_finite() {
                body.append(&info_row(
                    "Next 24 h",
                    &format!("{}–{} hPa", lo.round(), hi.round()),
                ));
            }
        }
        CardKind::Visibility => {
            let v: Vec<f64> = take24_opt(&fc.hourly.visibility, start)
                .iter()
                .map(|x| if x.is_finite() { x / vis_scale } else { *x })
                .collect();
            body.append(&legend_box(&[("Visibility", (0.75, 0.85, 0.95))]));
            body.append(&line_chart(&[("visibility", v.clone(), (0.75, 0.85, 0.95))], ""));
            let cur = fc.hourly.visibility.get(start).and_then(|v| *v).unwrap_or(16_000.0)
                / vis_scale;
            body.append(&info_row("Now", &format!("{:.1} {}", cur, vis_u)));
            let (lo, hi) = (fin_min(&v), fin_max(&v));
            if lo.is_finite() {
                body.append(&info_row("Lowest 24 h", &format!("{:.1} {}", lo, vis_u)));
            }
            if hi.is_finite() {
                body.append(&info_row("Highest 24 h", &format!("{:.1} {}", hi, vis_u)));
            }
        }
        CardKind::DewPoint => {
            body.append(&legend_box(&[
                ("Dew point", (0.55, 0.80, 0.95)),
                ("Air temperature", (1.0, 0.84, 0.40)),
            ]));
            body.append(&line_chart(
                &[
                    ("dew", take24(&fc.hourly.dew_point_2m, start), (0.55, 0.80, 0.95)),
                    ("air", take24(&fc.hourly.temperature_2m, start), (1.0, 0.84, 0.40)),
                ],
                "°",
            ));
            let dew = fc.current.dew_point_2m;
            let dew_c = if is_f { (dew - 32.0) * 5.0 / 9.0 } else { dew };
            body.append(&info_row("Now", &format!("{}°", dew.round())));
            body.append(&info_row("Comfort", dew_comfort(dew_c)));
            body.append(&info_row(
                "Air temperature",
                &format!("{}°", fc.current.temperature_2m.round()),
            ));
        }
        CardKind::Sun => {
            let hm = |s: &str| -> Option<u32> {
                let t = s.get(11..16)?;
                let h: u32 = t.get(0..2)?.parse().ok()?;
                let m: u32 = t.get(3..5)?.parse().ok()?;
                Some(h * 60 + m)
            };
            let sr = fc.daily.sunrise.first().and_then(|s| hm(s));
            let ss = fc.daily.sunset.first().and_then(|s| hm(s));
            let nw = hm(&fc.current.time);
            let t_frac = match (sr, ss, nw) {
                (Some(sr0), Some(_), Some(n)) if n < sr0 => -0.14,
                (Some(_), Some(_), Some(n)) if Some(n) >= ss => 1.14,
                (Some(sr0), Some(ss0), Some(n)) => {
                    ((n - sr0) as f64 / (ss0 - sr0).max(1) as f64).clamp(0.0, 1.0)
                }
                _ => 0.5,
            };
            body.append(&sun_arc_widget(t_frac, 130));
            let fmt = |s: &Option<String>| s.as_deref().map(api::fmt_clock).unwrap_or_default();
            body.append(&info_row(
                "Sunrise",
                &fmt(&fc.daily.sunrise.first().cloned()),
            ));
            body.append(&info_row("Sunset", &fmt(&fc.daily.sunset.first().cloned())));
            let dur = |s: f64| {
                format!(
                    "{} h {:02} m",
                    (s / 3600.0).floor() as i64,
                    (s / 60.0).round() as i64 % 60
                )
            };
            let daylight = *fc.daily.daylight_duration.first().unwrap_or(&0.0);
            let sunshine = *fc.daily.sunshine_duration.first().unwrap_or(&0.0);
            if daylight > 0.0 {
                body.append(&info_row("Day length", &dur(daylight)));
            }
            if sunshine > 0.0 {
                body.append(&info_row("Sunshine today", &format!("{:.1} h", sunshine / 3600.0)));
            }
        }
        CardKind::Moon => {
            let mi = moon_info(fc);
            let moon_style =
                std::env::var("WEATHER_MOON_STYLE").unwrap_or_else(|_| "raster".into());
            let tex = if moon_style == "raster" { moon_texture() } else { None };
            let (mtilt, msun, _) = moon_geometry(fc, lat, lon);
            let disc = moon_disc_widget(mi.phase, 170, tex.is_some(), tex, mtilt, msun);
            disc.set_halign(gtk::Align::Center);
            body.append(&disc);
            body.append(&info_row("Phase", mi.name));
            body.append(&info_row("Illumination", &format!("{}%", mi.illum)));
            body.append(&info_row(
                "Position",
                if mi.visible { "Above horizon" } else { "Below horizon" },
            ));
            if let Some((t, _)) = mi.next_rise.as_ref() {
                body.append(&info_row("Next moonrise", &api::fmt_clock(t)));
            }
            if let Some((t, _)) = mi.next_set.as_ref() {
                body.append(&info_row("Next moonset", &api::fmt_clock(t)));
            }
            body.append(&info_row("Next full moon", &mi.full_label()));
        }
        CardKind::Rain => {
            // Radar first: Apple leads the rain detail with the map, and so do we.
            // The widget kicks off its own fine-tier fetch on construction and
            // fetches the coarse tier lazily when the user zooms out.
            let map = crate::map::RainMap::new(&place, lat, lon);
            let time_lbl = gtk::Label::builder()
                .css_classes(["caption", "dim-label"])
                .label("Now")
                .valign(gtk::Align::Center)
                .build();
            let map_t = map.clone();
            let time_c = time_lbl.clone();
            map.set_frame_cb(move |i| time_c.set_text(&map_t.time_label(i)));

            let controls = gtk::Box::new(gtk::Orientation::Horizontal, 8);
            controls.set_margin_top(2);
            let play = gtk::Button::builder().build();
            play.add_css_class("flat");
            let pb = gtk::Box::builder()
                .orientation(gtk::Orientation::Horizontal)
                .spacing(6)
                .build();
            let picon = gtk::Image::from_icon_name("media-playback-start-symbolic");
            let plbl = gtk::Label::builder().label("Play radar").build();
            pb.append(&picon);
            pb.append(&plbl);
            play.set_child(Some(&pb));
            let map_b = map.clone();
            play.connect_clicked(move |_| {
                let m = map_b.clone();
                m.set_playing(!m.is_playing());
            });
            let icon_g = picon.clone();
            let lbl_g = plbl.clone();
            map.set_toggle_cb(move |on| {
                icon_g.set_icon_name(Some(if on {
                    "media-playback-pause-symbolic"
                } else {
                    "media-playback-start-symbolic"
                }));
                lbl_g.set_text(if on { "Pause" } else { "Play radar" });
            });
            controls.append(&play);
            let spacer = gtk::Box::new(gtk::Orientation::Horizontal, 0);
            spacer.set_hexpand(true);
            controls.append(&spacer);
            controls.append(&time_lbl);

            body.append(&map.area);
            body.append(&controls);
            let hint = gtk::Label::builder()
                .css_classes(["caption", "dim-label"])
                .label("Scroll or pinch to zoom · drag to pan · double-click to zoom in")
                .halign(gtk::Align::Start)
                .build();
            body.append(&hint);
            body.append(&legend_box(&[
                ("Light", (0.46, 0.70, 0.96)),
                ("Moderate", (0.25, 0.55, 0.93)),
                ("Heavy", (0.16, 0.40, 0.86)),
                ("Intense", (0.62, 0.28, 0.78)),
                ("Snow", (0.99, 0.78, 0.40)),
            ]));
            let pop = take24_opt(&fc.hourly.precipitation_probability, start);
            body.append(&line_chart(&[("pop", pop.clone(), (0.35, 0.62, 0.98))], "%"));
            let pmax = fin_max(&pop);
            if pmax.is_finite() {
                body.append(&info_row("Peak today", &format!("{}%", pmax.round())));
            }
            let mm = fc.daily.precipitation_sum.first().copied().flatten().unwrap_or(0.0);
            body.append(&info_row("Total today", &format!("{:.1} mm", mm)));
            let hrs = *fc.daily.precipitation_hours.first().unwrap_or(&0.0);
            body.append(&info_row("Duration", &format!("{} h", hrs.round())));
            body.append(&info_row("Radar", "Open-Meteo · 15-min nowcast"));
        }
    }
    body
}

fn card(icon: &str, title: &str, value: &str, secondary: &str) -> gtk::Box {
    let value_box = gtk::Box::builder()
        .orientation(gtk::Orientation::Vertical)
        .spacing(2)
        .build();
    value_box.append(
        &gtk::Label::builder()
            .label(value)
            .css_classes(["card-value"])
            .xalign(0.0)
            .build(),
    );
    if !secondary.is_empty() {
        value_box.append(
            &gtk::Label::builder()
                .label(secondary)
                .css_classes(["card-secondary"])
                .xalign(0.0)
                .wrap(true)
                .build(),
        );
    }
    card_widget(icon, title, &value_box)
}

fn card_widget(icon: &str, title: &str, content: &impl IsA<gtk::Widget>) -> gtk::Box {
    let box_ = glass_box(&["weather-card"], 6);
    // The title with a small glyph beside it. The glyph files are white,
    // dimmed to the same alpha the stylesheet gives the title text, so a
    // card never ends up with a title of one weight of white and an icon
    // of another.
    let head = gtk::Box::builder()
        .orientation(gtk::Orientation::Horizontal)
        .spacing(7)
        .build();
    let glyph = gtk::Image::from_resource(icon);
    glyph.set_pixel_size(14);
    glyph.set_opacity(0.82);
    head.append(&glyph);
    head.append(
        &gtk::Label::builder()
            .label(title)
            .css_classes(["card-title"])
            .xalign(0.0)
            .build(),
    );
    box_.append(&head);
    box_.append(content);
    box_
}

fn rounded_rect(cr: &gtk::cairo::Context, x: f64, y: f64, w: f64, h: f64, r: f64) {
    let r = r.min(w / 2.0).min(h / 2.0);
    cr.new_sub_path();
    cr.arc(x + w - r, y + r, r, -std::f64::consts::FRAC_PI_2, 0.0);
    cr.arc(x + w - r, y + h - r, r, 0.0, std::f64::consts::FRAC_PI_2);
    cr.arc(x + r, y + h - r, r, std::f64::consts::FRAC_PI_2, std::f64::consts::PI);
    cr.arc(
        x + r,
        y + r,
        r,
        std::f64::consts::PI,
        3.0 * std::f64::consts::FRAC_PI_2,
    );
    cr.close_path();
}

#[cfg(test)]
mod tests {
    use super::{
        alert_banner, alert_meta, alert_text, days_to_full, forecast_alert, j2000_days,
        moon_geometry_at, now_falling, notify_plan, paint_moon_disc, phase_at, phase_name,
        shade_night_side, slide_at,
        slide_strip, slide_target, stale_text, strip_arrow, strip_key, sync_arrows, city_step,
        key_sections, Alert, AlertPhase, HourlyMode, KEYS, Now, Slide,
        build_shortcuts, find_widgets_in,
    };
    use adw::prelude::*;
    use std::f64::consts::{FRAC_PI_2, PI, TAU};

    /// Building any widget needs GTK awake, which needs a display to open.
    /// A machine with none — a build server, say — has nothing to check
    /// here, so the widget test bows out rather than fail.
    fn gtk_up() -> bool {
        static READY: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
        *READY.get_or_init(|| gtk::init().is_ok())
    }

    /// The banner as it is built: the sentence, the minute the forecast was
    /// read, and a cross that puts the whole thing away. Widgets are built
    /// here, never drawn.
    #[test]
    fn the_banner_says_the_promise_and_its_minute() {
        if !gtk_up() {
            return;
        }
        use gio::prelude::ListModelExt;
        use glib::prelude::Cast;
        use gtk::prelude::{ButtonExt, WidgetExt};
        let a = Alert {
            kind: "Rain",
            phase: AlertPhase::Starting,
            target: Some("2026-11-29T22:00".into()),
            text: "Rain starting in 45 min".into(),
            icon: "/com/github/marcvernet/Weather/icons/weather-rain.svg".into(),
        };
        let bar = alert_banner(&a, "2026-11-29T21:15", 3600, &["snow above 400 m".into()]);
        let parts = bar.observe_children();
        assert_eq!(parts.n_items(), 3, "icon, words, cross");

        let words_box = parts.item(1).unwrap().downcast::<gtk::Box>().unwrap();
        let words = words_box.observe_children();
        let title = words.item(0).unwrap().downcast::<gtk::Label>().unwrap();
        let meta = words.item(1).unwrap().downcast::<gtk::Label>().unwrap();
        assert_eq!(title.text().as_str(), "Rain starting in 45 min");
        let meta = meta.text();
        assert!(meta.contains("Forecast at 9:15 PM"), "{meta}");
        assert!(meta.ends_with("  ·  snow above 400 m"), "{meta}");

        parts
            .item(2)
            .unwrap()
            .downcast::<gtk::Button>()
            .unwrap()
            .emit_clicked();
        assert!(!bar.is_visible(), "the cross puts the banner away");
    }

    /// Which way the banner is allowed to look. The rows disagree about the
    /// minute we are standing in often enough that the word for the sky, on
    /// its own, settles nothing.
    #[test]
    fn the_banner_asks_whether_it_is_already_falling() {
        // Dry by every row: free to promise a start.
        assert!(matches!(now_falling(0.0, 0, 0.0), Now::Dry));
        assert!(matches!(now_falling(0.04, 3, 0.0), Now::Dry));
        // Water, by the gauge or by the interval under our feet: an end.
        assert!(matches!(now_falling(0.6, 61, 0.0), Now::Stopping));
        assert!(matches!(now_falling(0.0, 0, 0.2), Now::Stopping));
        // The model's word for rain over a dry minute: the afternoon that
        // used to be promised a start it had already had. No promise now.
        assert!(matches!(now_falling(0.0, 63, 0.0), Now::Undecided));
        assert!(matches!(now_falling(0.0, 95, 0.0), Now::Undecided));
        assert!(matches!(now_falling(0.0, 86, 0.0), Now::Undecided));
        // Cloud, fog and mist are not water falling.
        assert!(matches!(now_falling(0.0, 3, 0.0), Now::Dry));
        assert!(matches!(now_falling(0.0, 45, 0.0), Now::Dry));
        assert!(matches!(now_falling(0.0, 48, 0.0), Now::Dry));
    }

    /// Where an arrow sends the strip and how it gets there: most of a
    /// screenful per click, never past the first or last hour, and along a
    /// curve that leaves briskly and arrives gently.
    #[test]
    fn the_strip_slides_a_page_at_a_time() {
        let close = |got: f64, want: f64| (got - want).abs() < 0.01;
        // Most of a screenful, both ways.
        assert!(close(slide_target(0.0, 400.0, 1200.0, 1.0), 320.0));
        assert!(close(slide_target(800.0, 400.0, 1200.0, -1.0), 480.0));
        // And it stops at the ends rather than running past them.
        assert!(close(slide_target(700.0, 400.0, 1200.0, 1.0), 800.0));
        assert!(close(slide_target(50.0, 400.0, 1200.0, -1.0), 0.0));
        assert!(close(slide_target(0.0, 1200.0, 1200.0, 1.0), 0.0));
        // The slide itself: it starts where it is, ends where it was sent,
        // and does most of its travelling in the first half of its time.
        assert_eq!(slide_at(10.0, 60.0, -0.4), 10.0);
        assert_eq!(slide_at(10.0, 60.0, 0.0), 10.0);
        assert_eq!(slide_at(10.0, 60.0, 1.0), 60.0);
        assert_eq!(slide_at(10.0, 60.0, 2.0), 60.0);
        let mid = slide_at(0.0, 100.0, 0.5);
        assert!(mid > 75.0 && mid < 100.0, "front-loaded, got {mid}");
        let (mut prev, mut onward) = (0.0, true);
        for i in 1..=10 {
            let v = slide_at(0.0, 100.0, i as f64 / 10.0);
            onward &= v > prev;
            prev = v;
        }
        assert!(onward, "a slide never goes backwards");
    }

    /// The slide really moves: the strip is found at positions between here
    /// and there on its way, not simply at the destination. A jump is the
    /// failure this whole feature exists to avoid, and it is the one a
    /// broken timer would look exactly like.
    #[test]
    fn the_strip_really_moves_on_the_way() {
        if !gtk_up() {
            return;
        }
        use gtk::prelude::AdjustmentExt;
        let settings = gtk::Settings::default().expect("no GTK settings");
        settings.set_gtk_enable_animations(true); // a desktop told otherwise is not the point here
        let scroll = gtk::ScrolledWindow::builder()
            .hscrollbar_policy(gtk::PolicyType::Always)
            .build();
        let a = scroll.hadjustment();
        a.set_lower(0.0);
        a.set_upper(1200.0);
        a.set_page_size(400.0);
        a.set_value(0.0);
        let seen: std::rc::Rc<std::cell::RefCell<Vec<f64>>> =
            std::rc::Rc::new(std::cell::RefCell::new(Vec::new()));
        let watch = std::rc::Rc::clone(&seen);
        a.connect_value_changed(move |adj| watch.borrow_mut().push(adj.value()));

        let slide: Slide = std::rc::Rc::new(std::cell::RefCell::new(None));
        slide_strip(&scroll, std::rc::Rc::clone(&slide), 1.0);
        // Pump the default context by hand — non-blocking, so a timer that
        // never came would end the test rather than hang it.
        let ctx = glib::MainContext::default();
        let until = std::time::Instant::now() + std::time::Duration::from_secs(1);
        while std::time::Instant::now() < until && slide.borrow().is_some() {
            ctx.iteration(false);
        }
        let v = seen.borrow();
        assert!(v.len() > 4, "stepped, not jumped: {v:?}");
        assert!(
            v.windows(2).all(|w| w[1] >= w[0]),
            "the strip never went backwards: {v:?}"
        );
        assert!(*v.first().unwrap() < 100.0, "it starts where it was: {v:?}");
        assert!(
            (v.last().unwrap() - 320.0).abs() < 1.0,
            "and ends where it was sent: {v:?}"
        );
        assert!(slide.borrow().is_none(), "and the timer retires itself");
    }

    /// An arrow is shown only where there is somewhere to go in its
    /// direction — dimmed is still in the way.
    #[test]
    fn the_strip_arrows_appear_only_where_there_is_to_scroll() {
        if !gtk_up() {
            return;
        }
        use gtk::prelude::{AdjustmentExt, WidgetExt};
        let scroll = gtk::ScrolledWindow::builder()
            .hscrollbar_policy(gtk::PolicyType::Always)
            .build();
        let a = scroll.hadjustment();
        a.set_lower(0.0);
        a.set_upper(1200.0);
        a.set_page_size(400.0);
        let back = strip_arrow("/com/github/marcvernet/Weather/icons/scroll-left.svg", "back");
        let on = strip_arrow("/com/github/marcvernet/Weather/icons/scroll-right.svg", "on");
        a.set_value(400.0);
        sync_arrows(&scroll, &back, &on);
        assert!(back.is_visible() && on.is_visible());
        a.set_value(0.0);
        sync_arrows(&scroll, &back, &on);
        assert!(!back.is_visible(), "no earlier hours to reach");
        assert!(on.is_visible());
        a.set_value(800.0);
        sync_arrows(&scroll, &back, &on);
        assert!(back.is_visible());
        assert!(!on.is_visible(), "no later hours to reach");
        // And when the hours all fit without scrolling, neither is.
        a.set_value(0.0);
        a.set_upper(400.0);
        sync_arrows(&scroll, &back, &on);
        assert!(!back.is_visible() && !on.is_visible(), "nothing to scroll");
        a.set_upper(1200.0);
        sync_arrows(&scroll, &back, &on);
        assert!(on.is_visible(), "and back again when there is");
    }

    /// The alert counts down, says the thing is happening, then stops saying
    /// it — and a fact about the sky never pretends to be a countdown.
    #[test]
    fn the_alert_counts_down_and_then_retires() {
        let due = |phase| Alert {
            kind: "Rain",
            phase,
            target: None,
            text: "Rain around 4 PM".into(),
            icon: String::new(),
        };
        let said = |phase, mins| alert_text(&due(phase), mins).unwrap();
        assert_eq!(said(AlertPhase::Starting, 45), "Rain starting in 45 min");
        assert_eq!(said(AlertPhase::Starting, 95), "Rain starting in 1 h 35 min");
        assert_eq!(said(AlertPhase::Starting, 2), "Rain starting in 2 min");
        assert_eq!(said(AlertPhase::Starting, 0), "Rain now");
        assert_eq!(said(AlertPhase::Starting, -8), "Rain now");
        assert_eq!(said(AlertPhase::Ending, 20), "Rain ending in 20 min");
        assert_eq!(said(AlertPhase::Ending, -3), "Rain clearing");
        // Nine minutes past the minute and the news is stale: no sentence at
        // all, which is how the banner gets put away.
        assert_eq!(alert_text(&due(AlertPhase::Starting), -9), None);
        assert_eq!(alert_text(&due(AlertPhase::Ending), -60), None);
        // Far off, it keeps its hour; near, it earns a countdown.
        assert_eq!(said(AlertPhase::Around, 180), "Rain around 4 PM");
        assert_eq!(said(AlertPhase::Around, 40), "Rain starting in 40 min");
        // A note is a fact: no countdown, and no expiry on the word itself.
        let note = Alert {
            kind: "Snow",
            phase: AlertPhase::Note,
            target: None,
            text: "snow above 400 m".into(),
            icon: String::new(),
        };
        assert_eq!(alert_text(&note, 999).as_deref(), Some("snow above 400 m"));
        assert_eq!(alert_text(&note, -600).as_deref(), Some("snow above 400 m"));
    }

    /// The small line says when the sky was read, and admits how long ago
    /// that really was once the page has been left open on it.
    #[test]
    fn the_alert_admits_its_own_age() {
        let offset = 3600i64;
        // A minute written the way Open-Meteo writes them: the city's own
        // clock, naive.
        let at = |mins: i64| {
            let secs = crate::api::city_minutes(offset) * 60 + mins * 60;
            chrono::DateTime::from_timestamp(secs, 0)
                .unwrap()
                .naive_utc()
                .format("%Y-%m-%dT%H:%M")
                .to_string()
        };
        let fresh = alert_meta(&at(0), offset, &[]);
        assert_eq!(
            fresh,
            format!("Forecast at {}", crate::api::fmt_clock(&at(0)))
        );
        // The age is counted between two readings of the same clock, so it
        // can land a minute either side of the truth.
        let aged = alert_meta(&at(-23), offset, &[]);
        assert!(
            ["22 min old", "23 min old", "24 min old"]
                .iter()
                .any(|s| aged.contains(s)),
            "{aged}"
        );
        assert!(alert_meta(&at(-95), offset, &[]).contains("1 h old"));
        assert!(
            alert_meta(&at(-3), offset, &["snow above 400 m".into()])
                .ends_with("  ·  snow above 400 m")
        );
    }

    /// Days since the J2000 epoch (2000-01-01 12:00 UTC): civil calendar,
    /// no chrono needed (Hinnant's days-from-civil).
    fn j2000(y: i64, mo: u64, d: u64, h: u64, mi: u64) -> f64 {
        let yy = if mo <= 2 { y - 1 } else { y };
        let era = if yy >= 0 { yy } else { yy - 399 } / 400;
        let yoe = (yy - era * 400) as u64;
        let mp = (mo + 9) % 12;
        let doy = (153 * mp + 2) / 5 + d - 1;
        let days = era * 146_097
            + yoe as i64 * 365
            + (yoe / 4) as i64
            - (yoe / 100) as i64
            + doy as i64
            - 719_468
            - 10_957;
        days as f64 + (h * 3_600 + mi * 60) as f64 / 86_400.0 - 0.5
    }

    /// Wrap to (−π, π].
    fn wrap(a: f64) -> f64 {
        (a + PI).rem_euclid(TAU) - PI
    }

    /// The lit limb faces the sun from every place on Earth: the sun's
    /// screen angle sits 90° from the direction of selenographic north,
    /// waxing clockwise and waning counterclockwise — the sun rides the
    /// ecliptic, and the maria follow it. Observer independence is the
    /// point: northern and southern hemispheres must agree on this.
    #[test]
    fn the_lit_limb_always_faces_the_sun() {
        let d = j2000(2026, 11, 28, 21, 0); // tonight, 21:00 Zulu
        for (lat, lon) in [(51.62, -3.94), (-33.87, 151.21), (35.69, 139.69)] {
            let (tilt, sun, _) = moon_geometry_at(d, lat, lon, 0.25);
            let rel = wrap(sun + FRAC_PI_2 - tilt);
            assert!((rel - FRAC_PI_2).abs() < 0.3, "waxing from {lat}: {rel}");
            let (tilt, sun, _) = moon_geometry_at(d, lat, lon, 0.75);
            let rel = wrap(sun + FRAC_PI_2 - tilt);
            assert!((rel + FRAC_PI_2).abs() < 0.3, "waning from {lat}: {rel}");
        }
    }

    /// Tonight's full moon, 23 December 2026, culminates near local
    /// midnight in both cities. Swansea holds it upright; Sydney hangs the
    /// very same moon upside-down — same sky, opposite worlds. (A tilt
    /// referenced to the celestial pole instead of the ecliptic gets this
    /// wrong for whichever hemisphere it was tuned for.)
    #[test]
    fn the_same_moon_hangs_upright_north_and_inverted_south() {
        let north = moon_geometry_at(j2000(2026, 12, 23, 0, 20), 51.62, -3.94, 0.5);
        let south = moon_geometry_at(j2000(2026, 12, 23, 14, 0), -33.87, 151.21, 0.5);
        // both at culmination: the moon had better be up, or "hangs" means
        // nothing (and the sky must not paint it when it is not)
        assert!(north.2 > 0.9 && south.2 > 0.4, "moon below the horizon");
        assert!(
            wrap(north.0).abs() < 0.35,
            "Swansea's December full moon is upright: {}",
            north.0
        );
        assert!(
            wrap(south.0).abs() > 2.4,
            "Sydney's is upside-down: {}",
            south.0
        );
    }

    /// The same geometry says whether the moon is in the sky at all; the
    /// night-sky field must not paint a moon that is under, which the old
    /// celestial-pole model had no way to know.
    #[test]
    fn the_geometry_knows_when_the_moon_is_under() {
        // Sydney, 13:00 local: a full moon is by definition down by day
        let (_, _, alt) = moon_geometry_at(j2000(2026, 12, 23, 2, 0), -33.87, 151.21, 0.5);
        assert!(alt < 0.0, "the full moon is under at Sydney midday: {alt}");
        // and it is up in the small hours, when the sky may show it
        let (_, _, up) = moon_geometry_at(j2000(2026, 12, 23, 15, 0), -33.87, 151.21, 0.5);
        assert!(up > 0.3, "the same moon is up at midnight: {up}");
    }

    /// The shadow has to hide exactly the fraction of the disc the moon is
    /// not lighting — half a disc at the quarters, a narrow lune at the
    /// gibbous phases. Counted deep enough that the penumbra's strips, which
    /// sit at half, a quarter and a tenth of the veil, cannot inflate the
    /// number: what is counted is the geometric night side. An even-odd
    /// subtraction of lit shapes drew Paris's 74%-lit moon as nearly full,
    /// and nothing here noticed, because nothing here measured the shadow.
    #[test]
    fn the_shadow_hides_the_side_the_moon_does() {
        const TAU: f64 = std::f64::consts::TAU;
        for phase in [0.12f64, 0.25, 0.4, 0.6705, 0.9, 0.99] {
            let mut s =
                gtk::cairo::ImageSurface::create(gtk::cairo::Format::ARgb32, 200, 200).expect("s");
            let r = 90.0;
            {
                let cr = gtk::cairo::Context::new(&s).expect("context");
                cr.set_source_rgba(1.0, 1.0, 1.0, 1.0);
                cr.paint().expect("paint");
                cr.translate(100.0, 100.0);
                shade_night_side(&cr, r, r * (TAU * phase).cos(), (0.0, 0.0, 0.0), 1.0);
            }
            s.flush();
            let data = s.data().expect("pixels");
            let (mut dark, mut total) = (0u32, 0u32);
            for i in 0..200 * 200 {
                let dx = (i % 200) as f64 - 100.0;
                let dy = (i / 200) as f64 - 100.0;
                // the whole disc: a thin lune lives against the rim, so the
                // sample region may not trim it
                if dx * dx + dy * dy <= (r - 0.5) * (r - 0.5) {
                    total += 1;
                    if data[i * 4 + 2] < 64 {
                        dark += 1;
                    }
                }
            }
            let got = dark as f64 / total as f64;
            let want = (1.0 + (TAU * phase).cos()) / 2.0;
            assert!(
                (got - want).abs() < 0.03,
                "phase {phase}: the shadow covered {got:.3} of the disc, \
                 the night side is {want:.3}"
            );
        }
    }

    /// The card has to say what the moon is, not just how bright it is: a
    /// gibbous disc beside a bare percentage leaves the reader to do the
    /// astronomy. And the count to the next full moon cannot come from the
    /// daily table, which runs out sixteen days before a waning gibbous's.
    #[test]
    fn the_card_names_the_phase_it_shows() {
        assert_eq!(phase_name(0.6705), "Waning gibbous");
        assert_eq!(phase_name(0.02), "New moon");
        assert_eq!(phase_name(0.985), "New moon");
        assert_eq!(phase_name(0.10), "Waxing crescent");
        assert_eq!(phase_name(0.25), "First quarter");
        assert_eq!(phase_name(0.40), "Waxing gibbous");
        assert_eq!(phase_name(0.50), "Full moon");
        assert_eq!(phase_name(0.75), "Last quarter");
        assert_eq!(phase_name(0.90), "Waning crescent");
        // The moon photographed for this app on 29 November 2026 was full on
        // the 23rd of December: twenty-four days out, three weeks past the
        // end of any forecast table.
        assert_eq!(days_to_full(0.6705), 24, "next full moon from tonight");
        assert_eq!(days_to_full(0.5), 0, "tonight");
        assert_eq!(days_to_full(0.4661), 1, "tomorrow");
    }

    /// The card's disc, painted through the card's own paint function with a
    /// flat grey moon for a texture: the shadow must lie on the disc, cover
    /// the fraction of it the moon is hiding, point the way the geometry
    /// says, and leave nothing dark beyond the rim. This is the test the last
    /// two rounds needed. The card used to leave the maria's centred-and-
    /// rotated frame open under the shadow pass, so the shadow centred itself
    /// a second time and landed a radius up and to the right of the moon —
    /// most of it outside the disc, where it read as a dark corner poking
    /// past the rim. The harness that "verified" the drawing copied it out by
    /// hand and inherited the bug, which is why card and tests now share
    /// `paint_moon_disc`.
    #[test]
    fn the_card_paints_the_shadow_on_the_moon() {
        // A flat mid-grey "moon": anything darker than this on screen is
        // shadow, and anything this bright is where the sun is.
        let tex = gtk::cairo::ImageSurface::create(gtk::cairo::Format::ARgb32, 64, 64)
            .expect("texture");
        {
            let cr = gtk::cairo::Context::new(&tex).expect("context");
            cr.set_source_rgb(0.75, 0.75, 0.75);
            cr.paint().expect("paint");
        }
        let paint = |phase: f64, tilt: f64, sun: f64| -> Vec<u8> {
            let mut s = gtk::cairo::ImageSurface::create(gtk::cairo::Format::ARgb32, 100, 100)
                .expect("surface");
            {
                let cr = gtk::cairo::Context::new(&s).expect("context");
                cr.set_source_rgb(1.0, 1.0, 1.0);
                cr.paint().expect("background");
                paint_moon_disc(&cr, 100.0, 100.0, phase, tilt, sun, &tex);
            }
            s.flush();
            let pixels = s.data().expect("pixels").to_vec();
            pixels
        };
        let lum = |d: &[u8], x: usize, y: usize| -> u32 {
            let i = (y * 100 + x) * 4;
            (d[i] as u32 + d[i + 1] as u32 + d[i + 2] as u32) / 3
        };
        let (cx, cy, r) = (50.0, 50.0, 47.0);

        // First quarter with the sun on +x: the left half is the night side.
        let d = paint(0.25, 0.0, 0.0);
        assert!(lum(&d, 14, 50) < 120, "the night side is dark");
        assert!(lum(&d, 86, 50) > 170, "the sunlit side stays bright");

        // Tonight over Paris: maria at -58 deg, sun at -238 deg.
        let (phase, tilt, sun) = (0.6705, -58.0f64.to_radians(), -238.0f64.to_radians());
        let d = paint(phase, tilt, sun);
        let (mut dark, mut total, mut sx, mut sy) = (0u32, 0u32, 0.0f64, 0.0f64);
        let mut spill = 0u32;
        for y in 0..100usize {
            for x in 0..100usize {
                let dx = x as f64 - cx;
                let dy = y as f64 - cy;
                let dist = (dx * dx + dy * dy).sqrt();
                if dist <= r - 1.0 {
                    total += 1;
                    if lum(&d, x, y) < 120 {
                        dark += 1;
                        sx += dx;
                        sy += dy;
                    }
                } else if dist > r + 1.0 && lum(&d, x, y) < 120 {
                    spill += 1;
                }
            }
        }
        let area = dark as f64 / total as f64;
        let want = (1.0 + (TAU * phase).cos()) / 2.0;
        assert!(
            (area - want).abs() < 0.03,
            "phase {phase}: {area:.3} of the disc in shadow, the night side is {want:.3}"
        );
        assert_eq!(spill, 0, "nothing dark may lie beyond the moon's rim");
        // The night side sits opposite the sun: rotate the dark side of the
        // terminator frame into the widget and the smear must point that way.
        let (ux, uy) = (-sun.cos(), -sun.sin());
        let n = dark as f64;
        let (mx, my) = (sx / n, sy / n);
        let len = (mx * mx + my * my).sqrt();
        assert!(len > 0.05, "the shadow is smeared over the whole disc");
        let dot = (mx * ux + my * uy) / len;
        assert!(dot > 0.9, "the night side points away from the sun: dot {dot:.2}");
    }

    /// The daily figure is noon's phase; the card is read at night. Running
    /// it forward is the difference between tonight's moon and tonight's
    /// moon as it was twelve hours earlier.
    #[test]
    fn the_phase_runs_forward_from_noon() {
        assert!((phase_at(0.650, 12.0) - 0.650).abs() < 1e-12, "noon is the anchor");
        // 23:30, Open-Meteo's noon figure 0.650: a real lunar theory says
        // 0.668, and the linear run-forward lands within two thousandths
        let night = phase_at(0.650, 23.5);
        assert!((night - 0.668).abs() < 0.004, "late-evening phase: {night}");
        // and it wraps through the new moon rather than leaving the dial
        let past_new = phase_at(0.999, 18.0);
        assert!((0.005..0.012).contains(&past_new), "wrap past new: {past_new}");
        let before_new = phase_at(0.001, 6.0);
        assert!(before_new > 0.99, "wrap backwards: {before_new}");
    }

    /// The wall clock is not the instant. Every hang angle comes through
    /// here, so the offset is what keeps a southern city's sky eleven hours
    /// from drifting out from under its own moon.
    #[test]
    fn the_forecast_clock_becomes_the_instant_the_sky_is_at() {
        // GMT in November: the city's clock is the instant
        let gmt = j2000_days("2026-11-28T23:30", 0);
        assert!((gmt - j2000(2026, 11, 28, 23, 30)).abs() < 1e-9, "{gmt}");
        // Sydney on summer time: half past two there is three in the sky
        let aest = j2000_days("2026-12-23T14:00", 11 * 3600);
        assert!((aest - j2000(2026, 12, 23, 3, 0)).abs() < 1e-9, "{aest}");
        // and behind UTC still counts the other way
        let ny = j2000_days("2026-11-28T19:00", -5 * 3600);
        assert!((ny - j2000(2026, 11, 29, 0, 0)).abs() < 1e-9, "{ny}");
    }

    /// The pill admits the screen is wearing old weather and says exactly
    /// how old — the same honesty the banner holds its promises to.
    #[test]
    fn the_pill_says_the_sky_is_old() {
        let fresh = stale_text("2026-11-29T15:12", 3);
        assert!(fresh.starts_with("Couldn't update"), "{fresh}");
        assert!(fresh.contains("3:12 PM"), "{fresh}");
        assert!(!fresh.contains("min old"), "fresh data is not shamed: {fresh}");
        let old = stale_text("2026-11-29T15:12", 45);
        assert!(old.contains("45 min old"), "{old}");
        let stale = stale_text("2026-11-29T15:12", 145);
        assert!(stale.contains("2 h old"), "{stale}");
    }

    /// A page can put the pill on and take it off; that is the whole
    /// promise — data on screen, age in plain words.
    #[test]
    fn the_pill_shows_and_hides() {
        if !gtk_up() {
            return;
        }
        use gtk::prelude::WidgetExt;
        let page = super::WeatherPage::new(crate::api::Location {
            id: "pill-test".into(),
            name: "Test".into(),
            admin: None,
            country: None,
            latitude: 46.0,
            longitude: 6.0,
            is_home: false,
        });
        assert!(!page.stale.get_visible(), "a fresh page wears no pill");
        page.set_stale(Some("Couldn't update"));
        assert!(page.stale.get_visible());
        page.set_stale(None);
        assert!(!page.stale.get_visible(), "a success takes the pill off");
    }

    /// A forecast built for the banner to read: `slots` are 15-minute
    /// (mm, code) pairs starting at 15:00 city time.
    fn minutely_forecast(
        slots: &[(f64, u16)],
        now_mm: f64,
        now_code: u16,
    ) -> crate::api::Forecast {
        use crate::api::{Current, Daily, Hourly, Minutely15};
        crate::api::Forecast {
            current: Current {
                time: "2026-11-29T15:00".into(),
                temperature_2m: 7.0,
                relative_humidity_2m: 70.0,
                apparent_temperature: 4.0,
                is_day: 1,
                weather_code: now_code,
                cloud_cover: 40.0,
                pressure_msl: 1013.0,
                wind_speed_10m: 10.0,
                wind_direction_10m: 200.0,
                wind_gusts_10m: None,
                dew_point_2m: 2.0,
                precipitation: now_mm,
            },
            hourly: Hourly::default(),
            daily: Daily::default(),
            minutely_15: Minutely15 {
                time: slots
                    .iter()
                    .enumerate()
                    .map(|(k, _)| format!("2026-11-29T15:{:02}", 15 * k))
                    .collect(),
                precipitation: slots.iter().map(|(m, _)| *m).collect(),
                weather_code: slots.iter().map(|(_, c)| *c).collect(),
            },
            utc_offset_seconds: 3600,
            aqi: None,
            yesterday_max: None,
        }
    }

    /// The banner's mind as pure data: dry ahead is silence, wet ahead is
    /// a promise with a minute in it, wet now is a promise about the end.
    #[test]
    fn the_alert_promises_and_silences() {
        let (a, notes) = forecast_alert(
            &minutely_forecast(&[(0.0, 0), (0.0, 0), (0.3, 61), (0.3, 61)], 0.0, 0),
            0,
        );
        let a = a.expect("a wet quarter-hour coming is a promise");
        assert_eq!(a.kind, "Rain");
        assert_eq!(a.phase, AlertPhase::Starting);
        assert!(a.text.contains("starting in 30 min"), "{}", a.text);
        assert!(notes.is_empty());

        let (a, _) = forecast_alert(
            &minutely_forecast(&[(0.5, 61), (0.5, 61), (0.0, 0), (0.0, 0)], 0.5, 61),
            0,
        );
        let a = a.expect("water falling now with dry ahead may promise an end");
        assert_eq!(a.phase, AlertPhase::Ending);
        assert!(a.text.contains("ending in 30 min"), "{}", a.text);

        let (a, notes) = forecast_alert(&minutely_forecast(&[(0.0, 0), (0.0, 0), (0.0, 0)], 0.0, 0), 0);
        assert!(a.is_none() && notes.is_empty(), "a dry afternoon says nothing");

        // and thunder is named for what it is
        let (a, _) = forecast_alert(&minutely_forecast(&[(0.0, 0), (0.6, 95)], 0.0, 0), 0);
        assert_eq!(a.expect("thunder coming").kind, "Thunderstorm");
    }

    /// The notifier speaks for promises worth leaving the house for, says
    /// each one once, and stays silent for facts, rumours and spent
    /// minutes.
    #[test]
    fn the_notifier_only_speaks_for_a_promise_worth_keeping() {
        let now = crate::api::iso_minutes("2026-11-29T15:00").unwrap();
        let say = |phase, target: Option<&str>| {
            let a = Alert {
                kind: "Rain",
                phase,
                target: target.map(String::from),
                text: "Rain starting in 30 min".into(),
                icon: String::new(),
            };
            notify_plan(&a, "Geneva", now, "2026-11-29T15:00")
        };
        let (key, summary, body) =
            say(AlertPhase::Starting, Some("2026-11-29T15:30")).expect("30 min out is worth a ping");
        assert_eq!(summary, "Rain starting in 30 min");
        assert!(body.contains("Geneva"), "{body}");
        assert!(body.contains("3:00 PM"), "{body}");
        // the same promise from two refreshes is the same key
        assert_eq!(
            key,
            say(AlertPhase::Starting, Some("2026-11-29T15:30")).unwrap().0
        );
        // a start and an end of the same minute are different news
        assert_ne!(
            key,
            say(AlertPhase::Ending, Some("2026-11-29T15:30")).unwrap().0
        );
        // sharpened rumours still count; far-off hours do not
        assert!(say(AlertPhase::Around, Some("2026-11-29T16:30")).is_some(), "90 min out: speak");
        assert!(say(AlertPhase::Around, Some("2026-11-29T18:45")).is_none(), "3h45 off: a rumour");
        // facts, spent minutes and minuteless promises are silence
        assert!(say(AlertPhase::Note, Some("2026-11-29T15:30")).is_none(), "a fact is not a promise");
        assert!(say(AlertPhase::Starting, Some("2026-11-29T11:00")).is_none(), "the day already had it");
        assert!(say(AlertPhase::Ending, Some("2026-11-29T14:30")).is_none(), "already clearing is not news");
        assert!(say(AlertPhase::Starting, None).is_none(), "a promise without a minute");
    }

    /// The hour strip answers to four keys and no others, and clamps to its
    /// own ends the way the arrows do.
    #[test]
    fn the_strip_keys_walk_an_hour_and_reach_the_ends() {
        let (left, right, home, end) = (
            gtk::gdk::Key::Left,
            gtk::gdk::Key::Right,
            gtk::gdk::Key::Home,
            gtk::gdk::Key::End,
        );
        // 24 hours at 60px in a 300px window: room is 24*60-300 = 1140.
        let (cell, page, upper) = (60.0, 300.0, 1440.0);
        assert_eq!(strip_key(right, 100.0, cell, page, upper), Some(160.0));
        assert_eq!(strip_key(left, 100.0, cell, page, upper), Some(40.0));
        assert_eq!(strip_key(left, 20.0, cell, page, upper), Some(0.0), "no past the first hour");
        assert_eq!(
            strip_key(right, 1120.0, cell, page, upper),
            Some(1140.0),
            "no past the last"
        );
        assert_eq!(strip_key(home, 900.0, cell, page, upper), Some(0.0));
        assert_eq!(strip_key(end, 0.0, cell, page, upper), Some(1140.0));
        // a key that is not the strip's is handed back to the window
        assert_eq!(strip_key(gtk::gdk::Key::VoidSymbol, 100.0, cell, page, upper), None);
        // and when every hour already fits, not one of the four is the
        // strip's to take: it would swallow the key and move nothing
        for k in [left, right, home, end] {
            assert_eq!(
                strip_key(k, 0.0, cell, 1440.0, 1440.0),
                None,
                "a strip with nowhere to go leaves its keys alone"
            );
        }
    }

    /// Alt and an arrow: the list is a ring, and a list you have to look at
    /// to leave is not a list you can leave.
    #[test]
    fn the_city_keys_wrap_round_the_list() {
        assert_eq!(city_step(3, Some(0), 1), Some(1));
        assert_eq!(city_step(3, Some(2), 1), Some(0), "past the last, back to the first");
        assert_eq!(city_step(3, Some(0), -1), Some(2), "before the first, the last");
        assert_eq!(city_step(1, Some(0), 1), Some(0), "one city is its own neighbour");
        // nothing to choose from: no city, no movement
        assert_eq!(city_step(0, None, 1), None);
        // a page whose id has gone (mid-deletion) starts again at the front
        assert_eq!(city_step(4, Some(9), -1), Some(0));
    }

    /// One list of keys, and it is honest: every row has something to press
    /// and something to say, every action belongs to this app, and the
    /// shortcuts window shows each row exactly once — which is what keeps the
    /// window from promising a key the app does not answer.
    #[test]
    fn the_key_list_is_the_only_key_list() {
        let sections = key_sections();
        let rows: usize = sections.iter().map(|(_, _, r)| r.len()).sum();
        assert_eq!(rows, KEYS.len(), "every key has a row, none has two");
        assert_eq!(sections.len(), 2, "the window, and the strip");
        for (id, title, group) in &sections {
            assert!(!id.is_empty() && !title.is_empty());
            for k in group {
                assert!(!k.accel.is_empty() && !k.title.is_empty(), "a row with nothing to press or say: {}", k.action);
                assert!(
                    k.action.is_empty() || k.action.starts_with("win.") || k.action.starts_with("app."),
                    "action {} is neither the window's nor the app's",
                    k.action
                );
                assert_eq!(k.id, *id);
            }
        }
        // the keys the window advertises are the keys the app binds: the four
        // the strip keeps to itself are the only ones with no action
        assert_eq!(KEYS.iter().filter(|k| k.action.is_empty()).count(), 4);
        // and the three faces of the strip are named as the buttons name them
        for m in [HourlyMode::Conditions, HourlyMode::Precipitation, HourlyMode::Wind] {
            assert_eq!(HourlyMode::from_name(m.name()), Some(m));
            assert!(KEYS
                .iter()
                .any(|k| k.action == format!("win.mode::{}", m.name()).as_str()));
        }
        assert_eq!(HourlyMode::from_name("hail"), None, "no key promises a fourth face");
    }

    /// The shortcuts window is one page and nothing else: GTK grows a
    /// popover section selector once a window has more than three sections,
    /// and picking a row in that selector left the window impossible to
    /// close. So the shape of the thing is a test, not a preference.
    #[test]
    fn the_shortcuts_are_one_page_with_nothing_to_select() {
        if !gtk_up() {
            return;
        }
        let win = build_shortcuts(&adw::ApplicationWindow::builder().build());
        let w: &gtk::Widget = win.upcast_ref();
        let secs = find_widgets_in(w, &|x| x.downcast_ref::<gtk::ShortcutsSection>().is_some());
        assert_eq!(secs.len(), 1, "sections past one buy a selector that wedges the window");
        let groups = find_widgets_in(w, &|x| x.downcast_ref::<gtk::ShortcutsGroup>().is_some());
        assert_eq!(groups.len(), key_sections().len(), "every block of keys is a group");
        for g in &groups {
            // A group with a view is hidden unless the window asks for it.
            assert_eq!(
                g.downcast_ref::<gtk::ShortcutsGroup>().unwrap().view(),
                None,
                "a group with a view would be invisible to us"
            );
            assert!(g.is_visible(), "a group nobody can filter to must stay visible");
        }
        let shots = find_widgets_in(w, &|x| x.downcast_ref::<gtk::ShortcutsShortcut>().is_some());
        assert_eq!(shots.len(), KEYS.len(), "every key is on the page");
        // The list's own ask, measured rather than set. The window is not
        // resizable, so what the page wants is what the screen gets, and a
        // list taller than a laptop screen has rows nobody can ever read.
        // (The other way to fail is too short: wrapping the page in a
        // ScrolledWindow asks for nothing and left a 101-pixel window. That
        // one shows up only in the window's height, which is what the live
        // check under WEATHER_TEST_SHORTCUTS prints.)
        let page = secs.first().unwrap();
        let (_wmin, broad, _hmin, tall) = page.measure(gtk::Orientation::Horizontal, -1);
        assert!(
            (240..=900).contains(&tall),
            "the list wants {tall} pixels: too tall for a laptop, or too short to read"
        );
        assert!((240..=900).contains(&broad), "the list is {broad} pixels wide");
    }
}

