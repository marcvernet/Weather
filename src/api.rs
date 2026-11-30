//! Open-Meteo API client, WMO weather-code mapping, and shared models.

use serde::Deserialize;
use serde::Serialize;

// ---------------------------------------------------------------------------
// Locations
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Location {
    pub id: String,
    pub name: String,
    #[serde(default)]
    pub admin: Option<String>,
    #[serde(default)]
    pub country: Option<String>,
    pub latitude: f64,
    pub longitude: f64,
    #[serde(default)]
    pub is_home: bool,
}

impl Location {
    pub fn subtitle(&self) -> String {
        let mut parts: Vec<String> = Vec::new();
        if let Some(a) = self.admin.as_ref().filter(|s| !s.is_empty()) {
            if a.as_str() != self.name.as_str() {
                parts.push(a.clone());
            }
        }
        if let Some(c) = self.country.as_ref().filter(|s| !s.is_empty()) {
            parts.push(c.clone());
        }
        parts.join(", ")
    }
}

#[derive(Debug, Clone, Deserialize)]
pub struct PlaceResult {
    pub name: String,
    #[serde(default)]
    pub country: Option<String>,
    #[serde(default)]
    pub admin1: Option<String>,
    pub latitude: f64,
    pub longitude: f64,
}

// ---------------------------------------------------------------------------
// Forecast payloads
// ---------------------------------------------------------------------------

/// Deserialize an array treating `null` entries as defaults. The API returns
/// nulls on the outermost forecast days where the model has no coverage
/// (e.g. day 16 weather codes), which would otherwise break Vec<u16> fields.
fn zeroed_nulls<'de, D, T>(deserializer: D) -> Result<Vec<T>, D::Error>
where
    D: serde::Deserializer<'de>,
    T: Default + serde::Deserialize<'de>,
{
    Ok(
        Option::<Vec<Option<T>>>::deserialize(deserializer)?
            .unwrap_or_default()
            .into_iter()
            .map(|v| v.unwrap_or_default())
            .collect(),
    )
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Current {
    pub time: String,
    pub temperature_2m: f64,
    pub relative_humidity_2m: f64,
    pub apparent_temperature: f64,
    pub is_day: u8,
    pub weather_code: u16,
    /// Parsed for completeness; the effects layer keys off the weather code.
    #[allow(dead_code)]
    pub cloud_cover: f64,
    pub pressure_msl: f64,
    pub wind_speed_10m: f64,
    pub wind_direction_10m: f64,
    #[serde(default)]
    pub wind_gusts_10m: Option<f64>,
    #[serde(default)]
    pub dew_point_2m: f64,
    #[serde(default)]
    pub precipitation: f64,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct Hourly {
    #[serde(default)]
    pub time: Vec<String>,
    #[serde(default, deserialize_with = "zeroed_nulls")]
    pub temperature_2m: Vec<f64>,
    #[serde(default)]
    pub precipitation_probability: Vec<Option<f64>>,
    #[serde(default, deserialize_with = "zeroed_nulls")]
    pub weather_code: Vec<u16>,
    #[serde(default, deserialize_with = "zeroed_nulls")]
    pub is_day: Vec<u8>,
    #[serde(default)]
    pub uv_index: Vec<Option<f64>>,
    #[serde(default)]
    pub visibility: Vec<Option<f64>>,
    #[serde(default)]
    pub pressure_msl: Vec<Option<f64>>,
    #[serde(default)]
    pub precipitation: Vec<Option<f64>>,
    #[serde(default, deserialize_with = "zeroed_nulls")]
    pub wind_speed_10m: Vec<f64>,
    #[serde(default, deserialize_with = "zeroed_nulls")]
    pub wind_direction_10m: Vec<f64>,
    #[serde(default)]
    pub wind_gusts_10m: Vec<Option<f64>>,
    #[serde(default)]
    pub freezing_level_height: Vec<Option<f64>>,
    #[serde(default)]
    pub relative_humidity_2m: Vec<Option<f64>>,
    #[serde(default, deserialize_with = "zeroed_nulls")]
    pub apparent_temperature: Vec<f64>,
    #[serde(default, deserialize_with = "zeroed_nulls")]
    pub dew_point_2m: Vec<f64>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct Daily {
    #[serde(default)]
    pub time: Vec<String>,
    #[serde(default, deserialize_with = "zeroed_nulls")]
    pub weather_code: Vec<u16>,
    #[serde(default, deserialize_with = "zeroed_nulls")]
    pub temperature_2m_max: Vec<f64>,
    #[serde(default, deserialize_with = "zeroed_nulls")]
    pub temperature_2m_min: Vec<f64>,
    #[serde(default, deserialize_with = "zeroed_nulls")]
    pub sunrise: Vec<String>,
    #[serde(default, deserialize_with = "zeroed_nulls")]
    pub sunset: Vec<String>,
    #[serde(default)]
    pub uv_index_max: Vec<Option<f64>>,
    #[serde(default)]
    pub precipitation_probability_max: Vec<Option<f64>>,
    #[serde(default)]
    pub precipitation_sum: Vec<Option<f64>>,
    #[serde(default, deserialize_with = "zeroed_nulls")]
    pub wind_speed_10m_max: Vec<f64>,
    #[serde(default)]
    pub wind_gusts_10m_max: Vec<Option<f64>>,
    #[serde(default, deserialize_with = "zeroed_nulls")]
    pub wind_direction_10m_dominant: Vec<f64>,
    #[serde(default)]
    pub moonrise: Vec<Option<String>>,
    #[serde(default)]
    pub moonset: Vec<Option<String>>,
    #[serde(default)]
    pub moon_phase: Vec<f64>,
    #[serde(default, deserialize_with = "zeroed_nulls")]
    pub sunshine_duration: Vec<f64>,
    #[serde(default, deserialize_with = "zeroed_nulls")]
    pub daylight_duration: Vec<f64>,
    #[serde(default, deserialize_with = "zeroed_nulls")]
    pub precipitation_hours: Vec<f64>,
}

/// 15-minute precipitation series (first hours) for the "rain starting in…"
/// banner. Only exposed by the high-frequency blend models; may be empty.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct Minutely15 {
    #[serde(default)]
    pub time: Vec<String>,
    #[serde(default, deserialize_with = "zeroed_nulls")]
    pub precipitation: Vec<f64>,
    #[serde(default, deserialize_with = "zeroed_nulls")]
    pub weather_code: Vec<u16>,
}

/// European Air Quality Index snapshot from the air-quality endpoint.
/// The API nests the live readings under `current`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Aqi {
    #[serde(default)]
    pub current: AqiCurrent,
    #[serde(default)]
    pub hourly: AqiHourly,
}

/// The `current` object of the air-quality response.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct AqiCurrent {
    #[serde(default)]
    pub european_aqi: Option<f64>,
    #[serde(default)]
    pub pm2_5: Option<f64>,
    #[serde(default)]
    pub pm10: Option<f64>,
    #[serde(default)]
    pub ozone: Option<f64>,
    #[serde(default)]
    pub nitrogen_dioxide: Option<f64>,
}

