//! Sweet Home 3D (`.sh3d` ZIP + `Home.xml`) importer (FR-32).

use crate::geometry::project_point_onto_polyline_t;
use crate::geometry::tessellate_wall_centerline;
use crate::{
    CoreError, FurnitureItem, Level, Opening, OpeningType, PointType, Project, SurfaceFinish,
    Transform3D, Wall, WallAnchorPoint,
};
use std::collections::HashMap;
use std::io::{Read, Seek};
use std::path::Path;
use zip::ZipArchive;

fn parse_xml_attrs(tag: &str) -> HashMap<String, String> {
    let mut map = HashMap::new();
    let bytes = tag.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        while i < bytes.len() && (bytes[i].is_ascii_whitespace() || bytes[i] == b'<' || bytes[i] == b'/' || bytes[i] == b'>') {
            i += 1;
        }
        let key_start = i;
        while i < bytes.len() && bytes[i] != b'=' && !bytes[i].is_ascii_whitespace() && bytes[i] != b'>' {
            i += 1;
        }
        let key = &tag[key_start..i];
        while i < bytes.len() && bytes[i].is_ascii_whitespace() {
            i += 1;
        }
        if i < bytes.len() && bytes[i] == b'=' {
            i += 1;
            while i < bytes.len() && bytes[i].is_ascii_whitespace() {
                i += 1;
            }
            if i < bytes.len() && (bytes[i] == b'"' || bytes[i] == b'\'') {
                let quote = bytes[i];
                i += 1;
                let val_start = i;
                while i < bytes.len() && bytes[i] != quote {
                    i += 1;
                }
                let val = &tag[val_start..i];
                if !key.is_empty() {
                    map.insert(key.to_string(), val.to_string());
                }
                if i < bytes.len() {
                    i += 1;
                }
            }
        }
    }
    map
}

fn attr_f64(attrs: &HashMap<String, String>, key: &str, default: f64) -> f64 {
    attrs
        .get(key)
        .and_then(|v| v.parse::<f64>().ok())
        .unwrap_or(default)
}

/// Imports a Sweet Home 3D `.sh3d` archive from disk into a [`Project`] (converting cm to meters).
pub fn import_sh3d(path: &Path) -> Result<Project, CoreError> {
    let file = std::fs::File::open(path)?;
    import_sh3d_from_reader(file)
}

