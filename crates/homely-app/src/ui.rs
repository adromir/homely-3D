//! `egui_dock` layout, modifier-driven 2D floorplan editor, context menu, and inspector.

use crate::i18n::{tr, Lang};
use crate::state::{
    corner, save_gpu_prefs, BuildingDragState, ContextMenuKind, ContextMenuState, DragAnchorState,
    DragHandleKind, EditorState, GpuProfile, PolyEditTarget, ProjectDialogState, ToolMode,
};
use crate::theme::{self, apply_native_theme, dock_style, load_logo_texture};
use bevy::app::AppExit;
use bevy::prelude::*;
use bevy_egui::{egui, EguiContexts};
use egui_dock::{DockArea, DockState, NodeIndex, TabViewer};
use homely_core::command::ProjectCommand;
use homely_core::export3d::{
    export_level_dxf, export_project_gltf, export_project_obj, import_dxf_walls,
};
use homely_core::geometry::{
    compute_level_wall_offsets, polyline_length, project_point_onto_polyline_t,
    sample_polyline_at_t, tessellate_anchors, tessellate_wall_centerline,
};
use homely_core::rooms::{
    collect_connected_building_walls, detect_rooms, point_in_polygon, room_signature,
    triangulate_polygon,
};
use homely_core::sh3d::{export_sh3d, import_sh3d, import_sh3f_library, import_sh3t_library};
use homely_core::sh3x::{load_sh3x, save_sh3x};
use homely_core::svg::export_level_svg;
use homely_core::{
    compute_staircase_steps, staircase_footprint_aabb, BuildingPreset, CameraWaypoint,
    CatalogCategory, CatalogItem, ExteriorArea, ExteriorMaterial, FloorZone, FurnitureItem, Level,
    Opening, OpeningType, PaintStyle, ParametricShape, Pathway, PointType, RoofStyle, ShapeKind,
    StairStyle, Staircase, SurfaceFinish, SurfaceTexture, TerrainTexture, Transform3D, UnitSystem,
    Wall, WallAnchorPoint, METERS_PER_FOOT,
};
use std::path::Path;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DockTab {
    Floorplan2D,
    Inspector,
    History,
}

#[derive(Resource)]
pub struct DockLayout {
    pub state: DockState<DockTab>,
}

impl Default for DockLayout {
    fn default() -> Self {
        let mut dock = DockState::new(vec![DockTab::Floorplan2D]);
        dock.main_surface_mut()
            .split_right(NodeIndex::root(), 0.70, vec![DockTab::Inspector, DockTab::History]);
        Self { state: dock }
    }
}

struct HomelyTabViewer<'a> {
    editor: &'a mut EditorState,
}

impl TabViewer for HomelyTabViewer<'_> {
    type Tab = DockTab;

    fn id(&mut self, tab: &mut Self::Tab) -> egui::Id {
        egui::Id::new(*tab as u8)
    }

    fn title(&mut self, tab: &mut Self::Tab) -> egui::WidgetText {
        let s = tr(self.editor.lang);
        match tab {
            DockTab::Floorplan2D => s.tab_2d.into(),
            DockTab::Inspector => s.tab_inspector.into(),
            DockTab::History => s.tab_history.into(),
        }
    }

    fn ui(&mut self, ui: &mut egui::Ui, tab: &mut Self::Tab) {
        match tab {
            DockTab::Floorplan2D => draw_2d_floorplan(ui, self.editor),
            DockTab::Inspector => draw_inspector(ui, self.editor),
            DockTab::History => draw_history_panel(ui, self.editor),
        }
    }
}

pub fn draw_dock_ui(
    mut contexts: EguiContexts,
    mut editor: ResMut<EditorState>,
    mut dock: ResMut<DockLayout>,
    mut app_exit: MessageWriter<AppExit>,
    mut theme_applied: Local<bool>,
    mut logo_tex: Local<Option<egui::TextureHandle>>,
) -> Result {
    let ctx = contexts.ctx_mut()?;
    if !*theme_applied {
        apply_native_theme(ctx);
        *logo_tex = Some(load_logo_texture(ctx));
        *theme_applied = true;
    }
    let s = tr(editor.lang);

    let wants_kbd = ctx.egui_wants_keyboard_input();
    let (undo_key, redo_key, delete_key, esc_key) = ctx.input(|i| {
        let ctrl = i.modifiers.ctrl || i.modifiers.command;
        let z = i.key_pressed(egui::Key::Z);
        let y = i.key_pressed(egui::Key::Y);
        let del = i.key_pressed(egui::Key::Delete) || i.key_pressed(egui::Key::Backspace);
        (
            ctrl && z && !i.modifiers.shift,
            ctrl && (y || (z && i.modifiers.shift)),
            del && !wants_kbd,
            i.key_pressed(egui::Key::Escape),
        )
    });
    if undo_key {
        editor.undo();
    } else if redo_key {
        editor.redo();
    } else if delete_key {
        if let Some(op_id) = editor.selected_opening_id.clone() {
            editor.execute_cmd(ProjectCommand::RemoveOpening { opening_id: op_id });
            editor.status = "Removed opening.".into();
        } else if let Some(fid) = editor.selected_furniture_id.clone() {
            editor.execute_cmd(ProjectCommand::RemoveFurniture { item_id: fid });
            editor.selected_furniture_id = None;
            editor.status = "Removed furniture.".into();
        } else if let Some(sid) = editor.selected_staircase_id.clone() {
            editor.execute_cmd(ProjectCommand::RemoveStaircase { stair_id: sid });
            editor.selected_staircase_id = None;
            editor.status = "Removed staircase.".into();
        } else if let Some(shid) = editor.selected_shape_id.clone() {
            editor.execute_cmd(ProjectCommand::RemoveShape { shape_id: shid });
            editor.selected_shape_id = None;
            editor.status = "Removed shape.".into();
        } else {
            delete_selected_point(&mut editor);
        }
    } else if esc_key {
        editor.active_draw_from = None;
        editor.floor_zone_points.clear();
        editor.exterior_draw_points.clear();
        editor.context_menu = None;
    }

    let mut root_ui = egui::Ui::new(
        ctx.clone(),
        "homely_root".into(),
        egui::UiBuilder::new()
            .layer_id(egui::LayerId::background())
            .max_rect(ctx.viewport_rect()),
    );

    // Classic flat top menu bar (app icon lives in the OS window titlebar)
    egui::Panel::top("menu_bar")
        .frame(
            egui::Frame::NONE
                .fill(theme::BG_CANVAS)
                .stroke(egui::Stroke::new(1.0, theme::BORDER_SUBTLE))
                .inner_margin(egui::Margin::symmetric(10, 4)),
        )
        .show(&mut root_ui, |ui| {
            egui::MenuBar::new().ui(ui, |ui| {
                ui.menu_button(s.menu_file, |ui| {
                    if ui.button(format!("{}...", s.menu_new)).clicked() {
                        editor.project_dialog = Some(ProjectDialogState {
                            is_new: true,
                            name: "Homely 3D Project".into(),
                            path: editor.project_path.clone(),
                            unit_system: editor.unit_system,
                            building_preset: editor.building_preset,
                            plan_width: editor.plan_width,
                            plan_height: editor.plan_height,
                            wall_thickness: editor.wall_thickness,
                            wall_height: editor.wall_height,
                        });
                        ui.close();
                    }
                    if ui.button(s.menu_project_settings).clicked() {
                        editor.project_dialog = Some(ProjectDialogState {
                            is_new: false,
                            name: editor.project.name.clone(),
                            path: editor.project_path.clone(),
                            unit_system: editor.unit_system,
                            building_preset: editor.building_preset,
                            plan_width: editor.plan_width,
                            plan_height: editor.plan_height,
                            wall_thickness: editor.wall_thickness,
                            wall_height: editor.wall_height,
                        });
                        ui.close();
                    }
                    ui.separator();
                    if ui.button(s.menu_open_h3d).clicked() {
                        if let Some(path) = rfd::FileDialog::new()
                            .add_filter("Homely 3D", &["h3d"])
                            .pick_file()
                        {
                            let p = path.to_string_lossy().to_string();
                            editor.project_path = p.clone();
                            load_project_from(&mut editor, &p);
                        }
                        ui.close();
                    }
                    if ui.button(s.menu_save_h3d).clicked() {
                        let p = editor.project_path.clone();
                        save_project_to(&mut editor, &p);
                        ui.close();
                    }
                    if ui.button(s.menu_save_as).clicked() {
                        if let Some(path) = rfd::FileDialog::new()
                            .add_filter("Homely 3D", &["h3d"])
                            .set_file_name(&editor.project_path)
                            .save_file()
                        {
                            let p = path.to_string_lossy().to_string();
                            editor.project_path = p.clone();
                            save_project_to(&mut editor, &p);
                        }
                        ui.close();
                    }
                    if ui.button(s.menu_import_sh3x).clicked() {
                        if let Some(path) = rfd::FileDialog::new()
                            .add_filter("SH3X Archive", &["sh3x"])
                            .pick_file()
                        {
                            let p = path.to_string_lossy().to_string();
                            editor.import_sh3x_path = p.clone();
                            load_project_from(&mut editor, &p);
                        }
                        ui.close();
                    }
                    if ui.button(s.menu_import_sh3d).clicked() {
                        if let Some(path) = rfd::FileDialog::new()
                            .add_filter("Sweet Home 3D", &["sh3d"])
                            .pick_file()
                        {
                            match import_sh3d(&path) {
                                Ok(proj) => {
                                    editor.project = proj;
                                    editor.active_level_id = editor
                                        .project
                                        .levels
                                        .first()
                                        .map(|l| l.id.clone())
                                        .unwrap_or_else(|| "lvl-0".into());
                                    editor.dirty_3d = true;
                                    editor.status =
                                        format!("Imported Sweet Home 3D: {}", path.display());
                                }
                                Err(e) => {
                                    editor.status = format!("SH3D import failed: {e}");
                                }
                            }
                        }
                        ui.close();
                    }
                    if ui.button(s.menu_export_sh3d).clicked() {
                        if let Some(path) = rfd::FileDialog::new()
                            .add_filter("Sweet Home 3D", &["sh3d"])
                            .set_file_name("project.sh3d")
                            .save_file()
                        {
                            match export_sh3d(&editor.project, &path) {
                                Ok(()) => {
                                    editor.status = format!("Exported .sh3d: {}", path.display());
                                }
                                Err(e) => {
                                    editor.status = format!("SH3D export failed: {e}");
                                }
                            }
                        }
                        ui.close();
                    }
                    if ui.button(s.menu_import_sh3_lib).clicked() {
                        if let Some(path) = rfd::FileDialog::new()
                            .add_filter("SH3D Library", &["sh3f", "sh3t"])
                            .pick_file()
                        {
                            let ext = path
                                .extension()
                                .and_then(|e| e.to_str())
                                .unwrap_or("")
                                .to_ascii_lowercase();
                            let lib_dir = std::path::PathBuf::from("libraries").join(&ext);
                            if ext == "sh3f" {
                                match import_sh3f_library(&path, &lib_dir) {
                                    Ok(items) => {
                                        let count = items.len();
                                        editor.catalog.extend(items);
                                        editor.status = format!("Imported {count} .sh3f items");
                                    }
                                    Err(e) => editor.status = format!("SH3F import failed: {e}"),
                                }
                            } else {
                                match import_sh3t_library(&path, &lib_dir) {
                                    Ok(texs) => {
                                        editor.status =
                                            format!("Imported {} .sh3t textures", texs.len());
                                    }
                                    Err(e) => editor.status = format!("SH3T import failed: {e}"),
                                }
                            }
                        }
                        ui.close();
                    }
                    if ui.button(s.menu_export_svg).clicked() {
                        if let Some(path) = rfd::FileDialog::new()
                            .add_filter("SVG Vector", &["svg"])
                            .set_file_name("floorplan.svg")
                            .save_file()
                        {
                            let svg = export_level_svg(
                                &editor.project,
                                &editor.active_level_id,
                                editor.plan_width,
                                editor.plan_height,
                                editor.unit_system,
                                100.0,
                            );
                            match std::fs::write(&path, svg) {
                                Ok(()) => {
                                    editor.status = format!("SVG exported: {}", path.display());
                                }
                                Err(e) => {
                                    editor.status = format!("SVG export failed: {e}");
                                }
                            }
                        }
                        ui.close();
                    }
                    if ui.button(s.menu_export_gltf).clicked() {
                        if let Some(path) = rfd::FileDialog::new()
                            .add_filter("glTF 2.0", &["gltf"])
                            .set_file_name("scene.gltf")
                            .save_file()
                        {
                            let gltf = export_project_gltf(&editor.project);
                            editor.status = match std::fs::write(&path, gltf) {
                                Ok(()) => format!("glTF exported: {}", path.display()),
                                Err(e) => format!("glTF export failed: {e}"),
                            };
                        }
                        ui.close();
                    }
                    if ui.button(s.menu_export_obj).clicked() {
                        if let Some(path) = rfd::FileDialog::new()
                            .add_filter("Wavefront OBJ", &["obj"])
                            .set_file_name("scene.obj")
                            .save_file()
                        {
                            let obj = export_project_obj(&editor.project);
                            editor.status = match std::fs::write(&path, obj) {
                                Ok(()) => format!("OBJ exported: {}", path.display()),
                                Err(e) => format!("OBJ export failed: {e}"),
                            };
                        }
                        ui.close();
                    }
                    if ui.button(s.menu_export_dxf).clicked() {
                        if let Some(path) = rfd::FileDialog::new()
                            .add_filter("AutoCAD DXF", &["dxf"])
                            .set_file_name("floorplan.dxf")
                            .save_file()
                        {
                            let dxf = export_level_dxf(&editor.project, &editor.active_level_id);
                            editor.status = match std::fs::write(&path, dxf) {
                                Ok(()) => format!("DXF exported: {}", path.display()),
                                Err(e) => format!("DXF export failed: {e}"),
                            };
                        }
                        ui.close();
                    }
                    if ui.button(s.menu_import_dxf).clicked() {
                        if let Some(path) = rfd::FileDialog::new()
                            .add_filter("AutoCAD DXF", &["dxf"])
                            .pick_file()
                        {
                            if let Ok(text) = std::fs::read_to_string(&path) {
                                let walls = import_dxf_walls(
                                    &text,
                                    &editor.active_level_id,
                                    f64::from(editor.wall_thickness),
                                    f64::from(editor.wall_height),
                                );
                                let count = walls.len();
                                let cmds: Vec<_> = walls.into_iter().map(ProjectCommand::AddWall).collect();
                                if !cmds.is_empty() {
                                    editor.execute_cmd(ProjectCommand::Batch(cmds));
                                }
                                editor.status = format!("DXF imported: {count} walls");
                            }
                        }
                        ui.close();
                    }
                    ui.separator();
                    if ui.button(s.menu_quit).clicked() {
                        app_exit.write(AppExit::Success);
                        ui.close();
                    }
                });

                ui.menu_button(s.menu_edit, |ui| {
                    if ui
                        .add_enabled(editor.can_undo(), egui::Button::new(format!("{}  (Ctrl+Z)", s.menu_undo)))
                        .clicked()
                    {
                        editor.undo();
                        ui.close();
                    }
                    if ui
                        .add_enabled(editor.can_redo(), egui::Button::new(format!("{}  (Ctrl+Y)", s.menu_redo)))
                        .clicked()
                    {
                        editor.redo();
                        ui.close();
                    }
                });

                ui.menu_button(s.menu_view, |ui| {
                    if ui.button(s.menu_reset_2d).clicked() {
                        editor.pan_2d = egui::Vec2::ZERO;
                        editor.zoom_2d = 45.0;
                        ui.close();
                    }
                    if ui.button(s.menu_reset_3d).clicked() {
                        editor.reset_3d_camera = true;
                        ui.close();
                    }
                    ui.separator();
                    if ui.checkbox(&mut editor.show_3d_viewer, s.menu_toggle_3d).clicked() {
                        ui.close();
                    }
                    ui.separator();
                    if ui.button(s.menu_gpu_settings).clicked() {
                        editor.gpu_dialog_open = true;
                        editor.gpu_restart_hint = false;
                        ui.close();
                    }
                });

                ui.menu_button(s.menu_language, |ui| {
                    for lang in [Lang::De, Lang::En] {
                        if ui.selectable_label(editor.lang == lang, lang.label()).clicked() {
                            editor.lang = lang;
                            ui.close();
                        }
                    }
                });
            });
        });

    // Slim Level Switcher Bar (FR-11)
    egui::Panel::top("level_bar")
        .frame(
            egui::Frame::NONE
                .fill(theme::BG_PANEL)
                .stroke(egui::Stroke::new(1.0, theme::BORDER_SUBTLE))
                .inner_margin(egui::Margin::symmetric(10, 4)),
        )
        .show(&mut root_ui, |ui| {
            ui.horizontal(|ui| {
                ui.label(
                    egui::RichText::new(format!("{}:", s.levels_title))
                        .strong()
                        .size(11.5)
                        .color(theme::TEXT_MUTED),
                );
                let mut levels = editor.project.levels.clone();
                levels.sort_by_key(|l| l.sort_order);
                let u = editor.unit_system;
                let len_u = u.len_suffix();
                for lvl in &levels {
                    let active = editor.active_level_id == lvl.id;
                    let elev_d = u.meters_to_display_len(lvl.elevation);
                    let label = format!("{} ({:+.1}{len_u})", lvl.name, elev_d);
                    if ui.selectable_label(active, label).clicked() && !active {
                        editor.active_level_id = lvl.id.clone();
                        editor.selected_wall_id = None;
                        editor.selected_anchor_index = None;
                        editor.selected_opening_id = None;
                        editor.selected_room_sig = None;
                        editor.selected_floor_zone_id = None;
                        editor.active_draw_from = None;
                    }
                }
                if ui.small_button(s.level_add).clicked() {
                    let top = levels.last().cloned();
                    let (elev, sort_order) = match top {
                        Some(t) => (t.elevation + t.height + t.floor_slab_thickness, t.sort_order + 1),
                        None => (0.0, 0),
                    };
                    let idx = levels.len();
                    let new_id = editor.alloc_id("lvl");
                    let name = match editor.lang {
                        Lang::De => format!("{idx}. OG"),
                        Lang::En => format!("Level {idx}"),
                    };
                    let new_lvl = Level {
                        id: new_id.clone(),
                        name,
                        elevation: elev,
                        height: f64::from(editor.wall_height),
                        floor_slab_thickness: 0.20,
                        sort_order,
                    };
                    editor.execute_cmd(ProjectCommand::AddLevel(new_lvl));
                    editor.active_level_id = new_id;
                }
                if ui.small_button("⚙").on_hover_text(s.levels_title).clicked() {
                    editor.level_dialog_open = true;
                }
                ui.separator();
                ui.checkbox(&mut editor.show_lower_level_ghost, s.level_ghost_lower);
                ui.checkbox(&mut editor.show_dimensions, s.view_dimensions);
                ui.separator();
                let ha_connected = editor
                    .ha_client
                    .store
                    .lock()
                    .map(|st| st.connected)
                    .unwrap_or(false);
                let ha_label = if ha_connected {
                    "🏠 HA ●"
                } else {
                    "🏠 HA"
                };
                if ui.button(ha_label).on_hover_text(s.menu_home_assistant).clicked() {
                    editor.show_ha_dialog = true;
                }
                if ui.button("📱 Scan").on_hover_text(s.menu_mobile_sync).clicked() {
                    editor.show_mobile_sync_dialog = true;
                }
                if ui.button("🌐 Assets").on_hover_text(s.menu_online_assets).clicked() {
                    editor.show_online_assets_dialog = true;
                }
                if ui.button("🧩 Plugins").on_hover_text(s.menu_lua_plugins).clicked() {
                    editor.show_plugins_dialog = true;
                }
                if ui.button("✨ AI").on_hover_text(s.menu_ai_studio).clicked() {
                    editor.show_ai_dialog = true;
                }
                if ui.button("☀ Raytrace").on_hover_text(s.menu_pathtracer).clicked() {
                    editor.show_pathtrace_dialog = true;
                }
                if ui.button("⬆ Update").on_hover_text(s.menu_check_updates).clicked() {
                    editor.show_update_dialog = true;
                }
            });
        });

    // Left Tool Palette (slim native rail with vector icons & catalog)
    egui::Panel::left("left_tools")
        .exact_size(172.0)
        .frame(
            egui::Frame::NONE
                .fill(theme::BG_PANEL)
                .stroke(egui::Stroke::new(1.0, theme::BORDER_SUBTLE))
                .inner_margin(egui::Margin::symmetric(8, 8)),
        )
        .show(&mut root_ui, |ui| {
            ui.label(
                egui::RichText::new(s.tools)
                    .strong()
                    .size(12.0)
                    .color(theme::TEXT_MUTED),
            );
            ui.add_space(4.0);

            if tool_button(
                ui,
                ToolIcon::SelectArrow,
                s.tool_select,
                editor.tool_mode == ToolMode::Select,
                true,
            )
            .clicked()
            {
                editor.tool_mode = ToolMode::Select;
                editor.active_draw_from = None;
            }
            ui.add_space(3.0);

            if tool_button(
                ui,
                ToolIcon::DrawPen,
                s.tool_draw_wall,
                editor.tool_mode == ToolMode::DrawWallPoint,
                true,
            )
            .on_hover_text("Ctrl + Click")
            .clicked()
            {
                editor.tool_mode = ToolMode::DrawWallPoint;
            }
            ui.add_space(3.0);

            if tool_button(
                ui,
                ToolIcon::MarqueeRect,
                s.tool_marquee,
                editor.tool_mode == ToolMode::MarqueeSelect,
                true,
            )
            .on_hover_text("Alt + Drag")
            .clicked()
            {
                editor.tool_mode = ToolMode::MarqueeSelect;
                editor.active_draw_from = None;
            }
            ui.add_space(3.0);

            if tool_button(
                ui,
                ToolIcon::FloorRect,
                s.tool_floor_zone,
                editor.tool_mode == ToolMode::DrawFloorZone,
                true,
            )
            .clicked()
            {
                editor.tool_mode = ToolMode::DrawFloorZone;
                editor.active_draw_from = None;
                editor.exterior_draw_points.clear();
            }
            ui.add_space(3.0);

            if tool_button(
                ui,
                ToolIcon::ExtArea,
                s.tool_ext_area,
                editor.tool_mode == ToolMode::DrawExteriorArea,
                true,
            )
            .clicked()
            {
                editor.tool_mode = ToolMode::DrawExteriorArea;
                editor.active_draw_from = None;
                editor.floor_zone_points.clear();
                editor.exterior_draw_points.clear();
            }
            ui.add_space(3.0);

            if tool_button(
                ui,
                ToolIcon::PathRoad,
                s.tool_pathway,
                editor.tool_mode == ToolMode::DrawPathway,
                true,
            )
            .clicked()
            {
                editor.tool_mode = ToolMode::DrawPathway;
                editor.active_draw_from = None;
                editor.floor_zone_points.clear();
                editor.exterior_draw_points.clear();
            }
            ui.add_space(3.0);

            if tool_button(
                ui,
                ToolIcon::Stairs,
                s.tool_stairs,
                editor.tool_mode == ToolMode::PlaceStaircase,
                true,
            )
            .clicked()
            {
                editor.tool_mode = ToolMode::PlaceStaircase;
                editor.active_draw_from = None;
                editor.floor_zone_points.clear();
                editor.exterior_draw_points.clear();
            }
            ui.add_space(3.0);

            if tool_button(
                ui,
                ToolIcon::ShapeCube,
                s.tool_shape,
                editor.tool_mode == ToolMode::PlaceShape,
                true,
            )
            .clicked()
            {
                editor.tool_mode = ToolMode::PlaceShape;
                editor.active_draw_from = None;
                editor.floor_zone_points.clear();
                editor.exterior_draw_points.clear();
            }
            ui.add_space(8.0);
            ui.separator();
            ui.add_space(4.0);

            let can_delete_point =
                editor.selected_wall_id.is_some() && editor.selected_anchor_index.is_some();
            if tool_button(ui, ToolIcon::Trash, s.delete_point, false, can_delete_point)
                .on_hover_text("Del / Backspace")
                .clicked()
            {
                delete_selected_point(&mut editor);
            }

            if editor.active_draw_from.is_some() {
                ui.add_space(4.0);
                if tool_button(ui, ToolIcon::Cross, s.stop_drawing, false, true)
                    .on_hover_text("Esc")
                    .clicked()
                {
                    editor.active_draw_from = None;
                }
            }

            ui.add_space(10.0);
            ui.separator();
            ui.label(
                egui::RichText::new(s.catalog_title)
                    .strong()
                    .size(12.0)
                    .color(theme::TEXT_MUTED),
            );
            ui.label(
                egui::RichText::new(s.catalog_hint)
                    .size(10.5)
                    .color(theme::TEXT_MUTED),
            );
            ui.add_space(4.0);
            let catalog_items = editor.catalog.clone();
            for item in catalog_items {
                let label = match editor.lang {
                    Lang::De => &item.name_de,
                    Lang::En => &item.name_en,
                };
                let (rect, resp) = ui.allocate_exact_size(
                    egui::vec2(154.0, 28.0),
                    egui::Sense::click_and_drag(),
                );
                if ui.is_rect_visible(rect) {
                    let hovered = resp.hovered();
                    let fill = if hovered {
                        theme::BG_HOVER
                    } else {
                        theme::BG_ELEVATED
                    };
                    let stroke = egui::Stroke::new(
                        1.0,
                        if hovered {
                            theme::ACCENT_BLUE
                        } else {
                            theme::BORDER_SUBTLE
                        },
                    );
                    ui.painter().rect(rect, 5.0, fill, stroke, egui::StrokeKind::Inside);

                    let icon_rect = egui::Rect::from_min_size(
                        egui::pos2(rect.left() + 7.0, rect.center().y - 8.0),
                        egui::vec2(16.0, 16.0),
                    );
                    draw_catalog_icon(ui.painter(), icon_rect, &item);

                    ui.painter().text(
                        egui::pos2(icon_rect.right() + 7.0, rect.center().y),
                        egui::Align2::LEFT_CENTER,
                        label,
                        egui::FontId::proportional(11.5),
                        theme::TEXT_PRIMARY,
                    );
                }
                if resp.drag_started() {
                    editor.dragging_catalog_item = Some(item);
                }
            }

            ui.add_space(10.0);
            ui.separator();
            ui.label(
                egui::RichText::new(s.hint_ctrl)
                    .size(11.0)
                    .color(egui::Color32::from_gray(170)),
            );
        });

    egui::Panel::bottom("status_bar")
        .frame(
            egui::Frame::NONE
                .fill(theme::BG_CANVAS)
                .stroke(egui::Stroke::new(1.0, theme::BORDER_SUBTLE))
                .inner_margin(egui::Margin::symmetric(10, 3)),
        )
        .show(&mut root_ui, |ui| {
            ui.horizontal(|ui| {
                ui.label(
                    egui::RichText::new(&editor.status)
                        .size(11.5)
                        .color(theme::TEXT_MUTED),
                );
            });
        });

    egui::CentralPanel::no_frame().show(&mut root_ui, |ui| {
        let mut viewer = HomelyTabViewer {
            editor: &mut editor,
        };
        DockArea::new(&mut dock.state)
            .show_close_buttons(false)
            .style(dock_style(ui.style().as_ref()))
            .show_inside(ui, &mut viewer);
    });

    draw_context_menu(ctx, &mut editor);
    draw_project_dialog(ctx, &mut editor);
    draw_gpu_dialog(ctx, &mut editor);
    draw_level_dialog(ctx, &mut editor);
    draw_ha_dialog(ctx, &mut editor);
    draw_mobile_sync_dialog(ctx, &mut editor);
    draw_online_assets_dialog(ctx, &mut editor);
    draw_plugins_dialog(ctx, &mut editor);
    draw_ai_dialog(ctx, &mut editor);
    draw_pathtrace_dialog(ctx, &mut editor);
    draw_update_dialog(ctx, &mut editor);

    // Floating ghost preview badge right next to the cursor while dragging a catalog asset
    if let Some(ref item) = editor.dragging_catalog_item {
        if let Some(pos) = ctx.pointer_latest_pos() {
            let label = match editor.lang {
                Lang::De => item.name_de.clone(),
                Lang::En => item.name_en.clone(),
            };
            let u = editor.unit_system;
            let len_u = u.len_suffix();
            let dw = u.meters_to_display_len(item.default_width);
            let dh = u.meters_to_display_len(item.default_height);
            let dims = format!("{dw:.2}{len_u} × {dh:.2}{len_u}");

            egui::Area::new(egui::Id::new("catalog_drag_ghost"))
                .order(egui::Order::Tooltip)
                .interactable(false)
                .fixed_pos(pos + egui::vec2(16.0, 16.0))
                .show(ctx, |ui| {
                    egui::Frame::new()
                        .fill(egui::Color32::from_rgba_unmultiplied(28, 32, 39, 238))
                        .stroke(egui::Stroke::new(1.2, theme::ACCENT_BLUE))
                        .corner_radius(6.0)
                        .inner_margin(egui::Margin::symmetric(8, 6))
                        .show(ui, |ui| {
                            ui.horizontal(|ui| {
                                let (icon_rect, _) = ui.allocate_exact_size(
                                    egui::vec2(20.0, 20.0),
                                    egui::Sense::hover(),
                                );
                                draw_catalog_icon(ui.painter(), icon_rect, item);
                                ui.vertical(|ui| {
                                    ui.label(
                                        egui::RichText::new(label)
                                            .strong()
                                            .size(12.0)
                                            .color(theme::TEXT_PRIMARY),
                                    );
                                    ui.label(
                                        egui::RichText::new(dims)
                                            .size(10.5)
                                            .color(theme::TEXT_MUTED),
                                    );
                                });
                            });
                        });
                });
        }
    }

    Ok(())
}

