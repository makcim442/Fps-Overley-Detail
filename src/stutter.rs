//! Stutter (micro-freeze) analysis.
//!
//! The PresentMon reader sends one `FrameContext` per presented frame. A
//! background thread detects long frames against a 5 s median, keeps a
//! 20 s context ring (sensors, PDH counters and the busiest background
//! process) and stores a +/-3 s numeric slice per event in `events.json`.
//!
//! Everything expensive happens off the UI thread: the page and the overlay
//! only read small snapshots.

use std::collections::{HashMap, VecDeque};
use std::fs;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};
use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::{Arc, Mutex, MutexGuard};
use std::thread;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};
use sysinfo::{ProcessesToUpdate, System};

use crate::config;
use crate::presentmon::FrameContext;
use crate::sensors::SensorSnapshot;
use crate::theme;

const SAMPLE_MS: u64 = 200;
const EVENT_RADIUS_MS: i64 = 3000;
const MAX_EVENTS: usize = 200;
const NOTICE_SECS: u64 = 5;
const PENDING_SECS: f32 = 3.2;
const COALESCE_MS: u64 = 180;
const COOLDOWN_MS: u64 = 260;
const MEDIAN_REFRESH_MS: u64 = 250;
const REPEAT_WINDOW_MS: u64 = 300_000;

const SOURCE_MEMORY: u8 = 1;
const SOURCE_DISK: u8 = 2;
const SOURCE_SENSORS: u8 = 4;
const SOURCE_GPU: u8 = 8;
const SOURCE_PROCESSES: u8 = 16;
const SOURCE_RAM: u8 = 32;

#[derive(Clone, Copy, Debug)]
pub struct StutterSettings {
    pub enabled: bool,
    pub micro_ratio: f32,
    pub freeze_ratio: f32,
    pub buffer_secs: u32,
    pub overlay_line: bool,
    pub sound: bool,
    pub min_freeze_ms: f32,
}

impl Default for StutterSettings {
    fn default() -> Self {
        Self {
            enabled: true,
            micro_ratio: 2.0,
            freeze_ratio: 3.0,
            buffer_secs: 20,
            overlay_line: true,
            sound: false,
            min_freeze_ms: 50.0,
        }
    }
}

