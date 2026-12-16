//! Stutter (micro-freeze) analysis.
//!
//! PresentMon sends one `FrameContext` per presented frame. A background
//! thread runs a small state machine against the previous 5 seconds, groups
//! long frames that belong to one visible stutter, samples sensors/PDH and
//! reads ETW file operations + the Windows Event Log. The page and overlay
//! only read small snapshots; nothing expensive runs on the UI thread.

use std::collections::VecDeque;
use std::fs;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};
use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::{Arc, Mutex, MutexGuard};
use std::thread;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};
use sysinfo::{Pid, ProcessesToUpdate, System};

use crate::config;
use crate::presentmon::FrameContext;
use crate::sensors::SensorSnapshot;
use crate::stutter_analysis::{self, EventLogCache};
use crate::stutter_etw::{self, EtwLogger, EtwShared, FileOp};
use crate::theme;

const SAMPLE_MS: u64 = 200;
const MAX_EVENTS: usize = 200;
const NOTICE_SECS: u64 = 5;
const FINALIZE_QUIET_MS: u64 = 3000;
const GROUP_GAP_MS: u64 = 2000;
const WARMUP_MS: u64 = 10_000;
const RESUME_IGNORE_MS: u64 = 5000;
const MEDIAN_WINDOW_MS: u64 = 5000;
const FRAME_KEEP_MS: u64 = 10_000;
const MIN_FRAMES: usize = 100;
const MEDIAN_REFRESH_MS: u64 = 100;
const CAP_SHIFT_MS: u64 = 3000;
const ANALYSIS_RADIUS_MS: i64 = 3000;
const EVENTS_SCHEMA: u32 = 2;

pub const SOURCE_MEMORY: u8 = 1;
pub const SOURCE_DISK: u8 = 2;
pub const SOURCE_SENSORS: u8 = 4;
pub const SOURCE_GPU: u8 = 8;
pub const SOURCE_PROCESSES: u8 = 16;
pub const SOURCE_RAM: u8 = 32;
pub const SOURCE_DRIVER: u8 = 64;

#[derive(Clone, Copy, Debug)]
pub struct StutterSettings {
    pub enabled: bool,
    pub micro_ms: f32,
    pub freeze_ms: f32,
    pub median_extra_ms: f32,
    pub overlay_line: bool,
    pub sound: bool,
}

impl Default for StutterSettings {
    fn default() -> Self {
        Self {
            enabled: true,
            micro_ms: 25.0,
            freeze_ms: 50.0,
            median_extra_ms: 8.0,
            overlay_line: true,
            sound: false,
        }
    }
}