/// Hourly European AQI series for the detail chart.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct AqiHourly {
    #[serde(default)]
    pub time: Vec<String>,
    #[serde(default)]
    pub european_aqi: Vec<Option<f64>>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Forecast {
    pub current: Current,
    #[serde(default)]
    pub hourly: Hourly,
    #[serde(default)]
    pub daily: Daily,
    #[serde(default)]
    pub minutely_15: Minutely15,
    /// The forecast's timezone offset (Open-Meteo, `timezone=auto`). The
    /// moon's hang angle needs the true UTC instant, and the city's local
    /// clock is all the raw times carry.
    #[serde(default)]
    pub utc_offset_seconds: i64,
    /// Filled by fetch_forecast from the air-quality endpoint.
    #[serde(default)]
    pub aqi: Option<Aqi>,
    /// Yesterday's high, captured before past-day rows are trimmed off.
    #[serde(default)]
    pub yesterday_max: Option<f64>,
}

// ---------------------------------------------------------------------------
// Condition mapping (WMO 4677 codes)
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Theme {
    ClearDay,
    ClearNight,
    CloudyDay,
    CloudyNight,
    RainDay,
    RainNight,
    Thunder,
    SnowDay,
    SnowNight,
    Fog,
}

impl Theme {
    pub fn css_class(self) -> &'static str {
        match self {
            Theme::ClearDay => "bg-clear-day",
            Theme::ClearNight => "bg-clear-night",
            Theme::CloudyDay => "bg-cloudy-day",
            Theme::CloudyNight => "bg-cloudy-night",
            Theme::RainDay => "bg-rain-day",
            Theme::RainNight => "bg-rain-night",
            Theme::Thunder => "bg-thunder",
            Theme::SnowDay => "bg-snow-day",
            Theme::SnowNight => "bg-snow-night",
            Theme::Fog => "bg-fog",
        }
    }
}

/// Codes that mean water is falling.
pub(crate) fn wet_code(code: u16) -> bool {
    matches!(code, 51..=67 | 71..=77 | 80..=86 | 95..=99)
}