/// Imports a Sweet Home 3D `.sh3d` archive from any seekable reader.
pub fn import_sh3d_from_reader<R: Read + Seek>(reader: R) -> Result<Project, CoreError> {
    let mut zip = ZipArchive::new(reader)?;
    let mut xml_text = String::new();
    {
        let mut home_xml = zip.by_name("Home.xml")?;
        home_xml.read_to_string(&mut xml_text)?;
    }

    let mut project = Project {
        id: "proj-sh3d".into(),
        name: "Sweet Home 3D Import".into(),
        version: "0.1.0".into(),
        ..Default::default()
    };

    let mut min_x = f64::MAX;
    let mut min_y = f64::MAX;
    let mut raw_walls: Vec<Wall> = Vec::new();
    let mut raw_furn: Vec<(String, String, f64, f64, f64, f64, f64, f64, f64, bool)> = Vec::new();
    let mut wall_idx = 1usize;
    let mut level_idx = 0i32;

    // Scan XML tags
    let mut pos = 0usize;
    while let Some(open) = xml_text[pos..].find('<') {
        let start = pos + open;
        let Some(close) = xml_text[start..].find('>') else {
            break;
        };
        let end = start + close + 1;
        let tag = &xml_text[start..end];
        pos = end;

        if tag.starts_with("<?") || tag.starts_with("</") || tag.starts_with("<!") {
            continue;
        }
        let tag_name = tag[1..]
            .split(|c: char| c.is_ascii_whitespace() || c == '/' || c == '>')
            .next()
            .unwrap_or("");
        let attrs = parse_xml_attrs(tag);

        match tag_name {
            "home" => {
                if let Some(name) = attrs.get("name") {
                    if !name.is_empty() {
                        project.name = name.clone();
                    }
                }
            }
            "level" => {
                let id = attrs
                    .get("id")
                    .cloned()
                    .unwrap_or_else(|| format!("lvl-{level_idx}"));
                let name = attrs
                    .get("name")
                    .cloned()
                    .unwrap_or_else(|| format!("Level {level_idx}"));
                let elevation = attr_f64(&attrs, "elevation", 0.0) / 100.0;
                let height = attr_f64(&attrs, "height", 250.0) / 100.0;
                let slab = attr_f64(&attrs, "floorThickness", 20.0) / 100.0;
                project.levels.push(Level {
                    id,
                    name,
                    elevation,
                    height,
                    floor_slab_thickness: slab,
                    sort_order: level_idx,
                });
                level_idx += 1;
            }
            "wall" => {
                let id = attrs
                    .get("id")
                    .cloned()
                    .unwrap_or_else(|| format!("sh3d-w-{wall_idx}"));
                let level_id = attrs
                    .get("level")
                    .cloned()
                    .unwrap_or_else(|| "lvl-0".into());
                let x0 = attr_f64(&attrs, "xStart", 0.0) / 100.0;
                let y0 = attr_f64(&attrs, "yStart", 0.0) / 100.0;
                let x1 = attr_f64(&attrs, "xEnd", 0.0) / 100.0;
                let y1 = attr_f64(&attrs, "yEnd", 0.0) / 100.0;
                let thickness = (attr_f64(&attrs, "thickness", 24.0) / 100.0).clamp(0.05, 1.5);
                let h_start = (attr_f64(&attrs, "height", 250.0) / 100.0).clamp(0.5, 12.0);
                let h_end = (attr_f64(&attrs, "heightAtEnd", h_start * 100.0) / 100.0).clamp(0.5, 12.0);

                min_x = min_x.min(x0).min(x1);
                min_y = min_y.min(y0).min(y1);

                raw_walls.push(Wall {
                    id: id.clone(),
                    name: format!("Wall {wall_idx}"),
                    level_id,
                    is_closed_loop: false,
                    thickness,
                    start_height: h_start,
                    end_height: h_end,
                    side_a_finish: SurfaceFinish::default_wall(),
                    side_b_finish: SurfaceFinish::default_wall(),
                    anchors: vec![
                        WallAnchorPoint {
                            id: format!("sh3d-a-{wall_idx}-0"),
                            pos_x: x0,
                            pos_y: y0,
                            handle_in_x: None,
                            handle_in_y: None,
                            handle_out_x: None,
                            handle_out_y: None,
                            point_type: PointType::Corner,
                        },
                        WallAnchorPoint {
                            id: format!("sh3d-a-{wall_idx}-1"),
                            pos_x: x1,
                            pos_y: y1,
                            handle_in_x: None,
                            handle_in_y: None,
                            handle_out_x: None,
                            handle_out_y: None,
                            point_type: PointType::Corner,
                        },
                    ],
                });
                wall_idx += 1;
            }
            "pieceOfFurniture" | "doorOrWindow" => {
                let name = attrs
                    .get("name")
                    .cloned()
                    .unwrap_or_else(|| "Item".into());
                let level_id = attrs
                    .get("level")
                    .cloned()
                    .unwrap_or_else(|| "lvl-0".into());
                let x = attr_f64(&attrs, "x", 0.0) / 100.0;
                let y = attr_f64(&attrs, "y", 0.0) / 100.0;
                let elev = attr_f64(&attrs, "elevation", 0.0) / 100.0;
                let w = (attr_f64(&attrs, "width", 90.0) / 100.0).max(0.2);
                let d = (attr_f64(&attrs, "depth", 50.0) / 100.0).max(0.1);
                let h = (attr_f64(&attrs, "height", 80.0) / 100.0).max(0.2);
                let angle = attr_f64(&attrs, "angle", 0.0);
                let is_opening = tag_name == "doorOrWindow"
                    || attrs.get("doorOrWindow").is_some_and(|v| v == "true");
                min_x = min_x.min(x);
                min_y = min_y.min(y);
                raw_furn.push((name, level_id, x, y, elev, w, d, h, angle, is_opening));
            }
            _ => {}
        }
    }

    if project.levels.is_empty() {
        project.levels.push(Level {
            id: "lvl-0".into(),
            name: "Ground Floor".into(),
            elevation: 0.0,
            height: 2.5,
            floor_slab_thickness: 0.2,
            sort_order: 0,
        });
    }
    let default_level_id = project.levels[0].id.clone();

    // Shift imported coordinates into positive space with 2m margin
    let shift_x = if min_x.is_finite() { 2.0 - min_x } else { 0.0 };
    let shift_y = if min_y.is_finite() { 2.0 - min_y } else { 0.0 };

    for mut w in raw_walls {
        if !project.levels.iter().any(|l| l.id == w.level_id) {
            w.level_id = default_level_id.clone();
        }
        for a in &mut w.anchors {
            a.pos_x += shift_x;
            a.pos_y += shift_y;
        }
        project.walls.push(w);
    }

    for (idx, (name, lvl, x, y, elev, w, _d, h, angle, is_opening)) in
        raw_furn.into_iter().enumerate()
    {
        let level_id = if project.levels.iter().any(|l| l.id == lvl) {
            lvl
        } else {
            default_level_id.clone()
        };
        let px = x + shift_x;
        let py = y + shift_y;
        if is_opening && !project.walls.is_empty() {
            // Project doorOrWindow onto closest wall on that level
            let mut best: Option<(String, f64, f64)> = None;
            for wall in project.walls.iter().filter(|wl| wl.level_id == level_id) {
                let line = tessellate_wall_centerline(wall, 0.02);
                let t = project_point_onto_polyline_t(&line, px, py);
                if let Some((pt, _)) = crate::geometry::sample_polyline_at_t(&line, t) {
                    let dist = ((pt.x - px).powi(2) + (pt.y - py).powi(2)).sqrt();
                    if best.as_ref().is_none_or(|(_, _, bd)| dist < *bd) {
                        best = Some((wall.id.clone(), t, dist));
                    }
                }
            }
            if let Some((wall_id, t, _)) = best {
                let op_type = if elev > 0.15 {
                    OpeningType::Window
                } else {
                    OpeningType::Door
                };
                project.openings.push(Opening {
                    id: format!("sh3d-op-{}", idx + 1),
                    name,
                    wall_id,
                    opening_type: op_type,
                    catalog_item_id: None,
                    asset_id: None,
                    segment_index: 0,
                    segment_t: t,
                    elevation: elev,
                    width: w,
                    height: h,
                    depth: 0.24,
                    swing_flip_side: false,
                    swing_flip_hinge: false,
                    ha_entity_id: None,
                });
                continue;
            }
        }
        project.furniture.push(FurnitureItem {
            id: format!("sh3d-f-{}", idx + 1),
            name,
            level_id,
            catalog_item_id: "cat-furn-table".into(),
            asset_id: None,
            transform: Transform3D {
                pos_x: px,
                pos_y: elev,
                pos_z: py,
                rot_y: -angle,
                scale_x: (w / 1.6).clamp(0.3, 4.0),
                scale_y: (h / 0.75).clamp(0.3, 4.0),
                scale_z: 1.0,
                ..Default::default()
            },
            wall_mount_wall_id: None,
            ha_binding_json: None,
        });
    }

    Ok(project)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{Cursor, Write};
    use zip::write::SimpleFileOptions;
    use zip::ZipWriter;

    #[test]
    fn imports_sh3d_home_xml_from_zip() {
        let xml = r#"<?xml version="1.0" encoding="UTF-8"?>
<home name="Test Villa">
  <level id="l0" name="EG" elevation="0" height="250" floorThickness="20"/>
  <wall id="w1" level="l0" xStart="0" yStart="0" xEnd="500" yEnd="0" thickness="24" height="250"/>
  <doorOrWindow name="Haustür" level="l0" x="250" y="0" elevation="0" width="100" depth="24" height="210" doorOrWindow="true"/>
  <pieceOfFurniture name="Sofa" level="l0" x="250" y="200" elevation="0" width="200" depth="90" height="80" angle="0"/>
</home>"#;
        let mut buf = Cursor::new(Vec::new());
        {
            let mut zw = ZipWriter::new(&mut buf);
            zw.start_file("Home.xml", SimpleFileOptions::default()).unwrap();
            zw.write_all(xml.as_bytes()).unwrap();
            zw.finish().unwrap();
        }
        buf.set_position(0);
        let proj = import_sh3d_from_reader(buf).unwrap();
        assert_eq!(proj.name, "Test Villa");
        assert_eq!(proj.levels.len(), 1);
        assert_eq!(proj.walls.len(), 1);
        assert_eq!(proj.openings.len(), 1);
        assert_eq!(proj.furniture.len(), 1);
    }
}