fn draw_2d_floorplan(ui: &mut egui::Ui, editor: &mut EditorState) {
    let full_rect = ui.available_rect_before_wrap();
    const RULER_LEFT: f32 = 34.0;
    const RULER_TOP: f32 = 22.0;

    let canvas_rect = egui::Rect::from_min_max(
        egui::pos2(
            (full_rect.left() + RULER_LEFT).min(full_rect.right()),
            (full_rect.top() + RULER_TOP).min(full_rect.bottom()),
        ),
        full_rect.max,
    );

    let response = ui.allocate_rect(canvas_rect, egui::Sense::click_and_drag());
    editor.last_canvas_size = canvas_rect.size();
    let painter = ui.painter_at(canvas_rect);

    painter.rect_filled(canvas_rect, 0.0, egui::Color32::from_rgb(18, 20, 24));

    if response.dragged_by(egui::PointerButton::Middle) {
        editor.pan_2d += response.drag_delta();
    }
    if response.hovered() {
        let scroll = ui.input(|i| i.smooth_scroll_delta.y);
        if scroll.abs() > 0.0 {
            editor.zoom_2d = (editor.zoom_2d * (1.0 + scroll * 0.0015)).clamp(8.0, 200.0);
        }
    }

    // Flush top-left origin (0, 0) with zero artificial outer padding
    let origin = canvas_rect.min + editor.pan_2d;
    let zoom = editor.zoom_2d;

    let world_to_screen = |wx: f64, wy: f64| -> egui::Pos2 {
        egui::pos2(origin.x + (wx as f32) * zoom, origin.y + (wy as f32) * zoom)
    };
    let screen_to_world = |pos: egui::Pos2| -> (f64, f64) {
        (
            f64::from((pos.x - origin.x) / zoom),
            f64::from((pos.y - origin.y) / zoom),
        )
    };

    let plan_rect = egui::Rect::from_min_max(
        world_to_screen(0.0, 0.0),
        world_to_screen(editor.plan_width, editor.plan_height),
    );
    painter.rect_filled(plan_rect, 0.0, egui::Color32::from_rgb(28, 32, 38));

    let major_step_m = match editor.unit_system {
        UnitSystem::Metric => 1.0_f64,
        UnitSystem::Imperial => METERS_PER_FOOT,
    };
    let sub_divs: i32 = match editor.unit_system {
        UnitSystem::Metric => 10,   // 10 cm
        UnitSystem::Imperial => 4,  // 3 in (0.25 ft)
    };
    let max_mx = (editor.plan_width / major_step_m).floor() as i32;
    let max_my = (editor.plan_height / major_step_m).floor() as i32;

    if zoom * (major_step_m as f32) >= 28.0 {
        let minor_color = egui::Color32::from_rgb(36, 41, 48);
        let minor_step_m = major_step_m / (sub_divs as f64);
        let max_dx = (editor.plan_width / minor_step_m).round() as i32;
        for dx in 0..=max_dx {
            if dx % sub_divs == 0 {
                continue;
            }
            let x = origin.x + ((dx as f64 * minor_step_m) as f32) * zoom;
            painter.line_segment(
                [egui::pos2(x, plan_rect.top()), egui::pos2(x, plan_rect.bottom())],
                egui::Stroke::new(1.0, minor_color),
            );
        }
        let max_dy = (editor.plan_height / minor_step_m).round() as i32;
        for dy in 0..=max_dy {
            if dy % sub_divs == 0 {
                continue;
            }
            let y = origin.y + ((dy as f64 * minor_step_m) as f32) * zoom;
            painter.line_segment(
                [egui::pos2(plan_rect.left(), y), egui::pos2(plan_rect.right(), y)],
                egui::Stroke::new(1.0, minor_color),
            );
        }
    }

    let grid_color = egui::Color32::from_rgb(50, 56, 66);
    for gx in 0..=max_mx {
        let x = origin.x + ((gx as f64 * major_step_m) as f32) * zoom;
        let color = if gx == 0 {
            egui::Color32::from_rgba_unmultiplied(110, 200, 120, 180)
        } else {
            grid_color
        };
        painter.line_segment(
            [egui::pos2(x, plan_rect.top()), egui::pos2(x, plan_rect.bottom())],
            egui::Stroke::new(if gx == 0 { 1.5 } else { 1.0 }, color),
        );
    }
    for gy in 0..=max_my {
        let y = origin.y + ((gy as f64 * major_step_m) as f32) * zoom;
        let color = if gy == 0 {
            egui::Color32::from_rgba_unmultiplied(220, 100, 100, 180)
        } else {
            grid_color
        };
        painter.line_segment(
            [egui::pos2(plan_rect.left(), y), egui::pos2(plan_rect.right(), y)],
            egui::Stroke::new(if gy == 0 { 1.5 } else { 1.0 }, color),
        );
    }

    // Optional ghost overlay of the level immediately below the active level
    if editor.show_lower_level_ghost {
        let mut sorted_levels = editor.project.levels.clone();
        sorted_levels.sort_by_key(|l| l.sort_order);
        if let Some(cur_idx) = sorted_levels
            .iter()
            .position(|l| l.id == editor.active_level_id)
        {
            if cur_idx > 0 {
                let lower_id = &sorted_levels[cur_idx - 1].id;
                let lower_walls: Vec<Wall> = editor
                    .project
                    .walls
                    .iter()
                    .filter(|w| w.level_id == *lower_id)
                    .cloned()
                    .collect();
                let lower_pairs = compute_level_wall_offsets(&lower_walls, 0.02);
                let ghost_stroke = egui::Stroke::new(
                    1.2,
                    egui::Color32::from_rgba_unmultiplied(150, 165, 190, 55),
                );
                for pairs in &lower_pairs {
                    for win in pairs.windows(2) {
                        painter.line_segment(
                            [
                                world_to_screen(win[0].0.x, win[0].0.y),
                                world_to_screen(win[1].0.x, win[1].0.y),
                            ],
                            ghost_stroke,
                        );
                        painter.line_segment(
                            [
                                world_to_screen(win[0].1.x, win[0].1.y),
                                world_to_screen(win[1].1.x, win[1].1.y),
                            ],
                            ghost_stroke,
                        );
                    }
                }
            }
        }
    }

    // Detected rooms on active level (filled using ear-clipping triangulation + m² label)
    let level_walls: Vec<Wall> = editor
        .project
        .walls
        .iter()
        .filter(|w| w.level_id == editor.active_level_id)
        .cloned()
        .collect();
    let level_height = editor
        .project
        .levels
        .iter()
        .find(|l| l.id == editor.active_level_id)
        .map(|l| l.height)
        .unwrap_or(2.6);

    let ha_snapshot: std::collections::BTreeMap<String, homely_core::ha::HaEntityState> = editor
        .ha_client
        .store
        .lock()
        .map(|st| st.entities.clone())
        .unwrap_or_default();
    let rooms = detect_rooms(&level_walls, level_height);
    for (r_idx, room) in rooms.iter().enumerate() {
        let sig = room_signature(&room.polygon);
        let bound_ha = editor
            .project
            .room_ha_bindings
            .get(&sig)
            .and_then(|eid| ha_snapshot.get(eid));
        let room_temp = bound_ha.and_then(|st| st.temperature);
        let tris = triangulate_polygon(&room.polygon);
        if !tris.is_empty() {
            let mut mesh = egui::Mesh::default();
            let room_color = if editor.ha_config.show_heatmaps {
                if let Some(temp) = room_temp {
                    let [r, g, b] = homely_core::ha::temperature_to_heatmap_rgb(temp);
                    egui::Color32::from_rgba_unmultiplied(r, g, b, 95)
                } else {
                    egui::Color32::from_rgba_unmultiplied(120, 165, 135, 55)
                }
            } else {
                egui::Color32::from_rgba_unmultiplied(120, 165, 135, 55)
            };
            for p in &room.polygon {
                mesh.colored_vertex(world_to_screen(p.x, p.y), room_color);
            }
            for tri in tris {
                mesh.add_triangle(tri[0] as u32, tri[1] as u32, tri[2] as u32);
            }
            painter.add(egui::Shape::mesh(mesh));
        }
        let cp = world_to_screen(room.centroid.x, room.centroid.y);
        let default_name = match editor.lang {
            Lang::De => format!("Raum {}", r_idx + 1),
            Lang::En => format!("Room {}", r_idx + 1),
        };
        let r_name = editor
            .project
            .room_names
            .get(&sig)
            .filter(|n| !n.is_empty())
            .cloned()
            .unwrap_or(default_name);
        let area_disp = editor.unit_system.sqm_to_display_area(room.area_sqm);
        let area_unit = editor.unit_system.area_suffix();
        let temp_line = room_temp
            .map(|t| format!("\n{t:.1}°C"))
            .unwrap_or_default();
        painter.text(
            cp,
            egui::Align2::CENTER_CENTER,
            format!("{r_name}\n{area_disp:.2}{area_unit}{temp_line}"),
            egui::FontId::proportional(12.0),
            egui::Color32::from_rgba_unmultiplied(220, 235, 225, 220),
        );
    }

    // Existing walls (neighbor-aware mitered corners)
    // Exterior areas (patios, parking lots, terraces)
    for area in &editor.project.exterior_areas {
        if area.anchors.len() < 3 {
            continue;
        }
        let mut poly = tessellate_anchors(&area.anchors, true, 0.01);
        if poly.len() > 3 {
            if let (Some(first), Some(last)) = (poly.first(), poly.last()) {
                if ((first.x - last.x).powi(2) + (first.y - last.y).powi(2)) < 1e-8 {
                    poly.pop();
                }
            }
        }
        let is_sel = editor.selected_exterior_area_id.as_deref() == Some(&area.id);
        let fill = egui::Color32::from_rgba_unmultiplied(
            area.color[0],
            area.color[1],
            area.color[2],
            if is_sel { 135 } else { 85 },
        );
        let tris = triangulate_polygon(&poly);
        if !tris.is_empty() {
            let mut mesh = egui::Mesh::default();
            for p in &poly {
                mesh.colored_vertex(world_to_screen(p.x, p.y), fill);
            }
            for tri in tris {
                mesh.add_triangle(tri[0] as u32, tri[1] as u32, tri[2] as u32);
            }
            painter.add(egui::Shape::mesh(mesh));
        }
        let screen_pts: Vec<egui::Pos2> =
            poly.iter().map(|p| world_to_screen(p.x, p.y)).collect();
        let stroke = if is_sel {
            egui::Stroke::new(2.0, egui::Color32::from_rgb(100, 200, 255))
        } else {
            egui::Stroke::new(1.2, egui::Color32::from_rgba_unmultiplied(210, 215, 225, 160))
        };
        painter.add(egui::Shape::closed_line(screen_pts, stroke));
        if is_sel {
            draw_poly_handles_2d(&painter, &area.anchors, &world_to_screen);
        }
        let cx = poly.iter().map(|p| p.x).sum::<f64>() / poly.len().max(1) as f64;
        let cy = poly.iter().map(|p| p.y).sum::<f64>() / poly.len().max(1) as f64;
        painter.text(
            world_to_screen(cx, cy),
            egui::Align2::CENTER_CENTER,
            &area.name,
            egui::FontId::proportional(11.0),
            egui::Color32::from_rgba_unmultiplied(240, 244, 250, 220),
        );
    }

    // Pathways & driveways
    for path in &editor.project.pathways {
        if path.anchors.len() < 2 {
            continue;
        }
        let line = tessellate_anchors(&path.anchors, false, 0.01);
        if line.len() < 2 {
            continue;
        }
        let is_sel = editor.selected_pathway_id.as_deref() == Some(&path.id);
        let screen_pts: Vec<egui::Pos2> =
            line.iter().map(|p| world_to_screen(p.x, p.y)).collect();
        let width_px = (path.width as f32 * zoom).max(4.0);
        let road_col = egui::Color32::from_rgba_unmultiplied(
            path.color[0],
            path.color[1],
            path.color[2],
            if is_sel { 185 } else { 130 },
        );
        painter.add(egui::Shape::line(
            screen_pts.clone(),
            egui::Stroke::new(width_px, road_col),
        ));
        if is_sel {
            painter.add(egui::Shape::line(
                screen_pts,
                egui::Stroke::new(1.5, egui::Color32::from_rgb(100, 200, 255)),
            ));
            draw_poly_handles_2d(&painter, &path.anchors, &world_to_screen);
        }
    }

    // Custom poly-Bezier floor zones on active level
    for zone in editor
        .project
        .floor_zones
        .iter()
        .filter(|z| z.level_id == editor.active_level_id && z.anchors.len() >= 3)
    {
        let mut poly = tessellate_anchors(&zone.anchors, true, 0.01);
        if poly.len() > 3 {
            if let (Some(first), Some(last)) = (poly.first(), poly.last()) {
                if ((first.x - last.x).powi(2) + (first.y - last.y).powi(2)) < 1e-8 {
                    poly.pop();
                }
            }
        }
        let is_z_sel = editor.selected_floor_zone_id.as_deref() == Some(&zone.id);
        let zfill = egui::Color32::from_rgba_unmultiplied(
            zone.color[0],
            zone.color[1],
            zone.color[2],
            if is_z_sel { 130 } else { 85 },
        );
        let tris = triangulate_polygon(&poly);
        if !tris.is_empty() {
            let mut mesh = egui::Mesh::default();
            for p in &poly {
                mesh.colored_vertex(world_to_screen(p.x, p.y), zfill);
            }
            for tri in tris {
                mesh.add_triangle(tri[0] as u32, tri[1] as u32, tri[2] as u32);
            }
            painter.add(egui::Shape::mesh(mesh));
        }
        let screen_pts: Vec<egui::Pos2> =
            poly.iter().map(|p| world_to_screen(p.x, p.y)).collect();
        let zstroke = if is_z_sel {
            egui::Stroke::new(2.0, egui::Color32::from_rgb(100, 200, 255))
        } else {
            egui::Stroke::new(1.0, egui::Color32::from_rgba_unmultiplied(220, 220, 220, 140))
        };
        painter.add(egui::Shape::closed_line(screen_pts, zstroke));
        if is_z_sel {
            for a in &zone.anchors {
                let ap = world_to_screen(a.pos_x, a.pos_y);
                if let (Some(ix), Some(iy)) = (a.handle_in_x, a.handle_in_y) {
                    let hp = world_to_screen(ix, iy);
                    painter.line_segment(
                        [ap, hp],
                        egui::Stroke::new(1.0, egui::Color32::from_rgb(220, 130, 230)),
                    );
                    painter.circle_filled(hp, 4.5, egui::Color32::from_rgb(220, 130, 230));
                }
                if let (Some(ox), Some(oy)) = (a.handle_out_x, a.handle_out_y) {
                    let hp = world_to_screen(ox, oy);
                    painter.line_segment(
                        [ap, hp],
                        egui::Stroke::new(1.0, egui::Color32::from_rgb(220, 130, 230)),
                    );
                    painter.circle_filled(hp, 4.5, egui::Color32::from_rgb(220, 130, 230));
                }
                painter.circle_filled(ap, 5.0, egui::Color32::from_rgb(100, 200, 255));
            }
        }
        let cx = poly.iter().map(|p| p.x).sum::<f64>() / poly.len().max(1) as f64;
        let cy = poly.iter().map(|p| p.y).sum::<f64>() / poly.len().max(1) as f64;
        painter.text(
            world_to_screen(cx, cy),
            egui::Align2::CENTER_CENTER,
            &zone.name,
            egui::FontId::proportional(11.0),
            egui::Color32::from_rgba_unmultiplied(240, 244, 250, 220),
        );
    }

    let all_pairs = compute_level_wall_offsets(&level_walls, 0.01);
    for (wall, pairs) in level_walls.iter().zip(all_pairs.iter()) {
        let is_selected = editor.selected_wall_id.as_deref() == Some(&wall.id);
        let is_group_selected = editor.selected_group_wall_ids.contains(&wall.id);
        let fill = if is_selected {
            egui::Color32::from_rgba_unmultiplied(100, 175, 245, 175)
        } else if is_group_selected {
            egui::Color32::from_rgba_unmultiplied(90, 200, 255, 195)
        } else {
            egui::Color32::from_rgba_unmultiplied(210, 208, 200, 175)
        };

        for win in pairs.windows(2) {
            let (l0, r0) = win[0];
            let (l1, r1) = win[1];
            let quad = vec![
                world_to_screen(l0.x, l0.y),
                world_to_screen(l1.x, l1.y),
                world_to_screen(r1.x, r1.y),
                world_to_screen(r0.x, r0.y),
            ];
            painter.add(egui::Shape::convex_polygon(
                quad,
                fill,
                egui::Stroke::new(1.0, egui::Color32::from_gray(235)),
            ));
        }

        for (idx, a) in wall.anchors.iter().enumerate() {
            let ap = world_to_screen(a.pos_x, a.pos_y);
            let is_anchor_selected = is_selected && editor.selected_anchor_index == Some(idx);

            if is_selected {
                if let (Some(ix), Some(iy)) = (a.handle_in_x, a.handle_in_y) {
                    let hp = world_to_screen(ix, iy);
                    painter.line_segment(
                        [ap, hp],
                        egui::Stroke::new(1.0, egui::Color32::from_rgb(220, 130, 230)),
                    );
                    painter.circle_filled(hp, 4.5, egui::Color32::from_rgb(220, 130, 230));
                }
                if let (Some(ox), Some(oy)) = (a.handle_out_x, a.handle_out_y) {
                    let hp = world_to_screen(ox, oy);
                    painter.line_segment(
                        [ap, hp],
                        egui::Stroke::new(1.0, egui::Color32::from_rgb(220, 130, 230)),
                    );
                    painter.circle_filled(hp, 4.5, egui::Color32::from_rgb(220, 130, 230));
                }
            }

            let color = if is_anchor_selected {
                egui::Color32::from_rgb(255, 140, 50)
            } else if is_selected {
                egui::Color32::from_rgb(80, 210, 255)
            } else {
                egui::Color32::from_rgb(255, 200, 80)
            };
            painter.circle_filled(ap, if is_anchor_selected { 6.5 } else { 5.0 }, color);

            if is_anchor_selected {
                painter.circle_stroke(ap, 9.5, egui::Stroke::new(2.0, egui::Color32::WHITE));
            }
        }

        // Draw doors and windows on this wall
        let line = tessellate_wall_centerline(wall, 0.02);
        if editor.show_dimensions {
            let len_m = polyline_length(&line);
            if len_m > 0.05 {
                if let (Some((p0, d0)), Some((mid, dm)), Some((p1, d1))) = (
                    sample_polyline_at_t(&line, 0.0),
                    sample_polyline_at_t(&line, 0.5),
                    sample_polyline_at_t(&line, 1.0),
                ) {
                    let off = wall.thickness * 0.5 + 0.32;
                    let s0 = world_to_screen(p0.x - d0.y * off, p0.y + d0.x * off);
                    let s1 = world_to_screen(p1.x - d1.y * off, p1.y + d1.x * off);
                    let sm = world_to_screen(
                        mid.x - dm.y * (off + 0.14),
                        mid.y + dm.x * (off + 0.14),
                    );
                    let dim_col = egui::Color32::from_rgba_unmultiplied(125, 195, 255, 195);
                    painter.line_segment([s0, s1], egui::Stroke::new(1.0, dim_col));
                    let disp = editor.unit_system.meters_to_display_len(len_m);
                    let len_u = editor.unit_system.len_suffix();
                    painter.text(
                        sm,
                        egui::Align2::CENTER_CENTER,
                        format!("{disp:.2}{len_u}"),
                        egui::FontId::monospace(10.5),
                        dim_col,
                    );
                }
            }
        }
        for op in editor.project.openings.iter().filter(|o| o.wall_id == wall.id) {
            let Some((mid, dir)) = sample_polyline_at_t(&line, op.segment_t) else {
                continue;
            };
            let is_op_sel = editor.selected_opening_id.as_deref() == Some(&op.id);
            let perp = homely_core::geometry::Vec2::new(-dir.y, dir.x);
            let hw = op.width * 0.5;
            let ht = wall.thickness * 0.5 + 0.02;

            let p_a = homely_core::geometry::Vec2::new(mid.x - dir.x * hw, mid.y - dir.y * hw);
            let p_b = homely_core::geometry::Vec2::new(mid.x + dir.x * hw, mid.y + dir.y * hw);

            // Clear wall interior behind opening
            let gap_quad = vec![
                world_to_screen(p_a.x + perp.x * ht, p_a.y + perp.y * ht),
                world_to_screen(p_b.x + perp.x * ht, p_b.y + perp.y * ht),
                world_to_screen(p_b.x - perp.x * ht, p_b.y - perp.y * ht),
                world_to_screen(p_a.x - perp.x * ht, p_a.y - perp.y * ht),
            ];
            painter.add(egui::Shape::convex_polygon(
                gap_quad,
                egui::Color32::from_rgb(28, 32, 38),
                egui::Stroke::NONE,
            ));

            let ha_open = editor.ha_config.show_openings
                && op
                    .ha_entity_id
                    .as_ref()
                    .and_then(|eid| ha_snapshot.get(eid))
                    .is_some_and(|st| st.is_on());
            let accent = if is_op_sel {
                egui::Color32::from_rgb(80, 210, 255)
            } else if ha_open {
                egui::Color32::from_rgb(255, 95, 95)
            } else if op.opening_type == OpeningType::Door {
                egui::Color32::from_rgb(235, 175, 95)
            } else {
                egui::Color32::from_rgb(135, 205, 250)
            };

            match op.opening_type {
                OpeningType::Door => {
                    // Door leaf + quarter-circle swing arc respecting flip_side & flip_hinge
                    let side = if op.swing_flip_side { -1.0 } else { 1.0 };
                    let (hinge_pt, closed_dir) = if op.swing_flip_hinge {
                        (p_b, homely_core::geometry::Vec2::new(-dir.x, -dir.y))
                    } else {
                        (p_a, dir)
                    };
                    let swing_dir = homely_core::geometry::Vec2::new(perp.x * side, perp.y * side);
                    let hinge = world_to_screen(hinge_pt.x, hinge_pt.y);
                    let swing_tip = world_to_screen(
                        hinge_pt.x + swing_dir.x * op.width,
                        hinge_pt.y + swing_dir.y * op.width,
                    );
                    painter.line_segment([hinge, swing_tip], egui::Stroke::new(2.2, accent));

                    let mut arc_pts = Vec::with_capacity(13);
                    for step in 0..=12 {
                        let ang = (step as f64 / 12.0) * std::f64::consts::FRAC_PI_2;
                        let vx = closed_dir.x * ang.cos() + swing_dir.x * ang.sin();
                        let vy = closed_dir.y * ang.cos() + swing_dir.y * ang.sin();
                        arc_pts.push(world_to_screen(
                            hinge_pt.x + vx * op.width,
                            hinge_pt.y + vy * op.width,
                        ));
                    }
                    painter.add(egui::Shape::line(
                        arc_pts,
                        egui::Stroke::new(1.2, accent),
                    ));
                }
                OpeningType::Window | OpeningType::Cutout => {
                    // Double glass line inside wall opening
                    let off = wall.thickness * 0.2;
                    painter.line_segment(
                        [
                            world_to_screen(p_a.x + perp.x * off, p_a.y + perp.y * off),
                            world_to_screen(p_b.x + perp.x * off, p_b.y + perp.y * off),
                        ],
                        egui::Stroke::new(1.8, accent),
                    );
                    painter.line_segment(
                        [
                            world_to_screen(p_a.x - perp.x * off, p_a.y - perp.y * off),
                            world_to_screen(p_b.x - perp.x * off, p_b.y - perp.y * off),
                        ],
                        egui::Stroke::new(1.8, accent),
                    );
                }
            }
        }
    }

    // Draw placed furniture items on active level (FR-03)
    for item in editor
        .project
        .furniture
        .iter()
        .filter(|f| f.level_id == editor.active_level_id)
    {
        let (bw, bd) = editor
            .catalog
            .iter()
            .find(|c| c.id == item.catalog_item_id)
            .map(|c| (c.default_width, c.default_depth))
            .unwrap_or((1.0, 0.6));
        let hw = bw * item.transform.scale_x * 0.5;
        let hd = bd * item.transform.scale_z * 0.5;
        let cos_r = item.transform.rot_y.cos();
        let sin_r = item.transform.rot_y.sin();
        let rot_pt = |lx: f64, lz: f64| -> egui::Pos2 {
            world_to_screen(
                item.transform.pos_x + lx * cos_r + lz * sin_r,
                item.transform.pos_z - lx * sin_r + lz * cos_r,
            )
        };
        let corners = vec![
            rot_pt(-hw, -hd),
            rot_pt(hw, -hd),
            rot_pt(hw, hd),
            rot_pt(-hw, hd),
        ];
        let is_f_sel = editor.selected_furniture_id.as_deref() == Some(&item.id);
        let f_fill = if is_f_sel {
            egui::Color32::from_rgba_unmultiplied(105, 185, 255, 130)
        } else {
            egui::Color32::from_rgba_unmultiplied(185, 145, 95, 115)
        };
        let f_stroke = if is_f_sel {
            egui::Stroke::new(2.0, egui::Color32::from_rgb(100, 210, 255))
        } else {
            egui::Stroke::new(1.2, egui::Color32::from_rgb(225, 190, 140))
        };
        painter.add(egui::Shape::convex_polygon(corners, f_fill, f_stroke));
        // Front edge indicator
        painter.line_segment(
            [rot_pt(-hw * 0.6, hd), rot_pt(hw * 0.6, hd)],
            egui::Stroke::new(2.0, egui::Color32::from_rgb(255, 225, 150)),
        );
        let center_s = world_to_screen(item.transform.pos_x, item.transform.pos_z);
        if let Some(ha_eid) = item.ha_binding_json.as_deref() {
            if let Some(st) = ha_snapshot.get(ha_eid) {
                if editor.ha_config.show_presence
                    && st.domain == "binary_sensor"
                    && st.is_on()
                {
                    let radius_px = (1.8_f32 * editor.zoom_2d).max(16.0);
                    painter.circle(
                        center_s,
                        radius_px,
                        egui::Color32::from_rgba_unmultiplied(50, 215, 255, 40),
                        egui::Stroke::new(1.2, egui::Color32::from_rgb(50, 215, 255)),
                    );
                } else if st.domain == "light" && st.is_on() {
                    let [r, g, b] = st.rgb_color.unwrap_or([255, 225, 140]);
                    let radius_px = (1.4_f32 * editor.zoom_2d).max(14.0);
                    painter.circle_filled(
                        center_s,
                        radius_px,
                        egui::Color32::from_rgba_unmultiplied(r, g, b, 55),
                    );
                }
            }
        }
        painter.text(
            center_s,
            egui::Align2::CENTER_CENTER,
            &item.name,
            egui::FontId::proportional(10.0),
            egui::Color32::WHITE,
        );
    }

    // Draw staircases on active level (FR-13)
    for stair in editor
        .project
        .staircases
        .iter()
        .filter(|st| st.level_id == editor.active_level_id)
    {
        let steps = compute_staircase_steps(stair);
        let is_s_sel = editor.selected_staircase_id.as_deref() == Some(&stair.id);
        let s_fill = if is_s_sel {
            egui::Color32::from_rgba_unmultiplied(105, 185, 255, 130)
        } else {
            egui::Color32::from_rgba_unmultiplied(185, 155, 110, 120)
        };
        let s_stroke = if is_s_sel {
            egui::Stroke::new(1.5, egui::Color32::from_rgb(100, 210, 255))
        } else {
            egui::Stroke::new(1.0, egui::Color32::from_rgb(230, 200, 155))
        };
        for st in &steps {
            let hw = st.width * 0.5;
            let hd = st.depth * 0.5;
            let c = st.rot_y.cos();
            let sn = st.rot_y.sin();
            let corners = [(-hw, -hd), (hw, -hd), (hw, hd), (-hw, hd)]
                .into_iter()
                .map(|(lx, lz)| world_to_screen(st.cx + lx * c + lz * sn, st.cz - lx * sn + lz * c))
                .collect();
            painter.add(egui::Shape::convex_polygon(corners, s_fill, s_stroke));
        }
        if let (Some(first), Some(last)) = (steps.first(), steps.last()) {
            painter.line_segment(
                [
                    world_to_screen(first.cx, first.cz),
                    world_to_screen(last.cx, last.cz),
                ],
                egui::Stroke::new(2.0, egui::Color32::from_rgb(255, 235, 150)),
            );
        }
    }

    // Draw parametric shapes on active level (FR-16)
    for sh in editor
        .project
        .shapes
        .iter()
        .filter(|s| s.level_id == editor.active_level_id)
    {
        let is_sel = editor.selected_shape_id.as_deref() == Some(&sh.id);
        let fill = egui::Color32::from_rgba_unmultiplied(
            sh.color[0],
            sh.color[1],
            sh.color[2],
            if is_sel { 160 } else { 110 },
        );
        let stroke = if is_sel {
            egui::Stroke::new(2.0, egui::Color32::from_rgb(100, 210, 255))
        } else {
            egui::Stroke::new(1.2, egui::Color32::from_gray(220))
        };
        let cp = world_to_screen(sh.pos_x, sh.pos_z);
        match sh.kind {
            ShapeKind::Box => {
                let hw = sh.width * 0.5;
                let hd = sh.depth * 0.5;
                let c = sh.rot_y.cos();
                let sn = sh.rot_y.sin();
                let pts = [(-hw, -hd), (hw, -hd), (hw, hd), (-hw, hd)]
                    .into_iter()
                    .map(|(lx, lz)| world_to_screen(sh.pos_x + lx * c + lz * sn, sh.pos_z - lx * sn + lz * c))
                    .collect();
                painter.add(egui::Shape::convex_polygon(pts, fill, stroke));
            }
            ShapeKind::Cylinder | ShapeKind::Cone => {
                let r_px = ((sh.width * 0.5) as f32 * zoom).max(5.0);
                painter.circle(cp, r_px, fill, stroke);
            }
            ShapeKind::Prism => {
                let r = sh.width * 0.5;
                let n = sh.sides.max(3) as usize;
                let pts = (0..n)
                    .map(|i| {
                        let a = sh.rot_y + (i as f64 / n as f64) * std::f64::consts::TAU;
                        world_to_screen(sh.pos_x + a.cos() * r, sh.pos_z + a.sin() * r)
                    })
                    .collect();
                painter.add(egui::Shape::convex_polygon(pts, fill, stroke));
            }
        }
        painter.text(
            cp,
            egui::Align2::CENTER_CENTER,
            &sh.name,
            egui::FontId::proportional(10.0),
            egui::Color32::WHITE,
        );
    }

    let pointer_pos = response.hover_pos().filter(|p| canvas_rect.contains(*p));
    let ctrl_held = ui.input(|i| i.modifiers.ctrl || i.modifiers.command);

    // Catalog Drag & Drop preview and placement onto walls or floor (FR-03 / FR-04)
    if let Some(drag_item) = editor.dragging_catalog_item.clone() {
        let drag_pos = ui.ctx().pointer_latest_pos().filter(|p| canvas_rect.contains(*p));
        if drag_item.category == CatalogCategory::Furniture {
            if let Some(pos) = drag_pos {
                let (wx, wy) = screen_to_world(pos);
                let (px, py, rot_y, snapped_wall) =
                    snap_furniture_to_wall(wx, wy, drag_item.default_depth, editor);
                let hw = drag_item.default_width * 0.5;
                let hd = drag_item.default_depth * 0.5;
                let cos_r = rot_y.cos();
                let sin_r = rot_y.sin();
                let rot_pt = |lx: f64, lz: f64| -> egui::Pos2 {
                    world_to_screen(px + lx * cos_r + lz * sin_r, py - lx * sin_r + lz * cos_r)
                };
                let corners = vec![
                    rot_pt(-hw, -hd),
                    rot_pt(hw, -hd),
                    rot_pt(hw, hd),
                    rot_pt(-hw, hd),
                ];
                let col = if snapped_wall.is_some() {
                    egui::Color32::from_rgb(105, 235, 130)
                } else {
                    egui::Color32::from_rgb(120, 185, 255)
                };
                painter.add(egui::Shape::convex_polygon(
                    corners,
                    col.linear_multiply(0.25),
                    egui::Stroke::new(2.0, col),
                ));

                if !ui.input(|i| i.pointer.primary_down()) {
                    let id = editor.alloc_id("furn");
                    let name = match editor.lang {
                        Lang::De => drag_item.name_de.clone(),
                        Lang::En => drag_item.name_en.clone(),
                    };
                    let item = FurnitureItem {
                        id: id.clone(),
                        name,
                        level_id: editor.active_level_id.clone(),
                        catalog_item_id: drag_item.id.clone(),
                        asset_id: drag_item.asset_id.clone(),
                        transform: Transform3D {
                            pos_x: px,
                            pos_y: drag_item.default_elevation,
                            pos_z: py,
                            rot_y,
                            ..Default::default()
                        },
                        wall_mount_wall_id: snapped_wall,
                        ha_binding_json: None,
                    };
                    editor.execute_cmd(ProjectCommand::PlaceFurniture(item));
                    editor.selected_furniture_id = Some(id);
                    editor.dragging_catalog_item = None;
                }
            } else if !ui.input(|i| i.pointer.primary_down()) {
                editor.dragging_catalog_item = None;
            }
        } else {
        let wall_hit = drag_pos.and_then(|pos| {
            let (wx, wy) = screen_to_world(pos);
            find_wall_at_world(wx, wy, editor).map(|(wid, _)| (wid, wx, wy))
        });

        if let Some((ref wid, wx, wy)) = wall_hit {
            if let Some(wall) = editor.project.walls.iter().find(|w| w.id == *wid) {
                let line = tessellate_wall_centerline(wall, 0.02);
                let t = project_point_onto_polyline_t(&line, wx, wy);
                if let Some((mid, dir)) = sample_polyline_at_t(&line, t) {
                    let hw = drag_item.default_width * 0.5;
                    let p0 = world_to_screen(mid.x - dir.x * hw, mid.y - dir.y * hw);
                    let p1 = world_to_screen(mid.x + dir.x * hw, mid.y + dir.y * hw);
                    let snap_col = egui::Color32::from_rgb(105, 235, 130);
                    painter.line_segment([p0, p1], egui::Stroke::new(6.0, snap_col));

                    if drag_item.category == CatalogCategory::Door {
                        // Draw door leaf + 90-degree swing arc preview
                        let n = (-dir.y, dir.x);
                        let leaf_end = world_to_screen(
                            mid.x - dir.x * hw + n.0 * drag_item.default_width,
                            mid.y - dir.y * hw + n.1 * drag_item.default_width,
                        );
                        painter.line_segment([p0, leaf_end], egui::Stroke::new(2.0, snap_col));
                        let base_angle = dir.y.atan2(dir.x);
                        let arc_pts: Vec<egui::Pos2> = (0..=16)
                            .map(|i| {
                                let a = base_angle + (i as f64 / 16.0) * std::f64::consts::FRAC_PI_2;
                                world_to_screen(
                                    mid.x - dir.x * hw + a.cos() * drag_item.default_width,
                                    mid.y - dir.y * hw + a.sin() * drag_item.default_width,
                                )
                            })
                            .collect();
                        painter.add(egui::Shape::line(arc_pts, egui::Stroke::new(1.3, snap_col)));
                    } else {
                        // Window frame preview
                        let n = (-dir.y, dir.x);
                        let off = wall.thickness * 0.5;
                        let q = vec![
                            world_to_screen(mid.x - dir.x * hw + n.0 * off, mid.y - dir.y * hw + n.1 * off),
                            world_to_screen(mid.x + dir.x * hw + n.0 * off, mid.y + dir.y * hw + n.1 * off),
                            world_to_screen(mid.x + dir.x * hw - n.0 * off, mid.y + dir.y * hw - n.1 * off),
                            world_to_screen(mid.x - dir.x * hw - n.0 * off, mid.y - dir.y * hw - n.1 * off),
                        ];
                        painter.add(egui::Shape::closed_line(q, egui::Stroke::new(2.0, snap_col)));
                    }
                }
            }
        } else if let Some(pos) = drag_pos {
            // Ghost silhouette at cursor when not yet snapped to a wall
            let (wx, wy) = screen_to_world(pos);
            let hw = drag_item.default_width * 0.5;
            let hd = drag_item.default_depth.max(0.16) * 0.5;
            let ghost_rect = egui::Rect::from_two_pos(
                world_to_screen(wx - hw, wy - hd),
                world_to_screen(wx + hw, wy + hd),
            );
            let ghost_col = egui::Color32::from_rgba_unmultiplied(120, 185, 255, 190);
            painter.rect_filled(
                ghost_rect,
                2.0,
                egui::Color32::from_rgba_unmultiplied(120, 185, 255, 45),
            );
            painter.rect_stroke(
                ghost_rect,
                2.0,
                egui::Stroke::new(1.5, ghost_col),
                egui::StrokeKind::Inside,
            );
        }

        if !ui.input(|i| i.pointer.primary_down()) {
            if let Some((wid, wx, wy)) = wall_hit {
                insert_catalog_opening_at(editor, &wid, wx, wy, &drag_item);
            }
            editor.dragging_catalog_item = None;
        }
        }
    }

    // Live preview when chaining from `active_draw_from`
    if let Some((fx, fy)) = editor.active_draw_from {
        let fp = world_to_screen(fx, fy);
        painter.circle_stroke(fp, 9.0, egui::Stroke::new(2.0, egui::Color32::LIGHT_GREEN));
        if let Some(pos) = pointer_pos {
            let (wx, wy) = screen_to_world(pos);
            let shift_held = ui.input(|i| i.modifiers.shift);
            let (mut sx, mut sy, is_corner_snap) = snap_point_for_draw(wx, wy, editor);
            let mut flush_snapped = false;
            if shift_held {
                if let Some((fx_s, fy_s)) =
                    snap_wall_flush(wx, wy, editor, None, f64::from(editor.wall_thickness))
                {
                    sx = fx_s;
                    sy = fy_s;
                    flush_snapped = true;
                }
            }
            let sp = world_to_screen(sx, sy);
            painter.line_segment([fp, sp], egui::Stroke::new(2.0, egui::Color32::LIGHT_GREEN));
            let seg_len = ((sx - fx).powi(2) + (sy - fy).powi(2)).sqrt();
            if seg_len > 0.05 {
                let disp = editor.unit_system.meters_to_display_len(seg_len);
                let len_u = editor.unit_system.len_suffix();
                let mid_p = egui::pos2((fp.x + sp.x) * 0.5, (fp.y + sp.y) * 0.5 - 12.0);
                painter.text(
                    mid_p,
                    egui::Align2::CENTER_CENTER,
                    format!("{disp:.2}{len_u}"),
                    egui::FontId::monospace(11.0),
                    egui::Color32::LIGHT_GREEN,
                );
            }
            let snap_col = if flush_snapped {
                egui::Color32::from_rgb(90, 220, 255)
            } else if is_corner_snap {
                egui::Color32::from_rgb(255, 210, 60)
            } else {
                egui::Color32::LIGHT_GREEN
            };
            painter.circle_stroke(sp, if is_corner_snap { 10.0 } else { 6.0 }, egui::Stroke::new(2.0, snap_col));
        }
    }

    if let Some((start_w, cur_w)) = editor.selection_box {
        let rect = egui::Rect::from_two_pos(
            world_to_screen(start_w.0, start_w.1),
            world_to_screen(cur_w.0, cur_w.1),
        );
        painter.rect_filled(
            rect,
            2.0,
            egui::Color32::from_rgba_unmultiplied(70, 150, 255, 45),
        );
        painter.rect_stroke(
            rect,
            2.0,
            egui::Stroke::new(1.5, egui::Color32::from_rgb(90, 175, 255)),
            egui::StrokeKind::Inside,
        );
    }

    if !editor.exterior_draw_points.is_empty() {
        let pts_screen: Vec<egui::Pos2> = editor
            .exterior_draw_points
            .iter()
            .map(|&(x, y)| world_to_screen(x, y))
            .collect();
        let line_col = egui::Color32::from_rgb(110, 215, 165);
        for pair in pts_screen.windows(2) {
            painter.line_segment([pair[0], pair[1]], egui::Stroke::new(2.0, line_col));
        }
        for (i, sp) in pts_screen.iter().enumerate() {
            painter.circle_filled(
                *sp,
                if i == 0 && editor.tool_mode == ToolMode::DrawExteriorArea { 6.0 } else { 4.5 },
                if i == 0 && editor.tool_mode == ToolMode::DrawExteriorArea {
                    egui::Color32::LIGHT_GREEN
                } else {
                    line_col
                },
            );
        }
        if let Some(pos) = pointer_pos {
            let (wx, wy) = screen_to_world(pos);
            let (sx, sy, _) = snap_point_for_draw(wx, wy, editor);
            if let Some(&last) = pts_screen.last() {
                painter.line_segment(
                    [last, world_to_screen(sx, sy)],
                    egui::Stroke::new(1.5, line_col),
                );
            }
        }
    }

    if !editor.floor_zone_points.is_empty() {
        let pts_screen: Vec<egui::Pos2> = editor
            .floor_zone_points
            .iter()
            .map(|&(x, y)| world_to_screen(x, y))
            .collect();
        let line_col = egui::Color32::from_rgb(240, 185, 95);
        for pair in pts_screen.windows(2) {
            painter.line_segment([pair[0], pair[1]], egui::Stroke::new(2.0, line_col));
        }
        for (i, sp) in pts_screen.iter().enumerate() {
            painter.circle_filled(
                *sp,
                if i == 0 { 6.0 } else { 4.5 },
                if i == 0 {
                    egui::Color32::LIGHT_GREEN
                } else {
                    line_col
                },
            );
        }
        if let Some(pos) = pointer_pos {
            let (wx, wy) = screen_to_world(pos);
            let (sx, sy, _) = snap_point_for_draw(wx, wy, editor);
            if let Some(&last) = pts_screen.last() {
                painter.line_segment(
                    [last, world_to_screen(sx, sy)],
                    egui::Stroke::new(1.5, line_col),
                );
            }
        }
    }

    handle_2d_input(
        ui,
        editor,
        &response,
        pointer_pos,
        ctrl_held,
        &world_to_screen,
        &screen_to_world,
    );

    draw_rulers_and_cursor_coords(
        ui,
        full_rect,
        canvas_rect,
        origin,
        zoom,
        0,
        max_mx,
        0,
        max_my,
        editor.plan_width,
        editor.plan_height,
        editor.unit_system,
        pointer_pos,
        &screen_to_world,
    );
}

