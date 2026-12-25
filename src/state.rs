use crate::ai::autotune;
use crate::ai::hardware::{detect_hardware, HardwareInfo, PerfProfile};
use crate::ai::runtime::AiManager;
use crate::backup::BackupController;
use crate::config::AppConfig;
use crate::pipeline::worker::PipelineController;
use crate::search::fulltext::FullTextIndex;
use crate::search::geo::OfflineGeocoder;
use crate::search::vector::VectorIndex;
use crate::storage::db::Database;
use crate::storage::pack::PackStore;
use anyhow::Result;
use parking_lot::RwLock;
use serde::{Deserialize, Serialize};
use std::net::{Ipv4Addr, UdpSocket};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use tokio::sync::{broadcast, watch};

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct LiveEvent {
    pub kind: String,
    pub payload: serde_json::Value,
}

pub struct AppState {
    pub cfg: AppConfig,
    pub hardware: HardwareInfo,
    pub perf: RwLock<PerfProfile>,
    pub autotune_lock: tokio::sync::Mutex<()>,
    pub allow_lan: AtomicBool,
    pub rebind_tx: watch::Sender<u64>,
    pub db: Arc<Database>,
    pub thumb_pack: Arc<PackStore>,
    pub preview_pack: Arc<PackStore>,
    pub face_pack: Arc<PackStore>,
    pub clip_vectors: Arc<VectorIndex>,
    pub video_clip_vectors: Arc<VectorIndex>,
    pub visual_vectors: Arc<VectorIndex>,
    pub face_vectors: Arc<VectorIndex>,
    pub fulltext: Arc<FullTextIndex>,
    pub geocoder: Arc<OfflineGeocoder>,
    pub ai: Arc<AiManager>,
    pub pipeline: Arc<PipelineController>,
    pub backup: Arc<BackupController>,
    pub events: broadcast::Sender<LiveEvent>,
}

