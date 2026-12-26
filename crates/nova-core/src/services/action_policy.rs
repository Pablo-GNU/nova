#[derive(Debug, PartialEq, Eq)]
pub enum Decision {
    Read,
    Everyday,
    Hold,
}
pub(crate) fn guard_home_assistant_mcp(url: &str, home_assistant: Option<&str>) -> bool {
    use crate::services::secret_store::Destination;
    let origin = Destination::of_url(url).ok();
    let trusted = home_assistant.and_then(|s| Destination::parse(s).ok());
    let path = url.split_once("://").and_then(|(_, rest)| rest.find('/').map(|i| &rest[i..])).unwrap_or("").split(['?', '#']).next().unwrap_or("");
    (origin.is_some() && origin == trusted) || path == "/api/mcp" || path.starts_with("/api/mcp/") || path.starts_with("/mcp_server/")
}

pub fn classify_home_assistant_tool(name: &str, args: &serde_json::Value) -> Decision {
    use serde_json::Value;
    let name = if let Some((integration, tool)) = name.split_once("__") {
        if !matches!((integration, tool),
            ("homeassistant", "GetLiveContext") | ("todo", "get_items" | "HassListAddItem" | "HassListCompleteItem" | "HassListRemoveItem") |
            ("llm", "GetDateTime") | ("assist_satellite", "HassBroadcast") |
            ("intent", "HassTurnOn" | "HassTurnOff" | "HassCancelAllTimers" | "HassGetState" | "HassTimerStatus" | "HassStartTimer" | "HassIncreaseTimer" | "HassDecreaseTimer" | "HassPauseTimer" | "HassUnpauseTimer" | "HassCancelTimer") |
            ("media_player", "HassMediaUnpause" | "HassMediaPause" | "HassMediaNext" | "HassMediaPrevious" | "HassSetVolume" | "HassSetVolumeRelative" | "HassMediaPlayerMute" | "HassMediaPlayerUnmute" | "HassMediaSearchAndPlay") |
            ("light", "HassLightSet") | ("climate", "HassClimateSetTemperature") | ("shopping_list", "HassShoppingListAddItem") | ("weather", "HassGetWeather")) { return Decision::Hold; }
        if (integration, tool) == ("todo", "get_items") { "todo_get_items" } else { tool }
    } else { name };
    if matches!(name, "GetLiveContext" | "GetDateTime" | "todo_get_items" | "calendar_get_events" | "HassGetState" | "HassGetWeather" | "HassGetCurrentTime" | "HassGetCurrentDate" | "HassTimerStatus") { return Decision::Read; }
    let Some(args) = args.as_object() else { return Decision::Hold; };
    let safe_string = |value: &Value| value.as_str().is_some_and(|s| !s.is_empty() && s.chars().count() <= 200 && !s.chars().any(char::is_control) && !s.contains("{{") && !s.contains("{%"));
    let allowed: &[&str] = match name {
        "HassTurnOn" | "HassTurnOff" => &["name", "area", "floor", "domain"],
        "HassLightSet" => &["name", "area", "floor", "domain", "brightness", "color", "temperature"],
        "HassMediaPause" | "HassMediaUnpause" | "HassMediaNext" | "HassMediaPrevious" => &["name", "area", "floor", "domain", "device_class"],
        "HassMediaPlayerMute" | "HassMediaPlayerUnmute" => &["name", "area", "floor", "domain", "device_class", "is_volume_muted"],
        "HassSetVolumeRelative" => &["name", "area", "floor", "domain", "device_class", "volume_step"],
        "HassSetVolume" => &["name", "area", "floor", "domain", "device_class", "volume_level"],
        "HassMediaSearchAndPlay" => &["name", "area", "floor", "domain", "device_class", "search_query", "media_class"],
        "HassClimateSetTemperature" => &["name", "area", "floor", "temperature"],
        "HassListAddItem" | "HassShoppingListAddItem" => &["item", "name"],
        "HassStartTimer" | "HassIncreaseTimer" | "HassDecreaseTimer" | "HassPauseTimer" | "HassUnpauseTimer" | "HassCancelTimer" => &["name", "hours", "minutes", "seconds"],
        _ => return Decision::Hold,
    };
    let valid_domain = |value: &Value, accepted: &[&str]| match value {
        Value::String(s) => accepted.contains(&s.as_str()),
        Value::Array(values) => (1..=5).contains(&values.len()) && values.iter().all(|v| v.as_str().is_some_and(|s| accepted.contains(&s))),
        _ => false,
    };
    if matches!(name, "HassTurnOn" | "HassTurnOff") && !args.get("domain").is_some_and(|v| valid_domain(v, &["light", "scene", "media_player"])) { return Decision::Hold; }
    if name == "HassSetVolumeRelative" && !args.contains_key("volume_step") || matches!(name, "HassSetVolume") && !args.contains_key("volume_level") || name == "HassClimateSetTemperature" && !args.contains_key("temperature") || matches!(name, "HassListAddItem" | "HassShoppingListAddItem") && !args.contains_key("item") || name == "HassMediaSearchAndPlay" && (!args.contains_key("search_query") || !args.contains_key("media_class")) { return Decision::Hold; }
    for (key, value) in args {
        if !allowed.contains(&key.as_str()) { return Decision::Hold; }
        let valid = match key.as_str() {
            "domain" if matches!(name, "HassTurnOn" | "HassTurnOff") => valid_domain(value, &["light", "scene", "media_player"]),
            "domain" if name == "HassLightSet" => valid_domain(value, &["light"]),
            "domain" => valid_domain(value, &["media_player"]),
            "device_class" => valid_domain(value, &["tv", "speaker", "receiver"]),
            "volume_step" => value.as_i64().is_some_and(|n| (-100..=100).contains(&n)) || value.as_str().is_some_and(|s| matches!(s, "up" | "down")),
            "is_volume_muted" => value.is_boolean(),
            "brightness" | "volume_level" => value.as_f64().is_some_and(|n| (0.0..=100.0).contains(&n)),
            "temperature" if name == "HassClimateSetTemperature" => value.as_f64().is_some_and(|n| (5.0..=30.0).contains(&n)),
            "temperature" | "hours" | "minutes" | "seconds" => value.as_u64().is_some_and(|n| n <= 86400),
            "media_class" => value.as_str().is_some_and(|s| ["music", "playlist", "album", "artist", "track", "radio", "podcast", "AMAZON_MUSIC", "SPOTIFY", "TUNEIN"].contains(&s)),
            _ => safe_string(value),
        };
        if !valid { return Decision::Hold; }
    }
    Decision::Everyday
}

