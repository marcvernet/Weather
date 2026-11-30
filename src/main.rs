mod api;
mod config;
mod fx;
mod map;
mod notify;
mod window;

use adw::prelude::*;

const APP_ID: &str = "com.github.marcvernet.Weather";

fn main() -> glib::ExitCode {
    let app = adw::Application::builder()
        .application_id(APP_ID)
        .build();

    app.connect_startup(|_app| {
        // Register the compiled GResource bundle (weather icons).
        let bytes = glib::Bytes::from_static(include_bytes!(concat!(
            env!("OUT_DIR"),
            "/com.github.marcvernet.Weather.gresource"
        )));
        if let Ok(resource) = gio::Resource::from_data(&bytes) {
            gio::resources_register(&resource);
        }

        let provider = gtk::CssProvider::new();
        provider.load_from_string(include_str!("../data/resources/style/style.css"));
        if let Some(display) = gtk::gdk::Display::default() {
            gtk::style_context_add_provider_for_display(
                &display,
                &provider,
                gtk::STYLE_PROVIDER_PRIORITY_APPLICATION + 5,
            );
        }

        // The whole visual language is white text on a dark condition
        // gradient, so pin the dark palette. Theme-derived surfaces — entry
        // text, scrollbars, popovers, context menus, dialogs — then match the
        // artwork instead of following the desktop's light/dark setting.
        adw::StyleManager::default().set_color_scheme(adw::ColorScheme::ForceDark);
    });

    let active_window: std::rc::Rc<std::cell::RefCell<Option<std::rc::Weak<window::WeatherWindow>>>> =
        std::rc::Rc::new(std::cell::RefCell::new(None));

    app.connect_activate(move |app| {
        // Launching again from the GNOME grid should raise the open window
        // instead of stacking a second one behind it.
        if let Some(existing) = active_window.borrow().as_ref().and_then(|w| w.upgrade()) {
            existing.present();
            return;
        }
        let state = window::WeatherWindow::new(app);
        // Debug hook: script a user session (search → click first result, ...).
        // WEATHER_TEST_SEARCH accepts comma-separated queries, e.g. "Berlin,Paris".
        if let Ok(qs) = std::env::var("WEATHER_TEST_SEARCH") {
            let queries: Vec<String> = qs
                .split(',')
                .map(|s| s.trim().to_string())
                .filter(|s| !s.is_empty())
                .collect();
            if !queries.is_empty() {
                // Phase 0: type character-by-character (> debounce interval),
                // exercising the search-entry "changed" crash path.
                let st = state.clone();
                let typing = queries[0].clone();
                let idx = std::rc::Rc::new(std::cell::Cell::new(0usize));
                let acc = std::rc::Rc::new(std::cell::RefCell::new(String::new()));
                glib::timeout_add_local(std::time::Duration::from_millis(500), move || {
                    let i = idx.get();
                    let chars: Vec<char> = typing.chars().collect();
                    if i < chars.len() {
                        acc.borrow_mut().push(chars[i]);
                        let s = acc.borrow().clone();
                        eprintln!("[test] typing: {s}");
                        st.search_entry.set_text(&s);
                        idx.set(i + 1);
                        return glib::ControlFlow::Continue;
                    }
                    glib::ControlFlow::Break
                });
                // Phase 1: scripted searches + clicks.
                run_test_seq(state.clone(), queries, 0);
            }
        }
        // Debug hook: dump widget allocations to verify responsive layout.
        if std::env::var("WEATHER_TEST_DUMP").is_ok() {
            for delay in [1_500, 6_000, 11_000] {
                let st = state.clone();
                glib::timeout_add_local_once(std::time::Duration::from_millis(delay), move || {
                    st.test_dump();
                });
            }
        }

        *active_window.borrow_mut() = Some(std::rc::Rc::downgrade(&state));
    });

    let gtk_app = app.clone().upcast::<gtk::Application>();
    // Every key the app answers to is listed once, in window.rs, and the
    // shortcuts window is built from that same list: keys cannot drift apart
    // from what the user is told about them.
    for k in window::KEYS {
        if !k.action.is_empty() {
            gtk_app.set_accels_for_action(k.action, &[k.accel]);
        }
    }

    app.run()
}

fn run_test_seq(st: std::rc::Rc<window::WeatherWindow>, queries: Vec<String>, idx: usize) {
    let q = queries[idx].clone();
    let st2 = st.clone();
    let queries2 = queries.clone();
    glib::timeout_add_local_once(std::time::Duration::from_millis(2000), move || {
        eprintln!("[test] searching {q}");
        st2.run_search(&q);
        let tries = std::rc::Rc::new(std::cell::Cell::new(0u32));
        let st3 = st2.clone();
        let q3 = q.clone();
        glib::timeout_add_local(std::time::Duration::from_millis(300), move || {
            let t = tries.get();
            tries.set(t + 1);
            if st3.results_box.first_child().is_some() {
                if let Some(w) = st3.results_box.first_child() {
                    if let Ok(btn) = w.downcast::<gtk::Button>() {
                        btn.emit_clicked();
                    }
                }
                eprintln!("[test] clicked first result for {q3}");
                if idx + 1 < queries2.len() {
                    run_test_seq(st3.clone(), queries2.clone(), idx + 1);
                }
                return glib::ControlFlow::Break;
            }
            if t > 60 {
                eprintln!("[test] timed out waiting for results for {q3}");
                if idx + 1 < queries2.len() {
                    run_test_seq(st3.clone(), queries2.clone(), idx + 1);
                }
                return glib::ControlFlow::Break;
            }
            glib::ControlFlow::Continue
        });
    });
}
