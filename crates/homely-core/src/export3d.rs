//! 3D glTF 2.0 (with Home Assistant `extras`), Wavefront OBJ, and 2D DXF import/export (FR-27 / FR-33).

use crate::geometry::{compute_level_wall_offsets, Vec2};
use crate::rooms::{detect_rooms, triangulate_polygon};
use crate::{compute_staircase_steps, PointType, Project, SurfaceFinish, Wall, WallAnchorPoint};
use serde_json::json;
use std::fmt::Write;

fn push_wall_quads(
    verts: &mut Vec<[f32; 3]>,
    tris: &mut Vec<[u32; 3]>,
    pairs: &[(Vec2, Vec2)],
    y_bot: f32,
    y_top: f32,
) {
    let mut push_quad = |a: [f32; 3], b: [f32; 3], c: [f32; 3], d: [f32; 3]| {
        let base = verts.len() as u32;
        verts.extend_from_slice(&[a, b, c, d]);
        tris.push([base, base + 1, base + 2]);
        tris.push([base, base + 2, base + 3]);
    };
    for win in pairs.windows(2) {
        let (l0, r0) = win[0];
        let (l1, r1) = win[1];
        let bl0 = [l0.x as f32, y_bot, l0.y as f32];
        let br0 = [r0.x as f32, y_bot, r0.y as f32];
        let bl1 = [l1.x as f32, y_bot, l1.y as f32];
        let br1 = [r1.x as f32, y_bot, r1.y as f32];
        let tl0 = [l0.x as f32, y_top, l0.y as f32];
        let tr0 = [r0.x as f32, y_top, r0.y as f32];
        let tl1 = [l1.x as f32, y_top, l1.y as f32];
        let tr1 = [r1.x as f32, y_top, r1.y as f32];
        push_quad(tl0, tl1, tr1, tr0);
        push_quad(bl0, bl1, tl1, tl0);
        push_quad(br1, br0, tr0, tr1);
        push_quad(br0, br1, bl1, bl0);
    }
}

fn push_box(
    verts: &mut Vec<[f32; 3]>,
    tris: &mut Vec<[u32; 3]>,
    cx: f32,
    cy: f32,
    cz: f32,
    w: f32,
    h: f32,
    d: f32,
    rot_y: f32,
) {
    let hw = w * 0.5;
    let hh = h * 0.5;
    let hd = d * 0.5;
    let c = rot_y.cos();
    let s = rot_y.sin();
    let xform = |lx: f32, ly: f32, lz: f32| -> [f32; 3] {
        [cx + lx * c + lz * s, cy + ly, cz - lx * s + lz * c]
    };
    let base = verts.len() as u32;
    let corners = [
        xform(-hw, -hh, -hd),
        xform(hw, -hh, -hd),
        xform(hw, hh, -hd),
        xform(-hw, hh, -hd),
        xform(-hw, -hh, hd),
        xform(hw, -hh, hd),
        xform(hw, hh, hd),
        xform(-hw, hh, hd),
    ];
    verts.extend_from_slice(&corners);
    let faces = [
        [0, 1, 2], [0, 2, 3], // back
        [5, 4, 7], [5, 7, 6], // front
        [4, 0, 3], [4, 3, 7], // left
        [1, 5, 6], [1, 6, 2], // right
        [3, 2, 6], [3, 6, 7], // top
        [4, 5, 1], [4, 1, 0], // bottom
    ];
    for f in faces {
        tris.push([base + f[0], base + f[1], base + f[2]]);
    }
}