/// What the animated sky should show, and how hard it falls (0.0 drizzle …
/// 1.0 downpour).
///
/// `current.weather_code` on its own is a poor guide: the model will report
/// "overcast" for the current hour while its 15-minute series has 0.3 mm
/// falling and the hourly row two hours later shows drizzle — so a real
/// drizzle rendered a cloudless-blue sky with drifting blobs. The sky instead
/// follows the wettest signal around now, which also keeps it in agreement
/// with the precipitation banner and the hourly strip.
pub fn sky_theme(fc: &Forecast, fallback: Theme) -> (Theme, f64) {
    let now = fc.current.time.as_str();
    let hourly = fc
        .hourly
        .time
        .iter()
        .position(|t| t.as_str() >= now)
        .map(|i| i.saturating_sub(1))
        .unwrap_or(0);
    let minutely = fc
        .minutely_15
        .time
        .iter()
        .position(|t| t.as_str() >= now)
        .unwrap_or(0);

    let mm = |i: usize| fc.hourly.precipitation.get(i).and_then(|v| *v).unwrap_or(0.0);
    let chance_at = |i: usize| {
        fc.hourly
            .precipitation_probability
            .get(i)
            .and_then(|v| *v)
            .unwrap_or(0.0)
    };

    // The hour we are in plus the one ahead: hourly rows are rounded to the
    // hour, so rain that starts in ten minutes is already in the data.
    let mut depth = fc
        .current
        .precipitation
        .max(mm(hourly))
        .max(mm(hourly + 1));
    let chance = chance_at(hourly).max(chance_at(hourly + 1));
    if let Some(m) = fc.minutely_15.precipitation.get(minutely) {
        depth = depth.max(*m);
    }

    let raining = depth >= 0.02
        || (chance >= 65.0 && (1..=48).contains(&fc.current.weather_code));
    if !raining {
        return (fallback, 1.0);
    }

    let mut kind = fc.current.weather_code;
    if !wet_code(kind) {
        let mcode = fc.minutely_15.weather_code.get(minutely).copied().unwrap_or(0);
        kind = [mcode, fc.hourly.weather_code.get(hourly).copied().unwrap_or(0)]
            .into_iter()
            .chain(std::iter::once(
                fc.hourly.weather_code.get(hourly + 1).copied().unwrap_or(0),
            ))
            .find(|&c| wet_code(c))
            // nothing carries a precipitation code anywhere, yet the model has
            // water falling: name it after the temperature instead
            .unwrap_or(if fc.current.temperature_2m <= 0.0 {
                71
            } else {
                51
            });
    }
    // rain at or below freezing is snow, whatever the code claims
    if matches!(kind, 51..=67 | 80..=82) && fc.current.temperature_2m <= 0.0 {
        kind = 71;
    }

    let intensity = (depth / 1.2)
        .clamp(0.0, 1.0)
        .max(chance / 100.0 * 0.65)
        .clamp(0.15, 1.0);
    (describe(kind, fc.current.is_day == 1).theme, intensity)
}

pub struct CondInfo {
    pub text: &'static str,
    pub icon: &'static str,
    pub theme: Theme,
}

pub fn describe(code: u16, is_day: bool) -> CondInfo {
    let (text, group) = match code {
        0 => ("Clear", Group::Clear),
        1 => ("Mostly Clear", Group::FewClouds),
        2 => ("Partly Cloudy", Group::Cloudy),
        3 => ("Overcast", Group::Overcast),
        45 | 48 => ("Foggy", Group::Fog),
        51 => ("Light Drizzle", Group::Drizzle),
        53 => ("Drizzle", Group::Drizzle),
        55 => ("Heavy Drizzle", Group::Drizzle),
        56 | 57 => ("Freezing Drizzle", Group::Drizzle),
        61 => ("Light Rain", Group::Rain),
        63 => ("Rain", Group::Rain),
        65 => ("Heavy Rain", Group::Rain),
        66 | 67 => ("Freezing Rain", Group::Rain),
        71 => ("Light Snow", Group::Snow),
        73 => ("Snow", Group::Snow),
        75 => ("Heavy Snow", Group::Snow),
        77 => ("Snow Grains", Group::Snow),
        80 => ("Light Rain Showers", Group::Rain),
        81 => ("Rain Showers", Group::Rain),
        82 => ("Violent Rain Showers", Group::Rain),
        85 => ("Snow Showers", Group::Snow),
        86 => ("Heavy Snow Showers", Group::Snow),
        95 => ("Thunderstorms", Group::Thunder),
        96 => ("Thunderstorms With Hail", Group::Thunder),
        99 => ("Thunderstorms With Hail", Group::Thunder),
        _ => ("Unknown", Group::Cloudy),
    };
    let icon = match group {
        Group::Clear if is_day => "weather-clear-day",
        Group::Clear => "weather-clear-night",
        Group::FewClouds if is_day => "weather-few-clouds-day",
        Group::FewClouds => "weather-few-clouds-night",
        Group::Cloudy if is_day => "weather-cloudy-day",
        Group::Cloudy => "weather-cloudy-night",
        Group::Overcast => "weather-overcast",
        Group::Fog => "weather-fog",
        Group::Drizzle => "weather-drizzle",
        Group::Rain => "weather-rain",
        Group::Snow if is_day => "weather-snow",
        Group::Snow => "weather-snow",
        Group::Thunder => "weather-thunder",
    };
    let theme = match (group, is_day) {
        (Group::Clear, true) => Theme::ClearDay,
        (Group::Clear, false) => Theme::ClearNight,
        (Group::FewClouds, true) => Theme::CloudyDay,
        (Group::FewClouds, false) => Theme::CloudyNight,
        (Group::Cloudy | Group::Overcast, true) => Theme::CloudyDay,
        (Group::Cloudy | Group::Overcast, false) => Theme::CloudyNight,
        (Group::Fog, _) => Theme::Fog,
        (Group::Drizzle, true) => Theme::RainDay,
        (Group::Drizzle, false) => Theme::RainNight,
        (Group::Rain, true) => Theme::RainDay,
        (Group::Rain, false) => Theme::RainNight,
        (Group::Snow, true) => Theme::SnowDay,
        (Group::Snow, false) => Theme::SnowNight,
        (Group::Thunder, _) => Theme::Thunder,
    };
    CondInfo { text, icon, theme }
}