#[derive(Debug, PartialEq, Eq)]
pub enum Check {
    CoverDeviceClass,
}
#[derive(Debug)]
pub struct Verdict {
    pub decision: Decision,
    pub summary: String,
    pub checks: Vec<Check>,
}
/// Classifies the request only; callers must enforce all checks and secret rules.
pub fn classify_http(
    method: &str,
    url: &str,
    body: Option<&[u8]>,
    home_assistant: Option<&str>,
    headers: &[&str],
) -> Verdict {
    use crate::services::secret_store::Destination;
    let origin = Destination::of_url(url).ok();
    let path = url.split_once("://").and_then(|(_, rest)| {
        let i = rest.find(['/', '?', '#'])?;
        rest[i..].starts_with('/').then_some(&rest[i..])
    });
    let clean_path = path.map(|s| s.split('?').next().unwrap_or(""));
    let summary = match (origin.as_ref(), clean_path) {
        (Some(host), Some(path))
            if path.len() <= 80 && known_notice_path(path) && path.split('/').all(safe_segment) =>
        {
            format!(
                "Enviar una orden {} a {}{}",
                if !method.is_empty() && method.bytes().all(|c| c.is_ascii_uppercase()) {
                    method
                } else {
                    "HTTP"
                },
                host,
                path
            )
        }
        (Some(host), _) => format!("Enviar una orden HTTP a una dirección de {host}"),
        _ => "Enviar una petición HTTP".to_owned(),
    };
    let trusted = home_assistant.and_then(|s| Destination::parse(s).ok());
    let summary = if origin.is_some() && origin == trusted {
        let notice_path = if matches!(method, "GET" | "HEAD") { path } else { clean_path };
        plain_ha_summary(method, notice_path, body).unwrap_or(summary)
    } else if let Some(host) = origin.as_ref() {
        match method {
            "POST" | "PUT" | "PATCH" => format!("Enviar datos a {host}"),
            "DELETE" => format!("Borrar algo en {host}"),
            _ => summary,
        }
    } else {
        summary
    };
    let verdict = |decision, checks| Verdict {
        decision,
        summary: summary.clone(),
        checks,
    };
    if origin.is_none()
        || url.contains('#')
        || url.contains('\\')
        || url.chars().any(|c| c.is_control())
        || headers.iter().any(|h| {
            [
                "x-http-method-override",
                "x-method-override",
                "x-http-method",
            ]
            .iter()
            .any(|name| h.eq_ignore_ascii_case(name))
        })
    {
        return verdict(Decision::Hold, vec![]);
    }
    if matches!(method, "GET" | "HEAD") {
        if body.is_some() {
            return verdict(Decision::Hold, vec![]);
        }
        if trusted.is_some() && origin == trusted && !safe_ha_read(path) {
            return verdict(Decision::Hold, vec![]);
        }
        return verdict(Decision::Read, vec![]);
    }
    if method != "POST" || origin.is_none() || origin != trusted {
        return verdict(Decision::Hold, vec![]);
    }
    let Some(path) = path else {
        return verdict(Decision::Hold, vec![]);
    };
    if path == "/api/config/core/check_config" && body.is_none_or(|b| b.is_empty()) {
        return verdict(Decision::Read, vec![]);
    }
    if path == "/api/template" {
        let valid = body.and_then(parse_object).is_some_and(|obj| {
            obj.len() <= 2
                && obj.get("template").and_then(|v| v.as_str())
                    .is_some_and(|s| s.len() <= 32 * 1024)
                && obj.keys().all(|key| key == "template" || key == "variables")
                && obj.get("variables").is_none_or(|v| v.is_object())
        });
        return verdict(if valid { Decision::Read } else { Decision::Hold }, vec![]);
    }
    let Some(rest) = path.strip_prefix("/api/services/") else {
        return verdict(Decision::Hold, vec![]);
    };
    let Some((domain, service)) = rest.split_once('/') else {
        return verdict(Decision::Hold, vec![]);
    };
    if !domain
        .bytes()
        .chain(service.bytes())
        .all(|c| c.is_ascii_lowercase() || c == b'_')
        || domain.is_empty()
        || service.is_empty()
    {
        return verdict(Decision::Hold, vec![]);
    }
    let keys: &[&str] = match (domain, service) {
        ("light", "turn_on") => &[
            "brightness",
            "brightness_pct",
            "color_name",
            "rgb_color",
            "color_temp_kelvin",
            "transition",
        ],
        ("light", "turn_off" | "toggle") => &["transition"],
        ("scene", "turn_on") => &["transition"],
        (
            "media_player",
            "turn_on"
            | "turn_off"
            | "volume_up"
            | "volume_down"
            | "media_play"
            | "media_pause"
            | "media_play_pause"
            | "media_stop"
            | "media_next_track"
            | "media_previous_track",
        ) => &[],
        ("media_player", "volume_set") => &["volume_level"],
        ("media_player", "volume_mute") => &["is_volume_muted"],
        ("media_player", "select_source") => &["source"],
        ("media_player", "shuffle_set") => &["shuffle"],
        ("media_player", "repeat_set") => &["repeat"],
        ("media_player", "play_media") => &["media_content_type", "media_content_id"],
        (
            "cover",
            "open_cover" | "close_cover" | "stop_cover" | "open_cover_tilt" | "close_cover_tilt"
            | "stop_cover_tilt",
        ) => &[],
        ("cover", "set_cover_position") => &["position"],
        ("cover", "set_cover_tilt_position") => &["tilt_position"],
        ("climate", "set_temperature") => &["temperature"],
        ("climate", "set_hvac_mode") => &["hvac_mode"],
        ("climate", "set_fan_mode") => &["fan_mode"],
        ("climate", "set_preset_mode") => &["preset_mode"],
        ("climate", "turn_on" | "turn_off") => &[],
        ("shopping_list", "add_item") => &["name"],
        ("todo", "add_item") => &["item", "description", "due_date", "due_datetime"],
        _ => return verdict(Decision::Hold, vec![]),
    };
    let Some(bytes) = body.filter(|b| b.len() < 16 * 1024) else {
        return verdict(Decision::Hold, vec![]);
    };
    if bytes.windows(2).any(|w| w == b"{{" || w == b"{%") {
        return verdict(Decision::Hold, vec![]);
    }
    let Some(obj) = parse_object(bytes) else {
        return verdict(Decision::Hold, vec![]);
    };
    fn contains_template(v: &serde_json::Value) -> bool {
        match v {
            serde_json::Value::String(s) => s.contains("{{") || s.contains("{%"),
            serde_json::Value::Array(a) => a.iter().any(contains_template),
            serde_json::Value::Object(_) => true,
            _ => false,
        }
    }
    if obj.iter().any(|(k, v)| {
        (k != "entity_id" && !keys.contains(&k.as_str()))
            || contains_template(v)
            || v.as_array()
                .is_some_and(|a| a.iter().any(|v| v.is_array() || v.is_object()))
    }) {
        return verdict(Decision::Hold, vec![]);
    }
    let valid_entity = |v: &serde_json::Value| {
        v.as_str().is_some_and(|s| {
            s.strip_prefix(domain)
                .and_then(|s| s.strip_prefix('.'))
                .is_some_and(|id| {
                    !id.is_empty()
                        && id
                            .bytes()
                            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == b'_')
                })
        })
    };
    match obj.get("entity_id") {
        Some(v) if valid_entity(v) => (),
        Some(serde_json::Value::Array(a))
            if (1..=20).contains(&a.len()) && a.iter().all(valid_entity) =>
        {
            ()
        }
        None if domain == "shopping_list" => (),
        _ => return verdict(Decision::Hold, vec![]),
    }
    if obj
        .iter()
        .any(|(key, value)| key != "entity_id" && !valid_data(key, value))
    {
        return verdict(Decision::Hold, vec![]);
    }
    let required: &[&str] = match (domain, service) {
        ("media_player", "volume_set") => &["volume_level"],
        ("media_player", "volume_mute") => &["is_volume_muted"],
        ("media_player", "select_source") => &["source"],
        ("media_player", "shuffle_set") => &["shuffle"],
        ("media_player", "repeat_set") => &["repeat"],
        ("media_player", "play_media") => &["media_content_type", "media_content_id"],
        ("cover", "set_cover_position") => &["position"],
        ("cover", "set_cover_tilt_position") => &["tilt_position"],
        ("climate", "set_temperature") => &["temperature"],
        ("climate", "set_hvac_mode") => &["hvac_mode"],
        ("climate", "set_fan_mode") => &["fan_mode"],
        ("climate", "set_preset_mode") => &["preset_mode"],
        ("shopping_list", "add_item") => &["name"],
        ("todo", "add_item") => &["item"],
        _ => &[],
    };
    if required.iter().any(|key| !obj.contains_key(*key)) {
        return verdict(Decision::Hold, vec![]);
    }
    if domain == "media_player"
        && service == "play_media"
        && !obj
            .get("media_content_type")
            .and_then(|v| v.as_str())
            .is_some_and(|s| {
                [
                    "music",
                    "playlist",
                    "album",
                    "artist",
                    "track",
                    "radio",
                    "podcast",
                    "AMAZON_MUSIC",
                    "SPOTIFY",
                    "TUNEIN",
                ]
                .contains(&s)
            })
    {
        return verdict(Decision::Hold, vec![]);
    }
    verdict(
        Decision::Everyday,
        if domain == "cover" {
            vec![Check::CoverDeviceClass]
        } else {
            vec![]
        },
    )
}

