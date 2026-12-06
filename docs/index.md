# Homely 3D Documentation

<p align="center">
  <img src="assets/logo.png" alt="Homely 3D Logo" width="112" />
</p>

**Homely 3D** is a native, open-source 2D/3D room and building planner written in **100% Rust** using the **Bevy Engine** and **egui**.

---

## Documentation Index

- **[User Guide & Controls](user-guide.md)** — 2D/3D workflow, doors/windows, staircases, roofs, Home Assistant, AI Studio, and Pathtracing.
- **[Lua 5.4 Plugin System](plugins.md)** — Sandboxed `mlua` scripting API, parametric generators, and declarative `egui` panels.
- **[Mobile App Sync Specification](mobile-sync.md)** — Port `8089` HTTP/REST scan ingestion, QR pairing, and JSON payload schema.
- **[Architecture & Workspace](architecture.md)** — Crate structure (`homely-core`, `homely-viewer3d`, `homely-app`, `homely-mcp`), IPC bridge, and persistence formats.

---

## Key Features (Implemented)

- **Dual-Window Workflow:** Synchronized **2D Planner** and dedicated **3D Viewer** OS windows.
- **2-Point Wall Modeling & Bezier Curves:** Walls are modeled as 2-point segments with shared corners, mitered 2D/3D joints at any angle, and optional cubic Bezier curve handles.
- **Automatic Room Detection:** Enclosed spaces are detected automatically via planar-graph cycle traversal, displaying live area (`m²`) in 2D and floor slabs in 3D.
- **Doors & Windows Catalog:** Drag & drop doors and windows directly onto walls with automatic 2D architectural symbols, configurable swing direction, height from floor, and real 3D wall cutouts.
- **Whole-Building Move:** Move an entire connected building (walls, doors, windows, and interior furniture) independently on the same plan.
- **Scene Tree & History:** Photoshop-style **History** tab with jump-to-state, plus a **Scene Tree** grouped by detected rooms (`Walls`, `Openings`, `Furniture`) with custom naming for every object.
- **Native `.h3d` Persistence & Sweet Home 3D Support:** SQLite-backed `.h3d` / `.sh3x` archives, `.sh3d` import/export, `.sh3f`/`.sh3t` library import, plus SVG, glTF 2.0, OBJ, and 2D DXF.
- **Home Assistant & MCP Automation:** Live WebSocket entity sync & overlays (heatmaps, presence, openings), plus `homely-mcp` `stdio` server with live IPC bridge.
- **Lua 5.4 Plugins, Mobile Sync, Online CC0 Assets, AI Studio & Pathtracing:** Sandboxed `mlua` plugins, Port `8089` LiDAR/ARCore scan sync, Poly Haven/ambientCG browser, ComfyUI/local AI generators, and multi-bounce CPU pathtracing.
- **Bilingual UI:** Instant switching between **English** and **German**.

---

## Quick Start

```bash
git clone https://github.com/adromir/homely-3D.git
cd homely-3D
cargo run -p homely-app
```

Run the workspace test suite:

```bash
cargo test --workspace
```
