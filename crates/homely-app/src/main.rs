//! Homely 3D desktop application launcher (2D Planner + decoupled 3D Viewer plugin).

mod ha_client;
mod i18n;
mod state;
mod theme;
mod ui;

use bevy::camera::visibility::RenderLayers;
use bevy::ecs::schedule::ScheduleLabel;
use bevy::prelude::*;
use bevy::render::renderer::RenderAdapterInfo;
use bevy::render::settings::{PowerPreference, RenderCreation, WgpuSettings};
use bevy::render::RenderPlugin;
use bevy::window::{ExitCondition, WindowCreated};
use bevy::winit::WINIT_WINDOWS;
use bevy_egui::{
    EguiContext, EguiGlobalSettings, EguiPlugin, EguiPrimaryContextPass, EguiSchedule,
    PrimaryEguiContext,
};
use homely_viewer3d::{Viewer3dCamera, Viewer3dPlugin, Viewer3dState};
use state::{load_gpu_prefs, EditorState, GpuProfile};
use ui::{draw_dock_ui, draw_preview_3d_overlay, DockLayout};

#[derive(ScheduleLabel, Clone, Debug, PartialEq, Eq, Hash)]
struct Viewer3dEguiPass;

fn main() {
    let (gpu_profile, gpu_adapter) = load_gpu_prefs();
    let (power_preference, adapter_name) = match gpu_profile {
        GpuProfile::DedicatedHighPerf => (PowerPreference::HighPerformance, None),
        GpuProfile::IntegratedPowerSaver => (PowerPreference::LowPower, None),
        GpuProfile::Auto => (PowerPreference::None, None),
        GpuProfile::CustomAdapter => (
            PowerPreference::None,
            (!gpu_adapter.trim().is_empty()).then_some(gpu_adapter),
        ),
    };

    App::new()
        .add_plugins(
            DefaultPlugins
                .set(WindowPlugin {
                    primary_window: Some(Window {
                        title: "Homely 3D — 2D Planner".into(),
                        ..default()
                    }),
                    exit_condition: ExitCondition::OnPrimaryClosed,
                    ..default()
                })
                .set(RenderPlugin {
                    render_creation: RenderCreation::Automatic(Box::new(WgpuSettings {
                        power_preference,
                        adapter_name,
                        ..default()
                    })),
                    ..default()
                }),
        )
        .add_plugins(EguiPlugin::default())
        .add_plugins(Viewer3dPlugin)
        .init_resource::<EditorState>()
        .init_resource::<DockLayout>()
        .init_resource::<IpcBridgeInbox>()
        .add_systems(Startup, (setup_2d_ui_camera, start_ipc_bridge))
        .add_systems(EguiPrimaryContextPass, draw_dock_ui)
        .add_systems(Viewer3dEguiPass, draw_viewer3d_overlay_ui)
        .add_systems(
            Update,
            (
                sync_editor_to_viewer3d,
                process_ipc_requests,
                process_mobile_scans,
                attach_egui_to_viewer3d_camera,
                apply_window_icons,
                detect_active_gpu,
            ),
        )
        .run();
}

fn detect_active_gpu(
    adapter: Option<Res<RenderAdapterInfo>>,
    mut editor: ResMut<EditorState>,
    mut done: Local<bool>,
) {
    if *done {
        return;
    }
    if let Some(info) = adapter {
        editor.active_gpu_info = format!("{} ({:?}, {:?})", info.name, info.device_type, info.backend);
        *done = true;
    }
}

fn attach_egui_to_viewer3d_camera(
    mut commands: Commands,
    cams: Query<Entity, (With<Viewer3dCamera>, Without<EguiContext>)>,
) {
    for entity in &cams {
        commands
            .entity(entity)
            .insert((EguiContext::default(), EguiSchedule::new(Viewer3dEguiPass)));
    }
}

fn draw_viewer3d_overlay_ui(
    mut contexts: Query<&mut EguiContext, With<Viewer3dCamera>>,
    mut editor: ResMut<EditorState>,
    mut viewer: ResMut<Viewer3dState>,
    mut theme_applied: Local<bool>,
) {
    let Ok(mut egui_ctx) = contexts.single_mut() else {
        return;
    };
    let ctx = egui_ctx.get_mut();
    if !*theme_applied {
        theme::apply_native_theme(ctx);
        *theme_applied = true;
    }
    draw_preview_3d_overlay(ctx, &mut editor, &mut viewer);
    viewer.ui_wants_pointer = ctx.is_pointer_over_egui() || ctx.egui_wants_pointer_input();
}

fn apply_window_icons(mut created: MessageReader<WindowCreated>) {
    let events: Vec<Entity> = created.read().map(|e| e.window).collect();
    if events.is_empty() {
        return;
    }
    let (rgba, w, h) = theme::load_logo_rgba();
    let Ok(icon) = winit::window::Icon::from_rgba(rgba, w, h) else {
        return;
    };
    WINIT_WINDOWS.with_borrow(|winit_windows| {
        for entity in events {
            if let Some(win) = winit_windows.get_window(entity) {
                win.set_window_icon(Some(icon.clone()));
            }
        }
    });
}

