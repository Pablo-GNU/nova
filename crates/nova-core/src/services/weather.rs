use std::{collections::VecDeque, sync::Arc, time::Duration};
use chrono::{Datelike, NaiveDate, NaiveDateTime, Timelike};
use http_body_util::{BodyExt, Empty};
use hyper::body::Bytes;
use hyper_util::rt::TokioIo;
use serde_json::{json, Value};
use tokio_rustls::{rustls, TlsConnector};

#[derive(Debug, PartialEq, Eq)]
pub(crate) enum WeatherError { Invalid, NotFound, Unavailable }
impl std::fmt::Display for WeatherError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self { Self::Invalid => "invalid weather request", Self::NotFound => "place not found", Self::Unavailable => "weather unavailable" })
    }
}
#[derive(Clone)]
pub(crate) struct Weather {
    config: Arc<rustls::ClientConfig>,
    cache: Arc<tokio::sync::Mutex<VecDeque<(String, Value)>>>,
    #[cfg(test)] address: Option<std::net::SocketAddr>,
    #[cfg(test)] timeout: Duration,
}
struct Driver(tokio::task::JoinHandle<()>);
impl Drop for Driver { fn drop(&mut self) { self.0.abort(); } }
impl Weather {
    pub(crate) fn new() -> Result<Self, WeatherError> {
        let provider = rustls::crypto::ring::default_provider();
        let roots = rustls::RootCertStore::from_iter(webpki_roots::TLS_SERVER_ROOTS.iter().cloned());
        let config = rustls::ClientConfig::builder_with_provider(Arc::new(provider))
            .with_safe_default_protocol_versions().map_err(|_| WeatherError::Unavailable)?
            .with_root_certificates(roots).with_no_client_auth();
        Ok(Self { config: Arc::new(config), cache: Arc::new(tokio::sync::Mutex::new(VecDeque::new())),
            #[cfg(test)] address: None, #[cfg(test)] timeout: Duration::from_secs(5) })
    }
    #[cfg(test)] fn local(address: std::net::SocketAddr) -> Self {
        let mut weather = Self::new().unwrap(); weather.address = Some(address); weather
    }
    pub(crate) async fn report(&self, place: &str, days: u8) -> Result<Value, WeatherError> {
        let (place, name) = validate_place(place)?;
        if !(1..=7).contains(&days) { return Err(WeatherError::Invalid); }
        #[cfg(test)] let timeout = self.timeout;
        #[cfg(not(test))] let timeout = Duration::from_secs(5);
        tokio::time::timeout(timeout, self.report_inner(place, name, days)).await.map_err(|_| WeatherError::Unavailable)?
    }
    pub(crate) async fn time_zone(&self, place: &str) -> Result<Option<chrono_tz::Tz>, WeatherError> {
        let (place, name) = validate_place(place)?;
        #[cfg(test)] let timeout = self.timeout;
        #[cfg(not(test))] let timeout = Duration::from_secs(5);
        let geo = match tokio::time::timeout(timeout, self.geocode(place, name)).await.map_err(|_| WeatherError::Unavailable)? {
            Ok(geo) => geo,
            Err(WeatherError::NotFound) => return Ok(None),
            Err(error) => return Err(error),
        };
        Ok(geo.get("timezone").and_then(Value::as_str).and_then(|s| super::time_zone::parse(s).ok()))
    }
    async fn geocode(&self, place: &str, name: &str) -> Result<Value, WeatherError> {
        let cached = { self.cache.lock().await.iter().find(|(key, _)| key == place).map(|(_, value)| value.clone()) };
        let geo = {
            if let Some(value) = cached { value } else {
                let path = format!("/v1/search?name={}&count=10&language=es&format=json", encode(name));
                let response = self.get("geocoding-api.open-meteo.com", &path).await?;
                let results = match response.get("results") { None => return Err(WeatherError::NotFound), Some(v) => v.as_array().ok_or(WeatherError::Unavailable)? };
                let first = results.first().ok_or(WeatherError::NotFound)?;
                let qualifiers: Vec<_> = place.split(',').skip(1).map(str::trim).filter(|s| !s.is_empty()).map(fold).collect();
                let mut selected = first;
                let mut best = 0;
                for result in results {
                    let score = qualifiers.iter().filter(|q| ["country", "country_code", "admin1"].iter().any(|key| result.get(key).and_then(Value::as_str).is_some_and(|s| fold(s) == **q))).count();
                    if score > best { best = score; selected = result; }
                }
                let selected = selected.clone();
                let mut cache = self.cache.lock().await;
                if !cache.iter().any(|(key, _)| key == place) {
                    if cache.len() == 32 { cache.pop_front(); }
                    cache.push_back((place.to_owned(), selected.clone()));
                }
                selected
            }
        };
        Ok(geo)
    }
    async fn report_inner(&self, place: &str, name: &str, days: u8) -> Result<Value, WeatherError> {
        let geo = self.geocode(place, name).await?;
        let latitude = number(&geo, "latitude")?; let longitude = number(&geo, "longitude")?;
        if !(-90.0..=90.0).contains(&latitude) || !(-180.0..=180.0).contains(&longitude) { return Err(WeatherError::Unavailable); }
        let path = format!("/v1/forecast?latitude={latitude}&longitude={longitude}&timezone=auto&forecast_days={days}&current=temperature_2m,apparent_temperature,precipitation,weather_code,wind_speed_10m&hourly=temperature_2m,precipitation_probability&daily=weather_code,temperature_2m_max,temperature_2m_min,precipitation_sum,precipitation_probability_max");
        let forecast = self.get("api.open-meteo.com", &path).await?;
        build_report(&geo, &forecast, days)
    }
    async fn get(&self, host: &str, path: &str) -> Result<Value, WeatherError> {
        let request = hyper::Request::builder().method("GET").uri(path).header("host", host)
            .body(Empty::<Bytes>::new()).map_err(|_| WeatherError::Unavailable)?;
        #[cfg(test)] let address = self.address;
        #[cfg(not(test))] let address: Option<std::net::SocketAddr> = None;
        let stream = if let Some(address) = address { tokio::net::TcpStream::connect(address).await }
            else { tokio::net::TcpStream::connect((host, 443)).await }.map_err(|_| WeatherError::Unavailable)?;
        let (mut client, connection) = if address.is_some() {
            hyper::client::conn::http1::handshake(TokioIo::new(Box::new(stream) as Box<dyn Io>)).await
        } else {
            let name = rustls::pki_types::ServerName::try_from(host.to_owned()).map_err(|_| WeatherError::Unavailable)?;
            let tls = TlsConnector::from(self.config.clone()).connect(name, stream).await.map_err(|_| WeatherError::Unavailable)?;
            hyper::client::conn::http1::handshake(TokioIo::new(Box::new(tls) as Box<dyn Io>)).await
        }.map_err(|_| WeatherError::Unavailable)?;
        let _driver = Driver(tokio::spawn(async move { let _ = connection.await; }));
        let response = client.send_request(request).await.map_err(|_| WeatherError::Unavailable)?;
        if response.status() != hyper::StatusCode::OK { return Err(WeatherError::Unavailable); }
        let body = http_body_util::Limited::new(response.into_body(), 256 * 1024).collect().await.map_err(|_| WeatherError::Unavailable)?.to_bytes();
        serde_json::from_slice(&body).map_err(|_| WeatherError::Unavailable)
    }
}
fn validate_place(place: &str) -> Result<(&str, &str), WeatherError> {
    if place.chars().any(char::is_control) { return Err(WeatherError::Invalid); }
    let place = place.trim();
    if place.is_empty() || place.chars().count() > 100 { return Err(WeatherError::Invalid); }
    let name = place.split(',').next().unwrap_or("").trim();
    if name.is_empty() { return Err(WeatherError::Invalid); }
    Ok((place, name))
}
trait Io: tokio::io::AsyncRead + tokio::io::AsyncWrite + Unpin + Send {}
impl<T: tokio::io::AsyncRead + tokio::io::AsyncWrite + Unpin + Send> Io for T {}
fn encode(input: &str) -> String {
    let mut output = String::new();
    for b in input.bytes() { if b.is_ascii_alphanumeric() || b"-._~".contains(&b) { output.push(b as char); } else { output.push_str(&format!("%{b:02X}")); } } output
}
fn fold(input: &str) -> String {
    input.to_lowercase().chars().filter_map(|c| Some(match c {
        'á'|'à'|'ä'|'â'|'ã'|'å' => 'a', 'é'|'è'|'ë'|'ê' => 'e', 'í'|'ì'|'ï'|'î' => 'i',
        'ó'|'ò'|'ö'|'ô'|'õ' => 'o', 'ú'|'ù'|'ü'|'û' => 'u', 'ñ' => 'n', 'ç' => 'c',
        '\u{0300}'..='\u{036f}' => return None, other => other,
    })).collect()
}
fn number(v: &Value, key: &str) -> Result<f64, WeatherError> { v.get(key).and_then(Value::as_f64).filter(|n| n.is_finite()).ok_or(WeatherError::Unavailable) }
fn string<'a>(v: &'a Value, key: &str) -> Result<&'a str, WeatherError> { v.get(key).and_then(Value::as_str).ok_or(WeatherError::Unavailable) }
fn field<'a>(v: &'a Value, key: &str, i: usize) -> Result<&'a Value, WeatherError> { v.get(key).and_then(Value::as_array).and_then(|a| a.get(i)).ok_or(WeatherError::Unavailable) }
fn num_at(v: &Value, key: &str, i: usize) -> Result<f64, WeatherError> { field(v,key,i)?.as_f64().filter(|n| n.is_finite()).ok_or(WeatherError::Unavailable) }
fn optional_num_at(v: &Value, key: &str, i: usize) -> Option<f64> { field(v,key,i).ok()?.as_f64().filter(|n| n.is_finite()) }
fn sky(code: i64) -> &'static str { match code { 0=>"despejado", 1=>"mayormente despejado", 2=>"parcialmente nublado", 3=>"nublado", 45|48=>"niebla", 51..=57=>"llovizna", 61..=67=>"lluvia", 71..=77=>"nieve", 80..=82=>"chubascos", 85|86=>"chubascos de nieve", 95..=99=>"tormenta", _=>"desconocido" } }
fn build_report(geo: &Value, data: &Value, count: u8) -> Result<Value, WeatherError> {
    let current = data.get("current").ok_or(WeatherError::Unavailable)?;
    let now = NaiveDateTime::parse_from_str(string(current,"time")?, "%Y-%m-%dT%H:%M").map_err(|_| WeatherError::Unavailable)?;
    let current_code = current.get("weather_code").and_then(Value::as_i64).ok_or(WeatherError::Unavailable)?;
    let hourly = data.get("hourly").ok_or(WeatherError::Unavailable)?;
    let times = hourly.get("time").and_then(Value::as_array).ok_or(WeatherError::Unavailable)?;
    let mut hours = Vec::new();
    for hour in (now.hour()..24).step_by(3) {
        let t = now.date().and_hms_opt(hour,0,0).ok_or(WeatherError::Unavailable)?;
        let target = t.format("%Y-%m-%dT%H:%M").to_string();
        let Some(i) = times.iter().position(|v| v.as_str() == Some(&target)) else { continue };
        hours.push(json!({"time":t.format("%H:%M").to_string(),"temperature_c":optional_num_at(hourly,"temperature_2m",i),"rain_probability":optional_num_at(hourly,"precipitation_probability",i)}));
    }
    let daily = data.get("daily").ok_or(WeatherError::Unavailable)?;
    let mut days = Vec::new();
    let weekdays = ["lunes","martes","miércoles","jueves","viernes","sábado","domingo"];
    for i in 0..usize::from(count) {
        let date = field(daily,"time",i)?.as_str().ok_or(WeatherError::Unavailable)?;
        let parsed = NaiveDate::parse_from_str(date,"%Y-%m-%d").map_err(|_| WeatherError::Unavailable)?;
        let code = field(daily,"weather_code",i)?.as_i64().ok_or(WeatherError::Unavailable)?;
        days.push(json!({"date":date,"weekday":weekdays[parsed.weekday().num_days_from_monday() as usize],"min_c":num_at(daily,"temperature_2m_min",i)?,"max_c":num_at(daily,"temperature_2m_max",i)?,"rain_mm":optional_num_at(daily,"precipitation_sum",i),"rain_probability":optional_num_at(daily,"precipitation_probability_max",i),"sky":sky(code)}));
    }
    let mut result = json!({"place":{"name":string(geo,"name")?,"region":geo.get("admin1").and_then(Value::as_str).unwrap_or(""),"country":geo.get("country").and_then(Value::as_str).unwrap_or("")},
        "now":{"date":now.format("%Y-%m-%d").to_string(),"time":now.format("%H:%M").to_string(),"temperature_c":number(current,"temperature_2m")?,"feels_like_c":number(current,"apparent_temperature").ok(),"precipitation_mm":number(current,"precipitation").ok(),"wind_kmh":number(current,"wind_speed_10m").ok(),"sky":sky(current_code)},
        "today_hours":hours,"days":days,"source":"Open-Meteo"});
    while result.to_string().len() >= 2048 {
        if result["days"].as_array_mut().and_then(|days| days.pop()).is_none() { return Err(WeatherError::Unavailable); }
    }
    Ok(result)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{sync::{Arc, Mutex}, convert::Infallible};
    use http_body_util::Full;
    use hyper::{body::Bytes, service::service_fn};
    use hyper_util::rt::TokioIo;
    use serde_json::json;
    use tokio::net::TcpListener;

    fn forecast() -> Value {
        let times: Vec<_> = (0..24).map(|h| format!("2026-07-06T{h:02}:00")).collect();
        let dates: Vec<_> = (6..13).map(|d| format!("2026-07-{d:02}")).collect();
        json!({"current":{"time":"2026-07-06T10:15","temperature_2m":23,"apparent_temperature":24,"precipitation":0,"weather_code":2,"wind_speed_10m":10},
            "hourly":{"time":times,"temperature_2m":vec![23;24],"precipitation_probability":vec![10;24]},
            "daily":{"time":dates,"weather_code":vec![2;7],"temperature_2m_max":vec![25;7],"temperature_2m_min":vec![15;7],"precipitation_sum":vec![0;7],"precipitation_probability_max":vec![10;7]}})
    }
    async fn server(geo: String, forecast: String, status: u16) -> (Weather, Arc<Mutex<Vec<String>>>, tokio::task::JoinHandle<()>) {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let paths = Arc::new(Mutex::new(Vec::new()));
        let captured = paths.clone();
        let task = tokio::spawn(async move {
            loop {
                let Ok((stream,_)) = listener.accept().await else { break };
                let paths = captured.clone(); let geo = geo.clone(); let forecast = forecast.clone();
                tokio::spawn(async move {
                    let service = service_fn(move |request: hyper::Request<hyper::body::Incoming>| {
                        let path = request.uri().to_string(); paths.lock().unwrap().push(path.clone());
                        let body = if path.starts_with("/v1/search?") { geo.clone() } else { forecast.clone() };
                        async move { Ok::<_, Infallible>(hyper::Response::builder().status(status).body(Full::new(Bytes::from(body))).unwrap()) }
                    });
                    let _ = hyper::server::conn::http1::Builder::new().serve_connection(TokioIo::new(stream), service).await;
                });
            }
        });
        (Weather::local(address), paths, task)
    }
    fn geo() -> String { json!({"results":[{"name":"Villa Ejemplo","country":"Paisejemplo","country_code":"PE","admin1":"Región","latitude":1.0,"longitude":2.0},{"name":"Villa Ejemplo Dos","country":"Paíséjemplo","country_code":"PX","admin1":"Otra","latitude":3.0,"longitude":4.0}]}).to_string() }
    #[tokio::test]
    async fn weather_time_zone_geocoding() {
        let geo = json!({"results":[{"name":"Ejemplo","country":"Uno","timezone":"Europe/Madrid"},{"name":"Ejemplo","country":"Dos","timezone":"America/Mexico_City"},{"name":"Ejemplo","country":"Tres","timezone":"invalid"},{"name":"Ejemplo","country":"Cuatro"}]});
        let (w, paths, task) = server(geo.to_string(), forecast().to_string(), 200).await;
        assert_eq!(w.time_zone("Ejemplo, Dos").await.unwrap(), Some(chrono_tz::America::Mexico_City));
        assert_eq!(w.time_zone("Ejemplo, Tres").await.unwrap(), None);
        assert_eq!(w.time_zone("Ejemplo, Cuatro").await.unwrap(), None);
        assert_eq!(w.time_zone("\n").await.unwrap_err(), WeatherError::Invalid);
        assert!(paths.lock().unwrap().iter().all(|p| p.starts_with("/v1/search?")));
        task.abort();
    }
    #[tokio::test]
    async fn weather_multiple_qualifiers_rank_and_tie() {
        let places = json!({"results":[
            {"name":"Villa Ejemplo Uno","country":"Paisejemplo","country_code":"PE","admin1":"Otra","latitude":1,"longitude":2},
            {"name":"Villa Ejemplo Dos","country":"Paisejemplo","country_code":"PX","admin1":"Región","latitude":3,"longitude":4},
            {"name":"Villa Ejemplo Tres","country":"Paisejemplo","country_code":"PX","admin1":"Región","latitude":5,"longitude":6}
        ]});
        let (w, _, task) = server(places.to_string(), forecast().to_string(), 200).await;
        assert_eq!(w.report("Villa Ejemplo, región, Paisejemplo", 1).await.unwrap()["place"]["name"], "Villa Ejemplo Dos");
        assert_eq!(w.report("Villa Ejemplo, , px, REGIÓN", 1).await.unwrap()["place"]["name"], "Villa Ejemplo Dos");
        assert_eq!(w.report("Villa Ejemplo, desconocido, ausente", 1).await.unwrap()["place"]["name"], "Villa Ejemplo Uno");
        task.abort();
    }
    #[test]
    fn weather_optional_values_and_missing_hour() {
        let geo = json!({"name":"Villa Ejemplo"});
        let mut data = forecast();
        data["current"]["apparent_temperature"] = Value::Null;
        data["current"].as_object_mut().unwrap().remove("precipitation");
        data["current"]["wind_speed_10m"] = Value::Null;
        data["hourly"]["time"][10] = Value::Null;
        data["hourly"]["temperature_2m"][13] = Value::Null;
        data["hourly"].as_object_mut().unwrap().remove("precipitation_probability");
        data["daily"]["precipitation_sum"][0] = Value::Null;
        data["daily"].as_object_mut().unwrap().remove("precipitation_probability_max");
        let report = build_report(&geo, &data, 1).unwrap();
        for key in ["feels_like_c", "precipitation_mm", "wind_kmh"] { assert!(report["now"][key].is_null()); }
        assert_eq!(report["today_hours"].as_array().unwrap().len(), 4);
        assert_eq!(report["today_hours"][0]["time"], "13:00");
        assert!(report["today_hours"][0]["temperature_c"].is_null());
        assert!(report["today_hours"][0]["rain_probability"].is_null());
        assert!(report["days"][0]["rain_mm"].is_null());
        assert!(report["days"][0]["rain_probability"].is_null());
        for (section, key) in [("current", "time"), ("current", "temperature_2m"), ("current", "weather_code"), ("daily", "time"), ("daily", "weather_code"), ("daily", "temperature_2m_min"), ("daily", "temperature_2m_max")] {
            let mut invalid = forecast(); invalid[section].as_object_mut().unwrap().remove(key);
            assert_eq!(build_report(&geo, &invalid, 1).unwrap_err(), WeatherError::Unavailable, "{section}.{key}");
        }
    }
    #[test]
    fn weather_large_report_trims_last_days() {
        let geo = json!({"name":"Villa Ejemplo".repeat(7),"admin1":"Región".repeat(14),"country":"Paisejemplo".repeat(9)});
        let mut data = forecast();
        data["current"]["time"] = json!("2026-07-06T00:15");
        for key in ["temperature_2m", "apparent_temperature", "precipitation", "wind_speed_10m"] { data["current"][key] = json!(-123456789.12345678); }
        for key in ["temperature_2m", "precipitation_probability"] { data["hourly"][key] = json!(vec![-123456789.12345678; 24]); }
        for key in ["temperature_2m_min", "temperature_2m_max", "precipitation_sum", "precipitation_probability_max"] { data["daily"][key] = json!(vec![-123456789.12345678; 7]); }
        let report = build_report(&geo, &data, 7).unwrap();
        assert!(report.to_string().len() < 2048);
        assert_eq!(report["today_hours"].as_array().unwrap().len(), 8);
        let days = report["days"].as_array().unwrap();
        assert!(!days.is_empty() && days.len() < 7);
        for (i, day) in days.iter().enumerate() { assert_eq!(day["date"], format!("2026-07-{:02}", 6 + i)); }
    }
    #[test]
    fn weather_missing_optional_geocoding_fields() {
        let geo = json!({"name":"Villa Ejemplo","latitude":1.0,"longitude":2.0});
        let report = build_report(&geo, &forecast(), 1).unwrap();
        assert_eq!(report["place"], json!({"name":"Villa Ejemplo","region":"","country":""}));
    }
    #[tokio::test]
    async fn weather_happy_cache_encoding_and_size() {
        let (w, paths, task) = server(geo(), forecast().to_string(), 200).await;
        let result = w.report("Villa Ejemplo, región", 7).await.unwrap();
        assert_eq!(result["place"]["name"], "Villa Ejemplo");
        assert_eq!(result["now"]["sky"], "parcialmente nublado");
        assert_eq!(result["now"]["time"], "10:15");
        assert_eq!(result["days"][0]["weekday"], "lunes");
        assert_eq!(result["today_hours"][0]["time"], "10:00");
        assert!(result.to_string().len() < 2048);
        w.report("Villa Ejemplo, región", 1).await.unwrap();
        let paths = paths.lock().unwrap();
        assert_eq!(paths.iter().filter(|p| p.starts_with("/v1/search?")).count(), 1);
        assert!(paths[0].contains("name=Villa%20Ejemplo&"));
        assert!(paths[1].contains("latitude=1"));
        task.abort();
    }
    #[tokio::test]
    async fn weather_country_matching_and_fallback() {
        let (w, _, task) = server(geo(), forecast().to_string(), 200).await;
        assert_eq!(w.report("Villa Ejemplo, paiséjemplo", 1).await.unwrap()["place"]["name"], "Villa Ejemplo");
        assert_eq!(w.report("Villa Ejemplo, otra", 1).await.unwrap()["place"]["name"], "Villa Ejemplo Dos");
        assert_eq!(w.report("Villa Ejemplo, inexistente", 1).await.unwrap()["place"]["name"], "Villa Ejemplo");
        task.abort();
    }
    #[tokio::test]
    async fn weather_errors() {
        let (w, paths, task) = server("{}".into(), forecast().to_string(), 200).await;
        for (place, days) in [("",1), ("Villa\nEjemplo",1), ("\nVilla Ejemplo",1), ("Villa Ejemplo",0), ("Villa Ejemplo",8)] { assert_eq!(w.report(place, days).await.unwrap_err(), WeatherError::Invalid); }
        assert_eq!(w.report(&"x".repeat(101), 1).await.unwrap_err(), WeatherError::Invalid);
        assert!(paths.lock().unwrap().is_empty());
        assert_eq!(w.report("Villa Ejemplo", 1).await.unwrap_err(), WeatherError::NotFound);
        assert!(!WeatherError::NotFound.to_string().contains("Villa Ejemplo")); task.abort();
        for (body, status) in [("bad".to_owned(),200), ("{}".to_owned(),302), ("x".repeat(256*1024+1),200)] {
            let (w, _, task) = server(body, forecast().to_string(), status).await;
            assert_eq!(w.report("Villa Ejemplo",1).await.unwrap_err(), WeatherError::Unavailable); task.abort();
        }
    }
    #[tokio::test]
    async fn weather_timeout() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let mut w = Weather::local(listener.local_addr().unwrap());
        w.timeout = std::time::Duration::from_millis(30);
        assert_eq!(w.report("Villa Ejemplo",1).await.unwrap_err(), WeatherError::Unavailable);
    }
}
