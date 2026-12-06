//! Local & cloud AI asset generation: Model Manager, `diffusion.cpp`, `trellis.cpp`,
//! and ComfyUI REST/Job-Queue backend with SHA-256 cache (FR-21..FR-24).

use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::collections::HashMap;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

/// Hardware VRAM capability assessment for local AI inference (FR-21).
#[derive(Debug, Clone, PartialEq)]
pub struct VramAssessment {
    pub vram_mb: u32,
    pub sufficient_for_local: bool,
    pub recommendation: String,
}

pub fn assess_vram_for_ai(vram_mb: u32) -> VramAssessment {
    if vram_mb >= 6144 {
        VramAssessment {
            vram_mb,
            sufficient_for_local: true,
            recommendation: format!(
                "{vram_mb} MB VRAM detected — local Vulkan inference (diffusion.cpp / trellis.cpp) is supported."
            ),
        }
    } else {
        VramAssessment {
            vram_mb,
            sufficient_for_local: false,
            recommendation: format!(
                "Only {vram_mb} MB VRAM detected (< 6 GB). CPU fallback is slow; connecting a remote/cloud ComfyUI API is strongly recommended."
            ),
        }
    }
}

/// Managed binary or model weight entry (FR-21).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ManagedModelEntry {
    pub id: String,
    pub name: String,
    pub kind: String,
    pub filename: String,
    pub expected_sha256: String,
    pub download_url: String,
}

pub fn default_managed_models() -> Vec<ManagedModelEntry> {
    vec![
        ManagedModelEntry {
            id: "diffusion-cpp".into(),
            name: "diffusion.cpp (Vulkan Binary)".into(),
            kind: "binary".into(),
            filename: if cfg!(windows) {
                "sd-vulkan.exe".into()
            } else {
                "sd-vulkan".into()
            },
            expected_sha256: String::new(),
            download_url: "https://github.com/leejet/stable-diffusion.cpp/releases".into(),
        },
        ManagedModelEntry {
            id: "trellis-cpp".into(),
            name: "trellis.cpp (Image-to-3D Binary)".into(),
            kind: "binary".into(),
            filename: if cfg!(windows) {
                "trellis-cli.exe".into()
            } else {
                "trellis-cli".into()
            },
            expected_sha256: String::new(),
            download_url: "https://github.com/microsoft/TRELLIS".into(),
        },
    ]
}

/// Compute lowercase hex SHA-256 of bytes or a file on disk (FR-21).
pub fn sha256_bytes(data: &[u8]) -> String {
    let mut hasher = Sha256::new();
    hasher.update(data);
    format!("{:x}", hasher.finalize())
}