impl StutterSettings {
    pub fn sanitized(self) -> Self {
        let micro_ms = self.micro_ms.clamp(25.0, 49.9);
        Self {
            enabled: self.enabled,
            micro_ms,
            freeze_ms: self.freeze_ms.clamp((micro_ms + 0.1).max(50.0), 1000.0),
            median_extra_ms: self.median_extra_ms.clamp(8.0, 100.0),
            overlay_line: self.overlay_line,
            sound: self.sound,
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
    Disk,
    Cpu,
    Gpu,
    Driver,
    Background,
    Shaders,
    Overclock,
    GameNetwork,
    Undetermined,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Certainty {
    Proven,
    Likely,
    Suspicion,
    Undetermined,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CheckRule {
    Disk,
    Cpu,
    Gpu,
    Driver,
    Background,
    Shaders,
    Overclock,
    Vram,
    Ram,
    Temperatures,
    Game,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CheckStatus {
    Cause,
    NotCause,
    NoData,
    Context,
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

impl Check {
    pub fn new(rule: CheckRule, status: CheckStatus) -> Self {
        Self {
            rule,
            status,
            a: 0.0,
            b: 0.0,
            c: 0.0,
            name: String::new(),
        }
    }

    pub fn values(mut self, a: f32, b: f32, c: f32) -> Self {
        self.a = a;
        self.b = b;
        self.c = c;
        self
    }

    pub fn named(mut self, name: impl Into<String>) -> Self {
        self.name = name.into();
        self
    }
}

#[derive(Clone, Copy, Debug, Default)]
pub struct FrameMetrics {
    pub frame_ms: f32,
    pub display_ms: f32,
    pub cpu_busy_ms: f32,
    pub cpu_wait_ms: f32,
    pub gpu_busy_ms: f32,
    pub gpu_wait_ms: f32,
    pub display_latency_ms: f32,
    pub qpc_ms: f64,
    pub swapchain: u64,
}

impl FrameMetrics {
    pub fn from_context(frame: &FrameContext) -> Self {
        Self {
            frame_ms: frame.frame_ms,
            display_ms: frame.display_interval_ms.unwrap_or(frame.frame_ms),
            cpu_busy_ms: frame.cpu_busy_ms,
            cpu_wait_ms: frame.cpu_wait_ms,
            gpu_busy_ms: frame.gpu_busy_ms,
            gpu_wait_ms: frame.gpu_wait_ms,
            display_latency_ms: frame.display_latency_ms,
            qpc_ms: frame.qpc_ms,
            swapchain: frame.swapchain,
        }
    }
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
    #[serde(default)]
    pub display_ms: f32,
    pub cpu_busy_ms: f32,
    pub cpu_wait_ms: f32,
    pub gpu_busy_ms: f32,
    pub gpu_wait_ms: f32,
    pub display_latency_ms: f32,
    pub cpu_load: f32,
    pub gpu_load: f32,
    pub game_cpu_pct: f32,
    pub vram_pct: f32,
    pub ram_pct: f32,
    pub disk_pct: f32,
    pub disk_latency_ms: f32,
    pub disk_queue: f32,
    pub dpc_pct: f32,
    pub cpu_temp_c: f32,
    pub gpu_temp_c: f32,
    pub cpu_mhz: f32,
    pub gpu_mhz: f32,
    pub top_process: Option<TopProcess>,
    pub sources: u8,
}

impl EventSample {
    pub fn has(&self, source: u8) -> bool {
        self.sources & source != 0
    }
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
    pub certainty: Certainty,
    #[serde(default)]
    pub repeat_every_s: Option<f32>,
    #[serde(default)]
    pub manual: bool,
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
    pub certainty: Certainty,
    pub repeat_every_s: Option<f32>,
    pub manual: bool,
}

#[derive(Clone, Debug, Default)]
pub struct StutterSummary {
    pub micro: usize,
    pub freeze: usize,
    pub worst_ms: f32,
    pub top_cause: Option<(Cause, usize, usize)>,
    pub analysis_ms: f32,
    pub etw_available: bool,
    pub etw_error: Option<String>,
    pub etw_ops: u64,
}

#[derive(Clone, Copy, Debug)]
pub struct StutterNotice {
    pub duration_ms: f32,
    pub cause: Cause,
    pub certainty: Certainty,
    pub analyzing: bool,
}

struct NoticeState {
    duration_ms: f32,
    cause: Cause,
    certainty: Certainty,
    at: Instant,
    finalized: bool,
}

struct StutterShared {
    events: Vec<StutterEvent>,
    notice: Option<NoticeState>,
    analysis_ms: f32,
    etw_available: bool,
    etw_error: Option<String>,
    etw_ops: u64,
}

#[derive(Clone, Copy, Debug)]
pub struct CompletedEvent {
    pub id: u64,
    pub unix_ms: u64,
    pub trigger: Instant,
    pub end: Instant,
    pub kind: EventKind,
    pub duration_ms: f32,
    pub median_ms: f32,
    pub manual: bool,
    pub frame: FrameContext,
    pub process_id: u32,
}

// ---------------------------------------------------------------------------
// Detector
// ---------------------------------------------------------------------------

#[derive(Clone, Copy, Debug)]
struct FramePoint {
    at: Instant,
    metrics: FrameMetrics,
    process_id: u32,
}

struct PendingEvent {
    id: u64,
    unix_ms: u64,
    trigger: Instant,
    last_long: Instant,
    end: Instant,
    kind: EventKind,
    duration_ms: f32,
    median_ms: f32,
    manual: bool,
    worst: FramePoint,
    process_id: u32,
}

pub struct Detector {
    settings: StutterSettings,
    frames: VecDeque<FramePoint>,
    median_window: VecDeque<(Instant, f32)>,
    last_frame: Option<Instant>,
    ignore_until: Instant,
    paused: bool,
    pending: Option<PendingEvent>,
    cap_candidate: Option<(f32, Instant)>,
    last_median_at: Instant,
    median_ms: f32,
    next_id: u64,
    manual_request: bool,
}

impl Detector {
    pub fn new(settings: StutterSettings) -> Self {
        let now = Instant::now();
        Self {
            settings: settings.sanitized(),
            frames: VecDeque::new(),
            median_window: VecDeque::new(),
            last_frame: None,
            ignore_until: now + Duration::from_millis(WARMUP_MS),
            paused: false,
            pending: None,
            cap_candidate: None,
            last_median_at: now - Duration::from_secs(1),
            median_ms: 0.0,
            next_id: 1,
            manual_request: false,
        }
    }

    pub fn set_settings(&mut self, settings: StutterSettings) {
        self.settings = settings.sanitized();
    }

    /// New PresentMon session: drop everything and ignore the first 10 s.
    pub fn reset(&mut self, now: Instant) {
        self.frames.clear();
        self.median_window.clear();
        self.last_frame = None;
        self.pending = None;
        self.cap_candidate = None;
        self.median_ms = 0.0;
        self.paused = false;
        self.ignore_until = now + Duration::from_millis(WARMUP_MS);
        self.last_median_at = now - Duration::from_secs(1);
    }

    /// Alt+Tab or minimize: stop at once and throw the unfinished event away.
    pub fn pause(&mut self, _now: Instant) {
        self.paused = true;
        self.pending = None;
        self.cap_candidate = None;
    }

    /// Back in the game: clear the buffer, rebuild the median, ignore 5 s.
    pub fn resume(&mut self, now: Instant) {
        self.paused = false;
        self.frames.clear();
        self.median_window.clear();
        self.pending = None;
        self.cap_candidate = None;
        self.median_ms = 0.0;
        self.ignore_until = now + Duration::from_millis(RESUME_IGNORE_MS);
        self.last_median_at = now - Duration::from_secs(1);
    }

    pub fn is_paused(&self) -> bool {
        self.paused
    }

    /// Duration and id of the event that is still collecting frames.
    pub fn pending_snapshot(&self) -> Option<(u64, f32, EventKind, Instant)> {
        self.pending.as_ref().map(|pending| {
            (
                pending.id,
                pending.duration_ms,
                pending.kind,
                pending.trigger,
            )
        })
    }

    pub fn manual(&mut self, now: Instant) -> Option<CompletedEvent> {
        if self.paused {
            return None;
        }
        if let Some(pending) = self.pending.take() {
            return Some(self.finish(pending, now, true));
        }
        let cutoff = now.checked_sub(Duration::from_secs(10)).unwrap_or(now);
        let worst = self
            .frames
            .iter()
            .filter(|frame| frame.at >= cutoff)
            .copied()
            .max_by(|a, b| {
                a.metrics
                    .display_ms
                    .partial_cmp(&b.metrics.display_ms)
                    .unwrap_or(std::cmp::Ordering::Equal)
            })?;
        let mut kind = EventKind::Micro;
        if let (Some(median), true) = (self.current_median(now), true) {
            let (micro, freeze) = thresholds(self.settings, median);
            if worst.metrics.display_ms >= freeze {
                kind = EventKind::Freeze;
            }
            let _ = micro;
        }
        let metrics = worst.metrics;
        let frame = FrameContext {
            at: worst.at,
            qpc_ms: metrics.qpc_ms,
            frame_ms: metrics.frame_ms,
            display_interval_ms: Some(metrics.display_ms),
            cpu_busy_ms: metrics.cpu_busy_ms,
            cpu_wait_ms: metrics.cpu_wait_ms,
            gpu_busy_ms: metrics.gpu_busy_ms,
            gpu_wait_ms: metrics.gpu_wait_ms,
            display_latency_ms: metrics.display_latency_ms,
            process_id: worst.process_id,
            swapchain: metrics.swapchain,
        };
        let id = self.take_id();
        Some(CompletedEvent {
            id,
            unix_ms: unix_now_ms(),
            trigger: worst.at,
            end: now,
            kind,
            duration_ms: metrics.display_ms.max(0.1),
            median_ms: self.median_ms,
            manual: true,
            frame,
            process_id: worst.process_id,
        })
    }

    pub fn push(&mut self, now: Instant, frame: FrameContext) -> Vec<CompletedEvent> {
        let mut done = Vec::new();
        let metrics = FrameMetrics::from_context(&frame);
        if !metrics.frame_ms.is_finite()
            || metrics.frame_ms <= 0.0
            || metrics.frame_ms > 10_000.0
            || !metrics.display_ms.is_finite()
            || metrics.display_ms <= 0.0
        {
            return done;
        }

        if let Some(last) = self.last_frame {
            if now.saturating_duration_since(last) > Duration::from_secs(5) {
                // PresentMon stalled or the game lost focus without a message.
                self.resume(now);
            } else if now.saturating_duration_since(last) > Duration::from_millis(GROUP_GAP_MS) {
                if let Some(pending) = self.pending.take() {
                    if now.saturating_duration_since(pending.last_long)
                        >= Duration::from_millis(GROUP_GAP_MS)
                    {
                        let end = pending.last_long;
                        done.push(self.finish(pending, end, false));
                    } else {
                        self.pending = Some(pending);
                    }
                }
            }
        }
        self.last_frame = Some(now);
        if self.paused {
            return done;
        }

        self.update_median(now);
        let point = FramePoint {
            at: now,
            metrics,
            process_id: frame.process_id,
        };
        self.frames.push_back(point);
        self.trim_frames(now);
        self.median_window.push_back((now, metrics.display_ms));
        self.trim_median(now);

        if now < self.ignore_until {
            return done;
        }
        let Some(median) = self.current_median(now) else {
            return done;
        };
        if self.median_window.len() < MIN_FRAMES {
            return done;
        }
        let (micro_threshold, freeze_threshold) = thresholds(self.settings, median);
        let frame_ms = metrics.display_ms;
        if frame_ms < 25.0 {
            self.cap_candidate = None;
            return done;
        }

        // A sustained FPS cap change is not a stutter: after 3 s of stable
        // frames adopt the new median and discard anything that looked long.
        if frame_ms > micro_threshold {
            let candidate_stable = self
                .cap_candidate
                .map(|(candidate, _)| within_percent(frame_ms, candidate, 0.12))
                .unwrap_or(false);
            if candidate_stable {
                if let Some((candidate, since)) = self.cap_candidate {
                    if now.saturating_duration_since(since) >= Duration::from_millis(CAP_SHIFT_MS) {
                        self.median_ms = candidate;
                        self.median_window.clear();
                        if self
                            .pending
                            .as_ref()
                            .map(|pending| pending.trigger >= since)
                            .unwrap_or(false)
                        {
                            self.pending = None;
                        }
                        self.cap_candidate = None;
                        return done;
                    }
                }
            } else {
                self.cap_candidate = Some((frame_ms, now));
            }
        } else {
            self.cap_candidate = None;
        }

        let kind = if frame_ms >= freeze_threshold {
            Some(EventKind::Freeze)
        } else if frame_ms >= micro_threshold {
            Some(EventKind::Micro)
        } else {
            None
        };
        let Some(kind) = kind else {
            return done;
        };

        if let Some(pending) = self.pending.as_mut() {
            if now.saturating_duration_since(pending.last_long)
                < Duration::from_millis(GROUP_GAP_MS)
            {
                pending.duration_ms = (pending.duration_ms + frame_ms).min(60_000.0);
                pending.last_long = now;
                pending.end = now;
                if kind == EventKind::Freeze {
                    pending.kind = EventKind::Freeze;
                }
                if frame_ms > pending.worst.metrics.display_ms {
                    pending.worst = point;
                }
                return done;
            }
        }
        if let Some(pending) = self.pending.take() {
            let end = pending.last_long;
            done.push(self.finish(pending, end, false));
        }

        let id = self.take_id();
        self.pending = Some(PendingEvent {
            id,
            unix_ms: unix_now_ms(),
            trigger: now,
            last_long: now,
            end: now,
            kind,
            duration_ms: frame_ms,
            median_ms: median,
            manual: false,
            worst: point,
            process_id: frame.process_id,
        });
        done
    }

    pub fn tick(&mut self, now: Instant) -> Vec<CompletedEvent> {
        if self.paused {
            self.pending = None;
            return Vec::new();
        }
        if let Some(pending) = &self.pending {
            if now.saturating_duration_since(pending.last_long)
                >= Duration::from_millis(FINALIZE_QUIET_MS)
            {
                let pending = self.pending.take().unwrap();
                let end = pending.last_long;
                return vec![self.finish(pending, end, false)];
            }
        }
        if let Some((_, since)) = self.cap_candidate {
            if now.saturating_duration_since(since) >= Duration::from_millis(CAP_SHIFT_MS) {
                self.cap_candidate = None;
            }
        }
        Vec::new()
    }

    pub fn samples_between(&self, from: Instant, to: Instant) -> Vec<(i32, FrameMetrics)> {
        let origin = from;
        self.frames
            .iter()
            .filter(|frame| frame.at >= from && frame.at <= to)
            .map(|frame| {
                (
                    frame.at.saturating_duration_since(origin).as_millis() as i32,
                    frame.metrics,
                )
            })
            .take(600)
            .collect()
    }

    fn finish(&self, pending: PendingEvent, end: Instant, manual: bool) -> CompletedEvent {
        let metrics = pending.worst.metrics;
        CompletedEvent {
            id: pending.id,
            unix_ms: pending.unix_ms,
            trigger: pending.trigger,
            end,
            kind: pending.kind,
            duration_ms: pending.duration_ms.max(metrics.display_ms),
            median_ms: pending.median_ms,
            manual: manual || pending.manual,
            frame: FrameContext {
                at: pending.worst.at,
                qpc_ms: metrics.qpc_ms,
                frame_ms: metrics.frame_ms,
                display_interval_ms: Some(metrics.display_ms),
                cpu_busy_ms: metrics.cpu_busy_ms,
                cpu_wait_ms: metrics.cpu_wait_ms,
                gpu_busy_ms: metrics.gpu_busy_ms,
                gpu_wait_ms: metrics.gpu_wait_ms,
                display_latency_ms: metrics.display_latency_ms,
                process_id: pending.process_id,
                swapchain: metrics.swapchain,
            },
            process_id: pending.process_id,
        }
    }

    fn current_median(&self, now: Instant) -> Option<f32> {
        let cutoff = now.checked_sub(Duration::from_millis(MEDIAN_WINDOW_MS))?;
        let count = self
            .median_window
            .iter()
            .filter(|(at, _)| *at >= cutoff)
            .count();
        if count >= MIN_FRAMES && self.median_ms > 0.0 {
            Some(self.median_ms)
        } else {
            None
        }
    }

    fn update_median(&mut self, now: Instant) {
        if now.saturating_duration_since(self.last_median_at)
            < Duration::from_millis(MEDIAN_REFRESH_MS)
        {
            return;
        }
        self.last_median_at = now;
        self.trim_median(now);
        if self.median_window.len() < MIN_FRAMES {
            return;
        }
        let mut values: Vec<f32> = self.median_window.iter().map(|(_, ms)| *ms).collect();
        values.sort_by(|a, b| a.partial_cmp(b).unwrap_or(std::cmp::Ordering::Equal));
        self.median_ms = median_of_sorted(&values);
    }

    fn trim_median(&mut self, now: Instant) {
        let Some(cutoff) = now.checked_sub(Duration::from_millis(MEDIAN_WINDOW_MS)) else {
            return;
        };
        while self
            .median_window
            .front()
            .map(|(at, _)| *at < cutoff)
            .unwrap_or(false)
        {
            self.median_window.pop_front();
        }
    }

    fn trim_frames(&mut self, now: Instant) {
        let Some(cutoff) = now.checked_sub(Duration::from_millis(FRAME_KEEP_MS)) else {
            return;
        };
        while self
            .frames
            .front()
            .map(|frame| frame.at < cutoff)
            .unwrap_or(false)
        {
            self.frames.pop_front();
        }
    }

    fn take_id(&mut self) -> u64 {
        let id = self.next_id;
        self.next_id = self.next_id.wrapping_add(1).max(1);
        id
    }
}

fn thresholds(settings: StutterSettings, median: f32) -> (f32, f32) {
    let extra = median + settings.median_extra_ms;
    (
        settings.micro_ms.max(extra).max(25.0),
        settings.freeze_ms.max(extra).max(50.0),
    )
}

fn within_percent(value: f32, reference: f32, percent: f32) -> bool {
    if reference <= 0.0 {
        return false;
    }
    ((value - reference) / reference).abs() <= percent
}

fn median_of_sorted(values: &[f32]) -> f32 {
    if values.is_empty() {
        return 0.0;
    }
    let middle = values.len() / 2;
    if values.len() % 2 == 0 {
        (values[middle - 1] + values[middle]) * 0.5
    } else {
        values[middle]
    }
}

// ---------------------------------------------------------------------------
// Engine
// ---------------------------------------------------------------------------

enum Control {
    Capture {
        active: bool,
        process: Option<String>,
        pid: u32,
    },
    Focus(Option<u32>),
    Configure(StutterSettings),
    Manual,
    ClearEvents,
    Shutdown,
}

pub struct StutterEngine {
    shared: Arc<Mutex<StutterShared>>,
    settings: Arc<Mutex<StutterSettings>>,
    frames: Sender<FrameContext>,
    control: Sender<Control>,
    capture_active: Arc<AtomicBool>,
    target: Arc<Mutex<Option<String>>>,
    generation: Arc<AtomicU64>,
    latest_frame: Arc<Mutex<Option<FrameContext>>>,
    latest_pid: Arc<AtomicU32>,
    stop: Arc<AtomicBool>,
    analyzer: Option<thread::JoinHandle<()>>,
    sampler: Option<thread::JoinHandle<()>>,
    focus: Option<thread::JoinHandle<()>>,
}

impl StutterEngine {
    pub fn start(
        settings: StutterSettings,
        sensor: Arc<Mutex<SensorSnapshot>>,
        cpu_load: Arc<AtomicU32>,
        gpu_load: Arc<AtomicU32>,
        ram_load: Arc<AtomicU32>,
    ) -> Self {
        let shared = Arc::new(Mutex::new(StutterShared {
            events: load_events(),
            notice: None,
            analysis_ms: 0.0,
            etw_available: false,
            etw_error: None,
            etw_ops: 0,
        }));
        let settings = Arc::new(Mutex::new(settings.sanitized()));
        let capture_active = Arc::new(AtomicBool::new(false));
        let target = Arc::new(Mutex::new(None));
        let generation = Arc::new(AtomicU64::new(0));
        let latest_frame = Arc::new(Mutex::new(None));
        let latest_pid = Arc::new(AtomicU32::new(0));
        let ring = Arc::new(Mutex::new(VecDeque::new()));
        let stop = Arc::new(AtomicBool::new(false));
        let (frame_tx, frame_rx) = mpsc::channel();
        let (control_tx, control_rx) = mpsc::channel();

        let analyzer = {
            let shared = Arc::clone(&shared);
            let settings = Arc::clone(&settings);
            let capture_active = Arc::clone(&capture_active);
            let target = Arc::clone(&target);
            let generation = Arc::clone(&generation);
            let latest_frame = Arc::clone(&latest_frame);
            let latest_pid = Arc::clone(&latest_pid);
            let ring = Arc::clone(&ring);
            let stop = Arc::clone(&stop);
            thread::Builder::new()
                .name("stutter-analysis".to_owned())
                .spawn(move || {
                    analyzer_loop(
                        frame_rx,
                        control_rx,
                        shared,
                        settings,
                        ring,
                        capture_active,
                        target,
                        generation,
                        latest_frame,
                        latest_pid,
                        stop,
                    );
                })
                .expect("stutter analyzer thread")
        };
        let sampler = {
            let ring = Arc::clone(&ring);
            let settings = Arc::clone(&settings);
            let capture_active = Arc::clone(&capture_active);
            let generation = Arc::clone(&generation);
            let latest_frame = Arc::clone(&latest_frame);
            let latest_pid = Arc::clone(&latest_pid);
            let stop = Arc::clone(&stop);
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
                        generation,
                        latest_frame,
                        latest_pid,
                        stop,
                    );
                })
                .expect("stutter sampler thread")
        };
        let focus = {
            let control = control_tx.clone();
            let stop = Arc::clone(&stop);
            let target = Arc::clone(&target);
            let capture_active = Arc::clone(&capture_active);
            thread::Builder::new()
                .name("stutter-focus".to_owned())
                .spawn(move || focus_loop(control, stop, target, capture_active))
                .expect("stutter focus thread")
        };

        Self {
            shared,
            settings,
            frames: frame_tx,
            control: control_tx,
            capture_active,
            target,
            generation,
            latest_frame,
            latest_pid,
            stop,
            analyzer: Some(analyzer),
            sampler: Some(sampler),
            focus: Some(focus),
        }
    }

    pub fn frame_sender(&self) -> Sender<FrameContext> {
        self.frames.clone()
    }

    pub fn set_capture_active(&self, active: bool, process: Option<String>, pid: u32) {
        self.capture_active.store(active, Ordering::SeqCst);
        if let Ok(mut target) = self.target.lock() {
            *target = if active { process } else { None };
        }
        if active {
            self.generation.fetch_add(1, Ordering::SeqCst);
            if let Ok(mut latest) = self.latest_frame.lock() {
                *latest = None;
            }
        }
        let _ = self.control.send(Control::Capture {
            active,
            process: None,
            pid,
        });
    }

    pub fn configure(&self, settings: StutterSettings) {
        let settings = settings.sanitized();
        if let Ok(mut current) = self.settings.lock() {
            *current = settings;
        }
        let _ = self.control.send(Control::Configure(settings));
    }

    pub fn manual(&self) {
        let _ = self.control.send(Control::Manual);
    }

    pub fn clear_events(&self) {
        let _ = self.control.send(Control::ClearEvents);
        if let Ok(mut shared) = self.shared.lock() {
            shared.events.clear();
            shared.notice = None;
        }
        if let Some(path) = events_path() {
            let _ = fs::remove_file(path);
        }
    }

    pub fn events(&self) -> Vec<EventSummary> {
        let shared = lock(&self.shared);
        shared
            .events
            .iter()
            .map(|event| EventSummary {
                id: event.id,
                time: event.time.clone(),
                kind: event.kind,
                duration_ms: event.duration_ms,
                cause: event.cause,
                certainty: event.certainty,
                repeat_every_s: event.repeat_every_s,
                manual: event.manual,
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
        summary_of(&shared)
    }

    pub fn has_events(&self) -> bool {
        !lock(&self.shared).events.is_empty()
    }

    pub fn notice(&self) -> Option<StutterNotice> {
        let shared = lock(&self.shared);
        let notice = shared.notice.as_ref()?;
        if notice.at.elapsed() > Duration::from_secs(NOTICE_SECS) {
            return None;
        }
        Some(StutterNotice {
            duration_ms: notice.duration_ms,
            cause: notice.cause,
            certainty: notice.certainty,
            analyzing: !notice.finalized,
        })
    }

    pub fn analysis_ms(&self) -> f32 {
        lock(&self.shared).analysis_ms
    }
}

impl Drop for StutterEngine {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::SeqCst);
        let _ = self.control.send(Control::Shutdown);
        if let Some(handle) = self.analyzer.take() {
            let _ = handle.join();
        }
        if let Some(handle) = self.sampler.take() {
            let _ = handle.join();
        }
        if let Some(handle) = self.focus.take() {
            let _ = handle.join();
        }
    }
}

fn focus_loop(
    control: Sender<Control>,
    stop: Arc<AtomicBool>,
    target: Arc<Mutex<Option<String>>>,
    capture_active: Arc<AtomicBool>,
) {
    let own_pid = std::process::id();
    let mut last: Option<Option<u32>> = None;
    while !stop.load(Ordering::SeqCst) {
        thread::sleep(Duration::from_millis(500));
        if !capture_active.load(Ordering::SeqCst) {
            if last != Some(None) {
                let _ = control.send(Control::Focus(None));
                last = Some(None);
            }
            continue;
        }
        let target_name = lock(&target).clone();
        let focused = stutter_etw::foreground_process(own_pid).and_then(|(pid, name)| {
            if is_desktop_process(&name) {
                return None;
            }
            if let Some(target) = target_name.as_deref() {
                if !same_process(&name, target) {
                    return None;
                }
            }
            Some(pid)
        });
        if last != Some(focused) {
            let _ = control.send(Control::Focus(focused));
            last = Some(focused);
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn analyzer_loop(
    receiver: Receiver<FrameContext>,
    control: Receiver<Control>,
    shared: Arc<Mutex<StutterShared>>,
    settings: Arc<Mutex<StutterSettings>>,
    ring: Arc<Mutex<VecDeque<ContextSample>>>,
    capture_active: Arc<AtomicBool>,
    target: Arc<Mutex<Option<String>>>,
    generation: Arc<AtomicU64>,
    latest_frame: Arc<Mutex<Option<FrameContext>>>,
    latest_pid: Arc<AtomicU32>,
    stop: Arc<AtomicBool>,
) {
    let mut detector = Detector::new(*lock(&settings));
    let mut logger: Option<EtwLogger> = None;
    let mut etw: Option<Arc<Mutex<EtwShared>>> = None;
    let mut etw_pid = 0u32;
    let mut etw_ops_seen = 0u64;
    let mut focused_pid: Option<u32> = None;
    let mut main_swapchain = 0u64;
    let mut log_cache = EventLogCache::default();
    let mut notice_id = 0u64;
    let mut first_focus = true;
    let mut seen_generation = generation.load(Ordering::SeqCst);

    loop {
        if stop.load(Ordering::SeqCst) {
            break;
        }
        while let Ok(command) = control.try_recv() {
            match command {
                Control::Capture { active, .. } => {
                    detector.reset(Instant::now());
                    main_swapchain = 0;
                    etw_ops_seen = 0;
                    notice_id = 0;
                    logger = None;
                    etw = None;
                    etw_pid = 0;
                    first_focus = true;
                    if !active {
                        focused_pid = None;
                    }
                }
                Control::Focus(pid) => {
                    match pid {
                        Some(pid) if Some(pid) != focused_pid => {
                            focused_pid = Some(pid);
                            if first_focus {
                                detector.reset(Instant::now());
                                first_focus = false;
                            } else {
                                detector.resume(Instant::now());
                            }
                            main_swapchain = 0;
                        }
                        Some(_) => {}
                        None => {
                            if focused_pid.is_some() {
                                detector.pause(Instant::now());
                            }
                            focused_pid = None;
                        }
                    }
                    if focused_pid != Some(etw_pid) {
                        logger = None;
                        etw = None;
                        etw_pid = 0;
                    }
                }
                Control::Configure(new_settings) => {
                    detector.set_settings(new_settings);
                    if !new_settings.enabled {
                        detector.reset(Instant::now());
                        logger = None;
                        etw = None;
                        etw_pid = 0;
                    }
                }
                Control::Manual => {
                    if let Some(event) = detector.manual(Instant::now()) {
                        finalize_completed(
                            event,
                            &mut detector,
                            &shared,
                            &ring,
                            etw.as_ref(),
                            &settings,
                            &mut log_cache,
                            &mut notice_id,
                        );
                    }
                }
                Control::ClearEvents => {
                    if let Ok(mut shared) = shared.lock() {
                        shared.events.clear();
                        shared.notice = None;
                    }
                    save_events(&[]);
                }
                Control::Shutdown => return,
            }
        }

        let generation_now = generation.load(Ordering::SeqCst);
        if generation_now != seen_generation {
            seen_generation = generation_now;
            detector.reset(Instant::now());
            main_swapchain = 0;
            etw_ops_seen = 0;
            notice_id = 0;
            logger = None;
            etw = None;
            etw_pid = 0;
            first_focus = true;
            if let Ok(mut latest) = latest_frame.lock() {
                *latest = None;
            }
        }

        match receiver.recv_timeout(Duration::from_millis(100)) {
            Ok(frame) => {
                let current = *lock(&settings);
                if !current.enabled || !capture_active.load(Ordering::SeqCst) {
                    continue;
                }
                if frame.process_id == 0 || frame.process_id == std::process::id() {
                    continue;
                }
                if let Some(pid) = focused_pid {
                    if frame.process_id != pid {
                        continue;
                    }
                } else {
                    continue;
                }
                if frame.swapchain != 0 {
                    if main_swapchain == 0 {
                        main_swapchain = frame.swapchain;
                    } else if frame.swapchain != main_swapchain {
                        continue;
                    }
                }
                if etw_pid != frame.process_id {
                    let (new_logger, new_shared) =
                        stutter_etw::start(frame.process_id, frame.qpc_ms, frame.at);
                    logger = new_logger;
                    etw = Some(new_shared);
                    etw_pid = frame.process_id;
                    etw_ops_seen = 0;
                }
                let now = frame.at;
                let completed = detector.push(now, frame.clone());
                if let Ok(mut latest) = latest_frame.lock() {
                    *latest = Some(frame.clone());
                }
                latest_pid.store(frame.process_id, Ordering::Relaxed);
                if let Some((id, duration_ms, kind, trigger)) = detector.pending_snapshot() {
                    if kind == EventKind::Freeze {
                        let cause = provisional_cause(&ring, etw.as_ref(), trigger);
                        if id != notice_id {
                            notice_id = id;
                            if current.sound {
                                beep();
                            }
                            if let Ok(mut shared) = shared.lock() {
                                shared.notice = Some(NoticeState {
                                    duration_ms,
                                    cause,
                                    certainty: Certainty::Undetermined,
                                    at: trigger,
                                    finalized: false,
                                });
                            }
                        } else if let Ok(mut shared) = shared.lock() {
                            if let Some(notice) = shared.notice.as_mut() {
                                if !notice.finalized {
                                    notice.duration_ms = duration_ms;
                                    notice.cause = cause;
                                }
                            }
                        }
                    }
                }
                for event in completed {
                    finalize_completed(
                        event,
                        &mut detector,
                        &shared,
                        &ring,
                        etw.as_ref(),
                        &settings,
                        &mut log_cache,
                        &mut notice_id,
                    );
                }
            }
            Err(mpsc::RecvTimeoutError::Timeout) => {}
            Err(mpsc::RecvTimeoutError::Disconnected) => break,
        }

        for event in detector.tick(Instant::now()) {
            finalize_completed(
                event,
                &mut detector,
                &shared,
                &ring,
                etw.as_ref(),
                &settings,
                &mut log_cache,
                &mut notice_id,
            );
        }

        if let Some(etw) = &etw {
            let (available, error, ops) = {
                let guard = lock(etw);
                (guard.available, guard.error.clone(), guard.ops_seen)
            };
            if ops != etw_ops_seen || {
                let shared = lock(&shared);
                shared.etw_available != available
            } {
                etw_ops_seen = ops;
                if let Ok(mut shared) = shared.lock() {
                    shared.etw_available = available;
                    shared.etw_error = error;
                    shared.etw_ops = ops;
                }
            }
        } else if let Ok(mut shared) = shared.lock() {
            if shared.etw_available || shared.etw_error.is_some() {
                shared.etw_available = false;
                shared.etw_ops = 0;
            }
        }
    }
    drop(logger);
}

#[allow(clippy::too_many_arguments)]
fn finalize_completed(
    completed: CompletedEvent,
    detector: &mut Detector,
    shared: &Arc<Mutex<StutterShared>>,
    ring: &Arc<Mutex<VecDeque<ContextSample>>>,
    etw: Option<&Arc<Mutex<EtwShared>>>,
    settings: &Arc<Mutex<StutterSettings>>,
    log_cache: &mut EventLogCache,
    notice_id: &mut u64,
) {
    let started = Instant::now();
    let from = completed
        .trigger
        .checked_sub(Duration::from_millis(ANALYSIS_RADIUS_MS as u64))
        .unwrap_or(completed.trigger);
    let to = completed
        .trigger
        .checked_add(Duration::from_millis(ANALYSIS_RADIUS_MS as u64))
        .unwrap_or(completed.trigger);
    let from_for_samples = from;
    let mut frames = detector.samples_between(from, to);
    let offset = completed
        .trigger
        .saturating_duration_since(from_for_samples)
        .as_millis() as i32;
    for frame in &mut frames {
        frame.0 -= offset;
    }
    frames.retain(|(t_ms, _)| (-ANALYSIS_RADIUS_MS..=ANALYSIS_RADIUS_MS).contains(&(*t_ms as i64)));
    let context = {
        let guard = lock(ring);
        guard
            .iter()
            .filter(|sample| sample.at >= from && sample.at <= to)
            .cloned()
            .collect::<Vec<_>>()
    };
    let samples = build_samples(&frames, &context, &completed);
    let frame_sample = samples
        .iter()
        .min_by_key(|sample| sample.t_ms.abs())
        .cloned()
        .unwrap_or_else(|| {
            let metrics = FrameMetrics::from_context(&completed.frame);
            EventSample {
                frame_ms: metrics.frame_ms,
                display_ms: metrics.display_ms,
                cpu_busy_ms: metrics.cpu_busy_ms,
                cpu_wait_ms: metrics.cpu_wait_ms,
                gpu_busy_ms: metrics.gpu_busy_ms,
                gpu_wait_ms: metrics.gpu_wait_ms,
                display_latency_ms: metrics.display_latency_ms,
                ..EventSample::default()
            }
        });
    let event_from = completed.trigger;
    let event_to = completed
        .trigger
        .checked_add(Duration::from_millis(completed.duration_ms.max(0.1) as u64))
        .unwrap_or(completed.trigger);
    let ops = etw
        .map(|etw| {
            let guard = lock(etw);
            guard
                .ops
                .iter()
                .filter_map(|op| {
                    let op_end = op
                        .at
                        .checked_add(Duration::from_secs_f32((op.duration_ms / 1000.0).max(0.0)))
                        .unwrap_or(op.at);
                    let start = op.at.max(event_from);
                    let end = op_end.min(event_to);
                    if end <= start {
                        return None;
                    }
                    let mut clipped = op.clone();
                    clipped.at = start;
                    clipped.duration_ms =
                        end.saturating_duration_since(start).as_secs_f32() * 1000.0;
                    Some(clipped)
                })
                .collect::<Vec<FileOp>>()
        })
        .unwrap_or_default();
    let log = stutter_analysis::system_events(completed.unix_ms, log_cache);
    let input = stutter_analysis::AnalysisInput {
        manual: completed.manual,
        duration_ms: completed.duration_ms,
        median_ms: completed.median_ms,
        frame_ms: completed.frame.frame_ms,
        display_ms: completed
            .frame
            .display_interval_ms
            .unwrap_or(completed.frame.frame_ms),
        cpu_busy_ms: completed.frame.cpu_busy_ms,
        cpu_wait_ms: completed.frame.cpu_wait_ms,
        gpu_busy_ms: completed.frame.gpu_busy_ms,
        gpu_wait_ms: completed.frame.gpu_wait_ms,
        process_id: completed.process_id,
        event_from,
        samples: &samples,
        ops: &ops,
        log: &log,
        etw_available: etw.map(|etw| lock(etw).available).unwrap_or(false),
    };
    let analysis = stutter_analysis::analyze(&input);
    let mut event = StutterEvent {
        id: completed.id,
        unix_ms: completed.unix_ms,
        time: local_time_string(),
        kind: completed.kind,
        duration_ms: completed.duration_ms,
        median_ms: completed.median_ms,
        cause: analysis.cause,
        certainty: analysis.certainty,
        repeat_every_s: None,
        manual: completed.manual,
        frame: frame_sample,
        samples,
        checks: analysis.checks,
    };
    let (analysis_ms, save) = {
        let mut guard = lock(shared);
        insert_event(&mut guard.events, event.clone());
        update_repeats(&mut guard.events);
        if let Some(stored) = guard
            .events
            .iter()
            .find(|stored| stored.id == event.id)
            .cloned()
        {
            event = stored;
        }
        if guard
            .notice
            .as_ref()
            .map(|notice| notice.at.elapsed() <= Duration::from_secs(NOTICE_SECS))
            .unwrap_or(false)
            && *notice_id == event.id
        {
            if let Some(notice) = guard.notice.as_mut() {
                notice.duration_ms = event.duration_ms;
                notice.cause = event.cause;
                notice.certainty = event.certainty;
                notice.finalized = true;
            }
        }
        let measured = started.elapsed().as_secs_f32() * 1000.0;
        guard.analysis_ms = if guard.analysis_ms > 0.0 {
            guard.analysis_ms * 0.75 + measured * 0.25
        } else {
            measured
        };
        (measured, guard.events.clone())
    };
    let _ = settings;
    save_events(&save);
    if analysis_ms > 250.0 {
        eprintln!("[stutter] analysis took {analysis_ms:.0} ms");
    }
}

fn build_samples(
    frames: &[(i32, FrameMetrics)],
    context: &[ContextSample],
    completed: &CompletedEvent,
) -> Vec<EventSample> {
    let mut result = Vec::with_capacity(frames.len().max(1));
    for (t_ms, metrics) in frames {
        let at = if *t_ms >= 0 {
            completed
                .trigger
                .checked_add(Duration::from_millis(*t_ms as u64))
                .unwrap_or(completed.trigger)
        } else {
            completed
                .trigger
                .checked_sub(Duration::from_millis(t_ms.unsigned_abs() as u64))
                .unwrap_or(completed.trigger)
        };
        let base = context
            .iter()
            .rev()
            .find(|sample| sample.at <= at)
            .map(|sample| sample.sample.clone())
            .unwrap_or_default();
        let mut sample = base;
        sample.t_ms = *t_ms;
        sample.frame_ms = metrics.frame_ms;
        sample.display_ms = metrics.display_ms;
        sample.cpu_busy_ms = metrics.cpu_busy_ms;
        sample.cpu_wait_ms = metrics.cpu_wait_ms;
        sample.gpu_busy_ms = metrics.gpu_busy_ms;
        sample.gpu_wait_ms = metrics.gpu_wait_ms;
        sample.display_latency_ms = metrics.display_latency_ms;
        if metrics.frame_ms > 0.0 {
            sample.game_cpu_pct =
                (metrics.cpu_busy_ms / metrics.frame_ms * 100.0).clamp(0.0, 100.0);
        }
        result.push(sample);
    }
    if result.is_empty() {
        let base = context
            .last()
            .map(|sample| sample.sample.clone())
            .unwrap_or_default();
        let metrics = FrameMetrics::from_context(&completed.frame);
        result.push(EventSample {
            frame_ms: metrics.frame_ms,
            display_ms: metrics.display_ms,
            cpu_busy_ms: metrics.cpu_busy_ms,
            cpu_wait_ms: metrics.cpu_wait_ms,
            gpu_busy_ms: metrics.gpu_busy_ms,
            gpu_wait_ms: metrics.gpu_wait_ms,
            display_latency_ms: metrics.display_latency_ms,
            game_cpu_pct: if metrics.frame_ms > 0.0 {
                (metrics.cpu_busy_ms / metrics.frame_ms * 100.0).clamp(0.0, 100.0)
            } else {
                0.0
            },
            ..base
        });
    }
    if let Some(index) = result
        .iter()
        .enumerate()
        .min_by_key(|(_, sample)| sample.t_ms.abs())
        .map(|(index, _)| index)
    {
        let metrics = FrameMetrics::from_context(&completed.frame);
        let sample = &mut result[index];
        sample.t_ms = 0;
        sample.frame_ms = metrics.frame_ms;
        sample.display_ms = metrics.display_ms;
        sample.cpu_busy_ms = metrics.cpu_busy_ms;
        sample.cpu_wait_ms = metrics.cpu_wait_ms;
        sample.gpu_busy_ms = metrics.gpu_busy_ms;
        sample.gpu_wait_ms = metrics.gpu_wait_ms;
        sample.display_latency_ms = metrics.display_latency_ms;
        if metrics.frame_ms > 0.0 {
            sample.game_cpu_pct =
                (metrics.cpu_busy_ms / metrics.frame_ms * 100.0).clamp(0.0, 100.0);
        }
    }
    result
}

fn provisional_cause(
    ring: &Arc<Mutex<VecDeque<ContextSample>>>,
    etw: Option<&Arc<Mutex<EtwShared>>>,
    at: Instant,
) -> Cause {
    if let Some(etw) = etw {
        let guard = lock(etw);
        let from = at.checked_sub(Duration::from_millis(500)).unwrap_or(at);
        if guard.ops.iter().any(|op| {
            let end = op
                .at
                .checked_add(Duration::from_secs_f32((op.duration_ms / 1000.0).max(0.0)))
                .unwrap_or(op.at);
            end >= at && op.at >= from && op.duration_ms >= 20.0
        }) {
            return Cause::Disk;
        }
    }
    let guard = lock(ring);
    let closest = guard.iter().min_by_key(|sample| {
        if sample.at >= at {
            sample.at.saturating_duration_since(at)
        } else {
            at.saturating_duration_since(sample.at)
        }
    });
    if let Some(sample) = closest.map(|sample| &sample.sample) {
        if sample.frame_ms > 0.0 {
            let gpu = sample.gpu_busy_ms / sample.frame_ms;
            let cpu = sample.cpu_busy_ms / sample.frame_ms;
            if gpu >= 0.85 {
                return Cause::Gpu;
            }
            if cpu >= 0.85 {
                return Cause::Cpu;
            }
        }
    }
    Cause::Undetermined
}

fn sampler_loop(
    ring: Arc<Mutex<VecDeque<ContextSample>>>,
    settings: Arc<Mutex<StutterSettings>>,
    sensor: Arc<Mutex<SensorSnapshot>>,
    cpu_load: Arc<AtomicU32>,
    gpu_load: Arc<AtomicU32>,
    ram_load: Arc<AtomicU32>,
    capture_active: Arc<AtomicBool>,
    generation: Arc<AtomicU64>,
    latest_frame: Arc<Mutex<Option<FrameContext>>>,
    latest_pid: Arc<AtomicU32>,
    stop: Arc<AtomicBool>,
) {
    let mut system = System::new_all().expect("stutter sysinfo initialization");
    let mut perf = PerfCounters::new();
    let mut top_process: Option<TopProcess> = None;
    let mut last_process_refresh = Instant::now() - Duration::from_secs(2);
    let cpu_count = thread::available_parallelism()
        .map(|count| count.get())
        .unwrap_or(1) as f32;
    let mut seen_generation = generation.load(Ordering::SeqCst);
    while !stop.load(Ordering::SeqCst) {
        thread::sleep(Duration::from_millis(SAMPLE_MS));
        let generation_now = generation.load(Ordering::SeqCst);
        if generation_now != seen_generation {
            seen_generation = generation_now;
            lock(&ring).clear();
            top_process = None;
            last_process_refresh = Instant::now() - Duration::from_secs(2);
        }
        if !settings.lock().map(|s| s.enabled).unwrap_or(false)
            || !capture_active.load(Ordering::SeqCst)
        {
            lock(&ring).clear();
            continue;
        }

        if last_process_refresh.elapsed() >= Duration::from_secs(1) {
            last_process_refresh = Instant::now();
            system.refresh_processes(ProcessesToUpdate::All, true);
            let game_pid = latest_pid.load(Ordering::Relaxed);
            let mut best: Option<TopProcess> = None;
            for process in system.processes().values() {
                let pid = process.pid();
                if game_pid != 0 && pid.as_u32() == game_pid {
                    continue;
                }
                let name = process.name().to_string_lossy().to_string();
                if is_own_process(&name) {
                    continue;
                }
                let usage = (process.cpu_usage() / cpu_count).clamp(0.0, 100.0);
                if best.as_ref().map(|best| usage > best.cpu).unwrap_or(true) {
                    best = Some(TopProcess { name, cpu: usage });
                }
            }
            top_process = best;
        }

        let (pages, hard, disk, queue, disk_latency, dpc, memory_ok, disk_ok) = perf.sample();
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
        let game_pid = latest_pid.load(Ordering::Relaxed);
        let game_cpu = if game_pid != 0 {
            system
                .process(Pid::from_u32(game_pid))
                .map(|process| (process.cpu_usage() / cpu_count).clamp(0.0, 100.0))
                .unwrap_or(0.0)
        } else {
            0.0
        };
        let latest = latest_frame.lock().ok().and_then(|frame| *frame);
        let (frame_ms, display_ms, cpu_busy, cpu_wait, gpu_busy, gpu_wait, display_latency) =
            latest
                .map(|frame| {
                    (
                        frame.frame_ms,
                        frame.display_interval_ms.unwrap_or(frame.frame_ms),
                        frame.cpu_busy_ms,
                        frame.cpu_wait_ms,
                        frame.gpu_busy_ms,
                        frame.gpu_wait_ms,
                        frame.display_latency_ms,
                    )
                })
                .unwrap_or_default();

        let mut sources = SOURCE_RAM;
        if memory_ok {
            sources |= SOURCE_MEMORY;
        }
        if disk_ok {
            sources |= SOURCE_DISK | SOURCE_DRIVER;
        }
        if fresh {
            sources |= SOURCE_SENSORS;
        }
        if gpu_load.load(Ordering::Relaxed) != u32::MAX {
            sources |= SOURCE_GPU;
        }
        if top_process.is_some() {
            sources |= SOURCE_PROCESSES;
        }
        let sample = EventSample {
            t_ms: 0,
            frame_ms,
            display_ms,
            cpu_busy_ms: cpu_busy,
            cpu_wait_ms: cpu_wait,
            gpu_busy_ms: gpu_busy,
            gpu_wait_ms: gpu_wait,
            display_latency_ms: display_latency,
            cpu_load: atomic_tenths(&cpu_load),
            gpu_load: {
                let raw = gpu_load.load(Ordering::Relaxed);
                if raw == u32::MAX {
                    0.0
                } else {
                    raw as f32 / 10.0
                }
            },
            game_cpu_pct: game_cpu,
            vram_pct,
            ram_pct: atomic_tenths(&ram_load),
            disk_pct: disk,
            disk_latency_ms: disk_latency,
            disk_queue: queue,
            dpc_pct: dpc,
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
        let max_samples = 60;
        while guard.len() > max_samples {
            guard.pop_front();
        }
        let _ = (pages, hard);
    }
}

// ---------------------------------------------------------------------------
// Persistence, summaries, labels
// ---------------------------------------------------------------------------

fn events_path() -> Option<PathBuf> {
    config::config_path().and_then(|path| path.parent().map(|dir| dir.join("events.json")))
}

#[derive(Serialize, Deserialize)]
struct EventsFile {
    version: u32,
    events: Vec<StutterEvent>,
}

fn load_events() -> Vec<StutterEvent> {
    let Some(path) = events_path() else {
        return Vec::new();
    };
    let Ok(raw) = fs::read(&path) else {
        return Vec::new();
    };
    let parsed = serde_json::from_slice::<EventsFile>(&raw)
        .ok()
        .filter(|file| file.version == EVENTS_SCHEMA);
    match parsed {
        Some(mut file) => {
            file.events.retain(sane_event);
            file.events.sort_by(|a, b| b.unix_ms.cmp(&a.unix_ms));
            file.events.truncate(MAX_EVENTS);
            file.events
        }
        None => {
            // Old schema or a broken file: preserve one copy, then remove the
            // original so the next launch does not create another .bak.
            if config::backup_file(&path).is_some() {
                let _ = fs::remove_file(&path);
            }
            Vec::new()
        }
    }
}

fn sane_event(event: &StutterEvent) -> bool {
    event.duration_ms.is_finite()
        && event.duration_ms > 0.0
        && event.unix_ms > 0
        && event
            .samples
            .iter()
            .all(|sample| sample.frame_ms.is_finite())
}

fn save_events(events: &[StutterEvent]) {
    let Some(path) = events_path() else {
        return;
    };
    if let Some(dir) = path.parent() {
        let _ = fs::create_dir_all(dir);
    }
    let file = EventsFile {
        version: EVENTS_SCHEMA,
        events: events.to_vec(),
    };
    let Ok(bytes) = serde_json::to_vec_pretty(&file) else {
        return;
    };
    let temporary = path.with_extension("json.tmp");
    if fs::write(&temporary, bytes).is_ok() {
        // Windows refuses to replace an existing file with rename.
        let _ = fs::remove_file(&path);
        let _ = fs::rename(temporary, path);
    }
}

fn summary_of(shared: &StutterShared) -> StutterSummary {
    let mut summary = StutterSummary {
        analysis_ms: shared.analysis_ms,
        etw_available: shared.etw_available,
        etw_error: shared.etw_error.clone(),
        etw_ops: shared.etw_ops,
        ..StutterSummary::default()
    };
    let mut counts: Vec<(Cause, usize)> = Vec::new();
    for event in &shared.events {
        if event.kind == EventKind::Freeze {
            summary.freeze += 1;
        } else {
            summary.micro += 1;
        }
        summary.worst_ms = summary.worst_ms.max(event.duration_ms);
        if let Some((_, count)) = counts.iter_mut().find(|(cause, _)| *cause == event.cause) {
            *count += 1;
        } else {
            counts.push((event.cause, 1));
        }
    }
    if let Some((cause, count)) = counts
        .iter()
        .max_by_key(|(_, count)| *count)
        .map(|(cause, count)| (*cause, *count))
    {
        summary.top_cause = Some((cause, count, shared.events.len()));
    }
    summary
}

fn insert_event(events: &mut Vec<StutterEvent>, event: StutterEvent) {
    events.retain(|existing| existing.id != event.id);
    events.push(event);
    events.sort_by(|a, b| b.unix_ms.cmp(&a.unix_ms));
    events.truncate(MAX_EVENTS);
}

/// A repeat is at least three similar events with equal spacing (20 %) and at
/// least 10 s between them.
fn update_repeats(events: &mut [StutterEvent]) {
    let times: Vec<(u64, EventKind, Cause, f32)> = events
        .iter()
        .map(|event| (event.unix_ms, event.kind, event.cause, event.duration_ms))
        .collect();
    let mut repeats = vec![None; events.len()];
    for (index, event) in events.iter().enumerate() {
        let mut similar: Vec<usize> = events
            .iter()
            .enumerate()
            .filter(|(_, other)| {
                other.kind == event.kind
                    && other.cause == event.cause
                    && within_percent(other.duration_ms, event.duration_ms.max(0.1), 0.20)
                    && other.unix_ms.abs_diff(event.unix_ms) <= 300_000
            })
            .map(|(index, _)| index)
            .collect();
        if similar.len() < 3 {
            continue;
        }
        similar.sort_by_key(|index| times[*index].0);
        let gaps: Vec<f32> = similar
            .windows(2)
            .map(|pair| (times[pair[1]].0.saturating_sub(times[pair[0]].0)) as f32 / 1000.0)
            .collect();
        let recent = &gaps[gaps.len().saturating_sub(4)..];
        if recent.iter().all(|gap| *gap >= 10.0)
            && recent
                .iter()
                .fold((f32::MAX, 0.0f32), |(min, max), gap| {
                    (min.min(*gap), max.max(*gap))
                })
                .pipe(|(min, max)| min > 0.0 && max <= min * 1.2)
        {
            repeats[index] = Some(recent.iter().sum::<f32>() / recent.len() as f32);
        }
    }
    for (event, repeat) in events.iter_mut().zip(repeats) {
        event.repeat_every_s = repeat;
    }
}

trait Pipe: Sized {
    fn pipe<T>(self, f: impl FnOnce(Self) -> T) -> T {
        f(self)
    }
}
impl<T> Pipe for T {}

fn local_time_string() -> String {
    #[cfg(windows)]
    unsafe {
        use windows_sys::Win32::Foundation::SYSTEMTIME;
        use windows_sys::Win32::System::SystemInformation::GetLocalTime;
        let mut time: SYSTEMTIME = std::mem::zeroed();
        GetLocalTime(&mut time);
        return format!("{:02}:{:02}:{:02}", time.wHour, time.wMinute, time.wSecond);
    }
    #[cfg(not(windows))]
    String::new()
}

fn unix_now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_millis() as u64)
        .unwrap_or(0)
}

fn beep() {
    #[cfg(windows)]
    unsafe {
        windows_sys::Win32::System::Diagnostics::Debug::MessageBeep(0);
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

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

pub fn same_process(name: &str, target: &str) -> bool {
    let base = |value: &str| {
        value
            .rsplit(['\\', '/'])
            .next()
            .unwrap_or(value)
            .trim()
            .trim_end_matches(".exe")
            .to_ascii_lowercase()
    };
    !name.trim().is_empty() && base(name) == base(target)
}

fn is_own_process(name: &str) -> bool {
    [
        "fod.exe",
        "fps_overlay_rs.exe",
        "presentmon.exe",
        "fod.sensors.exe",
    ]
    .iter()
    .any(|own| same_process(name, own))
}

fn is_desktop_process(name: &str) -> bool {
    [
        "explorer.exe",
        "shellexperiencehost.exe",
        "startmenuexperiencehost.exe",
        "searchhost.exe",
        "textinputhost.exe",
        "fod.exe",
        "fps_overlay_rs.exe",
    ]
    .iter()
    .any(|desktop| same_process(name, desktop))
}

// ---------------------------------------------------------------------------
// Labels
// ---------------------------------------------------------------------------

pub fn cause_label(cause: Cause) -> &'static str {
    match cause {
        Cause::Disk => tr!("Disk", "Диск"),
        Cause::Cpu => tr!("Processor", "Процессор"),
        Cause::Gpu => tr!("Graphics card", "Видеокарта"),
        Cause::Driver => tr!("Driver", "Драйвер"),
        Cause::Background => tr!("Background program", "Фоновая программа"),
        Cause::Shaders => tr!("Shader compilation", "Компиляция шейдеров"),
        Cause::Overclock => tr!("Overclock / instability", "Разгон / нестабильность"),
        Cause::GameNetwork => tr!("Game or network", "Игра или сеть"),
        Cause::Undetermined => tr!("Not determined", "Не определено"),
    }
}

pub fn short_cause_label(cause: Cause) -> &'static str {
    match cause {
        Cause::Disk => tr!("disk", "диск"),
        Cause::Cpu => tr!("CPU", "CPU"),
        Cause::Gpu => tr!("GPU", "GPU"),
        Cause::Driver => tr!("driver", "драйвер"),
        Cause::Background => tr!("background", "фон"),
        Cause::Shaders => tr!("shaders", "шейдеры"),
        Cause::Overclock => tr!("overclock", "разгон"),
        Cause::GameNetwork => tr!("game/network", "игра/сеть"),
        Cause::Undetermined => tr!("not determined", "не определено"),
    }
}

pub fn certainty_label(certainty: Certainty) -> &'static str {
    match certainty {
        Certainty::Proven => tr!("proven", "доказано"),
        Certainty::Likely => tr!("likely", "вероятно"),
        Certainty::Suspicion => tr!("suspicion", "подозрение"),
        Certainty::Undetermined => tr!("not enough data", "недостаточно данных"),
    }
}

pub fn kind_label(kind: EventKind) -> &'static str {
    match kind {
        EventKind::Micro => tr!("Micro-stutter", "Микрофриз"),
        EventKind::Freeze => tr!("Freeze", "Фриз"),
    }
}

pub fn kind_short_label(kind: EventKind) -> &'static str {
    match kind {
        EventKind::Micro => tr!("micro", "микро"),
        EventKind::Freeze => tr!("freeze", "фриз"),
    }
}

pub fn check_rule_label(rule: CheckRule) -> &'static str {
    match rule {
        CheckRule::Disk => tr!("Disk", "Диск"),
        CheckRule::Cpu => tr!("Processor", "Процессор"),
        CheckRule::Gpu => tr!("Graphics card", "Видеокарта"),
        CheckRule::Driver => tr!("Driver and DPC", "Драйвер и DPC"),
        CheckRule::Background => tr!("Background programs", "Фоновые программы"),
        CheckRule::Shaders => tr!("Shaders", "Шейдеры"),
        CheckRule::Overclock => tr!("Overclock and events", "Разгон и события"),
        CheckRule::Vram => tr!("VRAM (context)", "VRAM (контекст)"),
        CheckRule::Ram => tr!("RAM (context)", "RAM (контекст)"),
        CheckRule::Temperatures => tr!("Temperatures (context)", "Температуры (контекст)"),
        CheckRule::Game => tr!("Game and network", "Игра и сеть"),
    }
}

pub fn check_status_label(status: CheckStatus) -> &'static str {
    match status {
        CheckStatus::Cause => tr!("cause", "причина"),
        CheckStatus::NotCause => tr!("checked, not the cause", "проверено, не причина"),
        CheckStatus::NoData => tr!("no data", "нет данных"),
        CheckStatus::Context => tr!("context", "контекст"),
    }
}

