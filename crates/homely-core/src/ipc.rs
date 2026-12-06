//! Cross-platform IPC bridge protocol and headless fallback for `homely-mcp` (FR-29).
//!
//! Uses a Windows Named Pipe (`\\.\pipe\homely-3d-ipc`) on Windows and a Unix Domain Socket
//! (`/tmp/homely-3d-ipc.sock`) on Unix-like systems to communicate with a running `homely-app`
//! instance so MCP edits appear immediately in the live 2D/3D viewport.

use crate::command::{CommandHistory, ProjectCommand};
use crate::export3d::{export_level_dxf, export_project_gltf, export_project_obj};
use crate::rooms::{detect_rooms, room_signature};
use crate::svg::export_level_svg;
use crate::{
    FurnitureItem, Level, Opening, OpeningType, PointType, Project, SurfaceFinish, Transform3D,
    UnitSystem, Wall, WallAnchorPoint,
};
use serde::{Deserialize, Serialize};
use std::io::{BufRead, BufReader, Write};

#[cfg(windows)]
pub const IPC_ENDPOINT: &str = r"\\.\pipe\homely-3d-ipc";
#[cfg(not(windows))]
pub const IPC_ENDPOINT: &str = "/tmp/homely-3d-ipc.sock";

/// IPC request sent from `homely-mcp` to `homely-app` or executed headlessly.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "method", content = "params", rename_all = "snake_case")]
pub enum IpcRequest {
    GetProjectSummary,
    ListLevels,
    AddLevel {
        name: String,
        elevation: f64,
        height: f64,
        #[serde(default = "default_slab_thickness")]
        floor_slab_thickness: f64,
    },
    ListWalls {
        level_id: Option<String>,
    },
    AddWall {
        level_id: String,
        start_x: f64,
        start_y: f64,
        end_x: f64,
        end_y: f64,
        #[serde(default = "default_wall_thickness")]
        thickness: f64,
        #[serde(default = "default_wall_height")]
        height: f64,
    },
    RemoveWall {
        wall_id: String,
    },
    AddOpening {
        wall_id: String,
        kind: String,
        #[serde(default = "default_half")]
        segment_t: f64,
        width: f64,
        height: f64,
        #[serde(default)]
        elevation: f64,
    },
    ListFurniture {
        level_id: Option<String>,
    },
    PlaceFurniture {
        level_id: String,
        catalog_item_id: String,
        name: String,
        pos_x: f64,
        pos_y: f64,
        pos_z: f64,
        #[serde(default)]
        rot_y: f64,
    },
    RemoveFurniture {
        item_id: String,
    },
    ListRooms {
        level_id: Option<String>,
    },
    Undo,
    Redo,
    ExportSvg {
        path: String,
        #[serde(default = "default_svg_scale")]
        scale: f64,
    },
    ExportGltf {
        path: String,
    },
    ExportObj {
        path: String,
    },
    ExportDxf {
        path: String,
    },
}

fn default_slab_thickness() -> f64 {
    0.20
}
fn default_wall_thickness() -> f64 {
    0.24
}
fn default_wall_height() -> f64 {
    2.50
}
fn default_half() -> f64 {
    0.5
}
fn default_svg_scale() -> f64 {
    50.0
}

impl IpcRequest {
    /// Returns `true` if this request mutates the project state.
    pub fn is_mutating(&self) -> bool {
        matches!(
            self,
            Self::AddLevel { .. }
                | Self::AddWall { .. }
                | Self::RemoveWall { .. }
                | Self::AddOpening { .. }
                | Self::PlaceFurniture { .. }
                | Self::RemoveFurniture { .. }
                | Self::Undo
                | Self::Redo
        )
    }
}

/// IPC response returned by `homely-app` or headless executor.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct IpcResponse {
    pub ok: bool,
    pub data: serde_json::Value,
    pub error: Option<String>,
}

impl IpcResponse {
    pub fn success(data: serde_json::Value) -> Self {
        Self {
            ok: true,
            data,
            error: None,
        }
    }

    pub fn err(msg: impl Into<String>) -> Self {
        Self {
            ok: false,
            data: serde_json::Value::Null,
            error: Some(msg.into()),
        }
    }
}

fn next_id(prefix: &str, existing_len: usize) -> String {
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.subsec_nanos())
        .unwrap_or(0);
    format!("{prefix}-{}-{:04x}", existing_len + 1, nanos & 0xffff)
}

