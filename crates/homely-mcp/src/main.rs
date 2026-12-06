//! Homely 3D Model Context Protocol (MCP) `stdio` server & IPC bridge (FR-29).
//!
//! Connects to a running `homely-app` instance via the platform IPC endpoint (Named Pipe on
//! Windows, Unix Domain Socket on Linux/macOS). When no GUI instance is running and a project
//! path is provided via `--project <path>` or `HOMELY_PROJECT`, falls back to headless `.sh3x`
//! or SQLite execution with lockfile protection.

use homely_core::command::CommandHistory;
use homely_core::db::{load_from_file, save_to_file};
use homely_core::ipc::{execute_ipc_request, send_ipc_request, IpcRequest, IpcResponse};
use homely_core::sh3x::{load_sh3x, save_sh3x};
use serde_json::{json, Value};
use std::io::{self, BufRead, Write};
use std::path::{Path, PathBuf};

fn main() {
    let args: Vec<String> = std::env::args().collect();
    if args.iter().any(|a| a == "--configure-claude") {
        match configure_claude_desktop() {
            Ok(path) => {
                println!("Configured Claude Desktop MCP at {}", path.display());
            }
            Err(err) => {
                eprintln!("Failed to configure Claude Desktop: {err}");
                std::process::exit(1);
            }
        }
        return;
    }

    let headless_project = parse_project_arg(&args)
        .or_else(|| std::env::var("HOMELY_PROJECT").ok().map(PathBuf::from));

    let stdin = io::stdin();
    let stdout = io::stdout();
    let mut out = io::BufWriter::new(stdout.lock());

    for line in stdin.lock().lines() {
        let Ok(line) = line else { break };
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        if let Some(resp) = handle_jsonrpc_line(trimmed, headless_project.as_deref()) {
            if let Ok(text) = serde_json::to_string(&resp) {
                let _ = writeln!(out, "{text}");
                let _ = out.flush();
            }
        }
    }
}

fn parse_project_arg(args: &[String]) -> Option<PathBuf> {
    let mut iter = args.iter();
    while let Some(arg) = iter.next() {
        if arg == "--project" {
            return iter.next().map(PathBuf::from);
        }
    }
    None
}

/// Handle a single JSON-RPC 2.0 request line, returning `None` for notifications.
pub fn handle_jsonrpc_line(line: &str, headless_project: Option<&Path>) -> Option<Value> {
    let req: Value = match serde_json::from_str(line) {
        Ok(v) => v,
        Err(e) => {
            return Some(json!({
                "jsonrpc": "2.0",
                "id": Value::Null,
                "error": { "code": -32700, "message": format!("Parse error: {e}") }
            }));
        }
    };

    let id = req.get("id").cloned();
    let method = req.get("method").and_then(|v| v.as_str()).unwrap_or("");
    let params = req.get("params").cloned().unwrap_or_else(|| json!({}));

    // Notifications without `id` do not receive a JSON-RPC response.
    id.as_ref()?;

    let result = match method {
        "initialize" => Ok(json!({
            "protocolVersion": "2024-11-05",
            "capabilities": { "tools": {} },
            "serverInfo": {
                "name": "homely-mcp",
                "version": env!("CARGO_PKG_VERSION")
            }
        })),
        "ping" => Ok(json!({})),
        "tools/list" => Ok(json!({ "tools": mcp_tool_definitions() })),
        "tools/call" => {
            let tool_name = params.get("name").and_then(|v| v.as_str()).unwrap_or("");
            let args = params.get("arguments").cloned().unwrap_or_else(|| json!({}));
            Ok(execute_mcp_tool(tool_name, args, headless_project))
        }
        other => Err((-32601, format!("Method not found: {other}"))),
    };

    Some(match result {
        Ok(res) => json!({
            "jsonrpc": "2.0",
            "id": id,
            "result": res
        }),
        Err((code, message)) => json!({
            "jsonrpc": "2.0",
            "id": id,
            "error": { "code": code, "message": message }
        }),
    })
}