fn valid_data(key: &str, value: &serde_json::Value) -> bool {
    let number = |lo, hi| value.as_f64().is_some_and(|v| (lo..=hi).contains(&v));
    let string = || {
        value.as_str().is_some_and(|s| {
            !s.is_empty() && s.chars().count() <= 200 && !s.chars().any(char::is_control)
        })
    };
    match key {
        "brightness" => value.as_u64().is_some_and(|v| v <= 255),
        "brightness_pct" | "position" | "tilt_position" => number(0.0, 100.0),
        "volume_level" => number(0.0, 1.0),
        "temperature" => number(5.0, 30.0),
        "transition" => number(0.0, 300.0),
        "color_temp_kelvin" => number(1000.0, 12000.0),
        "is_volume_muted" | "shuffle" => value.is_boolean(),
        "rgb_color" => value.as_array().is_some_and(|a| {
            a.len() == 3 && a.iter().all(|v| v.as_u64().is_some_and(|n| n <= 255))
        }),
        "hvac_mode" => value.as_str().is_some_and(|s| {
            [
                "off",
                "heat",
                "cool",
                "heat_cool",
                "auto",
                "dry",
                "fan_only",
            ]
            .contains(&s)
        }),
        "repeat" => value
            .as_str()
            .is_some_and(|s| ["off", "one", "all"].contains(&s)),
        "color_name" | "source" | "media_content_type" | "media_content_id" | "fan_mode"
        | "preset_mode" | "name" | "item" | "description" | "due_date" | "due_datetime" => string(),
        _ => false,
    }
}

fn safe_ha_read(path: Option<&str>) -> bool {
    let Some(path) = path else {
        return false;
    };
    let (path, query) = path
        .split_once('?')
        .map_or((path, None), |(p, q)| (p, Some(q)));
    if path.contains('%') || path.contains("//") || path.contains("..") {
        return false;
    }
    let prefix = |p: &str| path == p || path.strip_prefix(p).is_some_and(|s| s.starts_with('/'));
    let queryable =
        prefix("/api/history/period") || prefix("/api/logbook") || prefix("/api/calendars");
    if query.is_some() && !queryable {
        return false;
    }
    queryable
        || matches!(
            path,
            "/api/" | "/api/config" | "/api/states" | "/api/services" | "/api/events"
        )
        || path.strip_prefix("/api/states/").is_some_and(|entity| {
            !entity.is_empty()
                && !entity.contains('/')
                && entity
                    .bytes()
                    .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == b'_' || c == b'.')
        })
}

