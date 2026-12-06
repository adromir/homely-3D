//! Editor state and project command helpers for `homely-app`.

use crate::i18n::Lang;
use bevy::prelude::*;
use bevy_egui::egui;
use homely_core::command::{CommandHistory, ProjectCommand};
use homely_core::{
    builtin_catalog, BuildingPreset, CatalogItem, Level, PointType, Project, UnitSystem, Wall,
    WallAnchorPoint,
};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DragHandleKind {
    Anchor,
    HandleIn,
    HandleOut,
}

#[derive(Debug, Clone)]
pub struct DragAnchorState {
    pub wall_id: String,
    pub anchor_index: usize,
    pub kind: DragHandleKind,
    pub original_anchor: WallAnchorPoint,
    /// Other `(wall_id, anchor_index, original_anchor)` sharing the exact same corner position.
    pub linked_anchors: Vec<(String, usize, WallAnchorPoint)>,
}

#[derive(Debug, Clone)]
pub enum ContextMenuKind {
    Point {
        wall_id: String,
        anchor_index: usize,
    },
    Wall {
        wall_id: String,
        wx: f64,
        wy: f64,
    },
    Opening {
        opening_id: String,
    },
}

#[derive(Debug, Clone)]
pub struct ContextMenuState {
    pub screen_pos: egui::Pos2,
    pub kind: ContextMenuKind,
}

#[derive(Debug, Clone)]
pub struct ProjectDialogState {
    pub is_new: bool,
    pub name: String,
    pub path: String,
    pub unit_system: UnitSystem,
    pub building_preset: BuildingPreset,
    pub plan_width: f64,
    pub plan_height: f64,
    pub wall_thickness: f32,
    pub wall_height: f32,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum ToolMode {
    #[default]
    Select,
    DrawWallPoint,
    MarqueeSelect,
    DrawFloorZone,
    DrawExteriorArea,
    DrawPathway,
    PlaceStaircase,
    PlaceShape,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum GpuProfile {
    #[default]
    DedicatedHighPerf,
    IntegratedPowerSaver,
    Auto,
    CustomAdapter,
}

impl GpuProfile {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::DedicatedHighPerf => "dgpu",
            Self::IntegratedPowerSaver => "igpu",
            Self::Auto => "auto",
            Self::CustomAdapter => "custom",
        }
    }

    pub fn parse(s: &str) -> Self {
        match s.trim() {
            "igpu" => Self::IntegratedPowerSaver,
            "auto" => Self::Auto,
            "custom" => Self::CustomAdapter,
            _ => Self::DedicatedHighPerf,
        }
    }
}

const GPU_PREFS_PATH: &str = "homely_gpu_prefs.cfg";

pub fn load_gpu_prefs() -> (GpuProfile, String) {
    let Ok(text) = std::fs::read_to_string(GPU_PREFS_PATH) else {
        return (GpuProfile::DedicatedHighPerf, String::new());
    };
    let mut profile = GpuProfile::DedicatedHighPerf;
    let mut adapter = String::new();
    for line in text.lines() {
        if let Some(val) = line.strip_prefix("profile=") {
            profile = GpuProfile::parse(val);
        } else if let Some(val) = line.strip_prefix("adapter=") {
            adapter = val.trim().to_string();
        }
    }
    (profile, adapter)
}

