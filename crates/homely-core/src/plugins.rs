//! Sandboxed Lua 5.4 plugin runtime (`mlua`) with lifecycle hooks and declarative UI (FR-34, NFR-05).
//!
//! Only safe standard libraries (`table`, `string`, `math`, `utf8`) are loaded; `os`, `io`,
//! `package`, and `debug` are omitted so plugins cannot access the host filesystem or OS.

use crate::command::{CommandHistory, ProjectCommand};
use crate::{FurnitureItem, PointType, Project, SurfaceFinish, Transform3D, Wall, WallAnchorPoint};
use mlua::{Lua, StdLib, Table, Value};
use std::path::Path;
use std::sync::{Arc, Mutex};

/// Declarative widget emitted by a Lua plugin panel.
#[derive(Debug, Clone, PartialEq)]
pub enum PluginWidget {
    Label(String),
    Button { id: String, label: String },
    Checkbox { key: String, label: String, value: bool },
    Slider { key: String, label: String, value: f64, min: f64, max: f64 },
}

/// Declarative UI panel registered by a Lua plugin.
#[derive(Debug, Clone, PartialEq)]
pub struct PluginPanel {
    pub title: String,
    pub widgets: Vec<PluginWidget>,
}

#[derive(Default)]
struct SharedPluginQueues {
    logs: Vec<String>,
    pending_commands: Vec<ProjectCommand>,
    generators: Vec<String>,
    panels: Vec<PluginPanel>,
}

/// Sandboxed Lua plugin host for Homely 3D.
pub struct LuaPluginHost {
    lua: Mutex<Lua>,
    queues: Arc<Mutex<SharedPluginQueues>>,
}

impl Default for LuaPluginHost {
    fn default() -> Self {
        Self::new().expect("failed to initialize sandboxed Lua 5.4 VM")
    }
}

