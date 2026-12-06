//! Live Home Assistant WebSocket client running on a background thread (FR-25).

use homely_core::ha::{parse_ha_state_obj, parse_ha_states_array, ws_url_from_http, HaConfig, HaEntityState};
use serde_json::{json, Value};
use std::collections::BTreeMap;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{mpsc, Arc, Mutex};
use tungstenite::{connect, Message};

/// Shared live entity cache updated by the Home Assistant WebSocket worker thread.
#[derive(Debug, Default)]
pub struct HaLiveStore {
    pub connected: bool,
    pub status: String,
    pub entities: BTreeMap<String, HaEntityState>,
}

/// Handle to control the background Home Assistant WebSocket connection.
pub struct HaClientHandle {
    pub store: Arc<Mutex<HaLiveStore>>,
    stop_flag: Arc<AtomicBool>,
    cmd_tx: Option<mpsc::Sender<String>>,
}

impl Default for HaClientHandle {
    fn default() -> Self {
        Self {
            store: Arc::new(Mutex::new(HaLiveStore::default())),
            stop_flag: Arc::new(AtomicBool::new(false)),
            cmd_tx: None,
        }
    }
}

impl HaClientHandle {
    pub fn disconnect(&mut self) {
        self.stop_flag.store(true, Ordering::Relaxed);
        self.cmd_tx = None;
        if let Ok(mut s) = self.store.lock() {
            s.connected = false;
            s.status = "Disconnected".into();
        }
    }

    pub fn connect(&mut self, cfg: &HaConfig) {
        self.disconnect();
        let ws_url = ws_url_from_http(&cfg.url);
        let token = cfg.token.trim().to_string();
        if token.is_empty() {
            if let Ok(mut s) = self.store.lock() {
                s.status = "Missing Long-Lived Access Token".into();
            }
            return;
        }

        let stop = Arc::new(AtomicBool::new(false));
        self.stop_flag = stop.clone();
        let store = self.store.clone();
        let (tx, rx) = mpsc::channel::<String>();
        self.cmd_tx = Some(tx);

        if let Ok(mut s) = store.lock() {
            s.status = format!("Connecting to {ws_url}...");
        }

        std::thread::Builder::new()
            .name("homely-ha-ws".into())
            .spawn(move || {
                let (mut socket, _) = match connect(&ws_url) {
                    Ok(pair) => pair,
                    Err(e) => {
                        if let Ok(mut s) = store.lock() {
                            s.connected = false;
                            s.status = format!("Connect error: {e}");
                        }
                        return;
                    }
                };

                // Set short read timeout on underlying stream if possible; fallback is blocking loop with stop check.
                let mut next_id: u64 = 1;
                let mut authenticated = false;

                while !stop.load(Ordering::Relaxed) {
                    while let Ok(outgoing) = rx.try_recv() {
                        let _ = socket.send(Message::Text(outgoing));
                    }

                    let msg = match socket.read() {
                        Ok(m) => m,
                        Err(e) => {
                            if let Ok(mut s) = store.lock() {
                                s.connected = false;
                                s.status = format!("WebSocket closed: {e}");
                            }
                            break;
                        }
                    };

                    let Message::Text(text) = msg else {
                        continue;
                    };
                    let Ok(val) = serde_json::from_str::<Value>(&text) else {
                        continue;
                    };

                    match val.get("type").and_then(|v| v.as_str()).unwrap_or("") {
                        "auth_required" => {
                            let auth_msg = json!({
                                "type": "auth",
                                "access_token": token
                            });
                            if socket.send(Message::Text(auth_msg.to_string())).is_err() {
                                break;
                            }
                        }
                        "auth_ok" => {
                            authenticated = true;
                            if let Ok(mut s) = store.lock() {
                                s.connected = true;
                                s.status = "Connected & authenticated".into();
                            }
                            let get_states = json!({ "id": next_id, "type": "get_states" });
                            next_id += 1;
                            let sub_events = json!({
                                "id": next_id,
                                "type": "subscribe_events",
                                "event_type": "state_changed"
                            });
                            next_id += 1;
                            let _ = socket.send(Message::Text(get_states.to_string()));
                            let _ = socket.send(Message::Text(sub_events.to_string()));
                        }
                        "auth_invalid" => {
                            if let Ok(mut s) = store.lock() {
                                s.connected = false;
                                s.status = "Authentication failed (invalid token)".into();
                            }
                            break;
                        }
                        "result" if authenticated => {
                            if let Some(res) = val.get("result") {
                                if res.is_array() {
                                    let items = parse_ha_states_array(res);
                                    if let Ok(mut s) = store.lock() {
                                        s.entities.clear();
                                        for item in items {
                                            s.entities.insert(item.entity_id.clone(), item);
                                        }
                                        s.status = format!("Connected ({} entities)", s.entities.len());
                                    }
                                }
                            }
                        }
                        "event" if authenticated => {
                            if let Some(new_state) = val
                                .get("event")
                                .and_then(|e| e.get("data"))
                                .and_then(|d| d.get("new_state"))
                                .and_then(parse_ha_state_obj)
                            {
                                if let Ok(mut s) = store.lock() {
                                    s.entities.insert(new_state.entity_id.clone(), new_state);
                                }
                            }
                        }
                        _ => {}
                    }
                }
            })
            .ok();
    }

    pub fn call_toggle(&self, entity_id: &str) {
        let Some(tx) = &self.cmd_tx else { return };
        let domain = entity_id.split('.').next().unwrap_or("homeassistant");
        let service_domain = match domain {
            "light" | "switch" | "fan" | "cover" => domain,
            _ => "homeassistant",
        };
        let payload = json!({
            "id": 9999,
            "type": "call_service",
            "domain": service_domain,
            "service": "toggle",
            "service_data": { "entity_id": entity_id }
        });
        let _ = tx.send(payload.to_string());
    }
}