enum Group {
    Clear,
    FewClouds,
    Cloudy,
    Overcast,
    Fog,
    Drizzle,
    Rain,
    Snow,
    Thunder,
}

pub fn icon_resource(code: u16, is_day: bool) -> String {
    format!(
        "/com/github/marcvernet/Weather/icons/{}.svg",
        describe(code, is_day).icon
    )
}

// ---------------------------------------------------------------------------
// HTTP calls (blocking; run via glib::spawn_blocking_local)
// ---------------------------------------------------------------------------

const BASE: &str = "https://api.open-meteo.com";

pub type ApiResult<T> = Result<T, Box<dyn std::error::Error + Send + Sync>>;

pub(crate) fn agent() -> ureq::Agent {
    ureq::AgentBuilder::new()
        .timeout_connect(std::time::Duration::from_secs(15))
        .timeout_read(std::time::Duration::from_secs(20))
        .build()
}

/// How long to wait before retry attempt number `attempt` (one-based), or
/// `None` when it is time to let the error through: two quiet retries, at
/// half a second and a second, then stop — a retry loop the user can feel
/// is just a slower failure. A server that says `Retry-After` is obeyed
/// (it knows about its queue in ways we cannot), but capped at twenty
/// seconds: an app must never hang on a stranger's header.
pub(crate) fn retry_wait(retry_after: Option<u64>, attempt: u32) -> Option<std::time::Duration> {
    if attempt >= 3 {
        return None;
    }
    Some(match retry_after {
        Some(s) => std::time::Duration::from_secs(s.min(20)),
        None => std::time::Duration::from_millis(500u64 << (attempt - 1)),
    })
}

/// `GET` a JSON body, retrying the failures worth retrying: the transport
/// ones (a train's wifi comes back) and the server's own 429s and 5xx.
/// Every other status is an answer, not a hiccup — hammering a 404 is
/// hooliganism. This runs on the fetch thread, so the sleeping is free.
fn get_json<T: serde::de::DeserializeOwned>(agent: &ureq::Agent, url: &str) -> ApiResult<T> {
    let mut attempt = 1u32;
    loop {
        match agent.get(url).call() {
            Ok(r) => return Ok(r.into_json::<T>()?),
            Err(e) => {
                let wait = match &e {
                    ureq::Error::Status(code, resp) => match *code {
                        429 | 500..=599 => retry_wait(
                            resp.header("Retry-After")
                                .and_then(|v| v.trim().parse::<u64>().ok()),
                            attempt,
                        ),
                        _ => None,
                    },
                    ureq::Error::Transport(_) => retry_wait(None, attempt),
                };
                match wait {
                    Some(w) => {
                        std::thread::sleep(w);
                        attempt += 1;
                    }
                    None => return Err(e.into()),
                }
            }
        }
    }
}