pub fn save_gpu_prefs(profile: GpuProfile, custom_adapter: &str) {
    let content = format!(
        "profile={}\nadapter={}\n",
        profile.as_str(),
        custom_adapter.trim()
    );
    let _ = std::fs::write(GPU_PREFS_PATH, content);
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PolyEditTarget {
    FloorZone(String),
    ExteriorArea(String),
    Pathway(String),
}

#[derive(Debug, Clone)]
pub struct BuildingDragState {
    pub wall_ids: Vec<String>,
    pub furniture_ids: Vec<String>,
    pub start_world: (f64, f64),
    pub applied_dx: f64,
    pub applied_dy: f64,
    pub click_to_place: bool,
}

/// Central Bevy resource holding the active project, undo/redo history, and 2D/3D editor state.
#[derive(Resource)]
pub struct EditorState {
    pub lang: Lang,
    pub project: Project,
    pub history: CommandHistory,
    pub active_level_id: String,
    pub tool_mode: ToolMode,
    pub selected_wall_id: Option<String>,
    pub selected_anchor_index: Option<usize>,
    pub selected_opening_id: Option<String>,
    pub selected_furniture_id: Option<String>,
    pub dragging_furniture_id: Option<String>,
    pub selected_staircase_id: Option<String>,
    pub dragging_staircase_id: Option<String>,
    pub selected_shape_id: Option<String>,
    pub dragging_shape_id: Option<String>,
    pub selected_room_sig: Option<String>,
    pub selected_floor_zone_id: Option<String>,
    pub selected_exterior_area_id: Option<String>,
    pub selected_pathway_id: Option<String>,
    pub selection_box: Option<((f64, f64), (f64, f64))>,
    pub floor_zone_points: Vec<(f64, f64)>,
    pub exterior_draw_points: Vec<(f64, f64)>,
    pub dragging_poly_handle: Option<(PolyEditTarget, usize, DragHandleKind)>,
    pub selected_group_wall_ids: Vec<String>,
    pub selected_group_furniture_ids: Vec<String>,
    pub drag_state: Option<DragAnchorState>,
    pub building_drag: Option<BuildingDragState>,
    pub project_dialog: Option<ProjectDialogState>,
    pub catalog: Vec<CatalogItem>,
    pub dragging_catalog_item: Option<CatalogItem>,
    /// Active start point when chaining new 2-point walls with `Ctrl + Left-click`.
    pub active_draw_from: Option<(f64, f64)>,
    pub context_menu: Option<ContextMenuState>,
    pub wall_thickness: f32,
    pub wall_height: f32,
    pub unit_system: UnitSystem,
    pub building_preset: BuildingPreset,
    pub plan_width: f64,
    pub plan_height: f64,
    pub pan_2d: egui::Vec2,
    pub zoom_2d: f32,
    pub last_canvas_size: egui::Vec2,
    pub dirty_3d: bool,
    pub env_dirty_3d: bool,
    pub reset_3d_camera: bool,
    pub camera_preset_3d: Option<homely_viewer3d::CameraPreset>,
    pub show_3d_viewer: bool,
    pub photo_mode_3d: bool,
    pub sun_azimuth_deg: f32,
    pub sun_elevation_deg: f32,
    pub sun_intensity: f32,
    pub sun_shadows: bool,
    pub sky_preset: homely_viewer3d::SkyPreset,
    pub project_path: String,
    pub import_sh3x_path: String,
    pub gpu_dialog_open: bool,
    pub gpu_profile: GpuProfile,
    pub gpu_custom_adapter: String,
    pub active_gpu_info: String,
    pub gpu_restart_hint: bool,
    pub show_lower_level_ghost: bool,
    pub show_dimensions: bool,
    pub level_dialog_open: bool,
    pub ha_config: homely_core::ha::HaConfig,
    pub ha_client: crate::ha_client::HaClientHandle,
    pub show_ha_dialog: bool,
    pub mobile_sync: Option<homely_core::sync_server::MobileSyncServer>,
    pub mobile_sync_host: String,
    pub show_mobile_sync_dialog: bool,
    pub show_online_assets_dialog: bool,
    pub online_source: homely_core::assets_online::OnlineSource,
    pub online_custom_feed: String,
    pub online_assets: Vec<homely_core::assets_online::OnlineAssetEntry>,
    pub online_status: String,
    pub lua_host: homely_core::plugins::LuaPluginHost,
    pub lua_script_input: String,
    pub lua_status: String,
    pub show_plugins_dialog: bool,
    pub show_ai_dialog: bool,
    pub ai_queue: homely_core::ai::AiJobQueue,
    pub ai_prompt: String,
    pub ai_backend: homely_core::ai::AiBackendKind,
    pub ai_task_kind: homely_core::ai::AiTaskKind,
    pub ai_comfy_url: String,
    pub ai_ref_image: String,
    pub ai_vram_mb: u32,
    pub show_pathtrace_dialog: bool,
    pub pathtrace_samples: u32,
    pub pathtrace_status: String,
    pub pathtrace_preview: Option<(u32, u32, Vec<u8>)>,
    pub show_update_dialog: bool,
    pub update_info: Option<homely_core::updater::ReleaseInfo>,
    pub update_status: String,
    pub status: String,
    next_id: u64,
}

impl Default for EditorState {
    fn default() -> Self {
        let mut project = Project {
            id: "proj-default".into(),
            name: "Homely 3D Project".into(),
            version: "0.1.0".into(),
            ..Default::default()
        };
        let mut history = CommandHistory::default();

        let level = Level {
            id: "lvl-0".into(),
            name: "Ground Floor".into(),
            elevation: 0.0,
            height: 2.6,
            floor_slab_thickness: 0.2,
            sort_order: 0,
        };
        let _ = history.execute(&mut project, ProjectCommand::AddLevel(level));

        // Starter L-corner made of two 2-point walls sharing corner (7.0, 2.0)
        let wall1 = Wall {
            id: "wall-1".into(),
            name: "Wand 1".into(),
            level_id: "lvl-0".into(),
            is_closed_loop: false,
            thickness: 0.24,
            start_height: 2.6,
            end_height: 2.6,
            side_a_finish: homely_core::SurfaceFinish::default_wall(),
            side_b_finish: homely_core::SurfaceFinish::default_wall(),
            anchors: vec![corner("a-1", 2.0, 2.0), corner("a-2", 7.0, 2.0)],
        };
        let wall2 = Wall {
            id: "wall-2".into(),
            name: "Wand 2".into(),
            level_id: "lvl-0".into(),
            is_closed_loop: false,
            thickness: 0.24,
            start_height: 2.6,
            end_height: 2.6,
            side_a_finish: homely_core::SurfaceFinish::default_wall(),
            side_b_finish: homely_core::SurfaceFinish::default_wall(),
            anchors: vec![
                corner("a-3", 7.0, 2.0),
                WallAnchorPoint {
                    id: "a-4".into(),
                    pos_x: 7.0,
                    pos_y: 5.5,
                    handle_in_x: Some(8.0),
                    handle_in_y: Some(3.75),
                    handle_out_x: None,
                    handle_out_y: None,
                    point_type: PointType::Smooth,
                },
            ],
        };
        let _ = history.execute(&mut project, ProjectCommand::AddWall(wall1));
        let _ = history.execute(&mut project, ProjectCommand::AddWall(wall2));

        let (gpu_profile, gpu_custom_adapter) = load_gpu_prefs();
        Self {
            lang: Lang::De,
            project,
            history,
            active_level_id: "lvl-0".into(),
            tool_mode: ToolMode::Select,
            selected_wall_id: Some("wall-1".into()),
            selected_anchor_index: None,
            selected_opening_id: None,
            selected_furniture_id: None,
            dragging_furniture_id: None,
            selected_staircase_id: None,
            dragging_staircase_id: None,
            selected_shape_id: None,
            dragging_shape_id: None,
            selected_room_sig: None,
            selected_floor_zone_id: None,
            selected_exterior_area_id: None,
            selected_pathway_id: None,
            selection_box: None,
            floor_zone_points: Vec::new(),
            exterior_draw_points: Vec::new(),
            dragging_poly_handle: None,
            selected_group_wall_ids: Vec::new(),
            selected_group_furniture_ids: Vec::new(),
            drag_state: None,
            building_drag: None,
            project_dialog: None,
            catalog: builtin_catalog(),
            dragging_catalog_item: None,
            active_draw_from: None,
            context_menu: None,
            wall_thickness: 0.24,
            wall_height: 2.50,
            unit_system: UnitSystem::Metric,
            building_preset: BuildingPreset::GermanyDin,
            plan_width: 20.0,
            plan_height: 15.0,
            pan_2d: egui::Vec2::ZERO,
            zoom_2d: 45.0,
            last_canvas_size: egui::vec2(600.0, 500.0),
            dirty_3d: true,
            env_dirty_3d: true,
            reset_3d_camera: false,
            camera_preset_3d: None,
            show_3d_viewer: true,
            photo_mode_3d: false,
            sun_azimuth_deg: 45.0,
            sun_elevation_deg: 50.0,
            sun_intensity: 16_000.0,
            sun_shadows: true,
            sky_preset: homely_viewer3d::SkyPreset::ClearDay,
            project_path: "homely_project.h3d".into(),
            import_sh3x_path: "import.sh3x".into(),
            gpu_dialog_open: false,
            gpu_profile,
            gpu_custom_adapter,
            active_gpu_info: "Detecting...".into(),
            gpu_restart_hint: false,
            show_lower_level_ghost: true,
            show_dimensions: true,
            level_dialog_open: false,
            ha_config: homely_core::ha::HaConfig::default(),
            ha_client: crate::ha_client::HaClientHandle::default(),
            show_ha_dialog: false,
            mobile_sync: None,
            mobile_sync_host: "192.168.1.100".into(),
            show_mobile_sync_dialog: false,
            show_online_assets_dialog: false,
            online_source: homely_core::assets_online::OnlineSource::PolyHavenTextures,
            online_custom_feed: String::new(),
            online_assets: Vec::new(),
            online_status: String::new(),
            lua_host: homely_core::plugins::LuaPluginHost::default(),
            lua_script_input: "-- Lua 5.4 Sandbox\nhomely.log('Plugin ready')\n".into(),
            lua_status: String::new(),
            show_plugins_dialog: false,
            show_ai_dialog: false,
            ai_queue: homely_core::ai::AiJobQueue::default(),
            ai_prompt: "warm oak wood planks".into(),
            ai_backend: homely_core::ai::AiBackendKind::ComfyUi,
            ai_task_kind: homely_core::ai::AiTaskKind::TexturePbr,
            ai_comfy_url: "http://127.0.0.1:8188".into(),
            ai_ref_image: String::new(),
            ai_vram_mb: 4096,
            show_pathtrace_dialog: false,
            pathtrace_samples: 4,
            pathtrace_status: String::new(),
            pathtrace_preview: None,
            show_update_dialog: false,
            update_info: None,
            update_status: String::new(),
            status: "Bereit — Linksklick: Auswählen/Ziehen | Strg+Klick: Wand/Punkt | Rechtsklick: Menü".into(),
            next_id: 100,
        }
    }
}

impl EditorState {
    pub fn reset_new_project(&mut self) {
        let mut project = Project {
            id: "proj-default".into(),
            name: "Homely 3D Project".into(),
            version: "0.1.0".into(),
            ..Default::default()
        };
        let mut history = CommandHistory::default();
        let level = Level {
            id: "lvl-0".into(),
            name: "Ground Floor".into(),
            elevation: 0.0,
            height: 2.6,
            floor_slab_thickness: 0.2,
            sort_order: 0,
        };
        let _ = history.execute(&mut project, ProjectCommand::AddLevel(level));
        self.project = project;
        self.history = history;
        self.active_level_id = "lvl-0".into();
        self.selected_wall_id = None;
        self.selected_anchor_index = None;
        self.selected_opening_id = None;
        self.selected_room_sig = None;
        self.drag_state = None;
        self.active_draw_from = None;
        self.context_menu = None;
        self.dirty_3d = true;
    }

    pub fn alloc_id(&mut self, prefix: &str) -> String {
        self.next_id += 1;
        format!("{prefix}-{}", self.next_id)
    }

    pub fn execute_cmd(&mut self, cmd: ProjectCommand) {
        if let ProjectCommand::RemoveWall { ref wall_id } = cmd {
            if self.selected_wall_id.as_deref() == Some(wall_id.as_str()) {
                self.selected_wall_id = None;
                self.selected_anchor_index = None;
            }
        }
        if let ProjectCommand::RemoveOpening { ref opening_id } = cmd {
            if self.selected_opening_id.as_deref() == Some(opening_id.as_str()) {
                self.selected_opening_id = None;
            }
        }
        match self.history.execute(&mut self.project, cmd) {
            Ok(()) => {
                self.dirty_3d = true;
            }
            Err(err) => {
                self.status = format!("Error: {err}");
            }
        }
    }

    pub fn can_undo(&self) -> bool {
        self.history.can_undo()
    }

    pub fn can_redo(&self) -> bool {
        self.history.can_redo()
    }

    pub fn undo(&mut self) {
        self.active_draw_from = None;
        match self.history.undo(&mut self.project) {
            Ok(true) => {
                self.dirty_3d = true;
                self.selected_anchor_index = None;
                self.status = "Undo.".into();
            }
            Ok(false) => {}
            Err(err) => self.status = format!("Undo error: {err}"),
        }
    }

    pub fn redo(&mut self) {
        self.active_draw_from = None;
        match self.history.redo(&mut self.project) {
            Ok(true) => {
                self.dirty_3d = true;
                self.selected_anchor_index = None;
                self.status = "Redo.".into();
            }
            Ok(false) => {}
            Err(err) => self.status = format!("Redo error: {err}"),
        }
    }

    /// Creates a new 2-point wall between `(x0, y0)` and `(x1, y1)`.
    pub fn create_two_point_wall(&mut self, x0: f64, y0: f64, x1: f64, y1: f64) -> String {
        let wall_id = self.alloc_id("wall");
        let a0 = self.alloc_id("anchor");
        let a1 = self.alloc_id("anchor");
        let wall = Wall {
            id: wall_id.clone(),
            name: wall_id.clone(),
            level_id: self.active_level_id.clone(),
            is_closed_loop: false,
            thickness: f64::from(self.wall_thickness),
            start_height: f64::from(self.wall_height),
            end_height: f64::from(self.wall_height),
            side_a_finish: homely_core::SurfaceFinish::default_wall(),
            side_b_finish: homely_core::SurfaceFinish::default_wall(),
            anchors: vec![corner(&a0, x0, y0), corner(&a1, x1, y1)],
        };
        self.execute_cmd(ProjectCommand::AddWall(wall));
        self.selected_wall_id = Some(wall_id.clone());
        self.selected_anchor_index = Some(1);
        wall_id
    }
}

pub fn corner(id: &str, x: f64, y: f64) -> WallAnchorPoint {
    WallAnchorPoint {
        id: id.into(),
        pos_x: x,
        pos_y: y,
        handle_in_x: None,
        handle_in_y: None,
        handle_out_x: None,
        handle_out_y: None,
        point_type: PointType::Corner,
    }
}