/// Exports the 3D building scene as Wavefront `.obj` text (FR-33).
pub fn export_project_obj(project: &Project) -> String {
    let mut out = String::from("# Homely 3D Wavefront OBJ Export\n");
    let mut v_offset = 1u32;

    for level in &project.levels {
        let elev = level.elevation as f32;
        let level_walls: Vec<Wall> = project
            .walls
            .iter()
            .filter(|w| w.level_id == level.id)
            .cloned()
            .collect();

        // Rooms
        for (idx, room) in detect_rooms(&level_walls, level.height).iter().enumerate() {
            let rtris = triangulate_polygon(&room.polygon);
            if rtris.is_empty() {
                continue;
            }
            let _ = writeln!(out, "o room_{}_{}", level.id, idx);
            for p in &room.polygon {
                let _ = writeln!(out, "v {:.4} {:.4} {:.4}", p.x, elev, p.y);
            }
            for tri in rtris {
                let _ = writeln!(
                    out,
                    "f {} {} {}",
                    v_offset + tri[0] as u32,
                    v_offset + tri[2] as u32,
                    v_offset + tri[1] as u32
                );
            }
            v_offset += room.polygon.len() as u32;
        }

        // Walls
        let all_pairs = compute_level_wall_offsets(&level_walls, 0.02);
        for (wall, pairs) in level_walls.iter().zip(all_pairs.iter()) {
            let mut verts = Vec::new();
            let mut tris = Vec::new();
            let y_top = elev + ((wall.start_height + wall.end_height) * 0.5) as f32;
            push_wall_quads(&mut verts, &mut tris, pairs, elev, y_top);
            if !tris.is_empty() {
                let _ = writeln!(out, "o wall_{}", wall.id);
                for v in &verts {
                    let _ = writeln!(out, "v {:.4} {:.4} {:.4}", v[0], v[1], v[2]);
                }
                for t in &tris {
                    let _ = writeln!(
                        out,
                        "f {} {} {}",
                        v_offset + t[0],
                        v_offset + t[1],
                        v_offset + t[2]
                    );
                }
                v_offset += verts.len() as u32;
            }
        }

        // Staircases
        for stair in project.staircases.iter().filter(|s| s.level_id == level.id) {
            let mut verts = Vec::new();
            let mut tris = Vec::new();
            for st in compute_staircase_steps(stair) {
                push_box(
                    &mut verts,
                    &mut tris,
                    st.cx as f32,
                    elev + (st.cy_top - st.rise * 0.5) as f32,
                    st.cz as f32,
                    st.width as f32,
                    st.rise as f32,
                    st.depth as f32,
                    st.rot_y as f32,
                );
            }
            if !tris.is_empty() {
                let _ = writeln!(out, "o stair_{}", stair.id);
                for v in &verts {
                    let _ = writeln!(out, "v {:.4} {:.4} {:.4}", v[0], v[1], v[2]);
                }
                for t in &tris {
                    let _ = writeln!(
                        out,
                        "f {} {} {}",
                        v_offset + t[0],
                        v_offset + t[1],
                        v_offset + t[2]
                    );
                }
                v_offset += verts.len() as u32;
            }
        }
    }

    out
}

fn encode_base64(bytes: &[u8]) -> String {
    const TABLE: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::with_capacity(bytes.len().div_ceil(3) * 4);
    for chunk in bytes.chunks(3) {
        let b0 = chunk[0] as u32;
        let b1 = if chunk.len() > 1 { chunk[1] as u32 } else { 0 };
        let b2 = if chunk.len() > 2 { chunk[2] as u32 } else { 0 };
        let n = (b0 << 16) | (b1 << 8) | b2;
        out.push(TABLE[((n >> 18) & 63) as usize] as char);
        out.push(TABLE[((n >> 12) & 63) as usize] as char);
        out.push(if chunk.len() > 1 {
            TABLE[((n >> 6) & 63) as usize] as char
        } else {
            '='
        });
        out.push(if chunk.len() > 2 {
            TABLE[(n & 63) as usize] as char
        } else {
            '='
        });
    }
    out
}