pub fn fetch_forecast(lat: f64, lon: f64, unit: &str) -> ApiResult<Forecast> {
    let temp_unit = if unit == "fahrenheit" { "fahrenheit" } else { "celsius" };
    let wind_unit = if unit == "fahrenheit" { "mph" } else { "kmh" };
    let url = format!(
        "{BASE}/v1/forecast?latitude={lat}&longitude={lon}\
         &current=temperature_2m,relative_humidity_2m,apparent_temperature,is_day,precipitation,weather_code,cloud_cover,pressure_msl,wind_speed_10m,wind_direction_10m,wind_gusts_10m,dew_point_2m\
         &hourly=temperature_2m,precipitation_probability,weather_code,is_day,uv_index,visibility,pressure_msl,precipitation,wind_speed_10m,wind_direction_10m,wind_gusts_10m,freezing_level_height,relative_humidity_2m,apparent_temperature,dew_point_2m\
         &daily=weather_code,temperature_2m_max,temperature_2m_min,sunrise,sunset,uv_index_max,precipitation_probability_max,precipitation_sum,wind_speed_10m_max,wind_gusts_10m_max,wind_direction_10m_dominant,moonrise,moonset,moon_phase,sunshine_duration,daylight_duration,precipitation_hours\
         &minutely_15=precipitation,weather_code&forecast_minutely_15=20&past_minutely_15=0\
         &timezone=auto&forecast_days=16&forecast_hours=25&past_days=1&temperature_unit={temp_unit}&wind_speed_unit={wind_unit}&visibility_unit=m&precipitation_unit=mm"
    );
    let mut fc = get_json::<Forecast>(&agent(), &url)?;

    // past_days=1 prepends yesterday to every daily array; capture the
    // comparison value, then trim all daily series back so index 0 is today.
    let today = fc.current.time.get(0..10).unwrap_or_default().to_string();
    if let Some(off) = fc.daily.time.iter().position(|t| t == &today) {
        if off > 0 {
            fc.yesterday_max = fc.daily.temperature_2m_max.get(off - 1).copied();
            trim_daily_front(&mut fc.daily, off);
        }
    }

    // Air quality lives on its own endpoint; failure must not sink the
    // whole load, so it is best-effort.
    let aqi_url = format!(
        "https://air-quality-api.open-meteo.com/v1/air-quality?latitude={lat}&longitude={lon}\
         &current=european_aqi,pm2_5,pm10,ozone,nitrogen_dioxide&hourly=european_aqi&timezone=auto"
    );
    fc.aqi = agent()
        .get(&aqi_url)
        .call()
        .ok()
        .and_then(|r| r.into_json::<Aqi>().ok());

    Ok(fc)
}

/// Drop the first `n` elements from every daily series.
fn trim_daily_front(d: &mut Daily, n: usize) {
    if n == 0 {
        return;
    }
    macro_rules! tr {
        ($($f:ident),* $(,)?) => { $( if d.$f.len() >= n { d.$f.drain(0..n); } )* };
    }
    tr!(
        time,
        weather_code,
        temperature_2m_max,
        temperature_2m_min,
        sunrise,
        sunset,
        uv_index_max,
        precipitation_probability_max,
        precipitation_sum,
        wind_speed_10m_max,
        wind_gusts_10m_max,
        wind_direction_10m_dominant,
        moonrise,
        moonset,
        moon_phase,
        sunshine_duration,
        daylight_duration,
        precipitation_hours,
    );
}

// ---------------------------------------------------------------------------
// The disk cache: yesterday's truth beats no truth
// ---------------------------------------------------------------------------

/// A forecast with the minute it was read, so a cold start can tell the
/// reader how old the sky on screen actually is.
#[derive(Serialize, Deserialize)]
struct Saved {
    saved_at: i64,
    forecast: Forecast,
}

fn cache_dir() -> std::path::PathBuf {
    if let Ok(d) = std::env::var("WEATHER_TEST_CACHE_DIR") {
        return std::path::PathBuf::from(d);
    }
    glib::user_cache_dir().join("com.github.marcvernet.Weather")
}

/// One cache file per city *and unit*: fahrenheit numbers are no good to a
/// celsius screen. Coordinates round to about a hundred metres, so a city
/// nudged a few pixels by geocoding still finds its own file.
pub fn cache_key(lat: f64, lon: f64, unit: &str) -> String {
    format!(
        "{:.3},{:.3}.{}",
        lat,
        lon,
        if unit == "fahrenheit" { "f" } else { "c" }
    )
}

/// Write today's forecast to the disk before the screen: the next bad
/// connection starts from here. Best-effort in both directions — a weather
/// app must never fail *because* its cache failed.
pub fn save_forecast(key: &str, fc: &Forecast) {
    let dir = cache_dir();
    let _ = std::fs::create_dir_all(&dir);
    let saved_at = chrono::Utc::now().timestamp();
    if let Ok(json) = serde_json::to_string(&Saved { saved_at, forecast: fc.clone() }) {
        let _ = std::fs::write(dir.join(format!("{key}.json")), json);
    }
}

/// The last good forecast for a key, with the instant it was fetched.
/// Unreadable, unparseable and empty files are absence, not failure.
pub fn load_forecast(key: &str) -> Option<(i64, Forecast)> {
    let raw = std::fs::read_to_string(cache_dir().join(format!("{key}.json"))).ok()?;
    let sv: Saved = serde_json::from_str(&raw).ok()?;
    if sv.forecast.current.time.is_empty() {
        return None; // not a forecast at all; refuse to render it
    }
    Some((sv.saved_at, sv.forecast))
}