impl LuaPluginHost {
    pub fn new() -> Result<Self, String> {
        let libs = StdLib::TABLE | StdLib::STRING | StdLib::MATH | StdLib::UTF8;
        let lua = Lua::new_with(libs, mlua::LuaOptions::default()).map_err(|e| e.to_string())?;
        let _ = lua.set_memory_limit(16 * 1024 * 1024);
        let queues = Arc::new(Mutex::new(SharedPluginQueues::default()));

        {
            let globals = lua.globals();
            let homely = lua.create_table().map_err(|e| e.to_string())?;

            let q_log = queues.clone();
            homely
                .set(
                    "log",
                    lua.create_function(move |_, msg: String| {
                        if let Ok(mut q) = q_log.lock() {
                            q.logs.push(msg);
                        }
                        Ok(())
                    })
                    .map_err(|e| e.to_string())?,
                )
                .map_err(|e| e.to_string())?;

            let q_wall = queues.clone();
            homely
                .set(
                    "add_wall",
                    lua.create_function(
                        move |_,
                              (level_id, x0, y0, x1, y1, thickness, height): (
                            String,
                            f64,
                            f64,
                            f64,
                            f64,
                            Option<f64>,
                            Option<f64>,
                        )| {
                            let t = thickness.unwrap_or(0.24);
                            let h = height.unwrap_or(2.5);
                            if !(x0.is_finite()
                                && y0.is_finite()
                                && x1.is_finite()
                                && y1.is_finite()
                                && t.is_finite()
                                && h.is_finite())
                            {
                                return Err(mlua::Error::external(
                                    "non-finite coordinates in homely.add_wall",
                                ));
                            }
                            let mut q = q_wall
                                .lock()
                                .map_err(|_| mlua::Error::external("plugin queue poisoned"))?;
                            let idx = q.pending_commands.len() + 1;
                            let wid = format!("lua-wall-{idx}");
                            q.pending_commands.push(ProjectCommand::AddWall(Wall {
                                id: wid.clone(),
                                name: format!("Lua Wall {idx}"),
                                level_id,
                                is_closed_loop: false,
                                thickness: t.clamp(0.05, 1.0),
                                start_height: h.clamp(0.5, 10.0),
                                end_height: h.clamp(0.5, 10.0),
                                side_a_finish: SurfaceFinish::default_wall(),
                                side_b_finish: SurfaceFinish::default_wall(),
                                anchors: vec![
                                    WallAnchorPoint {
                                        id: format!("{wid}-a0"),
                                        pos_x: x0,
                                        pos_y: y0,
                                        handle_in_x: None,
                                        handle_in_y: None,
                                        handle_out_x: None,
                                        handle_out_y: None,
                                        point_type: PointType::Corner,
                                    },
                                    WallAnchorPoint {
                                        id: format!("{wid}-a1"),
                                        pos_x: x1,
                                        pos_y: y1,
                                        handle_in_x: None,
                                        handle_in_y: None,
                                        handle_out_x: None,
                                        handle_out_y: None,
                                        point_type: PointType::Corner,
                                    },
                                ],
                            }));
                            Ok(wid)
                        },
                    )
                    .map_err(|e| e.to_string())?,
                )
                .map_err(|e| e.to_string())?;

            let q_furn = queues.clone();
            homely
                .set(
                    "place_furniture",
                    lua.create_function(
                        move |_,
                              (level_id, catalog_id, name, x, y, z, rot_y): (
                            String,
                            String,
                            String,
                            f64,
                            f64,
                            f64,
                            Option<f64>,
                        )| {
                            let ry = rot_y.unwrap_or(0.0);
                            if !(x.is_finite() && y.is_finite() && z.is_finite() && ry.is_finite()) {
                                return Err(mlua::Error::external(
                                    "non-finite transform in homely.place_furniture",
                                ));
                            }
                            let mut q = q_furn
                                .lock()
                                .map_err(|_| mlua::Error::external("plugin queue poisoned"))?;
                            let idx = q.pending_commands.len() + 1;
                            let fid = format!("lua-furn-{idx}");
                            q.pending_commands
                                .push(ProjectCommand::PlaceFurniture(FurnitureItem {
                                    id: fid.clone(),
                                    name,
                                    level_id,
                                    catalog_item_id: catalog_id,
                                    asset_id: None,
                                    transform: Transform3D {
                                        pos_x: x,
                                        pos_y: y,
                                        pos_z: z,
                                        rot_y: ry,
                                        ..Transform3D::default()
                                    },
                                    wall_mount_wall_id: None,
                                    ha_binding_json: None,
                                }));
                            Ok(fid)
                        },
                    )
                    .map_err(|e| e.to_string())?,
                )
                .map_err(|e| e.to_string())?;

            let q_gen = queues.clone();
            homely
                .set(
                    "register_generator",
                    lua.create_function(move |lua_ctx, (name, func): (String, mlua::Function)| {
                        lua_ctx
                            .globals()
                            .set(format!("__homely_gen_{name}"), func)?;
                        if let Ok(mut q) = q_gen.lock() {
                            if !q.generators.contains(&name) {
                                q.generators.push(name);
                            }
                        }
                        Ok(())
                    })
                    .map_err(|e| e.to_string())?,
                )
                .map_err(|e| e.to_string())?;

            let q_panel = queues.clone();
            homely
                .set(
                    "register_panel",
                    lua.create_function(move |_, (title, widgets_tbl): (String, Table)| {
                        let mut widgets = Vec::new();
                        for pair in widgets_tbl.sequence_values::<Table>() {
                            let w = pair?;
                            let kind: String = w.get("type").unwrap_or_default();
                            match kind.as_str() {
                                "label" => {
                                    let text: String = w.get("text").unwrap_or_default();
                                    widgets.push(PluginWidget::Label(text));
                                }
                                "button" => {
                                    let id: String = w.get("id").unwrap_or_default();
                                    let label: String = w.get("label").unwrap_or_default();
                                    widgets.push(PluginWidget::Button { id, label });
                                }
                                "checkbox" => {
                                    let key: String = w.get("key").unwrap_or_default();
                                    let label: String = w.get("label").unwrap_or_default();
                                    let value: bool = w.get("value").unwrap_or(false);
                                    widgets.push(PluginWidget::Checkbox { key, label, value });
                                }
                                "slider" => {
                                    let key: String = w.get("key").unwrap_or_default();
                                    let label: String = w.get("label").unwrap_or_default();
                                    let value: f64 = w.get("value").unwrap_or(0.0);
                                    let min: f64 = w.get("min").unwrap_or(0.0);
                                    let max: f64 = w.get("max").unwrap_or(10.0);
                                    widgets.push(PluginWidget::Slider {
                                        key,
                                        label,
                                        value,
                                        min,
                                        max,
                                    });
                                }
                                _ => {}
                            }
                        }
                        if let Ok(mut q) = q_panel.lock() {
                            q.panels.retain(|p| p.title != title);
                            q.panels.push(PluginPanel { title, widgets });
                        }
                        Ok(())
                    })
                    .map_err(|e| e.to_string())?,
                )
                .map_err(|e| e.to_string())?;

            globals.set("homely", homely).map_err(|e| e.to_string())?;
        }

        Ok(Self {
            lua: Mutex::new(lua),
            queues,
        })
    }

