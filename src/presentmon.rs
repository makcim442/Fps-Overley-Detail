use std::collections::{HashMap, VecDeque};
use std::fs;
use std::io::{BufReader, Read};
use std::path::PathBuf;
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::Sender;
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

#[cfg(windows)]
use std::os::windows::process::CommandExt;

pub const PRESENTMON_VERSION: &str = "2.6.0";
const CREATE_NO_WINDOW: u32 = 0x0800_0000;
const SESSION_NAME: &str = "FPSOverlay";
const PRESENTMON_BYTES: &[u8] = include_bytes!("../bin/PresentMon.exe");

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum StatusKind {
    Starting,
    Capturing,
    Error,
    Stopped,
}

#[derive(Clone, Debug)]
pub struct PmEvent {
    pub kind: StatusKind,
    pub text: String,
}

/// One presented frame with the PresentMon v2 timing breakdown.
#[derive(Clone, Copy, Debug)]
pub struct FrameContext {
    pub at: Instant,
    /// Absolute QPC time of the frame start in milliseconds, when PresentMon
    /// provides `CPUStartQPC`. `0.0` means the value was unavailable.
    pub qpc_ms: f64,
    pub frame_ms: f32,
    /// PresentMon's display-interval column when the installed version emits it.
    pub display_interval_ms: Option<f32>,
    pub cpu_busy_ms: f32,
    pub cpu_wait_ms: f32,
    pub gpu_busy_ms: f32,
    pub gpu_wait_ms: f32,
    pub display_latency_ms: f32,
    pub process_id: u32,
    /// DXGI swap-chain address. `0` when PresentMon does not report it.
    pub swapchain: u64,
}

#[derive(Default)]
pub struct Metrics {
    fts: VecDeque<(u64, f64)>,
    fts_sum: f64,
    low_fts: VecDeque<(u64, f64)>,
    low_sum: f64,
    tail: VecDeque<(u64, f64)>,
    tail_sum: f64,
    last_add: Option<Instant>,
    /// Set only for the unfiltered fallback, where PresentMon reports every
    /// application and mixing them would produce a meaningless FPS value.
    dominant_only: bool,
}

impl Metrics {
    pub fn reset(&mut self) {
        self.fts.clear();
        self.low_fts.clear();
        self.tail.clear();
        self.fts_sum = 0.0;
        self.low_sum = 0.0;
        self.tail_sum = 0.0;
        self.last_add = None;
        self.dominant_only = false;
    }

    pub fn set_dominant_only(&mut self, value: bool) {
        self.dominant_only = value;
    }

    pub fn add_frame(&mut self, ft_ms: f64, app: u64) {
        if !ft_ms.is_finite() || ft_ms <= 0.0 || ft_ms > 10_000.0 {
            return;
        }
        self.last_add = Some(Instant::now());
        self.fts.push_back((app, ft_ms));
        self.fts_sum += ft_ms;
        while self.fts_sum > 1500.0 && self.fts.len() > 1 {
            self.fts_sum -= self.fts.pop_front().map(|(_, ft)| ft).unwrap_or(0.0);
        }

        self.low_fts.push_back((app, ft_ms));
        self.low_sum += ft_ms;
        while self.low_sum > 5000.0 && self.low_fts.len() > 1 {
            self.low_sum -= self.low_fts.pop_front().map(|(_, ft)| ft).unwrap_or(0.0);
        }

        self.tail.push_back((app, ft_ms));
        self.tail_sum += ft_ms;
        while self.tail_sum > 20_000.0 && self.tail.len() > 1 {
            self.tail_sum -= self.tail.pop_front().map(|(_, ft)| ft).unwrap_or(0.0);
        }
    }