impl StutterSettings {
    pub fn sanitized(self) -> Self {
        let micro_ratio = self.micro_ratio.clamp(1.1, 10.0);
        Self {
            enabled: self.enabled,
            micro_ratio,
            freeze_ratio: self.freeze_ratio.clamp(micro_ratio + 0.1, 20.0),
            buffer_secs: self.buffer_secs.clamp(10, 60),
            overlay_line: self.overlay_line,
            sound: self.sound,
            min_freeze_ms: self.min_freeze_ms.clamp(16.0, 1000.0),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum EventKind {
    Micro,
    Freeze,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Cause {
    GpuLimited,
    CpuLimited,
    Vram,
    Ram,
    Disk,
    Background,
    Thermal,
    Game,
    Undetermined,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Confidence {
    High,
    Medium,
    Low,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CheckRule {
    Vram,
    Gpu,
    Cpu,
    Ram,
    Disk,
    Background,
    Thermal,
    Game,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CheckStatus {
    Cause,
    Consequence,
    Excluded,
    Unknown,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Check {
    pub rule: CheckRule,
    pub status: CheckStatus,
    pub a: f32,
    pub b: f32,
    pub c: f32,
    #[serde(default)]
    pub name: String,
}

#[derive(Clone, Copy, Debug, Default)]
struct FrameMetrics {
    frame_ms: f32,
    cpu_busy_ms: f32,
    cpu_wait_ms: f32,
    gpu_busy_ms: f32,
    gpu_wait_ms: f32,
    display_latency_ms: f32,
}

impl FrameMetrics {
    fn from_context(frame: &FrameContext) -> Self {
        Self {
            frame_ms: frame.frame_ms,
            cpu_busy_ms: frame.cpu_busy_ms,
            cpu_wait_ms: frame.cpu_wait_ms,
            gpu_busy_ms: frame.gpu_busy_ms,
            gpu_wait_ms: frame.gpu_wait_ms,
            display_latency_ms: frame.display_latency_ms,
        }
    }
}

#[derive(Clone, Copy, Debug)]
struct FrameSample {
    frame: FrameMetrics,
    process_id: u32,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct TopProcess {
    pub name: String,
    pub cpu: f32,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct EventSample {
    pub t_ms: i32,
    pub frame_ms: f32,
    pub cpu_busy_ms: f32,
    pub cpu_wait_ms: f32,
    pub gpu_busy_ms: f32,
    pub gpu_wait_ms: f32,
    pub display_latency_ms: f32,
    pub cpu_load: f32,
    pub gpu_load: f32,
    pub game_thread_load: f32,
    pub vram_pct: f32,
    pub ram_pct: f32,
    pub pages_per_sec: f32,
    pub hard_faults: f32,
    pub disk_pct: f32,
    pub disk_queue: f32,
    pub cpu_temp_c: f32,
    pub gpu_temp_c: f32,
    pub cpu_mhz: f32,
    pub gpu_mhz: f32,
    pub top_process: Option<TopProcess>,
    pub sources: u8,
}

#[derive(Clone, Debug)]
struct ContextSample {
    at: Instant,
    sample: EventSample,
}

impl Default for ContextSample {
    fn default() -> Self {
        Self {
            at: Instant::now(),
            sample: EventSample::default(),
        }
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct StutterEvent {
    pub id: u64,
    pub unix_ms: u64,
    pub time: String,
    pub kind: EventKind,
    pub duration_ms: f32,
    pub median_ms: f32,
    pub cause: Cause,
    pub confidence: Confidence,
    #[serde(default)]
    pub repeat_every_s: Option<f32>,
    pub frame: EventSample,
    pub samples: Vec<EventSample>,
    pub checks: Vec<Check>,
}

#[derive(Clone, Debug)]
pub struct EventSummary {
    pub id: u64,
    pub time: String,
    pub kind: EventKind,
    pub duration_ms: f32,
    pub cause: Cause,
    pub confidence: Confidence,
    pub repeat_every_s: Option<f32>,
}

#[derive(Clone, Debug, Default)]
pub struct StutterSummary {
    pub micro: usize,
    pub freeze: usize,
    pub worst_ms: f32,
    pub top_cause: Option<(Cause, usize, usize)>,
}

#[derive(Clone, Copy, Debug)]
pub struct StutterNotice {
    pub duration_ms: f32,
    pub cause: Cause,
}

struct NoticeState {
    id: u64,
    duration_ms: f32,
    cause: Cause,
    at: Instant,
}

struct StutterShared {
    events: Vec<StutterEvent>,
    notice: Option<NoticeState>,
    enabled: bool,
    capture_active: bool,
}

struct Pending {
    id: u64,
    trigger: Instant,
    unix_ms: u64,
    time: String,
    frame: FrameSample,
    kind: EventKind,
    median_ms: f32,
}

pub struct StutterEngine {
    shared: Arc<Mutex<StutterShared>>,
    settings: Arc<Mutex<StutterSettings>>,
    frames: Sender<FrameContext>,
    capture_active: Arc<AtomicBool>,
    target: Arc<Mutex<Option<String>>>,
    generation: Arc<AtomicU64>,
    latest_frame: Arc<Mutex<Option<FrameSample>>>,
}

impl StutterEngine {
    pub fn start(
        settings: StutterSettings,
        sensor: Arc<Mutex<SensorSnapshot>>,
        cpu_load: Arc<AtomicU32>,
        gpu_load: Arc<AtomicU32>,
        ram_load: Arc<AtomicU32>,
    ) -> Self {
        let settings = settings.sanitized();
        let loaded = load_events();
        let next_id = loaded.iter().map(|event| event.id).max().unwrap_or(0) + 1;
        let shared = Arc::new(Mutex::new(StutterShared {
            events: loaded,
            notice: None,
            enabled: settings.enabled,
            capture_active: false,
        }));
        let settings = Arc::new(Mutex::new(settings));
        let (frames, receiver) = mpsc::channel();
        let ring = Arc::new(Mutex::new(VecDeque::<ContextSample>::new()));
        let capture_active = Arc::new(AtomicBool::new(false));
        let target = Arc::new(Mutex::new(None));
        let generation = Arc::new(AtomicU64::new(0));
        let latest_frame = Arc::new(Mutex::new(None));

        {
            let ring = Arc::clone(&ring);
            let settings = Arc::clone(&settings);
            let capture_active = Arc::clone(&capture_active);
            let target = Arc::clone(&target);
            let generation = Arc::clone(&generation);
            let latest_frame = Arc::clone(&latest_frame);
            thread::Builder::new()
                .name("stutter-sampler".to_owned())
                .spawn(move || {
                    sampler_loop(
                        ring,
                        settings,
                        sensor,
                        cpu_load,
                        gpu_load,
                        ram_load,
                        capture_active,
                        target,
                        generation,
                        latest_frame,
                    );
                })
                .expect("stutter sampler thread");
        }

        {
            let shared = Arc::clone(&shared);
            let settings = Arc::clone(&settings);
            let ring = Arc::clone(&ring);
            let capture_active = Arc::clone(&capture_active);
            let generation = Arc::clone(&generation);
            let latest_frame = Arc::clone(&latest_frame);
            thread::Builder::new()
                .name("stutter-analyzer".to_owned())
                .spawn(move || {
                    analyzer_loop(
                        receiver,
                        shared,
                        settings,
                        ring,
                        capture_active,
                        generation,
                        latest_frame,
                        next_id,
                    );
                })
                .expect("stutter analyzer thread");
        }

        Self {
            shared,
            settings,
            frames,
            capture_active,
            target,
            generation,
            latest_frame,
        }
    }

    pub fn frame_sender(&self) -> Sender<FrameContext> {
        self.frames.clone()
    }

    pub fn configure(&self, settings: StutterSettings) {
        let settings = settings.sanitized();
        let previous = {
            let mut guard = lock(&self.settings);
            let previous = *guard;
            *guard = settings;
            previous
        };
        if let Ok(mut shared) = self.shared.lock() {
            shared.enabled = settings.enabled;
            if !settings.enabled {
                shared.notice = None;
            }
        }
        if previous.enabled != settings.enabled || previous.buffer_secs != settings.buffer_secs {
            self.generation.fetch_add(1, Ordering::SeqCst);
            if !settings.enabled {
                if let Ok(mut latest) = self.latest_frame.lock() {
                    *latest = None;
                }
            }
        }
    }

    pub fn set_capture_active(&self, active: bool, target: Option<String>) {
        self.capture_active.store(active, Ordering::SeqCst);
        if let Ok(mut guard) = self.target.lock() {
            *guard = target;
        }
        self.generation.fetch_add(1, Ordering::SeqCst);
        if let Ok(mut latest) = self.latest_frame.lock() {
            *latest = None;
        }
        if let Ok(mut shared) = self.shared.lock() {
            shared.capture_active = active;
            shared.notice = None;
        }
    }

    pub fn notice(&self) -> Option<StutterNotice> {
        let settings = *lock(&self.settings);
        if !settings.enabled || !settings.overlay_line {
            return None;
        }
        let shared = self.shared.lock().ok()?;
        let notice = shared.notice.as_ref()?;
        if notice.at.elapsed() >= Duration::from_secs(NOTICE_SECS) {
            return None;
        }
        Some(StutterNotice {
            duration_ms: notice.duration_ms,
            cause: notice.cause,
        })
    }

    pub fn events(&self) -> Vec<EventSummary> {
        lock(&self.shared)
            .events
            .iter()
            .map(|event| EventSummary {
                id: event.id,
                time: event.time.clone(),
                kind: event.kind,
                duration_ms: event.duration_ms,
                cause: event.cause,
                confidence: event.confidence,
                repeat_every_s: event.repeat_every_s,
            })
            .collect()
    }

    pub fn event(&self, id: u64) -> Option<StutterEvent> {
        lock(&self.shared)
            .events
            .iter()
            .find(|event| event.id == id)
            .cloned()
    }

    pub fn summary(&self) -> StutterSummary {
        let shared = lock(&self.shared);
        summary_of(&shared.events)
    }

    pub fn has_events(&self) -> bool {
        !lock(&self.shared).events.is_empty()
    }
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
}

fn analyzer_loop(
    receiver: Receiver<FrameContext>,
    shared: Arc<Mutex<StutterShared>>,
    settings: Arc<Mutex<StutterSettings>>,
    ring: Arc<Mutex<VecDeque<ContextSample>>>,
    capture_active: Arc<AtomicBool>,
    generation: Arc<AtomicU64>,
    latest_frame: Arc<Mutex<Option<FrameSample>>>,
    mut next_id: u64,
) {
    let mut frames: VecDeque<(Instant, f32)> = VecDeque::new();
    let mut last_median_at = Instant::now() - Duration::from_secs(1);
    let mut median_ms = 0.0f32;
    let mut pending: Vec<Pending> = Vec::new();
    let mut last_trigger: Option<Instant> = None;
    let mut seen_generation = generation.load(Ordering::SeqCst);
    let mut session_game_events = 0usize;

    loop {
        let generation_now = generation.load(Ordering::SeqCst);
        if generation_now != seen_generation {
            seen_generation = generation_now;
            frames.clear();
            pending.clear();
            last_trigger = None;
            median_ms = 0.0;
            session_game_events = 0;
            if let Ok(mut latest) = latest_frame.lock() {
                *latest = None;
            }
        }

        let wait = if pending.is_empty() {
            Duration::from_millis(100)
        } else {
            Duration::from_millis(40)
        };

        match receiver.recv_timeout(wait) {
            Ok(frame) => {
                let settings_now = *lock(&settings);
                if !settings_now.enabled || !capture_active.load(Ordering::SeqCst) {
                    continue;
                }

                let sample = FrameSample {
                    frame: FrameMetrics::from_context(&frame),
                    process_id: frame.process_id,
                };
                if let Ok(mut latest) = latest_frame.lock() {
                    *latest = Some(sample);
                }

                let frame_ms = sample.frame.frame_ms;
                if !frame_ms.is_finite() || frame_ms <= 0.0 || frame_ms > 10_000.0 {
                    continue;
                }
                frames.push_back((frame.at, frame_ms));
                let cutoff = frame
                    .at
                    .checked_sub(Duration::from_secs(5))
                    .unwrap_or(frame.at);
                while frames.front().map(|(at, _)| *at < cutoff).unwrap_or(false) {
                    frames.pop_front();
                }

                if last_median_at.elapsed() >= Duration::from_millis(MEDIAN_REFRESH_MS) {
                    last_median_at = Instant::now();
                    let mut values: Vec<f32> = frames
                        .iter()
                        .map(|(_, value)| *value)
                        .filter(|value| value.is_finite() && *value > 0.0)
                        .collect();
                    if values.len() >= 12 {
                        values.sort_by(|a, b| a.partial_cmp(b).unwrap_or(std::cmp::Ordering::Equal));
                        median_ms = median_of_sorted(&values);
                    }
                }
                if median_ms <= 0.0 {
                    continue;
                }

                let Some(kind) = classify_frame(frame_ms, median_ms, &settings_now) else {
                    continue;
                };

                if let Some(pending_event) = pending
                    .iter_mut()
                    .find(|event| frame.at.saturating_duration_since(event.trigger) <= Duration::from_millis(COALESCE_MS))
                {
                    if frame_ms > pending_event.frame.frame.frame_ms {
                        pending_event.frame = sample;
                    }
                    if kind == EventKind::Freeze {
                        pending_event.kind = EventKind::Freeze;
                    }
                    continue;
                }

                if let Some(previous) = last_trigger {
                    if frame.at.saturating_duration_since(previous) < Duration::from_millis(COOLDOWN_MS) {
                        continue;
                    }
                }

                let id = next_id;
                next_id = next_id.wrapping_add(1);
                let unix_ms = unix_now_ms();
                let time = local_time_string();
                let provisional = provisional_cause(&ring, frame.at, &sample.frame, &settings_now);
                if kind == EventKind::Freeze {
                    if let Ok(mut shared) = shared.lock() {
                        shared.notice = Some(NoticeState {
                            id,
                            duration_ms: frame_ms,
                            cause: provisional,
                            at: frame.at,
                        });
                    }
                    if settings_now.sound {
                        beep();
                    }
                }
                last_trigger = Some(frame.at);
                pending.push(Pending {
                    id,
                    trigger: frame.at,
                    unix_ms,
                    time,
                    frame: sample,
                    kind,
                    median_ms,
                });
            }
            Err(mpsc::RecvTimeoutError::Timeout) => {}
            Err(mpsc::RecvTimeoutError::Disconnected) => break,
        }

        let now = Instant::now();
        let mut index = 0;
        while index < pending.len() {
            let due = pending[index].trigger + Duration::from_secs_f32(PENDING_SECS);
            if now >= due {
                let event = pending.remove(index);
                finalize_event(
                    event,
                    &shared,
                    &settings,
                    &ring,
                    &mut session_game_events,
                );
            } else {
                index += 1;
            }
        }
    }
}

fn sampler_loop(
    ring: Arc<Mutex<VecDeque<ContextSample>>>,
    settings: Arc<Mutex<StutterSettings>>,
    sensor: Arc<Mutex<SensorSnapshot>>,
    cpu_load: Arc<AtomicU32>,
    gpu_load: Arc<AtomicU32>,
    ram_load: Arc<AtomicU32>,
    capture_active: Arc<AtomicBool>,
    target: Arc<Mutex<Option<String>>>,
    generation: Arc<AtomicU64>,
    latest_frame: Arc<Mutex<Option<FrameSample>>>,
) {
    let mut system = System::new().expect("stutter sysinfo initialization failed");
    let mut perf = PerfCounters::new();
    let mut top_process: Option<TopProcess> = None;
    let mut last_process_refresh = Instant::now() - Duration::from_secs(2);
    let cpu_count = std::thread::available_parallelism()
        .map(|count| count.get())
        .unwrap_or(1) as f32;
    let mut seen_generation = generation.load(Ordering::SeqCst);

    loop {
        thread::sleep(Duration::from_millis(SAMPLE_MS));
        let generation_now = generation.load(Ordering::SeqCst);
        if generation_now != seen_generation {
            seen_generation = generation_now;
            lock(&ring).clear();
            top_process = None;
            last_process_refresh = Instant::now() - Duration::from_secs(2);
        }

        let settings_now = *lock(&settings);
        if !settings_now.enabled || !capture_active.load(Ordering::SeqCst) {
            lock(&ring).clear();
            continue;
        }

        if last_process_refresh.elapsed() >= Duration::from_secs(1) {
            last_process_refresh = Instant::now();
            system.refresh_processes(ProcessesToUpdate::All, true);
            let target_name = lock(&target).clone();
            let game_pid = latest_frame
                .lock()
                .ok()
                .and_then(|sample| sample.map(|sample| sample.process_id))
                .unwrap_or(0);
            let mut best: Option<TopProcess> = None;
            for process in system.processes().values() {
                if game_pid != 0 && process.pid().as_u32() == game_pid {
                    continue;
                }
                let name = process.name().to_string_lossy().to_string();
                if same_process(&name, "fps_overlay_rs.exe")
                    || same_process(&name, "fod.exe")
                    || same_process(&name, "presentmon.exe")
                    || same_process(&name, "fod.sensors.exe")
                {
                    continue;
                }
                if let Some(target) = target_name.as_deref() {
                    if same_process(&name, target) {
                        continue;
                    }
                }
                let usage = (process.cpu_usage() / cpu_count).clamp(0.0, 100.0);
                if best.as_ref().map(|best| usage > best.cpu).unwrap_or(true) {
                    best = Some(TopProcess { name, cpu: usage });
                }
            }
            top_process = best;
        }

        let (pages, hard, disk, queue, memory_ok, disk_ok) = perf.sample();
        let snapshot = sensor
            .lock()
            .map(|snapshot| snapshot.clone())
            .unwrap_or_default();
        let fresh = snapshot.fresh();
        let (vram_pct, cpu_temp, gpu_temp, cpu_mhz, gpu_mhz) = if fresh {
            let total = snapshot.gpu_vram_total_mb.unwrap_or(0.0);
            let used = snapshot.gpu_vram_used_mb.unwrap_or(0.0);
            let vram = if total > 0.0 {
                (used / total * 100.0).clamp(0.0, 100.0)
            } else {
                0.0
            };
            let cpu_mhz = if snapshot.cpu_clocks_mhz.is_empty() {
                0.0
            } else {
                snapshot.cpu_clocks_mhz.iter().sum::<f32>() / snapshot.cpu_clocks_mhz.len() as f32
            };
            (
                vram,
                snapshot.cpu_temp_c.unwrap_or(0.0),
                snapshot.gpu_temp_c.unwrap_or(0.0),
                cpu_mhz,
                snapshot.gpu_clock_mhz.unwrap_or(0.0),
            )
        } else {
            (0.0, 0.0, 0.0, 0.0, 0.0)
        };

        let latest = *lock(&latest_frame);
        let (frame_ms, cpu_busy, cpu_wait, gpu_busy, gpu_wait, display_latency) = latest
            .map(|sample| {
                (
                    sample.frame.frame_ms,
                    sample.frame.cpu_busy_ms,
                    sample.frame.cpu_wait_ms,
                    sample.frame.gpu_busy_ms,
                    sample.frame.gpu_wait_ms,
                    sample.frame.display_latency_ms,
                )
            })
            .unwrap_or_default();
        let game_thread = if frame_ms > 0.0 {
            (cpu_busy / frame_ms * 100.0).clamp(0.0, 100.0)
        } else {
            0.0
        };

        let cpu_load_value = atomic_tenths(&cpu_load);
        let ram_load_value = atomic_tenths(&ram_load);
        let gpu_raw = gpu_load.load(Ordering::Relaxed);
        let gpu_available = gpu_raw != u32::MAX;
        let gpu_load_value = if gpu_available {
            gpu_raw as f32 / 10.0
        } else {
            0.0
        };

        let mut sources = SOURCE_RAM;
        if memory_ok {
            sources |= SOURCE_MEMORY;
        }
        if disk_ok {
            sources |= SOURCE_DISK;
        }
        if fresh {
            sources |= SOURCE_SENSORS;
        }
        if gpu_available {
            sources |= SOURCE_GPU;
        }
        if top_process.is_some() {
            sources |= SOURCE_PROCESSES;
        }

        let sample = EventSample {
            t_ms: 0,
            frame_ms,
            cpu_busy_ms: cpu_busy,
            cpu_wait_ms: cpu_wait,
            gpu_busy_ms: gpu_busy,
            gpu_wait_ms: gpu_wait,
            display_latency_ms: display_latency,
            cpu_load: cpu_load_value,
            gpu_load: gpu_load_value,
            game_thread_load: game_thread,
            vram_pct,
            ram_pct: ram_load_value,
            pages_per_sec: pages,
            hard_faults: hard,
            disk_pct: disk,
            disk_queue: queue,
            cpu_temp_c: cpu_temp,
            gpu_temp_c: gpu_temp,
            cpu_mhz,
            gpu_mhz,
            top_process: top_process.clone(),
            sources,
        };

        let mut guard = lock(&ring);
        guard.push_back(ContextSample {
            at: Instant::now(),
            sample,
        });
        let max_samples = (settings_now.buffer_secs as usize * 1000 / SAMPLE_MS as usize).max(10);
        while guard.len() > max_samples {
            guard.pop_front();
        }
    }
}

fn finalize_event(
    pending: Pending,
    shared: &Arc<Mutex<StutterShared>>,
    settings: &Arc<Mutex<StutterSettings>>,
    ring: &Arc<Mutex<VecDeque<ContextSample>>>,
    session_game_events: &mut usize,
) {
    let settings_now = *lock(settings);
    let frame = pending.frame.frame;
    let samples = build_samples(ring, pending.trigger, &frame);
    let mut analysis = analyze(&frame, &samples, &settings_now, *session_game_events);
    if analysis.cause == Cause::Game {
        *session_game_events += 1;
    }

    let mut event = StutterEvent {
        id: pending.id,
        unix_ms: pending.unix_ms,
        time: pending.time,
        kind: pending.kind,
        duration_ms: frame.frame_ms,
        median_ms: pending.median_ms,
        cause: analysis.cause,
        confidence: analysis.confidence,
        repeat_every_s: None,
        frame: frame_at_zero(&samples, &frame),
        samples,
        checks: std::mem::take(&mut analysis.checks),
    };

    let (events, update_notice) = {
        let mut shared = lock(shared);
        event.repeat_every_s = repeat_interval(&shared.events, &event);
        let update_notice = shared
            .notice
            .as_ref()
            .map(|notice| notice.id == event.id && notice.at.elapsed() < Duration::from_secs(NOTICE_SECS))
            .unwrap_or(false);
        insert_event(&mut shared.events, event.clone());
        if update_notice {
            if let Some(notice) = shared.notice.as_mut() {
                notice.cause = event.cause;
            }
        }
        (shared.events.clone(), update_notice)
    };
    let _ = update_notice;
    save_events(&events);
}

fn build_samples(
    ring: &Arc<Mutex<VecDeque<ContextSample>>>,
    center: Instant,
    frame: &FrameMetrics,
) -> Vec<EventSample> {
    let radius = Duration::from_millis(EVENT_RADIUS_MS as u64);
    let mut samples: Vec<EventSample> = lock(ring)
        .iter()
        .filter_map(|sample| {
            let delta = signed_ms(sample.at, center);
            if delta.abs() <= radius.as_millis() as i64 {
                let mut event_sample = sample.sample.clone();
                event_sample.t_ms = delta as i32;
                Some(event_sample)
            } else {
                None
            }
        })
        .collect();

    samples.sort_by_key(|sample| sample.t_ms);
    let nearest = samples
        .iter()
        .enumerate()
        .min_by_key(|(_, sample)| sample.t_ms.abs())
        .map(|(index, _)| index);
    let base = nearest
        .map(|index| {
            let mut sample = samples[index].clone();
            sample.t_ms = 0;
            sample
        })
        .unwrap_or_default();
    let zero = frame_at_zero(&samples, frame);
    if let Some(index) = nearest {
        if samples[index].t_ms.abs() <= 120 {
            samples[index] = zero;
        } else {
            samples.push(zero);
        }
    } else {
        let mut inserted = zero;
        inserted.cpu_load = base.cpu_load;
        inserted.gpu_load = base.gpu_load;
        inserted.vram_pct = base.vram_pct;
        inserted.ram_pct = base.ram_pct;
        inserted.sources = base.sources;
        samples.push(inserted);
    }
    samples.sort_by_key(|sample| sample.t_ms);
    samples
}

fn frame_at_zero(samples: &[EventSample], frame: &FrameMetrics) -> EventSample {
    let mut zero = samples
        .iter()
        .min_by_key(|sample| sample.t_ms.abs())
        .cloned()
        .unwrap_or_default();
    zero.t_ms = 0;
    zero.frame_ms = frame.frame_ms;
    zero.cpu_busy_ms = frame.cpu_busy_ms;
    zero.cpu_wait_ms = frame.cpu_wait_ms;
    zero.gpu_busy_ms = frame.gpu_busy_ms;
    zero.gpu_wait_ms = frame.gpu_wait_ms;
    zero.display_latency_ms = frame.display_latency_ms;
    zero.game_thread_load = if frame.frame_ms > 0.0 {
        (frame.cpu_busy_ms / frame.frame_ms * 100.0).clamp(0.0, 100.0)
    } else {
        0.0
    };
    zero
}

fn provisional_cause(
    ring: &Arc<Mutex<VecDeque<ContextSample>>>,
    center: Instant,
    frame: &FrameMetrics,
    settings: &StutterSettings,
) -> Cause {
    let radius = Duration::from_millis(1200);
    let mut samples: Vec<EventSample> = lock(ring)
        .iter()
        .filter_map(|sample| {
            let delta = signed_ms(sample.at, center);
            if delta.abs() <= radius.as_millis() as i64 {
                let mut event_sample = sample.sample.clone();
                event_sample.t_ms = delta as i32;
                Some(event_sample)
            } else {
                None
            }
        })
        .collect();
    samples.sort_by_key(|sample| sample.t_ms);
    let zero = frame_at_zero(&samples, frame);
    if let Some(index) = samples
        .iter()
        .enumerate()
        .min_by_key(|(_, sample)| sample.t_ms.abs())
        .map(|(index, _)| index)
    {
        samples[index] = zero;
    } else {
        samples.push(zero);
    }
    analyze(frame, &samples, settings, 0).cause
}

struct Analysis {
    cause: Cause,
    confidence: Confidence,
    checks: Vec<Check>,
}

fn analyze(
    frame: &FrameMetrics,
    samples: &[EventSample],
    settings: &StutterSettings,
    session_game_events: usize,
) -> Analysis {
    let frame_ms = frame.frame_ms.max(0.1);
    let cpu_busy_pct = (frame.cpu_busy_ms / frame_ms * 100.0).clamp(0.0, 100.0);
    let gpu_busy_pct = (frame.gpu_busy_ms / frame_ms * 100.0).clamp(0.0, 100.0);

    let zero = samples
        .iter()
        .min_by_key(|sample| sample.t_ms.abs())
        .cloned()
        .unwrap_or_default();
    let window: Vec<&EventSample> = samples
        .iter()
        .filter(|sample| sample.t_ms >= -500 && sample.t_ms <= 500)
        .collect();
    let before: Vec<&EventSample> = samples
        .iter()
        .filter(|sample| sample.t_ms >= -3500 && sample.t_ms <= -500)
        .collect();
    let pre: Vec<&EventSample> = samples
        .iter()
        .filter(|sample| sample.t_ms >= -600 && sample.t_ms <= 0)
        .collect();

    let max_in_window = |value: fn(&EventSample) -> f32| -> f32 {
        window
            .iter()
            .map(|sample| value(sample))
            .fold(0.0, f32::max)
    };
    let max_in_pre = |value: fn(&EventSample) -> f32| -> f32 {
        pre.iter()
            .map(|sample| value(sample))
            .fold(0.0, f32::max)
    };
    let vram_pct = max_in_pre(|sample| sample.vram_pct);
    let ram_pct = max_in_pre(|sample| sample.ram_pct);
    let pages = max_in_pre(|sample| sample.pages_per_sec);
    let hard_faults = max_in_pre(|sample| sample.hard_faults);
    let disk_pct = max_in_window(|sample| sample.disk_pct);
    let disk_queue = max_in_window(|sample| sample.disk_queue);
    let gpu_load_now = zero.gpu_load;
    let gpu_load_before = samples
        .iter()
        .filter(|sample| (-500..=-50).contains(&sample.t_ms))
        .map(|sample| sample.gpu_load)
        .fold(0.0, f32::max);
    let background = window
        .iter()
        .filter_map(|sample| sample.top_process.clone())
        .max_by(|a, b| a.cpu.partial_cmp(&b.cpu).unwrap_or(std::cmp::Ordering::Equal));
    let pages_before = samples
        .iter()
        .filter(|sample| (-1000..=-500).contains(&sample.t_ms))
        .map(|sample| sample.pages_per_sec)
        .fold(0.0, f32::max);
    let ram_rising = pages > 5.0 && pages > pages_before * 1.2;
    let paging = ram_rising || hard_faults > 50.0;

    let before_gpu_mhz = average(
        before
            .iter()
            .map(|sample| sample.gpu_mhz)
            .filter(|value| *value > 0.0),
    );
    let before_cpu_mhz = average(
        before
            .iter()
            .map(|sample| sample.cpu_mhz)
            .filter(|value| *value > 0.0),
    );
    let (clock_now, clock_before, temp) = if zero.gpu_mhz > 0.0 && before_gpu_mhz.unwrap_or(0.0) > 0.0 {
        (zero.gpu_mhz, before_gpu_mhz.unwrap_or(0.0), zero.gpu_temp_c)
    } else {
        (zero.cpu_mhz, before_cpu_mhz.unwrap_or(0.0), zero.cpu_temp_c)
    };
    let clock_drop = if clock_before > 0.0 && clock_now > 0.0 {
        ((clock_before - clock_now) / clock_before * 100.0).max(0.0)
    } else {
        0.0
    };
    let thermal = clock_drop >= 15.0 && temp >= 85.0;

    let sources = zero.sources;
    let vram_available = sources & SOURCE_SENSORS != 0 && zero.vram_pct > 0.0;
    let gpu_available = frame.gpu_busy_ms > 0.0 && frame.frame_ms > 0.0;
    let cpu_available = frame.cpu_busy_ms > 0.0 && frame.frame_ms > 0.0;
    let gpu_load_available = sources & SOURCE_GPU != 0;
    let memory_available = sources & SOURCE_MEMORY != 0;
    let disk_available = sources & SOURCE_DISK != 0;
    let background_available = sources & SOURCE_PROCESSES != 0 && background.is_some();
    let thermal_available = sources & SOURCE_SENSORS != 0 && clock_before > 0.0 && temp > 0.0;

    let vram_cause = vram_available && vram_pct >= 95.0;
    let gpu_cause = gpu_available && gpu_busy_pct >= 95.0;
    let cpu_cause =
        cpu_available && cpu_busy_pct >= 90.0 && gpu_load_available && gpu_load_now < 80.0;
    let ram_cause = ram_pct >= 90.0 && paging;
    let disk_cause = disk_available && (disk_pct >= 90.0 || disk_queue > 2.0);
    let background_cause = background
        .as_ref()
        .map(|process| process.cpu >= 25.0)
        .unwrap_or(false);
    let thermal_cause = thermal_available && thermal;

    let gpu_drop_consequence = gpu_load_available
        && gpu_load_before >= 20.0
        && gpu_load_before - gpu_load_now >= 20.0
        && vram_cause;

    let mut checks = Vec::new();
    checks.push(Check {
        rule: CheckRule::Vram,
        status: if vram_cause {
            CheckStatus::Cause
        } else if vram_available {
            CheckStatus::Excluded
        } else {
            CheckStatus::Unknown
        },
        a: vram_pct,
        b: 0.0,
        c: 0.0,
        name: String::new(),
    });
    checks.push(Check {
        rule: CheckRule::Gpu,
        status: if gpu_drop_consequence {
            CheckStatus::Consequence
        } else if gpu_cause {
            CheckStatus::Cause
        } else if gpu_available {
            CheckStatus::Excluded
        } else {
            CheckStatus::Unknown
        },
        a: if gpu_drop_consequence {
            gpu_load_before
        } else {
            gpu_busy_pct
        },
        b: if gpu_drop_consequence { gpu_load_now } else { 0.0 },
        c: if gpu_drop_consequence { gpu_busy_pct } else { 0.0 },
        name: String::new(),
    });
    checks.push(Check {
        rule: CheckRule::Cpu,
        status: if cpu_cause {
            CheckStatus::Cause
        } else if cpu_available {
            CheckStatus::Excluded
        } else {
            CheckStatus::Unknown
        },
        a: cpu_busy_pct,
        b: gpu_load_now,
        c: 0.0,
        name: String::new(),
    });
    checks.push(Check {
        rule: CheckRule::Ram,
        status: if ram_cause {
            CheckStatus::Cause
        } else if memory_available {
            CheckStatus::Excluded
        } else {
            CheckStatus::Unknown
        },
        a: ram_pct,
        b: pages,
        c: hard_faults,
        name: String::new(),
    });
    checks.push(Check {
        rule: CheckRule::Disk,
        status: if disk_cause {
            CheckStatus::Cause
        } else if disk_available {
            CheckStatus::Excluded
        } else {
            CheckStatus::Unknown
        },
        a: disk_pct,
        b: disk_queue,
        c: 0.0,
        name: String::new(),
    });
    checks.push(Check {
        rule: CheckRule::Background,
        status: if background_cause {
            CheckStatus::Cause
        } else if background_available {
            CheckStatus::Excluded
        } else {
            CheckStatus::Unknown
        },
        a: background.as_ref().map(|process| process.cpu).unwrap_or(0.0),
        b: 0.0,
        c: 0.0,
        name: background
            .as_ref()
            .map(|process| process.name.clone())
            .unwrap_or_default(),
    });
    checks.push(Check {
        rule: CheckRule::Thermal,
        status: if thermal_cause {
            CheckStatus::Cause
        } else if thermal_available {
            CheckStatus::Excluded
        } else {
            CheckStatus::Unknown
        },
        a: clock_drop,
        b: temp,
        c: 0.0,
        name: String::new(),
    });

    let cause = if vram_cause {
        Cause::Vram
    } else if ram_cause {
        Cause::Ram
    } else if disk_cause {
        Cause::Disk
    } else if gpu_cause {
        Cause::GpuLimited
    } else if cpu_cause {
        Cause::CpuLimited
    } else if background_cause {
        Cause::Background
    } else if thermal_cause {
        Cause::Thermal
    } else {
        let hardware_unknown = checks.iter().any(|check| check.status == CheckStatus::Unknown);
        if hardware_unknown {
            Cause::Undetermined
        } else {
            Cause::Game
        }
    };

    checks.push(Check {
        rule: CheckRule::Game,
        status: if cause == Cause::Game {
            CheckStatus::Cause
        } else if checks.iter().any(|check| check.status == CheckStatus::Unknown) {
            CheckStatus::Unknown
        } else {
            CheckStatus::Excluded
        },
        a: (session_game_events + 1) as f32,
        b: 0.0,
        c: 0.0,
        name: String::new(),
    });

    let causes = checks
        .iter()
        .filter(|check| check.status == CheckStatus::Cause)
        .count()
        .saturating_sub(if cause == Cause::Game { 1 } else { 0 });
    let consequences = checks
        .iter()
        .filter(|check| check.status == CheckStatus::Consequence)
        .count();
    let unknown = checks
        .iter()
        .filter(|check| check.status == CheckStatus::Unknown)
        .count();
    let signs = causes + consequences;

    let confidence = if cause == Cause::Game {
        if session_game_events + 1 >= 3 {
            Confidence::Medium
        } else {
            Confidence::Low
        }
    } else if cause == Cause::Undetermined {
        Confidence::Low
    } else if causes == 1 && signs >= 2 && unknown == 0 {
        Confidence::High
    } else if signs >= 1 {
        Confidence::Medium
    } else {
        Confidence::Low
    };

    let _ = settings;
    Analysis {
        cause,
        confidence,
        checks,
    }
}

fn classify_frame(frame_ms: f32, median_ms: f32, settings: &StutterSettings) -> Option<EventKind> {
    if median_ms <= 0.0 || !frame_ms.is_finite() || frame_ms <= 0.0 {
        return None;
    }
    let freeze = frame_ms >= median_ms * settings.freeze_ratio
        || frame_ms >= settings.min_freeze_ms;
    if freeze {
        Some(EventKind::Freeze)
    } else if frame_ms >= median_ms * settings.micro_ratio {
        Some(EventKind::Micro)
    } else {
        None
    }
}

fn repeat_interval(events: &[StutterEvent], event: &StutterEvent) -> Option<f32> {
    let mut times: Vec<u64> = events
        .iter()
        .filter(|previous| previous.kind == event.kind)
        .filter(|previous| {
            let scale = event.duration_ms.abs().max(1.0);
            (previous.duration_ms - event.duration_ms).abs() <= scale * 0.2
        })
        .filter(|previous| event.unix_ms.saturating_sub(previous.unix_ms) <= REPEAT_WINDOW_MS)
        .map(|previous| previous.unix_ms)
        .take(3)
        .collect();
    times.push(event.unix_ms);
    if times.len() < 3 {
        return None;
    }
    repeat_every_from_times(&times)
}

fn repeat_every_from_times(times: &[u64]) -> Option<f32> {
    let mut times = times.to_vec();
    times.sort_unstable();
    times.dedup();
    if times.len() < 3 {
        return None;
    }
    let intervals: Vec<f32> = times
        .windows(2)
        .map(|pair| (pair[1] - pair[0]) as f32 / 1000.0)
        .filter(|interval| *interval > 0.0)
        .collect();
    if intervals.len() < 2 {
        return None;
    }
    let min = intervals.iter().copied().fold(f32::INFINITY, f32::min);
    let max = intervals.iter().copied().fold(0.0, f32::max);
    if min <= 0.0 || max / min > 1.2 {
        return None;
    }
    Some(intervals.iter().sum::<f32>() / intervals.len() as f32)
}

fn insert_event(events: &mut Vec<StutterEvent>, event: StutterEvent) {
    events.insert(0, event);
    events.truncate(MAX_EVENTS);
}

fn summary_of(events: &[StutterEvent]) -> StutterSummary {
    let mut summary = StutterSummary::default();
    let mut causes: HashMap<Cause, usize> = HashMap::new();
    for event in events {
        match event.kind {
            EventKind::Micro => summary.micro += 1,
            EventKind::Freeze => summary.freeze += 1,
        }
        summary.worst_ms = summary.worst_ms.max(event.duration_ms);
        *causes.entry(event.cause).or_default() += 1;
    }
    let total = events.len();
    let best = causes.values().copied().max().unwrap_or(0);
    summary.top_cause = events
        .iter()
        .find(|event| causes.get(&event.cause).copied() == Some(best))
        .map(|event| (event.cause, best, total));
    summary
}

fn median_of_sorted(values: &[f32]) -> f32 {
    if values.is_empty() {
        return 0.0;
    }
    let middle = values.len() / 2;
    if values.len() % 2 == 0 {
        (values[middle - 1] + values[middle]) / 2.0
    } else {
        values[middle]
    }
}

fn average(values: impl Iterator<Item = f32>) -> Option<f32> {
    let mut sum = 0.0;
    let mut count = 0usize;
    for value in values {
        if value.is_finite() {
            sum += value;
            count += 1;
        }
    }
    (count > 0).then_some(sum / count as f32)
}

fn signed_ms(a: Instant, b: Instant) -> i64 {
    if a >= b {
        a.duration_since(b).as_millis() as i64
    } else {
        -(b.duration_since(a).as_millis() as i64)
    }
}

fn atomic_tenths(value: &AtomicU32) -> f32 {
    let raw = value.load(Ordering::Relaxed);
    if raw == u32::MAX {
        0.0
    } else {
        raw as f32 / 10.0
    }
}

fn same_process(name: &str, target: &str) -> bool {
    fn trim(value: &str) -> &str {
        let value = value.trim();
        if value.len() >= 4 && value[value.len() - 4..].eq_ignore_ascii_case(".exe") {
            &value[..value.len() - 4]
        } else {
            value
        }
    }
    trim(name).eq_ignore_ascii_case(trim(target))
}

fn unix_now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_millis() as u64)
        .unwrap_or(0)
}

fn local_time_string() -> String {
    #[cfg(windows)]
    unsafe {
        use windows_sys::Win32::Foundation::SYSTEMTIME;
        use windows_sys::Win32::System::SystemInformation::GetLocalTime;
        let mut time = std::mem::zeroed::<SYSTEMTIME>();
        GetLocalTime(&mut time);
        format!(
            "{:02}:{:02}:{:02}",
            time.wHour, time.wMinute, time.wSecond
        )
    }
    #[cfg(not(windows))]
    {
        String::new()
    }
}

#[cfg(windows)]
fn beep() {
    use windows_sys::Win32::System::Diagnostics::Debug::MessageBeep;
    use windows_sys::Win32::UI::WindowsAndMessaging::MB_ICONWARNING;
    unsafe {
        MessageBeep(MB_ICONWARNING);
    }
}

#[cfg(not(windows))]
fn beep() {}

fn events_path() -> Option<PathBuf> {
    config::config_path().map(|path| path.with_file_name("events.json"))
}

#[derive(Serialize, Deserialize)]
struct EventsFile {
    #[serde(default)]
    version: u32,
    #[serde(default)]
    events: Vec<StutterEvent>,
}

fn load_events() -> Vec<StutterEvent> {
    let Some(path) = events_path() else {
        return Vec::new();
    };
    let Ok(text) = fs::read_to_string(path) else {
        return Vec::new();
    };
    let Ok(mut file) = serde_json::from_str::<EventsFile>(&text) else {
        return Vec::new();
    };
    file.events
        .sort_by(|a, b| b.unix_ms.cmp(&a.unix_ms));
    file.events.truncate(MAX_EVENTS);
    file.events
}

fn save_events(events: &[StutterEvent]) {
    let Some(path) = events_path() else {
        return;
    };
    let Some(dir) = path.parent() else {
        return;
    };
    let _ = fs::create_dir_all(dir);
    let file = EventsFile {
        version: 1,
        events: events.to_vec(),
    };
    let Ok(text) = serde_json::to_string_pretty(&file) else {
        return;
    };
    let temp = path.with_extension("json.tmp");
    if fs::write(&temp, text).is_err() {
        return;
    }
    if fs::rename(&temp, &path).is_err() {
        let _ = fs::remove_file(&path);
        let _ = fs::rename(&temp, &path);
    }
}

pub fn cause_label(cause: Cause) -> &'static str {
    match cause {
        Cause::GpuLimited => tr!("GPU bound", "GPU упёрлась"),
        Cause::CpuLimited => tr!("CPU bound", "CPU упёрся"),
        Cause::Vram => tr!("VRAM full", "Видеопамять заполнена"),
        Cause::Ram => tr!("RAM shortage / paging", "Нехватка RAM / подкачка"),
        Cause::Disk => tr!("Disk load", "Загрузка с диска"),
        Cause::Background => tr!("Background process", "Фоновый процесс"),
        Cause::Thermal => tr!("Thermal throttling", "Перегрев / сброс частот"),
        Cause::Game => tr!("Likely the game itself", "Вероятно, проблема в самой игре"),
        Cause::Undetermined => tr!("Not determined", "Не определено"),
    }
}

pub fn short_cause_label(cause: Cause) -> &'static str {
    match cause {
        Cause::GpuLimited => tr!("GPU", "GPU"),
        Cause::CpuLimited => tr!("CPU", "CPU"),
        Cause::Vram => tr!("VRAM", "VRAM"),
        Cause::Ram => tr!("RAM", "RAM"),
        Cause::Disk => tr!("DISK", "ДИСК"),
        Cause::Background => tr!("BG", "ФОН"),
        Cause::Thermal => tr!("THERMAL", "ТЕРМО"),
        Cause::Game => tr!("GAME", "ИГРА"),
        Cause::Undetermined => tr!("N/A", "Н/Д"),
    }
}

pub fn confidence_label(confidence: Confidence) -> &'static str {
    match confidence {
        Confidence::High => tr!("high", "высокая"),
        Confidence::Medium => tr!("medium", "средняя"),
        Confidence::Low => tr!("low", "низкая"),
    }
}

pub fn kind_label(kind: EventKind) -> &'static str {
    match kind {
        EventKind::Micro => tr!("Micro-stutter", "Микрофриз"),
        EventKind::Freeze => tr!("Stutter", "Фриз"),
    }
}

pub fn kind_short_label(kind: EventKind) -> &'static str {
    match kind {
        EventKind::Micro => tr!("MICRO", "МИКРО"),
        EventKind::Freeze => tr!("STUTTER", "ФРИЗ"),
    }
}

pub fn check_status_label(status: CheckStatus) -> &'static str {
    match status {
        CheckStatus::Cause => tr!("cause", "причина"),
        CheckStatus::Consequence => tr!("consequence", "следствие"),
        CheckStatus::Excluded => tr!("not the cause", "не причина"),
        CheckStatus::Unknown => tr!("no data", "нет данных"),
    }
}

pub fn cause_color(cause: Cause) -> eframe::egui::Color32 {
    match cause {
        Cause::GpuLimited => theme::GPU,
        Cause::CpuLimited => theme::CPU,
        Cause::Vram | Cause::Disk | Cause::Thermal => theme::RED,
        Cause::Ram | Cause::Background => theme::YELLOW,
        Cause::Game => theme::accent(),
        Cause::Undetermined => theme::MUTED,
    }
}

// ---------------------------------------------------------------------------
// PDH counters: paging and disk load
// ---------------------------------------------------------------------------

#[cfg(windows)]
struct PerfCounters {
    query: windows_sys::Win32::System::Performance::PDH_HQUERY,
    pages: windows_sys::Win32::System::Performance::PDH_HCOUNTER,
    hard_faults: windows_sys::Win32::System::Performance::PDH_HCOUNTER,
    disk_time: windows_sys::Win32::System::Performance::PDH_HCOUNTER,
    disk_queue: windows_sys::Win32::System::Performance::PDH_HCOUNTER,
    memory_ok: bool,
    disk_ok: bool,
}

#[cfg(windows)]
impl PerfCounters {
    fn new() -> Self {
        use windows_sys::Win32::System::Performance::{
            PdhAddEnglishCounterW, PdhCollectQueryData, PdhOpenQueryW, PDH_HCOUNTER,
        };
        let mut counters = Self {
            query: std::ptr::null_mut(),
            pages: std::ptr::null_mut(),
            hard_faults: std::ptr::null_mut(),
            disk_time: std::ptr::null_mut(),
            disk_queue: std::ptr::null_mut(),
            memory_ok: false,
            disk_ok: false,
        };
        unsafe {
            if PdhOpenQueryW(std::ptr::null(), 0, &mut counters.query) != 0 {
                return counters;
            }
            let add = |path: &str| -> PDH_HCOUNTER {
                let wide: Vec<u16> = path.encode_utf16().chain(std::iter::once(0)).collect();
                let mut counter: PDH_HCOUNTER = std::ptr::null_mut();
                if PdhAddEnglishCounterW(counters.query, wide.as_ptr(), 0, &mut counter) == 0 {
                    counter
                } else {
                    std::ptr::null_mut()
                }
            };
            counters.pages = add(r"\Memory\Pages/sec");
            counters.hard_faults = add(r"\Memory\Pages Input/sec");
            counters.disk_time = add(r"\PhysicalDisk(_Total)\% Disk Time");
            counters.disk_queue = add(r"\PhysicalDisk(_Total)\Current Disk Queue Length");
            counters.memory_ok = !counters.pages.is_null() && !counters.hard_faults.is_null();
            counters.disk_ok = !counters.disk_time.is_null() && !counters.disk_queue.is_null();
            let _ = PdhCollectQueryData(counters.query);
        }
        counters
    }

    fn sample(&mut self) -> (f32, f32, f32, f32, bool, bool) {
        use windows_sys::Win32::System::Performance::PdhCollectQueryData;
        if self.query.is_null() {
            return (0.0, 0.0, 0.0, 0.0, false, false);
        }
        unsafe {
            if PdhCollectQueryData(self.query) != 0 {
                return (0.0, 0.0, 0.0, 0.0, false, false);
            }
        }
        let pages = read_counter(self.pages);
        let hard = read_counter(self.hard_faults);
        let disk = read_counter(self.disk_time);
        let queue = read_counter(self.disk_queue);
        let memory_ok = self.memory_ok && pages.is_some() && hard.is_some();
        let disk_ok = self.disk_ok && disk.is_some() && queue.is_some();
        (
            pages.unwrap_or(0.0).clamp(0.0, 100_000.0),
            hard.unwrap_or(0.0).clamp(0.0, 100_000.0),
            disk.unwrap_or(0.0).clamp(0.0, 100.0),
            queue.unwrap_or(0.0).clamp(0.0, 100.0),
            memory_ok,
            disk_ok,
        )
    }
}

#[cfg(windows)]
impl Drop for PerfCounters {
    fn drop(&mut self) {
        use windows_sys::Win32::System::Performance::PdhCloseQuery;
        if !self.query.is_null() {
            unsafe {
                PdhCloseQuery(self.query);
            }
        }
    }
}

#[cfg(windows)]
fn read_counter(
    counter: windows_sys::Win32::System::Performance::PDH_HCOUNTER,
) -> Option<f32> {
    use windows_sys::Win32::System::Performance::{
        PdhGetFormattedCounterValue, PDH_FMT_COUNTERVALUE, PDH_FMT_DOUBLE,
    };
    if counter.is_null() {
        return None;
    }
    unsafe {
        let mut value = std::mem::zeroed::<PDH_FMT_COUNTERVALUE>();
        let status = PdhGetFormattedCounterValue(
            counter,
            PDH_FMT_DOUBLE,
            std::ptr::null_mut(),
            &mut value,
        );
        if status != 0 || value.CStatus > 1 {
            return None;
        }
        let number = value.Anonymous.doubleValue;
        number.is_finite().then_some(number as f32)
    }
}

#[cfg(not(windows))]
struct PerfCounters;

#[cfg(not(windows))]
impl PerfCounters {
    fn new() -> Self {
        Self
    }

    fn sample(&mut self) -> (f32, f32, f32, f32, bool, bool) {
        (0.0, 0.0, 0.0, 0.0, false, false)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn event(id: u64, unix_ms: u64, duration_ms: f32, kind: EventKind) -> StutterEvent {
        StutterEvent {
            id,
            unix_ms,
            time: String::new(),
            kind,
            duration_ms,
            median_ms: 7.0,
            cause: Cause::Undetermined,
            confidence: Confidence::Low,
            repeat_every_s: None,
            frame: EventSample::default(),
            samples: Vec::new(),
            checks: Vec::new(),
        }
    }

    #[test]
    fn median_handles_even_and_odd_lengths() {
        assert_eq!(median_of_sorted(&[1.0, 3.0, 8.0]), 3.0);
        assert_eq!(median_of_sorted(&[1.0, 3.0, 8.0, 10.0]), 5.5);
    }

    #[test]
    fn frame_classification_uses_both_thresholds() {
        let settings = StutterSettings::default();
        assert_eq!(classify_frame(25.0, 10.0, &settings), Some(EventKind::Micro));
        assert_eq!(
            classify_frame(31.0, 10.0, &settings),
            Some(EventKind::Freeze)
        );
        assert_eq!(
            classify_frame(60.0, 10.0, &settings),
            Some(EventKind::Freeze)
        );
        assert_eq!(classify_frame(19.0, 10.0, &settings), None);
    }

    #[test]
    fn repeat_requires_three_close_intervals() {
        assert!(repeat_every_from_times(&[0, 30_000, 60_000, 90_000]).is_some());
        assert!(repeat_every_from_times(&[0, 20_000, 60_000, 90_000]).is_none());
    }

    #[test]
    fn event_history_is_capped() {
        let mut events = Vec::new();
        for index in 0..(MAX_EVENTS + 5) {
            insert_event(
                &mut events,
                event(index as u64, index as u64, 30.0, EventKind::Micro),
            );
        }
        assert_eq!(events.len(), MAX_EVENTS);
        assert_eq!(events[0].id, (MAX_EVENTS + 4) as u64);
    }

    #[test]
    fn vram_cause_counts_gpu_drop_as_a_sign() {
        let frame = FrameMetrics {
            frame_ms: 142.0,
            cpu_busy_ms: 21.0,
            cpu_wait_ms: 121.0,
            gpu_busy_ms: 18.0,
            gpu_wait_ms: 124.0,
            display_latency_ms: 160.0,
        };
        let mut samples = Vec::new();
        for (t, vram, gpu) in [(-800, 91.0, 94.0), (-400, 98.0, 94.0), (0, 98.0, 31.0)] {
            samples.push(EventSample {
                t_ms: t,
                frame_ms: if t == 0 { 142.0 } else { 7.0 },
                gpu_load: gpu,
                vram_pct: vram,
                ram_pct: 70.0,
                cpu_temp_c: 56.0,
                gpu_temp_c: 60.0,
                cpu_mhz: 4800.0,
                gpu_mhz: 2400.0,
                sources: SOURCE_MEMORY
                    | SOURCE_DISK
                    | SOURCE_SENSORS
                    | SOURCE_GPU
                    | SOURCE_PROCESSES
                    | SOURCE_RAM,
                top_process: Some(TopProcess {
                    name: "explorer.exe".to_owned(),
                    cpu: 2.0,
                }),
                ..Default::default()
            });
        }
        let analysis = analyze(&frame, &samples, &StutterSettings::default(), 0);
        assert_eq!(analysis.cause, Cause::Vram);
        assert_eq!(analysis.confidence, Confidence::High);
    }
}