fn setup_2d_ui_camera(
    mut commands: Commands,
    mut egui_global_settings: ResMut<EguiGlobalSettings>,
) {
    egui_global_settings.auto_create_primary_context = false;
    commands.spawn((PrimaryEguiContext, Camera2d, RenderLayers::none()));
}

fn sync_editor_to_viewer3d(
    mut editor: ResMut<EditorState>,
    mut viewer: ResMut<Viewer3dState>,
    mut prev_editor_visible: Local<Option<bool>>,
    mut prev_viewer_visible: Local<Option<bool>>,
) {
    if editor.dirty_3d {
        editor.dirty_3d = false;
        viewer.project = editor.project.clone();
        viewer.selected_wall_id = editor.selected_wall_id.clone();
        viewer.plan_width = editor.plan_width;
        viewer.plan_height = editor.plan_height;
        viewer.dirty = true;
    }
    if editor.env_dirty_3d {
        editor.env_dirty_3d = false;
        viewer.sun_azimuth_deg = editor.sun_azimuth_deg;
        viewer.sun_elevation_deg = editor.sun_elevation_deg;
        viewer.sun_intensity = editor.sun_intensity;
        viewer.sun_shadows = editor.sun_shadows;
        viewer.sky_preset = editor.sky_preset;
        viewer.env_dirty = true;
    }
    if editor.reset_3d_camera {
        editor.reset_3d_camera = false;
        viewer.reset_camera = true;
    }
    if let Some(preset) = editor.camera_preset_3d.take() {
        viewer.camera_preset = Some(preset);
    }

    let prev_ed = prev_editor_visible.unwrap_or(true);
    let prev_vw = prev_viewer_visible.unwrap_or(true);
    if editor.show_3d_viewer != prev_ed {
        viewer.visible = editor.show_3d_viewer;
    } else if viewer.visible != prev_vw {
        editor.show_3d_viewer = viewer.visible;
    }
    *prev_editor_visible = Some(editor.show_3d_viewer);
    *prev_viewer_visible = Some(viewer.visible);
}

#[derive(Resource, Default)]
struct IpcBridgeInbox {
    rx: Option<
        std::sync::Mutex<
            std::sync::mpsc::Receiver<(
                homely_core::ipc::IpcRequest,
                std::sync::mpsc::Sender<homely_core::ipc::IpcResponse>,
            )>,
        >,
    >,
}

fn start_ipc_bridge(mut inbox: ResMut<IpcBridgeInbox>) {
    let (tx, rx) = std::sync::mpsc::channel();
    inbox.rx = Some(std::sync::Mutex::new(rx));
    std::thread::Builder::new()
        .name("homely-ipc-bridge".into())
        .spawn(move || {
            let _ = homely_core::ipc::run_ipc_server(move |req| {
                let (reply_tx, reply_rx) = std::sync::mpsc::channel();
                if tx.send((req, reply_tx)).is_err() {
                    return homely_core::ipc::IpcResponse::err("app closed");
                }
                reply_rx
                    .recv_timeout(std::time::Duration::from_secs(10))
                    .unwrap_or_else(|_| homely_core::ipc::IpcResponse::err("app timeout"))
            });
        })
        .ok();
}

fn process_ipc_requests(inbox: Res<IpcBridgeInbox>, editor: ResMut<EditorState>) {
    let Some(rx_mutex) = &inbox.rx else {
        return;
    };
    let Ok(rx) = rx_mutex.try_lock() else {
        return;
    };
    let ed = editor.into_inner();
    while let Ok((req, reply_tx)) = rx.try_recv() {
        let mutating = req.is_mutating();
        let resp = homely_core::ipc::execute_ipc_request(&mut ed.project, &mut ed.history, req);
        if mutating && resp.ok {
            ed.dirty_3d = true;
        }
        let _ = reply_tx.send(resp);
    }
}

fn process_mobile_scans(editor: ResMut<EditorState>) {
    let ed = editor.into_inner();
    let mut payloads = Vec::new();
    if let Some(srv) = &ed.mobile_sync {
        if let Ok(rx) = srv.rx.try_lock() {
            while let Ok(p) = rx.try_recv() {
                payloads.push(p);
            }
        }
    }
    for payload in payloads {
        match homely_core::sync_server::apply_mobile_scan(&mut ed.project, &mut ed.history, payload)
        {
            Ok(lvl_id) => {
                ed.active_level_id = lvl_id;
                ed.dirty_3d = true;
                ed.status = "Mobile scan imported as new level".into();
            }
            Err(e) => {
                ed.status = format!("Mobile scan error: {e}");
            }
        }
    }
}