fn handle_2d_input(
    ui: &egui::Ui,
    editor: &mut EditorState,
    response: &egui::Response,
    pointer_pos: Option<egui::Pos2>,
    ctrl_held: bool,
    world_to_screen: &impl Fn(f64, f64) -> egui::Pos2,
    screen_to_world: &impl Fn(egui::Pos2) -> (f64, f64),
) {
    let (primary_pressed, primary_down, secondary_clicked, alt_held, shift_held) = ui.input(|i| {
        (
            i.pointer.primary_pressed(),
            i.pointer.primary_down(),
            i.pointer.secondary_clicked(),
            i.modifiers.alt,
            i.modifiers.shift,
        )
    });

    // Right-click exits building/floor-zone/exterior drawing if active, otherwise opens context menu on point or wall
    if response.hovered() && secondary_clicked {
        if !editor.exterior_draw_points.is_empty() {
            if editor.tool_mode == ToolMode::DrawExteriorArea
                && editor.exterior_draw_points.len() >= 3
            {
                finish_exterior_area(editor);
            } else if editor.tool_mode == ToolMode::DrawPathway
                && editor.exterior_draw_points.len() >= 2
            {
                finish_pathway(editor);
            } else {
                editor.exterior_draw_points.clear();
            }
            return;
        }
        if !editor.floor_zone_points.is_empty() {
            if editor.floor_zone_points.len() >= 3 {
                finish_floor_zone_polygon(editor);
            } else {
                editor.floor_zone_points.clear();
            }
            return;
        }
        if editor.active_draw_from.is_some() {
            editor.active_draw_from = None;
            editor.status = "Building finished.".into();
            return;
        }
        if let Some(pos) = pointer_pos {
            if let Some((wid, idx, _)) = find_anchor_at_pos(editor, pos, world_to_screen) {
                editor.selected_wall_id = Some(wid.clone());
                editor.selected_anchor_index = Some(idx);
                editor.context_menu = Some(ContextMenuState {
                    screen_pos: pos,
                    kind: ContextMenuKind::Point {
                        wall_id: wid,
                        anchor_index: idx,
                    },
                });
                return;
            }
            let (wx, wy) = screen_to_world(pos);
            if let Some(op_id) = find_opening_at_world(wx, wy, editor) {
                editor.selected_opening_id = Some(op_id.clone());
                editor.selected_anchor_index = None;
                editor.context_menu = Some(ContextMenuState {
                    screen_pos: pos,
                    kind: ContextMenuKind::Opening { opening_id: op_id },
                });
                return;
            }
            if let Some((wid, _)) = find_wall_at_world(wx, wy, editor) {
                editor.selected_wall_id = Some(wid.clone());
                editor.selected_anchor_index = None;
                editor.selected_opening_id = None;
                editor.context_menu = Some(ContextMenuState {
                    screen_pos: pos,
                    kind: ContextMenuKind::Wall {
                        wall_id: wid,
                        wx,
                        wy,
                    },
                });
                return;
            }
            editor.context_menu = None;
        }
    }

    if response.hovered() && primary_pressed {
        editor.context_menu = None;
        if let Some(pos) = pointer_pos {
            if editor.active_draw_from.is_some() {
                advance_building_mode(editor, pos, shift_held, screen_to_world);
                return;
            }
            if ctrl_held || editor.tool_mode == ToolMode::DrawWallPoint {
                handle_ctrl_left_click(editor, pos, shift_held, world_to_screen, screen_to_world);
                return;
            }
            if alt_held || editor.tool_mode == ToolMode::MarqueeSelect {
                let (wx, wy) = screen_to_world(pos);
                editor.selection_box = Some(((wx, wy), (wx, wy)));
                return;
            }
            if editor.tool_mode == ToolMode::PlaceShape {
                let (wx, wy) = screen_to_world(pos);
                let sx = snap_grid(wx, editor.unit_system).clamp(0.0, editor.plan_width);
                let sy = snap_grid(wy, editor.unit_system).clamp(0.0, editor.plan_height);
                let id = editor.alloc_id("shape");
                let num = editor.project.shapes.len() + 1;
                let shape = ParametricShape {
                    id: id.clone(),
                    name: format!("Shape {num}"),
                    level_id: editor.active_level_id.clone(),
                    kind: ShapeKind::Box,
                    pos_x: sx,
                    pos_y: 0.0,
                    pos_z: sy,
                    rot_y: 0.0,
                    width: 1.0,
                    height: 1.0,
                    depth: 1.0,
                    sides: 6,
                    texture: SurfaceTexture::Concrete,
                    color: [195, 192, 185],
                };
                editor.execute_cmd(ProjectCommand::AddShape(shape));
                editor.selected_shape_id = Some(id);
                editor.tool_mode = ToolMode::Select;
                return;
            }
            if editor.tool_mode == ToolMode::PlaceStaircase {
                let (wx, wy) = screen_to_world(pos);
                let sx = snap_grid(wx, editor.unit_system).clamp(0.0, editor.plan_width);
                let sy = snap_grid(wy, editor.unit_system).clamp(0.0, editor.plan_height);
                let total_rise = editor
                    .project
                    .levels
                    .iter()
                    .find(|l| l.id == editor.active_level_id)
                    .map(|l| l.height + l.floor_slab_thickness)
                    .unwrap_or(2.8);
                let id = editor.alloc_id("stair");
                let num = editor.project.staircases.len() + 1;
                let stair = Staircase {
                    id: id.clone(),
                    name: format!("Stair {num}"),
                    level_id: editor.active_level_id.clone(),
                    style: StairStyle::Straight,
                    pos_x: sx,
                    pos_z: sy,
                    rot_y: 0.0,
                    width: 1.0,
                    total_rise,
                    tread_depth: 0.26,
                    step_count: 14,
                    has_railing: true,
                    flip_turn: false,
                };
                editor.execute_cmd(ProjectCommand::AddStaircase(stair));
                editor.selected_staircase_id = Some(id);
                editor.tool_mode = ToolMode::Select;
                return;
            }
            if editor.tool_mode == ToolMode::DrawExteriorArea
                || editor.tool_mode == ToolMode::DrawPathway
            {
                let (wx, wy) = screen_to_world(pos);
                if editor.tool_mode == ToolMode::DrawExteriorArea
                    && editor.exterior_draw_points.len() >= 3
                {
                    let first = editor.exterior_draw_points[0];
                    if world_to_screen(first.0, first.1).distance(pos) <= 14.0 {
                        finish_exterior_area(editor);
                        return;
                    }
                }
                let (sx, sy, _) = snap_point_for_draw(wx, wy, editor);
                editor.exterior_draw_points.push((sx, sy));
                return;
            }
            if editor.tool_mode == ToolMode::DrawFloorZone {
                let (wx, wy) = screen_to_world(pos);
                if editor.floor_zone_points.len() >= 3 {
                    let first = editor.floor_zone_points[0];
                    if world_to_screen(first.0, first.1).distance(pos) <= 14.0 {
                        finish_floor_zone_polygon(editor);
                        return;
                    }
                }
                let (sx, sy, _) = snap_point_for_draw(wx, wy, editor);
                editor.floor_zone_points.push((sx, sy));
                return;
            }

            // Standard mode (no modifier): select/drag handle, anchor, or wall
            let hit_radius = 11.0_f32;
            let mut started_drag: Option<DragAnchorState> = None;

            if let Some(sel_id) = editor.selected_wall_id.as_deref() {
                if let Some(wall) = editor.project.walls.iter().find(|w| w.id == sel_id) {
                    for (idx, a) in wall.anchors.iter().enumerate() {
                        if let (Some(ix), Some(iy)) = (a.handle_in_x, a.handle_in_y) {
                            if world_to_screen(ix, iy).distance(pos) <= hit_radius {
                                editor.selected_anchor_index = Some(idx);
                                started_drag = Some(DragAnchorState {
                                    wall_id: wall.id.clone(),
                                    anchor_index: idx,
                                    kind: DragHandleKind::HandleIn,
                                    original_anchor: a.clone(),
                                    linked_anchors: Vec::new(),
                                });
                                break;
                            }
                        }
                        if let (Some(ox), Some(oy)) = (a.handle_out_x, a.handle_out_y) {
                            if world_to_screen(ox, oy).distance(pos) <= hit_radius {
                                editor.selected_anchor_index = Some(idx);
                                started_drag = Some(DragAnchorState {
                                    wall_id: wall.id.clone(),
                                    anchor_index: idx,
                                    kind: DragHandleKind::HandleOut,
                                    original_anchor: a.clone(),
                                    linked_anchors: Vec::new(),
                                });
                                break;
                            }
                        }
                    }
                }
            }

            if started_drag.is_none() {
                if let Some((wid, idx, orig)) = find_anchor_at_pos(editor, pos, world_to_screen) {
                    let linked = collect_linked_anchors(editor, &wid, idx, orig.pos_x, orig.pos_y);
                    editor.selected_wall_id = Some(wid.clone());
                    editor.selected_anchor_index = Some(idx);
                    editor.dirty_3d = true;
                    editor.status = if linked.is_empty() {
                        format!("Selected {wid} #{idx}.")
                    } else {
                        format!("Shared corner ({} walls).", linked.len() + 1)
                    };
                    started_drag = Some(DragAnchorState {
                        wall_id: wid,
                        anchor_index: idx,
                        kind: DragHandleKind::Anchor,
                        original_anchor: orig,
                        linked_anchors: linked,
                    });
                }
            }

            if started_drag.is_none() {
                let (wx, wy) = screen_to_world(pos);
                if let Some(op_id) = find_opening_at_world(wx, wy, editor) {
                    editor.selected_opening_id = Some(op_id.clone());
                    editor.selected_anchor_index = None;
                    editor.status = format!("Selected opening {op_id}.");
                } else if let Some((wid, _)) = find_wall_at_world(wx, wy, editor) {
                    if editor.selected_group_wall_ids.contains(&wid) {
                        editor.building_drag = Some(BuildingDragState {
                            wall_ids: editor.selected_group_wall_ids.clone(),
                            furniture_ids: editor.selected_group_furniture_ids.clone(),
                            start_world: (wx, wy),
                            applied_dx: 0.0,
                            applied_dy: 0.0,
                            click_to_place: false,
                        });
                        editor.status = format!(
                            "Moving selected group ({} walls)...",
                            editor.selected_group_wall_ids.len()
                        );
                        return;
                    }
                    editor.selected_wall_id = Some(wid.clone());
                    editor.selected_anchor_index = None;
                    editor.selected_opening_id = None;
                    editor.selected_floor_zone_id = None;
                    editor.selected_exterior_area_id = None;
                    editor.selected_pathway_id = None;
                    editor.dirty_3d = true;
                    editor.status = format!("Selected {wid}.");
                } else if let Some(hit) = hit_test_selected_poly_handle(editor, pos, world_to_screen) {
                    editor.dragging_poly_handle = Some(hit);
                    return;
                } else if let Some(shid) = editor
                    .project
                    .shapes
                    .iter()
                    .rev()
                    .find(|s| {
                        s.level_id == editor.active_level_id
                            && (wx - s.pos_x).abs() <= s.width * 0.5 + 0.1
                            && (wy - s.pos_z).abs() <= s.depth.max(s.width) * 0.5 + 0.1
                    })
                    .map(|s| s.id.clone())
                {
                    editor.selected_shape_id = Some(shid.clone());
                    editor.dragging_shape_id = Some(shid);
                    editor.selected_staircase_id = None;
                    editor.selected_furniture_id = None;
                    editor.selected_wall_id = None;
                    editor.selected_anchor_index = None;
                    editor.selected_opening_id = None;
                    editor.selected_floor_zone_id = None;
                    return;
                } else if let Some(sid) = editor
                    .project
                    .staircases
                    .iter()
                    .rev()
                    .find(|st| {
                        if st.level_id != editor.active_level_id {
                            return false;
                        }
                        let (x0, z0, x1, z1) = staircase_footprint_aabb(st);
                        wx >= x0 - 0.1 && wx <= x1 + 0.1 && wy >= z0 - 0.1 && wy <= z1 + 0.1
                    })
                    .map(|st| st.id.clone())
                {
                    editor.selected_staircase_id = Some(sid.clone());
                    editor.dragging_staircase_id = Some(sid);
                    editor.selected_furniture_id = None;
                    editor.selected_wall_id = None;
                    editor.selected_anchor_index = None;
                    editor.selected_opening_id = None;
                    editor.selected_floor_zone_id = None;
                    return;
                } else if let Some(fid) = find_furniture_at_world(wx, wy, editor) {
                    editor.selected_furniture_id = Some(fid.clone());
                    editor.dragging_furniture_id = Some(fid);
                    editor.selected_wall_id = None;
                    editor.selected_anchor_index = None;
                    editor.selected_opening_id = None;
                    editor.selected_floor_zone_id = None;
                    editor.selected_exterior_area_id = None;
                    editor.selected_pathway_id = None;
                    return;
                } else if let Some(zid) = editor
                    .project
                    .floor_zones
                    .iter()
                    .rev()
                    .find(|z| {
                        if z.level_id != editor.active_level_id || z.anchors.len() < 3 {
                            return false;
                        }
                        let poly = tessellate_anchors(&z.anchors, true, 0.02);
                        point_in_polygon(homely_core::geometry::Vec2::new(wx, wy), &poly)
                    })
                    .map(|z| z.id.clone())
                {
                    editor.selected_floor_zone_id = Some(zid.clone());
                    editor.selected_exterior_area_id = None;
                    editor.selected_pathway_id = None;
                    editor.selected_wall_id = None;
                    editor.selected_anchor_index = None;
                    editor.selected_opening_id = None;
                    editor.selected_room_sig = None;
                    editor.status = format!("Selected floor zone {zid}.");
                } else if let Some(aid) = editor
                    .project
                    .exterior_areas
                    .iter()
                    .rev()
                    .find(|a| {
                        if a.anchors.len() < 3 {
                            return false;
                        }
                        let poly = tessellate_anchors(&a.anchors, true, 0.02);
                        point_in_polygon(homely_core::geometry::Vec2::new(wx, wy), &poly)
                    })
                    .map(|a| a.id.clone())
                {
                    editor.selected_exterior_area_id = Some(aid.clone());
                    editor.selected_floor_zone_id = None;
                    editor.selected_pathway_id = None;
                    editor.selected_wall_id = None;
                    editor.selected_anchor_index = None;
                    editor.selected_opening_id = None;
                    editor.selected_room_sig = None;
                    editor.status = format!("Selected exterior area {aid}.");
                } else if let Some(pid) = editor
                    .project
                    .pathways
                    .iter()
                    .rev()
                    .find(|p| {
                        let line = tessellate_anchors(&p.anchors, false, 0.02);
                        line.windows(2).any(|w| {
                            point_to_segment_dist(wx, wy, w[0].x, w[0].y, w[1].x, w[1].y)
                                <= p.width * 0.5 + 0.15
                        })
                    })
                    .map(|p| p.id.clone())
                {
                    editor.selected_pathway_id = Some(pid.clone());
                    editor.selected_floor_zone_id = None;
                    editor.selected_exterior_area_id = None;
                    editor.selected_wall_id = None;
                    editor.selected_anchor_index = None;
                    editor.selected_opening_id = None;
                    editor.selected_room_sig = None;
                    editor.status = format!("Selected pathway {pid}.");
                } else {
                    editor.selected_floor_zone_id = None;
                    editor.selected_exterior_area_id = None;
                    editor.selected_pathway_id = None;
                    editor.selected_group_wall_ids.clear();
                    editor.selected_group_furniture_ids.clear();
                }
            }

            editor.drag_state = started_drag;
        }
    }

    // Active shape drag
    if let Some(shid) = editor.dragging_shape_id.clone() {
        if primary_down {
            if let Some(pos) = pointer_pos {
                let (wx, wy) = screen_to_world(pos);
                let sx = snap_grid(wx, editor.unit_system).clamp(0.0, editor.plan_width);
                let sy = snap_grid(wy, editor.unit_system).clamp(0.0, editor.plan_height);
                if let Some(sh) = editor.project.shapes.iter_mut().find(|s| s.id == shid) {
                    sh.pos_x = sx;
                    sh.pos_z = sy;
                    editor.dirty_3d = true;
                }
            }
            return;
        } else {
            editor.dragging_shape_id = None;
            return;
        }
    }

    // Active staircase drag
    if let Some(sid) = editor.dragging_staircase_id.clone() {
        if primary_down {
            if let Some(pos) = pointer_pos {
                let (wx, wy) = screen_to_world(pos);
                let sx = snap_grid(wx, editor.unit_system).clamp(0.0, editor.plan_width);
                let sy = snap_grid(wy, editor.unit_system).clamp(0.0, editor.plan_height);
                if let Some(st) = editor.project.staircases.iter_mut().find(|s| s.id == sid) {
                    st.pos_x = sx;
                    st.pos_z = sy;
                    editor.dirty_3d = true;
                }
            }
            return;
        } else {
            editor.dragging_staircase_id = None;
            return;
        }
    }

    // Active furniture drag with optional Object-to-Wall normal snap
    if let Some(fid) = editor.dragging_furniture_id.clone() {
        if primary_down {
            if let Some(pos) = pointer_pos {
                let (wx, wy) = screen_to_world(pos);
                let depth = editor
                    .project
                    .furniture
                    .iter()
                    .find(|f| f.id == fid)
                    .and_then(|f| {
                        editor
                            .catalog
                            .iter()
                            .find(|c| c.id == f.catalog_item_id)
                            .map(|c| c.default_depth * f.transform.scale_z)
                    })
                    .unwrap_or(0.6);
                let (px, py, rot_y, wall_id) = if alt_held {
                    (
                        snap_grid(wx, editor.unit_system).clamp(0.0, editor.plan_width),
                        snap_grid(wy, editor.unit_system).clamp(0.0, editor.plan_height),
                        editor
                            .project
                            .furniture
                            .iter()
                            .find(|f| f.id == fid)
                            .map(|f| f.transform.rot_y)
                            .unwrap_or(0.0),
                        None,
                    )
                } else {
                    snap_furniture_to_wall(wx, wy, depth, editor)
                };
                if let Some(item) = editor.project.furniture.iter_mut().find(|f| f.id == fid) {
                    item.transform.pos_x = px;
                    item.transform.pos_z = py;
                    if wall_id.is_some() {
                        item.transform.rot_y = rot_y;
                    }
                    item.wall_mount_wall_id = wall_id;
                    editor.dirty_3d = true;
                }
            }
            return;
        } else {
            editor.dragging_furniture_id = None;
            return;
        }
    }

    // Active poly-Bezier handle drag (FloorZone / ExteriorArea / Pathway)
    if let Some((target, v_idx, kind)) = editor.dragging_poly_handle.clone() {
        if primary_down {
            if let Some(pos) = pointer_pos {
                let (wx, wy) = screen_to_world(pos);
                let sx = snap_grid(wx, editor.unit_system).clamp(0.0, editor.plan_width);
                let sy = snap_grid(wy, editor.unit_system).clamp(0.0, editor.plan_height);
                let anchors_opt = match &target {
                    PolyEditTarget::FloorZone(id) => editor
                        .project
                        .floor_zones
                        .iter_mut()
                        .find(|z| z.id == *id)
                        .map(|z| &mut z.anchors),
                    PolyEditTarget::ExteriorArea(id) => editor
                        .project
                        .exterior_areas
                        .iter_mut()
                        .find(|a| a.id == *id)
                        .map(|a| &mut a.anchors),
                    PolyEditTarget::Pathway(id) => editor
                        .project
                        .pathways
                        .iter_mut()
                        .find(|p| p.id == *id)
                        .map(|p| &mut p.anchors),
                };
                if let Some(anchors) = anchors_opt {
                    if let Some(a) = anchors.get_mut(v_idx) {
                        apply_poly_handle_drag(a, kind, sx, sy, wx, wy);
                        editor.dirty_3d = true;
                    }
                }
            }
            return;
        } else {
            editor.dragging_poly_handle = None;
            return;
        }
    }

    // Active Alt+Drag selection marquee box
    if let Some((start_w, mut cur_w)) = editor.selection_box.take() {
        if primary_down {
            if let Some(pos) = pointer_pos {
                cur_w = screen_to_world(pos);
            }
            editor.selection_box = Some((start_w, cur_w));
            return;
        } else {
            let min_x = start_w.0.min(cur_w.0);
            let max_x = start_w.0.max(cur_w.0);
            let min_y = start_w.1.min(cur_w.1);
            let max_y = start_w.1.max(cur_w.1);

            let wall_ids: Vec<String> = editor
                .project
                .walls
                .iter()
                .filter(|w| {
                    w.level_id == editor.active_level_id
                        && w.anchors.iter().any(|a| {
                            a.pos_x >= min_x
                                && a.pos_x <= max_x
                                && a.pos_y >= min_y
                                && a.pos_y <= max_y
                        })
                })
                .map(|w| w.id.clone())
                .collect();

            let furniture_ids: Vec<String> = editor
                .project
                .furniture
                .iter()
                .filter(|f| {
                    f.level_id == editor.active_level_id
                        && ((f.transform.pos_x >= min_x
                            && f.transform.pos_x <= max_x
                            && f.transform.pos_z >= min_y
                            && f.transform.pos_z <= max_y)
                            || f.wall_mount_wall_id
                                .as_ref()
                                .is_some_and(|wid| wall_ids.contains(wid)))
                })
                .map(|f| f.id.clone())
                .collect();

            editor.status = format!(
                "Group selected: {} walls, {} items",
                wall_ids.len(),
                furniture_ids.len()
            );
            editor.selected_group_wall_ids = wall_ids;
            editor.selected_group_furniture_ids = furniture_ids;
            return;
        }
    }

    // Active building / group move (direct drag until release, or click-to-place from context menu)
    if let Some(mut bdrag) = editor.building_drag.take() {
        let keep_moving = if bdrag.click_to_place {
            !primary_pressed
        } else {
            primary_down
        };
        if keep_moving {
            if let Some(pos) = pointer_pos {
                let (wx, wy) = screen_to_world(pos);
                let total_dx = snap_grid(wx - bdrag.start_world.0, editor.unit_system);
                let total_dy = snap_grid(wy - bdrag.start_world.1, editor.unit_system);
                let step_dx = total_dx - bdrag.applied_dx;
                let step_dy = total_dy - bdrag.applied_dy;
                if step_dx.abs() > 1e-9 || step_dy.abs() > 1e-9 {
                    let _ = ProjectCommand::MoveBuilding {
                        wall_ids: bdrag.wall_ids.clone(),
                        furniture_ids: bdrag.furniture_ids.clone(),
                        dx: step_dx,
                        dy: step_dy,
                    }
                    .apply(&mut editor.project);
                    bdrag.applied_dx = total_dx;
                    bdrag.applied_dy = total_dy;
                    editor.dirty_3d = true;
                }
            }
            editor.building_drag = Some(bdrag);
            return;
        } else if bdrag.applied_dx.abs() > 1e-9 || bdrag.applied_dy.abs() > 1e-9 {
            // Undo temporary preview delta and record as a single reversible MoveBuilding command
            let _ = ProjectCommand::MoveBuilding {
                wall_ids: bdrag.wall_ids.clone(),
                furniture_ids: bdrag.furniture_ids.clone(),
                dx: -bdrag.applied_dx,
                dy: -bdrag.applied_dy,
            }
            .apply(&mut editor.project);
            editor.execute_cmd(ProjectCommand::MoveBuilding {
                wall_ids: bdrag.wall_ids,
                furniture_ids: bdrag.furniture_ids,
                dx: bdrag.applied_dx,
                dy: bdrag.applied_dy,
            });
            editor.status = "Moved building.".into();
            return;
        }
    }

    // Active drag
    if primary_down {
        if let (Some(drag), Some(pos)) = (editor.drag_state.clone(), pointer_pos) {
            let (wx, wy) = screen_to_world(pos);
            let (sx, sy) = match drag.kind {
                DragHandleKind::Anchor => {
                    if shift_held {
                        let thick = editor
                            .project
                            .walls
                            .iter()
                            .find(|w| w.id == drag.wall_id)
                            .map(|w| w.thickness)
                            .unwrap_or(f64::from(editor.wall_thickness));
                        snap_wall_flush(wx, wy, editor, Some(&drag.wall_id), thick)
                            .unwrap_or_else(|| snap_point_for_drag(wx, wy, editor, &drag))
                    } else {
                        snap_point_for_drag(wx, wy, editor, &drag)
                    }
                }
                _ => (
                    snap_grid(wx, editor.unit_system).clamp(0.0, editor.plan_width),
                    snap_grid(wy, editor.unit_system).clamp(0.0, editor.plan_height),
                ),
            };

            let mut moved = false;
            if let Some(wall) = editor.project.walls.iter_mut().find(|w| w.id == drag.wall_id) {
                if let Some(a) = wall.anchors.get_mut(drag.anchor_index) {
                    match drag.kind {
                        DragHandleKind::Anchor => {
                            if (sx - a.pos_x).abs() > 1e-9 || (sy - a.pos_y).abs() > 1e-9 {
                                shift_anchor(a, sx, sy);
                                moved = true;
                                editor.dirty_3d = true;
                            }
                        }
                        DragHandleKind::HandleIn => {
                            a.handle_in_x = Some(sx);
                            a.handle_in_y = Some(sy);
                            editor.dirty_3d = true;
                        }
                        DragHandleKind::HandleOut => {
                            a.handle_out_x = Some(sx);
                            a.handle_out_y = Some(sy);
                            editor.dirty_3d = true;
                        }
                    }
                }
            }
            if moved {
                for (lwid, lidx, _) in &drag.linked_anchors {
                    if let Some(wall) = editor.project.walls.iter_mut().find(|w| w.id == *lwid) {
                        if let Some(a) = wall.anchors.get_mut(*lidx) {
                            shift_anchor(a, sx, sy);
                        }
                    }
                }
            }
        }
    } else if let Some(drag) = editor.drag_state.take() {
        let mut cmds = Vec::new();
        if let Some(new_anchor) = editor
            .project
            .walls
            .iter_mut()
            .find(|w| w.id == drag.wall_id)
            .and_then(|w| w.anchors.get_mut(drag.anchor_index))
            .map(|slot| std::mem::replace(slot, drag.original_anchor.clone()))
        {
            if new_anchor != drag.original_anchor {
                cmds.push(ProjectCommand::UpdateWallAnchor {
                    wall_id: drag.wall_id,
                    anchor_index: drag.anchor_index,
                    anchor: new_anchor,
                });
            }
        }
        for (lwid, lidx, orig) in drag.linked_anchors {
            if let Some(new_anchor) = editor
                .project
                .walls
                .iter_mut()
                .find(|w| w.id == lwid)
                .and_then(|w| w.anchors.get_mut(lidx))
                .map(|slot| std::mem::replace(slot, orig.clone()))
            {
                if new_anchor != orig {
                    cmds.push(ProjectCommand::UpdateWallAnchor {
                        wall_id: lwid,
                        anchor_index: lidx,
                        anchor: new_anchor,
                    });
                }
            }
        }
        if cmds.len() == 1 {
            editor.execute_cmd(cmds.remove(0));
        } else if !cmds.is_empty() {
            editor.execute_cmd(ProjectCommand::Batch(cmds));
        }
    }
}