/// Execute an [`IpcRequest`] against an in-memory [`Project`] and [`CommandHistory`].
pub fn execute_ipc_request(
    project: &mut Project,
    history: &mut CommandHistory,
    req: IpcRequest,
) -> IpcResponse {
    match req {
        IpcRequest::GetProjectSummary => IpcResponse::success(serde_json::json!({
            "id": project.id,
            "name": project.name,
            "levels": project.levels.len(),
            "walls": project.walls.len(),
            "openings": project.openings.len(),
            "furniture": project.furniture.len(),
            "staircases": project.staircases.len(),
            "shapes": project.shapes.len(),
            "camera_waypoints": project.camera_waypoints.len(),
        })),
        IpcRequest::ListLevels => match serde_json::to_value(&project.levels) {
            Ok(v) => IpcResponse::success(v),
            Err(e) => IpcResponse::err(e.to_string()),
        },
        IpcRequest::AddLevel {
            name,
            elevation,
            height,
            floor_slab_thickness,
        } => {
            let id = next_id("level", project.levels.len());
            let sort_order = project
                .levels
                .iter()
                .map(|l| l.sort_order)
                .max()
                .unwrap_or(-1)
                + 1;
            let level = Level {
                id: id.clone(),
                name,
                elevation,
                height,
                floor_slab_thickness,
                sort_order,
            };
            match history.execute(project, ProjectCommand::AddLevel(level.clone())) {
                Ok(()) => IpcResponse::success(serde_json::json!({ "level": level })),
                Err(e) => IpcResponse::err(e.to_string()),
            }
        }
        IpcRequest::ListWalls { level_id } => {
            let filtered: Vec<&Wall> = project
                .walls
                .iter()
                .filter(|w| level_id.as_ref().is_none_or(|lid| &w.level_id == lid))
                .collect();
            match serde_json::to_value(filtered) {
                Ok(v) => IpcResponse::success(v),
                Err(e) => IpcResponse::err(e.to_string()),
            }
        }
        IpcRequest::AddWall {
            level_id,
            start_x,
            start_y,
            end_x,
            end_y,
            thickness,
            height,
        } => {
            if !(start_x.is_finite()
                && start_y.is_finite()
                && end_x.is_finite()
                && end_y.is_finite()
                && thickness.is_finite()
                && height.is_finite())
            {
                return IpcResponse::err("non-finite wall coordinates or dimensions");
            }
            let target_level = if project.levels.iter().any(|l| l.id == level_id) {
                level_id
            } else if let Some(first) = project.levels.first() {
                first.id.clone()
            } else {
                return IpcResponse::err("project has no levels");
            };
            let wall_id = next_id("wall", project.walls.len());
            let wall = Wall {
                id: wall_id.clone(),
                name: format!("Wall {}", project.walls.len() + 1),
                level_id: target_level,
                is_closed_loop: false,
                thickness,
                start_height: height,
                end_height: height,
                anchors: vec![
                    WallAnchorPoint {
                        id: format!("{wall_id}-a0"),
                        pos_x: start_x,
                        pos_y: start_y,
                        handle_in_x: None,
                        handle_in_y: None,
                        handle_out_x: None,
                        handle_out_y: None,
                        point_type: PointType::Corner,
                    },
                    WallAnchorPoint {
                        id: format!("{wall_id}-a1"),
                        pos_x: end_x,
                        pos_y: end_y,
                        handle_in_x: None,
                        handle_in_y: None,
                        handle_out_x: None,
                        handle_out_y: None,
                        point_type: PointType::Corner,
                    },
                ],
                side_a_finish: SurfaceFinish::default_wall(),
                side_b_finish: SurfaceFinish::default_wall(),
            };
            match history.execute(project, ProjectCommand::AddWall(wall.clone())) {
                Ok(()) => IpcResponse::success(serde_json::json!({ "wall": wall })),
                Err(e) => IpcResponse::err(e.to_string()),
            }
        }
        IpcRequest::RemoveWall { wall_id } => {
            match history.execute(project, ProjectCommand::RemoveWall { wall_id }) {
                Ok(()) => IpcResponse::success(serde_json::json!({ "removed": true })),
                Err(e) => IpcResponse::err(e.to_string()),
            }
        }
        IpcRequest::AddOpening {
            wall_id,
            kind,
            segment_t,
            width,
            height,
            elevation,
        } => {
            let opening_type = match OpeningType::parse(&kind) {
                Ok(t) => t,
                Err(e) => return IpcResponse::err(e.to_string()),
            };
            let opening = Opening {
                id: next_id("open", project.openings.len()),
                name: format!("{kind} {}", project.openings.len() + 1),
                wall_id,
                opening_type,
                catalog_item_id: None,
                asset_id: None,
                segment_index: 0,
                segment_t: segment_t.clamp(0.05, 0.95),
                elevation,
                width,
                height,
                depth: 0.24,
                swing_flip_side: false,
                swing_flip_hinge: false,
                ha_entity_id: None,
            };
            match history.execute(project, ProjectCommand::AddOpening(opening.clone())) {
                Ok(()) => IpcResponse::success(serde_json::json!({ "opening": opening })),
                Err(e) => IpcResponse::err(e.to_string()),
            }
        }
        IpcRequest::ListFurniture { level_id } => {
            let filtered: Vec<&FurnitureItem> = project
                .furniture
                .iter()
                .filter(|f| level_id.as_ref().is_none_or(|lid| &f.level_id == lid))
                .collect();
            match serde_json::to_value(filtered) {
                Ok(v) => IpcResponse::success(v),
                Err(e) => IpcResponse::err(e.to_string()),
            }
        }
        IpcRequest::PlaceFurniture {
            level_id,
            catalog_item_id,
            name,
            pos_x,
            pos_y,
            pos_z,
            rot_y,
        } => {
            if !(pos_x.is_finite() && pos_y.is_finite() && pos_z.is_finite() && rot_y.is_finite()) {
                return IpcResponse::err("non-finite furniture transform");
            }
            let target_level = if project.levels.iter().any(|l| l.id == level_id) {
                level_id
            } else if let Some(first) = project.levels.first() {
                first.id.clone()
            } else {
                return IpcResponse::err("project has no levels");
            };
            let item = FurnitureItem {
                id: next_id("furn", project.furniture.len()),
                name,
                level_id: target_level,
                catalog_item_id,
                asset_id: None,
                transform: Transform3D {
                    pos_x,
                    pos_y,
                    pos_z,
                    rot_y,
                    ..Transform3D::default()
                },
                wall_mount_wall_id: None,
                ha_binding_json: None,
            };
            match history.execute(project, ProjectCommand::PlaceFurniture(item.clone())) {
                Ok(()) => IpcResponse::success(serde_json::json!({ "furniture": item })),
                Err(e) => IpcResponse::err(e.to_string()),
            }
        }
        IpcRequest::RemoveFurniture { item_id } => {
            match history.execute(project, ProjectCommand::RemoveFurniture { item_id }) {
                Ok(()) => IpcResponse::success(serde_json::json!({ "removed": true })),
                Err(e) => IpcResponse::err(e.to_string()),
            }
        }
        IpcRequest::ListRooms { level_id } => {
            let mut out = Vec::new();
            for level in &project.levels {
                if level_id.as_ref().is_some_and(|lid| lid != &level.id) {
                    continue;
                }
                let level_walls: Vec<Wall> = project
                    .walls
                    .iter()
                    .filter(|w| w.level_id == level.id)
                    .cloned()
                    .collect();
                for room in detect_rooms(&level_walls, level.height) {
                    let sig = room_signature(&room.polygon);
                    let name = project
                        .room_names
                        .get(&sig)
                        .cloned()
                        .unwrap_or_else(|| "Room".into());
                    out.push(serde_json::json!({
                        "level_id": level.id,
                        "signature": sig,
                        "name": name,
                        "area_sqm": room.area_sqm,
                        "volume_cbm": room.volume_cbm,
                        "centroid": [room.centroid.x, room.centroid.y],
                    }));
                }
            }
            IpcResponse::success(serde_json::Value::Array(out))
        }
        IpcRequest::Undo => match history.undo(project) {
            Ok(undone) => IpcResponse::success(serde_json::json!({ "undone": undone })),
            Err(e) => IpcResponse::err(e.to_string()),
        },
        IpcRequest::Redo => match history.redo(project) {
            Ok(redone) => IpcResponse::success(serde_json::json!({ "redone": redone })),
            Err(e) => IpcResponse::err(e.to_string()),
        },
        IpcRequest::ExportSvg { path, scale } => {
            let Some(level_id) = project.levels.first().map(|l| l.id.as_str()) else {
                return IpcResponse::err("project has no levels");
            };
            let svg = export_level_svg(project, level_id, 20.0, 20.0, UnitSystem::Metric, scale);
            match std::fs::write(&path, svg) {
                Ok(()) => IpcResponse::success(serde_json::json!({ "exported": path })),
                Err(e) => IpcResponse::err(e.to_string()),
            }
        }
        IpcRequest::ExportGltf { path } => {
            let gltf = export_project_gltf(project);
            match std::fs::write(&path, gltf) {
                Ok(()) => IpcResponse::success(serde_json::json!({ "exported": path })),
                Err(e) => IpcResponse::err(e.to_string()),
            }
        }
        IpcRequest::ExportObj { path } => {
            let obj = export_project_obj(project);
            match std::fs::write(&path, obj) {
                Ok(()) => IpcResponse::success(serde_json::json!({ "exported": path })),
                Err(e) => IpcResponse::err(e.to_string()),
            }
        }
        IpcRequest::ExportDxf { path } => {
            let Some(level_id) = project.levels.first().map(|l| l.id.as_str()) else {
                return IpcResponse::err("project has no levels");
            };
            let dxf = export_level_dxf(project, level_id);
            match std::fs::write(&path, dxf) {
                Ok(()) => IpcResponse::success(serde_json::json!({ "exported": path })),
                Err(e) => IpcResponse::err(e.to_string()),
            }
        }
    }
}