pub fn search_places(query: &str) -> ApiResult<Vec<PlaceResult>> {
    if query.trim().is_empty() {
        return Ok(vec![]);
    }
    let url = format!(
        "https://geocoding-api.open-meteo.com/v1/search?name={}&count=8&language=en&format=json",
        urlencode(query)
    );
    #[derive(Deserialize)]
    struct Resp {
        #[serde(default)]
        results: Vec<PlaceResult>,
    }
    Ok(agent().get(&url).call()?.into_json::<Resp>()?.results)
}
/// IP-based coarse geolocation (no permissions required).
pub fn detect_my_location() -> Option<Location> {
    #[derive(Deserialize)]
    struct IpResp {
        success: Option<bool>,
        latitude: Option<f64>,
        longitude: Option<f64>,
        city: Option<String>,
        country: Option<String>,
    }
    let resp = agent()
        .get("https://ipwho.is/")
        .call()
        .ok()?
        .into_json::<IpResp>()
        .ok()?;
    if resp.success != Some(true) {
        return None;
    }
    let lat = resp.latitude?;
    let lon = resp.longitude?;
    Some(Location {
        id: "home".into(),
        name: resp.city.unwrap_or_else(|| "My Location".into()),
        admin: None,
        country: resp.country,
        latitude: lat,
        longitude: lon,
        is_home: true,
    })
}

fn urlencode(s: &str) -> String {
    let mut out = String::new();
    for b in s.as_bytes() {
        match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => {
                out.push(*b as char)
            }
            _ => out.push_str(&format!("%{b:02X}")),
        }
    }
    out
}

// ---------------------------------------------------------------------------
// Small formatting helpers
// ---------------------------------------------------------------------------

pub fn parse_naive(s: &str) -> Option<chrono::NaiveDateTime> {
    chrono::NaiveDateTime::parse_from_str(s, "%Y-%m-%dT%H:%M").ok()
}

/// Minutes on the city's own clock, in the same space as `iso_minutes`:
/// Open-Meteo's times arrive as naive local strings, so the wall clock made
/// local by the forecast's own offset is what they can be compared with.
/// (The offset is added before the division — some zones are not whole hours.)
pub fn city_minutes(utc_offset_seconds: i64) -> i64 {
    (chrono::Utc::now().timestamp() + utc_offset_seconds).div_euclid(60)
}

pub fn fmt_hour(s: &str) -> String {
    match parse_naive(s) {
        Some(dt) => format!("{}", dt.format("%l %p")).trim().to_string(),
        None => s.to_string(),
    }
}

pub fn fmt_clock(s: &str) -> String {
    match parse_naive(s) {
        Some(dt) => format!("{}", dt.format("%l:%M %p")).trim().to_string(),
        None => s.to_string(),
    }
}

pub fn fmt_weekday(s: &str) -> Option<String> {
    chrono::NaiveDate::parse_from_str(s, "%Y-%m-%d")
        .ok()
        .map(|d| format!("{}", d.format("%a")))
}

/// ISO local timestamp → minutes since epoch, for cross-day comparisons.
pub fn iso_minutes(s: &str) -> Option<i64> {
    let dt = parse_naive(s)?;
    Some(dt.and_utc().timestamp() / 60)
}

/// Absolute temperature → display colour (input in °C): frozen violet through
/// cold blue, mild green, warm yellow, hot orange to burning red, interpolated
/// piecewise between anchor points on an Apple-like scale.
pub fn temp_color(temp_c: f64) -> (f64, f64, f64) {
    const STOPS: [(f64, (f64, f64, f64)); 7] = [
        (-25.0, (0.45, 0.40, 0.80)),
        (-5.0, (0.40, 0.58, 0.95)),
        (5.0, (0.45, 0.80, 0.95)),
        (12.0, (0.55, 0.85, 0.62)),
        (20.0, (0.98, 0.86, 0.40)),
        (28.0, (0.98, 0.62, 0.30)),
        (38.0, (0.94, 0.30, 0.28)),
    ];
    let t = temp_c.clamp(-25.0, 38.0);
    if t <= STOPS[0].0 {
        return STOPS[0].1;
    }
    for w in STOPS.windows(2) {
        if t <= w[1].0 {
            let f = (t - w[0].0) / (w[1].0 - w[0].0);
            let (a, b) = (w[0].1, w[1].1);
            return (
                a.0 + (b.0 - a.0) * f,
                a.1 + (b.1 - a.1) * f,
                a.2 + (b.2 - a.2) * f,
            );
        }
    }
    STOPS[STOPS.len() - 1].1
}

pub fn compass(deg: f64) -> &'static str {    const DIRS: [&str; 16] = [
        "N", "NNE", "NE", "ENE", "E", "ESE", "SE", "SSE", "S", "SSW", "SW", "WSW", "W", "WNW",
        "NW", "NNW",
    ];
    let idx = (((deg % 360.0) + 360.0) % 360.0 / 22.5).round() as usize % 16;
    DIRS[idx]
}

