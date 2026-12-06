//! Sweet Home 3D (`.sh3d` ZIP + `Home.xml`) importer (FR-32).

use crate::geometry::project_point_onto_polyline_t;
use crate::geometry::tessellate_wall_centerline;
use crate::{
    CatalogCategory, CatalogItem, CoreError, FurnitureItem, Level, Opening, OpeningType,
    PointType, Project, SurfaceFinish, Transform3D, Wall, WallAnchorPoint,
};
use std::collections::HashMap;
use std::fmt::Write as _;
use std::io::{Read, Seek, Write};
use std::path::{Path, PathBuf};
use zip::write::SimpleFileOptions;
use zip::{ZipArchive, ZipWriter};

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
    struct RawSh3dFurniture {
        name: String,
        level_id: String,
        x: f64,
        y: f64,
        elev: f64,
        width: f64,
        height: f64,
        angle: f64,
        is_opening: bool,
    }
    let mut raw_furn: Vec<RawSh3dFurniture> = Vec::new();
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
                let _d = (attr_f64(&attrs, "depth", 50.0) / 100.0).max(0.1);
                let h = (attr_f64(&attrs, "height", 80.0) / 100.0).max(0.2);
                let angle = attr_f64(&attrs, "angle", 0.0);
                let is_opening = tag_name == "doorOrWindow"
                    || attrs.get("doorOrWindow").is_some_and(|v| v == "true");
                min_x = min_x.min(x);
                min_y = min_y.min(y);
                raw_furn.push(RawSh3dFurniture {
                    name,
                    level_id,
                    x,
                    y,
                    elev,
                    width: w,
                    height: h,
                    angle,
                    is_opening,
                });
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

    for (idx, item) in raw_furn.into_iter().enumerate() {
        let RawSh3dFurniture {
            name,
            level_id: lvl,
            x,
            y,
            elev,
            width: w,
            height: h,
            angle,
            is_opening,
        } = item;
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

fn xml_escape(s: &str) -> String {
    s.replace('&', "&amp;")
        .replace('"', "&quot;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
}

/// Export a [`Project`] to a Sweet Home 3D `.sh3d` ZIP archive containing `Home.xml` (FR-32).
pub fn export_sh3d(project: &Project, path: &Path) -> Result<(), CoreError> {
    let file = std::fs::File::create(path)?;
    export_sh3d_to_writer(project, file)
}

/// Export a [`Project`] to a `.sh3d` ZIP stream.
pub fn export_sh3d_to_writer<W: Write + Seek>(
    project: &Project,
    writer: W,
) -> Result<(), CoreError> {
    let mut xml = String::with_capacity(4096);
    let _ = writeln!(
        xml,
        "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n<home name=\"{}\">",
        xml_escape(&project.name)
    );
    for level in &project.levels {
        let _ = writeln!(
            xml,
            "  <level id=\"{}\" name=\"{}\" elevation=\"{:.2}\" height=\"{:.2}\" floorThickness=\"{:.2}\"/>",
            xml_escape(&level.id),
            xml_escape(&level.name),
            level.elevation * 100.0,
            level.height * 100.0,
            level.floor_slab_thickness * 100.0,
        );
    }
    for wall in &project.walls {
        let pts = tessellate_wall_centerline(wall, 0.02);
        for (seg_idx, win) in pts.windows(2).enumerate() {
            let p0 = win[0];
            let p1 = win[1];
            let _ = writeln!(
                xml,
                "  <wall id=\"{}-{}\" level=\"{}\" xStart=\"{:.2}\" yStart=\"{:.2}\" xEnd=\"{:.2}\" yEnd=\"{:.2}\" thickness=\"{:.2}\" height=\"{:.2}\" heightAtEnd=\"{:.2}\"/>",
                xml_escape(&wall.id),
                seg_idx,
                xml_escape(&wall.level_id),
                p0.x * 100.0,
                p0.y * 100.0,
                p1.x * 100.0,
                p1.y * 100.0,
                wall.thickness * 100.0,
                wall.start_height * 100.0,
                wall.end_height * 100.0,
            );
        }
    }
    for op in &project.openings {
        let Some(wall) = project.walls.iter().find(|w| w.id == op.wall_id) else {
            continue;
        };
        let pts = tessellate_wall_centerline(wall, 0.02);
        let Some((pos, _tan)) = crate::geometry::sample_polyline_at_t(&pts, op.segment_t) else {
            continue;
        };
        let _ = writeln!(
            xml,
            "  <doorOrWindow name=\"{}\" level=\"{}\" x=\"{:.2}\" y=\"{:.2}\" elevation=\"{:.2}\" width=\"{:.2}\" depth=\"{:.2}\" height=\"{:.2}\" doorOrWindow=\"true\"/>",
            xml_escape(&op.name),
            xml_escape(&wall.level_id),
            pos.x * 100.0,
            pos.y * 100.0,
            op.elevation * 100.0,
            op.width * 100.0,
            op.depth * 100.0,
            op.height * 100.0,
        );
    }
    for item in &project.furniture {
        let _ = writeln!(
            xml,
            "  <pieceOfFurniture name=\"{}\" level=\"{}\" x=\"{:.2}\" y=\"{:.2}\" elevation=\"{:.2}\" width=\"{:.2}\" depth=\"{:.2}\" height=\"{:.2}\" angle=\"{:.4}\"/>",
            xml_escape(&item.name),
            xml_escape(&item.level_id),
            item.transform.pos_x * 100.0,
            item.transform.pos_z * 100.0,
            item.transform.pos_y * 100.0,
            item.transform.scale_x * 100.0,
            item.transform.scale_z * 100.0,
            item.transform.scale_y * 100.0,
            item.transform.rot_y,
        );
    }
    let _ = writeln!(xml, "</home>");

    let mut zw = ZipWriter::new(writer);
    zw.start_file("Home.xml", SimpleFileOptions::default())?;
    zw.write_all(xml.as_bytes())?;
    zw.finish()?;
    Ok(())
}

/// Imported texture entry from a Sweet Home 3D `.sh3t` texture library (FR-32).
#[derive(Debug, Clone, PartialEq)]
pub struct ImportedTexture {
    pub id: String,
    pub name: String,
    pub category: String,
    pub image_path: PathBuf,
    pub width_m: f64,
    pub height_m: f64,
}

fn parse_java_properties(text: &str) -> HashMap<String, String> {
    let mut map = HashMap::new();
    for raw in text.lines() {
        let line = raw.trim();
        if line.is_empty() || line.starts_with('#') || line.starts_with('!') {
            continue;
        }
        if let Some((k, v)) = line.split_once('=').or_else(|| line.split_once(':')) {
            map.insert(k.trim().to_string(), v.trim().to_string());
        }
    }
    map
}

fn safe_archive_rel_path(raw: &str) -> Option<PathBuf> {
    let normalized = raw.replace('\\', "/");
    let mut clean = PathBuf::new();
    for comp in Path::new(normalized.trim_start_matches('/')).components() {
        match comp {
            std::path::Component::Normal(c) => clean.push(c),
            std::path::Component::CurDir => {}
            std::path::Component::ParentDir
            | std::path::Component::RootDir
            | std::path::Component::Prefix(_) => return None,
        }
    }
    (!clean.as_os_str().is_empty()).then_some(clean)
}

fn extract_sh3_archive_and_read_props(
    path: &Path,
    lib_dir: &Path,
    props_filename: &str,
) -> Result<String, CoreError> {
    let file = std::fs::File::open(path)?;
    let mut archive = ZipArchive::new(file)?;
    std::fs::create_dir_all(lib_dir)?;

    let mut props_text = String::new();
    for i in 0..archive.len() {
        let mut entry = archive.by_index(i)?;
        if entry.name().ends_with(props_filename) {
            entry.read_to_string(&mut props_text)?;
            break;
        }
    }
    if props_text.is_empty() {
        return Err(CoreError::Io(std::io::Error::new(
            std::io::ErrorKind::InvalidData,
            format!("Missing {props_filename} in archive"),
        )));
    }

    for i in 0..archive.len() {
        let mut entry = archive.by_index(i)?;
        if entry.is_dir() {
            continue;
        }
        let Some(rel) = safe_archive_rel_path(entry.name()) else {
            continue;
        };
        let dest = lib_dir.join(rel);
        if let Some(parent) = dest.parent() {
            std::fs::create_dir_all(parent)?;
        }
        let mut out = std::fs::File::create(&dest)?;
        std::io::copy(&mut entry, &mut out)?;
    }

    Ok(props_text)
}

/// Import a Sweet Home 3D `.sh3f` furniture library ZIP (`PluginFurnitureCatalog.properties`) into `lib_dir` (FR-32).
pub fn import_sh3f_library(path: &Path, lib_dir: &Path) -> Result<Vec<CatalogItem>, CoreError> {
    let props_text =
        extract_sh3_archive_and_read_props(path, lib_dir, "PluginFurnitureCatalog.properties")?;

    let props = parse_java_properties(&props_text);
    let mut items = Vec::new();
    for idx in 1..=512 {
        let Some(name) = props.get(&format!("name#{idx}")) else {
            if idx > 16 {
                break;
            }
            continue;
        };
        let id = props
            .get(&format!("id#{idx}"))
            .cloned()
            .unwrap_or_else(|| format!("sh3f-{idx}"));
        let width = props
            .get(&format!("width#{idx}"))
            .and_then(|v| v.parse::<f64>().ok())
            .unwrap_or(100.0)
            / 100.0;
        let depth = props
            .get(&format!("depth#{idx}"))
            .and_then(|v| v.parse::<f64>().ok())
            .unwrap_or(60.0)
            / 100.0;
        let height = props
            .get(&format!("height#{idx}"))
            .and_then(|v| v.parse::<f64>().ok())
            .unwrap_or(80.0)
            / 100.0;
        let elevation = props
            .get(&format!("elevation#{idx}"))
            .and_then(|v| v.parse::<f64>().ok())
            .unwrap_or(0.0)
            / 100.0;
        let is_door_win = props
            .get(&format!("doorOrWindow#{idx}"))
            .is_some_and(|v| v.eq_ignore_ascii_case("true"));
        let model_rel = props
            .get(&format!("model#{idx}"))
            .map(|m| lib_dir.join(m.trim_start_matches('/')).to_string_lossy().into_owned());

        items.push(CatalogItem {
            id,
            name_de: name.clone(),
            name_en: name.clone(),
            category: if is_door_win {
                CatalogCategory::Door
            } else {
                CatalogCategory::Furniture
            },
            default_width: width.max(0.1),
            default_height: height.max(0.1),
            default_depth: depth.max(0.1),
            default_elevation: elevation,
            asset_id: model_rel,
        });
    }
    Ok(items)
}

/// Import a Sweet Home 3D `.sh3t` texture library ZIP (`PluginTexturesCatalog.properties`) into `lib_dir` (FR-32).
pub fn import_sh3t_library(path: &Path, lib_dir: &Path) -> Result<Vec<ImportedTexture>, CoreError> {
    let props_text =
        extract_sh3_archive_and_read_props(path, lib_dir, "PluginTexturesCatalog.properties")?;

    let props = parse_java_properties(&props_text);
    let mut textures = Vec::new();
    for idx in 1..=512 {
        let Some(name) = props.get(&format!("name#{idx}")) else {
            if idx > 16 {
                break;
            }
            continue;
        };
        let id = props
            .get(&format!("id#{idx}"))
            .cloned()
            .unwrap_or_else(|| format!("sh3t-{idx}"));
        let category = props
            .get(&format!("category#{idx}"))
            .cloned()
            .unwrap_or_else(|| "General".into());
        let image_rel = props
            .get(&format!("image#{idx}"))
            .map(|s| s.trim_start_matches('/').to_string())
            .unwrap_or_default();
        let width_m = props
            .get(&format!("width#{idx}"))
            .and_then(|v| v.parse::<f64>().ok())
            .unwrap_or(100.0)
            / 100.0;
        let height_m = props
            .get(&format!("height#{idx}"))
            .and_then(|v| v.parse::<f64>().ok())
            .unwrap_or(100.0)
            / 100.0;
        textures.push(ImportedTexture {
            id,
            name: name.clone(),
            category,
            image_path: lib_dir.join(image_rel),
            width_m,
            height_m,
        });
    }
    Ok(textures)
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

        let mut out_buf = Cursor::new(Vec::new());
        export_sh3d_to_writer(&proj, &mut out_buf).unwrap();
        out_buf.set_position(0);
        let roundtrip = import_sh3d_from_reader(out_buf).unwrap();
        assert_eq!(roundtrip.name, "Test Villa");
        assert_eq!(roundtrip.walls.len(), 1);
    }

    #[test]
    fn imports_sh3f_and_sh3t_catalog_libraries() {
        let dir = std::env::temp_dir().join("homely_sh3_lib_test");
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();

        let sh3f_path = dir.join("test.sh3f");
        {
            let file = std::fs::File::create(&sh3f_path).unwrap();
            let mut zw = ZipWriter::new(file);
            zw.start_file("PluginFurnitureCatalog.properties", SimpleFileOptions::default())
                .unwrap();
            zw.write_all(b"id#1=chair1\nname#1=Oak Chair\nwidth#1=55\ndepth#1=55\nheight#1=90\nmodel#1=/chair/chair.obj\n")
                .unwrap();
            zw.start_file("chair/chair.obj", SimpleFileOptions::default()).unwrap();
            zw.write_all(b"v 0 0 0\n").unwrap();
            zw.finish().unwrap();
        }
        let furn = import_sh3f_library(&sh3f_path, &dir.join("out_f")).unwrap();
        assert_eq!(furn.len(), 1);
        assert_eq!(furn[0].name_en, "Oak Chair");

        let sh3t_path = dir.join("test.sh3t");
        {
            let file = std::fs::File::create(&sh3t_path).unwrap();
            let mut zw = ZipWriter::new(file);
            zw.start_file("PluginTexturesCatalog.properties", SimpleFileOptions::default())
                .unwrap();
            zw.write_all(b"id#1=tex1\nname#1=Red Brick\ncategory#1=Wall\nimage#1=/tex/brick.png\nwidth#1=120\nheight#1=120\n")
                .unwrap();
            zw.start_file("tex/brick.png", SimpleFileOptions::default()).unwrap();
            zw.write_all(b"PNG").unwrap();
            zw.finish().unwrap();
        }
        let texs = import_sh3t_library(&sh3t_path, &dir.join("out_t")).unwrap();
        assert_eq!(texs.len(), 1);
        assert_eq!(texs[0].name, "Red Brick");

        let _ = std::fs::remove_dir_all(&dir);
    }
}