impl AppState {
    pub fn initialize(cfg: AppConfig) -> Result<Arc<Self>> {
        let db = Arc::new(Database::open(&cfg.db_path)?);
        let _ = db.reset_running_jobs();
        cleanup_stale_direct_uploads(&cfg.uploads_dir);

        let hardware = detect_hardware(cfg.models_root());
        let profile_key = PerfProfile::db_key(&hardware.machine_id);
        let mut active_profile = db
            .get_setting(&profile_key)
            .ok()
            .flatten()
            .and_then(|raw| serde_json::from_str::<PerfProfile>(&raw).ok())
            .map(|p| p.sanitized(&hardware))
            .unwrap_or_else(|| PerfProfile::heuristic(&hardware));

        let thumb_pack = Arc::new(PackStore::open(&cfg.packs_dir, "thumbs")?);
        let preview_pack = Arc::new(PackStore::open(&cfg.packs_dir, "previews")?);
        let face_pack = Arc::new(PackStore::open(&cfg.packs_dir, "faces")?);

        let clip_vectors = Arc::new(VectorIndex::open(cfg.vectors_dir.join("clip.lvec"))?);
        let video_clip_vectors =
            Arc::new(VectorIndex::open(cfg.vectors_dir.join("video_clip.lvec"))?);
        let visual_vectors = Arc::new(VectorIndex::open(cfg.vectors_dir.join("visual.lvec"))?);
        let face_vectors = Arc::new(VectorIndex::open(cfg.vectors_dir.join("face.lvec"))?);

        let fulltext = Arc::new(FullTextIndex::open(&cfg.fulltext_dir)?);
        let geocoder = Arc::new(OfflineGeocoder::load(&cfg.geo_dir()));

        let ai = if cfg.autotune {
            tracing::info!("--autotune requested: running live hardware calibration before model load...");
            let mgr = AiManager::init_env_only(&cfg);
            match autotune::run_autotune(mgr.env(), &cfg, &hardware) {
                Ok(report) => {
                    tracing::info!(
                        "Autotune complete in {:.1}s -> selected {} (tps={:?}, vector={}T)",
                        report.elapsed_sec,
                        report.selected_profile.clip_backend,
                        report.selected_profile.measured_tps,
                        report.vector_threads
                    );
                    active_profile = report.selected_profile.sanitized(&hardware);
                    if let Ok(json) = serde_json::to_string(&active_profile) {
                        let _ = db.set_setting(&profile_key, &json);
                    }
                }
                Err(e) => {
                    tracing::warn!("Startup autotune failed ({e}), falling back to profile");
                }
            }
            mgr.reload_models(&active_profile);
            Arc::new(mgr)
        } else {
            Arc::new(AiManager::new(&cfg, &active_profile))
        };

        let saved_mode = db
            .get_setting("throttle_mode")
            .ok()
            .flatten()
            .unwrap_or_else(|| "balanced".to_string());
        let pipeline = Arc::new(PipelineController::new(
            &saved_mode,
            active_profile.turbo_workers(),
        ));

        // LAN access setting: explicit CLI `--host` / `--local-only` overrides saved DB preference;
        // otherwise default to `true` (0.0.0.0) so devices on the local LAN can connect out of the box!
        let initial_allow_lan = match cfg.host_override.as_deref() {
            Some(h) => !is_loopback_host(h),
            None => db
                .get_setting("allow_lan")
                .ok()
                .flatten()
                .map(|v| !matches!(v.to_lowercase().as_str(), "0" | "false" | "off" | "no"))
                .unwrap_or(true),
        };
        let (rebind_tx, _) = watch::channel(0u64);
        let (events, _) = broadcast::channel(256);
        let backup = Arc::new(BackupController::new());

        let state = Arc::new(Self {
            cfg,
            hardware,
            perf: RwLock::new(active_profile.clone()),
            autotune_lock: tokio::sync::Mutex::new(()),
            allow_lan: AtomicBool::new(initial_allow_lan),
            rebind_tx,
            db,
            thumb_pack,
            preview_pack,
            face_pack,
            clip_vectors,
            video_clip_vectors,
            visual_vectors,
            face_vectors,
            fulltext,
            geocoder,
            ai,
            pipeline,
            backup,
            events,
        });

        state.apply_vector_threads(active_profile.vector_threads);
        Ok(state)
    }

    pub fn current_perf(&self) -> PerfProfile {
        self.perf.read().clone()
    }

    pub fn apply_vector_threads(&self, threads: usize) {
        let n = threads.clamp(1, self.hardware.logical_cores.max(1).min(16));
        if let Ok(pool) = rayon::ThreadPoolBuilder::new()
            .num_threads(n)
            .thread_name(|i| format!("lumina-vec-{i}"))
            .build()
        {
            let shared = Arc::new(pool);
            self.clip_vectors.set_thread_pool(Arc::clone(&shared));
            self.video_clip_vectors.set_thread_pool(Arc::clone(&shared));
            self.visual_vectors.set_thread_pool(Arc::clone(&shared));
            self.face_vectors.set_thread_pool(shared);
        }
    }

    /// Sanitize, optionally persist under this machine's hardware fingerprint, and hot-reload
    /// AI pools + pipeline concurrency + vector search thread pool cleanly.
    pub fn apply_perf_profile(&self, profile: PerfProfile, persist: bool) -> PerfProfile {
        let clean = profile.sanitized(&self.hardware);
        if persist {
            if let Ok(json) = serde_json::to_string(&clean) {
                let _ = self
                    .db
                    .set_setting(&PerfProfile::db_key(&self.hardware.machine_id), &json);
            }
        }
        *self.perf.write() = clean.clone();
        self.pipeline.set_turbo_workers(clean.turbo_workers());
        self.apply_vector_threads(clean.vector_threads);
        self.ai.reload_models(&clean);
        clean
    }