pub fn cause_color(cause: Cause) -> eframe::egui::Color32 {
    match cause {
        Cause::Disk => theme::AMBER,
        Cause::Cpu => theme::YELLOW,
        Cause::Gpu => theme::YELLOW,
        Cause::Driver => theme::AMBER,
        Cause::Background => theme::YELLOW,
        Cause::Shaders => theme::MUTED,
        Cause::Overclock => theme::RED,
        Cause::GameNetwork => theme::MUTED,
        Cause::Undetermined => theme::MUTED,
    }
}

// ---------------------------------------------------------------------------
// PDH counters: disk latency, DPC and queue
// ---------------------------------------------------------------------------

#[cfg(windows)]
struct PerfCounters {
    query: windows_sys::Win32::System::Performance::PDH_HQUERY,
    pages: windows_sys::Win32::System::Performance::PDH_HCOUNTER,
    hard_faults: windows_sys::Win32::System::Performance::PDH_HCOUNTER,
    disk_time: windows_sys::Win32::System::Performance::PDH_HCOUNTER,
    disk_queue: windows_sys::Win32::System::Performance::PDH_HCOUNTER,
    disk_latency: windows_sys::Win32::System::Performance::PDH_HCOUNTER,
    dpc: windows_sys::Win32::System::Performance::PDH_HCOUNTER,
    memory_ok: bool,
    disk_ok: bool,
}

