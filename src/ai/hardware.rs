use serde::{Deserialize, Serialize};
use std::path::Path;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct HardwareInfo {
    pub machine_id: String,
    pub os: String,
    pub cpu_name: String,
    pub logical_cores: usize,
    pub total_ram_mb: u64,
    pub gpus: Vec<String>,
    pub directml_dll_present: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PerfProfile {
    /// "heuristic" | "autotuned" | "manual"
    pub source: String,
    /// "cpu" | "directml" (DirectML applies strictly to fixed-shape SigLIP2-Img!)
    pub clip_backend: String,
    /// Fixed batch size for SigLIP2-Img when using DirectML (1 | 2 | 4 | 8)
    pub clip_batch_size: usize,
    /// Number of parallel CPU SigLIP2-Img sessions when clip_backend == "cpu"
    pub clip_workers: usize,
    /// Number of parallel CPU OCR + Face worker sessions
    pub cpu_workers: usize,
    /// ONNX intra-op threads per CPU session (1 | 2 | 4 | 8)
    pub intra_threads: usize,
    /// Rayon thread count for quantized vector index scan
    pub vector_threads: usize,
    /// Last measured throughput (photos/sec) from auto-tune
    #[serde(default)]
    pub measured_tps: Option<f64>,
    #[serde(default)]
    pub notes: Option<String>,
}

impl PerfProfile {
    /// Safe RAM- and hybrid-CPU-aware heuristic that runs cleanly on ANY machine on first boot
    /// (from 4-core 8GB N100 NAS to 16-core hybrid laptop to 32-core workstation).
    pub fn heuristic(hw: &HardwareInfo) -> Self {
        let cores = hw.logical_cores.max(1);
        let ram_gb = (hw.total_ram_mb as f64 / 1024.0).max(2.0);

        // 2 intra-threads avoids P/E-core sync cliffs on hybrid CPUs while staying fast on uniform CPUs
        let intra_threads = if cores <= 4 { 1 } else { 2 };

        // Each FP16 SigLIP2-Img session ~220 MB, OCR+Face pair ~40 MB; keep >= 3 GB headroom
        let ram_budget_mb = hw.total_ram_mb.saturating_sub(3200).max(400);
        let max_clip_by_ram = ((ram_budget_mb / 280) as usize).clamp(1, 6);
        let max_cpu_by_ram = ((ram_budget_mb / 120) as usize).clamp(1, 8);

        let ideal_workers = if cores <= 4 {
            (cores / 2).max(1)
        } else {
            (cores / 3).clamp(2, 6)
        };

        let clip_workers = ideal_workers.min(max_clip_by_ram).clamp(1, 6);
        let cpu_workers = ideal_workers.min(max_cpu_by_ram).clamp(1, 8);
        let clip_batch_size = if ram_gb >= 12.0 { 4 } else { 2 };
        let vector_threads = cores.clamp(1, 8);

        Self {
            source: "heuristic".into(),
            clip_backend: "cpu".into(),
            clip_batch_size,
            clip_workers,
            cpu_workers,
            intra_threads,
            vector_threads,
            measured_tps: None,
            notes: Some(format!(
                "按本机 {} 线程 / {:.0} GB 内存自动生成的安全默认配置（推荐点击「一键校准」实测核显与最优并发）",
                cores, ram_gb
            )),
        }
    }

    /// Clamp user-supplied or loaded parameters into safe hardware bounds to prevent OOM / invalid values.
    pub fn sanitized(mut self, hw: &HardwareInfo) -> Self {
        let cores = hw.logical_cores.max(1);
        let ram_budget_mb = hw.total_ram_mb.saturating_sub(2400).max(400);
        let max_clip_by_ram = ((ram_budget_mb / 260) as usize).clamp(1, 8);

        self.clip_backend = if self.clip_backend.eq_ignore_ascii_case("directml")
            && cfg!(target_os = "windows")
            && hw.directml_dll_present
        {
            "directml".into()
        } else {
            "cpu".into()
        };

        self.clip_batch_size = match self.clip_batch_size {
            0..=1 => 1,
            2..=3 => 2,
            4..=6 => 4,
            _ => 8,
        };
        self.intra_threads = self.intra_threads.clamp(1, cores.min(8));
        self.clip_workers = self.clip_workers.clamp(1, cores.min(max_clip_by_ram));
        self.cpu_workers = self.cpu_workers.clamp(1, cores.min(10));
        self.vector_threads = self.vector_threads.clamp(1, cores.min(16));
        self
    }

    /// Recommended max active pipeline workers for Turbo mode.
    pub fn turbo_workers(&self) -> usize {
        if self.clip_backend == "directml" {
            // Double-buffered producer-consumer: while `cpu_workers` run OCR+Face,
            // `clip_batch_size` peers keep the Fixed-Batch DirectML GPU queue saturated!
            (self.clip_batch_size + self.cpu_workers).clamp(2, 10)
        } else {
            self.clip_workers.max(self.cpu_workers).clamp(1, 10)
        }
    }

    pub fn db_key(machine_id: &str) -> String {
        format!("perf_profile:{machine_id}")
    }
}

pub fn detect_hardware(models_dir: &Path) -> HardwareInfo {
    let logical_cores = num_cpus::get().max(1);
    let total_ram_mb = detect_total_ram_mb();
    let cpu_name = detect_cpu_name();
    let gpus = detect_gpus();
    let directml_dll_present = cfg!(target_os = "windows") && models_dir.join("DirectML.dll").exists();
    let os = std::env::consts::OS.to_string();

    let fp_input = format!(
        "{}|{}|{}|{}|{}",
        os,
        cpu_name,
        logical_cores,
        total_ram_mb / 512, // round to 512MB bucket for stability
        gpus.join(",")
    );
    let hash = blake3::hash(fp_input.as_bytes()).to_hex().to_string();
    let machine_id = hash[..16].to_string();

    HardwareInfo {
        machine_id,
        os,
        cpu_name,
        logical_cores,
        total_ram_mb,
        gpus,
        directml_dll_present,
    }
}

#[cfg(windows)]
fn detect_total_ram_mb() -> u64 {
    #[repr(C)]
    struct MemoryStatusEx {
        dw_length: u32,
        dw_memory_load: u32,
        ull_total_phys: u64,
        ull_avail_phys: u64,
        ull_total_page_file: u64,
        ull_avail_page_file: u64,
        ull_total_virtual: u64,
        ull_avail_virtual: u64,
        ull_avail_extended_virtual: u64,
    }
    extern "system" {
        fn GlobalMemoryStatusEx(lp_buffer: *mut MemoryStatusEx) -> i32;
    }
    let mut ms = MemoryStatusEx {
        dw_length: std::mem::size_of::<MemoryStatusEx>() as u32,
        dw_memory_load: 0,
        ull_total_phys: 0,
        ull_avail_phys: 0,
        ull_total_page_file: 0,
        ull_avail_page_file: 0,
        ull_total_virtual: 0,
        ull_avail_virtual: 0,
        ull_avail_extended_virtual: 0,
    };
    let ok = unsafe { GlobalMemoryStatusEx(&mut ms) };
    if ok != 0 && ms.ull_total_phys > 0 {
        ms.ull_total_phys / (1024 * 1024)
    } else {
        8192
    }
}

#[cfg(not(windows))]
fn detect_total_ram_mb() -> u64 {
    if let Ok(content) = std::fs::read_to_string("/proc/meminfo") {
        for line in content.lines() {
            if let Some(rest) = line.strip_prefix("MemTotal:") {
                if let Some(kb_str) = rest.split_whitespace().next() {
                    if let Ok(kb) = kb_str.parse::<u64>() {
                        return kb / 1024;
                    }
                }
            }
        }
    }
    8192
}

#[cfg(windows)]
fn detect_cpu_name() -> String {
    if let Ok(out) = std::process::Command::new("reg")
        .args([
            "query",
            r"HKLM\HARDWARE\DESCRIPTION\System\CentralProcessor\0",
            "/v",
            "ProcessorNameString",
        ])
        .output()
    {
        if out.status.success() {
            let txt = String::from_utf8_lossy(&out.stdout);
            for line in txt.lines() {
                if let Some(idx) = line.find("REG_SZ") {
                    let name = line[idx + 6..].trim();
                    if !name.is_empty() {
                        return name.to_string();
                    }
                }
            }
        }
    }
    std::env::var("PROCESSOR_IDENTIFIER").unwrap_or_else(|_| "Unknown CPU".into())
}

#[cfg(not(windows))]
fn detect_cpu_name() -> String {
    if let Ok(content) = std::fs::read_to_string("/proc/cpuinfo") {
        for line in content.lines() {
            if let Some(rest) = line.strip_prefix("model name") {
                if let Some((_, val)) = rest.split_once(':') {
                    return val.trim().to_string();
                }
            }
        }
    }
    "Unknown CPU".into()
}

#[cfg(windows)]
fn detect_gpus() -> Vec<String> {
    let mut gpus = Vec::new();
    if let Ok(out) = std::process::Command::new("reg")
        .args([
            "query",
            r"HKLM\SYSTEM\CurrentControlSet\Control\Class\{4d36e968-e325-11ce-bfc1-08002be10318}",
            "/s",
            "/v",
            "DriverDesc",
        ])
        .output()
    {
        if out.status.success() {
            let txt = String::from_utf8_lossy(&out.stdout);
            for line in txt.lines() {
                if let Some(idx) = line.find("REG_SZ") {
                    let name = line[idx + 6..].trim();
                    let lower = name.to_lowercase();
                    if !name.is_empty()
                        && !lower.contains("virtual")
                        && !lower.contains("basic display")
                        && !gpus.iter().any(|g| g == name)
                    {
                        gpus.push(name.to_string());
                    }
                }
            }
        }
    }
    gpus
}

#[cfg(not(windows))]
fn detect_gpus() -> Vec<String> {
    Vec::new()
}