pub(crate) fn known_notice_path(path: &str) -> bool {
    matches!(
        path,
        "/api/" | "/api/config" | "/api/states" | "/api/services" | "/api/events"
    ) || path
        .strip_prefix("/api/services/")
        .and_then(|s| s.split_once('/'))
        .is_some_and(|(domain, service)| {
            [
                "automation",
                "script",
                "switch",
                "lock",
                "cover",
                "alarm_control_panel",
                "light",
                "scene",
                "media_player",
                "climate",
                "shopping_list",
                "todo",
            ]
            .contains(&domain)
                && [
                    "turn_on",
                    "turn_off",
                    "toggle",
                    "unlock",
                    "lock",
                    "open_cover",
                    "close_cover",
                    "play_media",
                    "volume_set",
                    "set_temperature",
                    "add_item",
                ]
                .contains(&service)
        })
}

pub(crate) fn safe_segment(segment: &str) -> bool {
    if segment.len() > 24
        || !segment
            .bytes()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || b"_-".contains(&c))
    {
        return false;
    }
    let digits = segment.bytes().filter(u8::is_ascii_digit).count();
    !(segment.len() >= 12 && (digits >= 4 || segment.bytes().all(|c| c.is_ascii_hexdigit())))
}

fn plain_ha_summary(method: &str, path: Option<&str>, body: Option<&[u8]>) -> Option<String> {
    let path = path?;
    if matches!(method, "GET" | "HEAD") {
        if !safe_ha_read(Some(path)) {
            return None;
        }
        let path = path.split('?').next().unwrap_or("");
        let path = if path.len() <= 80 && path.split('/').all(safe_segment) {
            path
        } else {
            "ruta"
        };
        return Some(format!("Consultar algo en Home Assistant ({path})"));
    }
    if let Some(id) = path.strip_prefix("/api/config/automation/config/") {
        if !id.is_empty() && safe_segment(id) {
            match method {
                "DELETE" => return Some("Borrar una automatización".into()),
                "POST" => return Some("Modificar una automatización".into()),
                _ => (),
            }
        }
    }
    if let Some((domain, service)) = path.strip_prefix("/api/services/")
        .and_then(|rest| rest.split_once('/'))
    {
        if !domain.is_empty() && !service.is_empty()
            && safe_segment(domain) && safe_segment(service)
        {
            let entity = body.and_then(parse_object).and_then(|obj| {
                if ["area_id", "device_id", "floor_id", "label_id", "target"]
                    .iter().any(|key| obj.contains_key(*key))
                {
                    return None;
                }
                let entity = obj.get("entity_id")?.as_str()?;
                let id = entity.strip_prefix(domain)?.strip_prefix('.')?;
                (!id.is_empty() && safe_segment(id)).then(|| id.to_owned())
            });
            if let Some(id) = entity {
                let prefix = match (domain, service) {
                    ("lock", "unlock") => Some("Abrir la cerradura"),
                    ("lock", "lock") => Some("Cerrar la cerradura"),
                    ("alarm_control_panel", "alarm_disarm") => Some("Desactivar la alarma"),
                    ("alarm_control_panel", "alarm_arm_away" | "alarm_arm_home"
                        | "alarm_arm_night" | "alarm_arm_vacation") => {
                        Some("Activar la alarma")
                    }
                    ("script", "turn_on") => Some("Ejecutar el guion"),
                    ("script", "turn_off") => Some("Parar el guion"),
                    ("automation", "turn_on") => Some("Activar la automatización"),
                    ("automation", "turn_off") => Some("Desactivar la automatización"),
                    ("switch", "turn_on") => Some("Encender el interruptor"),
                    ("switch", "turn_off") => Some("Apagar el interruptor"),
                    ("switch", "toggle") => Some("Cambiar el interruptor"),
                    ("cover", "open_cover") => Some("Abrir"),
                    ("cover", "close_cover") => Some("Cerrar"),
                    _ => None,
                };
                if let Some(prefix) = prefix {
                    return Some(format!("{prefix} «{id}»"));
                }
            }
            match (domain, service) {
                ("homeassistant", "restart") => return Some("Reiniciar Home Assistant".into()),
                ("homeassistant", "stop") => return Some("Parar Home Assistant".into()),
                _ => return Some(format!("Usar «{domain}.{service}» en Home Assistant")),
            }
        }
    }
    if path.len() <= 80 && path.split('/').all(safe_segment) {
        Some(format!("Cambiar algo en Home Assistant ({path})"))
    } else {
        Some("Cambiar algo en Home Assistant (ruta)".into())
    }
}

fn parse_object(bytes: &[u8]) -> Option<std::collections::BTreeMap<String, serde_json::Value>> {
    use serde::de::{Deserialize, Deserializer, MapAccess, Visitor};
    struct Object;
    impl<'de> Visitor<'de> for Object {
        type Value = std::collections::BTreeMap<String, serde_json::Value>;
        fn expecting(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
            f.write_str("an object without duplicate keys")
        }
        fn visit_map<M: MapAccess<'de>>(self, mut map: M) -> Result<Self::Value, M::Error> {
            let mut out = Self::Value::new();
            while let Some((key, value)) = map.next_entry::<String, serde_json::Value>()? {
                if out.insert(key, value).is_some() {
                    return Err(serde::de::Error::custom("duplicate key"));
                }
            }
            Ok(out)
        }
    }
    struct Unique(std::collections::BTreeMap<String, serde_json::Value>);
    impl<'de> Deserialize<'de> for Unique {
        fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
            d.deserialize_map(Object).map(Unique)
        }
    }
    serde_json::from_slice::<Unique>(bytes).ok().map(|u| u.0)
}