    /// Execute a Lua script string inside the sandbox and apply any queued commands to `project`.
    pub fn run_script(
        &self,
        script: &str,
        project: &mut Project,
        history: &mut CommandHistory,
    ) -> Result<(), String> {
        {
            let lua = self.lua.lock().map_err(|e| e.to_string())?;
            let summary = lua.create_table().map_err(|e| e.to_string())?;
            summary.set("name", project.name.clone()).map_err(|e| e.to_string())?;
            summary.set("levels", project.levels.len()).map_err(|e| e.to_string())?;
            summary.set("walls", project.walls.len()).map_err(|e| e.to_string())?;
            summary
                .set(
                    "active_level_id",
                    project
                        .levels
                        .first()
                        .map(|l| l.id.clone())
                        .unwrap_or_else(|| "lvl-0".into()),
                )
                .map_err(|e| e.to_string())?;
            let homely: Table = lua.globals().get("homely").map_err(|e| e.to_string())?;
            homely.set("project", summary).map_err(|e| e.to_string())?;
            lua.load(script).exec().map_err(|e| e.to_string())?;
        }
        self.flush_commands(project, history)
    }

    /// Invoke a registered generator function by name.
    pub fn run_generator(
        &self,
        name: &str,
        project: &mut Project,
        history: &mut CommandHistory,
    ) -> Result<(), String> {
        {
            let lua = self.lua.lock().map_err(|e| e.to_string())?;
            let func_val: Value = lua
                .globals()
                .get(format!("__homely_gen_{name}"))
                .map_err(|e| e.to_string())?;
            if let Value::Function(func) = func_val {
                func.call::<()>(()).map_err(|e| e.to_string())?;
            } else {
                return Err(format!("Generator '{name}' not found"));
            }
        }
        self.flush_commands(project, history)
    }

    /// Load and execute all `.lua` files in `dir`.
    pub fn load_plugins_dir(
        &self,
        dir: &Path,
        project: &mut Project,
        history: &mut CommandHistory,
    ) -> Result<usize, String> {
        if !dir.exists() {
            return Ok(0);
        }
        let mut count = 0;
        let entries = std::fs::read_dir(dir).map_err(|e| e.to_string())?;
        for entry in entries.flatten() {
            let path = entry.path();
            if path.extension().and_then(|e| e.to_str()) == Some("lua") {
                let src = std::fs::read_to_string(&path).map_err(|e| e.to_string())?;
                self.run_script(&src, project, history)?;
                count += 1;
            }
        }
        Ok(count)
    }

    fn flush_commands(
        &self,
        project: &mut Project,
        history: &mut CommandHistory,
    ) -> Result<(), String> {
        let cmds: Vec<ProjectCommand> = {
            let mut q = self.queues.lock().map_err(|e| e.to_string())?;
            std::mem::take(&mut q.pending_commands)
        };
        if !cmds.is_empty() {
            history
                .execute(project, ProjectCommand::Batch(cmds))
                .map_err(|e| e.to_string())?;
        }
        Ok(())
    }

    pub fn logs(&self) -> Vec<String> {
        self.queues
            .lock()
            .map(|q| q.logs.clone())
            .unwrap_or_default()
    }

    pub fn generators(&self) -> Vec<String> {
        self.queues
            .lock()
            .map(|q| q.generators.clone())
            .unwrap_or_default()
    }

    pub fn panels(&self) -> Vec<PluginPanel> {
        self.queues
            .lock()
            .map(|q| q.panels.clone())
            .unwrap_or_default()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::Level;

    #[test]
    fn lua_sandbox_blocks_os_io_and_creates_walls_and_panels() {
        let host = LuaPluginHost::new().unwrap();
        let mut project = Project::default();
        let mut history = CommandHistory::default();
        project.levels.push(Level {
            id: "lvl-0".into(),
            name: "EG".into(),
            elevation: 0.0,
            height: 2.5,
            floor_slab_thickness: 0.2,
            sort_order: 0,
        });

        // Sandbox must block os and io
        let blocked = host.run_script("return os.execute('echo hi')", &mut project, &mut history);
        assert!(blocked.is_err());
        let blocked_io = host.run_script("return io.open('x', 'r')", &mut project, &mut history);
        assert!(blocked_io.is_err());

        // Safe API works
        let script = r#"
            homely.log("Hello from Lua")
            homely.add_wall(homely.project.active_level_id, 0, 0, 3, 0, 0.24, 2.5)
            homely.register_panel("Room Tools", {
                { type = "label", text = "Quick Box" },
                { type = "slider", key = "w", label = "Width", value = 3.0, min = 1.0, max = 10.0 }
            })
            homely.register_generator("AddChair", function()
                homely.place_furniture("lvl-0", "cat-furn-sofa", "Lua Sofa", 1.5, 0.0, 1.5, 0.0)
            end)
        "#;
        host.run_script(script, &mut project, &mut history).unwrap();
        assert_eq!(project.walls.len(), 1);
        assert_eq!(host.logs(), vec!["Hello from Lua"]);
        assert_eq!(host.panels().len(), 1);
        assert_eq!(host.generators(), vec!["AddChair"]);

        host.run_generator("AddChair", &mut project, &mut history)
            .unwrap();
        assert_eq!(project.furniture.len(), 1);
    }
}