/// Send an [`IpcRequest`] to a running `homely-app` instance over the platform IPC endpoint.
pub fn send_ipc_request(req: &IpcRequest) -> Result<IpcResponse, String> {
    let payload = serde_json::to_string(req).map_err(|e| e.to_string())?;

    #[cfg(windows)]
    {
        let mut file = std::fs::OpenOptions::new()
            .read(true)
            .write(true)
            .open(IPC_ENDPOINT)
            .map_err(|e| format!("failed to connect to {IPC_ENDPOINT}: {e}"))?;
        writeln!(file, "{payload}").map_err(|e| e.to_string())?;
        file.flush().map_err(|e| e.to_string())?;
        let mut reader = BufReader::new(file);
        let mut line = String::new();
        reader.read_line(&mut line).map_err(|e| e.to_string())?;
        serde_json::from_str(&line).map_err(|e| e.to_string())
    }

    #[cfg(not(windows))]
    {
        use std::os::unix::net::UnixStream;
        let mut stream = UnixStream::connect(IPC_ENDPOINT)
            .map_err(|e| format!("failed to connect to {IPC_ENDPOINT}: {e}"))?;
        writeln!(stream, "{payload}").map_err(|e| e.to_string())?;
        stream.flush().map_err(|e| e.to_string())?;
        let mut reader = BufReader::new(stream);
        let mut line = String::new();
        reader.read_line(&mut line).map_err(|e| e.to_string())?;
        serde_json::from_str(&line).map_err(|e| e.to_string())
    }
}

