//! Mobile-app LiDAR/ARCore floorplan scan HTTP/REST sync server (FR-30).
//!
//! Disabled by default. When enabled by the user, binds `0.0.0.0:8089` and requires a
//! pairing bearer token (also encoded as a QR code) before accepting `POST /api/scan`.

use crate::command::{CommandHistory, ProjectCommand};
use crate::{Level, PointType, Project, SurfaceFinish, Wall, WallAnchorPoint};
use qrcode::QrCode;
use serde::{Deserialize, Serialize};
use std::io::Read;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{mpsc, Arc, Mutex};

pub const MOBILE_SYNC_PORT: u16 = 8089;
const MAX_SCAN_BODY_BYTES: u64 = 2 * 1024 * 1024;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MobileScanWall {
    pub x0: f64,
    pub y0: f64,
    pub x1: f64,
    pub y1: f64,
    #[serde(default = "default_thickness")]
    pub thickness: f64,
}

fn default_thickness() -> f64 {
    0.20
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MobileScanPayload {
    pub level_name: String,
    #[serde(default = "default_height")]
    pub height: f64,
    pub walls: Vec<MobileScanWall>,
}

fn default_height() -> f64 {
    2.5
}

/// Generate a deterministic-length random-looking pairing token from system entropy.
pub fn generate_pairing_token() -> String {
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(42);
    format!("H3D-{:012X}", nanos & 0xFFFF_FFFF_FFFF)
}

/// Build the pairing URI and QR code boolean matrix (`size x size`, `true` = dark module).
pub fn build_pairing_qr(host: &str, token: &str) -> (String, usize, Vec<bool>) {
    let uri = format!("homely3d://pair?host={host}&port={MOBILE_SYNC_PORT}&token={token}");
    let qr = QrCode::new(uri.as_bytes()).unwrap_or_else(|_| QrCode::new(token.as_bytes()).unwrap());
    let w = qr.width();
    let modules = qr
        .to_colors()
        .into_iter()
        .map(|c| matches!(c, qrcode::Color::Dark))
        .collect();
    (uri, w, modules)
}

/// Validate `Authorization: Bearer <token>` header against expected pairing token in constant time.
pub fn is_authorized(auth_header: Option<&str>, expected_token: &str) -> bool {
    let Some(tok) = auth_header.and_then(|hdr| hdr.strip_prefix("Bearer ")).map(str::trim) else {
        return false;
    };
    let a = tok.as_bytes();
    let b = expected_token.as_bytes();
    if a.len() != b.len() {
        return false;
    }
    let mut diff = 0u8;
    for (&x, &y) in a.iter().zip(b.iter()) {
        diff |= x ^ y;
    }
    diff == 0
}

/// Apply a parsed [`MobileScanPayload`] as a new level on `project`.
pub fn apply_mobile_scan(
    project: &mut Project,
    history: &mut CommandHistory,
    payload: MobileScanPayload,
) -> Result<String, String> {
    if !payload.height.is_finite() {
        return Err("Non-finite level height in mobile scan".into());
    }
    for (i, w) in payload.walls.iter().enumerate() {
        if !(w.x0.is_finite()
            && w.y0.is_finite()
            && w.x1.is_finite()
            && w.y1.is_finite()
            && w.thickness.is_finite())
        {
            return Err(format!("Non-finite coordinates in mobile scan wall #{i}"));
        }
    }
    let idx = project.levels.len() + 1;
    let level_id = format!("scan-lvl-{idx}");
    let top_elev = project
        .levels
        .iter()
        .map(|l| l.elevation + l.height + l.floor_slab_thickness)
        .fold(0.0_f64, f64::max);
    let sort_order = project
        .levels
        .iter()
        .map(|l| l.sort_order)
        .max()
        .unwrap_or(-1)
        + 1;
    let level = Level {
        id: level_id.clone(),
        name: if payload.level_name.trim().is_empty() {
            format!("Mobile Scan {idx}")
        } else {
            payload.level_name
        },
        elevation: top_elev,
        height: payload.height.clamp(1.8, 6.0),
        floor_slab_thickness: 0.2,
        sort_order,
    };

    let mut cmds = vec![ProjectCommand::AddLevel(level)];
    for (w_i, w) in payload.walls.iter().enumerate() {
        let wid = format!("{level_id}-w{w_i}");
        cmds.push(ProjectCommand::AddWall(Wall {
            id: wid.clone(),
            name: format!("Scan Wall {}", w_i + 1),
            level_id: level_id.clone(),
            is_closed_loop: false,
            thickness: w.thickness.clamp(0.05, 0.8),
            start_height: payload.height.clamp(1.8, 6.0),
            end_height: payload.height.clamp(1.8, 6.0),
            side_a_finish: SurfaceFinish::default_wall(),
            side_b_finish: SurfaceFinish::default_wall(),
            anchors: vec![
                WallAnchorPoint {
                    id: format!("{wid}-a0"),
                    pos_x: w.x0,
                    pos_y: w.y0,
                    handle_in_x: None,
                    handle_in_y: None,
                    handle_out_x: None,
                    handle_out_y: None,
                    point_type: PointType::Corner,
                },
                WallAnchorPoint {
                    id: format!("{wid}-a1"),
                    pos_x: w.x1,
                    pos_y: w.y1,
                    handle_in_x: None,
                    handle_in_y: None,
                    handle_out_x: None,
                    handle_out_y: None,
                    point_type: PointType::Corner,
                },
            ],
        }));
    }
    history
        .execute(project, ProjectCommand::Batch(cmds))
        .map_err(|e| e.to_string())?;
    Ok(level_id)
}

/// Handle to a running mobile-sync HTTP server on port 8089.
pub struct MobileSyncServer {
    pub token: String,
    pub qr_uri: String,
    pub qr_size: usize,
    pub qr_modules: Vec<bool>,
    pub rx: Mutex<mpsc::Receiver<MobileScanPayload>>,
    stop: Arc<AtomicBool>,
}

impl MobileSyncServer {
    pub fn start(host_hint: &str) -> Result<Self, String> {
        let addr = format!("0.0.0.0:{MOBILE_SYNC_PORT}");
        let server = tiny_http::Server::http(&addr)
            .map_err(|e| format!("Failed to bind {addr}: {e}"))?;
        let token = generate_pairing_token();
        let (qr_uri, qr_size, qr_modules) = build_pairing_qr(host_hint, &token);
        let (tx, rx) = mpsc::channel();
        let stop = Arc::new(AtomicBool::new(false));
        let stop_bg = stop.clone();
        let tok_bg = token.clone();

        std::thread::Builder::new()
            .name("homely-mobile-sync".into())
            .spawn(move || {
                while !stop_bg.load(Ordering::Relaxed) {
                    let Ok(Some(mut req)) = server.recv_timeout(std::time::Duration::from_millis(250))
                    else {
                        continue;
                    };
                    if req.method() == &tiny_http::Method::Get && req.url() == "/api/health" {
                        let _ = req.respond(tiny_http::Response::from_string(r#"{"status":"ok"}"#));
                        continue;
                    }
                    if req.method() != &tiny_http::Method::Post || req.url() != "/api/scan" {
                        let _ = req.respond(
                            tiny_http::Response::from_string("Not Found").with_status_code(404),
                        );
                        continue;
                    }
                    let auth = req
                        .headers()
                        .iter()
                        .find(|h| h.field.equiv("Authorization"))
                        .map(|h| h.value.as_str());
                    if !is_authorized(auth, &tok_bg) {
                        let _ = req.respond(
                            tiny_http::Response::from_string("Unauthorized").with_status_code(401),
                        );
                        continue;
                    }
                    let mut body = String::new();
                    if req
                        .as_reader()
                        .take(MAX_SCAN_BODY_BYTES)
                        .read_to_string(&mut body)
                        .is_err()
                    {
                        let _ = req.respond(
                            tiny_http::Response::from_string("Bad Body").with_status_code(400),
                        );
                        continue;
                    }
                    match serde_json::from_str::<MobileScanPayload>(&body) {
                        Ok(payload) => {
                            let _ = tx.send(payload);
                            let _ = req.respond(
                                tiny_http::Response::from_string(r#"{"accepted":true}"#)
                                    .with_status_code(200),
                            );
                        }
                        Err(e) => {
                            let _ = req.respond(
                                tiny_http::Response::from_string(format!("Invalid JSON: {e}"))
                                    .with_status_code(400),
                            );
                        }
                    }
                }
            })
            .map_err(|e| e.to_string())?;

        Ok(Self {
            token,
            qr_uri,
            qr_size,
            qr_modules,
            rx: Mutex::new(rx),
            stop,
        })
    }

    pub fn stop(&self) {
        self.stop.store(true, Ordering::Relaxed);
    }
}

impl Drop for MobileSyncServer {
    fn drop(&mut self) {
        self.stop();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn mobile_scan_auth_qr_and_apply_work() {
        let tok = "H3D-TEST1234";
        assert!(is_authorized(Some("Bearer H3D-TEST1234"), tok));
        assert!(!is_authorized(Some("Bearer WRONG"), tok));
        assert!(!is_authorized(None, tok));

        let (uri, size, modules) = build_pairing_qr("192.168.1.42", tok);
        assert!(uri.contains("8089"));
        assert!(size >= 21);
        assert_eq!(modules.len(), size * size);

        let mut project = Project::default();
        let mut history = CommandHistory::default();
        let payload = MobileScanPayload {
            level_name: "LiDAR Room".into(),
            height: 2.6,
            walls: vec![
                MobileScanWall { x0: 0.0, y0: 0.0, x1: 4.0, y1: 0.0, thickness: 0.2 },
                MobileScanWall { x0: 4.0, y0: 0.0, x1: 4.0, y1: 3.0, thickness: 0.2 },
            ],
        };
        let lvl_id = apply_mobile_scan(&mut project, &mut history, payload).unwrap();
        assert_eq!(project.levels.len(), 1);
        assert_eq!(project.levels[0].id, lvl_id);
        assert_eq!(project.walls.len(), 2);
    }
}