fn mcp_tool_definitions() -> Value {
    json!([
        {
            "name": "get_project_summary",
            "description": "Get counts of levels, walls, openings, furniture, staircases, shapes, and camera waypoints.",
            "inputSchema": { "type": "object", "properties": {} }
        },
        {
            "name": "list_levels",
            "description": "List all building levels/stories in the project.",
            "inputSchema": { "type": "object", "properties": {} }
        },
        {
            "name": "add_level",
            "description": "Add a new building level.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "name": { "type": "string" },
                    "elevation": { "type": "number" },
                    "height": { "type": "number" },
                    "floor_slab_thickness": { "type": "number" }
                },
                "required": ["name", "elevation", "height"]
            }
        },
        {
            "name": "list_walls",
            "description": "List walls (optionally filtered by level_id).",
            "inputSchema": {
                "type": "object",
                "properties": { "level_id": { "type": "string" } }
            }
        },
        {
            "name": "add_wall",
            "description": "Create a straight wall segment on a level.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "level_id": { "type": "string" },
                    "start_x": { "type": "number" },
                    "start_y": { "type": "number" },
                    "end_x": { "type": "number" },
                    "end_y": { "type": "number" },
                    "thickness": { "type": "number" },
                    "height": { "type": "number" }
                },
                "required": ["level_id", "start_x", "start_y", "end_x", "end_y"]
            }
        },
        {
            "name": "remove_wall",
            "description": "Remove a wall by ID.",
            "inputSchema": {
                "type": "object",
                "properties": { "wall_id": { "type": "string" } },
                "required": ["wall_id"]
            }
        },
        {
            "name": "add_opening",
            "description": "Insert a door, window, or cutout into a wall.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "wall_id": { "type": "string" },
                    "kind": { "type": "string", "enum": ["door", "window", "cutout"] },
                    "segment_t": { "type": "number" },
                    "width": { "type": "number" },
                    "height": { "type": "number" },
                    "elevation": { "type": "number" }
                },
                "required": ["wall_id", "kind", "width", "height"]
            }
        },
        {
            "name": "list_furniture",
            "description": "List placed furniture items.",
            "inputSchema": {
                "type": "object",
                "properties": { "level_id": { "type": "string" } }
            }
        },
        {
            "name": "place_furniture",
            "description": "Place a furniture item in a level.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "level_id": { "type": "string" },
                    "catalog_item_id": { "type": "string" },
                    "name": { "type": "string" },
                    "pos_x": { "type": "number" },
                    "pos_y": { "type": "number" },
                    "pos_z": { "type": "number" },
                    "rot_y": { "type": "number" }
                },
                "required": ["level_id", "catalog_item_id", "name", "pos_x", "pos_y", "pos_z"]
            }
        },
        {
            "name": "remove_furniture",
            "description": "Remove a placed furniture item by ID.",
            "inputSchema": {
                "type": "object",
                "properties": { "item_id": { "type": "string" } },
                "required": ["item_id"]
            }
        },
        {
            "name": "list_rooms",
            "description": "Detect and list enclosed rooms with area and volume.",
            "inputSchema": {
                "type": "object",
                "properties": { "level_id": { "type": "string" } }
            }
        },
        {
            "name": "undo",
            "description": "Undo the last project command.",
            "inputSchema": { "type": "object", "properties": {} }
        },
        {
            "name": "redo",
            "description": "Redo the last undone project command.",
            "inputSchema": { "type": "object", "properties": {} }
        },
        {
            "name": "export_svg",
            "description": "Export 2D floorplan as scaled SVG.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "path": { "type": "string" },
                    "scale": { "type": "number" }
                },
                "required": ["path"]
            }
        },
        {
            "name": "export_gltf",
            "description": "Export 3D scene as glTF 2.0 (.gltf) with Home Assistant extras.",
            "inputSchema": {
                "type": "object",
                "properties": { "path": { "type": "string" } },
                "required": ["path"]
            }
        },
        {
            "name": "export_obj",
            "description": "Export 3D scene as Wavefront OBJ.",
            "inputSchema": {
                "type": "object",
                "properties": { "path": { "type": "string" } },
                "required": ["path"]
            }
        },
        {
            "name": "export_dxf",
            "description": "Export 2D floorplan as DXF.",
            "inputSchema": {
                "type": "object",
                "properties": { "path": { "type": "string" } },
                "required": ["path"]
            }
        },
        {
            "name": "configure_desktop_client",
            "description": "Auto-register homely-mcp in Claude Desktop configuration for the current OS.",
            "inputSchema": { "type": "object", "properties": {} }
        }
    ])
}

fn execute_mcp_tool(tool_name: &str, args: Value, headless_project: Option<&Path>) -> Value {
    if tool_name == "configure_desktop_client" {
        return match configure_claude_desktop() {
            Ok(p) => mcp_text_result(false, format!("Configured Claude Desktop at {}", p.display())),
            Err(e) => mcp_text_result(true, format!("Configuration failed: {e}")),
        };
    }

    let req_json = json!({
        "method": tool_name,
        "params": args
    });
    let req: IpcRequest = match serde_json::from_value(req_json) {
        Ok(r) => r,
        Err(e) => return mcp_text_result(true, format!("Invalid tool arguments for '{tool_name}': {e}")),
    };

    let resp = dispatch_request(req, headless_project);
    if resp.ok {
        mcp_text_result(
            false,
            serde_json::to_string_pretty(&resp.data).unwrap_or_else(|_| "{}".into()),
        )
    } else {
        mcp_text_result(true, resp.error.unwrap_or_else(|| "Unknown error".into()))
    }
}

fn mcp_text_result(is_error: bool, text: String) -> Value {
    json!({
        "content": [{ "type": "text", "text": text }],
        "isError": is_error
    })
}

fn dispatch_request(req: IpcRequest, headless_project: Option<&Path>) -> IpcResponse {
    match send_ipc_request(&req) {
        Ok(resp) => resp,
        Err(ipc_err) => {
            let Some(path) = headless_project else {
                return IpcResponse::err(format!(
                    "Live IPC failed ({ipc_err}) and no --project / HOMELY_PROJECT headless path was provided."
                ));
            };
            execute_headless(path, req)
        }
    }
}