/// Start a blocking IPC server loop on the platform endpoint, invoking `handler` per request.
///
/// Intended to be run inside a dedicated background thread in `homely-app`.
pub fn run_ipc_server<F>(handler: F) -> Result<(), String>
where
    F: FnMut(IpcRequest) -> IpcResponse,
{
    #[cfg(not(windows))]
    {
        use std::os::unix::net::UnixListener;
        let _ = std::fs::remove_file(IPC_ENDPOINT);
        let listener = UnixListener::bind(IPC_ENDPOINT).map_err(|e| e.to_string())?;
        for stream in listener.incoming() {
            let Ok(mut stream) = stream else { continue };
            let mut reader = BufReader::new(stream.try_clone().map_err(|e| e.to_string())?);
            let mut line = String::new();
            if reader.read_line(&mut line).is_ok() && !line.trim().is_empty() {
                let resp = match serde_json::from_str::<IpcRequest>(&line) {
                    Ok(req) => handler(req),
                    Err(e) => IpcResponse::err(format!("invalid request: {e}")),
                };
                if let Ok(json) = serde_json::to_string(&resp) {
                    let _ = writeln!(stream, "{json}");
                    let _ = stream.flush();
                }
            }
        }
        Ok(())
    }

    #[cfg(windows)]
    {
        win32_pipe::serve(handler)
    }
}

#[cfg(windows)]
mod win32_pipe {
    use super::{IpcRequest, IpcResponse, IPC_ENDPOINT};
    use std::ffi::c_void;
    use std::io::{BufRead, BufReader, Write};
    use std::os::windows::io::FromRawHandle;