fn start_building_drag(
    editor: &mut EditorState,
    seed_wall_id: &str,
    wx: f64,
    wy: f64,
    click_to_place: bool,
) {
    let level_walls: Vec<Wall> = editor
        .project
        .walls
        .iter()
        .filter(|w| w.level_id == editor.active_level_id)
        .cloned()
        .collect();
    let wall_ids = collect_connected_building_walls(&level_walls, seed_wall_id);
    if wall_ids.is_empty() {
        return;
    }

    let building_walls: Vec<Wall> = level_walls
        .into_iter()
        .filter(|w| wall_ids.contains(&w.id))
        .collect();
    let building_rooms = detect_rooms(&building_walls, 2.6);
    let furniture_ids: Vec<String> = editor
        .project
        .furniture
        .iter()
        .filter(|f| {
            f.level_id == editor.active_level_id
                && (f
                    .wall_mount_wall_id
                    .as_ref()
                    .is_some_and(|wid| wall_ids.contains(wid))
                    || building_rooms.iter().any(|r| {
                        point_in_polygon(
                            homely_core::geometry::Vec2::new(f.transform.pos_x, f.transform.pos_z),
                            &r.polygon,
                        )
                    }))
        })
        .map(|f| f.id.clone())
        .collect();

    editor.status = format!("Moving building ({} walls)...", wall_ids.len());
    editor.building_drag = Some(BuildingDragState {
        wall_ids,
        furniture_ids,
        start_world: (wx, wy),
        applied_dx: 0.0,
        applied_dy: 0.0,
        click_to_place,
    });
}

fn advance_building_mode(
    editor: &mut EditorState,
    pos: egui::Pos2,
    shift_held: bool,
    screen_to_world: &impl Fn(egui::Pos2) -> (f64, f64),
) {
    let Some((fx, fy)) = editor.active_draw_from else {
        return;
    };
    let (wx, wy) = screen_to_world(pos);
    let (mut sx, mut sy, mut docked_to_existing) = snap_point_for_draw(wx, wy, editor);
    if shift_held {
        if let Some((fx_s, fy_s)) =
            snap_wall_flush(wx, wy, editor, None, f64::from(editor.wall_thickness))
        {
            sx = fx_s;
            sy = fy_s;
            docked_to_existing = false;
        }
    }

    if (fx - sx).abs() > 1e-4 || (fy - sy).abs() > 1e-4 {
        editor.create_two_point_wall(fx, fy, sx, sy);
        if docked_to_existing {
            editor.active_draw_from = None;
            editor.status = format!("Docked at ({sx:.2}m, {sy:.2}m) — building finished.");
        } else {
            editor.active_draw_from = Some((sx, sy));
            editor.status = format!("Point ({sx:.2}m, {sy:.2}m) — Left-click next point (Right-click/Esc to stop)");
        }
    }
}

fn handle_ctrl_left_click(
    editor: &mut EditorState,
    pos: egui::Pos2,
    shift_held: bool,
    world_to_screen: &impl Fn(f64, f64) -> egui::Pos2,
    screen_to_world: &impl Fn(egui::Pos2) -> (f64, f64),
) {
    // 1. Ctrl+Click on an existing anchor point -> enter building mode from that point
    if let Some((wid, idx, orig)) = find_anchor_at_pos(editor, pos, world_to_screen) {
        editor.selected_wall_id = Some(wid);
        editor.selected_anchor_index = Some(idx);
        editor.active_draw_from = Some((orig.pos_x, orig.pos_y));
        editor.status = format!(
            "Building from ({:.2}m, {:.2}m) — Left-click next point (Right-click/Esc to stop)",
            orig.pos_x, orig.pos_y
        );
        return;
    }

    let (wx, wy) = screen_to_world(pos);

    // 2. Ctrl+Click on a wall line -> insert anchor point ONLY (does not enter building mode)
    if let Some((wid, _)) = find_wall_at_world(wx, wy, editor) {
        let sx = snap_grid(wx, editor.unit_system).clamp(0.0, editor.plan_width);
        let sy = snap_grid(wy, editor.unit_system).clamp(0.0, editor.plan_height);
        split_wall_at_point(editor, &wid, sx, sy);
        return;
    }

    // 3. Ctrl+Click on empty space -> enter building mode at this point
    let (mut sx, mut sy, _) = snap_point_for_draw(wx, wy, editor);
    if shift_held {
        if let Some((fx_s, fy_s)) =
            snap_wall_flush(wx, wy, editor, None, f64::from(editor.wall_thickness))
        {
            sx = fx_s;
            sy = fy_s;
        }
    }
    editor.active_draw_from = Some((sx, sy));
    editor.status = format!("Building from ({sx:.2}m, {sy:.2}m) — Left-click next point (Right-click/Esc to stop)");
}

fn split_wall_at_point(editor: &mut EditorState, wall_id: &str, sx: f64, sy: f64) {
    let Some(wall) = editor.project.walls.iter().find(|w| w.id == wall_id).cloned() else {
        return;
    };
    if wall.anchors.len() < 2 {
        return;
    }
    let a0 = wall.anchors[0].clone();
    let a1 = wall.anchors[wall.anchors.len() - 1].clone();

    let w1_id = editor.alloc_id("wall");
    let w2_id = editor.alloc_id("wall");
    let mid_id1 = editor.alloc_id("anchor");
    let mid_id2 = editor.alloc_id("anchor");

    let w1 = Wall {
        id: w1_id.clone(),
        name: w1_id.clone(),
        level_id: wall.level_id.clone(),
        is_closed_loop: false,
        thickness: wall.thickness,
        start_height: wall.start_height,
        end_height: wall.end_height,
        side_a_finish: wall.side_a_finish.clone(),
        side_b_finish: wall.side_b_finish.clone(),
        anchors: vec![a0, corner(&mid_id1, sx, sy)],
    };
    let w2 = Wall {
        id: w2_id.clone(),
        name: w2_id,
        level_id: wall.level_id,
        is_closed_loop: false,
        thickness: wall.thickness,
        start_height: wall.start_height,
        end_height: wall.end_height,
        side_a_finish: wall.side_a_finish,
        side_b_finish: wall.side_b_finish,
        anchors: vec![corner(&mid_id2, sx, sy), a1],
    };

    editor.execute_cmd(ProjectCommand::Batch(vec![
        ProjectCommand::RemoveWall {
            wall_id: wall_id.to_string(),
        },
        ProjectCommand::AddWall(w1),
        ProjectCommand::AddWall(w2),
    ]));
    editor.selected_wall_id = Some(w1_id);
    editor.selected_anchor_index = Some(1);
    editor.status = format!("Inserted point at ({sx:.2}m, {sy:.2}m).");
}

fn context_menu_item(ui: &mut egui::Ui, label: &str, width: f32) -> bool {
    let desired_size = egui::vec2(width, 24.0);
    let (rect, response) = ui.allocate_exact_size(desired_size, egui::Sense::click());
    if ui.is_rect_visible(rect) {
        let hovered = response.hovered();
        if hovered {
            ui.painter().rect_filled(
                rect,
                3.0,
                egui::Color32::from_rgb(52, 92, 148),
            );
        }
        ui.painter().text(
            egui::pos2(rect.left() + 10.0, rect.center().y),
            egui::Align2::LEFT_CENTER,
            label,
            egui::FontId::proportional(12.5),
            if hovered {
                egui::Color32::WHITE
            } else {
                egui::Color32::from_gray(225)
            },
        );
    }
    response.clicked()
}

fn measure_menu_width(ctx: &egui::Context, labels: &[&str]) -> f32 {
    let font = egui::FontId::proportional(12.5);
    let max_text_w = ctx.fonts_mut(|fonts| {
        labels
            .iter()
            .map(|l| {
                fonts
                    .layout_no_wrap((*l).to_string(), font.clone(), egui::Color32::WHITE)
                    .size()
                    .x
            })
            .fold(0.0_f32, f32::max)
    });
    (max_text_w + 22.0).max(110.0)
}

fn draw_context_menu(ctx: &egui::Context, editor: &mut EditorState) {
    let Some(menu) = editor.context_menu.clone() else {
        return;
    };
    let s = tr(editor.lang);
    let mut close_menu = false;

    let area_resp = egui::Area::new(egui::Id::new("canvas_context_menu"))
        .order(egui::Order::Foreground)
        .fixed_pos(menu.screen_pos)
        .show(ctx, |ui| {
            egui::Frame::menu(ui.style())
                .inner_margin(egui::Margin::symmetric(4, 4))
                .show(ui, |ui| {
                    ui.spacing_mut().item_spacing.y = 1.0;
                    match menu.kind {
                        ContextMenuKind::Point {
                            ref wall_id,
                            anchor_index,
                        } => {
                            if let Some(wall) = editor.project.walls.iter().find(|w| w.id == *wall_id).cloned() {
                                if let Some(a) = wall.anchors.get(anchor_index).cloned() {
                                    let is_curve = a.point_type != PointType::Corner;
                                    let toggle_label = if is_curve { s.ctx_to_corner } else { s.ctx_to_curve };
                                    let w = measure_menu_width(
                                        ctx,
                                        &[
                                            toggle_label,
                                            s.ctx_continue_wall,
                                            s.ctx_move_building,
                                            s.ctx_delete_point,
                                        ],
                                    );
                                    ui.set_width(w);
                                    if context_menu_item(ui, toggle_label, w) {
                                        let mut updated = a.clone();
                                        if is_curve {
                                            updated.point_type = PointType::Corner;
                                            updated.handle_in_x = None;
                                            updated.handle_in_y = None;
                                            updated.handle_out_x = None;
                                            updated.handle_out_y = None;
                                        } else {
                                            enable_curve_handles(&wall, anchor_index, &mut updated);
                                        }
                                        editor.execute_cmd(ProjectCommand::UpdateWallAnchor {
                                            wall_id: wall_id.clone(),
                                            anchor_index,
                                            anchor: updated,
                                        });
                                        close_menu = true;
                                    }
                                    if context_menu_item(ui, s.ctx_continue_wall, w) {
                                        editor.active_draw_from = Some((a.pos_x, a.pos_y));
                                        close_menu = true;
                                    }
                                    if context_menu_item(ui, s.ctx_move_building, w) {
                                        start_building_drag(editor, wall_id, a.pos_x, a.pos_y, true);
                                        close_menu = true;
                                    }
                                    ui.separator();
                                    if context_menu_item(ui, s.ctx_delete_point, w) {
                                        editor.selected_wall_id = Some(wall_id.clone());
                                        editor.selected_anchor_index = Some(anchor_index);
                                        delete_selected_point(editor);
                                        close_menu = true;
                                    }
                                }
                            }
                        }
                        ContextMenuKind::Wall {
                            ref wall_id,
                            wx,
                            wy,
                        } => {
                            let w = measure_menu_width(
                                ctx,
                                &[
                                    s.ctx_insert_door,
                                    s.ctx_insert_window,
                                    s.ctx_insert_point,
                                    s.ctx_move_building,
                                    s.ctx_delete_wall,
                                ],
                            );
                            ui.set_width(w);
                            if context_menu_item(ui, s.ctx_insert_door, w) {
                                insert_opening_at(editor, wall_id, wx, wy, OpeningType::Door);
                                close_menu = true;
                            }
                            if context_menu_item(ui, s.ctx_insert_window, w) {
                                insert_opening_at(editor, wall_id, wx, wy, OpeningType::Window);
                                close_menu = true;
                            }
                            ui.separator();
                            if context_menu_item(ui, s.ctx_insert_point, w) {
                                let sx = snap_grid(wx, editor.unit_system).clamp(0.0, editor.plan_width);
                                let sy = snap_grid(wy, editor.unit_system).clamp(0.0, editor.plan_height);
                                split_wall_at_point(editor, wall_id, sx, sy);
                                close_menu = true;
                            }
                            if context_menu_item(ui, s.ctx_move_building, w) {
                                start_building_drag(editor, wall_id, wx, wy, true);
                                close_menu = true;
                            }
                            if context_menu_item(ui, s.ctx_delete_wall, w) {
                                editor.execute_cmd(ProjectCommand::RemoveWall {
                                    wall_id: wall_id.clone(),
                                });
                                close_menu = true;
                            }
                        }
                        ContextMenuKind::Opening { ref opening_id } => {
                            let w = measure_menu_width(ctx, &[s.ctx_delete_opening]);
                            ui.set_width(w);
                            if context_menu_item(ui, s.ctx_delete_opening, w) {
                                editor.execute_cmd(ProjectCommand::RemoveOpening {
                                    opening_id: opening_id.clone(),
                                });
                                close_menu = true;
                            }
                        }
                    }
                });
        });

    // Close context menu if user clicks outside it
    if !close_menu
        && ctx.input(|i| i.pointer.primary_pressed())
        && !area_resp.response.rect.contains(
            ctx.input(|i| i.pointer.interact_pos()).unwrap_or_default(),
        )
    {
        close_menu = true;
    }

    if close_menu {
        editor.context_menu = None;
    }
}

fn delete_selected_point(editor: &mut EditorState) {
    let (Some(wall_id), Some(anchor_idx)) =
        (editor.selected_wall_id.clone(), editor.selected_anchor_index)
    else {
        return;
    };
    let Some(wall) = editor.project.walls.iter().find(|w| w.id == wall_id).cloned() else {
        return;
    };
    let Some(pt) = wall.anchors.get(anchor_idx).cloned() else {
        return;
    };

    // If exactly two 2-point walls meet at this corner, merge them into one wall A -> B.
    let touching: Vec<(String, usize)> = editor
        .project
        .walls
        .iter()
        .filter(|w| w.level_id == editor.active_level_id && w.anchors.len() == 2)
        .filter_map(|w| {
            w.anchors
                .iter()
                .position(|a| (a.pos_x - pt.pos_x).abs() < 1e-4 && (a.pos_y - pt.pos_y).abs() < 1e-4)
                .map(|idx| (w.id.clone(), idx))
        })
        .collect();

    if touching.len() == 2 {
        let (w1_id, w1_idx) = &touching[0];
        let (w2_id, w2_idx) = &touching[1];
        let w1 = editor.project.walls.iter().find(|w| w.id == *w1_id).unwrap().clone();
        let w2 = editor.project.walls.iter().find(|w| w.id == *w2_id).unwrap().clone();
        let other1 = w1.anchors[1 - *w1_idx].clone();
        let other2 = w2.anchors[1 - *w2_idx].clone();
        let merged_id = editor.alloc_id("wall");
        let merged = Wall {
            id: merged_id.clone(),
            name: w1.name,
            level_id: w1.level_id,
            is_closed_loop: false,
            thickness: w1.thickness,
            start_height: w1.start_height,
            end_height: w1.end_height,
            side_a_finish: w1.side_a_finish,
            side_b_finish: w1.side_b_finish,
            anchors: vec![other1, other2],
        };
        editor.execute_cmd(ProjectCommand::Batch(vec![
            ProjectCommand::RemoveWall {
                wall_id: w1_id.clone(),
            },
            ProjectCommand::RemoveWall {
                wall_id: w2_id.clone(),
            },
            ProjectCommand::AddWall(merged),
        ]));
        editor.selected_wall_id = Some(merged_id);
        editor.selected_anchor_index = None;
        editor.status = "Merged walls after deleting point.".into();
    } else if wall.anchors.len() <= 2 {
        editor.execute_cmd(ProjectCommand::RemoveWall { wall_id });
        editor.status = "Removed wall.".into();
    } else {
        editor.execute_cmd(ProjectCommand::RemoveWallAnchor {
            wall_id,
            anchor_index: anchor_idx,
        });
        editor.selected_anchor_index = None;
        editor.status = "Removed point.".into();
    }
}

fn draw_poly_handles_2d(
    painter: &egui::Painter,
    anchors: &[WallAnchorPoint],
    world_to_screen: &impl Fn(f64, f64) -> egui::Pos2,
) {
    for a in anchors {
        let ap = world_to_screen(a.pos_x, a.pos_y);
        if let (Some(ix), Some(iy)) = (a.handle_in_x, a.handle_in_y) {
            let hp = world_to_screen(ix, iy);
            painter.line_segment(
                [ap, hp],
                egui::Stroke::new(1.0, egui::Color32::from_rgb(220, 130, 230)),
            );
            painter.circle_filled(hp, 4.5, egui::Color32::from_rgb(220, 130, 230));
        }
        if let (Some(ox), Some(oy)) = (a.handle_out_x, a.handle_out_y) {
            let hp = world_to_screen(ox, oy);
            painter.line_segment(
                [ap, hp],
                egui::Stroke::new(1.0, egui::Color32::from_rgb(220, 130, 230)),
            );
            painter.circle_filled(hp, 4.5, egui::Color32::from_rgb(220, 130, 230));
        }
        painter.circle_filled(ap, 5.0, egui::Color32::from_rgb(100, 200, 255));
    }
}

fn hit_test_anchors(
    anchors: &[WallAnchorPoint],
    pos: egui::Pos2,
    world_to_screen: &impl Fn(f64, f64) -> egui::Pos2,
) -> Option<(usize, DragHandleKind)> {
    for (i, a) in anchors.iter().enumerate() {
        if let (Some(ix), Some(iy)) = (a.handle_in_x, a.handle_in_y) {
            if world_to_screen(ix, iy).distance(pos) <= 10.0 {
                return Some((i, DragHandleKind::HandleIn));
            }
        }
        if let (Some(ox), Some(oy)) = (a.handle_out_x, a.handle_out_y) {
            if world_to_screen(ox, oy).distance(pos) <= 10.0 {
                return Some((i, DragHandleKind::HandleOut));
            }
        }
        if world_to_screen(a.pos_x, a.pos_y).distance(pos) <= 10.0 {
            return Some((i, DragHandleKind::Anchor));
        }
    }
    None
}

fn hit_test_selected_poly_handle(
    editor: &EditorState,
    pos: egui::Pos2,
    world_to_screen: &impl Fn(f64, f64) -> egui::Pos2,
) -> Option<(PolyEditTarget, usize, DragHandleKind)> {
    if let Some(zid) = &editor.selected_floor_zone_id {
        if let Some(z) = editor.project.floor_zones.iter().find(|z| z.id == *zid) {
            if let Some((i, k)) = hit_test_anchors(&z.anchors, pos, world_to_screen) {
                return Some((PolyEditTarget::FloorZone(zid.clone()), i, k));
            }
        }
    }
    if let Some(aid) = &editor.selected_exterior_area_id {
        if let Some(a) = editor.project.exterior_areas.iter().find(|a| a.id == *aid) {
            if let Some((i, k)) = hit_test_anchors(&a.anchors, pos, world_to_screen) {
                return Some((PolyEditTarget::ExteriorArea(aid.clone()), i, k));
            }
        }
    }
    if let Some(pid) = &editor.selected_pathway_id {
        if let Some(p) = editor.project.pathways.iter().find(|p| p.id == *pid) {
            if let Some((i, k)) = hit_test_anchors(&p.anchors, pos, world_to_screen) {
                return Some((PolyEditTarget::Pathway(pid.clone()), i, k));
            }
        }
    }
    None
}

fn apply_poly_handle_drag(
    a: &mut WallAnchorPoint,
    kind: DragHandleKind,
    sx: f64,
    sy: f64,
    wx: f64,
    wy: f64,
) {
    match kind {
        DragHandleKind::Anchor => {
            let dx = sx - a.pos_x;
            let dy = sy - a.pos_y;
            a.pos_x = sx;
            a.pos_y = sy;
            if let (Some(ix), Some(iy)) = (a.handle_in_x, a.handle_in_y) {
                a.handle_in_x = Some(ix + dx);
                a.handle_in_y = Some(iy + dy);
            }
            if let (Some(ox), Some(oy)) = (a.handle_out_x, a.handle_out_y) {
                a.handle_out_x = Some(ox + dx);
                a.handle_out_y = Some(oy + dy);
            }
        }
        DragHandleKind::HandleIn => {
            a.handle_in_x = Some(wx);
            a.handle_in_y = Some(wy);
            if a.point_type == PointType::Smooth {
                a.handle_out_x = Some(2.0 * a.pos_x - wx);
                a.handle_out_y = Some(2.0 * a.pos_y - wy);
            }
        }
        DragHandleKind::HandleOut => {
            a.handle_out_x = Some(wx);
            a.handle_out_y = Some(wy);
            if a.point_type == PointType::Smooth {
                a.handle_in_x = Some(2.0 * a.pos_x - wx);
                a.handle_in_y = Some(2.0 * a.pos_y - wy);
            }
        }
    }
}

fn finish_exterior_area(editor: &mut EditorState) {
    let pts = std::mem::take(&mut editor.exterior_draw_points);
    if pts.len() < 3 {
        return;
    }
    let id = editor.alloc_id("extarea");
    let num = editor.project.exterior_areas.len() + 1;
    let anchors: Vec<WallAnchorPoint> = pts
        .into_iter()
        .map(|(x, y)| {
            let aid = editor.alloc_id("exa");
            corner(&aid, x, y)
        })
        .collect();
    let area = ExteriorArea {
        id: id.clone(),
        name: format!("Area {num}"),
        anchors,
        material: ExteriorMaterial::PavingStones,
        color: [175, 170, 162],
        elevation_offset_m: 0.04,
    };
    editor.execute_cmd(ProjectCommand::AddExteriorArea(area));
    editor.selected_exterior_area_id = Some(id);
}

fn finish_pathway(editor: &mut EditorState) {
    let pts = std::mem::take(&mut editor.exterior_draw_points);
    if pts.len() < 2 {
        return;
    }
    let id = editor.alloc_id("path");
    let num = editor.project.pathways.len() + 1;
    let anchors: Vec<WallAnchorPoint> = pts
        .into_iter()
        .map(|(x, y)| {
            let aid = editor.alloc_id("pa");
            corner(&aid, x, y)
        })
        .collect();
    let path = Pathway {
        id: id.clone(),
        name: format!("Path {num}"),
        anchors,
        width: 1.4,
        material: ExteriorMaterial::Gravel,
        color: [160, 156, 148],
    };
    editor.execute_cmd(ProjectCommand::AddPathway(path));
    editor.selected_pathway_id = Some(id);
}

fn finish_floor_zone_polygon(editor: &mut EditorState) {
    let pts = std::mem::take(&mut editor.floor_zone_points);
    if pts.len() < 3 {
        return;
    }
    let id = editor.alloc_id("fzone");
    let num = editor.project.floor_zones.len() + 1;
    let anchors: Vec<WallAnchorPoint> = pts
        .into_iter()
        .map(|(x, y)| {
            let aid = editor.alloc_id("fza");
            corner(&aid, x, y)
        })
        .collect();
    let zone = FloorZone {
        id: id.clone(),
        name: format!("Zone {num}"),
        level_id: editor.active_level_id.clone(),
        anchors,
        texture: SurfaceTexture::Tile,
        color: [215, 212, 205],
    };
    editor.execute_cmd(ProjectCommand::AddFloorZone(zone));
    editor.selected_floor_zone_id = Some(id);
}

fn snap_furniture_to_wall(
    wx: f64,
    wy: f64,
    item_depth: f64,
    editor: &EditorState,
) -> (f64, f64, f64, Option<String>) {
    let mut best: Option<(f64, f64, f64, String, f64)> = None;
    for wall in &editor.project.walls {
        if wall.level_id != editor.active_level_id {
            continue;
        }
        let line = tessellate_wall_centerline(wall, 0.02);
        let t = project_point_onto_polyline_t(&line, wx, wy);
        if let Some((pt, dir)) = sample_polyline_at_t(&line, t) {
            let nx = -dir.y;
            let ny = dir.x;
            let dx = wx - pt.x;
            let dy = wy - pt.y;
            let signed_dist = dx * nx + dy * ny;
            let target_dist = wall.thickness * 0.5 + item_depth * 0.5 + 0.01;
            let err = (signed_dist.abs() - target_dist).abs();
            if err <= 0.40 && best.as_ref().is_none_or(|(_, _, _, _, be)| err < *be) {
                let sign = if signed_dist >= 0.0 { 1.0 } else { -1.0 };
                let sx = (pt.x + nx * sign * target_dist).clamp(0.0, editor.plan_width);
                let sy = (pt.y + ny * sign * target_dist).clamp(0.0, editor.plan_height);
                // Align front of furniture away from wall normal
                let rot_y = -(sign * ny).atan2(sign * nx) + std::f64::consts::FRAC_PI_2;
                best = Some((sx, sy, rot_y, wall.id.clone(), err));
            }
        }
    }
    if let Some((sx, sy, rot_y, wid, _)) = best {
        (sx, sy, rot_y, Some(wid))
    } else {
        (
            snap_grid(wx, editor.unit_system).clamp(0.0, editor.plan_width),
            snap_grid(wy, editor.unit_system).clamp(0.0, editor.plan_height),
            0.0,
            None,
        )
    }
}

fn find_furniture_at_world(wx: f64, wy: f64, editor: &EditorState) -> Option<String> {
    for item in editor.project.furniture.iter().rev() {
        if item.level_id != editor.active_level_id {
            continue;
        }
        let (bw, bd) = editor
            .catalog
            .iter()
            .find(|c| c.id == item.catalog_item_id)
            .map(|c| (c.default_width, c.default_depth))
            .unwrap_or((1.0, 0.6));
        let hw = bw * item.transform.scale_x * 0.5;
        let hd = bd * item.transform.scale_z * 0.5;
        let dx = wx - item.transform.pos_x;
        let dz = wy - item.transform.pos_z;
        let cos_r = item.transform.rot_y.cos();
        let sin_r = item.transform.rot_y.sin();
        let lx = dx * cos_r - dz * sin_r;
        let lz = dx * sin_r + dz * cos_r;
        if lx.abs() <= hw && lz.abs() <= hd {
            return Some(item.id.clone());
        }
    }
    None
}

fn find_anchor_at_pos(
    editor: &EditorState,
    pos: egui::Pos2,
    world_to_screen: &impl Fn(f64, f64) -> egui::Pos2,
) -> Option<(String, usize, WallAnchorPoint)> {
    let hit_radius = 11.0_f32;
    for wall in &editor.project.walls {
        if wall.level_id != editor.active_level_id {
            continue;
        }
        for (idx, a) in wall.anchors.iter().enumerate() {
            if world_to_screen(a.pos_x, a.pos_y).distance(pos) <= hit_radius {
                return Some((wall.id.clone(), idx, a.clone()));
            }
        }
    }
    None
}

fn collect_linked_anchors(
    editor: &EditorState,
    exclude_wall: &str,
    exclude_idx: usize,
    px: f64,
    py: f64,
) -> Vec<(String, usize, WallAnchorPoint)> {
    let mut linked = Vec::new();
    for wall in &editor.project.walls {
        if wall.level_id != editor.active_level_id {
            continue;
        }
        for (oi, oa) in wall.anchors.iter().enumerate() {
            if wall.id == exclude_wall && oi == exclude_idx {
                continue;
            }
            if (oa.pos_x - px).abs() < 1e-4 && (oa.pos_y - py).abs() < 1e-4 {
                linked.push((wall.id.clone(), oi, oa.clone()));
            }
        }
    }
    linked
}

fn insert_opening_at(
    editor: &mut EditorState,
    wall_id: &str,
    wx: f64,
    wy: f64,
    kind: OpeningType,
) {
    let Some(wall) = editor.project.walls.iter().find(|w| w.id == wall_id).cloned() else {
        return;
    };
    let line = tessellate_wall_centerline(&wall, 0.02);
    let t = project_point_onto_polyline_t(&line, wx, wy);
    let (width, height, elevation) = match kind {
        OpeningType::Door => (0.90, 2.10, 0.0),
        OpeningType::Window => (1.20, 1.30, 0.90),
        OpeningType::Cutout => (1.00, 2.00, 0.0),
    };
    let op_id = editor.alloc_id("op");
    let default_name = match kind {
        OpeningType::Door => format!("Door {}", op_id),
        OpeningType::Window => format!("Window {}", op_id),
        OpeningType::Cutout => op_id.clone(),
    };
    let opening = Opening {
        id: op_id.clone(),
        name: default_name,
        wall_id: wall_id.to_string(),
        opening_type: kind,
        catalog_item_id: None,
        asset_id: None,
        segment_index: 0,
        segment_t: t,
        elevation,
        width,
        height,
        depth: wall.thickness,
        swing_flip_side: false,
        swing_flip_hinge: false,
        ha_entity_id: None,
    };
    editor.execute_cmd(ProjectCommand::AddOpening(opening));
    editor.selected_opening_id = Some(op_id);
    editor.status = format!("Added {:?} on {wall_id}.", kind);
}

fn insert_catalog_opening_at(
    editor: &mut EditorState,
    wall_id: &str,
    wx: f64,
    wy: f64,
    item: &CatalogItem,
) {
    let Some(wall) = editor.project.walls.iter().find(|w| w.id == wall_id).cloned() else {
        return;
    };
    let line = tessellate_wall_centerline(&wall, 0.02);
    let t = project_point_onto_polyline_t(&line, wx, wy);
    let opening_type = match item.category {
        CatalogCategory::Door => OpeningType::Door,
        CatalogCategory::Window => OpeningType::Window,
        CatalogCategory::Furniture => OpeningType::Cutout,
    };
    let op_id = editor.alloc_id("op");
    let item_name = match editor.lang {
        Lang::De => item.name_de.clone(),
        Lang::En => item.name_en.clone(),
    };
    let opening = Opening {
        id: op_id.clone(),
        name: item_name.clone(),
        wall_id: wall_id.to_string(),
        opening_type,
        catalog_item_id: Some(item.id.clone()),
        asset_id: item.asset_id.clone(),
        segment_index: 0,
        segment_t: t,
        elevation: item.default_elevation,
        width: item.default_width,
        height: item.default_height,
        depth: wall.thickness,
        swing_flip_side: false,
        swing_flip_hinge: false,
        ha_entity_id: None,
    };
    editor.execute_cmd(ProjectCommand::AddOpening(opening));
    editor.selected_opening_id = Some(op_id);
    editor.selected_wall_id = None;
    editor.selected_room_sig = None;
    editor.status = format!("Placed '{item_name}' on {wall_id}.");
}