    pub fn snapshot(&self) -> (f64, f64, f64, f64) {
        let Some(last_add) = self.last_add else {
            return (0.0, 0.0, 0.0, 0.0);
        };
        if self.fts.is_empty() || last_add.elapsed() > Duration::from_secs(2) {
            return (0.0, 0.0, 0.0, 0.0);
        }
        // The unfiltered fallback sees several applications at once. Average
        // only the application with the most frames instead of mixing DWM,
        // browsers and the game into one meaningless number.
        let best = if self.dominant_only {
            dominant_app(self.fts.iter())
        } else {
            None
        };
        let mut sum = 0.0;
        let mut count = 0usize;
        for (app, ft) in &self.fts {
            if best.map(|best| *app == best).unwrap_or(true) {
                sum += *ft;
                count += 1;
            }
        }
        let avg_ft = if count > 0 {
            sum / count as f64
        } else {
            self.fts_sum / self.fts.len() as f64
        };
        let fps = if avg_ft > 0.0 { 1000.0 / avg_ft } else { 0.0 };
        let mut low1 = 0.0;
        let mut low01 = 0.0;
        if self.low_fts.len() >= 20 {
            let best = dominant_app(self.low_fts.iter());
            let mut arr: Vec<f64> = self
                .low_fts
                .iter()
                .filter(|(app, _)| best.map(|best| *app == best).unwrap_or(true))
                .map(|(_, ft)| *ft)
                .collect();
            if arr.len() < 20 {
                arr = self.low_fts.iter().map(|(_, ft)| *ft).collect();
            }
            arr.sort_by(|a, b| a.partial_cmp(b).unwrap_or(std::cmp::Ordering::Equal));
            let idx = ((arr.len() as f64 * 0.99) as usize).min(arr.len() - 1);
            let p99 = arr[idx];
            if p99 > 0.0 {
                low1 = 1000.0 / p99;
            }
        }
        if self.tail.len() >= 1000 && self.tail_sum >= 19_000.0 {
            if let Some(best) = dominant_app(self.tail.iter()) {
                let mut arr: Vec<f64> = self
                    .tail
                    .iter()
                    .filter(|(app, _)| *app == best)
                    .map(|(_, ft)| *ft)
                    .collect();
                arr.sort_by(|a, b| a.partial_cmp(b).unwrap_or(std::cmp::Ordering::Equal));
                if arr.len() >= 100 {
                    let idx = ((arr.len() as f64 * 0.999) as usize).min(arr.len() - 1);
                    let p999 = arr[idx];
                    if p999 > 0.0 {
                        low01 = 1000.0 / p999;
                    }
                }
            }
        }
        (fps, avg_ft, low1, low01)
    }
}

/// Application with the most frames in the window; `0` means service processes.
fn dominant_app<'a>(frames: impl Iterator<Item = &'a (u64, f64)>) -> Option<u64> {
    let mut counts: HashMap<u64, usize> = HashMap::new();
    for (app, _) in frames {
        if *app != 0 {
            *counts.entry(*app).or_default() += 1;
        }
    }
    counts
        .into_iter()
        .max_by_key(|(_, count)| *count)
        .map(|(app, _)| app)
}

pub struct PresentMonRunner {
    stop: Arc<AtomicBool>,
    child: Arc<Mutex<Option<Child>>>,
}

impl PresentMonRunner {
    pub fn start(
        exe: PathBuf,
        process: Option<String>,
        metrics: Arc<Mutex<Metrics>>,
        status_tx: Sender<PmEvent>,
        frames: Option<Sender<FrameContext>>,
    ) -> Result<Self, String> {
        Self::start_inner(
            exe,
            process.clone(),
            process,
            metrics,
            status_tx,
            frames,
        )
    }

    /// Captures every presenting application. Used as a fallback when
    /// PresentMon's `--process_name` filter receives no frames even though the
    /// target is running. When `process_filter` is set, the reader applies it
    /// client-side; the caller can request dominant-application metrics with
    /// `Metrics::set_dominant_only`.
    pub fn start_all(
        exe: PathBuf,
        process_filter: Option<String>,
        metrics: Arc<Mutex<Metrics>>,
        status_tx: Sender<PmEvent>,
        frames: Option<Sender<FrameContext>>,
    ) -> Result<Self, String> {
        Self::start_inner(exe, None, process_filter, metrics, status_tx, frames)
    }

