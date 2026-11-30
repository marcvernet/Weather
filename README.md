# Weather

A native GNOME weather app styled after Apple Weather — full-window
condition-aware gradients, hourly strip, 10-day forecast with temperature
range bars, and a grid of glassy detail cards.

![Stack](https://img.shields.io/badge/GTK4-libadwaita-blue) ![Lang](https://img.shields.io/badge/language-Rust-orange) ![License](https://img.shields.io/badge/license-MIT-green)

## Features

- **Apple-Weather-style visuals** — the background is a rich gradient chosen
  from the current condition *and* time of day (clear day/night, cloudy,
  rain, snow, thunder, fog), cross-faded when the condition changes.
- **A living sky** — animated rain, snow, drifting clouds, fog, star fields
  and the odd thunderstorm over the whole window, seeded from the actual
  forecast data and honouring the desktop's *Reduce motion* setting. On
  clear nights a phase-accurate moon — a real NASA texture masked to
  tonight's lunar phase — hangs in the sky and glows through the frosted
  cards; rain, snow and thunder put it away.
- **Frosted glass cards** — the tiles don't just float over the weather,
  they diffuse it: each card paints a blurred, low-resolution slice of the
  falling rain or drifting snow behind its own tinted glass, so the sky is
  felt rather than read and the text stays sharp.
- **Hourly forecast** — 24-hour scrollable strip with icon, precipitation
  chance and temperature; the current hour is highlighted.
- **10-day forecast** — day rows with hand-drawn weather icons and
  cold→warm gradient temperature-range bars, scaled to the week's extremes.
- **Detail cards** — Feels Like, UV Index, Air Quality, Wind (with compass),
  Humidity, Dew Point, Pressure (gauge), Visibility, Sun (arc), Moon (real
  phase rendered to the pixel) and Chance of Rain. Every card is tappable
  and opens a detail dialog with its own chart.
- **Precipitation radar** — the rain card embeds a real mini weather map:
  Open-Meteo's 15-minute nowcast grid rasterised over bundled Natural Earth
  coastlines, blue rain bands fading to gold where it is cold enough to
  snow, a city marker — and a play button that loops the coming three hours
  like Apple Weather's "Next hour" map. Scroll, pinch or double-click to
  zoom from street scale out to ~70 km (a coarser regional grid loads on
  demand), and drag to pan.
- **Locations** — auto-detects your location on first run (IP-based, no
  permissions needed), plus city search (Open-Meteo geocoding) with a saved
  list you can swipe through in a carousel. The detected home city is a
  permanent fixture — it carries a refresh button rather than a trash one —
  while saved cities can be removed. The app reopens on whatever city you
  were last looking at.
- **Rain alerts** — when the 15-minute nowcast promises something is
  coming, a banner on the page says so ("Rain starting in 45 min", "Snow
  around 16:30", "Rain ending in 20 min"), wearing the condition's own
  icon and the minute the forecast was read. When the window is out of
  the way and a promise is close enough to leave the house for, the same
  words arrive as a desktop notification — switchable off in the menu;
  being a window rather than a daemon, the app only speaks while it runs.
- **A keyboard, and a voice** — ← and → step the hour strip one hour at a
  time and Home and End take it to the ends, wherever the focus happens to be;
  Tab can land on the strip as well, and says so with a focus ring. Alt+← and
  Alt+→ walk the saved cities, Ctrl+1/2/3 turn the strip over, and Ctrl+/
  lists every one of these keys. The hours, the ten days and every control
  that is only a picture all say what they are to assistive technology.
- **Resilient by design** — every city's last good forecast is cached on
  disk, so a bad connection opens the app on the truth from an hour ago,
  honestly labelled ("Couldn't update · forecast at 3:12 PM"), instead of
  a blank screen; failing fetches retry the hiccups quietly before giving
  up.
- **°C / °F** toggle, persisted together with your saved locations.

## Data

Forecasts come from [Open-Meteo](https://open-meteo.com), air quality from
its air-quality API, and city search from its geocoding API — all free, with
no API key, account or advertising. The initial "where am I" lookup uses
[ipwho.is](https://ipwho.is). The radar's coastlines are a pre-simplified
extract of [Natural Earth](https://www.naturalearthdata.com) public-domain
land polygons, bundled in the binary. The moon is a public-domain NASA
lunar texture, also bundled. The app says so too: a quiet
*Weather data by Open-Meteo.com* footer sits at the bottom of every page and
links to the provider, and the About window names both sources.

## Installing on GNOME

```sh
./install.sh            # build, install, and wire it into the app grid
./install.sh --launch   # … and start it
./install.sh --uninstall
./install.sh --purge    # … also remove build dirs, local repo and settings
```

`install.sh` fetches what it needs from Flathub on first run (GNOME runtime and
SDK 50, the Rust SDK extension, `flatpak-builder`), installs the app per-user,
and then checks that GNOME's own desktop-entry machinery lists it — so it shows
up in the app grid and Activities search as **Weather** with the blue gradient
icon. The sandboxed Rust build never touches the network: `flatpak-builder`
downloads the crates listed in the manifest itself (each pinned by `Cargo.lock`
and verified against its sha256 — the list is generated by
`build-aux/gen-cargo-sources.py`) and cargo builds `--offline` from them.

Then launch it from the grid, or:

```sh
flatpak run com.github.marcvernet.Weather
gtk-launch com.github.marcvernet.Weather
```

Launching again while it is open raises the existing window instead of opening
another one.

### Manual build

```sh
# one-time toolchain (Flathub)
flatpak install -y flathub org.gnome.Platform//50 org.gnome.Sdk//50 \
    org.freedesktop.Sdk.Extension.rust-stable//25.08 org.flatpak.Builder

# build & install (the manifest copies the whole project directory into the
# build sandbox — park ./target and ./vendor first if your flatpak-builder is
# old enough to ignore exclude-dirs; ./install.sh does this for you)
flatpak run --command=flatpak-builder org.flatpak.Builder \
    --user --repo=$HOME/.weather-repo --install builddir \
    build-aux/flatpak/com.github.marcvernet.Weather.json
```

If you build with `org.flatpak.Builder` rather than a distro `flatpak-builder`,
the exported desktop entry ends up with
`Exec=/app/bin/flatpak run …` — a path inside the builder's own sandbox. GLib
silently drops desktop entries whose executable does not exist, so the app is
missing from the app grid; `install.sh` detects and repairs that line, and
`desktop-file-validate` will not tell you about it.

The crate sources are not committed. `flatpak-builder` gets them from the
checksummed download list inlined in the manifest — pinned by `Cargo.lock` and
generated by `build-aux/gen-cargo-sources.py` — and `./install.sh` additionally
materialises `./vendor` (gitignored) so the `cargo build`/`cargo test` commands
below keep working offline. After changing `Cargo.toml`, run `./install.sh`
once: it refreshes `./vendor` from the new `Cargo.lock`, regenerates the
manifest's crate list, and you commit the manifest together with `Cargo.lock`.

## Quick dev loop (no flatpak-builder)

```sh
flatpak run --devel --share=network --command=bash \
    --env=FLATPAK_ENABLE_SDK_EXT=rust-stable --filesystem=home org.gnome.Sdk//50 \
    -c "cd '<this project>' && PATH=/usr/lib/sdk/rust-stable/bin:\$PATH cargo run"
```

## Performance notes

The animated sky is the only thing that runs continuously, so it is kept as
cheap as possible:

* Clouds and fog are pre-rendered tiles of noise, scrolled like a wallpaper:
  the shape, shading and fades are computed once, before the first frame, and
  a cloud repaint is a handful of blits. No per-pixel work happens in a frame,
  anywhere.
* Each effect repaints only as fast as it needs to: 30 fps for rain and
  thunder, 20 fps for snow, 15 fps for clouds and fog, 10 fps for the star
  twinkle. Every repaint is a full-window render, so an idle frame is worth
  far more than a clever one.
* Nothing is drawn while the window is unmapped (minimised or on another
  workspace), and the field is frozen completely when the desktop's
  *Reduce motion* accessibility setting is on — the app then sits at 0% CPU.

The sky is driven by the wettest signal around now — the current 15-minute
bucket, the current hour and the hour ahead — rather than by
`current.weather_code` alone, because the model regularly reports "overcast"
while its own hourly rows carry falling water. How hard it falls scales with
the data: 0.1 mm of drizzle gets a light field, 1.5 mm gets a downpour.

Idle cost is around 4–7% of one core with the window visible. To check a
condition directly, without waiting for the weather to cooperate:

```sh
WEATHER_TEST_FX=clouds flatpak run com.github.marcvernet.Weather
```

Accepted values: `stars`, `clouds`, `rain`, `snow`, `fog`, `thunder`, `clear`.

To check that a field is really there and really covers the window — useful
when an effect is so sparse it reads as nothing at all — add
`WEATHER_TEST_FX_STATS=1`. It prints the effect, its particle count and the
share of the window it paints:

```
[fx] Rain particles=260 seeded=true animated=true mapped=true t=1.27 lit=4508/120000
```

To see a field rather than count it — the only way to notice a sprite that
paints plenty of pixels and looks wrong — add `WEATHER_TEST_SHOT=1`. After four
seconds the app writes the field as it is really being painted, over a dark
gradient, into the app's cache directory as `shot.ppm`, with a `shot.txt` beside
it recording the effect, its intensity, the wind it is leaning in and the window
size that produced it.

Other hooks, same style: `WEATHER_TEST_DETAIL=<kind>` opens a card's detail
dialog at startup, `WEATHER_TEST_UNIT=<celsius|fahrenheit>` switches units and
prints the menu's action state, `WEATHER_TEST_SELECT=<location-id>` jumps to a
city after a few seconds (then check `last_location` in the config),
`WEATHER_TEST_DELETE=<row>` fires a real delete-button click on that sidebar
row, `WEATHER_TEST_REFRESH_HOME=1` fires the home row's refresh click,
`WEATHER_TEST_MOON_PHASE=<0..1>` renders a fixed moon,
`WEATHER_TEST_MOON_DUMP=<name.ppm>` writes the moon card's disc once into the
app's cache directory as a PPM, with the phase and the two angles that produced
it in a `.txt` beside it — the way to see what the card paints when a screenshot
of the window is not available, and `WEATHER_TEST_DUMP=1` prints widget
allocations and the visible carousel page.

The app remembers the page you were on: the visible city is written to
`last_location` in the config a moment after each swipe (and at quit), and the
next start opens there — falling back to home if that city was removed.

## Keyboard shortcuts

| Keys | Action |
|------|--------|
| Ctrl+R | Refresh the current place |
| Ctrl+F | Show or hide the saved places |
| Alt+← / Alt+→ | Previous / next place (the list wraps) |
| Ctrl+1 / 2 / 3 | Hour strip: conditions / precipitation / wind |
| Tab | Move the focus |
| ← / → | Hour strip: one hour earlier / later |
| Home / End | Hour strip: first / last hour |
| Ctrl+/ | List these keys in a window |
| Esc | Close that list, or the search inside it |
| Ctrl+Q | Quit |

Every row is one entry of the `KEYS` table in `src/window.rs`: the
accelerators are bound from it and the shortcuts window is built from it, so
this table cannot drift into promising a key the app ignores.

## Layout of the project

```
src/            Rust sources (main, window, api, config, fx)
tests/          standalone render tests (moon)
data/           desktop file, AppStream metainfo, icons,
                GResource (CSS + weather SVG icons)
build-aux/      flatpak manifest (carries the checksummed crate list,
                inlined by gen-cargo-sources.py)
vendor/         crate sources for offline local builds — generated by
                ./install.sh, not committed
LICENSE         MIT
install.sh      build + install + GNOME integration check
```

Unit tests live beside the code (`cargo test` — the fx layer, the sky
selection logic and config parsing are all covered); the moon renderer has a
headless regression test under `tests/`.

## License

Released under the [MIT license](LICENSE). Forecast data is provided by
[Open-Meteo](https://open-meteo.com) under its own terms.