fn find_opening_at_world(wx: f64, wy: f64, editor: &EditorState) -> Option<String> {
    for op in &editor.project.openings {
        let Some(wall) = editor.project.walls.iter().find(|w| w.id == op.wall_id) else {
            continue;
        };
        if wall.level_id != editor.active_level_id {
            continue;
        }
        let line = tessellate_wall_centerline(wall, 0.02);
        let Some((mid, dir)) = sample_polyline_at_t(&line, op.segment_t) else {
            continue;
        };
        let d_mid = ((wx - mid.x).powi(2) + (wy - mid.y).powi(2)).sqrt();
        if d_mid <= (op.width * 0.5).max(0.45) {
            return Some(op.id.clone());
        }
        // Also check along the door leaf so clicking an open door blade selects it
        if op.opening_type == OpeningType::Door {
            let perp = homely_core::geometry::Vec2::new(-dir.y, dir.x);
            let side = if op.swing_flip_side { -1.0 } else { 1.0 };
            let sign_h = if op.swing_flip_hinge { 1.0 } else { -1.0 };
            let hx = mid.x + dir.x * (op.width * 0.5 * sign_h);
            let hy = mid.y + dir.y * (op.width * 0.5 * sign_h);
            let tx = hx + perp.x * side * op.width;
            let ty = hy + perp.y * side * op.width;
            if point_to_segment_dist(wx, wy, hx, hy, tx, ty) <= 0.30 {
                return Some(op.id.clone());
            }
        }
    }
    None
}

fn find_wall_at_world(wx: f64, wy: f64, editor: &EditorState) -> Option<(String, f64)> {
    let mut best: Option<(String, f64)> = None;
    for wall in &editor.project.walls {
        if wall.level_id != editor.active_level_id {
            continue;
        }
        let line = tessellate_wall_centerline(wall, 0.02);
        let threshold = (wall.thickness * 0.5).max(0.30);
        for win in line.windows(2) {
            let d = point_to_segment_dist(wx, wy, win[0].x, win[0].y, win[1].x, win[1].y);
            if d <= threshold && best.as_ref().is_none_or(|(_, bd)| d < *bd) {
                best = Some((wall.id.clone(), d));
            }
        }
    }
    best
}

#[allow(clippy::too_many_arguments)]
fn draw_rulers_and_cursor_coords(
    ui: &egui::Ui,
    full_rect: egui::Rect,
    canvas_rect: egui::Rect,
    origin: egui::Pos2,
    zoom: f32,
    min_gx: i32,
    max_gx: i32,
    min_gy: i32,
    max_gy: i32,
    plan_width: f64,
    plan_height: f64,
    unit_system: UnitSystem,
    pointer_pos: Option<egui::Pos2>,
    screen_to_world: &impl Fn(egui::Pos2) -> (f64, f64),
) {
    let ruler_bg = egui::Color32::from_rgb(35, 39, 46);
    let ruler_border = egui::Color32::from_rgb(65, 72, 84);
    let text_color = egui::Color32::from_rgb(185, 192, 204);
    let font = egui::FontId::monospace(10.5);

    let major_step_m = match unit_system {
        UnitSystem::Metric => 1.0_f64,
        UnitSystem::Imperial => METERS_PER_FOOT,
    };
    let unit_corner = match unit_system {
        UnitSystem::Metric => "m",
        UnitSystem::Imperial => "ft",
    };

    let top_ruler = egui::Rect::from_min_max(
        egui::pos2(canvas_rect.left(), full_rect.top()),
        egui::pos2(canvas_rect.right(), canvas_rect.top()),
    );
    let left_ruler = egui::Rect::from_min_max(
        egui::pos2(full_rect.left(), canvas_rect.top()),
        egui::pos2(canvas_rect.left(), canvas_rect.bottom()),
    );
    let corner_box = egui::Rect::from_min_max(full_rect.min, canvas_rect.min);

    let p = ui.painter_at(full_rect);
    p.rect_filled(top_ruler, 0.0, ruler_bg);
    p.rect_filled(left_ruler, 0.0, ruler_bg);
    p.rect_filled(corner_box, 0.0, ruler_bg);
    p.text(
        corner_box.center(),
        egui::Align2::CENTER_CENTER,
        unit_corner,
        font.clone(),
        text_color,
    );

    let step = if zoom * (major_step_m as f32) < 22.0 { 2 } else { 1 };
    for gx in min_gx..=max_gx {
        if gx % step != 0 {
            continue;
        }
        let x = origin.x + ((gx as f64 * major_step_m) as f32) * zoom;
        if x < top_ruler.left() || x > top_ruler.right() {
            continue;
        }
        p.line_segment(
            [egui::pos2(x, top_ruler.bottom() - 6.0), egui::pos2(x, top_ruler.bottom())],
            egui::Stroke::new(1.0, ruler_border),
        );
        p.text(
            egui::pos2(x + 2.0, top_ruler.top() + 2.0),
            egui::Align2::LEFT_TOP,
            format!("{gx}"),
            font.clone(),
            text_color,
        );
    }

    for gy in min_gy..=max_gy {
        if gy % step != 0 {
            continue;
        }
        let y = origin.y + ((gy as f64 * major_step_m) as f32) * zoom;
        if y < left_ruler.top() || y > left_ruler.bottom() {
            continue;
        }
        p.line_segment(
            [egui::pos2(left_ruler.right() - 6.0, y), egui::pos2(left_ruler.right(), y)],
            egui::Stroke::new(1.0, ruler_border),
        );
        p.text(
            egui::pos2(left_ruler.left() + 3.0, y + 1.0),
            egui::Align2::LEFT_TOP,
            format!("{gy}"),
            font.clone(),
            text_color,
        );
    }

    p.line_segment(
        [canvas_rect.left_top(), egui::pos2(canvas_rect.right(), canvas_rect.top())],
        egui::Stroke::new(1.0, ruler_border),
    );
    p.line_segment(
        [canvas_rect.left_top(), egui::pos2(canvas_rect.left(), canvas_rect.bottom())],
        egui::Stroke::new(1.0, ruler_border),
    );

    if let Some(pos) = pointer_pos {
        let marker = egui::Color32::from_rgb(100, 195, 255);
        p.line_segment(
            [egui::pos2(pos.x, top_ruler.top()), egui::pos2(pos.x, top_ruler.bottom())],
            egui::Stroke::new(1.5, marker),
        );
        p.line_segment(
            [egui::pos2(left_ruler.left(), pos.y), egui::pos2(left_ruler.right(), pos.y)],
            egui::Stroke::new(1.5, marker),
        );

        let (wx, wy) = screen_to_world(pos);
        let cx = wx.clamp(0.0, plan_width);
        let cy = wy.clamp(0.0, plan_height);
        let sx = snap_grid(cx, unit_system);
        let sy = snap_grid(cy, unit_system);
        let disp_x = unit_system.meters_to_display_len(cx);
        let disp_y = unit_system.meters_to_display_len(cy);
        let disp_sx = unit_system.meters_to_display_len(sx);
        let disp_sy = unit_system.meters_to_display_len(sy);
        let u = unit_system.len_suffix();
        let snap_label = match unit_system {
            UnitSystem::Metric => "Snap 10cm",
            UnitSystem::Imperial => "Snap 3in",
        };
        let label = format!("X: {disp_x:.2}{u}   Y: {disp_y:.2}{u}   ({snap_label}: {disp_sx:.2}, {disp_sy:.2})");
        let badge_pos = egui::pos2(canvas_rect.left() + 8.0, canvas_rect.bottom() - 8.0);
        let galley = p.layout_no_wrap(label, font, egui::Color32::WHITE);
        let badge_rect = egui::Rect::from_min_size(
            egui::pos2(badge_pos.x - 4.0, badge_pos.y - galley.size().y - 6.0),
            galley.size() + egui::vec2(10.0, 6.0),
        );
        p.rect_filled(
            badge_rect,
            4.0,
            egui::Color32::from_rgba_unmultiplied(18, 20, 24, 210),
        );
        p.galley(badge_rect.min + egui::vec2(5.0, 3.0), galley, egui::Color32::WHITE);
    }
}

#[derive(Clone, Copy)]
enum ToolIcon {
    SelectArrow,
    DrawPen,
    MarqueeRect,
    FloorRect,
    ExtArea,
    PathRoad,
    Stairs,
    ShapeCube,
    Trash,
    Cross,
}

fn tool_button(
    ui: &mut egui::Ui,
    icon: ToolIcon,
    label: &str,
    active: bool,
    enabled: bool,
) -> egui::Response {
    let desired_size = egui::vec2(154.0, 30.0);
    let sense = if enabled {
        egui::Sense::click()
    } else {
        egui::Sense::hover()
    };
    let (rect, response) = ui.allocate_exact_size(desired_size, sense);

    if ui.is_rect_visible(rect) {
        let hovered = enabled && response.hovered();
        let fill = if !enabled {
            egui::Color32::from_rgb(32, 35, 40)
        } else if active {
            egui::Color32::from_rgb(42, 108, 185)
        } else if hovered {
            egui::Color32::from_rgb(56, 62, 72)
        } else {
            egui::Color32::from_rgb(40, 44, 52)
        };
        let stroke = if active {
            egui::Stroke::new(1.5, egui::Color32::from_rgb(110, 185, 255))
        } else if hovered {
            egui::Stroke::new(1.0, egui::Color32::from_rgb(100, 110, 128))
        } else {
            egui::Stroke::new(1.0, egui::Color32::from_rgb(60, 66, 76))
        };
        let fg = if enabled {
            egui::Color32::from_gray(240)
        } else {
            egui::Color32::from_gray(115)
        };

        let p = ui.painter();
        p.rect(rect, 6.0, fill, stroke, egui::StrokeKind::Inside);

        let icon_rect = egui::Rect::from_min_size(
            egui::pos2(rect.left() + 8.0, rect.center().y - 8.0),
            egui::vec2(16.0, 16.0),
        );
        draw_vector_icon(p, icon_rect, icon, fg);

        p.text(
            egui::pos2(icon_rect.right() + 8.0, rect.center().y),
            egui::Align2::LEFT_CENTER,
            label,
            egui::FontId::proportional(12.5),
            fg,
        );
    }

    response
}

fn draw_vector_icon(p: &egui::Painter, r: egui::Rect, icon: ToolIcon, color: egui::Color32) {
    let s = egui::Stroke::new(1.7, color);
    let pt = |nx: f32, ny: f32| egui::pos2(r.left() + r.width() * nx, r.top() + r.height() * ny);

    match icon {
        ToolIcon::SelectArrow => {
            let pts = vec![
                pt(0.25, 0.15),
                pt(0.25, 0.82),
                pt(0.44, 0.65),
                pt(0.58, 0.88),
                pt(0.68, 0.82),
                pt(0.54, 0.60),
                pt(0.78, 0.58),
            ];
            p.add(egui::Shape::closed_line(pts, s));
        }
        ToolIcon::DrawPen => {
            p.line_segment([pt(0.22, 0.78), pt(0.76, 0.24)], s);
            p.circle_filled(pt(0.20, 0.80), 2.3, color);
            p.circle_filled(pt(0.78, 0.22), 2.3, color);
        }
        ToolIcon::MarqueeRect => {
            p.rect_stroke(
                egui::Rect::from_min_max(pt(0.18, 0.22), pt(0.82, 0.78)),
                1.0,
                s,
                egui::StrokeKind::Inside,
            );
            p.circle_filled(pt(0.18, 0.22), 2.0, color);
            p.circle_filled(pt(0.82, 0.78), 2.0, color);
        }
        ToolIcon::FloorRect => {
            let r_box = egui::Rect::from_min_max(pt(0.18, 0.22), pt(0.82, 0.78));
            p.rect_filled(r_box, 1.0, color.linear_multiply(0.3));
            p.rect_stroke(r_box, 1.0, s, egui::StrokeKind::Inside);
            p.line_segment([pt(0.50, 0.22), pt(0.50, 0.78)], egui::Stroke::new(1.0, color));
            p.line_segment([pt(0.18, 0.50), pt(0.82, 0.50)], egui::Stroke::new(1.0, color));
        }
        ToolIcon::ExtArea => {
            let pts = vec![pt(0.20, 0.28), pt(0.75, 0.20), pt(0.85, 0.75), pt(0.25, 0.80)];
            p.add(egui::Shape::convex_polygon(pts.clone(), color.linear_multiply(0.28), s));
        }
        ToolIcon::PathRoad => {
            p.line_segment([pt(0.18, 0.78), pt(0.50, 0.45)], s);
            p.line_segment([pt(0.50, 0.45), pt(0.82, 0.25)], s);
            p.line_segment([pt(0.28, 0.85), pt(0.58, 0.55)], egui::Stroke::new(1.0, color));
            p.line_segment([pt(0.58, 0.55), pt(0.88, 0.35)], egui::Stroke::new(1.0, color));
        }
        ToolIcon::Stairs => {
            let pts = vec![
                pt(0.15, 0.82),
                pt(0.35, 0.82),
                pt(0.35, 0.62),
                pt(0.55, 0.62),
                pt(0.55, 0.42),
                pt(0.75, 0.42),
                pt(0.75, 0.22),
                pt(0.88, 0.22),
            ];
            p.add(egui::Shape::line(pts, s));
        }
        ToolIcon::ShapeCube => {
            p.rect_stroke(
                egui::Rect::from_min_max(pt(0.22, 0.30), pt(0.68, 0.78)),
                1.0,
                s,
                egui::StrokeKind::Inside,
            );
            p.line_segment([pt(0.22, 0.30), pt(0.40, 0.16)], s);
            p.line_segment([pt(0.68, 0.30), pt(0.84, 0.16)], s);
            p.line_segment([pt(0.68, 0.78), pt(0.84, 0.62)], s);
            p.line_segment([pt(0.40, 0.16), pt(0.84, 0.16)], s);
            p.line_segment([pt(0.84, 0.16), pt(0.84, 0.62)], s);
        }
        ToolIcon::Trash => {
            p.line_segment([pt(0.2, 0.28), pt(0.8, 0.28)], s);
            p.line_segment([pt(0.38, 0.15), pt(0.62, 0.15)], s);
            p.rect_stroke(
                egui::Rect::from_min_max(pt(0.28, 0.28), pt(0.72, 0.88)),
                1.0,
                s,
                egui::StrokeKind::Inside,
            );
            p.line_segment([pt(0.43, 0.42), pt(0.43, 0.76)], egui::Stroke::new(1.2, color));
            p.line_segment([pt(0.57, 0.42), pt(0.57, 0.76)], egui::Stroke::new(1.2, color));
        }
        ToolIcon::Cross => {
            p.line_segment([pt(0.22, 0.22), pt(0.78, 0.78)], s);
            p.line_segment([pt(0.78, 0.22), pt(0.22, 0.78)], s);
        }
    }
}

fn draw_catalog_icon(p: &egui::Painter, r: egui::Rect, item: &CatalogItem) {
    let pt = |nx: f32, ny: f32| egui::pos2(r.left() + r.width() * nx, r.top() + r.height() * ny);
    match item.category {
        CatalogCategory::Door => {
            let s = egui::Stroke::new(1.5, theme::ACCENT_AMBER);
            p.line_segment([pt(0.15, 0.82), pt(0.15, 0.20)], s);
            p.line_segment([pt(0.15, 0.20), pt(0.75, 0.40)], s);
            p.line_segment([pt(0.15, 0.82), pt(0.85, 0.82)], egui::Stroke::new(1.0, theme::TEXT_MUTED));
            if item.id.contains("double") {
                p.line_segment([pt(0.85, 0.82), pt(0.85, 0.28)], s);
            }
        }
        CatalogCategory::Window => {
            let s = egui::Stroke::new(1.5, theme::ACCENT_BLUE);
            p.rect_stroke(
                egui::Rect::from_min_max(pt(0.12, 0.20), pt(0.88, 0.80)),
                1.5,
                s,
                egui::StrokeKind::Inside,
            );
            p.line_segment([pt(0.50, 0.20), pt(0.50, 0.80)], egui::Stroke::new(1.1, theme::ACCENT_BLUE));
            p.line_segment([pt(0.12, 0.50), pt(0.88, 0.50)], egui::Stroke::new(1.1, theme::ACCENT_BLUE));
        }
        CatalogCategory::Furniture => {
            let s = egui::Stroke::new(1.5, egui::Color32::from_rgb(160, 220, 150));
            p.rect_stroke(
                egui::Rect::from_min_max(pt(0.18, 0.25), pt(0.82, 0.78)),
                2.0,
                s,
                egui::StrokeKind::Inside,
            );
        }
    }
}

fn save_project_to(editor: &mut EditorState, path: &str) {
    match save_sh3x(&editor.project, Path::new(path)) {
        Ok(()) => editor.status = format!("Saved {path}"),
        Err(e) => editor.status = format!("Save error: {e}"),
    }
}

fn load_project_from(editor: &mut EditorState, path: &str) {
    match load_sh3x(Path::new(path)) {
        Ok(loaded) => {
            editor.project = loaded;
            editor.history = Default::default();
            editor.selected_wall_id = None;
            editor.selected_anchor_index = None;
            editor.active_draw_from = None;
            editor.dirty_3d = true;
            editor.status = format!("Loaded {path}");
        }
        Err(e) => editor.status = format!("Load error: {e}"),
    }
}

/// Draws the 3D Preview Controls as a right sidebar and bottom-right navigation widget inside the 3D Viewer window.
pub fn draw_preview_3d_overlay(
    ctx: &egui::Context,
    editor: &mut EditorState,
    viewer: &mut homely_viewer3d::Viewer3dState,
) {
    let s = tr(editor.lang);

    let toggle_photo = ctx.input(|i| {
        i.key_pressed(egui::Key::H)
            || (editor.photo_mode_3d && i.key_pressed(egui::Key::Escape))
    });
    if toggle_photo {
        editor.photo_mode_3d = !editor.photo_mode_3d;
    }

    if editor.photo_mode_3d {
        egui::Area::new(egui::Id::new("viewer3d_photo_exit"))
            .anchor(egui::Align2::RIGHT_BOTTOM, egui::vec2(-12.0, -12.0))
            .show(ctx, |ui| {
                egui::Frame::new()
                    .fill(egui::Color32::from_rgba_unmultiplied(18, 20, 25, 165))
                    .corner_radius(6.0)
                    .inner_margin(egui::Margin::symmetric(8, 4))
                    .show(ui, |ui| {
                        if ui.button(format!("📷 {}", s.p3d_exit_photo)).clicked() {
                            editor.photo_mode_3d = false;
                        }
                    });
            });
        return;
    }

    let mut root_ui = egui::Ui::new(
        ctx.clone(),
        "viewer3d_root".into(),
        egui::UiBuilder::new()
            .layer_id(egui::LayerId::background())
            .max_rect(ctx.viewport_rect()),
    );

    let sidebar_resp = egui::Panel::right("viewer3d_sidebar")
        .resizable(true)
        .default_size(265.0)
        .min_size(220.0)
        .max_size(360.0)
        .frame(
            egui::Frame::NONE
                .fill(theme::BG_PANEL)
                .stroke(egui::Stroke::new(1.0, theme::BORDER_SUBTLE))
                .inner_margin(egui::Margin::same(10)),
        )
        .show(&mut root_ui, |ui| {
            ui.horizontal(|ui| {
                ui.heading(s.tab_preview_3d);
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    if ui.button(format!("📷 {}", s.p3d_photo_mode)).clicked() {
                        editor.photo_mode_3d = true;
                    }
                });
            });
            ui.separator();

            egui::ScrollArea::vertical().show(ui, |ui| {
                ui.label(egui::RichText::new(s.p3d_camera).strong());
                ui.horizontal_wrapped(|ui| {
                    if ui.button(s.p3d_cam_iso).clicked() {
                        editor.camera_preset_3d = Some(homely_viewer3d::CameraPreset::Iso);
                    }
                    if ui.button(s.p3d_cam_top).clicked() {
                        editor.camera_preset_3d = Some(homely_viewer3d::CameraPreset::TopDown);
                    }
                    if ui.button(s.p3d_cam_front).clicked() {
                        editor.camera_preset_3d = Some(homely_viewer3d::CameraPreset::Front);
                    }
                    if ui.button(s.p3d_cam_side).clicked() {
                        editor.camera_preset_3d = Some(homely_viewer3d::CameraPreset::Side);
                    }
                });
                if ui.button(s.menu_reset_3d).clicked() {
                    editor.reset_3d_camera = true;
                }

                ui.separator();
                ui.label(egui::RichText::new(s.p3d_sky).strong());
                let sky_label = |p: homely_viewer3d::SkyPreset| -> &'static str {
                    match p {
                        homely_viewer3d::SkyPreset::ClearDay => s.sky_clear,
                        homely_viewer3d::SkyPreset::GoldenHour => s.sky_golden,
                        homely_viewer3d::SkyPreset::Overcast => s.sky_overcast,
                        homely_viewer3d::SkyPreset::Night => s.sky_night,
                    }
                };
                let mut env_changed = false;
                egui::ComboBox::from_id_salt("p3d_sky_preset")
                    .selected_text(sky_label(editor.sky_preset))
                    .show_ui(ui, |ui| {
                        for preset in [
                            homely_viewer3d::SkyPreset::ClearDay,
                            homely_viewer3d::SkyPreset::GoldenHour,
                            homely_viewer3d::SkyPreset::Overcast,
                            homely_viewer3d::SkyPreset::Night,
                        ] {
                            if ui
                                .selectable_value(&mut editor.sky_preset, preset, sky_label(preset))
                                .changed()
                            {
                                if preset == homely_viewer3d::SkyPreset::GoldenHour {
                                    editor.sun_elevation_deg = 12.0;
                                } else if preset == homely_viewer3d::SkyPreset::ClearDay
                                    && editor.sun_elevation_deg < 20.0
                                {
                                    editor.sun_elevation_deg = 50.0;
                                }
                                env_changed = true;
                            }
                        }
                    });

                ui.separator();
                ui.label(egui::RichText::new(s.p3d_sun).strong());
                env_changed |= ui
                    .add(
                        egui::Slider::new(&mut editor.sun_azimuth_deg, 0.0..=360.0)
                            .suffix("°")
                            .text(s.p3d_azimuth),
                    )
                    .changed();
                env_changed |= ui
                    .add(
                        egui::Slider::new(&mut editor.sun_elevation_deg, 2.0..=88.0)
                            .suffix("°")
                            .text(s.p3d_elevation),
                    )
                    .changed();
                env_changed |= ui
                    .add(
                        egui::Slider::new(&mut editor.sun_intensity, 1_000.0..=40_000.0)
                            .suffix(" lx")
                            .text(s.p3d_intensity),
                    )
                    .changed();
                env_changed |= ui.checkbox(&mut editor.sun_shadows, s.p3d_shadows).changed();
                if ui.button(s.p3d_reset_lighting).clicked() {
                    editor.sky_preset = homely_viewer3d::SkyPreset::ClearDay;
                    editor.sun_azimuth_deg = 45.0;
                    editor.sun_elevation_deg = 50.0;
                    editor.sun_intensity = 16_000.0;
                    editor.sun_shadows = true;
                    env_changed = true;
                }

                if env_changed {
                    editor.env_dirty_3d = true;
                }

                ui.separator();
                ui.label(egui::RichText::new(s.ter_title).strong());
                let mut ter_changed = false;
                ter_changed |= ui
                    .checkbox(&mut editor.project.terrain.enabled, s.ter_enabled)
                    .changed();

                let ter_tex_label = |t: TerrainTexture| -> &'static str {
                    match t {
                        TerrainTexture::Grass => s.ter_grass,
                        TerrainTexture::Meadow => s.ter_meadow,
                        TerrainTexture::SoilEarth => s.ter_soil,
                        TerrainTexture::Sand => s.ter_sand,
                        TerrainTexture::Gravel => s.ter_gravel,
                        TerrainTexture::StoneRock => s.ter_stone,
                    }
                };
                ui.horizontal(|ui| {
                    ui.label(format!("{}:", s.ter_texture));
                    egui::ComboBox::from_id_salt("p3d_ter_tex")
                        .selected_text(ter_tex_label(editor.project.terrain.texture))
                        .show_ui(ui, |ui| {
                            for tex in [
                                TerrainTexture::Grass,
                                TerrainTexture::Meadow,
                                TerrainTexture::SoilEarth,
                                TerrainTexture::Sand,
                                TerrainTexture::Gravel,
                                TerrainTexture::StoneRock,
                            ] {
                                ter_changed |= ui
                                    .selectable_value(
                                        &mut editor.project.terrain.texture,
                                        tex,
                                        ter_tex_label(tex),
                                    )
                                    .changed();
                            }
                        });
                });
                ui.horizontal(|ui| {
                    ui.label(format!("{}:", s.fin_color_1));
                    ter_changed |= ui
                        .color_edit_button_srgb(&mut editor.project.terrain.tint_color)
                        .changed();
                });

                if editor.project.terrain.enabled {
                    ter_changed |= ui
                        .add(
                            egui::Slider::new(&mut editor.project.terrain.amplitude_m, 0.0..=2.5)
                                .suffix(" m")
                                .text(s.ter_amplitude),
                        )
                        .changed();
                    ter_changed |= ui
                        .add(
                            egui::Slider::new(&mut editor.project.terrain.frequency, 0.05..=0.40)
                                .text(s.ter_frequency),
                        )
                        .changed();
                    ui.horizontal(|ui| {
                        ui.label(format!("{}:", s.ter_seed));
                        ter_changed |= ui
                            .add(egui::DragValue::new(&mut editor.project.terrain.seed))
                            .changed();
                        if ui.button("🎲").clicked() {
                            editor.project.terrain.seed =
                                editor.project.terrain.seed.wrapping_add(17);
                            ter_changed = true;
                        }
                    });
                }

                ter_changed |= ui
                    .checkbox(&mut editor.project.terrain.auto_foundation, s.ter_foundation)
                    .changed();
                if editor.project.terrain.auto_foundation {
                    ter_changed |= ui
                        .add(
                            egui::Slider::new(
                                &mut editor.project.terrain.foundation_depth_m,
                                0.2..=2.0,
                            )
                            .suffix(" m")
                            .text(s.ter_found_depth),
                        )
                        .changed();
                }
                if ter_changed {
                    editor.dirty_3d = true;
                }

                ui.separator();
                ui.label(egui::RichText::new(s.roof_title).strong());
                let mut roof_changed = false;
                let roof_label = |r: RoofStyle| -> &'static str {
                    match r {
                        RoofStyle::None => s.roof_none,
                        RoofStyle::Gable => s.roof_gable,
                        RoofStyle::Hip => s.roof_hip,
                        RoofStyle::Shed => s.roof_shed,
                        RoofStyle::Mansard => s.roof_mansard,
                        RoofStyle::FlatParapet => s.roof_flat,
                    }
                };
                ui.horizontal(|ui| {
                    ui.label(format!("{}:", s.roof_style));
                    egui::ComboBox::from_id_salt("p3d_roof_style")
                        .selected_text(roof_label(editor.project.roof.style))
                        .show_ui(ui, |ui| {
                            for st in [
                                RoofStyle::None,
                                RoofStyle::Gable,
                                RoofStyle::Hip,
                                RoofStyle::Shed,
                                RoofStyle::Mansard,
                                RoofStyle::FlatParapet,
                            ] {
                                roof_changed |= ui
                                    .selectable_value(
                                        &mut editor.project.roof.style,
                                        st,
                                        roof_label(st),
                                    )
                                    .changed();
                            }
                        });
                });
                if editor.project.roof.style != RoofStyle::None {
                    ui.horizontal(|ui| {
                        ui.label(format!("{}:", s.fin_color_1));
                        roof_changed |= ui
                            .color_edit_button_srgb(&mut editor.project.roof.color)
                            .changed();
                    });
                    if editor.project.roof.style != RoofStyle::FlatParapet {
                        roof_changed |= ui
                            .add(
                                egui::Slider::new(&mut editor.project.roof.pitch_deg, 10.0..=60.0)
                                    .suffix("°")
                                    .text(s.roof_pitch),
                            )
                            .changed();
                    }
                    roof_changed |= ui
                        .add(
                            egui::Slider::new(&mut editor.project.roof.overhang_m, 0.0..=1.5)
                                .suffix(" m")
                                .text(s.roof_overhang),
                        )
                        .changed();
                    if matches!(editor.project.roof.style, RoofStyle::Gable | RoofStyle::Shed) {
                        roof_changed |= ui
                            .checkbox(&mut editor.project.roof.ridge_along_x, s.roof_ridge_x)
                            .changed();
                    }
                }
                if roof_changed {
                    editor.dirty_3d = true;
                }

                ui.separator();
                ui.label(egui::RichText::new(s.cam_walkthrough_title).strong());
                ui.horizontal(|ui| {
                    if ui.button(s.cam_add_wp).clicked() {
                        let (focus, distance, yaw, pitch) = viewer.current_camera;
                        let id = editor.alloc_id("wp");
                        let num = editor.project.camera_waypoints.len() + 1;
                        editor.project.camera_waypoints.push(CameraWaypoint {
                            id,
                            name: format!("View {num}"),
                            focus,
                            distance,
                            yaw,
                            pitch,
                        });
                        editor.dirty_3d = true;
                    }
                    let can_play = editor.project.camera_waypoints.len() >= 2;
                    if ui
                        .add_enabled(
                            can_play,
                            egui::Button::new(if viewer.walkthrough_playing {
                                s.cam_pause
                            } else {
                                s.cam_play
                            }),
                        )
                        .clicked()
                    {
                        viewer.walkthrough_playing = !viewer.walkthrough_playing;
                    }
                });
                let mut remove_wp: Option<usize> = None;
                for (idx, wp) in editor.project.camera_waypoints.iter().enumerate() {
                    ui.horizontal(|ui| {
                        if ui.button(&wp.name).clicked() {
                            viewer.jump_to_camera =
                                Some((wp.focus, wp.distance, wp.yaw, wp.pitch));
                        }
                        if ui.small_button("×").clicked() {
                            remove_wp = Some(idx);
                        }
                    });
                }
                if let Some(idx) = remove_wp {
                    editor.project.camera_waypoints.remove(idx);
                    if editor.project.camera_waypoints.len() < 2 {
                        viewer.walkthrough_playing = false;
                    }
                    editor.dirty_3d = true;
                }

                ui.separator();
                ui.small(s.p3d_nav_hint);
            });
        });
    let sidebar_width = sidebar_resp.response.rect.width();

    // Bottom-right free navigation pad (Orbit, Pan, Zoom) positioned inside the 3D viewport left of the sidebar
    let nav_btn = |ui: &mut egui::Ui, label: &str| -> bool {
        let resp = ui.add(egui::Button::new(label).min_size(egui::vec2(26.0, 24.0)));
        resp.clicked() || resp.is_pointer_button_down_on()
    };

    egui::Area::new(egui::Id::new("viewer3d_nav_pad"))
        .anchor(
            egui::Align2::RIGHT_BOTTOM,
            egui::vec2(-(sidebar_width + 12.0), -12.0),
        )
        .show(ctx, |ui| {
            egui::Frame::new()
                .fill(egui::Color32::from_rgba_unmultiplied(24, 27, 33, 215))
                .stroke(egui::Stroke::new(1.0, theme::BORDER_SUBTLE))
                .corner_radius(8.0)
                .inner_margin(egui::Margin::same(8))
                .show(ui, |ui| {
                    ui.horizontal(|ui| {
                        // Orbit (Rotate scene)
                        ui.vertical(|ui| {
                            ui.label(egui::RichText::new(s.p3d_nav_orbit).small().strong());
                            ui.horizontal(|ui| {
                                ui.add_space(28.0);
                                if nav_btn(ui, "▲") {
                                    viewer.orbit_delta.y += 0.035;
                                }
                            });
                            ui.horizontal(|ui| {
                                if nav_btn(ui, "◀") {
                                    viewer.orbit_delta.x += 0.04;
                                }
                                if nav_btn(ui, "▼") {
                                    viewer.orbit_delta.y -= 0.035;
                                }
                                if nav_btn(ui, "▶") {
                                    viewer.orbit_delta.x -= 0.04;
                                }
                            });
                        });

                        ui.separator();

                        // Pan (Move view)
                        ui.vertical(|ui| {
                            ui.label(egui::RichText::new(s.p3d_nav_pan).small().strong());
                            ui.horizontal(|ui| {
                                ui.add_space(28.0);
                                if nav_btn(ui, "⬆") {
                                    viewer.pan_delta.y += 0.18;
                                }
                            });
                            ui.horizontal(|ui| {
                                if nav_btn(ui, "⬅") {
                                    viewer.pan_delta.x -= 0.18;
                                }
                                if nav_btn(ui, "⬇") {
                                    viewer.pan_delta.y -= 0.18;
                                }
                                if nav_btn(ui, "➡") {
                                    viewer.pan_delta.x += 0.18;
                                }
                            });
                        });

                        ui.separator();

                        // Zoom + Photo Mode
                        ui.vertical(|ui| {
                            ui.label(egui::RichText::new(s.p3d_nav_zoom).small().strong());
                            if ui.add(egui::Button::new("🔍 +").min_size(egui::vec2(48.0, 24.0))).is_pointer_button_down_on() {
                                viewer.zoom_delta -= 0.25;
                            }
                            if ui.add(egui::Button::new("🔍 -").min_size(egui::vec2(48.0, 24.0))).is_pointer_button_down_on() {
                                viewer.zoom_delta += 0.25;
                            }
                        });
                    });
                });
        });
}