/// Exports the 3D scene as a self-contained glTF 2.0 JSON with Home Assistant `extras` (FR-27 / FR-33).
pub fn export_project_gltf(project: &Project) -> String {
    let mut bin = Vec::<u8>::new();
    let mut buffer_views = Vec::new();
    let mut accessors = Vec::new();
    let mut meshes = Vec::new();
    let mut nodes = Vec::new();

    let mut add_mesh_node =
        |name: &str, verts: &[[f32; 3]], tris: &[[u32; 3]], extras: Option<serde_json::Value>| {
            if verts.is_empty() || tris.is_empty() {
                return;
            }
            let mut min = [f32::MAX; 3];
            let mut max = [f32::MIN; 3];
            let v_offset = bin.len();
            for v in verts {
                for i in 0..3 {
                    min[i] = min[i].min(v[i]);
                    max[i] = max[i].max(v[i]);
                    bin.extend_from_slice(&v[i].to_le_bytes());
                }
            }
            let v_len = bin.len() - v_offset;
            let i_offset = bin.len();
            for t in tris {
                for &idx in t {
                    bin.extend_from_slice(&idx.to_le_bytes());
                }
            }
            let i_len = bin.len() - i_offset;

            let bv_v = buffer_views.len();
            buffer_views.push(json!({
                "buffer": 0,
                "byteOffset": v_offset,
                "byteLength": v_len,
                "target": 34962
            }));
            let bv_i = buffer_views.len();
            buffer_views.push(json!({
                "buffer": 0,
                "byteOffset": i_offset,
                "byteLength": i_len,
                "target": 34963
            }));

            let acc_v = accessors.len();
            accessors.push(json!({
                "bufferView": bv_v,
                "componentType": 5126,
                "count": verts.len(),
                "type": "VEC3",
                "min": min,
                "max": max
            }));
            let acc_i = accessors.len();
            accessors.push(json!({
                "bufferView": bv_i,
                "componentType": 5125,
                "count": tris.len() * 3,
                "type": "SCALAR"
            }));

            let mesh_idx = meshes.len();
            meshes.push(json!({
                "name": name,
                "primitives": [{
                    "attributes": { "POSITION": acc_v },
                    "indices": acc_i
                }]
            }));

            let mut node = json!({
                "name": name,
                "mesh": mesh_idx
            });
            if let Some(ex) = extras {
                node["extras"] = ex;
            }
            nodes.push(node);
        };

    for level in &project.levels {
        let elev = level.elevation as f32;
        let level_walls: Vec<Wall> = project
            .walls
            .iter()
            .filter(|w| w.level_id == level.id)
            .cloned()
            .collect();
        let all_pairs = compute_level_wall_offsets(&level_walls, 0.02);
        for (wall, pairs) in level_walls.iter().zip(all_pairs.iter()) {
            let mut verts = Vec::new();
            let mut tris = Vec::new();
            let y_top = elev + ((wall.start_height + wall.end_height) * 0.5) as f32;
            push_wall_quads(&mut verts, &mut tris, pairs, elev, y_top);
            add_mesh_node(
                &format!("wall_{}", wall.id),
                &verts,
                &tris,
                Some(json!({ "level": level.name, "wall_id": wall.id })),
            );
        }

        for furn in project.furniture.iter().filter(|f| f.level_id == level.id) {
            let mut verts = Vec::new();
            let mut tris = Vec::new();
            push_box(
                &mut verts,
                &mut tris,
                furn.transform.pos_x as f32,
                elev + furn.transform.pos_y as f32 + 0.4,
                furn.transform.pos_z as f32,
                furn.transform.scale_x as f32,
                0.8 * furn.transform.scale_y as f32,
                0.6 * furn.transform.scale_z as f32,
                furn.transform.rot_y as f32,
            );
            let ha_ent = furn
                .ha_binding_json
                .clone()
                .unwrap_or_else(|| format!("sensor.homely_{}", furn.id));
            add_mesh_node(
                &furn.name,
                &verts,
                &tris,
                Some(json!({
                    "ha_entity": ha_ent,
                    "level": level.name,
                    "catalog_item": furn.catalog_item_id
                })),
            );
        }
    }

    let node_indices: Vec<usize> = (0..nodes.len()).collect();
    let uri = format!("data:application/octet-stream;base64,{}", encode_base64(&bin));
    let gltf = json!({
        "asset": { "version": "2.0", "generator": "Homely 3D" },
        "scene": 0,
        "scenes": [{ "nodes": node_indices }],
        "nodes": nodes,
        "meshes": meshes,
        "accessors": accessors,
        "bufferViews": buffer_views,
        "buffers": [{ "uri": uri, "byteLength": bin.len() }]
    });
    serde_json::to_string_pretty(&gltf).unwrap_or_default()
}

/// Exports walls on the specified level as an ASCII 2D DXF file (`LINE` entities) (FR-33).
pub fn export_level_dxf(project: &Project, level_id: &str) -> String {
    let mut out = String::from("0\nSECTION\n2\nENTITIES\n");
    let walls: Vec<Wall> = project
        .walls
        .iter()
        .filter(|w| w.level_id == level_id)
        .cloned()
        .collect();
    for pairs in compute_level_wall_offsets(&walls, 0.02) {
        for win in pairs.windows(2) {
            let (l0, r0) = win[0];
            let (l1, r1) = win[1];
            let _ = write!(
                out,
                "0\nLINE\n8\nWALLS\n10\n{:.4}\n20\n{:.4}\n11\n{:.4}\n21\n{:.4}\n",
                l0.x, l0.y, l1.x, l1.y
            );
            let _ = write!(
                out,
                "0\nLINE\n8\nWALLS\n10\n{:.4}\n20\n{:.4}\n11\n{:.4}\n21\n{:.4}\n",
                r0.x, r0.y, r1.x, r1.y
            );
        }
    }
    out.push_str("0\nENDSEC\n0\nEOF\n");
    out
}

