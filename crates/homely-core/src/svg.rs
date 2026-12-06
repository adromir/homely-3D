//! True-scale 2D SVG vector export for architectural floorplans (FR-06).

use crate::geometry::{
    compute_level_wall_offsets, polyline_length, sample_polyline_at_t, tessellate_anchors,
    tessellate_wall_centerline,
};
use crate::rooms::{detect_rooms, room_signature};
use crate::{OpeningType, Project, UnitSystem, Wall};
use std::fmt::Write;

/// Exports the specified building level as a true-scale SVG document (`scale_denom`: e.g. `50.0` for 1:50, `100.0` for 1:100).
pub fn export_level_svg(
    project: &Project,
    level_id: &str,
    plan_width_m: f64,
    plan_height_m: f64,
    unit_system: UnitSystem,
    scale_denom: f64,
) -> String {
    let scale = 1000.0 / scale_denom.max(1.0); // meters -> mm on paper
    let w_mm = (plan_width_m.max(1.0) * scale).ceil();
    let h_mm = (plan_height_m.max(1.0) * scale).ceil();
    let pt = |x_m: f64, y_m: f64| -> (f64, f64) { (x_m * scale, y_m * scale) };

    let mut out = String::with_capacity(8192);
    let _ = writeln!(
        out,
        r##"<?xml version="1.0" encoding="UTF-8"?>
<svg xmlns="http://www.w3.org/2000/svg" width="{w_mm:.1}mm" height="{h_mm:.1}mm" viewBox="0 0 {w_mm:.1} {h_mm:.1}">
  <rect x="0" y="0" width="{w_mm:.1}" height="{h_mm:.1}" fill="#ffffff"/>"##
    );

    let level_walls: Vec<Wall> = project
        .walls
        .iter()
        .filter(|w| w.level_id == level_id)
        .cloned()
        .collect();
    let level_height = project
        .levels
        .iter()
        .find(|l| l.id == level_id)
        .map(|l| l.height)
        .unwrap_or(2.6);

    // Rooms
    for (idx, room) in detect_rooms(&level_walls, level_height).iter().enumerate() {
        let mut pts_str = String::new();
        for p in &room.polygon {
            let (sx, sy) = pt(p.x, p.y);
            let _ = write!(pts_str, "{sx:.2},{sy:.2} ");
        }
        let _ = writeln!(
            out,
            r##"  <polygon points="{pts_str}" fill="#eef4ef" stroke="none"/>"##
        );
        let sig = room_signature(&room.polygon);
        let name = project
            .room_names
            .get(&sig)
            .filter(|n| !n.is_empty())
            .cloned()
            .unwrap_or_else(|| format!("Room {}", idx + 1));
        let area_disp = unit_system.sqm_to_display_area(room.area_sqm);
        let area_u = unit_system.area_suffix();
        let (cx, cy) = pt(room.centroid.x, room.centroid.y);
        let _ = writeln!(
            out,
            r##"  <text x="{cx:.2}" y="{cy:.2}" font-family="sans-serif" font-size="3.5" fill="#2d3a32" text-anchor="middle">{name} ({area_disp:.2}{area_u})</text>"##
        );
    }

    // Floor zones
    for zone in project.floor_zones.iter().filter(|z| z.level_id == level_id) {
        let poly = tessellate_anchors(&zone.anchors, true, 0.01);
        if poly.len() < 3 {
            continue;
        }
        let mut pts_str = String::new();
        for p in &poly {
            let (sx, sy) = pt(p.x, p.y);
            let _ = write!(pts_str, "{sx:.2},{sy:.2} ");
        }
        let [r, g, b] = zone.color;
        let _ = writeln!(
            out,
            r#"  <polygon points="{pts_str}" fill="rgb({r},{g},{b})" fill-opacity="0.35" stroke="rgb({r},{g},{b})" stroke-width="0.3"/>"#
        );
    }

    // Walls + Dimension labels
    let all_pairs = compute_level_wall_offsets(&level_walls, 0.01);
    let len_u = unit_system.len_suffix();
    for (wall, pairs) in level_walls.iter().zip(all_pairs.iter()) {
        for win in pairs.windows(2) {
            let (l0, r0) = win[0];
            let (l1, r1) = win[1];
            let (x0, y0) = pt(l0.x, l0.y);
            let (x1, y1) = pt(l1.x, l1.y);
            let (x2, y2) = pt(r1.x, r1.y);
            let (x3, y3) = pt(r0.x, r0.y);
            let _ = writeln!(
                out,
                r##"  <polygon points="{x0:.2},{y0:.2} {x1:.2},{y1:.2} {x2:.2},{y2:.2} {x3:.2},{y3:.2}" fill="#333842" stroke="#111317" stroke-width="0.25"/>"##
            );
        }

        let line = tessellate_wall_centerline(wall, 0.01);
        let len_m = polyline_length(&line);
        if len_m > 0.05 {
            if let Some((mid, dir)) = sample_polyline_at_t(&line, 0.5) {
                let nx = -dir.y;
                let ny = dir.x;
                let off = wall.thickness * 0.5 + 0.35;
                let (lx, ly) = pt(mid.x + nx * off, mid.y + ny * off);
                let disp = unit_system.meters_to_display_len(len_m);
                let _ = writeln!(
                    out,
                    r##"  <text x="{lx:.2}" y="{ly:.2}" font-family="monospace" font-size="3.0" fill="#1e5fa8" text-anchor="middle">{disp:.2}{len_u}</text>"##
                );
            }
        }
    }

    // Openings (doors & windows)
    for op in &project.openings {
        let Some(wall) = level_walls.iter().find(|w| w.id == op.wall_id) else {
            continue;
        };
        let line = tessellate_wall_centerline(wall, 0.01);
        if let Some((mid, dir)) = sample_polyline_at_t(&line, op.segment_t) {
            let hw = op.width * 0.5;
            let (p0x, p0y) = pt(mid.x - dir.x * hw, mid.y - dir.y * hw);
            let (p1x, p1y) = pt(mid.x + dir.x * hw, mid.y + dir.y * hw);
            let stroke = match op.opening_type {
                OpeningType::Door => "#c26e29",
                OpeningType::Window => "#2f89c8",
                OpeningType::Cutout => "#777777",
            };
            let _ = writeln!(
                out,
                r#"  <line x1="{p0x:.2}" y1="{p0y:.2}" x2="{p1x:.2}" y2="{p1y:.2}" stroke="{stroke}" stroke-width="1.2"/>"#
            );
        }
    }

    let _ = writeln!(out, "</svg>");
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{Level, PointType, SurfaceFinish, WallAnchorPoint};

    #[test]
    fn svg_export_contains_walls_and_dimensions() {
        let mut project = Project::default();
        project.levels.push(Level {
            id: "lvl-0".into(),
            name: "EG".into(),
            elevation: 0.0,
            height: 2.5,
            floor_slab_thickness: 0.2,
            sort_order: 0,
        });
        project.walls.push(Wall {
            id: "w1".into(),
            name: "North".into(),
            level_id: "lvl-0".into(),
            is_closed_loop: false,
            thickness: 0.24,
            start_height: 2.5,
            end_height: 2.5,
            side_a_finish: SurfaceFinish::default_wall(),
            side_b_finish: SurfaceFinish::default_wall(),
            anchors: vec![
                WallAnchorPoint {
                    id: "a1".into(),
                    pos_x: 1.0,
                    pos_y: 1.0,
                    handle_in_x: None,
                    handle_in_y: None,
                    handle_out_x: None,
                    handle_out_y: None,
                    point_type: PointType::Corner,
                },
                WallAnchorPoint {
                    id: "a2".into(),
                    pos_x: 5.0,
                    pos_y: 1.0,
                    handle_in_x: None,
                    handle_in_y: None,
                    handle_out_x: None,
                    handle_out_y: None,
                    point_type: PointType::Corner,
                },
            ],
        });
        let svg = export_level_svg(&project, "lvl-0", 10.0, 8.0, UnitSystem::Metric, 100.0);
        assert!(svg.contains("<svg "));
        assert!(svg.contains("4.00m"));
        assert!(svg.contains("</svg>"));
    }
}
