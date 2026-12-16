use std::collections::HashMap;
use std::fs;
use std::io::{BufRead, BufReader};
use std::path::PathBuf;
use std::process::{Command, Stdio};
use std::ptr::{null, null_mut};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::Instant;

use windows_sys::Win32::System::Performance::{
    PDH_FMT_COUNTERVALUE_ITEM_W, PDH_FMT_DOUBLE, PDH_HCOUNTER, PDH_HQUERY, PdhAddEnglishCounterW,
    PdhCloseQuery, PdhCollectQueryData, PdhGetFormattedCounterArrayW, PdhOpenQueryW,
};
use windows_sys::Win32::System::SystemInformation::{
    GetLogicalProcessorInformationEx, RelationProcessorCore,
    SYSTEM_LOGICAL_PROCESSOR_INFORMATION_EX,
};

const CREATE_NO_WINDOW: u32 = 0x0800_0000;
const SENSOR_BYTES: &[u8] = include_bytes!("../sensors/FodSensors/publish/FOD.Sensors.exe");

#[derive(Clone, Debug, Default)]
pub struct SensorSnapshot {
    pub cpu_temp_c: Option<f32>,
    pub cpu_power_w: Option<f32>,
    pub gpu_temp_c: Option<f32>,
    pub gpu_hotspot_c: Option<f32>,
    pub gpu_clock_mhz: Option<f32>,
    pub gpu_memory_clock_mhz: Option<f32>,
    pub gpu_power_w: Option<f32>,
    pub gpu_voltage_v: Option<f32>,
    pub gpu_vram_used_mb: Option<f32>,
    pub gpu_vram_total_mb: Option<f32>,
    pub gpu_vram_temp_c: Option<f32>,
    pub cpu_clocks_mhz: Vec<f32>,
    pub updated: Option<Instant>,
}

impl SensorSnapshot {
    pub fn fresh(&self) -> bool {
        self.updated
            .map(|at| at.elapsed() < std::time::Duration::from_secs(4))
            .unwrap_or(false)
    }
}

pub struct SensorReader {
    snapshot: Arc<Mutex<SensorSnapshot>>,
}

impl SensorReader {
    pub fn start() -> Self {
        let snapshot = Arc::new(Mutex::new(SensorSnapshot::default()));
        let Some(exe) = find_sensor_exe() else {
            return Self { snapshot };
        };
        let mut command = Command::new(exe);
        command
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::null());
        #[cfg(windows)]
        {
            use std::os::windows::process::CommandExt;
            command.creation_flags(CREATE_NO_WINDOW);
        }
        let Ok(mut child) = command.spawn() else {
            return Self { snapshot };
        };
        let Some(stdout) = child.stdout.take() else {
            return Self { snapshot };
        };
        let thread_snapshot = Arc::clone(&snapshot);
        thread::Builder::new()
            .name("fod-sensors".to_owned())
            .spawn(move || {
                let reader = BufReader::new(stdout);
                for line in reader.lines().map_while(Result::ok) {
                    let Ok(value) = serde_json::from_str::<serde_json::Value>(&line) else {
                        continue;
                    };
                    let mut next = SensorSnapshot {
                        updated: Some(Instant::now()),
                        ..Default::default()
                    };
                    next.cpu_temp_c = positive(json_number(&value, "cpu_temp_c"));
                    next.cpu_power_w = positive(json_number(&value, "cpu_power_w"));
                    next.gpu_temp_c = positive(json_number(&value, "gpu_temp_c"));
                    next.gpu_hotspot_c = positive(json_number(&value, "gpu_hotspot_c"));
                    next.gpu_clock_mhz = positive(json_number(&value, "gpu_clock_mhz"));
                    next.gpu_memory_clock_mhz =
                        positive(json_number(&value, "gpu_memory_clock_mhz"));
                    next.gpu_power_w = positive(json_number(&value, "gpu_power_w"));
                    next.gpu_voltage_v = positive(json_number(&value, "gpu_voltage_v"));
                    next.gpu_vram_used_mb = positive(json_number(&value, "gpu_vram_used_mb"));
                    next.gpu_vram_total_mb = positive(json_number(&value, "gpu_vram_total_mb"));
                    next.gpu_vram_temp_c = positive(json_number(&value, "gpu_vram_temp_c"));
                    if let Some(clocks) = value.get("cpu_clocks_mhz").and_then(|v| v.as_array()) {
                        next.cpu_clocks_mhz = clocks
                            .iter()
                            .filter_map(|v| v.as_f64())
                            .map(|v| v as f32)
                            .filter(|v| *v > 0.0)
                            .collect();
                    }
                    if let Ok(mut lock) = thread_snapshot.lock() {
                        *lock = next;
                    }
                }
                let _ = child.wait();
            })
            .ok();
        Self { snapshot }
    }

    pub fn snapshot(&self) -> SensorSnapshot {
        self.snapshot
            .lock()
            .map(|lock| lock.clone())
            .unwrap_or_default()
    }

    /// Shared live snapshot for background analyzers.
    pub fn shared(&self) -> Arc<Mutex<SensorSnapshot>> {
        Arc::clone(&self.snapshot)
    }
}