fn draw_history_panel(ui: &mut egui::Ui, editor: &mut EditorState) {
    let s = tr(editor.lang);
    ui.heading(s.tab_history);
    ui.separator();

    let undo_labels = editor.history.undo_labels();
    let redo_labels = editor.history.redo_labels();
    let current_len = editor.history.undo_len();
    let mut target_len: Option<usize> = None;

    egui::ScrollArea::vertical().show(ui, |ui| {
        if ui
            .selectable_label(current_len == 0, format!("0. {}", s.initial_state))
            .clicked()
        {
            target_len = Some(0);
        }

        for (idx, label) in undo_labels.iter().enumerate() {
            let step = idx + 1;
            let is_current = step == current_len;
            if ui
                .selectable_label(is_current, format!("{step}. {label}"))
                .clicked()
            {
                target_len = Some(step);
            }
        }

        for (offset, label) in redo_labels.iter().enumerate() {
            let step = current_len + offset + 1;
            let text = egui::RichText::new(format!("{step}. {label}"))
                .color(egui::Color32::from_gray(120));
            if ui.selectable_label(false, text).clicked() {
                target_len = Some(step);
            }
        }
    });

    if let Some(target) = target_len {
        editor.active_draw_from = None;
        match editor.history.jump_to(&mut editor.project, target) {
            Ok(()) => {
                editor.dirty_3d = true;
                editor.selected_anchor_index = None;
                editor.status = format!("{}: #{target}", s.tab_history);
            }
            Err(err) => {
                editor.status = format!("History error: {err}");
            }
        }
    }
}

fn draw_gpu_dialog(ctx: &egui::Context, editor: &mut EditorState) {
    if !editor.gpu_dialog_open {
        return;
    }
    let s = tr(editor.lang);
    let mut open = true;
    egui::Window::new(s.menu_gpu_settings)
        .collapsible(false)
        .resizable(false)
        .open(&mut open)
        .anchor(egui::Align2::CENTER_CENTER, egui::Vec2::ZERO)
        .show(ctx, |ui| {
            ui.set_min_width(400.0);
            ui.label(egui::RichText::new(s.gpu_active).strong());
            ui.label(
                egui::RichText::new(&editor.active_gpu_info)
                    .monospace()
                    .color(theme::ACCENT_BLUE),
            );
            ui.separator();
            ui.label(egui::RichText::new(s.gpu_profile_label).strong());

            let mut changed = false;
            changed |= ui
                .radio_value(
                    &mut editor.gpu_profile,
                    GpuProfile::DedicatedHighPerf,
                    s.gpu_dgpu,
                )
                .changed();
            changed |= ui
                .radio_value(
                    &mut editor.gpu_profile,
                    GpuProfile::IntegratedPowerSaver,
                    s.gpu_igpu,
                )
                .changed();
            changed |= ui
                .radio_value(&mut editor.gpu_profile, GpuProfile::Auto, s.gpu_auto)
                .changed();
            changed |= ui
                .radio_value(
                    &mut editor.gpu_profile,
                    GpuProfile::CustomAdapter,
                    s.gpu_custom,
                )
                .changed();

            if editor.gpu_profile == GpuProfile::CustomAdapter {
                ui.horizontal(|ui| {
                    ui.label(format!("{}:", s.gpu_adapter_name));
                    changed |= ui.text_edit_singleline(&mut editor.gpu_custom_adapter).changed();
                });
            }

            if changed {
                save_gpu_prefs(editor.gpu_profile, &editor.gpu_custom_adapter);
                editor.gpu_restart_hint = true;
            }

            if editor.gpu_restart_hint {
                ui.add_space(6.0);
                ui.label(
                    egui::RichText::new(s.gpu_restart_notice)
                        .small()
                        .color(egui::Color32::from_rgb(120, 220, 140)),
                );
            }
        });

    if !open {
        editor.gpu_dialog_open = false;
    }
}

fn draw_level_dialog(ctx: &egui::Context, editor: &mut EditorState) {
    if !editor.level_dialog_open {
        return;
    }
    let s = tr(editor.lang);
    let mut open = true;
    let u = editor.unit_system;
    let len_u = u.len_suffix();
    let levels = editor.project.levels.clone();
    let can_delete = levels.len() > 1;
    let mut update_lvl: Option<Level> = None;
    let mut delete_lvl_id: Option<String> = None;

    egui::Window::new(s.levels_title)
        .collapsible(false)
        .resizable(true)
        .open(&mut open)
        .anchor(egui::Align2::CENTER_CENTER, egui::Vec2::ZERO)
        .show(ctx, |ui| {
            ui.set_min_width(480.0);
            for mut lvl in levels {
                let mut changed = false;
                ui.group(|ui| {
                    ui.horizontal(|ui| {
                        ui.label(format!("{}:", s.object_name));
                        changed |= ui.text_edit_singleline(&mut lvl.name).changed();
                        if can_delete && ui.button(s.level_delete).clicked() {
                            delete_lvl_id = Some(lvl.id.clone());
                        }
                    });
                    ui.horizontal(|ui| {
                        let mut de = u.meters_to_display_len(lvl.elevation);
                        let mut dh = u.meters_to_display_len(lvl.height);
                        let mut ds = u.meters_to_display_len(lvl.floor_slab_thickness);
                        ui.label(format!("{}:", s.level_elevation));
                        if ui.add(egui::DragValue::new(&mut de).speed(0.1).fixed_decimals(2).suffix(len_u)).changed() {
                            lvl.elevation = u.display_len_to_meters(de);
                            changed = true;
                        }
                        ui.label(format!("{}:", s.height));
                        if ui.add(egui::DragValue::new(&mut dh).speed(0.05).range(1.0..=15.0).fixed_decimals(2).suffix(len_u)).changed() {
                            lvl.height = u.display_len_to_meters(dh);
                            changed = true;
                        }
                        ui.label(format!("{}:", s.level_slab));
                        if ui.add(egui::DragValue::new(&mut ds).speed(0.02).range(0.05..=2.0).fixed_decimals(2).suffix(len_u)).changed() {
                            lvl.floor_slab_thickness = u.display_len_to_meters(ds);
                            changed = true;
                        }
                    });
                });
                if changed {
                    update_lvl = Some(lvl);
                }
            }
        });

    if let Some(lvl) = update_lvl {
        editor.execute_cmd(ProjectCommand::UpdateLevel(lvl));
    }
    if let Some(lid) = delete_lvl_id {
        editor.execute_cmd(ProjectCommand::RemoveLevel { level_id: lid.clone() });
        if editor.active_level_id == lid {
            if let Some(first) = editor.project.levels.first() {
                editor.active_level_id = first.id.clone();
            }
        }
    }
    if !open {
        editor.level_dialog_open = false;
    }
}

fn draw_ha_dialog(ctx: &egui::Context, editor: &mut EditorState) {
    if !editor.show_ha_dialog {
        return;
    }
    let mut open = true;
    let s = tr(editor.lang);
    egui::Window::new(s.menu_home_assistant)
        .open(&mut open)
        .resizable(true)
        .default_width(480.0)
        .show(ctx, |ui| {
            ui.horizontal(|ui| {
                ui.label("URL:");
                ui.text_edit_singleline(&mut editor.ha_config.url);
            });
            ui.horizontal(|ui| {
                ui.label("Token:");
                ui.add(egui::TextEdit::singleline(&mut editor.ha_config.token).password(true));
            });
            let (connected, status, entities) = if let Ok(st) = editor.ha_client.store.lock() {
                (
                    st.connected,
                    st.status.clone(),
                    st.entities.values().cloned().collect::<Vec<_>>(),
                )
            } else {
                (false, String::new(), Vec::new())
            };
            ui.horizontal(|ui| {
                if !connected {
                    if ui.button("Connect").clicked() {
                        editor.ha_config.enabled = true;
                        editor.ha_client.connect(&editor.ha_config);
                    }
                } else if ui.button("Disconnect").clicked() {
                    editor.ha_config.enabled = false;
                    editor.ha_client.disconnect();
                }
                ui.label(status);
            });
            ui.separator();
            ui.horizontal(|ui| {
                ui.checkbox(&mut editor.ha_config.show_heatmaps, "Room Heatmaps");
                ui.checkbox(&mut editor.ha_config.show_presence, "Presence");
                ui.checkbox(&mut editor.ha_config.show_openings, "Openings");
            });
            ui.separator();
            ui.label(format!("Entities ({}):", entities.len()));
            egui::ScrollArea::vertical().max_height(240.0).show(ui, |ui| {
                for ent in entities {
                    ui.horizontal(|ui| {
                        ui.label(format!("{} ({})", ent.friendly_name, ent.entity_id));
                        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                            if (ent.domain == "light" || ent.domain == "switch")
                                && ui.small_button("Toggle").clicked()
                            {
                                editor.ha_client.call_toggle(&ent.entity_id);
                            }
                            ui.label(&ent.state);
                        });
                    });
                }
            });
        });
    if !open {
        editor.show_ha_dialog = false;
    }
}

fn draw_mobile_sync_dialog(ctx: &egui::Context, editor: &mut EditorState) {
    if !editor.show_mobile_sync_dialog {
        return;
    }
    let mut open = true;
    let s = tr(editor.lang);
    egui::Window::new(s.menu_mobile_sync)
        .open(&mut open)
        .resizable(false)
        .default_width(360.0)
        .show(ctx, |ui| {
            ui.horizontal(|ui| {
                ui.label("LAN IP:");
                ui.text_edit_singleline(&mut editor.mobile_sync_host);
            });
            let running = editor.mobile_sync.is_some();
            ui.horizontal(|ui| {
                if !running {
                    if ui.button("Start Server (Port 8089)").clicked() {
                        match homely_core::sync_server::MobileSyncServer::start(
                            &editor.mobile_sync_host,
                        ) {
                            Ok(srv) => {
                                editor.mobile_sync = Some(srv);
                                editor.status = "Mobile sync server listening on :8089".into();
                            }
                            Err(e) => editor.status = e,
                        }
                    }
                } else if ui.button("Stop Server").clicked() {
                    editor.mobile_sync = None;
                    editor.status = "Mobile sync server stopped".into();
                }
            });
            if let Some(srv) = &editor.mobile_sync {
                ui.separator();
                ui.label(format!("Bearer Token: {}", srv.token));
                ui.label(format!("Endpoint: POST http://{}:8089/api/scan", editor.mobile_sync_host));
                let size = srv.qr_size.max(1);
                let cell = 4.0_f32;
                let side = size as f32 * cell;
                let (rect, _) = ui.allocate_exact_size(egui::vec2(side, side), egui::Sense::hover());
                let p = ui.painter_at(rect);
                p.rect_filled(rect, 0.0, egui::Color32::WHITE);
                for y in 0..size {
                    for x in 0..size {
                        if srv.qr_modules[y * size + x] {
                            let r = egui::Rect::from_min_size(
                                rect.min + egui::vec2(x as f32 * cell, y as f32 * cell),
                                egui::vec2(cell, cell),
                            );
                            p.rect_filled(r, 0.0, egui::Color32::BLACK);
                        }
                    }
                }
            }
        });
    if !open {
        editor.show_mobile_sync_dialog = false;
    }
}

fn draw_online_assets_dialog(ctx: &egui::Context, editor: &mut EditorState) {
    if !editor.show_online_assets_dialog {
        return;
    }
    let mut open = true;
    let s = tr(editor.lang);
    egui::Window::new(s.menu_online_assets)
        .open(&mut open)
        .resizable(true)
        .default_width(520.0)
        .show(ctx, |ui| {
            use homely_core::assets_online::{
                download_online_asset, fetch_online_catalog, OnlineSource,
            };
            ui.horizontal(|ui| {
                ui.selectable_value(
                    &mut editor.online_source,
                    OnlineSource::PolyHavenTextures,
                    "Poly Haven Textures",
                );
                ui.selectable_value(
                    &mut editor.online_source,
                    OnlineSource::PolyHavenModels,
                    "Poly Haven Models",
                );
                ui.selectable_value(
                    &mut editor.online_source,
                    OnlineSource::AmbientCgMaterials,
                    "ambientCG",
                );
                ui.selectable_value(
                    &mut editor.online_source,
                    OnlineSource::CustomFeed,
                    "Custom Feed",
                );
            });
            if editor.online_source == OnlineSource::CustomFeed {
                ui.horizontal(|ui| {
                    ui.label("Feed URL:");
                    ui.text_edit_singleline(&mut editor.online_custom_feed);
                });
            }
            ui.horizontal(|ui| {
                if ui.button("Fetch Catalog (CC0/CC-BY)").clicked() {
                    let custom = if editor.online_source == OnlineSource::CustomFeed {
                        Some(editor.online_custom_feed.as_str())
                    } else {
                        None
                    };
                    match fetch_online_catalog(editor.online_source, custom) {
                        Ok(list) => {
                            editor.online_status = format!("Loaded {} assets", list.len());
                            editor.online_assets = list;
                        }
                        Err(e) => editor.online_status = e,
                    }
                }
                ui.label(&editor.online_status);
            });
            ui.separator();
            egui::ScrollArea::vertical().max_height(260.0).show(ui, |ui| {
                let list = editor.online_assets.clone();
                for entry in list {
                    ui.horizontal(|ui| {
                        ui.label(format!("[{}] {} ({})", entry.license, entry.name, entry.kind));
                        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                            if ui.small_button("Download").clicked() {
                                let dest = std::path::PathBuf::from("libraries").join("online");
                                match download_online_asset(&entry, &dest) {
                                    Ok(p) => {
                                        editor.online_status = format!("Saved {}", p.display());
                                    }
                                    Err(e) => editor.online_status = e,
                                }
                            }
                        });
                    });
                }
            });
        });
    if !open {
        editor.show_online_assets_dialog = false;
    }
}

fn draw_plugins_dialog(ctx: &egui::Context, editor: &mut EditorState) {
    if !editor.show_plugins_dialog {
        return;
    }
    let mut open = true;
    let s = tr(editor.lang);
    egui::Window::new(s.menu_lua_plugins)
        .open(&mut open)
        .resizable(true)
        .default_width(500.0)
        .show(ctx, |ui| {
            ui.horizontal(|ui| {
                if ui.button("Load plugins/*.lua").clicked() {
                    let dir = std::path::PathBuf::from("plugins");
                    let ed = editor as &mut EditorState;
                    match ed.lua_host.load_plugins_dir(&dir, &mut ed.project, &mut ed.history) {
                        Ok(n) => {
                            ed.lua_status = format!("Loaded {n} plugin(s)");
                            ed.dirty_3d = true;
                        }
                        Err(e) => ed.lua_status = format!("Plugin error: {e}"),
                    }
                }
                if ui.button("Run Script").clicked() {
                    let src = editor.lua_script_input.clone();
                    let ed = editor as &mut EditorState;
                    match ed.lua_host.run_script(&src, &mut ed.project, &mut ed.history) {
                        Ok(()) => {
                            ed.lua_status = "Executed successfully".into();
                            ed.dirty_3d = true;
                        }
                        Err(e) => ed.lua_status = format!("Lua error: {e}"),
                    }
                }
                ui.label(&editor.lua_status);
            });
            ui.add(
                egui::TextEdit::multiline(&mut editor.lua_script_input)
                    .code_editor()
                    .desired_rows(6)
                    .desired_width(f32::INFINITY),
            );
            let gens = editor.lua_host.generators();
            if !gens.is_empty() {
                ui.separator();
                ui.label("Registered Generators:");
                ui.horizontal_wrapped(|ui| {
                    for g in gens {
                        if ui.button(&g).clicked() {
                            let ed = editor as &mut EditorState;
                            match ed.lua_host.run_generator(&g, &mut ed.project, &mut ed.history) {
                                Ok(()) => {
                                    ed.lua_status = format!("Ran generator '{g}'");
                                    ed.dirty_3d = true;
                                }
                                Err(e) => ed.lua_status = e,
                            }
                        }
                    }
                });
            }
            let panels = editor.lua_host.panels();
            for panel in panels {
                ui.separator();
                ui.heading(&panel.title);
                for w in panel.widgets {
                    match w {
                        homely_core::plugins::PluginWidget::Label(t) => {
                            ui.label(t);
                        }
                        homely_core::plugins::PluginWidget::Button { label, .. } => {
                            let _ = ui.button(label);
                        }
                        homely_core::plugins::PluginWidget::Checkbox { label, mut value, .. } => {
                            ui.checkbox(&mut value, label);
                        }
                        homely_core::plugins::PluginWidget::Slider {
                            label,
                            mut value,
                            min,
                            max,
                            ..
                        } => {
                            ui.add(egui::Slider::new(&mut value, min..=max).text(label));
                        }
                    }
                }
            }
            let logs = editor.lua_host.logs();
            if !logs.is_empty() {
                ui.separator();
                ui.label("Logs:");
                egui::ScrollArea::vertical().max_height(100.0).show(ui, |ui| {
                    for line in logs.iter().rev().take(20) {
                        ui.label(line);
                    }
                });
            }
        });
    if !open {
        editor.show_plugins_dialog = false;
    }
}

fn draw_ai_dialog(ctx: &egui::Context, editor: &mut EditorState) {
    if !editor.show_ai_dialog {
        return;
    }
    let mut open = true;
    let s = tr(editor.lang);
    egui::Window::new(s.menu_ai_studio)
        .open(&mut open)
        .resizable(true)
        .default_width(520.0)
        .show(ctx, |ui| {
            use homely_core::ai::{
                assess_vram_for_ai, default_managed_models, verify_file_sha256, AiBackendKind,
                AiGenerationRequest, AiJobStatus, AiTaskKind,
            };
            ui.horizontal(|ui| {
                ui.label("Detected VRAM (MB):");
                ui.add(egui::DragValue::new(&mut editor.ai_vram_mb).range(0..=65536).speed(512));
            });
            let vram = assess_vram_for_ai(editor.ai_vram_mb);
            ui.colored_label(
                if vram.sufficient_for_local {
                    egui::Color32::from_rgb(130, 220, 140)
                } else {
                    egui::Color32::from_rgb(245, 195, 90)
                },
                vram.recommendation,
            );

            ui.separator();
            ui.heading("Model Manager (SHA-256)");
            let models_dir = std::path::PathBuf::from("models");
            for m in default_managed_models() {
                let p = models_dir.join(&m.filename);
                let exists = p.exists();
                let verified = exists && verify_file_sha256(&p, &m.expected_sha256).unwrap_or(false);
                ui.label(format!(
                    "{}: {}",
                    m.name,
                    if verified {
                        "Installed & Verified"
                    } else {
                        "Not Installed"
                    }
                ));
            }

            ui.separator();
            ui.heading("Generator");
            ui.horizontal(|ui| {
                ui.selectable_value(&mut editor.ai_task_kind, AiTaskKind::TexturePbr, "Texture PBR");
                ui.selectable_value(&mut editor.ai_task_kind, AiTaskKind::ImageTo3d, "Image-to-3D (.glb)");
                ui.separator();
                ui.selectable_value(&mut editor.ai_backend, AiBackendKind::ComfyUi, "ComfyUI API");
                ui.selectable_value(
                    &mut editor.ai_backend,
                    AiBackendKind::LocalSubprocess,
                    "Local (diffusion/trellis)",
                );
            });
            ui.horizontal(|ui| {
                ui.label("Prompt:");
                ui.text_edit_singleline(&mut editor.ai_prompt);
            });
            if editor.ai_backend == AiBackendKind::ComfyUi {
                ui.horizontal(|ui| {
                    ui.label("ComfyUI URL:");
                    ui.text_edit_singleline(&mut editor.ai_comfy_url);
                });
            }
            if editor.ai_task_kind == AiTaskKind::ImageTo3d {
                ui.horizontal(|ui| {
                    ui.label("Reference Image:");
                    ui.text_edit_singleline(&mut editor.ai_ref_image);
                    if ui.button("...").clicked() {
                        if let Some(p) = rfd::FileDialog::new()
                            .add_filter("Image", &["png", "jpg", "jpeg"])
                            .pick_file()
                        {
                            editor.ai_ref_image = p.to_string_lossy().into_owned();
                        }
                    }
                });
            }
            if ui.button("Queue Generation Job").clicked() {
                let req = AiGenerationRequest {
                    kind: editor.ai_task_kind,
                    backend: editor.ai_backend,
                    prompt: editor.ai_prompt.clone(),
                    reference_image: (!editor.ai_ref_image.trim().is_empty())
                        .then(|| std::path::PathBuf::from(&editor.ai_ref_image)),
                    comfy_url: editor.ai_comfy_url.clone(),
                    timeout_secs: 60,
                };
                editor.ai_queue.submit(req);
            }

            ui.separator();
            ui.label("Job Queue:");
            let jobs = editor
                .ai_queue
                .jobs
                .lock()
                .map(|j| j.clone())
                .unwrap_or_default();
            for job in jobs.iter().rev().take(8) {
                ui.horizontal(|ui| {
                    let st_txt = match &job.status {
                        AiJobStatus::Queued => "Queued".into(),
                        AiJobStatus::Running => "Running...".into(),
                        AiJobStatus::Completed { output_path, from_cache } => {
                            if *from_cache {
                                format!("Cached: {}", output_path.display())
                            } else {
                                format!("Done: {}", output_path.display())
                            }
                        }
                        AiJobStatus::Cancelled => "Cancelled".into(),
                        AiJobStatus::Failed(e) => format!("Failed: {e}"),
                    };
                    ui.label(format!("{} | {} — {}", job.id, job.request.prompt, st_txt));
                    if matches!(job.status, AiJobStatus::Running | AiJobStatus::Queued)
                        && ui.small_button("Cancel").clicked()
                    {
                        editor.ai_queue.cancel(&job.id);
                    }
                });
            }
        });
    if !open {
        editor.show_ai_dialog = false;
    }
}

fn draw_pathtrace_dialog(ctx: &egui::Context, editor: &mut EditorState) {
    if !editor.show_pathtrace_dialog {
        return;
    }
    let mut open = true;
    let s = tr(editor.lang);
    egui::Window::new(s.menu_pathtracer)
        .open(&mut open)
        .resizable(true)
        .default_width(480.0)
        .show(ctx, |ui| {
            let cap = homely_core::pathtracer::assess_raytracing_capability(&editor.active_gpu_info);
            ui.label(format!("Mode: {}", cap.active_mode));
            ui.label(cap.reason);
            ui.separator();
            ui.horizontal(|ui| {
                ui.label("Samples / Pixel:");
                ui.add(egui::DragValue::new(&mut editor.pathtrace_samples).range(1..=32));
                if ui.button("Render Pathtraced Frame (320x200)").clicked() {
                    let az = editor.sun_azimuth_deg.to_radians();
                    let el = editor.sun_elevation_deg.to_radians();
                    let sun_dir = [
                        el.cos() * az.cos(),
                        el.sin().max(0.15),
                        el.cos() * az.sin(),
                    ];
                    let cx = (editor.plan_width * 0.35) as f32;
                    let cz = (editor.plan_height * 0.35) as f32;
                    let rgba = homely_core::pathtracer::render_pathtraced_scene(
                        &editor.project,
                        [cx - 6.0, 5.0, cz + 8.0],
                        [cx, 1.2, cz],
                        sun_dir,
                        320,
                        200,
                        editor.pathtrace_samples,
                    );
                    editor.pathtrace_preview = Some((320, 200, rgba));
                    editor.pathtrace_status = "Rendered 320x200 pathtraced frame".into();
                }
                if editor.pathtrace_preview.is_some() && ui.button("Save PNG...").clicked() {
                    if let Some(path) = rfd::FileDialog::new()
                        .add_filter("PNG Image", &["png"])
                        .set_file_name("render_pathtraced.png")
                        .save_file()
                    {
                        if let Some((w, h, ref rgba)) = editor.pathtrace_preview {
                            if let Some(img) = image::RgbaImage::from_raw(w, h, rgba.clone()) {
                                match img.save(&path) {
                                    Ok(()) => {
                                        editor.pathtrace_status =
                                            format!("Saved {}", path.display());
                                    }
                                    Err(e) => editor.pathtrace_status = format!("Save error: {e}"),
                                }
                            }
                        }
                    }
                }
            });
            if !editor.pathtrace_status.is_empty() {
                ui.label(&editor.pathtrace_status);
            }
        });
    if !open {
        editor.show_pathtrace_dialog = false;
    }
}

fn draw_update_dialog(ctx: &egui::Context, editor: &mut EditorState) {
    if !editor.show_update_dialog {
        return;
    }
    let mut open = true;
    let s = tr(editor.lang);
    let current_ver = env!("CARGO_PKG_VERSION");
    egui::Window::new(s.menu_check_updates)
        .open(&mut open)
        .resizable(true)
        .default_width(440.0)
        .show(ctx, |ui| {
            use homely_core::updater::{
                check_latest_github_release, download_release_installer, is_newer_version,
                launch_installer,
            };
            ui.label(format!("Current Version: v{current_ver}"));
            ui.horizontal(|ui| {
                if ui.button("Check GitHub Releases").clicked() {
                    match check_latest_github_release(current_ver) {
                        Ok(info) => {
                            let newer = is_newer_version(current_ver, &info.version);
                            editor.update_status = if newer {
                                format!("New version available: {}", info.tag_name)
                            } else {
                                format!("You are up to date ({})", info.tag_name)
                            };
                            editor.update_info = Some(info);
                        }
                        Err(e) => {
                            editor.update_status = e;
                        }
                    }
                }
                if !editor.update_status.is_empty() {
                    ui.label(&editor.update_status);
                }
            });

            if let Some(info) = editor.update_info.clone() {
                ui.separator();
                ui.label(format!("Latest Release: {}", info.tag_name));
                if !info.notes.trim().is_empty() {
                    egui::ScrollArea::vertical().max_height(120.0).show(ui, |ui| {
                        ui.label(&info.notes);
                    });
                }
                if let Some(asset) = info.selected_asset {
                    let mb = asset.size_bytes as f64 / (1024.0 * 1024.0);
                    ui.label(format!("Installer: {} ({mb:.1} MB)", asset.name));
                    if is_newer_version(current_ver, &info.version)
                        && ui.button("Download & Install Update").clicked()
                    {
                        match download_release_installer(&asset, current_ver) {
                            Ok(path) => match launch_installer(&path) {
                                Ok(should_exit) => {
                                    editor.update_status = format!("Launched {}", path.display());
                                    if should_exit {
                                        std::process::exit(0);
                                    }
                                }
                                Err(e) => editor.update_status = e,
                            },
                            Err(e) => editor.update_status = e,
                        }
                    }
                } else {
                    ui.label("No matching installer asset found for this OS.");
                }
            }
        });
    if !open {
        editor.show_update_dialog = false;
    }
}

fn ha_entity_picker(
    ui: &mut egui::Ui,
    id_salt: &str,
    editor: &EditorState,
    current: &mut Option<String>,
) -> bool {
    let mut changed = false;
    let entities: Vec<String> = editor
        .ha_client
        .store
        .lock()
        .map(|st| st.entities.keys().cloned().collect())
        .unwrap_or_default();
    let label = current.clone().unwrap_or_else(|| "(None)".into());
    ui.horizontal(|ui| {
        ui.label("HA Entity:");
        egui::ComboBox::from_id_salt(id_salt)
            .selected_text(&label)
            .show_ui(ui, |ui| {
                if ui.selectable_label(current.is_none(), "(None)").clicked() {
                    *current = None;
                    changed = true;
                }
                for eid in &entities {
                    if ui
                        .selectable_label(current.as_deref() == Some(eid.as_str()), eid)
                        .clicked()
                    {
                        *current = Some(eid.clone());
                        changed = true;
                    }
                }
            });
    });
    changed
}