fn execute_headless(path: &Path, req: IpcRequest) -> IpcResponse {
    let lock_path = path.with_extension("lock");
    if std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&lock_path)
        .is_err()
    {
        return IpcResponse::err(format!("Project is locked by {}", lock_path.display()));
    }

    let result = (|| {
        let ext = path
            .extension()
            .and_then(|e| e.to_str())
            .unwrap_or("")
            .to_ascii_lowercase();
        let mut project = if ext == "sh3x" {
            load_sh3x(path).map_err(|e| e.to_string())?
        } else {
            load_from_file(path).map_err(|e| e.to_string())?
        };
        let mut history = CommandHistory::default();
        let mutating = req.is_mutating();
        let resp = execute_ipc_request(&mut project, &mut history, req);
        if mutating && resp.ok {
            if ext == "sh3x" {
                save_sh3x(&project, path).map_err(|e| e.to_string())?;
            } else {
                save_to_file(&project, path).map_err(|e| e.to_string())?;
            }
        }
        Ok::<IpcResponse, String>(resp)
    })();

    let _ = std::fs::remove_file(&lock_path);
    match result {
        Ok(r) => r,
        Err(e) => IpcResponse::err(e),
    }
}

/// Detect the Claude Desktop config path for Windows, macOS, or Linux and register `homely-mcp`.
pub fn configure_claude_desktop() -> Result<PathBuf, String> {
    let config_path = claude_desktop_config_path()
        .ok_or_else(|| "Could not determine user config directory".to_string())?;
    if let Some(parent) = config_path.parent() {
        std::fs::create_dir_all(parent).map_err(|e| e.to_string())?;
    }

    let mut root: Value = if config_path.exists() {
        let raw = std::fs::read_to_string(&config_path).map_err(|e| e.to_string())?;
        serde_json::from_str(&raw).unwrap_or_else(|_| json!({}))
    } else {
        json!({})
    };

    let exe_path = std::env::current_exe()
        .map(|p| p.to_string_lossy().into_owned())
        .unwrap_or_else(|_| "homely-mcp".into());

    let obj = root
        .as_object_mut()
        .ok_or_else(|| "Invalid JSON root in config".to_string())?;
    let servers = obj
        .entry("mcpServers")
        .or_insert_with(|| json!({}))
        .as_object_mut()
        .ok_or_else(|| "mcpServers is not an object".to_string())?;
    servers.insert(
        "homely-3d".into(),
        json!({
            "command": exe_path,
            "args": []
        }),
    );

    let pretty = serde_json::to_string_pretty(&root).map_err(|e| e.to_string())?;
    std::fs::write(&config_path, pretty).map_err(|e| e.to_string())?;
    Ok(config_path)
}

fn claude_desktop_config_path() -> Option<PathBuf> {
    #[cfg(target_os = "windows")]
    {
        std::env::var_os("APPDATA")
            .map(PathBuf::from)
            .map(|p| p.join("Claude").join("claude_desktop_config.json"))
    }
    #[cfg(target_os = "macos")]
    {
        std::env::var_os("HOME").map(PathBuf::from).map(|p| {
            p.join("Library")
                .join("Application Support")
                .join("Claude")
                .join("claude_desktop_config.json")
        })
    }
    #[cfg(all(not(target_os = "windows"), not(target_os = "macos")))]
    {
        std::env::var_os("HOME")
            .map(PathBuf::from)
            .map(|p| p.join(".config").join("Claude").join("claude_desktop_config.json"))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use homely_core::{Level, Project};

    #[test]
    fn mcp_initialize_and_headless_wall_creation() {
        let dir = std::env::temp_dir();
        let path = dir.join("homely_mcp_test.sh3x");
        let _ = std::fs::remove_file(&path);

        let mut proj = Project {
            name: "MCP Test".into(),
            ..Default::default()
        };
        proj.levels.push(Level {
            id: "lvl-1".into(),
            name: "EG".into(),
            elevation: 0.0,
            height: 2.5,
            floor_slab_thickness: 0.2,
            sort_order: 0,
        });
        save_sh3x(&proj, &path).unwrap();

        let init = handle_jsonrpc_line(
            r#"{"jsonrpc":"2.0","id":1,"method":"initialize","params":{}}"#,
            Some(&path),
        )
        .unwrap();
        assert_eq!(init["result"]["serverInfo"]["name"], "homely-mcp");

        let tools = handle_jsonrpc_line(
            r#"{"jsonrpc":"2.0","id":2,"method":"tools/list","params":{}}"#,
            Some(&path),
        )
        .unwrap();
        assert!(!tools["result"]["tools"].as_array().unwrap().is_empty());

        let call = handle_jsonrpc_line(
            r#"{"jsonrpc":"2.0","id":3,"method":"tools/call","params":{"name":"add_wall","arguments":{"level_id":"lvl-1","start_x":0,"start_y":0,"end_x":4,"end_y":0}}}"#,
            Some(&path),
        )
        .unwrap();
        assert_eq!(call["result"]["isError"], false);

        let reloaded = load_sh3x(&path).unwrap();
        assert_eq!(reloaded.walls.len(), 1);
        let _ = std::fs::remove_file(&path);
    }
}