fn json_number(value: &serde_json::Value, key: &str) -> Option<f32> {
    value.get(key).and_then(|v| v.as_f64()).map(|v| v as f32)
}

fn positive(value: Option<f32>) -> Option<f32> {
    value.filter(|v| *v > 0.0)
}

fn find_sensor_exe() -> Option<PathBuf> {
    let exe_dir = std::env::current_exe().ok()?.parent()?.to_path_buf();
    let sibling = exe_dir.join("FOD.Sensors.exe");
    if sibling.is_file() {
        return Some(sibling);
    }
    let mut tag = 0xcbf2_9ce4_8422_2325u64;
    for byte in SENSOR_BYTES {
        tag ^= *byte as u64;
        tag = tag.wrapping_mul(0x0000_0100_0000_01b3);
    }
    let temp = std::env::temp_dir()
        .join("FOD")
        .join("Sensors")
        .join(format!("FOD.Sensors-{tag:016x}.exe"));
    if temp.is_file() {
        return Some(temp);
    }
    if let Some(parent) = temp.parent() {
        let _ = fs::create_dir_all(parent);
    }
    let pending = temp.with_extension("new");
    if fs::write(&pending, SENSOR_BYTES).is_ok() && fs::rename(&pending, &temp).is_ok() {
        return Some(temp);
    }
    let _ = fs::remove_file(&pending);
    None
}

pub struct CpuFrequencyMonitor {
    query: PDH_HQUERY,
    freq_counter: PDH_HCOUNTER,
    perf_counter: PDH_HCOUNTER,
    ok: bool,
}

impl CpuFrequencyMonitor {
    pub fn new() -> Self {
        let mut monitor = Self {
            query: null_mut(),
            freq_counter: null_mut(),
            perf_counter: null_mut(),
            ok: false,
        };
        unsafe {
            if PdhOpenQueryW(null(), 0, &mut monitor.query) != 0 {
                return monitor;
            }
            let freq_path: Vec<u16> = "\\Processor Information(*)\\Processor Frequency\0"
                .encode_utf16()
                .collect();
            let perf_path: Vec<u16> = "\\Processor Information(*)\\% Processor Performance\0"
                .encode_utf16()
                .collect();
            if PdhAddEnglishCounterW(
                monitor.query,
                freq_path.as_ptr(),
                0,
                &mut monitor.freq_counter,
            ) != 0
            {
                return monitor;
            }
            if PdhAddEnglishCounterW(
                monitor.query,
                perf_path.as_ptr(),
                0,
                &mut monitor.perf_counter,
            ) != 0
            {
                return monitor;
            }
            let _ = PdhCollectQueryData(monitor.query);
            monitor.ok = true;
        }
        monitor
    }

    /// Task Manager style clock: base clock × current performance percentage.
    pub fn values(&mut self) -> Vec<f32> {
        if !self.ok {
            return Vec::new();
        }
        unsafe {
            if PdhCollectQueryData(self.query) != 0 {
                return Vec::new();
            }
            let freq = counter_values(self.freq_counter);
            let performance = counter_values(self.perf_counter)
                .into_iter()
                .collect::<HashMap<_, _>>();
            let mut values = Vec::new();
            for (name, base) in freq {
                if name.ends_with("_Total") || name == "_Total" {
                    continue;
                }
                let scale = performance.get(&name).copied().unwrap_or(100.0);
                let value = base * scale / 100.0;
                if value > 0.0 && value < 20_000.0 {
                    values.push(value);
                }
            }
            values
        }
    }