/// Parses ASCII DXF `LINE` entities (`10, 20, 11, 21`) into 2-point walls (FR-33).
pub fn import_dxf_walls(
    dxf_text: &str,
    level_id: &str,
    thickness: f64,
    height: f64,
) -> Vec<Wall> {
    let lines: Vec<&str> = dxf_text.lines().map(|l| l.trim()).collect();
    let mut walls = Vec::new();
    let mut i = 0usize;
    let mut counter = 1usize;

    while i + 1 < lines.len() {
        if lines[i] == "0" && lines[i + 1] == "LINE" {
            i += 2;
            let (mut x0, mut y0, mut x1, mut y1) = (None, None, None, None);
            while i + 1 < lines.len() && lines[i] != "0" {
                let code = lines[i];
                let val = lines[i + 1];
                match code {
                    "10" => x0 = val.parse::<f64>().ok(),
                    "20" => y0 = val.parse::<f64>().ok(),
                    "11" => x1 = val.parse::<f64>().ok(),
                    "21" => y1 = val.parse::<f64>().ok(),
                    _ => {}
                }
                i += 2;
            }
            if let (Some(ax), Some(ay), Some(bx), Some(by)) = (x0, y0, x1, y1) {
                if ((bx - ax).powi(2) + (by - ay).powi(2)).sqrt() > 0.05 {
                    let wid = format!("dxf-wall-{counter}");
                    let a0 = WallAnchorPoint {
                        id: format!("dxf-a-{counter}-0"),
                        pos_x: ax,
                        pos_y: ay,
                        handle_in_x: None,
                        handle_in_y: None,
                        handle_out_x: None,
                        handle_out_y: None,
                        point_type: PointType::Corner,
                    };
                    let a1 = WallAnchorPoint {
                        id: format!("dxf-a-{counter}-1"),
                        pos_x: bx,
                        pos_y: by,
                        handle_in_x: None,
                        handle_in_y: None,
                        handle_out_x: None,
                        handle_out_y: None,
                        point_type: PointType::Corner,
                    };
                    walls.push(Wall {
                        id: wid.clone(),
                        name: wid,
                        level_id: level_id.into(),
                        is_closed_loop: false,
                        thickness,
                        start_height: height,
                        end_height: height,
                        side_a_finish: SurfaceFinish::default_wall(),
                        side_b_finish: SurfaceFinish::default_wall(),
                        anchors: vec![a0, a1],
                    });
                    counter += 1;
                }
            }
        } else {
            i += 1;
        }
    }
    walls
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{FurnitureItem, Level, Transform3D};

    #[test]
    fn obj_gltf_and_dxf_exports_work() {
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
            name: "Wall 1".into(),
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
                    pos_x: 0.0,
                    pos_y: 0.0,
                    handle_in_x: None,
                    handle_in_y: None,
                    handle_out_x: None,
                    handle_out_y: None,
                    point_type: PointType::Corner,
                },
                WallAnchorPoint {
                    id: "a2".into(),
                    pos_x: 4.0,
                    pos_y: 0.0,
                    handle_in_x: None,
                    handle_in_y: None,
                    handle_out_x: None,
                    handle_out_y: None,
                    point_type: PointType::Corner,
                },
            ],
        });
        project.furniture.push(FurnitureItem {
            id: "f1".into(),
            name: "Sofa".into(),
            level_id: "lvl-0".into(),
            catalog_item_id: "cat-furn-sofa".into(),
            asset_id: None,
            transform: Transform3D::default(),
            wall_mount_wall_id: None,
            ha_binding_json: Some("light.living_room".into()),
        });

        let obj = export_project_obj(&project);
        assert!(obj.contains("o wall_w1"));
        assert!(obj.contains("v "));
        assert!(obj.contains("f "));

        let gltf = export_project_gltf(&project);
        assert!(gltf.contains(r#""version": "2.0""#));
        assert!(gltf.contains("light.living_room"));

        let dxf = export_level_dxf(&project, "lvl-0");
        let imported = import_dxf_walls(&dxf, "lvl-0", 0.24, 2.5);
        assert_eq!(imported.len(), 2);
    }
}