    type Handle = *mut c_void;
    const INVALID_HANDLE_VALUE: Handle = (-1isize) as Handle;
    const PIPE_ACCESS_DUPLEX: u32 = 0x0000_0003;
    const PIPE_TYPE_BYTE: u32 = 0x0000_0000;
    const PIPE_READMODE_BYTE: u32 = 0x0000_0000;
    const PIPE_WAIT: u32 = 0x0000_0000;
    const PIPE_UNLIMITED_INSTANCES: u32 = 255;
    const ERROR_PIPE_CONNECTED: u32 = 535;

    extern "system" {
        fn CreateNamedPipeW(
            lpName: *const u16,
            dwOpenMode: u32,
            dwPipeMode: u32,
            nMaxInstances: u32,
            nOutBufferSize: u32,
            nInBufferSize: u32,
            nDefaultTimeOut: u32,
            lpSecurityAttributes: *const c_void,
        ) -> Handle;
        fn ConnectNamedPipe(hNamedPipe: Handle, lpOverlapped: *mut c_void) -> i32;
        fn DisconnectNamedPipe(hNamedPipe: Handle) -> i32;
        fn CloseHandle(hObject: Handle) -> i32;
        fn GetLastError() -> u32;
    }

    pub fn serve<F>(mut handler: F) -> Result<(), String>
    where
        F: FnMut(IpcRequest) -> IpcResponse,
    {
        let wide_name: Vec<u16> = IPC_ENDPOINT
            .encode_utf16()
            .chain(std::iter::once(0))
            .collect();

        loop {
            let handle = unsafe {
                CreateNamedPipeW(
                    wide_name.as_ptr(),
                    PIPE_ACCESS_DUPLEX,
                    PIPE_TYPE_BYTE | PIPE_READMODE_BYTE | PIPE_WAIT,
                    PIPE_UNLIMITED_INSTANCES,
                    65536,
                    65536,
                    0,
                    std::ptr::null(),
                )
            };
            if handle == INVALID_HANDLE_VALUE {
                return Err(format!("CreateNamedPipeW failed: {}", unsafe {
                    GetLastError()
                }));
            }

            let connected = unsafe { ConnectNamedPipe(handle, std::ptr::null_mut()) } != 0
                || unsafe { GetLastError() } == ERROR_PIPE_CONNECTED;

            if connected {
                // Safety: handle is a valid connected named pipe handle; `File` takes ownership and closes it.
                let mut file = unsafe { std::fs::File::from_raw_handle(handle as _) };
                let mut reader = BufReader::new(file.try_clone().map_err(|e| e.to_string())?);
                let mut line = String::new();
                if reader.read_line(&mut line).is_ok() && !line.trim().is_empty() {
                    let resp = match serde_json::from_str::<IpcRequest>(&line) {
                        Ok(req) => handler(req),
                        Err(e) => IpcResponse::err(format!("invalid request: {e}")),
                    };
                    if let Ok(json) = serde_json::to_string(&resp) {
                        let _ = writeln!(file, "{json}");
                        let _ = file.flush();
                    }
                }
                unsafe {
                    DisconnectNamedPipe(handle);
                }
                drop(reader);
                drop(file);
            } else {
                unsafe {
                    CloseHandle(handle);
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ipc_execute_adds_wall_and_supports_undo_redo() {
        let mut project = Project::default();
        let mut history = CommandHistory::default();
        project.levels.push(Level {
            id: "lvl-1".into(),
            name: "EG".into(),
            elevation: 0.0,
            height: 2.5,
            floor_slab_thickness: 0.2,
            sort_order: 0,
        });

        let resp = execute_ipc_request(
            &mut project,
            &mut history,
            IpcRequest::AddWall {
                level_id: "lvl-1".into(),
                start_x: 0.0,
                start_y: 0.0,
                end_x: 5.0,
                end_y: 0.0,
                thickness: 0.24,
                height: 2.5,
            },
        );
        assert!(resp.ok);
        assert_eq!(project.walls.len(), 1);

        let undo = execute_ipc_request(&mut project, &mut history, IpcRequest::Undo);
        assert!(undo.ok);
        assert_eq!(project.walls.len(), 0);

        let redo = execute_ipc_request(&mut project, &mut history, IpcRequest::Redo);
        assert!(redo.ok);
        assert_eq!(project.walls.len(), 1);
    }
}