fn draw_project_dialog(ctx: &egui::Context, editor: &mut EditorState) {
    let Some(mut dlg) = editor.project_dialog.clone() else {
        return;
    };
    let s = tr(editor.lang);
    let title = if dlg.is_new {
        s.menu_new
    } else {
        s.menu_project_settings
    };

    let mut close_dialog = false;
    let mut commit_dialog = false;

    let preset_label = |p: BuildingPreset| -> &'static str {
        match p {
            BuildingPreset::GermanyDin => s.preset_de,
            BuildingPreset::UsaIrc => s.preset_us,
            BuildingPreset::UkStandard => s.preset_uk,
            BuildingPreset::Custom => s.preset_custom,
        }
    };

    egui::Window::new(title)
        .collapsible(false)
        .resizable(false)
        .anchor(egui::Align2::CENTER_CENTER, egui::Vec2::ZERO)
        .show(ctx, |ui| {
            ui.set_min_width(420.0);
            ui.horizontal(|ui| {
                ui.label(format!("{}:", s.name));
                ui.text_edit_singleline(&mut dlg.name);
            });
            ui.horizontal(|ui| {
                ui.label(format!("{}:", s.dlg_location));
                ui.text_edit_singleline(&mut dlg.path);
                if ui.button(s.dlg_browse).clicked() {
                    if let Some(path) = rfd::FileDialog::new()
                        .add_filter("Homely 3D", &["h3d"])
                        .set_file_name(&dlg.path)
                        .save_file()
                    {
                        dlg.path = path.to_string_lossy().to_string();
                    }
                }
            });
            ui.separator();

            // Country building standard preset
            ui.horizontal(|ui| {
                ui.label(format!("{}:", s.dlg_preset));
                let mut selected_preset = dlg.building_preset;
                egui::ComboBox::from_id_salt("dlg_building_preset")
                    .selected_text(preset_label(selected_preset))
                    .show_ui(ui, |ui| {
                        for preset in [
                            BuildingPreset::GermanyDin,
                            BuildingPreset::UsaIrc,
                            BuildingPreset::UkStandard,
                            BuildingPreset::Custom,
                        ] {
                            if ui
                                .selectable_value(&mut selected_preset, preset, preset_label(preset))
                                .changed()
                                && selected_preset != BuildingPreset::Custom
                            {
                                let (units, thick, height) = selected_preset.defaults();
                                dlg.unit_system = units;
                                dlg.wall_thickness = thick;
                                dlg.wall_height = height;
                            }
                        }
                    });
                dlg.building_preset = selected_preset;
            });

            // Unit system selector (Metric / Imperial)
            ui.horizontal(|ui| {
                ui.label(format!("{}:", s.dlg_units));
                ui.selectable_value(&mut dlg.unit_system, UnitSystem::Metric, s.dlg_unit_metric);
                ui.selectable_value(
                    &mut dlg.unit_system,
                    UnitSystem::Imperial,
                    s.dlg_unit_imperial,
                );
            });

            ui.separator();
            ui.label(s.plan_size);
            let len_suffix = dlg.unit_system.len_suffix();
            let mut disp_w = dlg.unit_system.meters_to_display_len(dlg.plan_width);
            let mut disp_h = dlg.unit_system.meters_to_display_len(dlg.plan_height);
            let (min_plan, max_plan) = match dlg.unit_system {
                UnitSystem::Metric => (2.0, 200.0),
                UnitSystem::Imperial => (6.0, 650.0),
            };
            ui.horizontal(|ui| {
                ui.label("W:");
                if ui
                    .add(
                        egui::DragValue::new(&mut disp_w)
                            .speed(0.5)
                            .range(min_plan..=max_plan)
                            .fixed_decimals(1)
                            .suffix(len_suffix),
                    )
                    .changed()
                {
                    dlg.plan_width = dlg.unit_system.display_len_to_meters(disp_w);
                }
                ui.label("H:");
                if ui
                    .add(
                        egui::DragValue::new(&mut disp_h)
                            .speed(0.5)
                            .range(min_plan..=max_plan)
                            .fixed_decimals(1)
                            .suffix(len_suffix),
                    )
                    .changed()
                {
                    dlg.plan_height = dlg.unit_system.display_len_to_meters(disp_h);
                }
            });

            ui.separator();
            ui.label(s.new_wall_defaults);

            // Quick wall thickness chips for the selected building standard
            let presets_opts = dlg.building_preset.wall_thickness_options();
            if !presets_opts.is_empty() {
                ui.horizontal_wrapped(|ui| {
                    for &(chip_label, meters) in presets_opts {
                        let active = (dlg.wall_thickness - meters).abs() < 0.004;
                        if ui.selectable_label(active, chip_label).clicked() {
                            dlg.wall_thickness = meters;
                        }
                    }
                });
            }

            // Wall thickness in cm (Metric) or in (Imperial)
            match dlg.unit_system {
                UnitSystem::Metric => {
                    let mut thick_cm = dlg.wall_thickness * 100.0;
                    if ui
                        .add(
                            egui::Slider::new(&mut thick_cm, 6.0..=60.0)
                                .fixed_decimals(1)
                                .text(format!("{} (cm)", s.thickness)),
                        )
                        .changed()
                    {
                        dlg.wall_thickness = thick_cm / 100.0;
                        dlg.building_preset = BuildingPreset::Custom;
                    }
                }
                UnitSystem::Imperial => {
                    let mut thick_in = UnitSystem::meters_to_inches(dlg.wall_thickness as f64) as f32;
                    if ui
                        .add(
                            egui::Slider::new(&mut thick_in, 2.5..=24.0)
                                .fixed_decimals(1)
                                .text(format!("{} (in)", s.thickness)),
                        )
                        .changed()
                    {
                        dlg.wall_thickness = UnitSystem::inches_to_meters(thick_in as f64) as f32;
                        dlg.building_preset = BuildingPreset::Custom;
                    }
                }
            }

            // Wall height in m (Metric) or ft (Imperial)
            let mut disp_wh = dlg.unit_system.meters_to_display_len(dlg.wall_height as f64) as f32;
            let (min_wh, max_wh) = match dlg.unit_system {
                UnitSystem::Metric => (1.0_f32, 5.0_f32),
                UnitSystem::Imperial => (3.5_f32, 16.5_f32),
            };
            if ui
                .add(
                    egui::Slider::new(&mut disp_wh, min_wh..=max_wh)
                        .fixed_decimals(2)
                        .text(format!("{} ({})", s.height, len_suffix.trim())),
                )
                .changed()
            {
                dlg.wall_height = dlg.unit_system.display_len_to_meters(disp_wh as f64) as f32;
                dlg.building_preset = BuildingPreset::Custom;
            }

            ui.add_space(8.0);
            ui.horizontal(|ui| {
                if ui.button(if dlg.is_new { s.dlg_create } else { s.dlg_apply }).clicked() {
                    commit_dialog = true;
                    close_dialog = true;
                }
                if ui.button(s.dlg_cancel).clicked() {
                    close_dialog = true;
                }
            });
        });

    if commit_dialog {
        if dlg.is_new {
            editor.reset_new_project();
        }
        editor.project.name = dlg.name.clone();
        editor.project_path = dlg.path.clone();
        editor.unit_system = dlg.unit_system;
        editor.building_preset = dlg.building_preset;
        editor.plan_width = dlg.plan_width;
        editor.plan_height = dlg.plan_height;
        editor.wall_thickness = dlg.wall_thickness;
        editor.wall_height = dlg.wall_height;
        editor.dirty_3d = true;
        if dlg.is_new {
            save_project_to(editor, &dlg.path);
        } else {
            editor.status = format!("{}: {}", s.menu_project_settings, editor.project.name);
        }
    }

    if close_dialog {
        editor.project_dialog = None;
    } else {
        editor.project_dialog = Some(dlg);
    }
}

fn draw_surface_finish_editor(
    ui: &mut egui::Ui,
    s: &crate::i18n::Strings,
    id_prefix: &str,
    title: &str,
    finish: &mut SurfaceFinish,
    unit_sys: UnitSystem,
) -> bool {
    let mut changed = false;
    let tex_label = |t: SurfaceTexture| -> &'static str {
        match t {
            SurfaceTexture::Smooth => s.tex_smooth,
            SurfaceTexture::Plaster => s.tex_plaster,
            SurfaceTexture::Brick => s.tex_brick,
            SurfaceTexture::WoodPlanks => s.tex_wood,
            SurfaceTexture::Tile => s.tex_tile,
            SurfaceTexture::Concrete => s.tex_concrete,
        }
    };
    let paint_label = |p: PaintStyle| -> &'static str {
        match p {
            PaintStyle::Solid => s.paint_solid,
            PaintStyle::BaseboardTrim => s.paint_baseboard,
            PaintStyle::CrownTrim => s.paint_crown,
            PaintStyle::OpeningTrim => s.paint_opening,
            PaintStyle::TwoTone => s.paint_twotone,
            PaintStyle::Gradient => s.paint_gradient,
        }
    };

    egui::CollapsingHeader::new(title)
        .id_salt(format!("fin_hdr_{id_prefix}"))
        .default_open(false)
        .show(ui, |ui| {
            ui.horizontal(|ui| {
                ui.label(format!("{}:", s.fin_texture));
                egui::ComboBox::from_id_salt(format!("fin_tex_{id_prefix}"))
                    .selected_text(tex_label(finish.texture))
                    .show_ui(ui, |ui| {
                        for tex in [
                            SurfaceTexture::Smooth,
                            SurfaceTexture::Plaster,
                            SurfaceTexture::Brick,
                            SurfaceTexture::WoodPlanks,
                            SurfaceTexture::Tile,
                            SurfaceTexture::Concrete,
                        ] {
                            changed |= ui
                                .selectable_value(&mut finish.texture, tex, tex_label(tex))
                                .changed();
                        }
                    });
            });

            ui.horizontal(|ui| {
                ui.label(format!("{}:", s.fin_paint_style));
                egui::ComboBox::from_id_salt(format!("fin_paint_{id_prefix}"))
                    .selected_text(paint_label(finish.paint_style))
                    .show_ui(ui, |ui| {
                        for ps in [
                            PaintStyle::Solid,
                            PaintStyle::BaseboardTrim,
                            PaintStyle::CrownTrim,
                            PaintStyle::OpeningTrim,
                            PaintStyle::TwoTone,
                            PaintStyle::Gradient,
                        ] {
                            changed |= ui
                                .selectable_value(&mut finish.paint_style, ps, paint_label(ps))
                                .changed();
                        }
                    });
            });

            ui.horizontal(|ui| {
                ui.label(format!("{}:", s.fin_color_1));
                changed |= ui.color_edit_button_srgb(&mut finish.primary_color).changed();
            });

            if finish.paint_style != PaintStyle::Solid {
                let mut tex2 = finish.secondary_texture.unwrap_or(finish.texture);
                ui.horizontal(|ui| {
                    ui.label(format!("{}:", s.fin_texture_2));
                    egui::ComboBox::from_id_salt(format!("fin_tex2_{id_prefix}"))
                        .selected_text(tex_label(tex2))
                        .show_ui(ui, |ui| {
                            for tex in [
                                SurfaceTexture::Smooth,
                                SurfaceTexture::Plaster,
                                SurfaceTexture::Brick,
                                SurfaceTexture::WoodPlanks,
                                SurfaceTexture::Tile,
                                SurfaceTexture::Concrete,
                            ] {
                                if ui
                                    .selectable_value(&mut tex2, tex, tex_label(tex))
                                    .changed()
                                {
                                    finish.secondary_texture = Some(tex2);
                                    changed = true;
                                }
                            }
                        });
                });
                ui.horizontal(|ui| {
                    ui.label(format!("{}:", s.fin_color_2));
                    changed |= ui
                        .color_edit_button_srgb(&mut finish.secondary_color)
                        .changed();
                });
            }

            if matches!(
                finish.paint_style,
                PaintStyle::BaseboardTrim | PaintStyle::CrownTrim | PaintStyle::OpeningTrim
            ) {
                ui.horizontal(|ui| {
                    ui.label(format!("{}:", s.fin_trim_width));
                    match unit_sys {
                        UnitSystem::Metric => {
                            let mut cm = finish.trim_width_m * 100.0;
                            if ui
                                .add(
                                    egui::DragValue::new(&mut cm)
                                        .speed(0.5)
                                        .range(3.0..=50.0)
                                        .fixed_decimals(1)
                                        .suffix(" cm"),
                                )
                                .changed()
                            {
                                finish.trim_width_m = cm / 100.0;
                                changed = true;
                            }
                        }
                        UnitSystem::Imperial => {
                            let mut inches =
                                UnitSystem::meters_to_inches(finish.trim_width_m as f64) as f32;
                            if ui
                                .add(
                                    egui::DragValue::new(&mut inches)
                                        .speed(0.25)
                                        .range(1.0..=20.0)
                                        .fixed_decimals(1)
                                        .suffix(" in"),
                                )
                                .changed()
                            {
                                finish.trim_width_m =
                                    UnitSystem::inches_to_meters(inches as f64) as f32;
                                changed = true;
                            }
                        }
                    }
                });
            }
        });
    changed
}

fn draw_exterior_material_editor(
    ui: &mut egui::Ui,
    s: &crate::i18n::Strings,
    id_prefix: &str,
    material: &mut ExteriorMaterial,
    color: &mut [u8; 3],
) -> bool {
    let mut changed = false;
    let mat_label = |m: ExteriorMaterial| -> &'static str {
        match m {
            ExteriorMaterial::PavingStones => s.mat_paving,
            ExteriorMaterial::Asphalt => s.mat_asphalt,
            ExteriorMaterial::WoodDeck => s.mat_wood_deck,
            ExteriorMaterial::Gravel => s.mat_gravel,
            ExteriorMaterial::Concrete => s.mat_concrete,
            ExteriorMaterial::Tiles => s.mat_tiles,
        }
    };
    ui.horizontal(|ui| {
        ui.label(format!("{}:", s.ext_material));
        egui::ComboBox::from_id_salt(format!("ext_mat_{id_prefix}"))
            .selected_text(mat_label(*material))
            .show_ui(ui, |ui| {
                for m in [
                    ExteriorMaterial::PavingStones,
                    ExteriorMaterial::Asphalt,
                    ExteriorMaterial::WoodDeck,
                    ExteriorMaterial::Gravel,
                    ExteriorMaterial::Concrete,
                    ExteriorMaterial::Tiles,
                ] {
                    changed |= ui.selectable_value(material, m, mat_label(m)).changed();
                }
            });
    });
    ui.horizontal(|ui| {
        ui.label(format!("{}:", s.fin_color_1));
        changed |= ui.color_edit_button_srgb(color).changed();
    });
    changed
}

fn draw_poly_anchors_editor(
    ui: &mut egui::Ui,
    s: &crate::i18n::Strings,
    u: UnitSystem,
    plan_w: f64,
    plan_h: f64,
    anchors: &mut Vec<WallAnchorPoint>,
    min_points: usize,
) -> bool {
    let mut changed = false;
    let len_u = u.len_suffix();
    let mut remove_idx: Option<usize> = None;
    let mut toggle_curve_idx: Option<usize> = None;
    let can_remove = anchors.len() > min_points;
    for (idx, a) in anchors.iter_mut().enumerate() {
        let mut dx = u.meters_to_display_len(a.pos_x);
        let mut dy = u.meters_to_display_len(a.pos_y);
        let is_curve = a.point_type != PointType::Corner;
        ui.horizontal(|ui| {
            ui.label(format!("#{idx}"));
            if ui
                .add(
                    egui::DragValue::new(&mut dx)
                        .speed(0.1)
                        .fixed_decimals(2)
                        .prefix("X:")
                        .suffix(len_u),
                )
                .changed()
            {
                let nx = u.display_len_to_meters(dx).clamp(0.0, plan_w);
                let delta = nx - a.pos_x;
                a.pos_x = nx;
                if let (Some(ref mut ix), Some(ref mut ox)) = (&mut a.handle_in_x, &mut a.handle_out_x) {
                    *ix += delta;
                    *ox += delta;
                }
                changed = true;
            }
            if ui
                .add(
                    egui::DragValue::new(&mut dy)
                        .speed(0.1)
                        .fixed_decimals(2)
                        .prefix("Y:")
                        .suffix(len_u),
                )
                .changed()
            {
                let ny = u.display_len_to_meters(dy).clamp(0.0, plan_h);
                let delta = ny - a.pos_y;
                a.pos_y = ny;
                if let (Some(ref mut iy), Some(ref mut oy)) = (&mut a.handle_in_y, &mut a.handle_out_y) {
                    *iy += delta;
                    *oy += delta;
                }
                changed = true;
            }
            if ui
                .small_button(if is_curve { "⌒" } else { "∟" })
                .on_hover_text(if is_curve { s.ctx_to_corner } else { s.ctx_to_curve })
                .clicked()
            {
                toggle_curve_idx = Some(idx);
            }
            if can_remove && ui.small_button("×").clicked() {
                remove_idx = Some(idx);
            }
        });
    }
    if let Some(idx) = toggle_curve_idx {
        let n = anchors.len();
        let prev_idx = if idx == 0 { n - 1 } else { idx - 1 };
        let next_idx = (idx + 1) % n;
        let tx = (anchors[next_idx].pos_x - anchors[prev_idx].pos_x) * 0.2;
        let ty = (anchors[next_idx].pos_y - anchors[prev_idx].pos_y) * 0.2;
        let a = &mut anchors[idx];
        if a.point_type == PointType::Corner {
            a.point_type = PointType::Smooth;
            a.handle_in_x = Some(a.pos_x - tx);
            a.handle_in_y = Some(a.pos_y - ty);
            a.handle_out_x = Some(a.pos_x + tx);
            a.handle_out_y = Some(a.pos_y + ty);
        } else {
            a.point_type = PointType::Corner;
            a.handle_in_x = None;
            a.handle_in_y = None;
            a.handle_out_x = None;
            a.handle_out_y = None;
        }
        changed = true;
    }
    if let Some(idx) = remove_idx {
        anchors.remove(idx);
        changed = true;
    }
    changed
}

fn draw_floor_finish_simple(
    ui: &mut egui::Ui,
    s: &crate::i18n::Strings,
    id_prefix: &str,
    texture: &mut SurfaceTexture,
    color: &mut [u8; 3],
) -> bool {
    let mut changed = false;
    let tex_label = |t: SurfaceTexture| -> &'static str {
        match t {
            SurfaceTexture::Smooth => s.tex_smooth,
            SurfaceTexture::Plaster => s.tex_plaster,
            SurfaceTexture::Brick => s.tex_brick,
            SurfaceTexture::WoodPlanks => s.tex_wood,
            SurfaceTexture::Tile => s.tex_tile,
            SurfaceTexture::Concrete => s.tex_concrete,
        }
    };
    ui.horizontal(|ui| {
        ui.label(format!("{}:", s.fin_texture));
        egui::ComboBox::from_id_salt(format!("floor_tex_{id_prefix}"))
            .selected_text(tex_label(*texture))
            .show_ui(ui, |ui| {
                for tex in [
                    SurfaceTexture::WoodPlanks,
                    SurfaceTexture::Tile,
                    SurfaceTexture::Concrete,
                    SurfaceTexture::Smooth,
                    SurfaceTexture::Plaster,
                    SurfaceTexture::Brick,
                ] {
                    changed |= ui
                        .selectable_value(texture, tex, tex_label(tex))
                        .changed();
                }
            });
    });
    ui.horizontal(|ui| {
        ui.label(format!("{}:", s.fin_color_1));
        changed |= ui.color_edit_button_srgb(color).changed();
    });
    changed
}

fn draw_inspector(ui: &mut egui::Ui, editor: &mut EditorState) {
    let s = tr(editor.lang);
    draw_navigator_overview(ui, editor);
    ui.separator();
    draw_scene_tree(ui, editor);

    if let Some(sig) = editor.selected_room_sig.clone() {
        let mut r_name = editor
            .project
            .room_names
            .get(&sig)
            .cloned()
            .unwrap_or_default();
        ui.separator();
        ui.heading("Room");
        ui.horizontal(|ui| {
            ui.label(format!("{}:", s.object_name));
            if ui.text_edit_singleline(&mut r_name).changed() {
                editor.execute_cmd(ProjectCommand::RenameRoom {
                    signature: sig.clone(),
                    name: r_name,
                });
            }
        });
        let mut floor_finish = editor
            .project
            .room_finishes
            .get(&sig)
            .cloned()
            .unwrap_or_else(SurfaceFinish::default_floor);
        ui.label(egui::RichText::new(s.fin_floor).strong());
        if draw_floor_finish_simple(
            ui,
            s,
            "room_floor",
            &mut floor_finish.texture,
            &mut floor_finish.primary_color,
        ) {
            floor_finish.paint_style = PaintStyle::Solid;
            editor.execute_cmd(ProjectCommand::UpdateRoomFinish {
                signature: sig.clone(),
                finish: floor_finish,
            });
        }
        let mut room_ha = editor.project.room_ha_bindings.get(&sig).cloned();
        if ha_entity_picker(ui, "room_ha_bind", editor, &mut room_ha) {
            if let Some(eid) = room_ha {
                editor.project.room_ha_bindings.insert(sig, eid);
            } else {
                editor.project.room_ha_bindings.remove(&sig);
            }
        }
    }

    if let Some(zid) = editor.selected_floor_zone_id.clone() {
        if let Some(mut zone) = editor.project.floor_zones.iter().find(|z| z.id == zid).cloned() {
            ui.separator();
            ui.heading(s.floor_zone_title);
            let mut z_changed = false;
            ui.horizontal(|ui| {
                ui.label(format!("{}:", s.object_name));
                z_changed |= ui.text_edit_singleline(&mut zone.name).changed();
            });
            z_changed |= draw_floor_finish_simple(
                ui,
                s,
                &format!("fzone_{zid}"),
                &mut zone.texture,
                &mut zone.color,
            );
            let u = editor.unit_system;
            let len_u = u.len_suffix();
            let mut remove_idx: Option<usize> = None;
            let mut toggle_curve_idx: Option<usize> = None;
            let can_remove = zone.anchors.len() > 3;
            for (idx, a) in zone.anchors.iter_mut().enumerate() {
                let mut dx = u.meters_to_display_len(a.pos_x);
                let mut dy = u.meters_to_display_len(a.pos_y);
                let is_curve = a.point_type != PointType::Corner;
                ui.horizontal(|ui| {
                    ui.label(format!("#{idx}"));
                    if ui.add(egui::DragValue::new(&mut dx).speed(0.1).fixed_decimals(2).prefix("X:").suffix(len_u)).changed() {
                        let nx = u.display_len_to_meters(dx).clamp(0.0, editor.plan_width);
                        let delta = nx - a.pos_x;
                        a.pos_x = nx;
                        if let Some(ref mut ix) = a.handle_in_x { *ix += delta; }
                        if let Some(ref mut ox) = a.handle_out_x { *ox += delta; }
                        z_changed = true;
                    }
                    if ui.add(egui::DragValue::new(&mut dy).speed(0.1).fixed_decimals(2).prefix("Y:").suffix(len_u)).changed() {
                        let ny = u.display_len_to_meters(dy).clamp(0.0, editor.plan_height);
                        let delta = ny - a.pos_y;
                        a.pos_y = ny;
                        if let Some(ref mut iy) = a.handle_in_y { *iy += delta; }
                        if let Some(ref mut oy) = a.handle_out_y { *oy += delta; }
                        z_changed = true;
                    }
                    if ui
                        .small_button(if is_curve { "⌒" } else { "∟" })
                        .on_hover_text(if is_curve { s.ctx_to_corner } else { s.ctx_to_curve })
                        .clicked()
                    {
                        toggle_curve_idx = Some(idx);
                    }
                    if can_remove && ui.small_button("×").clicked() {
                        remove_idx = Some(idx);
                    }
                });
            }
            if let Some(idx) = toggle_curve_idx {
                let n = zone.anchors.len();
                let prev = &zone.anchors[(idx + n - 1) % n];
                let next = &zone.anchors[(idx + 1) % n];
                let tx = (next.pos_x - prev.pos_x) * 0.2;
                let ty = (next.pos_y - prev.pos_y) * 0.2;
                let a = &mut zone.anchors[idx];
                if a.point_type == PointType::Corner {
                    a.point_type = PointType::Smooth;
                    a.handle_in_x = Some(a.pos_x - tx);
                    a.handle_in_y = Some(a.pos_y - ty);
                    a.handle_out_x = Some(a.pos_x + tx);
                    a.handle_out_y = Some(a.pos_y + ty);
                } else {
                    a.point_type = PointType::Corner;
                    a.handle_in_x = None;
                    a.handle_in_y = None;
                    a.handle_out_x = None;
                    a.handle_out_y = None;
                }
                z_changed = true;
            }
            if let Some(idx) = remove_idx {
                zone.anchors.remove(idx);
                z_changed = true;
            }
            if z_changed {
                editor.execute_cmd(ProjectCommand::UpdateFloorZone(zone));
            }
            if ui.button(s.delete_floor_zone).clicked() {
                editor.execute_cmd(ProjectCommand::RemoveFloorZone { zone_id: zid });
                editor.selected_floor_zone_id = None;
            }
        }
    }

    if let Some(aid) = editor.selected_exterior_area_id.clone() {
        if let Some(mut area) = editor.project.exterior_areas.iter().find(|a| a.id == aid).cloned() {
            ui.separator();
            ui.heading(s.ext_area_title);
            let mut a_changed = false;
            ui.horizontal(|ui| {
                ui.label(format!("{}:", s.object_name));
                a_changed |= ui.text_edit_singleline(&mut area.name).changed();
            });
            a_changed |= draw_exterior_material_editor(
                ui,
                s,
                &format!("exta_{aid}"),
                &mut area.material,
                &mut area.color,
            );
            ui.horizontal(|ui| {
                ui.label(format!("{}:", s.ext_elev));
                a_changed |= ui
                    .add(
                        egui::DragValue::new(&mut area.elevation_offset_m)
                            .speed(0.01)
                            .range(0.01..=1.5)
                            .fixed_decimals(2)
                            .suffix(" m"),
                    )
                    .changed();
            });
            a_changed |= draw_poly_anchors_editor(
                ui,
                s,
                editor.unit_system,
                editor.plan_width,
                editor.plan_height,
                &mut area.anchors,
                3,
            );
            if a_changed {
                editor.execute_cmd(ProjectCommand::UpdateExteriorArea(area));
            }
            if ui.button(s.delete_ext_area).clicked() {
                editor.execute_cmd(ProjectCommand::RemoveExteriorArea { area_id: aid });
                editor.selected_exterior_area_id = None;
            }
        }
    }

    if let Some(pid) = editor.selected_pathway_id.clone() {
        if let Some(mut path) = editor.project.pathways.iter().find(|p| p.id == pid).cloned() {
            ui.separator();
            ui.heading(s.pathway_title);
            let mut p_changed = false;
            ui.horizontal(|ui| {
                ui.label(format!("{}:", s.object_name));
                p_changed |= ui.text_edit_singleline(&mut path.name).changed();
            });
            p_changed |= draw_exterior_material_editor(
                ui,
                s,
                &format!("path_{pid}"),
                &mut path.material,
                &mut path.color,
            );
            let u = editor.unit_system;
            let len_u = u.len_suffix();
            let mut disp_w = u.meters_to_display_len(path.width);
            ui.horizontal(|ui| {
                ui.label(format!("{}:", s.opening_width));
                if ui
                    .add(
                        egui::DragValue::new(&mut disp_w)
                            .speed(0.05)
                            .range(0.3..=25.0)
                            .fixed_decimals(2)
                            .suffix(len_u),
                    )
                    .changed()
                {
                    path.width = u.display_len_to_meters(disp_w);
                    p_changed = true;
                }
            });
            p_changed |= draw_poly_anchors_editor(
                ui,
                s,
                u,
                editor.plan_width,
                editor.plan_height,
                &mut path.anchors,
                2,
            );
            if p_changed {
                editor.execute_cmd(ProjectCommand::UpdatePathway(path));
            }
            if ui.button(s.delete_pathway).clicked() {
                editor.execute_cmd(ProjectCommand::RemovePathway { path_id: pid });
                editor.selected_pathway_id = None;
            }
        }
    }

    if let Some(sel_id) = editor.selected_wall_id.clone() {
        if let Some(wall) = editor.project.walls.iter().find(|w| w.id == sel_id).cloned() {
            ui.separator();
            let display = if wall.name.is_empty() { &wall.id } else { &wall.name };
            ui.heading(display);

            let mut w_name = wall.name.clone();
            ui.horizontal(|ui| {
                ui.label(format!("{}:", s.object_name));
                if ui.text_edit_singleline(&mut w_name).changed() {
                    editor.execute_cmd(ProjectCommand::RenameWall {
                        wall_id: wall.id.clone(),
                        name: w_name,
                    });
                }
            });

            let mut thickness = wall.thickness;
            let mut start_h = wall.start_height;
            let mut end_h = wall.end_height;
            let mut props_changed = false;
            let unit_sys = editor.unit_system;
            let len_u = unit_sys.len_suffix();

            ui.horizontal(|ui| {
                ui.label(format!("{}:", s.thickness));
                match unit_sys {
                    UnitSystem::Metric => {
                        let mut thick_cm = thickness * 100.0;
                        if ui
                            .add(egui::DragValue::new(&mut thick_cm).speed(0.5).range(5.0..=100.0).fixed_decimals(1).suffix(" cm"))
                            .changed()
                        {
                            thickness = thick_cm / 100.0;
                            props_changed = true;
                        }
                    }
                    UnitSystem::Imperial => {
                        let mut thick_in = UnitSystem::meters_to_inches(thickness);
                        if ui
                            .add(egui::DragValue::new(&mut thick_in).speed(0.25).range(2.0..=40.0).fixed_decimals(1).suffix(" in"))
                            .changed()
                        {
                            thickness = UnitSystem::inches_to_meters(thick_in);
                            props_changed = true;
                        }
                    }
                }
            });
            ui.horizontal(|ui| {
                ui.label(format!("{}:", s.height));
                let mut disp_h = unit_sys.meters_to_display_len(start_h);
                let (min_h, max_h) = match unit_sys {
                    UnitSystem::Metric => (0.5_f64, 8.0_f64),
                    UnitSystem::Imperial => (1.5_f64, 26.0_f64),
                };
                if ui
                    .add(egui::DragValue::new(&mut disp_h).speed(0.1).range(min_h..=max_h).fixed_decimals(2).suffix(len_u))
                    .changed()
                {
                    start_h = unit_sys.display_len_to_meters(disp_h);
                    end_h = start_h;
                    props_changed = true;
                }
            });

            if props_changed {
                editor.execute_cmd(ProjectCommand::UpdateWallProperties {
                    wall_id: wall.id.clone(),
                    thickness,
                    start_height: start_h,
                    end_height: end_h,
                    is_closed_loop: wall.is_closed_loop,
                });
            }

            let mut side_a = wall.side_a_finish.clone();
            let mut side_b = wall.side_b_finish.clone();
            let mut finish_changed = false;
            finish_changed |= draw_surface_finish_editor(
                ui,
                s,
                &format!("wall_{}_a", wall.id),
                s.fin_side_a,
                &mut side_a,
                unit_sys,
            );
            finish_changed |= draw_surface_finish_editor(
                ui,
                s,
                &format!("wall_{}_b", wall.id),
                s.fin_side_b,
                &mut side_b,
                unit_sys,
            );
            if ui.button(s.fin_swap_sides).clicked() {
                std::mem::swap(&mut side_a, &mut side_b);
                finish_changed = true;
            }
            if finish_changed {
                editor.execute_cmd(ProjectCommand::UpdateWallFinish {
                    wall_id: wall.id.clone(),
                    side_a,
                    side_b,
                });
            }

            let mut anchor_update: Option<(usize, WallAnchorPoint)> = None;
            for (idx, a) in wall.anchors.iter().enumerate() {
                let mut edited = a.clone();
                let mut changed = false;
                let is_anchor_selected = editor.selected_anchor_index == Some(idx);

                ui.horizontal(|ui| {
                    if ui.selectable_label(is_anchor_selected, format!("#{idx}")).clicked() {
                        editor.selected_anchor_index = Some(idx);
                    }
                    let old_x = edited.pos_x;
                    let old_y = edited.pos_y;
                    changed |= ui
                        .add(
                            egui::DragValue::new(&mut edited.pos_x)
                                .speed(0.01)
                                .range(0.0..=editor.plan_width)
                                .fixed_decimals(2)
                                .prefix("X:"),
                        )
                        .changed();
                    changed |= ui
                        .add(
                            egui::DragValue::new(&mut edited.pos_y)
                                .speed(0.01)
                                .range(0.0..=editor.plan_height)
                                .fixed_decimals(2)
                                .prefix("Y:"),
                        )
                        .changed();
                    let dx = edited.pos_x - old_x;
                    let dy = edited.pos_y - old_y;
                    if dx.abs() > 1e-9 || dy.abs() > 1e-9 {
                        if let Some(ref mut ix) = edited.handle_in_x {
                            *ix += dx;
                        }
                        if let Some(ref mut iy) = edited.handle_in_y {
                            *iy += dy;
                        }
                        if let Some(ref mut ox) = edited.handle_out_x {
                            *ox += dx;
                        }
                        if let Some(ref mut oy) = edited.handle_out_y {
                            *oy += dy;
                        }
                    }
                    let is_smooth = edited.point_type != PointType::Corner;
                    if ui.button(if is_smooth { s.curve } else { s.corner }).clicked() {
                        if is_smooth {
                            edited.point_type = PointType::Corner;
                            edited.handle_in_x = None;
                            edited.handle_in_y = None;
                            edited.handle_out_x = None;
                            edited.handle_out_y = None;
                        } else {
                            enable_curve_handles(&wall, idx, &mut edited);
                        }
                        changed = true;
                    }
                });
                if changed {
                    editor.selected_anchor_index = Some(idx);
                    anchor_update = Some((idx, edited));
                }
            }
            if let Some((idx, anchor)) = anchor_update {
                let orig = &wall.anchors[idx];
                let moved = (anchor.pos_x - orig.pos_x).abs() > 1e-9
                    || (anchor.pos_y - orig.pos_y).abs() > 1e-9;
                let linked = if moved {
                    collect_linked_anchors(editor, &wall.id, idx, orig.pos_x, orig.pos_y)
                } else {
                    Vec::new()
                };
                if linked.is_empty() {
                    editor.execute_cmd(ProjectCommand::UpdateWallAnchor {
                        wall_id: wall.id,
                        anchor_index: idx,
                        anchor,
                    });
                } else {
                    let new_x = anchor.pos_x;
                    let new_y = anchor.pos_y;
                    let mut cmds = vec![ProjectCommand::UpdateWallAnchor {
                        wall_id: wall.id,
                        anchor_index: idx,
                        anchor,
                    }];
                    for (lwid, lidx, mut la) in linked {
                        shift_anchor(&mut la, new_x, new_y);
                        cmds.push(ProjectCommand::UpdateWallAnchor {
                            wall_id: lwid,
                            anchor_index: lidx,
                            anchor: la,
                        });
                    }
                    editor.execute_cmd(ProjectCommand::Batch(cmds));
                }
            }
        }
    }

    if let Some(op_id) = editor.selected_opening_id.clone() {
        if let Some(op) = editor.project.openings.iter().find(|o| o.id == op_id).cloned() {
            ui.separator();
            let kind_label = match op.opening_type {
                OpeningType::Door => s.opening_door,
                OpeningType::Window => s.opening_window,
                OpeningType::Cutout => "Cutout",
            };
            let title = if op.name.is_empty() { &op.id } else { &op.name };
            ui.heading(format!("{kind_label}: {title}"));

            let mut edited = op.clone();
            let mut changed = false;
            ui.horizontal(|ui| {
                ui.label(format!("{}:", s.object_name));
                changed |= ui.text_edit_singleline(&mut edited.name).changed();
            });
            let unit_sys = editor.unit_system;
            let len_u = unit_sys.len_suffix();
            ui.horizontal(|ui| {
                ui.label(format!("{}:", s.opening_width));
                let mut disp_w = unit_sys.meters_to_display_len(edited.width);
                let (min_w, max_w) = match unit_sys {
                    UnitSystem::Metric => (0.3_f64, 4.0_f64),
                    UnitSystem::Imperial => (1.0_f64, 13.0_f64),
                };
                if ui
                    .add(egui::DragValue::new(&mut disp_w).speed(0.05).range(min_w..=max_w).fixed_decimals(2).suffix(len_u))
                    .changed()
                {
                    edited.width = unit_sys.display_len_to_meters(disp_w);
                    changed = true;
                }
            });
            ui.horizontal(|ui| {
                ui.label(format!("{}:", s.height));
                let mut disp_h = unit_sys.meters_to_display_len(edited.height);
                let (min_h, max_h) = match unit_sys {
                    UnitSystem::Metric => (0.3_f64, 3.5_f64),
                    UnitSystem::Imperial => (1.0_f64, 11.5_f64),
                };
                if ui
                    .add(egui::DragValue::new(&mut disp_h).speed(0.05).range(min_h..=max_h).fixed_decimals(2).suffix(len_u))
                    .changed()
                {
                    edited.height = unit_sys.display_len_to_meters(disp_h);
                    changed = true;
                }
            });
            ui.horizontal(|ui| {
                ui.label(format!("{}:", s.opening_elevation));
                let mut disp_e = unit_sys.meters_to_display_len(edited.elevation);
                let max_e = match unit_sys {
                    UnitSystem::Metric => 2.5_f64,
                    UnitSystem::Imperial => 8.5_f64,
                };
                if ui
                    .add(egui::DragValue::new(&mut disp_e).speed(0.05).range(0.0..=max_e).fixed_decimals(2).suffix(len_u))
                    .changed()
                {
                    edited.elevation = unit_sys.display_len_to_meters(disp_e);
                    changed = true;
                }
            });
            ui.horizontal(|ui| {
                ui.label(format!("{}:", s.opening_pos));
                changed |= ui
                    .add(egui::DragValue::new(&mut edited.segment_t).speed(0.01).range(0.05..=0.95))
                    .changed();
            });
            if edited.opening_type == OpeningType::Door {
                ui.horizontal(|ui| {
                    if ui.button(s.opening_flip_side).clicked() {
                        edited.swing_flip_side = !edited.swing_flip_side;
                        changed = true;
                    }
                    if ui.button(s.opening_flip_hinge).clicked() {
                        edited.swing_flip_hinge = !edited.swing_flip_hinge;
                        changed = true;
                    }
                });
            }
            changed |= ha_entity_picker(ui, "opening_ha_bind", editor, &mut edited.ha_entity_id);
            if changed {
                editor.execute_cmd(ProjectCommand::UpdateOpening(edited));
            }
            if ui.button(s.ctx_delete_opening).clicked() {
                editor.execute_cmd(ProjectCommand::RemoveOpening { opening_id: op_id });
            }
        }
    }

    if let Some(fid) = editor.selected_furniture_id.clone() {
        if let Some(mut item) = editor.project.furniture.iter().find(|f| f.id == fid).cloned() {
            ui.separator();
            ui.heading(&item.name);
            let mut changed = false;
            ui.horizontal(|ui| {
                ui.label(format!("{}:", s.object_name));
                changed |= ui.text_edit_singleline(&mut item.name).changed();
            });
            let u = editor.unit_system;
            let len_u = u.len_suffix();
            let mut dx = u.meters_to_display_len(item.transform.pos_x);
            let mut dy = u.meters_to_display_len(item.transform.pos_y);
            let mut dz = u.meters_to_display_len(item.transform.pos_z);
            ui.horizontal(|ui| {
                ui.label("X:");
                if ui.add(egui::DragValue::new(&mut dx).speed(0.05).fixed_decimals(2).suffix(len_u)).changed() {
                    item.transform.pos_x = u.display_len_to_meters(dx).clamp(0.0, editor.plan_width);
                    changed = true;
                }
                ui.label("Z:");
                if ui.add(egui::DragValue::new(&mut dz).speed(0.05).fixed_decimals(2).suffix(len_u)).changed() {
                    item.transform.pos_z = u.display_len_to_meters(dz).clamp(0.0, editor.plan_height);
                    changed = true;
                }
            });
            ui.horizontal(|ui| {
                ui.label(format!("{}:", s.opening_elevation));
                if ui.add(egui::DragValue::new(&mut dy).speed(0.05).range(0.0..=5.0).fixed_decimals(2).suffix(len_u)).changed() {
                    item.transform.pos_y = u.display_len_to_meters(dy);
                    changed = true;
                }
            });
            let mut deg = item.transform.rot_y.to_degrees();
            ui.horizontal(|ui| {
                ui.label(format!("{}:", s.furn_rotation));
                if ui.add(egui::DragValue::new(&mut deg).speed(1.0).range(-360.0..=360.0).fixed_decimals(1).suffix("°")).changed() {
                    item.transform.rot_y = deg.to_radians();
                    changed = true;
                }
            });
            ui.horizontal(|ui| {
                ui.label(format!("{}:", s.furn_scale));
                changed |= ui.add(egui::DragValue::new(&mut item.transform.scale_x).speed(0.05).range(0.2..=5.0).fixed_decimals(2).prefix("X:")).changed();
                changed |= ui.add(egui::DragValue::new(&mut item.transform.scale_y).speed(0.05).range(0.2..=5.0).fixed_decimals(2).prefix("Y:")).changed();
                changed |= ui.add(egui::DragValue::new(&mut item.transform.scale_z).speed(0.05).range(0.2..=5.0).fixed_decimals(2).prefix("Z:")).changed();
            });
            changed |= ha_entity_picker(ui, "furn_ha_bind", editor, &mut item.ha_binding_json);
            if changed {
                editor.execute_cmd(ProjectCommand::UpdateFurniture(item));
            }
            if ui.button(s.furn_delete).clicked() {
                editor.execute_cmd(ProjectCommand::RemoveFurniture { item_id: fid });
                editor.selected_furniture_id = None;
            }
        }
    }

    if let Some(sid) = editor.selected_staircase_id.clone() {
        if let Some(mut st) = editor.project.staircases.iter().find(|s| s.id == sid).cloned() {
            ui.separator();
            ui.heading(s.stair_title);
            let mut changed = false;
            ui.horizontal(|ui| {
                ui.label(format!("{}:", s.object_name));
                changed |= ui.text_edit_singleline(&mut st.name).changed();
            });
            let style_label = |ty: StairStyle| -> &'static str {
                match ty {
                    StairStyle::Straight => s.stair_straight,
                    StairStyle::LShaped => s.stair_l,
                    StairStyle::UShaped => s.stair_u,
                    StairStyle::Spiral => s.stair_spiral,
                }
            };
            ui.horizontal(|ui| {
                ui.label(format!("{}:", s.stair_style));
                egui::ComboBox::from_id_salt(format!("stair_style_{sid}"))
                    .selected_text(style_label(st.style))
                    .show_ui(ui, |ui| {
                        for ty in [
                            StairStyle::Straight,
                            StairStyle::LShaped,
                            StairStyle::UShaped,
                            StairStyle::Spiral,
                        ] {
                            changed |= ui.selectable_value(&mut st.style, ty, style_label(ty)).changed();
                        }
                    });
            });
            let u = editor.unit_system;
            let len_u = u.len_suffix();
            let mut dx = u.meters_to_display_len(st.pos_x);
            let mut dz = u.meters_to_display_len(st.pos_z);
            let mut dw = u.meters_to_display_len(st.width);
            let mut dr = u.meters_to_display_len(st.total_rise);
            let mut dt = u.meters_to_display_len(st.tread_depth);
            ui.horizontal(|ui| {
                ui.label("X:");
                if ui.add(egui::DragValue::new(&mut dx).speed(0.05).fixed_decimals(2).suffix(len_u)).changed() {
                    st.pos_x = u.display_len_to_meters(dx).clamp(0.0, editor.plan_width);
                    changed = true;
                }
                ui.label("Z:");
                if ui.add(egui::DragValue::new(&mut dz).speed(0.05).fixed_decimals(2).suffix(len_u)).changed() {
                    st.pos_z = u.display_len_to_meters(dz).clamp(0.0, editor.plan_height);
                    changed = true;
                }
            });
            let mut deg = st.rot_y.to_degrees();
            ui.horizontal(|ui| {
                ui.label(format!("{}:", s.furn_rotation));
                if ui.add(egui::DragValue::new(&mut deg).speed(1.0).range(-360.0..=360.0).fixed_decimals(1).suffix("°")).changed() {
                    st.rot_y = deg.to_radians();
                    changed = true;
                }
            });
            ui.horizontal(|ui| {
                ui.label(format!("{}:", s.opening_width));
                if ui.add(egui::DragValue::new(&mut dw).speed(0.05).range(0.5..=4.0).fixed_decimals(2).suffix(len_u)).changed() {
                    st.width = u.display_len_to_meters(dw);
                    changed = true;
                }
            });
            ui.horizontal(|ui| {
                ui.label(format!("{}:", s.stair_steps));
                changed |= ui.add(egui::DragValue::new(&mut st.step_count).range(3..=40)).changed();
            });
            ui.horizontal(|ui| {
                ui.label(format!("{}:", s.stair_tread));
                if ui.add(egui::DragValue::new(&mut dt).speed(0.01).range(0.15..=1.5).fixed_decimals(2).suffix(len_u)).changed() {
                    st.tread_depth = u.display_len_to_meters(dt);
                    changed = true;
                }
            });
            ui.horizontal(|ui| {
                ui.label(format!("{}:", s.stair_rise));
                if ui.add(egui::DragValue::new(&mut dr).speed(0.05).range(0.5..=12.0).fixed_decimals(2).suffix(len_u)).changed() {
                    st.total_rise = u.display_len_to_meters(dr);
                    changed = true;
                }
            });
            ui.horizontal(|ui| {
                changed |= ui.checkbox(&mut st.has_railing, s.stair_railing).changed();
                if st.style != StairStyle::Straight {
                    changed |= ui.checkbox(&mut st.flip_turn, s.stair_flip).changed();
                }
            });
            if changed {
                editor.execute_cmd(ProjectCommand::UpdateStaircase(st));
            }
            if ui.button(s.stair_delete).clicked() {
                editor.execute_cmd(ProjectCommand::RemoveStaircase { stair_id: sid });
                editor.selected_staircase_id = None;
            }
        }
    }

    if let Some(shid) = editor.selected_shape_id.clone() {
        if let Some(mut sh) = editor.project.shapes.iter().find(|s| s.id == shid).cloned() {
            ui.separator();
            ui.heading(s.shape_title);
            let mut changed = false;
            ui.horizontal(|ui| {
                ui.label(format!("{}:", s.object_name));
                changed |= ui.text_edit_singleline(&mut sh.name).changed();
            });
            let kind_label = |k: ShapeKind| -> &'static str {
                match k {
                    ShapeKind::Box => s.shape_box,
                    ShapeKind::Cylinder => s.shape_cylinder,
                    ShapeKind::Prism => s.shape_prism,
                    ShapeKind::Cone => s.shape_cone,
                }
            };
            ui.horizontal(|ui| {
                ui.label(format!("{}:", s.shape_kind));
                egui::ComboBox::from_id_salt(format!("shape_kind_{shid}"))
                    .selected_text(kind_label(sh.kind))
                    .show_ui(ui, |ui| {
                        for k in [
                            ShapeKind::Box,
                            ShapeKind::Cylinder,
                            ShapeKind::Prism,
                            ShapeKind::Cone,
                        ] {
                            changed |= ui.selectable_value(&mut sh.kind, k, kind_label(k)).changed();
                        }
                    });
            });
            changed |= draw_floor_finish_simple(
                ui,
                s,
                &format!("shape_fin_{shid}"),
                &mut sh.texture,
                &mut sh.color,
            );
            let u = editor.unit_system;
            let len_u = u.len_suffix();
            let mut dx = u.meters_to_display_len(sh.pos_x);
            let mut dy = u.meters_to_display_len(sh.pos_y);
            let mut dz = u.meters_to_display_len(sh.pos_z);
            let mut dw = u.meters_to_display_len(sh.width);
            let mut dh = u.meters_to_display_len(sh.height);
            let mut dd = u.meters_to_display_len(sh.depth);
            ui.horizontal(|ui| {
                ui.label("X:");
                if ui.add(egui::DragValue::new(&mut dx).speed(0.05).fixed_decimals(2).suffix(len_u)).changed() {
                    sh.pos_x = u.display_len_to_meters(dx).clamp(0.0, editor.plan_width);
                    changed = true;
                }
                ui.label("Z:");
                if ui.add(egui::DragValue::new(&mut dz).speed(0.05).fixed_decimals(2).suffix(len_u)).changed() {
                    sh.pos_z = u.display_len_to_meters(dz).clamp(0.0, editor.plan_height);
                    changed = true;
                }
            });
            ui.horizontal(|ui| {
                ui.label(format!("{}:", s.opening_elevation));
                if ui.add(egui::DragValue::new(&mut dy).speed(0.05).range(0.0..=10.0).fixed_decimals(2).suffix(len_u)).changed() {
                    sh.pos_y = u.display_len_to_meters(dy);
                    changed = true;
                }
                let mut deg = sh.rot_y.to_degrees();
                ui.label("°:");
                if ui.add(egui::DragValue::new(&mut deg).speed(1.0).range(-360.0..=360.0).fixed_decimals(1).suffix("°")).changed() {
                    sh.rot_y = deg.to_radians();
                    changed = true;
                }
            });
            ui.horizontal(|ui| {
                ui.label("W:");
                if ui.add(egui::DragValue::new(&mut dw).speed(0.05).range(0.05..=30.0).fixed_decimals(2).suffix(len_u)).changed() {
                    sh.width = u.display_len_to_meters(dw);
                    changed = true;
                }
                ui.label("H:");
                if ui.add(egui::DragValue::new(&mut dh).speed(0.05).range(0.05..=30.0).fixed_decimals(2).suffix(len_u)).changed() {
                    sh.height = u.display_len_to_meters(dh);
                    changed = true;
                }
                if sh.kind == ShapeKind::Box {
                    ui.label("D:");
                    if ui.add(egui::DragValue::new(&mut dd).speed(0.05).range(0.05..=30.0).fixed_decimals(2).suffix(len_u)).changed() {
                        sh.depth = u.display_len_to_meters(dd);
                        changed = true;
                    }
                }
            });
            if sh.kind == ShapeKind::Prism {
                ui.horizontal(|ui| {
                    ui.label(format!("{}:", s.shape_sides));
                    changed |= ui.add(egui::DragValue::new(&mut sh.sides).range(3..=24)).changed();
                });
            }
            if changed {
                editor.execute_cmd(ProjectCommand::UpdateShape(sh));
            }
            if ui.button(s.shape_delete).clicked() {
                editor.execute_cmd(ProjectCommand::RemoveShape { shape_id: shid });
                editor.selected_shape_id = None;
            }
        }
    }
}