    pub fn physical_average(&mut self) -> Option<f32> {
        physical_average(&self.values())
    }
}

unsafe fn counter_values(counter: PDH_HCOUNTER) -> Vec<(String, f32)> {
    unsafe {
        let mut size = 0u32;
        let mut count = 0u32;
        let _ = PdhGetFormattedCounterArrayW(
            counter,
            PDH_FMT_DOUBLE,
            &mut size,
            &mut count,
            null_mut(),
        );
        if size == 0 || count == 0 {
            return Vec::new();
        }
        let mut buffer = vec![0u64; (size as usize).div_ceil(8)];
        let rc = PdhGetFormattedCounterArrayW(
            counter,
            PDH_FMT_DOUBLE,
            &mut size,
            &mut count,
            buffer.as_mut_ptr() as *mut PDH_FMT_COUNTERVALUE_ITEM_W,
        );
        if rc != 0 {
            return Vec::new();
        }
        let items = std::slice::from_raw_parts(
            buffer.as_ptr() as *const PDH_FMT_COUNTERVALUE_ITEM_W,
            count as usize,
        );
        items
            .iter()
            .map(|item| {
                (
                    pwstr(item.szName),
                    item.FmtValue.Anonymous.doubleValue as f32,
                )
            })
            .collect()
    }
}

/// Average clock across all logical cores/threads.
pub fn logical_average(values: &[f32]) -> Option<f32> {
    average(values)
}

/// Average clock across physical cores: values are ordered by logical processor.
pub fn physical_average(values: &[f32]) -> Option<f32> {
    if values.is_empty() {
        return None;
    }
    let groups = physical_core_groups();
    if groups.is_empty() {
        return average(values);
    }
    let mut cores = Vec::new();
    for group in groups {
        let mut core_values = Vec::new();
        for index in group {
            if let Some(value) = values.get(index) {
                core_values.push(*value);
            }
        }
        if let Some(avg) = average(&core_values) {
            cores.push(avg);
        }
    }
    average(&cores).or_else(|| average(values))
}

impl Drop for CpuFrequencyMonitor {
    fn drop(&mut self) {
        if !self.query.is_null() {
            unsafe {
                PdhCloseQuery(self.query);
            }
            self.query = null_mut();
        }
    }
}

fn average(values: &[f32]) -> Option<f32> {
    if values.is_empty() {
        None
    } else {
        Some(values.iter().sum::<f32>() / values.len() as f32)
    }
}

fn pwstr(ptr: *const u16) -> String {
    if ptr.is_null() {
        return String::new();
    }
    unsafe {
        let mut len = 0;
        while *ptr.add(len) != 0 && len < 256 {
            len += 1;
        }
        String::from_utf16_lossy(std::slice::from_raw_parts(ptr, len))
    }
}

pub fn physical_core_groups() -> Vec<Vec<usize>> {
    unsafe {
        let mut length = 0u32;
        let _ = GetLogicalProcessorInformationEx(RelationProcessorCore, null_mut(), &mut length);
        if length == 0 {
            return Vec::new();
        }
        let mut buffer = vec![0u64; (length as usize).div_ceil(8)];
        let ptr = buffer.as_mut_ptr() as *mut SYSTEM_LOGICAL_PROCESSOR_INFORMATION_EX;
        let _ = GetLogicalProcessorInformationEx(RelationProcessorCore, ptr, &mut length);
        let mut groups = Vec::new();
        let mut offset = 0usize;
        let total = length as usize;
        while offset + 8 <= total {
            let info =
                (ptr as *const u8).add(offset) as *const SYSTEM_LOGICAL_PROCESSOR_INFORMATION_EX;
            let size = (*info).Size as usize;
            if size < 8 || offset + size > total {
                break;
            }
            if (*info).Relationship == RelationProcessorCore {
                let processor = (*info).Anonymous.Processor;
                let mut indices = Vec::new();
                for group_index in 0..processor.GroupCount as usize {
                    let affinity = &processor.GroupMask[group_index];
                    let base = affinity.Group as usize * 64;
                    for bit in 0..64 {
                        if affinity.Mask & (1usize << bit) != 0 {
                            indices.push(base + bit);
                        }
                    }
                }
                if !indices.is_empty() {
                    groups.push(indices);
                }
            }
            offset += size;
        }
        groups
    }
}