    fn start_inner(
        exe: PathBuf,
        process_name_arg: Option<String>,
        process_filter: Option<String>,
        metrics: Arc<Mutex<Metrics>>,
        status_tx: Sender<PmEvent>,
        frames: Option<Sender<FrameContext>>,
    ) -> Result<Self, String> {
        let mut command = Command::new(&exe);
        command.arg("--output_stdout");
        if let Some(name) = &process_name_arg {
            command.arg("--process_name").arg(name);
        }
        command
            .arg("--no_console_stats")
            .arg("--stop_existing_session");
        if process_name_arg.is_some() {
            command.arg("--terminate_on_proc_exit");
        }
        command
            .arg("--qpc_time_ms")
            .arg("--v2_metrics")
            .arg("--no_track_input")
            .arg("--session_name")
            .arg(SESSION_NAME)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        #[cfg(windows)]
        command.creation_flags(CREATE_NO_WINDOW);

        let child = command.spawn().map_err(|err| err.to_string())?;
        let child = Arc::new(Mutex::new(Some(child)));
        let stop = Arc::new(AtomicBool::new(false));

        let stdout = {
            let mut guard = child.lock().unwrap();
            guard
                .as_mut()
                .and_then(|c| c.stdout.take())
                .ok_or_else(|| {
                    tr!(
                        "Failed to open the PresentMon stream",
                        "Не удалось открыть поток PresentMon"
                    )
                    .to_owned()
                })?
        };

        let thread_child = Arc::clone(&child);
        let thread_stop = Arc::clone(&stop);
        let process_for_thread = process_filter.clone();
        let tx = status_tx.clone();

        let target_text = process_filter
            .clone()
            .unwrap_or_else(|| tr!("all windows", "все окна").to_owned());
        let _ = tx.send(PmEvent {
            kind: StatusKind::Starting,
            text: tr_fmt!(
                "Waiting for frames: {target_text}",
                "Ожидание кадров: {target_text}"
            ),
        });

        thread::Builder::new()
            .name("presentmon-reader".to_owned())
            .spawn(move || {
                read_presentmon(
                    stdout,
                    process_for_thread,
                    metrics,
                    tx,
                    frames,
                    thread_stop,
                    thread_child,
                );
            })
            .map_err(|err| err.to_string())?;

        Ok(Self { stop, child })
    }

    pub fn stop(&self) {
        self.stop.store(true, Ordering::SeqCst);
        if let Ok(mut guard) = self.child.lock() {
            if let Some(mut child) = guard.take() {
                let _ = child.kill();
            }
        }
        thread::spawn(|| {
            thread::sleep(Duration::from_millis(250));
            cleanup_session();
        });
    }

    /// Stops PresentMon and removes the ETW session before returning. Used
    /// when a replacement capture starts immediately, so the asynchronous
    /// cleanup cannot stop the new session.
    pub fn stop_blocking(&self) {
        self.stop.store(true, Ordering::SeqCst);
        if let Ok(mut guard) = self.child.lock() {
            if let Some(mut child) = guard.take() {
                let _ = child.kill();
                let _ = child.wait();
            }
        }
        cleanup_session();
    }
}