fn draw_scene_tree(ui: &mut egui::Ui, editor: &mut EditorState) {
    let s = tr(editor.lang);
    ui.heading(s.scene_tree);

    let level_walls: Vec<Wall> = editor
        .project
        .walls
        .iter()
        .filter(|w| w.level_id == editor.active_level_id)
        .cloned()
        .collect();
    let level_height = editor
        .project
        .levels
        .iter()
        .find(|l| l.id == editor.active_level_id)
        .map(|l| l.height)
        .unwrap_or(2.6);
    let rooms = detect_rooms(&level_walls, level_height);

    let mut assigned_wall_ids: Vec<String> = Vec::new();
    let mut remove_wall_id: Option<String> = None;

    egui::ScrollArea::vertical()
        .id_salt("scene_tree_scroll")
        .max_height(210.0)
        .auto_shrink([false, false])
        .show(ui, |ui| {
            ui.set_min_width(ui.available_width());
            for (r_idx, room) in rooms.iter().enumerate() {
                let sig = room_signature(&room.polygon);
                let default_name = match editor.lang {
                    Lang::De => format!("Raum {}", r_idx + 1),
                    Lang::En => format!("Room {}", r_idx + 1),
                };
                let r_name = editor
                    .project
                    .room_names
                    .get(&sig)
                    .filter(|n| !n.is_empty())
                    .cloned()
                    .unwrap_or(default_name);
                let is_room_sel = editor.selected_room_sig.as_deref() == Some(&sig);

                let area_disp = editor.unit_system.sqm_to_display_area(room.area_sqm);
                let area_u = editor.unit_system.area_suffix();
                egui::CollapsingHeader::new(format!("{r_name} ({area_disp:.1}{area_u})"))
                    .id_salt(format!("tree_room_{sig}"))
                    .default_open(true)
                    .show(ui, |ui| {
                        if ui.selectable_label(is_room_sel, format!("★ {r_name}")).clicked() {
                            editor.selected_room_sig = Some(sig.clone());
                            editor.selected_wall_id = None;
                            editor.selected_opening_id = None;
                            editor.selected_anchor_index = None;
                        }

                        let room_walls: Vec<&Wall> = level_walls
                            .iter()
                            .filter(|w| wall_borders_room(w, &room.polygon))
                            .collect();
                        for w in &room_walls {
                            if !assigned_wall_ids.contains(&w.id) {
                                assigned_wall_ids.push(w.id.clone());
                            }
                        }

                        egui::CollapsingHeader::new(format!("{} ({})", s.walls, room_walls.len()))
                            .id_salt(format!("tree_walls_{sig}"))
                            .default_open(true)
                            .show(ui, |ui| {
                                for w in &room_walls {
                                    let sel = editor.selected_wall_id.as_deref() == Some(&w.id);
                                    let label = if w.name.is_empty() { &w.id } else { &w.name };
                                    ui.horizontal(|ui| {
                                        if ui.selectable_label(sel, label).clicked() {
                                            editor.selected_wall_id = Some(w.id.clone());
                                            editor.selected_opening_id = None;
                                            editor.selected_room_sig = None;
                                            editor.dirty_3d = true;
                                        }
                                        if ui.small_button("X").clicked() {
                                            remove_wall_id = Some(w.id.clone());
                                        }
                                    });
                                }
                            });

                        let room_openings: Vec<_> = editor
                            .project
                            .openings
                            .iter()
                            .filter(|o| room_walls.iter().any(|w| w.id == o.wall_id))
                            .cloned()
                            .collect();
                        egui::CollapsingHeader::new(format!("{} ({})", s.openings, room_openings.len()))
                            .id_salt(format!("tree_openings_{sig}"))
                            .default_open(true)
                            .show(ui, |ui| {
                                for op in &room_openings {
                                    let sel = editor.selected_opening_id.as_deref() == Some(&op.id);
                                    let label = if op.name.is_empty() { &op.id } else { &op.name };
                                    if ui.selectable_label(sel, label).clicked() {
                                        editor.selected_opening_id = Some(op.id.clone());
                                        editor.selected_wall_id = None;
                                        editor.selected_room_sig = None;
                                    }
                                }
                            });

                        let room_furn: Vec<_> = editor
                            .project
                            .furniture
                            .iter()
                            .filter(|f| {
                                f.level_id == editor.active_level_id
                                    && point_in_polygon(
                                        homely_core::geometry::Vec2::new(
                                            f.transform.pos_x,
                                            f.transform.pos_z,
                                        ),
                                        &room.polygon,
                                    )
                            })
                            .collect();
                        egui::CollapsingHeader::new(format!("{} ({})", s.furniture, room_furn.len()))
                            .id_salt(format!("tree_furn_{sig}"))
                            .show(ui, |ui| {
                                for f in room_furn {
                                    let sel = editor.selected_furniture_id.as_deref() == Some(&f.id);
                                    let label = if f.name.is_empty() { &f.id } else { &f.name };
                                    if ui.selectable_label(sel, label).clicked() {
                                        editor.selected_furniture_id = Some(f.id.clone());
                                        editor.selected_wall_id = None;
                                        editor.selected_opening_id = None;
                                        editor.selected_room_sig = None;
                                    }
                                }
                            });
                    });
            }

            // Unassigned walls & openings (not bordering any closed room yet)
            let free_walls: Vec<&Wall> = level_walls
                .iter()
                .filter(|w| !assigned_wall_ids.contains(&w.id))
                .collect();
            let free_openings: Vec<_> = editor
                .project
                .openings
                .iter()
                .filter(|o| free_walls.iter().any(|w| w.id == o.wall_id))
                .cloned()
                .collect();

            if !free_walls.is_empty() || !free_openings.is_empty() {
                egui::CollapsingHeader::new(s.unassigned)
                    .id_salt("tree_unassigned")
                    .default_open(true)
                    .show(ui, |ui| {
                        for w in &free_walls {
                            let sel = editor.selected_wall_id.as_deref() == Some(&w.id);
                            let label = if w.name.is_empty() { &w.id } else { &w.name };
                            ui.horizontal(|ui| {
                                if ui.selectable_label(sel, label).clicked() {
                                    editor.selected_wall_id = Some(w.id.clone());
                                    editor.selected_opening_id = None;
                                    editor.selected_room_sig = None;
                                    editor.dirty_3d = true;
                                }
                                if ui.small_button("X").clicked() {
                                    remove_wall_id = Some(w.id.clone());
                                }
                            });
                        }
                        for op in &free_openings {
                            let sel = editor.selected_opening_id.as_deref() == Some(&op.id);
                            let label = if op.name.is_empty() { &op.id } else { &op.name };
                            if ui.selectable_label(sel, label).clicked() {
                                editor.selected_opening_id = Some(op.id.clone());
                                editor.selected_wall_id = None;
                                editor.selected_room_sig = None;
                            }
                        }
                    });
            }
        });

    if let Some(wall_id) = remove_wall_id {
        editor.execute_cmd(ProjectCommand::RemoveWall { wall_id });
    }
}

fn wall_borders_room(wall: &Wall, poly: &[homely_core::geometry::Vec2]) -> bool {
    if wall.anchors.is_empty() || poly.len() < 3 {
        return false;
    }
    let a0 = &wall.anchors[0];
    let al = &wall.anchors[wall.anchors.len() - 1];
    let mid_x = (a0.pos_x + al.pos_x) * 0.5;
    let mid_y = (a0.pos_y + al.pos_y) * 0.5;
    poly.windows(2).chain(std::iter::once(&[poly[poly.len() - 1], poly[0]][..])).any(|e| {
        point_to_segment_dist(mid_x, mid_y, e[0].x, e[0].y, e[1].x, e[1].y) < 0.15
    })
}

fn draw_navigator_overview(ui: &mut egui::Ui, editor: &mut EditorState) {
    let s = tr(editor.lang);
    ui.heading(s.overview);
    let avail_w = ui.available_width().max(120.0);
    let box_h = 135.0;
    let (box_rect, response) =
        ui.allocate_exact_size(egui::vec2(avail_w, box_h), egui::Sense::click_and_drag());
    let painter = ui.painter_at(box_rect);
    painter.rect_filled(box_rect, 2.0, egui::Color32::from_rgb(18, 20, 24));

    let pw = editor.plan_width.max(1.0) as f32;
    let ph = editor.plan_height.max(1.0) as f32;
    let pad = 6.0;
    let scale = ((box_rect.width() - pad * 2.0) / pw)
        .min((box_rect.height() - pad * 2.0) / ph)
        .max(0.1);
    let map_size = egui::vec2(pw * scale, ph * scale);
    let map_min = box_rect.center() - map_size * 0.5;
    let map_rect = egui::Rect::from_min_size(map_min, map_size);

    painter.rect_filled(map_rect, 0.0, egui::Color32::from_rgb(32, 36, 44));
    painter.rect_stroke(
        map_rect,
        0.0,
        egui::Stroke::new(1.0, egui::Color32::from_rgb(95, 105, 120)),
        egui::StrokeKind::Outside,
    );

    let to_mini = |wx: f64, wy: f64| -> egui::Pos2 {
        egui::pos2(map_min.x + (wx as f32) * scale, map_min.y + (wy as f32) * scale)
    };

    for wall in &editor.project.walls {
        if wall.level_id != editor.active_level_id {
            continue;
        }
        let line = tessellate_wall_centerline(wall, 0.05);
        let color = if editor.selected_wall_id.as_deref() == Some(&wall.id) {
            egui::Color32::from_rgb(100, 185, 255)
        } else {
            egui::Color32::from_rgb(210, 208, 200)
        };
        for win in line.windows(2) {
            painter.line_segment(
                [to_mini(win[0].x, win[0].y), to_mini(win[1].x, win[1].y)],
                egui::Stroke::new(1.5, color),
            );
        }
    }

    let zoom = editor.zoom_2d;
    let view_w = editor.last_canvas_size.x / zoom;
    let view_h = editor.last_canvas_size.y / zoom;
    let view_min_wx = (-editor.pan_2d.x) / zoom;
    let view_min_wy = (-editor.pan_2d.y) / zoom;
    let vp_rect = egui::Rect::from_min_size(
        egui::pos2(
            map_min.x + view_min_wx * scale,
            map_min.y + view_min_wy * scale,
        ),
        egui::vec2(view_w * scale, view_h * scale),
    );
    painter.rect_stroke(
        vp_rect,
        0.0,
        egui::Stroke::new(1.5, egui::Color32::from_rgb(255, 180, 70)),
        egui::StrokeKind::Inside,
    );

    if (response.clicked() || response.dragged()) && response.interact_pointer_pos().is_some() {
        if let Some(pos) = response.interact_pointer_pos() {
            let target_wx = ((pos.x - map_min.x) / scale).clamp(0.0, pw);
            let target_wy = ((pos.y - map_min.y) / scale).clamp(0.0, ph);
            editor.pan_2d = egui::vec2(
                editor.last_canvas_size.x * 0.5 - target_wx * zoom,
                editor.last_canvas_size.y * 0.5 - target_wy * zoom,
            );
        }
    }
}

fn enable_curve_handles(wall: &Wall, anchor_index: usize, a: &mut WallAnchorPoint) {
    a.point_type = PointType::Smooth;
    a.handle_in_x = None;
    a.handle_in_y = None;
    a.handle_out_x = None;
    a.handle_out_y = None;

    let n = wall.anchors.len();
    if anchor_index > 0 || wall.is_closed_loop {
        let prev = &wall.anchors[(anchor_index + n - 1) % n];
        a.handle_in_x = Some((a.pos_x + prev.pos_x) * 0.5);
        a.handle_in_y = Some((a.pos_y + prev.pos_y) * 0.5 - 0.5);
    }
    if anchor_index + 1 < n || wall.is_closed_loop {
        let next = &wall.anchors[(anchor_index + 1) % n];
        a.handle_out_x = Some((a.pos_x + next.pos_x) * 0.5);
        a.handle_out_y = Some((a.pos_y + next.pos_y) * 0.5 + 0.5);
    }
}

fn shift_anchor(a: &mut WallAnchorPoint, sx: f64, sy: f64) {
    let dx = sx - a.pos_x;
    let dy = sy - a.pos_y;
    a.pos_x = sx;
    a.pos_y = sy;
    if let Some(ref mut ix) = a.handle_in_x {
        *ix += dx;
    }
    if let Some(ref mut iy) = a.handle_in_y {
        *iy += dy;
    }
    if let Some(ref mut ox) = a.handle_out_x {
        *ox += dx;
    }
    if let Some(ref mut oy) = a.handle_out_y {
        *oy += dy;
    }
}

fn snap_wall_flush(
    wx: f64,
    wy: f64,
    editor: &EditorState,
    exclude_wall_id: Option<&str>,
    new_thickness: f64,
) -> Option<(f64, f64)> {
    let snap_radius = (24.0_f64 / f64::from(editor.zoom_2d)).max(0.45);
    let mut best: Option<(f64, f64, f64)> = None;
    for wall in &editor.project.walls {
        if wall.level_id != editor.active_level_id
            || exclude_wall_id.is_some_and(|ex| ex == wall.id)
        {
            continue;
        }
        let flush_offset = (wall.thickness + new_thickness) * 0.5;
        for win in wall.anchors.windows(2) {
            let ax = win[0].pos_x;
            let ay = win[0].pos_y;
            let bx = win[1].pos_x;
            let by = win[1].pos_y;
            let dx = bx - ax;
            let dy = by - ay;
            let len = (dx * dx + dy * dy).sqrt();
            if len < 1e-6 {
                continue;
            }
            let ux = dx / len;
            let uy = dy / len;
            let nx = -uy;
            let ny = ux;
            let t = (wx - ax) * ux + (wy - ay) * uy;
            if t < -0.5 || t > len + 0.5 {
                continue;
            }
            let signed_d = (wx - ax) * nx + (wy - ay) * ny;
            for sign in [-1.0_f64, 1.0_f64] {
                let target_d = sign * flush_offset;
                let err = (signed_d - target_d).abs();
                if err <= snap_radius && best.as_ref().is_none_or(|(_, _, bd)| err < *bd) {
                    let sx = (ax + ux * t + nx * target_d).clamp(0.0, editor.plan_width);
                    let sy = (ay + uy * t + ny * target_d).clamp(0.0, editor.plan_height);
                    best = Some((sx, sy, err));
                }
            }
        }
    }
    best.map(|(x, y, _)| (x, y))
}

fn snap_point_for_draw(wx: f64, wy: f64, editor: &EditorState) -> (f64, f64, bool) {
    let snap_radius = (14.0_f64 / f64::from(editor.zoom_2d)).max(0.25);
    let mut best: Option<(f64, f64, f64)> = None;
    for wall in &editor.project.walls {
        if wall.level_id != editor.active_level_id {
            continue;
        }
        for a in &wall.anchors {
            let d = ((wx - a.pos_x).powi(2) + (wy - a.pos_y).powi(2)).sqrt();
            if d <= snap_radius && best.as_ref().is_none_or(|(_, _, bd)| d < *bd) {
                best = Some((a.pos_x, a.pos_y, d));
            }
        }
        // Wall segment midpoint snap
        for win in wall.anchors.windows(2) {
            let mx = (win[0].pos_x + win[1].pos_x) * 0.5;
            let my = (win[0].pos_y + win[1].pos_y) * 0.5;
            let d = ((wx - mx).powi(2) + (wy - my).powi(2)).sqrt();
            if d <= snap_radius && best.as_ref().is_none_or(|(_, _, bd)| d + 0.02 < *bd) {
                best = Some((mx, my, d + 0.02));
            }
        }
    }
    if let Some((ax, ay, _)) = best {
        return (ax, ay, true);
    }
    (
        snap_grid(wx, editor.unit_system).clamp(0.0, editor.plan_width),
        snap_grid(wy, editor.unit_system).clamp(0.0, editor.plan_height),
        false,
    )
}

fn snap_point_for_drag(
    wx: f64,
    wy: f64,
    editor: &EditorState,
    drag: &DragAnchorState,
) -> (f64, f64) {
    let snap_radius = 0.20;
    for wall in &editor.project.walls {
        if wall.level_id != editor.active_level_id {
            continue;
        }
        for (idx, a) in wall.anchors.iter().enumerate() {
            if wall.id == drag.wall_id && idx == drag.anchor_index {
                continue;
            }
            if drag
                .linked_anchors
                .iter()
                .any(|(lw, li, _)| *lw == wall.id && *li == idx)
            {
                continue;
            }
            if ((wx - a.pos_x).powi(2) + (wy - a.pos_y).powi(2)).sqrt() <= snap_radius {
                return (a.pos_x, a.pos_y);
            }
        }
    }
    (
        snap_grid(wx, editor.unit_system).clamp(0.0, editor.plan_width),
        snap_grid(wy, editor.unit_system).clamp(0.0, editor.plan_height),
    )
}

fn snap_grid(v: f64, unit_system: UnitSystem) -> f64 {
    let step = match unit_system {
        UnitSystem::Metric => 0.1,
        UnitSystem::Imperial => METERS_PER_FOOT / 4.0, // 3 inches
    };
    (v / step).round() * step
}

fn point_to_segment_dist(px: f64, py: f64, ax: f64, ay: f64, bx: f64, by: f64) -> f64 {
    let dx = bx - ax;
    let dy = by - ay;
    let len_sq = dx * dx + dy * dy;
    if len_sq < 1e-12 {
        return ((px - ax).powi(2) + (py - ay).powi(2)).sqrt();
    }
    let t = (((px - ax) * dx + (py - ay) * dy) / len_sq).clamp(0.0, 1.0);
    let proj_x = ax + t * dx;
    let proj_y = ay + t * dy;
    ((px - proj_x).powi(2) + (py - proj_y).powi(2)).sqrt()
}