#[cfg(windows)]
impl PerfCounters {
    fn new() -> Self {
        use windows_sys::Win32::System::Performance::{
            PDH_HCOUNTER, PdhAddEnglishCounterW, PdhCollectQueryData, PdhOpenQueryW,
        };
        let mut counters = Self {
            query: std::ptr::null_mut(),
            pages: std::ptr::null_mut(),
            hard_faults: std::ptr::null_mut(),
            disk_time: std::ptr::null_mut(),
            disk_queue: std::ptr::null_mut(),
            disk_latency: std::ptr::null_mut(),
            dpc: std::ptr::null_mut(),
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
            counters.disk_latency = add(r"\PhysicalDisk(_Total)\Avg. Disk sec/Transfer");
            counters.dpc = add(r"\Processor(_Total)\% DPC Time");
            counters.memory_ok = !counters.pages.is_null() && !counters.hard_faults.is_null();
            counters.disk_ok = !counters.disk_time.is_null() && !counters.disk_queue.is_null();
            let _ = PdhCollectQueryData(counters.query);
        }
        counters
    }

    fn sample(&mut self) -> (f32, f32, f32, f32, f32, f32, bool, bool) {
        use windows_sys::Win32::System::Performance::PdhCollectQueryData;
        if self.query.is_null() {
            return (0.0, 0.0, 0.0, 0.0, 0.0, 0.0, false, false);
        }
        unsafe {
            if PdhCollectQueryData(self.query) != 0 {
                return (0.0, 0.0, 0.0, 0.0, 0.0, 0.0, false, false);
            }
        }
        let pages = read_counter(self.pages);
        let hard = read_counter(self.hard_faults);
        let disk = read_counter(self.disk_time);
        let queue = read_counter(self.disk_queue);
        let latency = read_counter(self.disk_latency).map(|value| value * 1000.0);
        let dpc = read_counter(self.dpc);
        let memory_ok = self.memory_ok && pages.is_some() && hard.is_some();
        let disk_ok = self.disk_ok && disk.is_some() && queue.is_some();
        (
            pages.unwrap_or(0.0).clamp(0.0, 100_000.0),
            hard.unwrap_or(0.0).clamp(0.0, 100_000.0),
            disk.unwrap_or(0.0).clamp(0.0, 100.0),
            queue.unwrap_or(0.0).clamp(0.0, 1000.0),
            latency.unwrap_or(0.0).clamp(0.0, 5000.0),
            dpc.unwrap_or(0.0).clamp(0.0, 100.0),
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
fn read_counter(counter: windows_sys::Win32::System::Performance::PDH_HCOUNTER) -> Option<f32> {
    use windows_sys::Win32::System::Performance::{
        PDH_FMT_COUNTERVALUE, PDH_FMT_DOUBLE, PdhGetFormattedCounterValue,
    };
    if counter.is_null() {
        return None;
    }
    unsafe {
        let mut value = std::mem::zeroed::<PDH_FMT_COUNTERVALUE>();
        let status =
            PdhGetFormattedCounterValue(counter, PDH_FMT_DOUBLE, std::ptr::null_mut(), &mut value);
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
    fn sample(&mut self) -> (f32, f32, f32, f32, f32, f32, bool, bool) {
        (0.0, 0.0, 0.0, 0.0, 0.0, 0.0, false, false)
    }
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;

    fn frame(ms: f32) -> FrameContext {
        FrameContext {
            at: Instant::now(),
            qpc_ms: 0.0,
            frame_ms: ms,
            display_interval_ms: Some(ms),
            cpu_busy_ms: ms * 0.2,
            cpu_wait_ms: 0.0,
            gpu_busy_ms: ms * 0.2,
            gpu_wait_ms: 0.0,
            display_latency_ms: ms,
            process_id: 4242,
            swapchain: 7,
        }
    }

    fn detector_at(base: Instant) -> Detector {
        let mut detector = Detector::new(StutterSettings::default());
        detector.reset(base - Duration::from_secs(10));
        detector
    }

    fn feed(
        detector: &mut Detector,
        start: Instant,
        count: usize,
        ms: f32,
    ) -> (Instant, Vec<CompletedEvent>) {
        let mut now = start;
        let mut done = Vec::new();
        for _ in 0..count {
            done.extend(detector.push(now, frame(ms)));
            now += Duration::from_millis(ms.max(0.1) as u64);
        }
        (now, done)
    }

    #[test]
    fn smooth_short_frames_never_count() {
        let base = Instant::now();
        let mut detector = detector_at(base);
        let (mut now, _) = feed(&mut detector, base, 200, 5.0);
        for ms in [9.0, 10.0, 11.0, 9.5] {
            let done = detector.push(now, frame(ms));
            assert!(done.is_empty());
            now += Duration::from_millis(10);
        }
        assert!(detector.tick(now + Duration::from_secs(4)).is_empty());
    }

    #[test]
    fn steady_33ms_is_not_a_stutter() {
        let base = Instant::now();
        let mut detector = detector_at(base);
        let (now, mut done) = feed(&mut detector, base, 300, 33.0);
        done.extend(detector.tick(now + Duration::from_secs(4)));
        assert!(done.is_empty());
        assert!((detector.median_ms - 33.0).abs() < 2.0);
    }

    #[test]
    fn micro_and_freeze_thresholds() {
        let base = Instant::now();
        let mut detector = detector_at(base);
        let (mut now, _) = feed(&mut detector, base, 200, 7.0);
        detector.push(now, frame(30.0));
        let events = detector.tick(now + Duration::from_secs(3));
        assert_eq!(events.len(), 1);
        assert_eq!(events[0].kind, EventKind::Micro);
        assert!((events[0].duration_ms - 30.0).abs() < 0.5);

        now += Duration::from_secs(4);
        feed(&mut detector, now, 200, 7.0);
        now += Duration::from_secs(2);
        detector.push(now, frame(60.0));
        let events = detector.tick(now + Duration::from_secs(3));
        assert_eq!(events.len(), 1);
        assert_eq!(events[0].kind, EventKind::Freeze);
    }

    #[test]
    fn long_frames_within_two_seconds_are_one_event() {
        let base = Instant::now();
        let mut detector = detector_at(base);
        let (now, _) = feed(&mut detector, base, 200, 7.0);
        for offset in [0u64, 500, 1000] {
            let done = detector.push(now + Duration::from_millis(offset), frame(30.0));
            assert!(done.is_empty());
        }
        let events = detector.tick(now + Duration::from_secs(4));
        assert_eq!(events.len(), 1);
        assert!((events[0].duration_ms - 90.0).abs() < 0.5);
    }

    #[test]
    fn alt_tab_discards_the_unfinished_event() {
        let base = Instant::now();
        let mut detector = detector_at(base);
        let (now, _) = feed(&mut detector, base, 200, 7.0);
        detector.push(now, frame(60.0));
        detector.pause(now);
        detector.resume(now + Duration::from_secs(1));
        let (later, mut done) = feed(&mut detector, now + Duration::from_secs(2), 300, 7.0);
        done.extend(detector.tick(later + Duration::from_secs(4)));
        assert!(done.is_empty());
    }

    #[test]
    fn sustained_fps_cap_change_is_not_an_event() {
        let base = Instant::now();
        let mut detector = detector_at(base);
        let (now, _) = feed(&mut detector, base, 100, 7.0);
        let (later, mut done) = feed(&mut detector, now, 140, 33.0);
        done.extend(detector.tick(later + Duration::from_secs(4)));
        assert!(done.is_empty());
        assert!((detector.median_ms - 33.0).abs() < 2.0);
    }

    #[test]
    fn manual_mark_works_below_the_threshold() {
        let base = Instant::now();
        let mut detector = detector_at(base);
        let (now, _) = feed(&mut detector, base, 200, 7.0);
        let event = detector
            .manual(now + Duration::from_secs(1))
            .expect("manual event");
        assert!(event.manual);
        assert_eq!(event.kind, EventKind::Micro);
        assert!((event.duration_ms - 7.0).abs() < 0.5);
    }
}
