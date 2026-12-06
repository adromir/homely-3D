# Lua 5.4 Plugin System

Homely 3D includes an embedded **Lua 5.4** plugin runtime powered by `mlua` (vendored, zero external runtime dependencies). Plugins allow you to automate floorplan creation, register custom parametric generators, and add declarative `egui` tool panels.

---

## 1. Security Sandbox

Plugins execute inside a restricted Lua 5.4 VM (`homely_core::plugins::LuaPluginHost`):

- **Allowed standard libraries:** `table`, `string`, `math`, `utf8`
- **Blocked standard libraries:** `os`, `io`, `package`, `debug`

Scripts cannot execute shell commands, load native shared libraries, or read/write arbitrary files on the host filesystem.

---

## 2. Loading & Running Plugins

- **Auto-discovery folder:** Place `.lua` files in the `plugins/` directory next to the working directory.
- **In the UI:** Click **🧩 Plugins** in the top toolbar to open the **Lua Plugins & Console** window:
  - **Load plugins/*.lua** — loads and executes all `.lua` files in `plugins/`.
  - **Run Script** — executes the Lua code currently in the built-in editor.
  - **Registered Generators** — displays a button for every generator registered via `homely.register_generator`.
  - **Declarative Panels** — renders every UI panel registered via `homely.register_panel`.
- **Undo/Redo integration:** All geometry and furniture mutations queued during a script or generator run are committed as a single `ProjectCommand::Batch` entry in `CommandHistory` (`Ctrl+Z` / `Ctrl+Y`).

---

## 3. Lua API Reference (`homely.*`)

### `homely.project` (read-only table)

Populated before each script execution:

| Field | Type | Description |
| :--- | :--- | :--- |
| `homely.project.name` | `string` | Current project name |
| `homely.project.levels` | `number` | Number of building levels |
| `homely.project.walls` | `number` | Number of walls |
| `homely.project.active_level_id` | `string` | ID of the primary/active level (e.g. `"lvl-0"`) |

### `homely.log(message)`

Appends `message` (`string`) to the Plugin Console log output.

### `homely.add_wall(level_id, x0, y0, x1, y1 [, thickness [, height]]) -> wall_id`

Queues a straight 2-point wall on `level_id`:

- `x0, y0, x1, y1`: Coordinates in **meters** (`number`).
- `thickness` *(optional)*: Wall thickness in meters (default `0.24`).
- `height` *(optional)*: Wall height in meters (default `2.5`).
- Returns the generated wall ID (`string`).

### `homely.place_furniture(level_id, catalog_id, name, x, y, z [, rot_y]) -> item_id`

Queues a furniture item on `level_id`:

- `catalog_id`: Built-in or imported catalog ID (e.g. `"cat-furn-sofa"`, `"cat-furn-table"`).
- `name`: Display label (`string`).
- `x, y, z`: 3D position in meters (`y` = elevation above floor).
- `rot_y` *(optional)*: Yaw rotation in **radians** (default `0.0`).
- Returns the generated furniture ID (`string`).

### `homely.register_generator(name, fn)`

Registers a named Lua callback `fn()` that appears as a clickable button under **Registered Generators** in the Plugin window.

### `homely.register_panel(title, widgets)`

Registers (or replaces by `title`) a declarative UI panel rendered with `egui`. `widgets` is a Lua array of tables:

| `type` | Required / Optional Fields | Description |
| :--- | :--- | :--- |
| `"label"` | `text` (`string`) | Static text label |
| `"button"` | `id` (`string`), `label` (`string`) | Action button |
| `"checkbox"` | `key` (`string`), `label` (`string`), `value` (`boolean`) | Boolean toggle |
| `"slider"` | `key` (`string`), `label` (`string`), `value` (`number`), `min` (`number`), `max` (`number`) | Numeric slider |

---

## 4. Example Plugin (`plugins/room_helper.lua`)

```lua
homely.log("Loaded Room Helper plugin")

-- Register a declarative panel
homely.register_panel("Room Helper", {
    { type = "label", text = "Quickly generate a 4x3m starter room" },
    { type = "slider", key = "wall_h", label = "Wall Height (m)", value = 2.6, min = 2.0, max = 4.0 },
    { type = "checkbox", key = "add_sofa", label = "Include Sofa", value = true },
})

-- Register a one-click generator
homely.register_generator("Create 4x3m Room", function()
    local lvl = homely.project.active_level_id
    homely.add_wall(lvl, 2.0, 2.0, 6.0, 2.0, 0.24, 2.6)
    homely.add_wall(lvl, 6.0, 2.0, 6.0, 5.0, 0.24, 2.6)
    homely.add_wall(lvl, 6.0, 5.0, 2.0, 5.0, 0.24, 2.6)
    homely.add_wall(lvl, 2.0, 5.0, 2.0, 2.0, 0.24, 2.6)
    homely.place_furniture(lvl, "cat-furn-sofa", "Sofa", 4.0, 0.0, 3.5, 0.0)
    homely.log("Created 4x3m room with sofa")
end)
```