pub fn verify_file_sha256(path: &Path, expected_hex: &str) -> Result<bool, String> {
    let mut file = std::fs::File::open(path).map_err(|e| e.to_string())?;
    let mut hasher = Sha256::new();
    let mut buf = [0u8; 8192];
    loop {
        let n = file.read(&mut buf).map_err(|e| e.to_string())?;
        if n == 0 {
            break;
        }
        hasher.update(&buf[..n]);
    }
    let actual = format!("{:x}", hasher.finalize());
    if expected_hex.trim().is_empty() {
        return Ok(true);
    }
    Ok(actual.eq_ignore_ascii_case(expected_hex.trim()))
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum AiBackendKind {
    LocalSubprocess,
    ComfyUi,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum AiTaskKind {
    TexturePbr,
    ImageTo3d,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct AiGenerationRequest {
    pub kind: AiTaskKind,
    pub backend: AiBackendKind,
    pub prompt: String,
    pub reference_image: Option<PathBuf>,
    pub comfy_url: String,
    pub timeout_secs: u64,
}

impl AiGenerationRequest {
    pub fn cache_key(&self) -> String {
        let raw = format!(
            "{:?}|{:?}|{}|{}",
            self.kind,
            self.backend,
            self.prompt.trim(),
            self.reference_image
                .as_ref()
                .map(|p| p.to_string_lossy().into_owned())
                .unwrap_or_default()
        );
        sha256_bytes(raw.as_bytes())
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub enum AiJobStatus {
    Queued,
    Running,
    Completed { output_path: PathBuf, from_cache: bool },
    Cancelled,
    Failed(String),
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct AiJob {
    pub id: String,
    pub request: AiGenerationRequest,
    pub status: AiJobStatus,
}

/// Unified trait for AI texture & 3D mesh generation backends (FR-24).
pub trait AssetGeneratorBackend: Send + Sync {
    fn generate(
        &self,
        req: &AiGenerationRequest,
        out_dir: &Path,
        cancel: &AtomicBool,
    ) -> Result<PathBuf, String>;
}

/// Build a ComfyUI `/prompt` workflow payload for texture or image-to-3D generation.
pub fn build_comfyui_workflow(req: &AiGenerationRequest) -> Value {
    match req.kind {
        AiTaskKind::TexturePbr => json!({
            "prompt": {
                "3": {
                    "class_type": "KSampler",
                    "inputs": { "seed": 42, "steps": 20, "cfg": 7.5, "sampler_name": "euler", "positive": ["6", 0] }
                },
                "6": {
                    "class_type": "CLIPTextEncode",
                    "inputs": { "text": format!("seamless pbr texture, {}", req.prompt) }
                }
            }
        }),
        AiTaskKind::ImageTo3d => json!({
            "prompt": {
                "1": {
                    "class_type": "TrellisImageTo3D",
                    "inputs": {
                        "image": req.reference_image.as_ref().map(|p| p.to_string_lossy().into_owned()).unwrap_or_default(),
                        "prompt": req.prompt
                    }
                }
            }
        }),
    }
}

/// ComfyUI REST client backend (FR-24).
pub struct ComfyUiBackend;

impl AssetGeneratorBackend for ComfyUiBackend {
    fn generate(
        &self,
        req: &AiGenerationRequest,
        out_dir: &Path,
        cancel: &AtomicBool,
    ) -> Result<PathBuf, String> {
        if cancel.load(Ordering::Relaxed) {
            return Err("Cancelled".into());
        }
        let base = req.comfy_url.trim().trim_end_matches('/');
        if base.is_empty() {
            return Err("ComfyUI URL is empty".into());
        }
        let workflow = build_comfyui_workflow(req);
        let post_url = format!("{base}/prompt");
        let resp = ureq::post(&post_url)
            .set("Content-Type", "application/json")
            .timeout(std::time::Duration::from_secs(req.timeout_secs.max(5)))
            .send_string(&workflow.to_string())
            .map_err(|e| format!("ComfyUI POST /prompt failed: {e}"))?;
        let val: Value = serde_json::from_reader(resp.into_reader()).map_err(|e| e.to_string())?;
        let prompt_id = val
            .get("prompt_id")
            .and_then(|v| v.as_str())
            .ok_or_else(|| "ComfyUI did not return prompt_id".to_string())?;

        let start = std::time::Instant::now();
        let history_url = format!("{base}/history/{prompt_id}");
        while start.elapsed().as_secs() < req.timeout_secs.max(5) {
            if cancel.load(Ordering::Relaxed) {
                return Err("Cancelled".into());
            }
            if let Ok(h_resp) = ureq::get(&history_url).call() {
                if let Ok(h_val) = serde_json::from_reader::<_, Value>(h_resp.into_reader()) {
                    if let Some(entry) = h_val.get(prompt_id) {
                        std::fs::create_dir_all(out_dir).map_err(|e| e.to_string())?;
                        let out_file = out_dir.join(format!("{prompt_id}.json"));
                        std::fs::write(
                            &out_file,
                            serde_json::to_string_pretty(entry).unwrap_or_default(),
                        )
                        .map_err(|e| e.to_string())?;
                        return Ok(out_file);
                    }
                }
            }
            std::thread::sleep(std::time::Duration::from_millis(400));
        }
        Err("ComfyUI job timed out".into())
    }
}

/// Local subprocess backend (`diffusion.cpp` / `trellis.cpp`) (FR-22, FR-23).
pub struct LocalSubprocessBackend {
    pub models_dir: PathBuf,
}

impl AssetGeneratorBackend for LocalSubprocessBackend {
    fn generate(
        &self,
        req: &AiGenerationRequest,
        out_dir: &Path,
        cancel: &AtomicBool,
    ) -> Result<PathBuf, String> {
        if cancel.load(Ordering::Relaxed) {
            return Err("Cancelled".into());
        }
        std::fs::create_dir_all(out_dir).map_err(|e| e.to_string())?;
        let (bin_name, args, out_file) = match req.kind {
            AiTaskKind::TexturePbr => {
                let bin = self.models_dir.join(if cfg!(windows) {
                    "sd-vulkan.exe"
                } else {
                    "sd-vulkan"
                });
                let out = out_dir.join("albedo.png");
                let a = vec![
                    "-p".to_string(),
                    format!("seamless texture {}", req.prompt),
                    "-o".to_string(),
                    out.to_string_lossy().into_owned(),
                ];
                (bin, a, out)
            }
            AiTaskKind::ImageTo3d => {
                let bin = self.models_dir.join(if cfg!(windows) {
                    "trellis-cli.exe"
                } else {
                    "trellis-cli"
                });
                let out = out_dir.join("model.glb");
                let img = req
                    .reference_image
                    .as_ref()
                    .map(|p| p.to_string_lossy().into_owned())
                    .unwrap_or_default();
                let a = vec![
                    "--image".to_string(),
                    img,
                    "--output".to_string(),
                    out.to_string_lossy().into_owned(),
                ];
                (bin, a, out)
            }
        };

        if !bin_name.exists() {
            return Err(format!(
                "Local AI binary not found at {}. Download it in Model Manager or switch to ComfyUI.",
                bin_name.display()
            ));
        }

        let status = std::process::Command::new(&bin_name)
            .args(&args)
            .status()
            .map_err(|e| format!("Failed to launch {}: {e}", bin_name.display()))?;
        if !status.success() {
            return Err(format!("Process exited with status {status}"));
        }
        Ok(out_file)
    }
}

/// Thread-safe async AI job queue with SHA-256 result caching & cancellation (FR-24).
pub struct AiJobQueue {
    pub jobs: Arc<Mutex<Vec<AiJob>>>,
    cache_index: Arc<Mutex<HashMap<String, PathBuf>>>,
    cancel_flags: Arc<Mutex<HashMap<String, Arc<AtomicBool>>>>,
    cache_dir: PathBuf,
    models_dir: PathBuf,
}

impl Default for AiJobQueue {
    fn default() -> Self {
        Self::new(PathBuf::from("cache/ai"), PathBuf::from("models"))
    }
}

impl AiJobQueue {
    pub fn new(cache_dir: PathBuf, models_dir: PathBuf) -> Self {
        Self {
            jobs: Arc::new(Mutex::new(Vec::new())),
            cache_index: Arc::new(Mutex::new(HashMap::new())),
            cancel_flags: Arc::new(Mutex::new(HashMap::new())),
            cache_dir,
            models_dir,
        }
    }

    pub fn submit(&self, req: AiGenerationRequest) -> String {
        let key = req.cache_key();
        let id = format!("ai-job-{}", &key[..8]);

        if let Ok(cache) = self.cache_index.lock() {
            if let Some(existing) = cache.get(&key) {
                if existing.exists() {
                    if let Ok(mut jobs) = self.jobs.lock() {
                        jobs.push(AiJob {
                            id: id.clone(),
                            request: req,
                            status: AiJobStatus::Completed {
                                output_path: existing.clone(),
                                from_cache: true,
                            },
                        });
                    }
                    return id;
                }
            }
        }

        let cancel = Arc::new(AtomicBool::new(false));
        if let Ok(mut flags) = self.cancel_flags.lock() {
            flags.insert(id.clone(), cancel.clone());
        }
        if let Ok(mut jobs) = self.jobs.lock() {
            jobs.push(AiJob {
                id: id.clone(),
                request: req.clone(),
                status: AiJobStatus::Running,
            });
        }

        let jobs_arc = self.jobs.clone();
        let cache_arc = self.cache_index.clone();
        let out_dir = self.cache_dir.join(&key[..16]);
        let models_dir = self.models_dir.clone();
        let job_id = id.clone();

        std::thread::Builder::new()
            .name("homely-ai-job".into())
            .spawn(move || {
                let res = match req.backend {
                    AiBackendKind::ComfyUi => ComfyUiBackend.generate(&req, &out_dir, &cancel),
                    AiBackendKind::LocalSubprocess => {
                        LocalSubprocessBackend { models_dir }.generate(&req, &out_dir, &cancel)
                    }
                };
                let final_status = if cancel.load(Ordering::Relaxed) {
                    AiJobStatus::Cancelled
                } else {
                    match res {
                        Ok(output_path) => {
                            if let Ok(mut cache) = cache_arc.lock() {
                                cache.insert(key, output_path.clone());
                            }
                            AiJobStatus::Completed {
                                output_path,
                                from_cache: false,
                            }
                        }
                        Err(e) => AiJobStatus::Failed(e),
                    }
                };
                if let Ok(mut jobs) = jobs_arc.lock() {
                    if let Some(j) = jobs.iter_mut().find(|j| j.id == job_id) {
                        j.status = final_status;
                    }
                }
            })
            .ok();

        id
    }

    pub fn cancel(&self, job_id: &str) {
        if let Ok(flags) = self.cancel_flags.lock() {
            if let Some(flag) = flags.get(job_id) {
                flag.store(true, Ordering::Relaxed);
            }
        }
        if let Ok(mut jobs) = self.jobs.lock() {
            if let Some(j) = jobs.iter_mut().find(|j| j.id == job_id) {
                j.status = AiJobStatus::Cancelled;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn vram_check_sha256_and_comfyui_workflow_work() {
        assert!(!assess_vram_for_ai(4096).sufficient_for_local);
        assert!(assess_vram_for_ai(8192).sufficient_for_local);

        let hash = sha256_bytes(b"homely3d");
        assert_eq!(hash.len(), 64);

        let req = AiGenerationRequest {
            kind: AiTaskKind::TexturePbr,
            backend: AiBackendKind::ComfyUi,
            prompt: "oak parquet".into(),
            reference_image: None,
            comfy_url: "http://127.0.0.1:8188".into(),
            timeout_secs: 30,
        };
        let wf = build_comfyui_workflow(&req);
        assert!(wf["prompt"]["6"]["inputs"]["text"]
            .as_str()
            .unwrap()
            .contains("oak parquet"));
    }
}