    pub fn emit(&self, kind: &str, payload: serde_json::Value) {
        let _ = self.events.send(LiveEvent {
            kind: kind.to_string(),
            payload,
        });
    }

    pub fn allow_lan(&self) -> bool {
        self.allow_lan.load(Ordering::Relaxed)
    }

    /// Resolve active bind host address: honors custom non-standard CLI IP if explicitly passed,
    /// otherwise switches cleanly between `0.0.0.0` (LAN) and `127.0.0.1` (local-only).
    pub fn bind_host(&self) -> String {
        if let Some(ref h) = self.cfg.host_override {
            let low = h.to_lowercase();
            if low != "0.0.0.0" && low != "127.0.0.1" && low != "localhost" && low != "::" && low != "::1" {
                return h.clone();
            }
        }
        if self.allow_lan() {
            "0.0.0.0".to_string()
        } else {
            "127.0.0.1".to_string()
        }
    }

    pub fn trigger_rebind(&self) {
        self.rebind_tx.send_modify(|v| *v = v.wrapping_add(1));
    }
}

pub fn is_loopback_host(host: &str) -> bool {
    let h = host.trim().to_lowercase();
    h == "127.0.0.1" || h == "localhost" || h == "::1"
}

/// Detect active non-loopback LAN IPv4 addresses (100% offline, zero external dependencies).
/// Filters out proxy TUN (`198.18.0.0/15`) and deprioritizes VM/virtual adapters so real
/// Wi-Fi / Ethernet LAN IPs with a default gateway always appear first.
pub fn detect_lan_ipv4s() -> Vec<String> {
    let mut gateway_lan = Vec::new();
    let mut other_lan = Vec::new();
    let mut virtual_lan = Vec::new();

    // 1. Enumerate host NIC IPv4s via OS built-in commands (locale-independent ASCII parsing)
    #[cfg(windows)]
    {
        if let Ok(out) = std::process::Command::new("ipconfig").output() {
            if out.status.success() {
                let txt = String::from_utf8_lossy(&out.stdout);
                let mut cur_virtual = false;
                let mut cur_ip: Option<Ipv4Addr> = None;
                let mut cur_has_gw = false;

                let flush = |is_virt: bool,
                             ip_opt: Option<Ipv4Addr>,
                             has_gw: bool,
                             gw_list: &mut Vec<String>,
                             oth_list: &mut Vec<String>,
                             virt_list: &mut Vec<String>| {
                    let Some(ip) = ip_opt else { return };
                    if !is_usable_lan_v4(ip) {
                        return;
                    }
                    let s = ip.to_string();
                    if is_virt {
                        if !virt_list.contains(&s) {
                            virt_list.push(s);
                        }
                    } else if has_gw {
                        if !gw_list.contains(&s) {
                            gw_list.push(s);
                        }
                    } else if !oth_list.contains(&s) {
                        oth_list.push(s);
                    }
                };

                for raw_line in txt.lines() {
                    let line = raw_line.trim();
                    if line.is_empty() {
                        continue;
                    }
                    if !raw_line.starts_with(' ') && !raw_line.starts_with('\t') && line.ends_with(':') {
                        flush(cur_virtual, cur_ip, cur_has_gw, &mut gateway_lan, &mut other_lan, &mut virtual_lan);
                        cur_ip = None;
                        cur_has_gw = false;
                        let low = line.to_lowercase();
                        cur_virtual = low.contains("vethernet")
                            || low.contains("wsl")
                            || low.contains("hyper-v")
                            || low.contains("vmware")
                            || low.contains("vmnet")
                            || low.contains("virtualbox")
                            || low.contains("virtual")
                            || low.contains("docker")
                            || low.contains("loopback")
                            || low.contains("tailscale")
                            || low.contains("zerotier")
                            || low.contains("clash")
                            || low.contains("mihomo")
                            || low.contains("sing-box")
                            || low.contains("wintun")
                            || low.contains("wireguard")
                            || low.contains("bluetooth")
                            || low.contains("tun");
                        continue;
                    }
                    if let Some((_, val)) = line.rsplit_once(':') {
                        let candidate = val.trim().split('(').next().unwrap_or("").trim();
                        if line.contains("IPv4") {
                            if let Ok(ip) = candidate.parse::<Ipv4Addr>() {
                                cur_ip = Some(ip);
                            }
                        } else if cur_ip.is_some() && !candidate.starts_with("255.") {
                            if let Ok(gw) = candidate.parse::<Ipv4Addr>() {
                                if !gw.is_unspecified() && !gw.is_loopback() {
                                    cur_has_gw = true;
                                }
                            }
                        }
                    }
                }
                flush(cur_virtual, cur_ip, cur_has_gw, &mut gateway_lan, &mut other_lan, &mut virtual_lan);
            }
        }
    }

    #[cfg(not(windows))]
    {
        if let Ok(out) = std::process::Command::new("hostname").arg("-I").output() {
            if out.status.success() {
                let txt = String::from_utf8_lossy(&out.stdout);
                for tok in txt.split_whitespace() {
                    if let Ok(ip) = tok.parse::<Ipv4Addr>() {
                        if is_usable_lan_v4(ip) {
                            let s = ip.to_string();
                            if !gateway_lan.contains(&s) {
                                gateway_lan.push(s);
                            }
                        }
                    }
                }
            }
        }
    }

    // 2. Fallback UDP outbound route probe (zero packets sent) if OS enumeration found no gateway NIC
    if gateway_lan.is_empty() {
        for probe in ["192.168.0.1:80", "10.0.0.1:80", "8.8.8.8:80"] {
            if let Ok(sock) = UdpSocket::bind("0.0.0.0:0") {
                if sock.connect(probe).is_ok() {
                    if let Ok(local) = sock.local_addr() {
                        if let std::net::IpAddr::V4(ip) = local.ip() {
                            if is_usable_lan_v4(ip) {
                                let s = ip.to_string();
                                if !gateway_lan.contains(&s) {
                                    gateway_lan.push(s);
                                }
                                break;
                            }
                        }
                    }
                }
            }
        }
    }

    let mut result = gateway_lan;
    for ip in other_lan {
        if !result.contains(&ip) {
            result.push(ip);
        }
    }
    if result.is_empty() {
        result = virtual_lan;
    }
    result
}