#[cfg(test)]
mod tests {
    use super::*;
    fn classify_http(
        method: &str,
        url: &str,
        body: Option<&[u8]>,
        home_assistant: Option<&str>,
    ) -> Verdict {
        super::classify_http(method, url, body, home_assistant, &[])
    }
    const HA: &str = "https://ha.example.test";
    fn classify(path: &str, body: &str) -> Verdict {
        classify_http(
            "POST",
            &format!("{HA}{path}"),
            Some(body.as_bytes()),
            Some(HA),
        )
    }
    #[test]
    fn reviewer_held_read_and_alarm_titles() {
        for method in ["GET", "HEAD"] {
            for path in ["/api/webhook/run", "/api/states?bad=1"] {
                let v = classify_http(method, &format!("{HA}{path}"), None, Some(HA));
                assert_eq!(v.decision, Decision::Hold);
                assert!(!v.summary.starts_with("Consultar"), "{}", v.summary);
            }
            let v = classify_http(method, &format!("{HA}/api/states"), Some(b"x"), Some(HA));
            assert!(v.summary.starts_with("Consultar"));
        }
        for service in ["alarm_arm_away", "alarm_arm_home", "alarm_arm_night",
            "alarm_arm_vacation"] {
            let path = format!("/api/services/alarm_control_panel/{service}");
            assert_eq!(classify(&path, r#"{"entity_id":"alarm_control_panel.x"}"#).summary,
                "Activar la alarma «x»");
        }
        let path = "/api/services/alarm_control_panel/alarm_arm_custom_bypass";
        assert_eq!(classify(path, r#"{"entity_id":"alarm_control_panel.x"}"#).summary,
            "Usar «alarm_control_panel.alarm_arm_custom_bypass» en Home Assistant");
    }

    #[test]
    fn action_policy_plain_held_titles() {
        for (path, body, expected) in [
            ("/api/services/lock/unlock", r#"{"entity_id":"lock.x"}"#,
                "Abrir la cerradura «x»"),
            ("/api/services/alarm_control_panel/alarm_arm_away",
                r#"{"entity_id":"alarm_control_panel.x"}"#, "Activar la alarma «x»"),
            ("/api/services/script/turn_on", r#"{"entity_id":"script.x"}"#,
                "Ejecutar el guion «x»"),
            ("/api/services/switch/toggle", r#"{"entity_id":"switch.x"}"#,
                "Cambiar el interruptor «x»"),
            ("/api/services/homeassistant/restart", "{}", "Reiniciar Home Assistant"),
            ("/api/services/custom/do_it", "{}", "Usar «custom.do_it» en Home Assistant"),
            ("/api/config/automation/config/x", "{}", "Modificar una automatización"),
            ("/other", "{}", "Cambiar algo en Home Assistant (/other)"),
        ] {
            assert_eq!(classify(path, body).summary, expected, "{path}");
        }
        assert_eq!(classify_http("DELETE", &format!("{HA}/api/config/automation/config/x"),
            None, Some(HA)).summary, "Borrar una automatización");
        assert_eq!(classify_http("POST", "https://other.example.test/path", None, Some(HA))
            .summary, "Enviar datos a https://other.example.test:443");
        assert_eq!(classify("/api/services/automation/turn_off",
            r#"{"entity_id":"automation.x"}"#).summary, "Desactivar la automatización «x»");
    }

    #[test]
    fn action_policy_accurate_held_titles() {
        for (domain, service, expected) in [
            ("script", "turn_on", "Ejecutar el guion «x»"),
            ("script", "x", "Usar «script.x» en Home Assistant"),
            ("script", "turn_off", "Parar el guion «x»"),
            ("script", "reload", "Usar «script.reload» en Home Assistant"),
            ("alarm_control_panel", "alarm_disarm", "Desactivar la alarma «x»"),
            ("alarm_control_panel", "alarm_arm_home", "Activar la alarma «x»"),
            ("alarm_control_panel", "alarm_trigger", "Usar «alarm_control_panel.alarm_trigger» en Home Assistant"),
            ("automation", "turn_off", "Desactivar la automatización «x»"),
        ] {
            let path = format!("/api/services/{domain}/{service}");
            let body = format!(r#"{{"entity_id":"{domain}.x"}}"#);
            assert_eq!(classify(&path, &body).summary, expected, "{path}");
        }
        for domain in ["script", "alarm_control_panel", "automation", "lock"] {
            let service = match domain {
                "script" => "turn_on",
                "alarm_control_panel" => "alarm_disarm",
                "automation" => "turn_off",
                _ => "unlock",
            };
            let path = format!("/api/services/{domain}/{service}");
            for target in ["area_id", "device_id", "floor_id", "label_id", "target"] {
                let body = format!(r#"{{"entity_id":"{domain}.x","{target}":"y"}}"#);
                assert_eq!(
                    classify(&path, &body).summary,
                    format!("Usar «{domain}.{service}» en Home Assistant"),
                    "{body}"
                );
            }
            let body = format!(r#"{{"entity_id":["{domain}.x"]}}"#);
            assert_eq!(
                classify(&path, &body).summary,
                format!("Usar «{domain}.{service}» en Home Assistant")
            );
        }
        for method in ["GET", "HEAD"] {
            let verdict = classify_http(method, &format!("{HA}/other"), None, Some(HA));
            assert_eq!(verdict.decision, Decision::Hold);
            assert_eq!(verdict.summary,
                "Enviar una orden HTTP a una dirección de https://ha.example.test:443");
        }
        assert_eq!(
            classify("/api/services/automation/turn_on", r#"{"entity_id":"automation.x"}"#)
                .summary,
            "Activar la automatización «x»"
        );
    }

    #[test]
    fn action_policy_post_read_endpoints() {
        let template = r#"{"template":"{{ states.media_player }}","variables":{}}"#;
        assert_eq!(classify("/api/template", template).decision, Decision::Read);
        assert_eq!(classify("/api/config/core/check_config", "").decision, Decision::Read);
        for path in [
            "/api/template?x=1", "/api//template", "/api/%74emplate", "/api/./template",
            "/api/events/x", "/api/states/light.x", "/api/services/lock/unlock",
            "/api/intent/handle", "/api/config/x",
        ] {
            assert_eq!(classify(path, template).decision, Decision::Hold, "{path}");
        }
        for body in ["{}", r#"{"template":1}"#, r#"{"template":"x","extra":1}"#,
            r#"{"template":"x","variables":[]}"#, r#"{"template":"x","template":"y"}"#] {
            assert_eq!(classify("/api/template", body).decision, Decision::Hold, "{body}");
        }
        let large = format!(r#"{{"template":"{}"}}"#, "x".repeat(32 * 1024 + 1));
        assert_eq!(classify("/api/template", &large).decision, Decision::Hold);
        let boundary = format!(r#"{{"template":"{}"}}"#, "x".repeat(32 * 1024));
        assert_eq!(classify("/api/template", &boundary).decision, Decision::Read);
        assert_eq!(classify("/api/config/core/check_config", "{}").decision, Decision::Hold);
        assert_eq!(classify_http("POST", "https://other.example.test/api/template",
            Some(template.as_bytes()), Some(HA)).decision, Decision::Hold);
        assert_eq!(classify("/api/services/light/turn_on", r#"{"entity_id":"light.x"}"#)
            .decision, Decision::Everyday);
    }

    #[test]
    fn action_policy_home_assistant_mcp_origin_and_paths() {
        for url in ["https://example.com/api/mcp", "https://example.com/api/mcp/foo", "https://example.com/mcp_server/foo"] { assert!(guard_home_assistant_mcp(url, None), "{url}"); }
        assert!(!guard_home_assistant_mcp("https://example.com/api/mcp-other", None));
        assert!(guard_home_assistant_mcp("https://EXAMPLE.com:443/other", Some("https://example.com")));
        assert!(!guard_home_assistant_mcp("https://example.com/other", Some("https://elsewhere.com")));
    }

    #[test]
    fn action_policy_real_connector_names() {
        use serde_json::json;
        for (name, args, expected) in [
            ("homeassistant__GetLiveContext", json!({"name":"lamp","domain":"light","area":"room"}), Decision::Read),
            ("todo__get_items", json!({"todo_list":"list","status":"needs_action"}), Decision::Read),
            ("llm__GetDateTime", json!({}), Decision::Read),
            ("todo__HassListAddItem", json!({"item":"milk","name":"list"}), Decision::Everyday),
            ("todo__HassListCompleteItem", json!({"item":"milk"}), Decision::Hold),
            ("todo__HassListRemoveItem", json!({"item":"milk"}), Decision::Hold),
            ("intent__HassTurnOn", json!({"name":"lamp","domain":"light"}), Decision::Everyday),
            ("intent__HassTurnOff", json!({"domain":"scene"}), Decision::Everyday),
            ("assist_satellite__HassBroadcast", json!({"message":"hello"}), Decision::Hold),
            ("intent__HassCancelAllTimers", json!({"area":"room"}), Decision::Hold),
            ("media_player__HassMediaUnpause", json!({"device_class":"tv"}), Decision::Everyday),
            ("media_player__HassMediaPause", json!({"device_class":["speaker","receiver"]}), Decision::Everyday),
            ("media_player__HassMediaNext", json!({}), Decision::Everyday),
            ("media_player__HassMediaPrevious", json!({}), Decision::Everyday),
            ("media_player__HassSetVolume", json!({"volume_level":50}), Decision::Everyday),
            ("media_player__HassSetVolumeRelative", json!({"volume_step":"up"}), Decision::Everyday),
            ("media_player__HassMediaPlayerMute", json!({"is_volume_muted":true}), Decision::Everyday),
            ("media_player__HassMediaPlayerUnmute", json!({"is_volume_muted":false}), Decision::Everyday),
            ("light__HassLightSet", json!({}), Decision::Everyday),
            ("climate__HassClimateSetTemperature", json!({"temperature":20}), Decision::Everyday),
            ("media_player__HassMediaSearchAndPlay", json!({"search_query":"song","media_class":"music"}), Decision::Everyday),
            ("shopping_list__HassShoppingListAddItem", json!({"item":"milk"}), Decision::Everyday),
            ("weather__HassGetWeather", json!({}), Decision::Read),
            ("intent__HassGetState", json!({}), Decision::Read),
            ("intent__HassTimerStatus", json!({}), Decision::Read),
            ("intent__HassStartTimer", json!({}), Decision::Everyday),
            ("intent__HassIncreaseTimer", json!({}), Decision::Everyday),
            ("intent__HassDecreaseTimer", json!({}), Decision::Everyday),
            ("intent__HassPauseTimer", json!({}), Decision::Everyday),
            ("intent__HassUnpauseTimer", json!({}), Decision::Everyday),
            ("intent__HassCancelTimer", json!({}), Decision::Everyday),
        ] { assert_eq!(classify_home_assistant_tool(name, &args), expected, "{name}"); }
        for name in ["script__x", "evil__HassTurnOn", "intent__intent__HassTurnOff", "Intent__HassTurnOff", "script__HassGetState"] {
            assert_eq!(classify_home_assistant_tool(name, &json!({"domain":"light"})), Decision::Hold, "{name}");
        }
        for args in [json!({}), json!({"domain":"automation"}), json!({"domain":"cover"}), json!({"domain":"light","device_class":"tv"})] {
            for name in ["intent__HassTurnOn", "intent__HassTurnOff"] { assert_eq!(classify_home_assistant_tool(name, &args), Decision::Hold, "{name} {args}"); }
        }
        for value in [json!(-100), json!(100), json!("up"), json!("down")] { assert_eq!(classify_home_assistant_tool("media_player__HassSetVolumeRelative", &json!({"volume_step":value})), Decision::Everyday); }
        for args in [json!({}), json!({"volume_step":-101}), json!({"volume_step":101}), json!({"volume_step":1.5}), json!({"volume_step":"left"})] { assert_eq!(classify_home_assistant_tool("media_player__HassSetVolumeRelative", &args), Decision::Hold); }
        for args in [json!({"device_class":"cover"}), json!({"device_class":["tv","cover"]}), json!({"is_volume_muted":"true"})] { assert_eq!(classify_home_assistant_tool("media_player__HassMediaPlayerMute", &args), Decision::Hold); }
    }

    #[test]
    fn action_policy_home_assistant_mcp_tools_are_default_deny() {
        use serde_json::json;
        assert_eq!(super::classify_home_assistant_tool("HassTurnOff", &json!({"name":"volume limit"})), Decision::Hold);
        assert_eq!(super::classify_home_assistant_tool("HassTurnOff", &json!({"domain":"light", "name":"lamp"})), Decision::Everyday);
        assert_eq!(super::classify_home_assistant_tool("HassTurnOn", &json!({"domain":["light","automation"]})), Decision::Hold);
        assert_eq!(super::classify_home_assistant_tool("HassSetPosition", &json!({})), Decision::Hold);
        assert_eq!(super::classify_home_assistant_tool("HassGetState", &json!({})), Decision::Read);
        assert_eq!(super::classify_home_assistant_tool("HassSetVolume", &json!({"volume_level":101})), Decision::Hold);
        assert_eq!(super::classify_home_assistant_tool("HassSetVolume", &json!({"volume_level":100})), Decision::Everyday);
        assert_eq!(
            super::classify_home_assistant_tool("HassSetVolume", &json!({"volume_level":90})),
            Decision::Everyday
        );
        assert_eq!(super::classify_home_assistant_tool("HassStartTimer", &json!({"conversation_command":"unlock"})), Decision::Hold);
        assert_eq!(super::classify_home_assistant_tool("HassLightSet", &json!({"name":"{{ dangerous }}"})), Decision::Hold);
    }

    #[test]
    fn action_policy_examples_and_escapes() {
        for (path, body) in [
            (
                "/api/services/light/turn_on",
                r#"{"entity_id":"light.lamp"}"#,
            ),
            (
                "/api/services/scene/turn_on",
                r#"{"entity_id":"scene.evening"}"#,
            ),
            (
                "/api/services/media_player/play_media",
                r#"{"entity_id":"media_player.speaker","media_content_type":"music","media_content_id":"album"}"#,
            ),
            (
                "/api/services/climate/set_temperature",
                r#"{"entity_id":"climate.room","temperature":20}"#,
            ),
            (
                "/api/services/shopping_list/add_item",
                r#"{"name":"bread"}"#,
            ),
            (
                "/api/services/todo/add_item",
                r#"{"entity_id":"todo.list","item":"bread"}"#,
            ),
        ] {
            assert_eq!(classify(path, body).decision, Decision::Everyday, "{path}");
        }
        for (path, body) in [
            (
                "/api/services/automation/turn_off",
                r#"{"entity_id":"automation.limit"}"#,
            ),
            (
                "/api/services/switch/turn_off",
                r#"{"entity_id":"switch.x"}"#,
            ),
            (
                "/api/services/script/turn_on",
                r#"{"entity_id":"script.x"}"#,
            ),
            (
                "/api/services/homeassistant/turn_off",
                r#"{"entity_id":"light.x"}"#,
            ),
            (
                "/api/services/input_boolean/turn_off",
                r#"{"entity_id":"input_boolean.x"}"#,
            ),
            ("/api/services/lock/unlock", r#"{"entity_id":"lock.x"}"#),
            (
                "/api/services/alarm_control_panel/turn_off",
                r#"{"entity_id":"alarm_control_panel.x"}"#,
            ),
            (
                "/api/services/light/turn_off",
                r#"{"entity_id":"automation.x"}"#,
            ),
            (
                "/api/services/light/turn_off",
                r#"{"entity_id":["light.x","automation.x"]}"#,
            ),
            ("/api/services/light/turn_off", r#"{"entity_id":"all"}"#),
            (
                "/api/services/light/turn_off",
                r#"{"entity_id":"light.x","area_id":"x"}"#,
            ),
            (
                "/api/services/media_player/play_media",
                r#"{"entity_id":"media_player.x","media_content_type":"custom"}"#,
            ),
            ("/api/states/light.x", r#"{}"#),
            ("/api/config/x", r#"{}"#),
            (
                "/api/services/light/turn_on/../../automation/turn_off",
                r#"{}"#,
            ),
            ("/api/services/light/%2e", r#"{}"#),
            ("/api/services/Light/turn_on", r#"{}"#),
            (
                "/api/services/light/turn_on?return_response",
                r#"{"entity_id":"light.x"}"#,
            ),
            ("/api/services/light/turn_on", "entity_id=light.x"),
            ("/api/services/light/turn_on", r#"{} {}"#),
            (
                "/api/services/light/turn_on",
                r#"{"entity_id":"light.x","entity_id":"light.y"}"#,
            ),
            (
                "/api/services/climate/set_temperature",
                r#"{"entity_id":"climate.x","temperature":45}"#,
            ),
        ] {
            assert_eq!(
                classify(path, body).decision,
                Decision::Hold,
                "{path}: {body}"
            );
        }
        assert_eq!(
            classify("/api/services/light/turn_on", &" ".repeat(17 * 1024)).decision,
            Decision::Hold
        );
        assert_eq!(
            classify(
                "/api/services/media_player/volume_set",
                r#"{"entity_id":"media_player.speaker","volume_level":0.9}"#,
            ).decision,
            Decision::Everyday
        );
        let cover = classify(
            "/api/services/cover/open_cover",
            r#"{"entity_id":"cover.garage"}"#,
        );
        assert_eq!(cover.decision, Decision::Everyday);
        assert!(cover.checks.contains(&Check::CoverDeviceClass));
        for method in ["PUT", "DELETE"] {
            assert_eq!(
                classify_http(
                    method,
                    "https://ha.example.test/api/services/light/turn_on",
                    Some(br#"{"entity_id":"light.x"}"#),
                    Some(HA)
                )
                .decision,
                Decision::Hold
            );
        }
        assert_eq!(
            classify_http(
                "POST",
                "https://other.example.test/api/services/light/turn_on",
                Some(br#"{"entity_id":"light.x"}"#),
                Some(HA)
            )
            .decision,
            Decision::Hold
        );
        assert_eq!(
            classify_http(
                "POST",
                "https://ha.example.test/api/services/light/turn_on",
                Some(br#"{"entity_id":"light.x"}"#),
                None
            )
            .decision,
            Decision::Hold
        );
        assert_eq!(
            classify_http("GET", HA, None, None).decision,
            Decision::Read
        );
        assert_eq!(
            classify_http("GET", HA, Some(b"x"), None).decision,
            Decision::Hold
        );
        assert_eq!(
            classify_http("HEAD", HA, None, None).decision,
            Decision::Read
        );
        assert_eq!(
            classify_http("HEAD", HA, Some(b"x"), None).decision,
            Decision::Hold
        );
        assert_eq!(
            classify_http(
                "POST",
                "https://HA.EXAMPLE.TEST:443/api/services/light/turn_on",
                Some(br#"{"entity_id":"light.x"}"#),
                Some(HA)
            )
            .decision,
            Decision::Everyday
        );
        assert_eq!(
            classify(
                "/api/services/light/turn_on",
                r#"{"entity_id":"light.x","color_name":"\u007b\u007bx"}"#
            )
            .decision,
            Decision::Hold
        );
        assert_eq!(
            classify(
                "/api/services/automation/turn_off",
                r#"{"entity_id":"automation.limite_volumen_alexa"}"#
            )
            .summary,
            "Desactivar la automatización «limite_volumen_alexa»"
        );
    }
    #[test]
    fn action_policy_typed_values_and_required_keys() {
        for (path, body) in [
            (
                "/api/services/light/turn_on",
                r#"{"entity_id":"light.x","brightness":"bright"}"#,
            ),
            (
                "/api/services/light/turn_on",
                r#"{"entity_id":"light.x","brightness":256}"#,
            ),
            (
                "/api/services/light/turn_on",
                r#"{"entity_id":"light.x","brightness_pct":101}"#,
            ),
            (
                "/api/services/light/turn_on",
                r#"{"entity_id":"light.x","rgb_color":[0,1,256]}"#,
            ),
            (
                "/api/services/light/turn_on",
                r#"{"entity_id":"light.x","color_temp_kelvin":999}"#,
            ),
            (
                "/api/services/light/turn_off",
                r#"{"entity_id":"light.x","transition":301}"#,
            ),
            (
                "/api/services/media_player/volume_set",
                r#"{"entity_id":"media_player.x"}"#,
            ),
            (
                "/api/services/media_player/volume_set",
                r#"{"entity_id":"media_player.x","volume_level":1.1}"#,
            ),
            (
                "/api/services/media_player/volume_mute",
                r#"{"entity_id":"media_player.x","is_volume_muted":"true"}"#,
            ),
            (
                "/api/services/media_player/repeat_set",
                r#"{"entity_id":"media_player.x","repeat":"unsafe"}"#,
            ),
            (
                "/api/services/media_player/play_media",
                r#"{"entity_id":"media_player.x","media_content_type":"music"}"#,
            ),
            (
                "/api/services/cover/set_cover_position",
                r#"{"entity_id":"cover.x"}"#,
            ),
            (
                "/api/services/climate/set_hvac_mode",
                r#"{"entity_id":"climate.x","hvac_mode":"unsafe"}"#,
            ),
            ("/api/services/shopping_list/add_item", r#"{}"#),
            ("/api/services/todo/add_item", r#"{"entity_id":"todo.x"}"#),
        ] {
            assert_eq!(
                classify(path, body).decision,
                Decision::Hold,
                "{path}: {body}"
            );
        }
        assert_eq!(
            classify(
                "/api/services/light/turn_on",
                r#"{"entity_id":"light.x","brightness":255,"rgb_color":[0,127,255]}"#
            )
            .decision,
            Decision::Everyday
        );
    }
    #[test]
    fn action_policy_override_headers() {
        for header in [
            "x-http-method-override",
            "X-Method-Override",
            "X-HTTP-Method",
        ] {
            assert_eq!(
                super::classify_http(
                    "GET",
                    "https://other.example.test/",
                    None,
                    Some(HA),
                    &[header]
                )
                .decision,
                Decision::Hold
            );
        }
        assert_eq!(
            super::classify_http(
                "GET",
                "https://other.example.test/",
                None,
                Some(HA),
                &["Accept"]
            )
            .decision,
            Decision::Read
        );
    }
    #[test]
    fn action_policy_safe_reads_and_summary() {
        for path in [
            "/api/",
            "/api/config",
            "/api/states",
            "/api/states/light.x",
            "/api/history/period?x=%20",
            "/api/logbook?x=%20",
            "/api/calendars?x=%20",
            "/api/services",
            "/api/events",
        ] {
            assert_eq!(
                classify_http("GET", &format!("{HA}{path}"), None, Some(HA)).decision,
                Decision::Read,
                "{path}"
            );
        }
        for path in [
            "/api/webhook/x",
            "/api/states/%6cight.x",
            "/api/config/evil",
            "/api/services?x=%20",
            "/api/events#fragment",
        ] {
            assert_eq!(
                classify_http("GET", &format!("{HA}{path}"), None, Some(HA)).decision,
                Decision::Hold,
                "{path}"
            );
        }
        for url in [
            "https://user@ha.example.test/api/",
            "https://ha.example.test/api/#fragment",
            "https://ha.example.test/api/\\\\x",
        ] {
            assert_eq!(
                classify_http("GET", url, None, Some(HA)).decision,
                Decision::Hold,
                "{url}"
            );
        }
        let notice = classify_http(
            "POST",
            "https://other.example.test/secret?password=secret",
            None,
            Some(HA),
        )
        .summary;
        assert!(!notice.contains("password"));
        let notice = classify_http(
            "POST",
            "https://other.example.test/012345678901234567890123456789",
            None,
            Some(HA),
        )
        .summary;
        assert!(!notice.contains("012345678901234567890123456789"));
    }
    #[test]
    fn action_policy_fixed_seed_other_domains_never_everyday() {
        let mut seed = 0x12345678u32;
        for _ in 0..1000 {
            seed = seed.wrapping_mul(1664525).wrapping_add(1013904223);
            let domain = format!("domain_{seed:x}");
            let path = format!("/api/services/{domain}/turn_on");
            let body = format!(r#"{{"entity_id":"{domain}.x"}}"#);
            assert_ne!(classify(&path, &body).decision, Decision::Everyday);
        }
    }
}