fn read_presentmon(
    stdout: std::process::ChildStdout,
    process: Option<String>,
    metrics: Arc<Mutex<Metrics>>,
    tx: Sender<PmEvent>,
    frames: Option<Sender<FrameContext>>,
    stop: Arc<AtomicBool>,
    child: Arc<Mutex<Option<Child>>>,
) {
    #[cfg(debug_assertions)]
    eprintln!("[dbg] pm reader started");
    let reader = BufReader::new(stdout);
    let mut csv = csv::ReaderBuilder::new()
        .has_headers(false)
        .flexible(true)
        .from_reader(reader);
    let mut header: Option<Vec<String>> = None;
    let mut idx_ft: Option<usize> = None;
    let mut idx_app: Option<usize> = None;
    let mut idx_cpu_busy: Option<usize> = None;
    let mut idx_cpu_wait: Option<usize> = None;
    let mut idx_gpu_busy: Option<usize> = None;
    let mut idx_gpu_wait: Option<usize> = None;
    let mut idx_display: Option<usize> = None;
    let mut idx_pid: Option<usize> = None;
    let mut idx_qpc: Option<usize> = None;
    let mut idx_qpc_ticks: Option<usize> = None;
    let mut idx_qpc_seconds: Option<usize> = None;
    let mut idx_swapchain: Option<usize> = None;
    let mut idx_display_change: Option<usize> = None;
    let mut qpc_freq = 0i64;
    unsafe {
        windows_sys::Win32::System::Performance::QueryPerformanceFrequency(&mut qpc_freq);
    }
    if qpc_freq <= 0 {
        qpc_freq = 10_000_000;
    }
    let mut qpc_origin: Option<(f64, Instant)> = None;

    for record in csv.records() {
        if stop.load(Ordering::SeqCst) {
            break;
        }
        let Ok(record) = record else {
            continue;
        };
        let row: Vec<String> = record.iter().map(|s| s.to_owned()).collect();
        if row.is_empty() {
            continue;
        }
        if header.is_none() {
            let mut cells = row.clone();
            if let Some(first) = cells.first_mut() {
                *first = first.trim_start_matches('\u{feff}').to_owned();
            }
            idx_ft = cells.iter().position(|c| c == "FrameTime");
            idx_app = cells.iter().position(|c| c == "Application");
            idx_cpu_busy = cells.iter().position(|c| c == "CPUBusy");
            idx_cpu_wait = cells.iter().position(|c| c == "CPUWait");
            idx_gpu_busy = cells.iter().position(|c| c == "GPUBusy");
            idx_gpu_wait = cells.iter().position(|c| c == "GPUWait");
            idx_display = cells.iter().position(|c| c == "DisplayLatency");
            idx_pid = cells.iter().position(|c| c == "ProcessID");
            idx_qpc = cells
                .iter()
                .position(|c| c == "CPUStartQPCTimeInMs" || c == "CPUStartQPCTime");
            idx_qpc_ticks = cells.iter().position(|c| c == "CPUStartQPC");
            idx_qpc_seconds = cells.iter().position(|c| c == "CPUStartTime");
            idx_swapchain = cells.iter().position(|c| c == "SwapChainAddress");
            idx_display_change = cells
                .iter()
                .position(|c| c == "MsBetweenDisplayChange")
                .or_else(|| cells.iter().position(|c| c == "DisplayedTime"));
            header = Some(cells);
            if idx_ft.is_none() {
                let _ = tx.send(PmEvent {
                    kind: StatusKind::Error,
                    text: tr!(
                        "PresentMon returned an unexpected CSV format",
                        "PresentMon вернул неожиданный формат CSV"
                    )
                    .to_owned(),
                });
                break;
            }
            let target_text = process
                .clone()
                .unwrap_or_else(|| tr!("all windows", "все окна").to_owned());
            let _ = tx.send(PmEvent {
                kind: StatusKind::Capturing,
                text: tr_fmt!("Capture: {target_text}", "Захват: {target_text}"),
            });
            continue;
        }

        let ft_idx = idx_ft.unwrap_or(0);
        if row.len() <= ft_idx {
            continue;
        }
        if let (Some(app_idx), Some(name)) = (idx_app, process.as_deref()) {
            if row.len() > app_idx && !row[app_idx].trim().eq_ignore_ascii_case(name) {
                continue;
            }
        }
        if let Some(app_idx) = idx_app {
            if let Some(name) = row.get(app_idx) {
                if name.eq_ignore_ascii_case("fps_overlay_rs.exe")
                    || name.eq_ignore_ascii_case("fod.exe")
                {
                    continue;
                }
            }
        }
        let frame_ft = row
            .get(ft_idx)
            .and_then(|value| value.trim().parse::<f64>().ok())
            .filter(|value| value.is_finite() && *value > 0.0 && *value <= 10_000.0);
        let display_ft = idx_display_change
            .and_then(|index| row.get(index))
            .and_then(|value| value.trim().parse::<f64>().ok())
            .filter(|value| value.is_finite() && *value > 0.0 && *value <= 10_000.0);
        // Some titles report zero/NA FrameTime while still providing a valid
        // displayed interval. Using it as a fallback keeps the FPS readout
        // alive instead of showing 0 FPS forever.
        let ft = frame_ft.or(display_ft);
        if let Some(ft) = ft {
            let key = idx_app
                .and_then(|app_idx| row.get(app_idx))
                .map(|name| app_key(name))
                .unwrap_or(1);
            if let Ok(mut metrics) = metrics.lock() {
                metrics.add_frame(ft, key);
            }
            if let Some(tx) = &frames {
                let qpc_ms = if idx_qpc.is_some() {
                    cell_f64(&row, idx_qpc)
                } else if idx_qpc_ticks.is_some() {
                    // CPUStartQPC is in QPC ticks; the InMs column is already
                    // milliseconds.
                    cell_f64(&row, idx_qpc_ticks) * 1000.0 / qpc_freq as f64
                } else if let Some(index) = idx_qpc_seconds {
                    row.get(index)
                        .and_then(|value| value.trim().parse::<f64>().ok())
                        .unwrap_or(0.0)
                        * 1000.0
                } else {
                    0.0
                };
                let at = if qpc_ms > 0.0 {
                    match qpc_origin {
                        Some((origin_qpc, origin_at))
                            if qpc_ms >= origin_qpc && qpc_ms - origin_qpc <= 86_400_000.0 =>
                        {
                            origin_at + Duration::from_secs_f64((qpc_ms - origin_qpc) / 1000.0)
                        }
                        _ => {
                            let now = Instant::now();
                            qpc_origin = Some((qpc_ms, now));
                            now
                        }
                    }
                } else {
                    Instant::now()
                };
                let frame = FrameContext {
                    at,
                    qpc_ms,
                    frame_ms: ft as f32,
                    display_interval_ms: display_ft.map(|value| value as f32),
                    cpu_busy_ms: cell_f32(&row, idx_cpu_busy),
                    cpu_wait_ms: cell_f32(&row, idx_cpu_wait),
                    gpu_busy_ms: cell_f32(&row, idx_gpu_busy),
                    gpu_wait_ms: cell_f32(&row, idx_gpu_wait),
                    display_latency_ms: cell_f32(&row, idx_display),
                    process_id: cell_f32(&row, idx_pid).max(0.0) as u32,
                    swapchain: cell_f64(&row, idx_swapchain).max(0.0) as u64,
                };
                let _ = tx.send(frame);
            }
        }
    }

    #[cfg(debug_assertions)]
    eprintln!(
        "[dbg] pm reader loop ended, stop={}",
        stop.load(Ordering::SeqCst)
    );
    if stop.load(Ordering::SeqCst) {
        return;
    }

    let mut stderr_text = String::new();
    let child = child.lock().ok().and_then(|mut guard| guard.take());
    if let Some(mut child) = child {
        let _status = child.wait();
        #[cfg(debug_assertions)]
        eprintln!("[dbg] pm wait status: {_status:?}");
        if let Some(mut stderr) = child.stderr.take() {
            let _ = stderr.read_to_string(&mut stderr_text);
        }
    }

    let stderr_text = stderr_text.trim();
    if !stderr_text.is_empty() {
        let last_line = stderr_text
            .lines()
            .last()
            .unwrap_or(stderr_text)
            .trim()
            .to_owned();
        let _ = tx.send(PmEvent {
            kind: StatusKind::Error,
            text: format!("PresentMon: {last_line}"),
        });
    } else {
        let _ = tx.send(PmEvent {
            kind: StatusKind::Stopped,
            text: tr!(
                "PresentMon exited (game closed?)",
                "PresentMon завершился (игра закрыта?)"
            )
            .to_owned(),
        });
    }
    cleanup_session();
}