pub fn is_usable_lan_v4(ip: Ipv4Addr) -> bool {
    let o = ip.octets();
    // Exclude RFC 2544 benchmark / Clash & proxy TUN fake-IP space (198.18.0.0/15) and .0 network IDs
    let is_tun_fake_ip = o[0] == 198 && (o[1] == 18 || o[1] == 19);
    let is_network_zero = o[3] == 0;
    !ip.is_loopback()
        && !ip.is_unspecified()
        && !ip.is_link_local()
        && !ip.is_multicast()
        && !ip.is_broadcast()
        && !is_tun_fake_ip
        && !is_network_zero
}

/// Remove orphaned single-shot `direct_*.part` temp files left behind by hard crashes,
/// while preserving all resumable chunked `{uuid}.part` sessions across server restarts!
fn cleanup_stale_direct_uploads(uploads_dir: &std::path::Path) {
    let Ok(rd) = std::fs::read_dir(uploads_dir) else {
        return;
    };
    let cutoff = std::time::SystemTime::now()
        .checked_sub(std::time::Duration::from_secs(3600));
    for entry in rd.flatten() {
        let name = entry.file_name();
        let s = name.to_string_lossy();
        if s.starts_with("direct_") && s.ends_with(".part") {
            let stale = entry
                .metadata()
                .ok()
                .and_then(|m| m.modified().ok())
                .zip(cutoff)
                .map(|(m, c)| m < c)
                .unwrap_or(true);
            if stale {
                let _ = std::fs::remove_file(entry.path());
            }
        }
    }
}
