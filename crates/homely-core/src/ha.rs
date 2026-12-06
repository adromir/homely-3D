//! Home Assistant WebSocket state model, URL helpers, and heatmap color mapping (FR-25, FR-26, FR-28).

use serde::{Deserialize, Serialize};
use serde_json::Value;

/// Connection and overlay configuration for Home Assistant.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct HaConfig {
    pub url: String,
    pub token: String,
    pub enabled: bool,
    pub show_heatmaps: bool,
    pub show_presence: bool,
    pub show_openings: bool,
}

impl Default for HaConfig {
    fn default() -> Self {
        Self {
            url: "http://homeassistant.local:8123".into(),
            token: String::new(),
            enabled: false,
            show_heatmaps: true,
            show_presence: true,
            show_openings: true,
        }
    }
}

/// Live entity state received from Home Assistant `/api/websocket`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct HaEntityState {
    pub entity_id: String,
    pub domain: String,
    pub friendly_name: String,
    pub state: String,
    pub temperature: Option<f32>,
    pub humidity: Option<f32>,
    pub brightness: Option<u8>,
    pub rgb_color: Option<[u8; 3]>,
    pub unit_of_measurement: Option<String>,
}

impl HaEntityState {
    pub fn is_on(&self) -> bool {
        matches!(
            self.state.to_ascii_lowercase().as_str(),
            "on" | "open" | "opening" | "home" | "detected" | "heat" | "cool"
        )
    }
}

/// Convert an HTTP/HTTPS Home Assistant base URL into its `/api/websocket` URL.
pub fn ws_url_from_http(base_url: &str) -> String {
    let trimmed = base_url.trim().trim_end_matches('/');
    let ws_base = if let Some(rest) = trimmed.strip_prefix("https://") {
        format!("wss://{rest}")
    } else if let Some(rest) = trimmed.strip_prefix("http://") {
        format!("ws://{rest}")
    } else if trimmed.starts_with("ws://") || trimmed.starts_with("wss://") {
        trimmed.to_string()
    } else {
        format!("ws://{trimmed}")
    };
    if ws_base.ends_with("/api/websocket") {
        ws_base
    } else {
        format!("{ws_base}/api/websocket")
    }
}

/// Parse a single Home Assistant state JSON object into [`HaEntityState`].
pub fn parse_ha_state_obj(obj: &Value) -> Option<HaEntityState> {
    let entity_id = obj.get("entity_id")?.as_str()?.to_string();
    let domain = entity_id.split('.').next().unwrap_or("unknown").to_string();
    let state = obj
        .get("state")
        .and_then(|v| v.as_str())
        .unwrap_or("unknown")
        .to_string();
    let attrs = obj.get("attributes").unwrap_or(&Value::Null);
    let friendly_name = attrs
        .get("friendly_name")
        .and_then(|v| v.as_str())
        .unwrap_or(&entity_id)
        .to_string();
    let unit = attrs
        .get("unit_of_measurement")
        .and_then(|v| v.as_str())
        .map(|s| s.to_string());

    let mut temperature = attrs
        .get("current_temperature")
        .or_else(|| attrs.get("temperature"))
        .and_then(|v| v.as_f64())
        .map(|v| v as f32);
    if temperature.is_none() && unit.as_deref().is_some_and(|u| u.contains('C') || u.contains('F')) {
        temperature = state.parse::<f32>().ok();
    }

    let mut humidity = attrs
        .get("humidity")
        .and_then(|v| v.as_f64())
        .map(|v| v as f32);
    if humidity.is_none() && unit.as_deref() == Some("%") {
        humidity = state.parse::<f32>().ok();
    }

    let brightness = attrs
        .get("brightness")
        .and_then(|v| v.as_u64())
        .map(|v| v.min(255) as u8);

    let rgb_color = attrs.get("rgb_color").and_then(|v| {
        let arr = v.as_array()?;
        if arr.len() >= 3 {
            Some([
                arr[0].as_u64()?.min(255) as u8,
                arr[1].as_u64()?.min(255) as u8,
                arr[2].as_u64()?.min(255) as u8,
            ])
        } else {
            None
        }
    });

    Some(HaEntityState {
        entity_id,
        domain,
        friendly_name,
        state,
        temperature,
        humidity,
        brightness,
        rgb_color,
        unit_of_measurement: unit,
    })
}

/// Parse Home Assistant `get_states` result array.
pub fn parse_ha_states_array(arr: &Value) -> Vec<HaEntityState> {
    arr.as_array()
        .map(|items| items.iter().filter_map(parse_ha_state_obj).collect())
        .unwrap_or_default()
}

/// Map a Celsius temperature (15°C..28°C) to an RGB heatmap color (blue -> green -> red).
pub fn temperature_to_heatmap_rgb(temp_c: f32) -> [u8; 3] {
    let t = ((temp_c - 15.0) / 13.0).clamp(0.0, 1.0);
    if t < 0.5 {
        let k = t * 2.0;
        let r = (50.0 * k) as u8;
        let g = (110.0 + 110.0 * k) as u8;
        let b = (230.0 - 140.0 * k) as u8;
        [r, g, b]
    } else {
        let k = (t - 0.5) * 2.0;
        let r = (50.0 + 190.0 * k) as u8;
        let g = (220.0 - 150.0 * k) as u8;
        let b = (90.0 - 50.0 * k) as u8;
        [r, g, b]
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn ws_url_conversion_and_state_parsing() {
        assert_eq!(
            ws_url_from_http("http://homeassistant.local:8123/"),
            "ws://homeassistant.local:8123/api/websocket"
        );
        assert_eq!(
            ws_url_from_http("https://ha.example.com"),
            "wss://ha.example.com/api/websocket"
        );

        let arr = json!([
            {
                "entity_id": "light.living_room",
                "state": "on",
                "attributes": { "friendly_name": "Living Room Light", "brightness": 200, "rgb_color": [255, 180, 90] }
            },
            {
                "entity_id": "sensor.living_temp",
                "state": "21.5",
                "attributes": { "friendly_name": "Living Temp", "unit_of_measurement": "°C" }
            }
        ]);
        let parsed = parse_ha_states_array(&arr);
        assert_eq!(parsed.len(), 2);
        assert!(parsed[0].is_on());
        assert_eq!(parsed[0].rgb_color, Some([255, 180, 90]));
        assert_eq!(parsed[1].temperature, Some(21.5));

        let cold = temperature_to_heatmap_rgb(15.0);
        let warm = temperature_to_heatmap_rgb(28.0);
        assert!(cold[2] > cold[0]);
        assert!(warm[0] > warm[2]);
    }
}