fn cell_f32(row: &[String], index: Option<usize>) -> f32 {
    index
        .and_then(|index| row.get(index))
        .and_then(|value| value.trim().parse::<f32>().ok())
        .filter(|value| value.is_finite())
        .unwrap_or(0.0)
}

fn cell_f64(row: &[String], index: Option<usize>) -> f64 {
    index
        .and_then(|index| row.get(index))
        .and_then(|value| value.trim().parse::<f64>().ok())
        .filter(|value| value.is_finite())
        .unwrap_or(0.0)
}

fn app_key(name: &str) -> u64 {
    let name = name.trim();
    if name.is_empty()
        || name.eq_ignore_ascii_case("dwm.exe")
        || name.eq_ignore_ascii_case("fps_overlay_rs.exe")
        || name.eq_ignore_ascii_case("fod.exe")
    {
        return 0;
    }
    let mut hash = 0xcbf2_9ce4_8422_2325u64;
    for &byte in name.as_bytes() {
        hash ^= byte.to_ascii_lowercase() as u64;
        hash = hash.wrapping_mul(0x100_0000_01b3);
    }
    hash
}

fn cleanup_session() {
    let _ = Command::new("logman")
        .args(["stop", SESSION_NAME, "-ets"])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .creation_flags(CREATE_NO_WINDOW)
        .status();
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dominant_app_drives_fps() {
        let mut metrics = Metrics::default();
        metrics.set_dominant_only(true);
        for _ in 0..60 {
            metrics.add_frame(16.666, 7);
        }
        for _ in 0..10 {
            metrics.add_frame(100.0, 9);
        }
        let (fps, avg_ft, _, _) = metrics.snapshot();
        assert!((fps - 60.0).abs() < 3.0, "fps={fps}");
        assert!((avg_ft - 16.666).abs() < 1.0, "avg={avg_ft}");
    }

    #[test]
    fn normal_mode_averages_all_applications() {
        let mut metrics = Metrics::default();
        for _ in 0..6 {
            metrics.add_frame(16.666, 7);
        }
        metrics.add_frame(100.0, 9);
        let (fps, avg_ft, _, _) = metrics.snapshot();
        assert!((fps - 35.0).abs() < 1.0, "fps={fps}");
        assert!((avg_ft - 28.57).abs() < 1.0, "avg={avg_ft}");
    }
}

pub fn find_presentmon() -> Option<PathBuf> {
    let exe_dir = std::env::current_exe()
        .ok()
        .and_then(|p| p.parent().map(|p| p.to_path_buf()));
    if let Some(dir) = &exe_dir {
        for candidate in [
            dir.join("PresentMon.exe"),
            dir.join("bin").join("PresentMon.exe"),
        ] {
            if candidate.is_file() {
                return Some(candidate);
            }
        }
    }

    let temp = std::env::temp_dir()
        .join("FPSOverlay")
        .join(format!("PresentMon-{PRESENTMON_VERSION}.exe"));
    if let Ok(meta) = fs::metadata(&temp) {
        if meta.len() == PRESENTMON_BYTES.len() as u64 {
            return Some(temp);
        }
    }
    if let Some(parent) = temp.parent() {
        let _ = fs::create_dir_all(parent);
    }
    let temp_file = temp.with_extension("tmp");
    if fs::write(&temp_file, PRESENTMON_BYTES).is_ok() {
        if fs::rename(&temp_file, &temp).is_ok() {
            return Some(temp);
        }
        let _ = fs::remove_file(&temp_file);
    }
    None
}