/// Magnus-formula dew point, same unit as input temperature.
pub fn dew_point(temp: f64, humidity: f64) -> f64 {
    let (a, b) = (17.625, 243.04);
    let t_c = temp;
    let rh = humidity.clamp(1.0, 100.0);
    let gamma = (rh / 100.0).ln() + a * t_c / (b + t_c);
    b * gamma / (a - gamma)
}

pub fn uv_label(uv: f64) -> (&'static str, &'static str) {
    match uv {
        ..=2.0 => ("Low", "pill-low"),
        ..=5.0 => ("Moderate", "pill-moderate"),
        ..=7.0 => ("High", "pill-high"),
        ..=10.0 => ("Very High", "pill-veryhigh"),
        _ => ("Extreme", "pill-extreme"),
    }
}

// ---------------------------------------------------------------------------
// Tests: the sky must agree with what the data says is falling.
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;

    /// The city clock and Open-Meteo's naive local strings are the same
    /// space: a minute written out from the wall clock reads back as itself.
    #[test]
    fn the_city_clock_reads_like_the_forecasts_times() {
        for offset in [0i64, 3600, -18000, 19800 /* +05:45, not a whole hour */] {
            let secs = chrono::Utc::now().timestamp() + offset;
            let local = chrono::DateTime::from_timestamp(secs, 0).unwrap();
            let written = local.format("%Y-%m-%dT%H:%M").to_string();
            let claimed = iso_minutes(&written).unwrap();
            let measured = city_minutes(offset);
            assert!(
                (claimed - measured).abs() <= 1,
                "{written} at offset {offset}: {claimed} vs {measured}"
            );
        }
    }

    /// A response shaped like Open-Meteo's, carrying only what the sky logic
    /// reads. Rows are at 13:00 / 14:00 / 15:00 and 13:00 / 13:15 / 13:30.
    fn forecast(
        current_code: u16,
        temp: f64,
        current_mm: f64,
        hourly_codes: &[u16],
        hourly_mm: &[f64],
        prob: &[f64],
        minutely_mm: &[f64],
        minutely_codes: &[u16],
    ) -> Forecast {
        let v = serde_json::json!({
            "current": {
                "time": "2026-11-27T13:00",
                "temperature_2m": temp,
                "relative_humidity_2m": 90.0,
                "apparent_temperature": temp,
                "is_day": 1,
                "weather_code": current_code,
                "cloud_cover": 100.0,
                "pressure_msl": 1000.0,
                "wind_speed_10m": 8.0,
                "wind_direction_10m": 220.0,
                "precipitation": current_mm
            },
            "hourly": {
                "time": ["2026-11-27T13:00", "2026-11-27T14:00", "2026-11-27T15:00"],
                "weather_code": hourly_codes,
                "precipitation": hourly_mm,
                "precipitation_probability": prob
            },
            "minutely_15": {
                "time": ["2026-11-27T13:00", "2026-11-27T13:15", "2026-11-27T13:30"],
                "precipitation": minutely_mm,
                "weather_code": minutely_codes
            }
        });
        serde_json::from_value(v).expect("fixture should match Forecast")
    }

    #[test]
    fn dry_conditions_keep_a_dry_sky() {
        let fc = forecast(
            3, 2.0, 0.0,
            &[3, 3, 3], &[0.0, 0.0, 0.0], &[30.0, 20.0, 10.0],
            &[0.0, 0.0, 0.0], &[3, 3, 3],
        );
        let (theme, _) = sky_theme(&fc, Theme::CloudyDay);
        assert_eq!(theme, Theme::CloudyDay, "no water anywhere means no rain");
    }

    /// The Swansea case this logic exists for: the current row says
    /// "overcast" while the hour ahead carries 0.1 mm of drizzle.
    #[test]
    fn drizzle_the_current_code_missed_still_falls() {
        let fc = forecast(
            3, 2.1, 0.0,
            &[3, 51, 3], &[0.0, 0.1, 0.0], &[32.0, 19.0, 6.0],
            &[0.0, 0.0, 0.0], &[3, 3, 3],
        );
        let (theme, intensity) = sky_theme(&fc, Theme::CloudyDay);
        assert_eq!(theme, Theme::RainDay, "drizzle in the hourly rows should fall");
        assert!((0.1..0.6).contains(&intensity), "drizzle should be light: {intensity}");
    }

    #[test]
    fn rain_in_the_next_minutes_shows_rain() {
        let fc = forecast(
            3, 4.0, 0.0,
            &[3, 3, 3], &[0.0, 0.0, 0.0], &[10.0, 10.0, 10.0],
            &[0.4, 0.4, 0.0], &[61, 61, 3],
        );
        let (theme, _) = sky_theme(&fc, Theme::CloudyDay);
        assert_eq!(theme, Theme::RainDay, "the 15-minute series is the soonest signal");
    }

    #[test]
    fn freezing_rain_is_snow() {
        let fc = forecast(
            3, -1.0, 0.2,
            &[3, 3, 3], &[0.0, 0.0, 0.0], &[0.0, 0.0, 0.0],
            &[0.0, 0.0, 0.0], &[3, 3, 3],
        );
        let (theme, _) = sky_theme(&fc, Theme::CloudyDay);
        assert_eq!(theme, Theme::SnowDay, "0.2 mm at -1 °C is snow, not rain");
    }

    #[test]
    fn heavy_rain_falls_harder_than_drizzle() {
        let wet = forecast(
            63, 9.0, 1.6,
            &[63, 63, 63], &[1.6, 1.6, 1.6], &[90.0, 90.0, 90.0],
            &[0.0, 0.0, 0.0], &[0, 0, 0],
        );
        let light = forecast(
            51, 6.0, 0.05,
            &[51, 51, 51], &[0.05, 0.05, 0.05], &[40.0, 40.0, 40.0],
            &[0.0, 0.0, 0.0], &[0, 0, 0],
        );
        let (_, heavy_i) = sky_theme(&wet, Theme::CloudyDay);
        let (_, light_i) = sky_theme(&light, Theme::CloudyDay);
        assert!(heavy_i > 0.85, "1.6 mm/h should read as hard rain: {heavy_i}");
        assert!(light_i < 0.5, "0.05 mm/h should read as a drizzle: {light_i}");
    }

    /// A location the model says is dry must never fall back to a wet theme
    /// just because the probability row is noisy.
    #[test]
    fn a_lone_probability_does_not_make_rain() {
        let fc = forecast(
            0, 12.0, 0.0,
            &[0, 1, 1], &[0.0, 0.0, 0.0], &[80.0, 10.0, 5.0],
            &[0.0, 0.0, 0.0], &[0, 0, 0],
        );
        let (theme, _) = sky_theme(&fc, Theme::ClearDay);
        assert_eq!(
            theme, Theme::ClearDay,
            "a lone high chance over a clear sky is not rain"
        );
    }

    /// The retry schedule: two quiet tries, then the error surfaces; a
    /// server's own advice is obeyed but never to excess.
    #[test]
    fn the_retry_backs_off_then_gives_up() {
        assert_eq!(retry_wait(None, 1).map(|d| d.as_millis()), Some(500));
        assert_eq!(retry_wait(None, 2).map(|d| d.as_millis()), Some(1000));
        assert_eq!(
            retry_wait(None, 3),
            None,
            "a retry the user can feel is just a slower failure"
        );
        assert_eq!(retry_wait(Some(7), 1).map(|d| d.as_secs()), Some(7));
        assert_eq!(
            retry_wait(Some(600), 2).map(|d| d.as_secs()),
            Some(20),
            "Retry-After is obeyed, not worshipped"
        );
    }

    fn sample_forecast() -> Forecast {
        Forecast {
            current: Current {
                time: "2026-11-29T15:00".into(),
                temperature_2m: 7.5,
                relative_humidity_2m: 80.0,
                apparent_temperature: 5.0,
                is_day: 1,
                weather_code: 61,
                cloud_cover: 90.0,
                pressure_msl: 1012.0,
                wind_speed_10m: 12.0,
                wind_direction_10m: 240.0,
                wind_gusts_10m: None,
                dew_point_2m: 4.0,
                precipitation: 0.1,
            },
            hourly: Hourly::default(),
            daily: Daily::default(),
            minutely_15: Minutely15::default(),
            utc_offset_seconds: 3600,
            aqi: None,
            yesterday_max: None,
        }
    }

    /// The disk remembers a good forecast across the process boundary,
    /// keeps celsius and fahrenheit apart, and treats a corrupt file as
    /// simply never having been written.
    #[test]
    fn the_disk_cache_remembers_and_forgets() {
        std::env::set_var("WEATHER_TEST_CACHE_DIR", "/tmp/opencode/weather-cache-test");
        let _ = std::fs::remove_dir_all("/tmp/opencode/weather-cache-test");
        let key = cache_key(46.2044, 6.1432, "celsius");
        assert!(load_forecast(&key).is_none(), "nothing written yet");

        save_forecast(&key, &sample_forecast());
        let (at, got) = load_forecast(&key).expect("round trip");
        assert!(at > 0, "the minute it was read is kept");
        assert_eq!(got.current.temperature_2m, 7.5);
        assert_eq!(got.current.time, "2026-11-29T15:00");

        // another unit is another file — old fahrenheit never paints a
        // celsius screen
        assert!(load_forecast(&cache_key(46.2044, 6.1432, "fahrenheit")).is_none());

        // and a corrupt file is absence, not failure
        std::fs::write(
            "/tmp/opencode/weather-cache-test/9.999,9.999.c.json",
            "{not json at all",
        )
        .unwrap();
        assert!(load_forecast("9.999,9.999.c").is_none());
    }
}

