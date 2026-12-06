# Architecture & Workspace

Homely 3D is structured as a modular **Cargo Workspace** so core CAD logic, 3D rendering, desktop UI, and external integrations stay cleanly decoupled.

---

## Workspace Crates

| Crate | Purpose | Key Dependencies |
| :--- | :--- | :--- |
| `homely-core` | Headless data model, command history, SQLite/`.h3d`/`.sh3x`/`.sh3d` persistence, 2D poly-Bezier geometry, room detection, SVG/glTF/OBJ/DXF export, IPC, Lua 5.4 sandbox (`mlua`), Home Assistant model, Mobile-Sync HTTP server, Online CC0 downloader, AI job queue, and CPU pathtracer. | `rusqlite`, `serde`, `zip`, `mlua`, `tiny_http`, `qrcode`, `ureq`, `sha2` |
| `homely-viewer3d` | Dedicated Bevy 3D viewer plugin (`Viewer3dPlugin`), spawning the 3D window, orbit/walkthrough camera, terrain, roofs, staircases, parametric shapes, and mitered 3D walls. | `bevy`, `homely-core` |
| `homely-app` | Desktop launcher combining the `egui_dock` 2D planner UI, live IPC bridge, Home Assistant WebSocket worker, and `Viewer3dPlugin`. | `bevy`, `bevy_egui`, `egui_dock`, `tungstenite`, `rfd`, `image`, `winit` |
| `homely-mcp` | Model Context Protocol (`stdio`) server with live Named Pipe / Unix Socket IPC bridge to `homely-app` and headless `.sh3x`/SQLite fallback. | `homely-core`, `serde_json` |

---

## Coordinate System & Units

- **Scale:** `1.0` unit = `1.0` meter.
- **2D Floorplan:** Top-left `(0.0, 0.0)` origin, non-negative coordinates `[0..plan_width] × [0..plan_height]`.
- **3D Scene (Bevy / glTF Y-up):** `X` = width, `Y` = height above level floor, `Z` = depth.
- **Angles:** Radians.

---

## Core Design Principles

1. **Runtime Single Source of Truth:** The in-memory `Project` struct + `CommandHistory` in `homely-core` drive both 2D and 3D views deterministically; SQLite (WAL mode) inside `.h3d` ZIP archives serves as the persistence layer.
2. **2-Point Walls & Planar Graph:** Every wall is a 2-point segment (`A -> B`) with optional Bezier handles. Rooms are detected dynamically via a half-edge minimal-cycle walk (`homely_core::rooms::detect_rooms`), and buildings are grouped by connected wall components (`collect_connected_building_walls`).
3. **Mitered Corners & Non-Boolean Cutouts:** Wall offsets (`compute_level_wall_offsets`) miter shared endpoints cleanly in both 2D and 3D, and door/window cutouts slice wall polylines into sill/lintel spans without fragile 3D boolean CSG failures.
