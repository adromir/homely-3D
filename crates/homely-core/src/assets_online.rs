//! Online open-licensed (CC0 / CC-BY) asset catalog & downloader (FR-31).
//!
//! Integrates official APIs for Poly Haven (`api.polyhaven.com`), ambientCG
//! (`ambientcg.com/api/v2/full_json`), and user-configured JSON feeds.

use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::path::{Path, PathBuf};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum OnlineSource {
    PolyHavenTextures,
    PolyHavenModels,
    AmbientCgMaterials,
    CustomFeed,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct OnlineAssetEntry {
    pub id: String,
    pub name: String,
    pub source: OnlineSource,
    pub license: String,
    pub kind: String,
    pub download_url: String,
}

/// Parse Poly Haven `/assets` JSON object response into [`OnlineAssetEntry`] items (CC0).
pub fn parse_polyhaven_assets(json: &Value, is_model: bool) -> Vec<OnlineAssetEntry> {
    let Some(obj) = json.as_object() else {
        return Vec::new();
    };
    let source = if is_model {
        OnlineSource::PolyHavenModels
    } else {
        OnlineSource::PolyHavenTextures
    };
    let kind = if is_model { "model" } else { "texture" }.to_string();
    obj.iter()
        .take(50)
        .map(|(id, meta)| {
            let name = meta
                .get("name")
                .and_then(|v| v.as_str())
                .unwrap_or(id)
                .to_string();
            OnlineAssetEntry {
                id: id.clone(),
                name,
                source,
                license: "CC0".into(),
                kind: kind.clone(),
                download_url: format!("https://api.polyhaven.com/files/{id}"),
            }
        })
        .collect()
}

/// Parse ambientCG `/api/v2/full_json` response into [`OnlineAssetEntry`] items (CC0).
pub fn parse_ambientcg_assets(json: &Value) -> Vec<OnlineAssetEntry> {
    let Some(arr) = json.get("foundAssets").and_then(|v| v.as_array()) else {
        return Vec::new();
    };
    arr.iter()
        .filter_map(|item| {
            let id = item.get("assetId")?.as_str()?.to_string();
            let name = item
                .get("displayName")
                .and_then(|v| v.as_str())
                .unwrap_or(&id)
                .to_string();
            let dl = item
                .get("downloadLink")
                .and_then(|v| v.as_str())
                .map(|s| s.to_string())
                .unwrap_or_else(|| {
                    format!("https://ambientcg.com/get?file={id}_1K-PNG.zip")
                });
            Some(OnlineAssetEntry {
                id,
                name,
                source: OnlineSource::AmbientCgMaterials,
                license: "CC0".into(),
                kind: "texture".into(),
                download_url: dl,
            })
        })
        .collect()
}

/// Parse a custom curated JSON feed (`[{"id","name","license","kind","download_url"}]`)
/// enforcing open licenses (`CC0`, `CC-BY`).
pub fn parse_custom_feed(json: &Value) -> Vec<OnlineAssetEntry> {
    let Some(arr) = json.as_array() else {
        return Vec::new();
    };
    arr.iter()
        .filter_map(|item| {
            let license = item.get("license")?.as_str()?.to_string();
            let lic_upper = license.to_ascii_uppercase();
            if !lic_upper.contains("CC0") && !lic_upper.contains("CC-BY") {
                return None;
            }
            Some(OnlineAssetEntry {
                id: item.get("id")?.as_str()?.to_string(),
                name: item.get("name")?.as_str()?.to_string(),
                source: OnlineSource::CustomFeed,
                license,
                kind: item
                    .get("kind")
                    .and_then(|v| v.as_str())
                    .unwrap_or("asset")
                    .to_string(),
                download_url: item.get("download_url")?.as_str()?.to_string(),
            })
        })
        .collect()
}

fn validate_http_url(raw: &str) -> Result<&str, String> {
    let u = raw.trim();
    if u.starts_with("https://") || u.starts_with("http://") {
        Ok(u)
    } else {
        Err("Only http:// and https:// URLs are allowed".into())
    }
}

/// Fetch catalog entries from the selected official open API or custom feed URL.
pub fn fetch_online_catalog(
    source: OnlineSource,
    custom_url: Option<&str>,
) -> Result<Vec<OnlineAssetEntry>, String> {
    let url = match source {
        OnlineSource::PolyHavenTextures => "https://api.polyhaven.com/assets?t=textures",
        OnlineSource::PolyHavenModels => "https://api.polyhaven.com/assets?t=models",
        OnlineSource::AmbientCgMaterials => {
            "https://ambientcg.com/api/v2/full_json?type=Material&limit=30"
        }
        OnlineSource::CustomFeed => {
            let u = custom_url
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .ok_or_else(|| "Custom feed URL is empty".to_string())?;
            validate_http_url(u)?
        }
    };

    let resp = ureq::get(url)
        .set("User-Agent", "Homely3D/0.1")
        .call()
        .map_err(|e| format!("HTTP request failed: {e}"))?;
    let val: Value = serde_json::from_reader(resp.into_reader())
        .map_err(|e| format!("Invalid JSON response: {e}"))?;

    Ok(match source {
        OnlineSource::PolyHavenTextures => parse_polyhaven_assets(&val, false),
        OnlineSource::PolyHavenModels => parse_polyhaven_assets(&val, true),
        OnlineSource::AmbientCgMaterials => parse_ambientcg_assets(&val),
        OnlineSource::CustomFeed => parse_custom_feed(&val),
    })
}

/// Download an [`OnlineAssetEntry`] into `dest_dir` and return the saved file path.
pub fn download_online_asset(entry: &OnlineAssetEntry, dest_dir: &Path) -> Result<PathBuf, String> {
    let dl_url = validate_http_url(&entry.download_url)?;
    std::fs::create_dir_all(dest_dir).map_err(|e| e.to_string())?;
    let safe_id: String = entry
        .id
        .chars()
        .map(|c| if c.is_ascii_alphanumeric() || c == '-' || c == '_' { c } else { '_' })
        .collect();
    let ext = if dl_url.ends_with(".zip") {
        "zip"
    } else if dl_url.ends_with(".glb") {
        "glb"
    } else if dl_url.contains("api.polyhaven.com/files") {
        "json"
    } else {
        "bin"
    };
    let out_path = dest_dir.join(format!("{safe_id}.{ext}"));
    let resp = ureq::get(dl_url)
        .set("User-Agent", "Homely3D/0.1")
        .call()
        .map_err(|e| format!("Download failed: {e}"))?;
    let mut reader = resp.into_reader();
    let mut file = std::fs::File::create(&out_path).map_err(|e| e.to_string())?;
    std::io::copy(&mut reader, &mut file).map_err(|e| e.to_string())?;
    Ok(out_path)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn parses_polyhaven_ambientcg_and_cc_filtered_custom_feeds() {
        let ph = json!({
            "oak_veneer_01": { "name": "Oak Veneer 01" }
        });
        let ph_list = parse_polyhaven_assets(&ph, false);
        assert_eq!(ph_list.len(), 1);
        assert_eq!(ph_list[0].license, "CC0");

        let acg = json!({
            "foundAssets": [{ "assetId": "Wood049", "displayName": "Wood 049" }]
        });
        let acg_list = parse_ambientcg_assets(&acg);
        assert_eq!(acg_list.len(), 1);
        assert!(acg_list[0].download_url.contains("Wood049"));

        let custom = json!([
            { "id": "a1", "name": "Free Chair", "license": "CC-BY-4.0", "kind": "model", "download_url": "https://example.com/chair.glb" },
            { "id": "a2", "name": "Proprietary", "license": "All Rights Reserved", "kind": "model", "download_url": "https://example.com/prop.glb" }
        ]);
        let custom_list = parse_custom_feed(&custom);
        assert_eq!(custom_list.len(), 1);
        assert_eq!(custom_list[0].id, "a1");
    }
}
