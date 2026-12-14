#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

#[macro_use]
mod i18n;
mod config;
mod hotkeys;
mod presentmon;
mod sensors;
mod stutter;
mod sysinfo_win;
mod theme;
mod vram;

use std::collections::{HashMap, HashSet, VecDeque};
use std::ffi::c_void;
use std::io::Cursor;
use std::path::{Path, PathBuf};
use std::sync::mpsc::{self, Receiver};
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use eframe::egui::{
    self, Align, Align2, Button, Color32, CornerRadius, DragValue, FontFamily, FontId, Frame, Key,
    Label, Layout, Margin, Rect, RichText, Sense, Stroke, TextEdit, Ui, Vec2, ViewportBuilder,
    ViewportCommand, ViewportId,
};
use eframe::{App, CreationContext, NativeOptions};
use raw_window_handle::{HasWindowHandle, RawWindowHandle};
use sysinfo::{ProcessesToUpdate, System};

use config::{
    default_label, hex_to_rgb, label_hints, validate_label, Config, GraphWindowConfig,
    OverlayVisibility, LABEL_KEYS,
};
use hotkeys::{HotkeyAction, Hotkeys};
use presentmon::{find_presentmon, Metrics, PmEvent, PresentMonRunner, StatusKind};
use sensors::{CpuFrequencyMonitor, SensorReader, SensorSnapshot};
use stutter::{
    cause_color, cause_label, check_status_label, confidence_label, kind_label, kind_short_label,
    short_cause_label, Cause, CheckRule, CheckStatus, Confidence, EventKind, EventSummary,
    StutterEngine, StutterEvent, StutterSettings, StutterSummary,
};
use sysinfo_win::{
    collect_hardware_inventory, collect_summary, is_admin, relaunch_elevated, GpuMonitor,
    HardwareInventory, SystemSummary,
};
use theme::{AMBER, BG, BORDER, CARD, CARD2, CARD3, FAINT, GREEN, MUTED, RED, TEXT};

const APP_NAME: &str = "Fps Overlay Deteil";
const VERSION: &str = "1.10.5";
const OVERLAY_VIEWPORT: &str = "fps_overlay_window";
const HISTORY_SHORT: usize = 240;
const HISTORY_LONG: usize = 3600;

#[derive(Default)]
struct Args {
    auto: Option<String>,
    setup: bool,
    no_elevate: bool,
    move_mode: bool,
}

fn parse_args() -> Args {
    let mut args = Args::default();
    let raw: Vec<String> = std::env::args().skip(1).collect();
    let mut i = 0;
    while i < raw.len() {
        match raw[i].as_str() {
            "--auto" => {
                i += 1;
                args.auto = Some(raw.get(i).cloned().unwrap_or_default());
            }
            "--setup" => args.setup = true,
            "--no-elevate" => args.no_elevate = true,
            "--move" => args.move_mode = true,
            _ => {}
        }
        i += 1;
    }
    args
}

fn main() -> eframe::Result<()> {
    // IFEO stub: Windows launches FOD as the "debugger" of a blocked exe.
    // The process must exit silently so the target exe never starts.
    if std::env::args().any(|arg| arg == "--ifeo-block") {
        return Ok(());
    }

    let args = parse_args();
    i18n::set(Config::load().language);

    if !cfg!(debug_assertions) && !args.no_elevate && !is_admin() {
        if relaunch_elevated() {
            return Ok(());
        }
        show_error_message(
            APP_NAME,
            tr!(
                "Administrator rights are required for ETW capture.\nRun the application as administrator.",
                "Для ETW-захвата нужны права администратора.\nЗапустите приложение от имени администратора."
            ),
        );
        return Ok(());
    }

    let icon = load_icon();
    let mut viewport = ViewportBuilder::default()
        .with_title(APP_NAME)
        .with_inner_size([800.0, 760.0])
        .with_min_inner_size([740.0, 620.0])
        .with_resizable(true);
    if let Some(icon) = icon {
        viewport = viewport.with_icon(Arc::new(icon));
    }

    let options = NativeOptions {
        viewport,
        centered: true,
        ..Default::default()
    };

    eframe::run_native(
        APP_NAME,
        options,
        Box::new(move |cc| Ok(Box::new(FpsOverlayApp::new(cc, args)))),
    )
}

fn load_icon() -> Option<egui::IconData> {
    let bytes = include_bytes!("../icon.ico");
    let dir = ico::IconDir::read(Cursor::new(bytes.as_slice())).ok()?;
    let entry = dir
        .entries()
        .iter()
        .max_by_key(|entry| entry.width().max(entry.height()))?;
    let image = entry.decode().ok()?;
    Some(egui::IconData {
        rgba: image.rgba_data().to_vec(),
        width: image.width(),
        height: image.height(),
    })
}

fn show_error_message(title: &str, text: &str) {
    use windows_sys::Win32::UI::WindowsAndMessaging::{MessageBoxW, MB_ICONERROR, MB_OK};
    let title: Vec<u16> = title.encode_utf16().chain(std::iter::once(0)).collect();
    let text: Vec<u16> = text.encode_utf16().chain(std::iter::once(0)).collect();
    unsafe {
        MessageBoxW(
            std::ptr::null_mut(),
            text.as_ptr(),
            title.as_ptr(),
            MB_ICONERROR | MB_OK,
        );
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum GraphKind {
    Logical,
    Physical,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Page {
    Overview,
    Win,
    Capture,
    Vram,
    Overlay,
    Graphs,
    Stutter,
}

impl Page {
    fn title(self) -> &'static str {
        match self {
            Self::Overview => tr!("Overview", "Обзор"),
            Self::Win => tr!("System", "Система"),
            Self::Capture => tr!("Capture", "Захват"),
            Self::Vram => tr!("VRAM", "Видеопамять"),
            Self::Overlay => tr!("Overlay", "Оверлей"),
            Self::Graphs => tr!("Graphs", "Графики"),
            Self::Stutter => tr!("Stutter analysis", "Разбор фризов"),
        }
    }

    fn subtitle(self) -> &'static str {
        match self {
            Self::Overview => tr!("Real-time performance and sensors", "Производительность и датчики в реальном времени"),
            Self::Win => tr!("Complete system inventory", "Полный состав компьютера"),
            Self::Capture => tr!("Target, mode and ETW control", "Цель, режим и управление ETW"),
            Self::Vram => tr!("Dedicated memory by process · like Task Manager", "Выделенная память по процессам · Dedicated Usage, как в диспетчере задач"),
            Self::Overlay => tr!("Appearance, blocks and colors", "Внешний вид, блоки и цвета"),
            Self::Graphs => tr!("Load and temperature history", "История загрузки и температур"),
            Self::Stutter => tr!("Live freeze detection and probable causes", "Обнаружение фризов и вероятные причины"),
        }
    }

    fn icon(self) -> theme::Icon {
        match self {
            Self::Overview => theme::Icon::Grid,
            Self::Win => theme::Icon::Cpu,
            Self::Capture => theme::Icon::Target,
            Self::Vram => theme::Icon::Search,
            Self::Overlay => theme::Icon::Layers,
            Self::Graphs => theme::Icon::Chart,
            Self::Stutter => theme::Icon::Bolt,
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum PreviewBg {
    Game,
    Dark,
    Light,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum StutterFilter {
    All,
    Freeze,
    Micro,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum OverlayStyle {
    Classic,
    Panel,
    Compact,
}

impl OverlayStyle {
    fn from_key(key: &str) -> Self {
        match key {
            "panel" => Self::Panel,
            "compact" => Self::Compact,
            _ => Self::Classic,
        }
    }

    fn key(self) -> &'static str {
        match self {
            Self::Classic => "classic",
            Self::Panel => "panel",
            Self::Compact => "compact",
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum GraphRange {
    Off,
    Min1,
    Min5,
    Min15,
}

impl GraphRange {
    fn samples(self) -> usize {
        match self {
            Self::Off => 0,
            Self::Min1 => 240,
            Self::Min5 => 1200,
            Self::Min15 => HISTORY_LONG,
        }
    }

    fn label(self) -> &'static str {
        match self {
            Self::Off => tr!("off", "выкл"),
            Self::Min1 => tr!("1 min", "1 мин"),
            Self::Min5 => tr!("5 min", "5 мин"),
            Self::Min15 => tr!("15 min", "15 мин"),
        }
    }

    fn key(self) -> &'static str {
        match self {
            Self::Off => "off",
            Self::Min1 => "1m",
            Self::Min5 => "5m",
            Self::Min15 => "15m",
        }
    }

    fn from_key(key: &str) -> Self {
        match key {
            "off" => Self::Off,
            "5m" => Self::Min5,
            "15m" => Self::Min15,
            _ => Self::Min1,
        }
    }
}

#[derive(Clone)]
enum DialogAction {
    KillProcess { pid: u32, name: String },
    BlockProcess { exe: String, name: String },
}

struct Dialog {
    title: String,
    text: String,
    action: Option<DialogAction>,
}

#[derive(Default)]
struct VramPendingActions {
    kill: Option<(u32, String)>,
    block: Option<(String, String)>,
    unblock: Option<String>,
    watch: Option<(String, bool)>,
}

#[derive(Clone, Copy)]
struct VramColumns {
    process: f32,
    vram: f32,
    watch: f32,
    actions: f32,
    gap: f32,
}

impl VramColumns {
    fn from_width(width: f32) -> Self {
        let gap = 8.0;
        let vram = 96.0;
        let watch = 64.0;
        let actions = 184.0;
        Self {
            process: (width - vram - watch - actions - gap * 3.0).max(150.0),
            vram,
            watch,
            actions,
            gap,
        }
    }
}

#[derive(Clone)]
struct OverlaySegment {
    text: String,
    color: Color32,
    size: f32,
}

#[derive(Clone)]
struct OverlayLine {
    segments: Vec<OverlaySegment>,
    right: Option<OverlaySegment>,
    indent: f32,
    gap_before: f32,
}

impl OverlayLine {
    fn new(gap_before: f32) -> Self {
        Self {
            segments: Vec::new(),
            right: None,
            indent: 0.0,
            gap_before,
        }
    }

    fn add(mut self, text: impl Into<String>, color: Color32, size: f32) -> Self {
        self.segments.push(OverlaySegment {
            text: text.into(),
            color,
            size,
        });
        self
    }

    fn right(mut self, text: impl Into<String>, color: Color32, size: f32) -> Self {
        self.right = Some(OverlaySegment {
            text: text.into(),
            color,
            size,
        });
        self
    }

}

struct OverlayLineLayout {
    left: Option<Arc<egui::Galley>>,
    right: Option<Arc<egui::Galley>>,
    indent: f32,
    gap_before: f32,
    height: f32,
}

struct OverlayLayout {
    lines: Vec<OverlayLineLayout>,
    width: f32,
    height: f32,
}

struct OverlayData {
    fps: f64,
    frame_ms: f64,
    low1: f64,
    low01: f64,
    cpu_load: f32,
    gpu_load: Option<f32>,
    ram_load: f32,
    cpu_temp: Option<f32>,
    gpu_temp: Option<f32>,
    hotspot: Option<f32>,
    cpu_mhz: Option<f32>,
    cpu_mhz_max: Option<f32>,
    gpu_clock: Option<f32>,
    gpu_memory_clock: Option<f32>,
    cpu_power: Option<f32>,
    gpu_power: Option<f32>,
    gpu_voltage: Option<f32>,
    vram_used: Option<f32>,
    vram_total: Option<f32>,
    vram_temp: Option<f32>,
    ram_used_gb: f64,
    ram_total_gb: f64,
    cpu_name: String,
    gpu_name: String,
    ram_name: String,
    ram_speed_mhz: u32,
    fps_label: String,
    low1_label: String,
    low01_label: String,
    watch_line: Option<String>,
    notice: Option<String>,
}

struct FpsOverlayApp {
    cfg: Config,
    summary: SystemSummary,
    system: System,
    gpu: GpuMonitor,
    sensors: SensorReader,
    cpu_freq: CpuFrequencyMonitor,
    sensor_state: SensorSnapshot,
    cpu_mhz: Option<f32>,
    cpu_mhz_max: Option<f32>,
    cpu_mhz_pdh: Option<f32>,
    metrics: Arc<Mutex<Metrics>>,
    runner: Option<PresentMonRunner>,
    events: Option<Receiver<PmEvent>>,
    hotkeys: Option<Hotkeys>,
    hotkey_error: Option<String>,

    status_kind: StatusKind,
    status_text: String,
    admin: bool,
    capture_active: bool,
    overlay_enabled: bool,
    move_mode: bool,
    target: String,
    processes: Vec<String>,
    process_paths: HashMap<String, PathBuf>,
    process_icons: HashMap<String, Option<egui::TextureHandle>>,
    vram_icons: HashMap<String, Option<egui::TextureHandle>>,

    hardware: Option<HardwareInventory>,
    hardware_loading: bool,
    hardware_error: Option<String>,
    hardware_rx: Option<Receiver<Result<HardwareInventory, String>>>,
    hardware_updated: Option<Instant>,

    fps: f64,
    frame_ms: f64,
    low1: f64,
    low01: f64,
    cpu: f32,
    ram: f32,
    gpu_usage: Option<f32>,
    last_sys_refresh: Instant,
    last_gpu_refresh: Instant,

    page: Page,
    preview_bg: PreviewBg,
    preview_show: bool,
    tokens_open: bool,
    graph_range: GraphRange,
    capture_started_at: Option<Instant>,
    session_log: VecDeque<(Instant, String)>,

    fps_history: VecDeque<f32>,
    frame_history: VecDeque<f32>,
    low1_history: VecDeque<f32>,
    low01_history: VecDeque<f32>,
    cpu_load_history: VecDeque<f32>,
    gpu_load_history: VecDeque<f32>,
    cpu_temp_history: VecDeque<f32>,
    gpu_temp_history: VecDeque<f32>,

    dirty: bool,
    last_save: Instant,
    setup_open: bool,
    setup_rows: Vec<(String, String)>,
    setup_copied_at: Option<Instant>,
    dialog: Option<Dialog>,
    label_drafts: HashMap<String, String>,
    label_errors: HashMap<String, String>,

    vram_shared: Arc<Mutex<vram::MonitorShared>>,
    watchdog: vram::Watchdog,
    ifeo_blocks: Vec<vram::BlockedEntry>,
    last_ifeo_refresh: Instant,
    last_vram_attempt: Instant,
    vram_refresh_due: Option<Instant>,
    vram_request: bool,
    watch_notice: Option<(String, Instant)>,

    stutter: StutterEngine,
    stutter_cpu: Arc<AtomicU32>,
    stutter_gpu: Arc<AtomicU32>,
    stutter_ram: Arc<AtomicU32>,
    stutter_selected: Option<u64>,
    stutter_filter: StutterFilter,
    stutter_show_saved: bool,

    graph_logical: VecDeque<Vec<f32>>,
    graph_physical: VecDeque<Vec<f32>>,
    last_graph_sample: Instant,
    graph_position_frames: [u8; 2],

    overlay_visible_last: bool,
    overlay_just_shown: bool,
    overlay_pos: Option<egui::Pos2>,
    overlay_position_frames: u8,
    overlay_size_sent: Option<Vec2>,
    overlay_resize_tries: u8,
    last_overlay_raise: Instant,

    demo_force: bool,
    auto_start_at: Option<Instant>,
    auto_target: Option<String>,
    setup_at: Option<Instant>,
    pending_language: Option<i18n::Language>,
    language_switch_at: Option<Instant>,
}

impl FpsOverlayApp {
    fn new(cc: &CreationContext<'_>, args: Args) -> Self {
        let mut cfg = Config::load();
        theme::install_fonts(&cc.egui_ctx);
        let (r, g, b) = hex_to_rgb(&cfg.color);
        theme::apply_style(&cc.egui_ctx, Color32::from_rgb(r, g, b));
        if let Ok(handle) = cc.window_handle() {
            if let RawWindowHandle::Win32(win) = handle.as_raw() {
                sysinfo_win::set_dark_titlebar(win.hwnd.get() as *mut c_void);
            }
        }

        if cfg.manual_mode() {
            cfg.fill_manual_labels();
        }
        if cfg.graph_range == "off" {
            cfg.show_graph_logical = false;
            cfg.show_graph_physical = false;
        }
        let label_drafts = LABEL_KEYS
            .iter()
            .map(|key| {
                let value = cfg
                    .manual_labels
                    .get(*key)
                    .cloned()
                    .unwrap_or_else(|| default_label(key).to_owned());
                ((*key).to_owned(), value)
            })
            .collect::<HashMap<_, _>>();
        let summary = collect_summary();
        let mut system = System::new().expect("sysinfo initialization failed");
        system.refresh_memory();
        system.refresh_cpu_all();
        #[cfg(debug_assertions)]
        eprintln!(
            "[dbg] cpus={} physical_groups={}",
            system.cpus().len(),
            sensors::physical_core_groups().len()
        );
        let gpu = GpuMonitor::new();
        let sensors = SensorReader::start();
        let cpu_freq = CpuFrequencyMonitor::new();
        let (hotkeys, hotkey_error) = match Hotkeys::new() {
            Ok(hotkeys) => {
                let error = hotkeys.error.clone();
                (Some(hotkeys), error)
            }
            Err(err) => (None, Some(err)),
        };
        let target = cfg.process.clone();
        let initial_pos = egui::pos2(app_x(&cfg), app_y(&cfg));
        let initial_graph_range = GraphRange::from_key(&cfg.graph_range);
        let auto_target = args.auto;
        let auto_start_at = auto_target
            .as_ref()
            .map(|_| Instant::now() + Duration::from_millis(450));
        let setup_at = if args.setup {
            Some(Instant::now() + Duration::from_millis(550))
        } else {
            None
        };
        let vram_shared = Arc::new(Mutex::new(vram::MonitorShared::default()));
        let watchdog = vram::Watchdog::start(Arc::clone(&vram_shared));
        let stutter_cpu = Arc::new(AtomicU32::new(0));
        let stutter_gpu = Arc::new(AtomicU32::new(u32::MAX));
        let stutter_ram = Arc::new(AtomicU32::new(0));
        let stutter = StutterEngine::start(
            StutterSettings {
                enabled: cfg.stutter_enabled,
                micro_ratio: cfg.stutter_micro_ratio,
                freeze_ratio: cfg.stutter_freeze_ratio,
                buffer_secs: cfg.stutter_buffer_secs,
                overlay_line: cfg.stutter_overlay_line,
                sound: cfg.stutter_sound,
                min_freeze_ms: cfg.stutter_min_freeze_ms,
            },
            sensors.shared(),
            Arc::clone(&stutter_cpu),
            Arc::clone(&stutter_gpu),
            Arc::clone(&stutter_ram),
        );

        let mut app = Self {
            cfg,
            summary,
            system,
            gpu,
            sensors,
            cpu_freq,
            sensor_state: SensorSnapshot::default(),
            cpu_mhz: None,
            cpu_mhz_max: None,
            cpu_mhz_pdh: None,
            metrics: Arc::new(Mutex::new(Metrics::default())),
            runner: None,
            events: None,
            hotkeys,
            hotkey_error,
            status_kind: StatusKind::Stopped,
            status_text: tr!("Stopped", "Остановлено").to_owned(),
            admin: is_admin(),
            capture_active: false,
            overlay_enabled: true,
            move_mode: args.move_mode,
            target,
            processes: Vec::new(),
            process_paths: HashMap::new(),
            process_icons: HashMap::new(),
            vram_icons: HashMap::new(),
            hardware: None,
            hardware_loading: false,
            hardware_error: None,
            hardware_rx: None,
            hardware_updated: None,
            fps: 0.0,
            frame_ms: 0.0,
            low1: 0.0,
            low01: 0.0,
            cpu: 0.0,
            ram: 0.0,
            gpu_usage: None,
            last_sys_refresh: Instant::now() - Duration::from_secs(1),
            last_gpu_refresh: Instant::now() - Duration::from_secs(2),
            page: {
                #[cfg(debug_assertions)]
                {
                    match std::env::var("FOD_START_PAGE").as_deref() {
                        Ok("win") => Page::Win,
                        Ok("capture") => Page::Capture,
                        Ok("vram") => Page::Vram,
                        Ok("overlay") => Page::Overlay,
                        Ok("graphs") => Page::Graphs,
                        Ok("stutter") => Page::Stutter,
                        _ => Page::Overview,
                    }
                }
                #[cfg(not(debug_assertions))]
                {
                    Page::Overview
                }
            },
            preview_bg: PreviewBg::Game,
            preview_show: true,
            tokens_open: false,
            graph_range: initial_graph_range,
            capture_started_at: None,
            session_log: VecDeque::new(),
            fps_history: VecDeque::new(),
            frame_history: VecDeque::new(),
            low1_history: VecDeque::new(),
            low01_history: VecDeque::new(),
            cpu_load_history: VecDeque::new(),
            gpu_load_history: VecDeque::new(),
            cpu_temp_history: VecDeque::new(),
            gpu_temp_history: VecDeque::new(),
            dirty: false,
            last_save: Instant::now(),
            setup_open: false,
            setup_rows: Vec::new(),
            setup_copied_at: None,
            dialog: None,
            label_drafts,
            label_errors: HashMap::new(),
            vram_shared,
            watchdog,
            ifeo_blocks: Vec::new(),
            last_ifeo_refresh: Instant::now() - Duration::from_secs(10),
            last_vram_attempt: Instant::now() - Duration::from_secs(60),
            vram_refresh_due: None,
            vram_request: false,
            watch_notice: None,
            stutter,
            stutter_cpu,
            stutter_gpu,
            stutter_ram,
            stutter_selected: None,
            stutter_filter: StutterFilter::All,
            stutter_show_saved: false,
            graph_logical: VecDeque::new(),
            graph_physical: VecDeque::new(),
            last_graph_sample: Instant::now() - Duration::from_secs(1),
            graph_position_frames: [0; 2],
            overlay_visible_last: false,
            overlay_just_shown: false,
            overlay_pos: Some(initial_pos),
            overlay_position_frames: 0,
            overlay_size_sent: None,
            overlay_resize_tries: 0,
            last_overlay_raise: Instant::now() - Duration::from_secs(3),
            demo_force: {
                #[cfg(debug_assertions)]
                {
                    std::env::var("FOD_DEMO_OVERLAY").is_ok()
                }
                #[cfg(not(debug_assertions))]
                {
                    false
                }
            },
            auto_start_at,
            auto_target,
            setup_at,
            pending_language: None,
            language_switch_at: None,
        };
        #[cfg(debug_assertions)]
        if std::env::var("FOD_FORCE_OVERLAY").is_ok() {
            app.move_mode = true;
        }
        #[cfg(debug_assertions)]
        if std::env::var("FOD_DEMO_NOTICE").is_ok() {
            app.watch_notice = Some((
                tr!("game.exe killed (1.2 GB VRAM)", "game.exe убит (1.2 ГБ видеопамяти)").to_owned(),
                Instant::now(),
            ));
        }
        app.refresh_processes();
        app.sync_watchdog();
        app.refresh_ifeo_blocks();
        app.log_event(tr_fmt!("Interface {VERSION} started", "Интерфейс {VERSION} запущен"));
        app.log_event(tr!("FOD.Sensors connected", "Датчики FOD.Sensors подключены"));
        app
    }

    fn log_event(&mut self, text: impl Into<String>) {
        self.session_log.push_back((Instant::now(), text.into()));
        while self.session_log.len() > 40 {
            self.session_log.pop_front();
        }
    }

    fn schedule_language(&mut self, language: i18n::Language) {
        if self.pending_language.is_none() && language == self.cfg.language {
            return;
        }
        self.pending_language = Some(language);
        // One short, visible pause: the whole UI is rebuilt in the new language
        // on the next frame instead of blending strings from both languages.
        self.language_switch_at = Some(Instant::now() + Duration::from_millis(320));
    }

    fn tick_language_switch(&mut self, ctx: &egui::Context) {
        let Some(at) = self.language_switch_at else {
            return;
        };
        let now = Instant::now();
        if now < at {
            ctx.request_repaint_after(at - now);
            return;
        }
        self.language_switch_at = None;
        if let Some(language) = self.pending_language.take() {
            self.apply_language(language, ctx);
        }
    }

    fn apply_language(&mut self, language: i18n::Language, ctx: &egui::Context) {
        if language == self.cfg.language {
            return;
        }
        i18n::set(language);
        self.cfg.language = language;
        self.cfg.save();

        // Dynamic strings are not derived from the config every frame. Reset the
        // ones that would otherwise keep the previous language visible.
        self.dialog = None;
        self.setup_open = false;
        self.setup_rows.clear();
        self.label_errors.clear();
        self.watch_notice = None;
        self.hardware = None;
        self.hardware_updated = None;
        self.hardware_error = None;
        self.hardware_rx = None;
        self.hardware_loading = false;
        self.summary = collect_summary();
        self.request_hardware();
        self.watchdog.clear_notices();
        if let Ok(mut state) = self.vram_shared.lock() {
            state.error = None;
        }
        self.session_log.clear();
        self.log_event(tr!("Interface language changed", "Язык интерфейса изменён"));
        self.status_text = if self.capture_active {
            if self.fps > 0.0 {
                let target = if self.cfg.capture_all {
                    tr!("all windows", "все окна").to_owned()
                } else {
                    self.target.clone()
                };
                tr_fmt!(
                    "Capture: {target}  ·  {fps:.0} FPS",
                    "Захват: {target}  ·  {fps:.0} FPS",
                    target = target,
                    fps = self.fps
                )
            } else {
                tr!("Capture: waiting for frames", "Захват: ожидание кадров").to_owned()
            }
        } else {
            tr!("Stopped", "Остановлено").to_owned()
        };
        ctx.request_repaint();
    }

    fn language_switch_overlay(&self, ctx: &egui::Context) {
        if self.language_switch_at.is_none() {
            return;
        }
        egui::Area::new(egui::Id::new("fod_language_switch"))
            .order(egui::Order::Foreground)
            .anchor(Align2::CENTER_CENTER, Vec2::ZERO)
            .show(ctx, |ui| {
                Frame::NONE
                    .fill(CARD)
                    .stroke(Stroke::new(1.0, theme::BORDER))
                    .corner_radius(CornerRadius::same(12))
                    .inner_margin(Margin::symmetric(18, 14))
                    .show(ui, |ui| {
                        ui.horizontal(|ui| {
                            ui.spinner();
                            ui.add_space(4.0);
                            ui.label(
                                RichText::new(tr!(
                                    "Applying language…",
                                    "Применение языка…"
                                ))
                                .size(10.5)
                                .color(TEXT),
                            );
                        });
                    });
            });
    }

    fn refresh_processes(&mut self) {
        let visible = sysinfo_win::visible_process_ids();
        let Ok(mut system) = System::new() else {
            self.processes.clear();
            return;
        };
        system.refresh_processes(ProcessesToUpdate::All, true);
        let mut names = HashSet::new();
        let mut paths: HashMap<String, PathBuf> = HashMap::new();
        for process in system.processes().values() {
            if visible.contains(&process.pid().as_u32()) {
                let name = process.name().to_string_lossy().to_string();
                if !name.is_empty() {
                    names.insert(name.clone());
                    if let Some(path) = process.exe() {
                        paths.entry(name).or_insert_with(|| path.to_path_buf());
                    }
                }
            }
        }
        let mut names: Vec<String> = names.into_iter().collect();
        names.sort_by_key(|name| name.to_lowercase());
        self.process_icons.retain(|name, _| paths.contains_key(name));
        self.processes = names;
        self.process_paths = paths;
    }

    fn ensure_process_icons(&mut self, ctx: &egui::Context, names: &[String]) {
        let mut loaded = 0usize;
        for name in names {
            if self.process_icons.contains_key(name) {
                continue;
            }
            let icon = self
                .process_paths
                .get(name)
                .and_then(|path| sysinfo_win::extract_process_icon(path))
                .map(|bitmap| {
                    let image = egui::ColorImage::from_rgba_unmultiplied(
                        [bitmap.width as usize, bitmap.height as usize],
                        &bitmap.rgba,
                    );
                    ctx.load_texture(
                        format!("process-icon:{name}"),
                        image,
                        egui::TextureOptions::LINEAR,
                    )
                });
            self.process_icons.insert(name.clone(), icon);
            loaded += 1;
            if loaded >= 6 {
                break;
            }
        }
    }

    fn ensure_vram_icons(&mut self, ctx: &egui::Context, processes: &[vram::ProcessVram]) {
        let paths: HashSet<String> = processes
            .iter()
            .filter_map(|process| process.exe.clone())
            .collect();
        self.vram_icons.retain(|path, _| paths.contains(path));

        let mut loaded = 0usize;
        for process in processes {
            let Some(exe) = process.exe.as_ref() else {
                continue;
            };
            if self.vram_icons.contains_key(exe) {
                continue;
            }
            let cached = self
                .process_icons
                .get(&process.name)
                .and_then(|icon| icon.clone());
            if let Some(icon) = cached {
                self.vram_icons.insert(exe.clone(), Some(icon));
                continue;
            }
            let icon = sysinfo_win::extract_process_icon(Path::new(exe)).map(|bitmap| {
                let image = egui::ColorImage::from_rgba_unmultiplied(
                    [bitmap.width as usize, bitmap.height as usize],
                    &bitmap.rgba,
                );
                ctx.load_texture(
                    format!("vram-icon:{exe}"),
                    image,
                    egui::TextureOptions::LINEAR,
                )
            });
            self.vram_icons.insert(exe.clone(), icon);
            loaded += 1;
            if loaded >= 6 {
                ctx.request_repaint();
                break;
            }
        }
    }

    fn sync_watchdog(&self) {
        self.watchdog.set_config(
            self.cfg.watch_processes.clone(),
            self.cfg.vram_threshold_mb.max(16) as u64,
        );
        self.watchdog.set_total_hint(
            self.sensor_state
                .gpu_vram_total_mb
                .filter(|_| self.sensor_state.fresh())
                .map(|value| value.round() as u64)
                .unwrap_or(0),
        );
    }

    fn refresh_ifeo_blocks(&mut self) {
        self.ifeo_blocks = vram::list_ifeo_blocks();
        self.last_ifeo_refresh = Instant::now();
    }

    fn vram_total_hint(&self) -> u64 {
        if self.sensor_state.fresh() {
            self.sensor_state
                .gpu_vram_total_mb
                .map(|value| value.round() as u64)
                .unwrap_or(0)
        } else {
            0
        }
    }

    fn request_vram_refresh(&mut self, ctx: &egui::Context) {
        let total_hint = self.vram_total_hint();
        let shared = Arc::clone(&self.vram_shared);
        {
            let Ok(mut state) = shared.lock() else {
                return;
            };
            if state.loading {
                return;
            }
            state.loading = true;
            state.error = None;
        }
        self.last_vram_attempt = Instant::now();
        let thread_ctx = ctx.clone();
        let spawned = std::thread::Builder::new()
            .name("fod-vram-snapshot".to_owned())
            .spawn(move || {
                let result = vram::collect_report(total_hint);
                if let Ok(mut state) = shared.lock() {
                    state.loading = false;
                    match result {
                        Ok(report) => {
                            state.report = Some(report);
                            state.error = None;
                        }
                        Err(err) => state.error = Some(err),
                    }
                }
                thread_ctx.request_repaint();
            });
        if spawned.is_err() {
            if let Ok(mut state) = self.vram_shared.lock() {
                state.loading = false;
                state.error = Some(tr!("failed to start background thread", "не удалось запустить фоновый поток").to_owned());
            }
        }
    }

    fn remove_vram_process(&mut self, pid: u32) {
        if let Ok(mut state) = self.vram_shared.lock() {
            if let Some(report) = state.report.as_mut() {
                report.processes.retain(|process| process.pid != pid);
                // The summary is calculated from the adapter, not the sum of processes:
                // keep it until the next background poll.
            }
        }
    }

    fn poll_watch_notices(&mut self) {
        let notices = self.watchdog.take_notices();
        for notice in notices {
            self.log_event(notice.text.clone());
            self.watch_notice = Some((notice.text, notice.at));
            self.vram_refresh_due = Some(Instant::now() + Duration::from_millis(600));
        }
    }

    fn run_dialog_action(&mut self, action: DialogAction) {
        match action {
            DialogAction::KillProcess { pid, name } => match vram::kill_process(pid) {
                Ok(()) => {
                    self.log_event(tr_fmt!("Process {name} killed · PID {pid}", "Процесс {name} убит · PID {pid}"));
                    self.remove_vram_process(pid);
                    self.vram_refresh_due = Some(Instant::now() + Duration::from_millis(600));
                }
                Err(err) => {
                    self.dialog = Some(Dialog {
                        title: tr!("Failed to kill process", "Не удалось убить процесс").to_owned(),
                        text: format!("{name} (PID {pid}):\n{err}"),
                        action: None,
                    });
                }
            },
            DialogAction::BlockProcess { exe, name } => match vram::block_process(&exe) {
                Ok(()) => {
                    self.log_event(tr_fmt!("Startup of {name} blocked via IFEO", "Запуск {name} заблокирован через IFEO"));
                    self.refresh_ifeo_blocks();
                }
                Err(err) => {
                    self.dialog = Some(Dialog {
                        title: tr!("Failed to block process startup", "Не удалось заблокировать запуск").to_owned(),
                        text: format!("{name}:\n{err}"),
                        action: None,
                    });
                }
            },
        }
    }

    fn unblock_vram_process(&mut self, name: &str) {
        match vram::unblock_process(name) {
            Ok(()) => {
                self.log_event(tr_fmt!("Startup of {name} allowed", "Запуск {name} разрешён"));
                self.refresh_ifeo_blocks();
            }
            Err(err) => {
                self.dialog = Some(Dialog {
                    title: tr!("Failed to allow process startup", "Не удалось разрешить запуск").to_owned(),
                    text: format!("{name}:\n{err}"),
                    action: None,
                });
            }
        }
    }

    fn watch_notice_text(&self) -> Option<String> {
        self.watch_notice
            .as_ref()
            .filter(|(_, at)| at.elapsed() < Duration::from_secs(8))
            .map(|(text, _)| text.clone())
    }

    fn vram_watch_line(&self, preview: bool) -> Option<String> {
        if self.cfg.watch_processes.is_empty() {
            return None;
        }
        let report = self
            .vram_shared
            .lock()
            .ok()
            .and_then(|state| state.report.clone());
        let demo = preview && !(self.capture_active && self.fps > 0.0);
        let (used_mb, total_mb, top) = match report {
            Some(report) => {
                let total = if report.total_mb > 0 {
                    report.total_mb
                } else {
                    self.vram_total_hint()
                };
                (
                    report.used_mb,
                    total,
                    report
                        .processes
                        .first()
                        .map(|process| (process.name.clone(), process.mb)),
                )
            }
            None if demo => (
                4_608,
                8_192,
                Some(("game.exe".to_owned(), 1_843)),
            ),
            None => (
                self.sensor_state
                    .gpu_vram_used_mb
                    .filter(|_| self.sensor_state.fresh())
                    .map(|value| value.round() as u64)
                    .unwrap_or(0),
                self.vram_total_hint(),
                None,
            ),
        };
        if total_mb == 0 && used_mb == 0 {
            return None;
        }
        let top_text = top
            .map(|(name, mb)| format!("Top: {name} {}", vram::format_gb(mb)))
            .unwrap_or_else(|| "Top: —".to_owned());
        Some(format!(
            "VRAM: {} / {} | {}  ·  Ctrl+Alt+V",
            vram::format_gb(used_mb),
            vram::format_gb(total_mb),
            top_text
        ))
    }

    fn overlay_extra_height(&self, style: OverlayStyle) -> f32 {
        if style == OverlayStyle::Classic {
            return 0.0;
        }
        let scale = self.overlay_scale();
        let notice = if self.watch_notice_text().is_some() {
            27.0 * scale
        } else {
            0.0
        };
        let watch = if self.cfg.watch_processes.is_empty()
            && self.stutter_overlay_text().is_none()
        {
            0.0
        } else {
            30.0 * scale
        };
        notice + watch
    }

    fn mark_dirty(&mut self) {
        self.dirty = true;
    }

    fn set_status(&mut self, kind: StatusKind, text: impl Into<String>) {
        self.status_kind = kind;
        self.status_text = text.into();
    }

    fn overlay_visible(&self) -> bool {
        self.overlay_enabled && (self.capture_active || self.move_mode)
    }

    fn start_capture(&mut self) {
        if self.capture_active {
            return;
        }
        let Some(pm) = find_presentmon() else {
            self.dialog = Some(Dialog {
                title: tr!("PresentMon not found", "PresentMon не найден").to_owned(),
                text: tr!("PresentMon.exe was not found next to the application and the embedded copy could not be extracted.", "PresentMon.exe не найден рядом с приложением и не удалось распаковать встроенную копию.").to_owned(),
                action: None,
            });
            return;
        };
        let process = if self.cfg.capture_all {
            None
        } else {
            let mut name = self.target.trim().to_owned();
            if name.is_empty() {
                self.dialog = Some(Dialog {
                    title: tr!("No target selected", "Цель не выбрана").to_owned(),
                    text: tr!("Choose a game process from the list or type a name manually.", "Выберите процесс игры из списка или введите имя вручную.").to_owned(),
                    action: None,
                });
                return;
            }
            if !name.to_lowercase().ends_with(".exe") {
                name.push_str(".exe");
                self.target = name.clone();
            }
            Some(name)
        };

        if !is_admin() {
            self.dialog = Some(Dialog {
                title: tr!("Administrator rights required", "Нужны права администратора").to_owned(),
                text: tr!(
                    "Administrator rights are required for ETW capture.\nRun the application as administrator.",
                    "Для ETW-захвата нужны права администратора.\nЗапустите приложение от имени администратора."
                )
                .to_owned(),
                action: None,
            });
        }

        if let Ok(mut metrics) = self.metrics.lock() {
            metrics.reset();
        }
        if let Some(name) = &process {
            self.cfg.process = name.clone();
        }
        self.mark_dirty();

        let (tx, rx) = mpsc::channel();
        #[cfg(debug_assertions)]
        eprintln!("[dbg] presentmon: {}", pm.display());
        match PresentMonRunner::start(
            pm,
            process.clone(),
            Arc::clone(&self.metrics),
            tx,
            Some(self.stutter.frame_sender()),
        ) {
            Ok(runner) => {
                #[cfg(debug_assertions)]
                eprintln!("[dbg] capture started: {process:?}");
                self.runner = Some(runner);
                self.events = Some(rx);
                self.capture_active = true;
                self.overlay_enabled = true;
                self.overlay_size_sent = None;
                self.capture_started_at = Some(Instant::now());
                self.stutter.set_capture_active(true, process.clone());
                self.fps = 0.0;
                self.frame_ms = 0.0;
                self.low1 = 0.0;
                self.low01 = 0.0;
                self.fps_history.clear();
                self.frame_history.clear();
                self.low1_history.clear();
                self.low01_history.clear();
                let target_text = process
                    .clone()
                    .unwrap_or_else(|| tr!("all windows", "все окна").to_owned());
                self.set_status(StatusKind::Starting, tr_fmt!("Starting ETW: {target_text}", "Запуск ETW: {target_text}"));
                self.log_event(tr_fmt!("ETW session created · {target_text}", "ETW-сессия создана · {target_text}"));
            }
            Err(err) => {
                self.set_status(
                    StatusKind::Error,
                    tr_fmt!("Failed to start PresentMon: {err}", "Не удалось запустить PresentMon: {err}"),
                );
                self.dialog = Some(Dialog {
                    title: tr!("PresentMon error", "Ошибка PresentMon").to_owned(),
                    text: tr_fmt!("Failed to start PresentMon:\n{err}", "Не удалось запустить PresentMon:\n{err}"),
                    action: None,
                });
            }
        }
    }

    fn stop_capture(&mut self) {
        if let Some(runner) = self.runner.take() {
            runner.stop();
        }
        self.events = None;
        self.capture_active = false;
        self.stutter.set_capture_active(false, None);
        self.capture_started_at = None;
        self.set_status(StatusKind::Stopped, tr!("Stopped", "Остановлено"));
        self.log_event(tr!("Capture stopped", "Захват остановлен"));
    }

    fn toggle_move_mode(&mut self) {
        self.move_mode = !self.move_mode;
        if self.move_mode {
            self.overlay_enabled = true;
            self.overlay_just_shown = self.overlay_visible();
        } else {
            self.save_overlay_position();
        }
        self.overlay_size_sent = None;
        self.mark_dirty();
    }

    fn save_overlay_position(&mut self) {
        if let Some(pos) = self.overlay_pos {
            let x = pos.x.round() as i32;
            let y = pos.y.round() as i32;
            if self.cfg.x != x || self.cfg.y != y {
                self.cfg.x = x;
                self.cfg.y = y;
                self.mark_dirty();
            }
        }
    }

    fn reset_position(&mut self, ctx: &egui::Context) {
        self.cfg.x = 30;
        self.cfg.y = 30;
        self.overlay_pos = Some(egui::pos2(30.0, 30.0));
        self.overlay_size_sent = None;
        self.mark_dirty();
        if self.overlay_visible() {
            ctx.send_viewport_cmd_to(
                overlay_viewport_id(),
                ViewportCommand::OuterPosition(egui::pos2(30.0, 30.0)),
            );
        }
    }

    fn poll_events(&mut self) {
        let events: Vec<PmEvent> = match &self.events {
            Some(rx) => rx.try_iter().collect(),
            None => Vec::new(),
        };
        for event in events {
            #[cfg(debug_assertions)]
            eprintln!("[dbg] pm event: {:?} {}", event.kind, event.text);
            match event.kind {
                StatusKind::Stopped | StatusKind::Error => {
                    if let Some(runner) = self.runner.take() {
                        runner.stop();
                    }
                    self.events = None;
                    self.capture_active = false;
                    self.stutter.set_capture_active(false, None);
                    self.capture_started_at = None;
                    if event.kind == StatusKind::Error {
                        self.log_event(tr_fmt!("ETW error · {}", "Ошибка ETW · {}", event.text));
                    }
                    self.set_status(event.kind, event.text.clone());
                }
                _ => {
                    self.set_status(event.kind, event.text.clone());
                }
            }
        }
    }

    fn poll_hotkeys(&mut self) {
        let actions = self
            .hotkeys
            .as_ref()
            .map(|hotkeys| hotkeys.poll())
            .unwrap_or_default();
        for action in actions {
            match action {
                HotkeyAction::ToggleOverlay => {
                    self.overlay_enabled = !self.overlay_enabled;
                    self.overlay_just_shown = self.overlay_visible() && !self.overlay_visible_last;
                }
                HotkeyAction::ToggleMove => self.toggle_move_mode(),
                HotkeyAction::OpenVram => {
                    self.page = Page::Vram;
                    self.vram_request = true;
                }
            }
        }
    }

    fn refresh_metrics(&mut self) {
        if self.last_sys_refresh.elapsed() >= Duration::from_millis(500) {
            self.last_sys_refresh = Instant::now();
            self.system.refresh_cpu_usage();
            self.system.refresh_memory();
            self.cpu = self.system.global_cpu_usage();
            let total = self.system.total_memory();
            self.ram = if total > 0 {
                (self.system.used_memory() as f64 / total as f64 * 100.0) as f32
            } else {
                0.0
            };
        }
        if self.last_gpu_refresh.elapsed() >= Duration::from_secs(1) {
            self.last_gpu_refresh = Instant::now();
            if let Some(value) = self.gpu.get() {
                self.gpu_usage = Some(value);
            }
            let frequencies = self.cpu_freq.values();
            self.cpu_mhz_pdh = sensors::logical_average(&frequencies);
            self.cpu_mhz_max = frequencies.into_iter().max_by(|a, b| {
                a.partial_cmp(b).unwrap_or(std::cmp::Ordering::Equal)
            });
        }
        self.sensor_state = self.sensors.snapshot();
        self.cpu_mhz = self
            .cpu_mhz_pdh
            .or_else(|| sensors::logical_average(&self.sensor_state.cpu_clocks_mhz));
        if self.cpu_mhz_max.is_none() {
            self.cpu_mhz_max = self.cpu_mhz;
        }
        self.stutter_cpu
            .store((self.cpu.clamp(0.0, 100.0) * 10.0) as u32, Ordering::Relaxed);
        self.stutter_ram
            .store((self.ram.clamp(0.0, 100.0) * 10.0) as u32, Ordering::Relaxed);
        self.stutter_gpu.store(
            self.gpu_usage
                .map(|value| (value.clamp(0.0, 100.0) * 10.0) as u32)
                .unwrap_or(u32::MAX),
            Ordering::Relaxed,
        );
        if let Ok(metrics) = self.metrics.lock() {
            let (fps, frame_ms, low1, low01) = metrics.snapshot();
            self.fps = fps;
            self.frame_ms = frame_ms;
            self.low1 = low1;
            self.low01 = low01;
        }
        if self.last_graph_sample.elapsed() >= Duration::from_millis(250) {
            self.last_graph_sample = Instant::now();
            let logical: Vec<f32> = self.system.cpus().iter().map(|c| c.usage()).collect();
            let groups = sensors::physical_core_groups();
            let physical = if groups.is_empty() {
                logical.clone()
            } else {
                groups
                    .iter()
                    .map(|indices| {
                        let values: Vec<f32> = indices
                            .iter()
                            .filter_map(|index| logical.get(*index).copied())
                            .collect();
                        values.iter().sum::<f32>() / values.len().max(1) as f32
                    })
                    .collect()
            };
            if self.graph_range != GraphRange::Off {
                self.graph_logical.push_back(logical);
                self.graph_physical.push_back(physical);
                while self.graph_logical.len() > HISTORY_SHORT {
                    self.graph_logical.pop_front();
                }
                while self.graph_physical.len() > HISTORY_SHORT {
                    self.graph_physical.pop_front();
                }
            }

            let active = self.capture_active && self.fps > 0.0;
            if active {
                push_history(&mut self.fps_history, self.fps as f32, HISTORY_LONG);
                push_history(&mut self.frame_history, self.frame_ms as f32, HISTORY_LONG);
                push_history(&mut self.low1_history, self.low1 as f32, HISTORY_LONG);
                push_history(&mut self.low01_history, self.low01 as f32, HISTORY_LONG);
            }
            if self.graph_range != GraphRange::Off {
                push_history(&mut self.cpu_load_history, self.cpu, HISTORY_LONG);
                push_history(
                    &mut self.gpu_load_history,
                    self.gpu_usage.unwrap_or(0.0),
                    HISTORY_LONG,
                );
                let fresh = self.sensor_state.fresh();
                push_history(
                    &mut self.cpu_temp_history,
                    if fresh {
                        self.sensor_state.cpu_temp_c.unwrap_or(0.0)
                    } else {
                        0.0
                    },
                    HISTORY_LONG,
                );
                push_history(
                    &mut self.gpu_temp_history,
                    if fresh {
                        self.sensor_state.gpu_temp_c.unwrap_or(0.0)
                    } else {
                        0.0
                    },
                    HISTORY_LONG,
                );
            }
        }
        if self.capture_active && self.fps > 0.0 {
            self.status_kind = StatusKind::Capturing;
            let target = if self.cfg.capture_all {
                tr!("all windows", "все окна").to_owned()
            } else {
                self.target.clone()
            };
            self.status_text = tr_fmt!("Capture: {target}  ·  {:.0} FPS", "Захват: {target}  ·  {:.0} FPS", self.fps);
        }
        self.sync_watchdog();
    }

    fn open_setup(&mut self) {
        let s = &self.summary;
        let cpu = if s.cpu_extra.is_empty() {
            s.cpu_full.clone()
        } else {
            format!("{}\n{}", s.cpu_full, s.cpu_extra)
        };
        self.setup_rows = vec![
            (tr!("CPU", "Процессор").to_owned(), cpu),
            (tr!("Graphics card", "Видеокарта").to_owned(), s.gpu_full.clone()),
            (tr!("RAM", "Оперативная память").to_owned(), s.ram.clone()),
            (tr!("Motherboard", "Материнская плата").to_owned(), s.board.clone()),
            (
                tr!("Operating system", "Операционная система").to_owned(),
                s.os_full.clone(),
            ),
        ];
        self.setup_open = true;
        self.setup_copied_at = None;
    }

    fn setup_copy_text(&self) -> String {
        let rows = self
            .setup_rows
            .iter()
            .map(|(key, value)| format!("{key}: {}", value.replace('\n', " ")))
            .collect::<Vec<_>>()
            .join("\n");
        tr_fmt!("My setup:\n{rows}", "Мой сетап:\n{rows}")
    }

    fn auto_save(&mut self) {
        if self.dirty && self.last_save.elapsed() >= Duration::from_millis(600) {
            self.save_overlay_position();
            self.cfg.save();
            self.dirty = false;
            self.last_save = Instant::now();
        }
    }

    fn status_color(kind: StatusKind) -> Color32 {
        match kind {
            StatusKind::Starting => AMBER,
            StatusKind::Capturing => GREEN,
            StatusKind::Error => RED,
            StatusKind::Stopped => MUTED,
        }
    }

    fn cfg_color(&self, key: &str) -> Color32 {
        let (r, g, b) = hex_to_rgb(&self.cfg.color_hex(key));
        Color32::from_rgb(r, g, b)
    }

    fn stutter_settings(&self) -> StutterSettings {
        StutterSettings {
            enabled: self.cfg.stutter_enabled,
            micro_ratio: self.cfg.stutter_micro_ratio,
            freeze_ratio: self.cfg.stutter_freeze_ratio,
            buffer_secs: self.cfg.stutter_buffer_secs,
            overlay_line: self.cfg.stutter_overlay_line,
            sound: self.cfg.stutter_sound,
            min_freeze_ms: self.cfg.stutter_min_freeze_ms,
        }
    }

    fn apply_stutter_settings(&mut self) {
        self.cfg.normalize();
        self.stutter.configure(self.stutter_settings());
        self.mark_dirty();
    }

    fn stutter_overlay_text(&self) -> Option<String> {
        let notice = self.stutter.notice()?;
        Some(tr_fmt!(
            "freeze {:.0} ms · {}",
            "фриз {:.0} мс · {}",
            notice.duration_ms,
            cause_label(notice.cause)
        ))
    }

    fn overlay_watch_text(&self, preview: bool) -> Option<String> {
        match (self.stutter_overlay_text(), self.vram_watch_line(preview)) {
            (Some(stutter), Some(vram)) => Some(format!("{stutter}  ·  {vram}")),
            (Some(stutter), None) => Some(stutter),
            (None, vram) => vram,
        }
    }

    fn page_subtitle(&self) -> String {
        if self.page != Page::Stutter {
            return self.page.subtitle().to_owned();
        }
        let target = if self.cfg.capture_all {
            tr!("all windows", "все окна").to_owned()
        } else if self.target.trim().is_empty() {
            tr!("no target", "цель не выбрана").to_owned()
        } else {
            self.target.clone()
        };
        let minutes = self
            .capture_started_at
            .map(|at| at.elapsed().as_secs() / 60)
            .unwrap_or(0);
        if self.capture_active {
            tr_fmt!(
                "{target} · session {minutes} min · causes from PresentMon and sensors",
                "{target} · сессия {minutes} мин · причины по данным PresentMon и датчиков"
            )
        } else {
            tr_fmt!(
                "{target} · capture stopped · causes from PresentMon and sensors",
                "{target} · захват остановлен · причины по данным PresentMon и датчиков"
            )
        }
    }

    fn overlay_lines(&self, font_size: f32, alpha: u8, preview: bool) -> Vec<OverlayLine> {
        fn temp_text(value: Option<f32>) -> String {
            value
                .map(|v| format!("{:.0}°C", v))
                .unwrap_or_else(|| tr!("n/a°C", "н/д°C").to_owned())
        }
        fn mhz_text(value: Option<f32>) -> String {
            value
                .map(|v| tr_fmt!("{:.0} MHz", "{:.0} МГц", v))
                .unwrap_or_else(|| tr!("n/a MHz", "н/д МГц").to_owned())
        }
        fn cpu_mhz_text(avg: Option<f32>, max: Option<f32>) -> String {
            match (avg, max) {
                (Some(a), Some(m)) if (a - m).abs() >= 1.0 => {
                    tr_fmt!("{:.0}/{:.0} MHz", "{:.0}/{:.0} МГц", a, m)
                }
                _ => mhz_text(avg),
            }
        }
        fn power_text(value: Option<f32>) -> Option<String> {
            value
                .filter(|v| *v > 0.0)
                .map(|v| tr_fmt!("{:.0} W", "{:.0} Вт", v))
        }
        fn voltage_text(value: Option<f32>) -> Option<String> {
            value
                .filter(|v| *v > 0.0)
                .map(|v| tr_fmt!("{:.2} V", "{:.2} В", v))
        }
        fn vram_mhz_text(value: Option<f32>) -> Option<String> {
            value
                .filter(|v| *v > 0.0)
                .map(|v| tr_fmt!("{:.0} MHz", "{:.0} МГц", v))
        }
        fn vram_text(used: Option<f32>, total: Option<f32>) -> Option<(String, Option<f32>)> {
            match (used, total) {
                (Some(u), Some(t)) if t > 0.0 => Some((
                    tr_fmt!("{:.1}/{:.1} GB", "{:.1}/{:.1} ГБ", u / 1024.0, t / 1024.0),
                    Some((u / t * 100.0).clamp(0.0, 100.0)),
                )),
                (None, Some(t)) if t > 0.0 => Some((tr_fmt!("{:.1} GB", "{:.1} ГБ", t / 1024.0), None)),
                _ => None,
            }
        }
        fn push_detail(
            segments: &mut Vec<OverlaySegment>,
            text: String,
            color: Color32,
            size: f32,
            separator: Color32,
        ) {
            if !segments.is_empty() {
                segments.push(OverlaySegment {
                    text: "  ·  ".to_owned(),
                    color: separator,
                    size,
                });
            }
            segments.push(OverlaySegment {
                text,
                color,
                size,
            });
        }

        let manual = self.cfg.manual_mode();
        let vis = self.cfg.overlay_visibility();
        let fresh = self.sensor_state.fresh();
        let live = self.capture_active && self.fps > 0.0;
        let demo = preview && !live;

        let mut cpu_temp = if fresh { self.sensor_state.cpu_temp_c } else { None };
        let mut gpu_temp = if fresh { self.sensor_state.gpu_temp_c } else { None };
        let mut hotspot = if fresh { self.sensor_state.gpu_hotspot_c } else { None };
        let mut gpu_clock = if fresh { self.sensor_state.gpu_clock_mhz } else { None };
        let mut gpu_memory_clock = if fresh {
            self.sensor_state.gpu_memory_clock_mhz
        } else {
            None
        };
        let mut cpu_power = if fresh { self.sensor_state.cpu_power_w } else { None };
        let mut gpu_power = if fresh { self.sensor_state.gpu_power_w } else { None };
        let mut gpu_voltage = if fresh {
            self.sensor_state.gpu_voltage_v
        } else {
            None
        };
        let mut vram_used = if fresh {
            self.sensor_state.gpu_vram_used_mb
        } else {
            None
        };
        let mut vram_total = if fresh {
            self.sensor_state.gpu_vram_total_mb
        } else {
            None
        };
        let mut vram_temp = if fresh {
            self.sensor_state.gpu_vram_temp_c
        } else {
            None
        };
        let mut cpu_mhz = self.cpu_mhz;
        let mut cpu_mhz_max = self.cpu_mhz_max;
        let mut gpu_usage = self.gpu_usage;

        if demo {
            cpu_temp = cpu_temp.or(Some(56.0));
            gpu_temp = gpu_temp.or(Some(36.0));
            hotspot = hotspot.or(Some(38.0));
            gpu_clock = gpu_clock.or(Some(2473.0));
            gpu_memory_clock = gpu_memory_clock.or(Some(2500.0));
            cpu_power = cpu_power.or(Some(66.0));
            gpu_power = gpu_power.or(Some(36.0));
            gpu_voltage = gpu_voltage.or(Some(0.95));
            vram_used = vram_used.or(Some(5.2 * 1024.0));
            vram_total = vram_total.or(Some(8.0 * 1024.0));
            vram_temp = vram_temp.or(Some(62.0));
            cpu_mhz = cpu_mhz.or(Some(4675.0));
            cpu_mhz_max = cpu_mhz_max.or(Some(4824.0));
            gpu_usage = gpu_usage.or(Some(23.0));
        }

        let fps = if live {
            self.fps
        } else if demo {
            144.0
        } else {
            0.0
        };
        let frame_ms = if live {
            self.frame_ms
        } else if demo {
            6.9
        } else {
            0.0
        };
        let low1 = if live && self.low1 > 0.0 {
            self.low1
        } else if demo {
            112.0
        } else {
            0.0
        };
        let low01 = if live && self.low01 > 0.0 {
            self.low01
        } else if demo {
            78.0
        } else {
            0.0
        };
        let cpu_load = if demo && self.cpu <= 0.0 {
            37.0
        } else {
            self.cpu
        };
        let ram_load = if demo && self.ram <= 0.0 {
            63.0
        } else {
            self.ram
        };

        let base = font_size.max(6.0);
        let detail_size = (base * 0.7).max(7.0);
        let detail_indent = base * 3.0;
        let accent = theme::with_alpha(theme::accent(), alpha);
        let cpu_base = self.cfg_color("cpu");
        let gpu_base = self.cfg_color("gpu");
        let ram_base = self.cfg_color("ram");
        let vram_base = self.cfg_color("vram");
        let cpu_accent = theme::with_alpha(cpu_base, alpha);
        let gpu_accent = theme::with_alpha(gpu_base, alpha);
        let ram_accent = theme::with_alpha(ram_base, alpha);
        let vram_accent = theme::with_alpha(vram_base, alpha);
        let name_color = |color: Color32| {
            theme::with_alpha(color.lerp_to_gamma(Color32::WHITE, 0.34), alpha)
        };
        let detail_color = |color: Color32| {
            theme::with_alpha(color, (alpha as f32 * 0.92).round().clamp(0.0, 255.0) as u8)
        };
        let separator_color = |color: Color32| {
            theme::with_alpha(color, (alpha as f32 * 0.34).round().clamp(0.0, 255.0) as u8)
        };
        let faint = theme::with_alpha(FAINT, (alpha as f32 * 0.9) as u8);
        let value_color = |color: Color32, present: bool| {
            if present {
                theme::with_alpha(color, alpha)
            } else {
                faint
            }
        };
        let load_text = |load: Option<f32>| {
            load.map(|value| format!("{:3.0}%", value))
                .unwrap_or_else(|| tr!("n/a", "н/д").to_owned())
        };

        let label = |key: &str, fallback: &str| {
            if manual {
                self.cfg.label(key)
            } else {
                fallback.to_owned()
            }
        };
        let component = |key: &str, auto: &str, fallback: &str| {
            let value = if manual {
                self.cfg.label(key)
            } else {
                strip_vendor(auto)
            };
            if value.trim().is_empty() {
                fallback.to_owned()
            } else {
                value
            }
        };
        let cpu_name = component("cpu", &self.summary.cpu_short, tr!("CPU", "Процессор"));
        let gpu_name = component("gpu", &self.summary.gpu_main, tr!("GPU", "Видеокарта"));
        let ram_name = if manual {
            let label = self.cfg.label("ram");
            if label.trim().is_empty() || label.eq_ignore_ascii_case("RAM") {
                self.summary.ram.clone()
            } else if self.summary.ram.trim().is_empty() {
                label
            } else {
                format!("{} · {}", label, self.summary.ram)
            }
        } else {
            self.summary.ram.clone()
        };
        let vram_name = if manual {
            let label = self.cfg.label("vram");
            if label.trim().is_empty() || label.eq_ignore_ascii_case("VRAM") {
                String::new()
            } else {
                label
            }
        } else {
            String::new()
        };

        let mut lines = Vec::new();
        if fps > 0.0 {
            if self.cfg.show_fps {
                lines.push(OverlayLine::new(0.0).add(
                    format!("{}  {:3.0}", label("fps", "FPS"), fps),
                    accent,
                    base,
                ));
            }
            if self.cfg.show_frametime {
                lines.push(OverlayLine::new(0.0).add(
                    format!("{}  {:4.1} ms", label("frame", "FRAME"), frame_ms),
                    accent,
                    base,
                ));
            }
            if self.cfg.show_low && low1 > 0.0 {
                lines.push(OverlayLine::new(0.0).add(
                    format!("{} {:>3}", label("low", "1% LOW"), short_fps(low1)),
                    accent,
                    base,
                ));
            }
            if self.cfg.show_low01 && low01 > 0.0 {
                lines.push(OverlayLine::new(0.0).add(
                    format!("{} {:>3}", label("low01", "0.1% LOW"), short_fps(low01)),
                    accent,
                    base,
                ));
            }
        } else if self.move_mode && !preview {
            lines.push(OverlayLine::new(0.0).add(tr!("DRAG WINDOW", "ПЕРЕТАЩИТЕ ОКНО"), accent, base));
        } else if !preview {
            lines.push(OverlayLine::new(0.0).add("FPS  ---", accent, base));
        }

        if fps > 0.0 {
            if vis.cpu {
                lines.push(
                    OverlayLine::new(base * 0.55)
                        .add(format!("{:<4} ", "CPU"), cpu_accent, base)
                        .add(cpu_name, name_color(cpu_base), base)
                        .right(load_text(Some(cpu_load)), cpu_accent, base),
                );
                let mut details = Vec::new();
                if vis.cpu_temp {
                    push_detail(
                        &mut details,
                        temp_text(cpu_temp),
                        if cpu_temp.is_some() {
                            detail_color(cpu_base)
                        } else {
                            faint
                        },
                        detail_size,
                        separator_color(cpu_base),
                    );
                }
                if vis.cpu_mhz {
                    push_detail(
                        &mut details,
                        cpu_mhz_text(cpu_mhz, cpu_mhz_max),
                        if cpu_mhz.is_some() {
                            detail_color(cpu_base)
                        } else {
                            faint
                        },
                        detail_size,
                        separator_color(cpu_base),
                    );
                }
                if vis.cpu_power {
                    if let Some(power) = power_text(cpu_power) {
                        push_detail(
                            &mut details,
                            power,
                            detail_color(cpu_base),
                            detail_size,
                            separator_color(cpu_base),
                        );
                    }
                }
                if !details.is_empty() {
                    lines.push(OverlayLine {
                        segments: details,
                        right: None,
                        indent: detail_indent,
                        gap_before: base * 0.06,
                    });
                }
            }

            if vis.gpu {
                lines.push(
                    OverlayLine::new(base * 0.34)
                        .add(format!("{:<4} ", "GPU"), gpu_accent, base)
                        .add(gpu_name, name_color(gpu_base), base)
                        .right(
                            load_text(gpu_usage),
                            value_color(gpu_base, gpu_usage.is_some()),
                            base,
                        ),
                );
                let mut details = Vec::new();
                if vis.gpu_temp {
                    push_detail(
                        &mut details,
                        temp_text(gpu_temp),
                        if gpu_temp.is_some() {
                            detail_color(gpu_base)
                        } else {
                            faint
                        },
                        detail_size,
                        separator_color(gpu_base),
                    );
                }
                if vis.gpu_hotspot {
                    push_detail(
                        &mut details,
                        format!("hotspot {}", temp_text(hotspot)),
                        if hotspot.is_some() {
                            detail_color(gpu_base)
                        } else {
                            faint
                        },
                        detail_size,
                        separator_color(gpu_base),
                    );
                }
                if vis.gpu_mhz {
                    push_detail(
                        &mut details,
                        mhz_text(gpu_clock),
                        if gpu_clock.is_some() {
                            detail_color(gpu_base)
                        } else {
                            faint
                        },
                        detail_size,
                        separator_color(gpu_base),
                    );
                }
                if vis.gpu_power {
                    if let Some(power) = power_text(gpu_power) {
                        push_detail(
                            &mut details,
                            power,
                            detail_color(gpu_base),
                            detail_size,
                            separator_color(gpu_base),
                        );
                    }
                }
                if vis.gpu_voltage {
                    if let Some(voltage) = voltage_text(gpu_voltage) {
                        push_detail(
                            &mut details,
                            voltage,
                            detail_color(gpu_base),
                            detail_size,
                            separator_color(gpu_base),
                        );
                    }
                }
                if !details.is_empty() {
                    lines.push(OverlayLine {
                        segments: details,
                        right: None,
                        indent: detail_indent,
                        gap_before: base * 0.06,
                    });
                }
            }

            if vis.vram {
                let vram = vram_text(vram_used, vram_total);
                let mut right = match &vram {
                    Some((text, Some(percent))) => format!("{} · {:.0}%", text, percent),
                    Some((text, None)) => text.clone(),
                    None => tr!("n/a", "н/д").to_owned(),
                };
                if vis.vram_temp {
                    if let Some(temp) = vram_temp.filter(|v| *v > 0.0) {
                        right.push_str(&format!(" · {temp:.0}°C"));
                    }
                }
                if vis.vram_mhz {
                    if let Some(text) = vram_mhz_text(gpu_memory_clock) {
                        right.push_str(" · ");
                        right.push_str(&text);
                    }
                }
                let has_vram = vram.is_some();
                let mut line = OverlayLine::new(base * 0.3)
                    .add(format!("{:<4} ", "VRAM"), vram_accent, base);
                if !vram_name.is_empty() {
                    line = line.add(vram_name, name_color(vram_base), base);
                }
                lines.push(line.right(
                    right,
                    if has_vram { vram_accent } else { faint },
                    base,
                ));
            }

            if vis.ram {
                let mut line = OverlayLine::new(base * 0.2)
                    .add(format!("{:<4} ", "RAM"), ram_accent, base);
                if !ram_name.trim().is_empty() {
                    line = line.add(ram_name, name_color(ram_base), base);
                }
                lines.push(line.right(format!("{:.0}%", ram_load), ram_accent, base));
            }
        }

        if fps > 0.0 && self.move_mode && !preview {
            lines.push(OverlayLine::new(base * 0.55).add(tr!("— drag —", "— перетащите —"), accent, base));
        }

        if let Some(text) = self.watch_notice_text() {
            lines.insert(
                0,
                OverlayLine::new(0.0).add(
                    text,
                    theme::with_alpha(RED, alpha),
                    (base * 0.78).max(7.0),
                ),
            );
        }
        if let Some(text) = self.stutter_overlay_text() {
            lines.push(OverlayLine::new(base * 0.45).add(
                text,
                theme::with_alpha(RED, alpha),
                (base * 0.72).max(7.0),
            ));
        }
        if let Some(text) = self.vram_watch_line(preview) {
            lines.push(OverlayLine::new(base * 0.5).add(
                text,
                vram_accent,
                (base * 0.72).max(7.0),
            ));
        }

        lines
    }

    fn overlay_style(&self) -> OverlayStyle {
        OverlayStyle::from_key(&self.cfg.overlay_style)
    }

    fn overlay_scale(&self) -> f32 {
        (self.cfg.font_size as f32 / 15.0).clamp(0.55, 2.0)
    }

    fn overlay_data(&self, preview: bool) -> OverlayData {
        let fresh = self.sensor_state.fresh();
        let live = self.capture_active && self.fps > 0.0;
        let demo = (preview && !live) || self.demo_force;

        let mut cpu_temp = if fresh { self.sensor_state.cpu_temp_c } else { None };
        let mut gpu_temp = if fresh { self.sensor_state.gpu_temp_c } else { None };
        let mut hotspot = if fresh { self.sensor_state.gpu_hotspot_c } else { None };
        let mut gpu_clock = if fresh { self.sensor_state.gpu_clock_mhz } else { None };
        let mut gpu_memory_clock = if fresh {
            self.sensor_state.gpu_memory_clock_mhz
        } else {
            None
        };
        let mut cpu_power = if fresh { self.sensor_state.cpu_power_w } else { None };
        let mut gpu_power = if fresh { self.sensor_state.gpu_power_w } else { None };
        let mut gpu_voltage = if fresh {
            self.sensor_state.gpu_voltage_v
        } else {
            None
        };
        let mut vram_used = if fresh {
            self.sensor_state.gpu_vram_used_mb
        } else {
            None
        };
        let mut vram_total = if fresh {
            self.sensor_state.gpu_vram_total_mb
        } else {
            None
        };
        let mut vram_temp = if fresh {
            self.sensor_state.gpu_vram_temp_c
        } else {
            None
        };
        let mut cpu_mhz = self.cpu_mhz;
        let mut cpu_mhz_max = self.cpu_mhz_max;
        let mut gpu_load = self.gpu_usage;

        if demo {
            cpu_temp = cpu_temp.or(Some(54.0));
            gpu_temp = gpu_temp.or(Some(35.0));
            hotspot = hotspot.or(Some(37.0));
            gpu_clock = gpu_clock.or(Some(2491.0));
            gpu_memory_clock = gpu_memory_clock.or(Some(2500.0));
            cpu_power = cpu_power.or(Some(68.0));
            gpu_power = gpu_power.or(Some(37.0));
            gpu_voltage = gpu_voltage.or(Some(0.95));
            vram_used = vram_used.or(Some(4.5 * 1024.0));
            vram_total = vram_total.or(Some(8.0 * 1024.0));
            vram_temp = vram_temp.or(Some(60.0));
            cpu_mhz = cpu_mhz.or(Some(4707.0));
            cpu_mhz_max = cpu_mhz_max.or(Some(4826.0));
            gpu_load = gpu_load.or(Some(15.0));
        }

        let fps = if live {
            self.fps
        } else if demo {
            77.0
        } else {
            0.0
        };
        let frame_ms = if live {
            self.frame_ms
        } else if demo {
            13.0
        } else {
            0.0
        };
        let low1 = if live && self.low1 > 0.0 {
            self.low1
        } else if demo {
            66.0
        } else {
            0.0
        };
        let low01 = if live && self.low01 > 0.0 {
            self.low01
        } else if demo {
            14.0
        } else {
            0.0
        };
        let cpu_load = if demo && self.cpu <= 0.0 {
            42.0
        } else {
            self.cpu
        };
        let ram_load = if demo && self.ram <= 0.0 {
            68.0
        } else {
            self.ram
        };
        let ram_total_gb = self.system.total_memory() as f64 / 1024.0 / 1024.0 / 1024.0;
        let ram_used_gb = self.system.used_memory() as f64 / 1024.0 / 1024.0 / 1024.0;
        let ram_speed_mhz = if demo && self.summary.ram_speed_mhz == 0 {
            3200
        } else {
            self.summary.ram_speed_mhz
        };

        let manual = self.cfg.manual_mode();
        let component = |key: &str, auto: &str, fallback: &str| {
            let value = if manual {
                self.cfg.label(key)
            } else {
                strip_vendor(auto)
            };
            if value.trim().is_empty() {
                fallback.to_owned()
            } else {
                value
            }
        };
        let cpu_name = component("cpu", &self.summary.cpu_short, tr!("CPU", "Процессор"));
        let gpu_name = component("gpu", &self.summary.gpu_main, tr!("GPU", "Видеокарта"));
        let ram_label = if manual {
            self.cfg.label("ram")
        } else {
            String::new()
        };
        let ram_name = if ram_label.trim().is_empty() || ram_label.eq_ignore_ascii_case("RAM") {
            self.summary.ram.clone()
        } else {
            ram_label
        };
        let label = |key: &str, fallback: &str| {
            if manual {
                self.cfg.label(key)
            } else {
                fallback.to_owned()
            }
        };

        OverlayData {
            fps,
            frame_ms,
            low1,
            low01,
            cpu_load,
            gpu_load,
            ram_load,
            cpu_temp,
            gpu_temp,
            hotspot,
            cpu_mhz,
            cpu_mhz_max,
            gpu_clock,
            cpu_power,
            gpu_power,
            gpu_voltage,
            gpu_memory_clock,
            vram_used,
            vram_total,
            vram_temp,
            ram_used_gb,
            ram_total_gb,
            cpu_name,
            gpu_name,
            ram_name,
            ram_speed_mhz,
            fps_label: label("fps", "FPS"),
            low1_label: label("low", "1% LOW"),
            low01_label: label("low01", "0.1% LOW"),
            watch_line: self.overlay_watch_text(preview),
            notice: self.watch_notice_text(),
        }
    }

    fn estimate_overlay_size(&self) -> Vec2 {
        match self.overlay_style() {
            OverlayStyle::Panel => {
                let scale = self.overlay_scale();
                return Vec2::new(560.0 * scale, 780.0 * scale);
            }
            OverlayStyle::Compact => {
                let scale = self.overlay_scale();
                return Vec2::new(780.0 * scale, 190.0 * scale);
            }
            OverlayStyle::Classic => {}
        }
        let font_size = self.cfg.font_size as f32;
        let lines = self.overlay_lines(font_size, 255, false);
        let pad = overlay_pad(font_size);
        let mut width = 0.0f32;
        let mut height = 0.0f32;
        for (index, line) in lines.iter().enumerate() {
            let mut line_width = line.indent;
            let mut line_height = 0.0f32;
            for segment in &line.segments {
                line_width += segment.text.chars().count() as f32 * segment.size * 0.62;
                line_height = line_height.max(segment.size * 1.18);
            }
            if let Some(right) = &line.right {
                line_width += 12.0 + right.text.chars().count() as f32 * right.size * 0.62;
                line_height = line_height.max(right.size * 1.18);
            }
            width = width.max(line_width);
            if index > 0 {
                height += line.gap_before;
            }
            height += line_height;
        }
        Vec2::new(
            (width + pad * 2.0).clamp(80.0, 1100.0),
            (height + pad * 2.0).clamp(26.0, 600.0),
        )
    }

    fn show_main_ui(&mut self, root: &mut Ui, ctx: &egui::Context) {
        egui::Panel::left("sidebar")
            .exact_size(188.0)
            .frame(
                Frame::NONE
                    .fill(theme::SIDEBAR)
                    .inner_margin(Margin {
                        left: 12,
                        right: 12,
                        top: 14,
                        bottom: 12,
                    }),
            )
            .show(root, |ui| self.sidebar_ui(ui));

        egui::CentralPanel::default_margins()
            .frame(Frame::NONE.fill(BG))
            .show(root, |ui| {
                self.topbar_ui(ui);
                egui::ScrollArea::vertical()
                    .auto_shrink([false, false])
                    .show(ui, |ui| {
                        Frame::NONE
                            .inner_margin(Margin::symmetric(20, 14))
                            .show(ui, |ui| {
                                ui.set_width(ui.available_width());
                                match self.page {
                                    Page::Overview => self.page_overview(ui, ctx),
                                    Page::Win => self.page_win(ui),
                                    Page::Capture => self.page_capture(ui, ctx),
                                    Page::Vram => self.page_vram(ui, ctx),
                                    Page::Overlay => self.page_overlay(ui, ctx),
                                    Page::Graphs => self.page_graphs(ui),
                                    Page::Stutter => self.page_stutter(ui),
                                }
                                ui.add_space(10.0);
                            });
                    });
            });

        if self.tokens_open {
            self.tokens_modal(ctx);
        }
    }

    fn sidebar_ui(&mut self, ui: &mut Ui) {
        ui.horizontal(|ui| {
            let (logo, _) = ui.allocate_exact_size(Vec2::splat(32.0), Sense::hover());
            let painter = ui.painter();
            painter.rect_filled(logo, CornerRadius::same(9), theme::accent());
            theme::paint_icon(
                &painter.with_clip_rect(logo),
                Rect::from_center_size(logo.center(), Vec2::splat(17.0)),
                theme::Icon::Bolt,
                Color32::from_rgb(0x0b, 0x10, 0x06),
                2.0,
            );
            ui.add_space(2.0);
            ui.vertical(|ui| {
                ui.label(
                    RichText::new("Fps Overlay")
                        .size(12.5)
                        .color(TEXT)
                        .family(theme::semibold_family()),
                );
                ui.horizontal(|ui| {
                    ui.spacing_mut().item_spacing.x = 3.0;
                    ui.label(RichText::new("Deteil ·").size(8.5).color(FAINT));
                    ui.label(
                        RichText::new(format!("{VERSION}"))
                            .size(8.5)
                            .color(theme::accent())
                            .family(theme::semibold_family()),
                    );
                });
            });
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                if let Some(language) = theme::language_button(ui, i18n::get()) {
                    self.schedule_language(language);
                }
            });
        });
        ui.add_space(20.0);
        ui.label(
            RichText::new(tr!("WORK", "РАБОТА"))
                .size(8.0)
                .color(FAINT)
                .family(theme::semibold_family()),
        );
        ui.add_space(5.0);
        for page in [
            Page::Overview,
            Page::Capture,
            Page::Overlay,
            Page::Graphs,
            Page::Vram,
            Page::Stutter,
            Page::Win,
        ] {
            if theme::nav_item(ui, page.icon(), page.title(), self.page == page) {
                self.page = page;
            }
            ui.add_space(2.0);
        }

        ui.with_layout(Layout::bottom_up(Align::Min), |ui| {
            if tokens_button(ui) {
                self.tokens_open = true;
            }
            ui.add_space(8.0);
            if let Some(error) = &self.hotkey_error {
                ui.add_space(5.0);
                ui.label(RichText::new(error).size(8.0).color(RED));
            }
            Frame::NONE
                .fill(CARD)
                .stroke(Stroke::new(1.0, theme::BORDER_SOFT))
                .corner_radius(CornerRadius::same(10))
                .inner_margin(Margin::symmetric(9, 8))
                .show(ui, |ui| {
                    ui.set_width(ui.available_width());
                    ui.horizontal(|ui| {
                        theme::status_dot(
                            ui,
                            if self.capture_active {
                                theme::GREEN
                            } else {
                                FAINT
                            },
                            self.capture_active,
                        );
                        ui.add_space(1.0);
                        ui.label(
                            RichText::new(if self.capture_active {
                                tr!("ETW active", "ETW активно")
                            } else {
                                tr!("Waiting", "Ожидание")
                            })
                            .size(9.0)
                            .color(if self.capture_active { TEXT } else { MUTED })
                            .family(theme::semibold_family()),
                        );
                    });
                    let target = if self.cfg.capture_all {
                        tr!("All windows", "Все окна").to_owned()
                    } else if self.target.trim().is_empty() {
                        tr!("No target selected", "Цель не выбрана").to_owned()
                    } else {
                        self.target.clone()
                    };
                    ui.add(
                        Label::new(
                            RichText::new(target)
                                .size(8.5)
                                .color(if self.target.trim().is_empty() && !self.cfg.capture_all {
                                    FAINT
                                } else {
                                    Color32::from_rgb(0xc3, 0xcd, 0xd9)
                                })
                                .family(FontFamily::Monospace),
                        )
                        .truncate(),
                    );
                    ui.label(
                        RichText::new(tr_fmt!(
                            "PresentMon {} · no injection", "PresentMon {} · без инжекта",
                            presentmon::PRESENTMON_VERSION
                        ))
                        .size(7.8)
                        .color(FAINT),
                    );
                });
        });
    }

    fn topbar_ui(&mut self, ui: &mut Ui) {
        let subtitle = self.page_subtitle();
        let response = Frame::NONE
            .fill(BG)
            .inner_margin(Margin {
                left: 20,
                right: 20,
                top: 11,
                bottom: 11,
            })
            .show(ui, |ui| {
                ui.set_width(ui.available_width());
                ui.horizontal(|ui| {
                    ui.vertical(|ui| {
                        ui.label(
                            RichText::new(self.page.title())
                                .size(17.0)
                                .color(TEXT)
                                .family(theme::semibold_family()),
                        );
                        ui.label(RichText::new(subtitle).size(8.8).color(MUTED));
                    });
                    if self.page == Page::Stutter {
                        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                            let mut enabled = self.cfg.stutter_enabled;
                            if theme::switch_color(ui, &mut enabled, theme::accent()) {
                                self.cfg.stutter_enabled = enabled;
                                self.stutter_show_saved = false;
                                self.apply_stutter_settings();
                            }
                            ui.label(
                                RichText::new(if enabled {
                                    tr!("Enabled", "Включено")
                                } else {
                                    tr!("Disabled", "Отключено")
                                })
                                .size(9.5)
                                .color(if enabled { TEXT } else { MUTED }),
                            );
                        });
                    }
                });
            });
        let rect = response.response.rect;
        ui.painter().line_segment(
            [rect.left_bottom(), rect.right_bottom()],
            Stroke::new(1.0, BORDER),
        );
    }

    fn request_hardware(&mut self) {
        if self.hardware_loading {
            return;
        }
        self.hardware_loading = true;
        self.hardware_error = None;
        let (tx, rx) = mpsc::channel();
        self.hardware_rx = Some(rx);
        std::thread::spawn(move || {
            let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(
                collect_hardware_inventory,
            ))
            .map_err(|_| tr!("Hardware data collection interrupted", "Сбор данных о железе прерван").to_owned());
            let _ = tx.send(result);
        });
    }

    fn poll_hardware(&mut self) {
        let Some(rx) = self.hardware_rx.take() else {
            return;
        };
        match rx.try_recv() {
            Ok(Ok(inventory)) => {
                self.hardware = Some(inventory);
                self.hardware_updated = Some(Instant::now());
                self.hardware_loading = false;
                self.hardware_error = None;
            }
            Ok(Err(error)) => {
                self.hardware_error = Some(error);
                self.hardware_loading = false;
            }
            Err(mpsc::TryRecvError::Empty) => {
                self.hardware_rx = Some(rx);
            }
            Err(mpsc::TryRecvError::Disconnected) => {
                self.hardware_error = Some(tr!("Hardware data collection thread ended", "Поток сбора данных завершился").to_owned());
                self.hardware_loading = false;
            }
        }
    }

    fn page_win(&mut self, ui: &mut Ui) {
        if self.hardware.is_none() && !self.hardware_loading {
            self.request_hardware();
        }
        let mut refresh = false;
        ui.horizontal(|ui| {
            ui.vertical(|ui| {
                ui.label(
                    RichText::new(tr!("System inventory", "Состав компьютера"))
                        .size(15.0)
                        .color(TEXT)
                        .family(theme::bold_family()),
                );
                ui.label(
                    RichText::new(tr!("CPU, graphics, memory, board, BIOS and drives", "Процессор, графика, память, плата, BIOS и накопители"))
                        .size(9.6)
                        .color(MUTED),
                );
            });
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                if action_button(
                    ui,
                    theme::Icon::Refresh,
                    tr!("Refresh", "Обновить"),
                    theme::with_alpha(theme::accent(), 24),
                    theme::accent(),
                    !self.hardware_loading,
                    Vec2::new(92.0, 27.0),
                ) {
                    refresh = true;
                }
            });
        });
        ui.add_space(7.0);
        if refresh {
            self.request_hardware();
        }

        if self.hardware_loading && self.hardware.is_none() {
            theme::card(ui, |ui| {
                theme::card_head_bold(
                    ui,
                    tr!("Collecting data", "Собираю данные"),
                    tr!("WMI / CIM · Get-PhysicalDisk · drive type detection", "WMI / CIM · Get-PhysicalDisk · определение типа накопителей"),
                );
                ui.add_space(8.0);
                ui.label(
                    RichText::new(tr!("This takes a few seconds. The window remains responsive.", "Это займёт пару секунд. Окно продолжает работать."))
                        .size(9.5)
                        .color(MUTED),
                );
            });
            return;
        }

        let Some(hardware) = self.hardware.clone() else {
            theme::card(ui, |ui| {
                theme::card_head_bold(ui, tr!("Data unavailable", "Данные недоступны"), tr!("Failed to collect inventory", "Не удалось собрать инвентаризацию"));
                ui.add_space(6.0);
                if let Some(error) = &self.hardware_error {
                    ui.label(RichText::new(error).size(9.3).color(RED));
                }
                ui.label(
                    RichText::new(tr!("Click Refresh to try again.", "Нажмите «Обновить», чтобы повторить попытку."))
                        .size(9.3)
                        .color(FAINT),
                );
            });
            return;
        };

        let os_color = theme::GREEN;
        theme::card(ui, |ui| {
            theme::card_head_bold(ui, tr!("System", "Система"), tr!("Operating system, board and BIOS", "Операционная система, плата и BIOS"));
            ui.add_space(6.0);
            win_row(ui, tr!("OS", "ОС"), &hardware.os_name, TEXT);
            win_row(
                ui,
                tr!("Version", "Версия"),
                &tr_fmt!(
                    "{} · build {}", "{} · сборка {}",
                    if hardware.os_version.is_empty() {
                        tr!("n/a", "н/д")
                    } else {
                        &hardware.os_version
                    },
                    if hardware.os_build.is_empty() {
                        tr!("n/a", "н/д")
                    } else {
                        &hardware.os_build
                    }
                ),
                MUTED,
            );
            win_row(
                ui,
                tr!("Architecture", "Разрядность"),
                if hardware.os_arch.is_empty() {
                    tr!("n/a", "н/д")
                } else {
                    &hardware.os_arch
                },
                MUTED,
            );
            win_row(ui, tr!("Motherboard", "Материнская плата"), &hardware.board, TEXT);
            win_row(ui, "BIOS", &hardware.bios, MUTED);
        });

        ui.add_space(8.0);
        let gap = 8.0;
        let width = ((ui.available_width() - gap) / 2.0).max(150.0);
        ui.horizontal_top(|ui| {
            ui.spacing_mut().item_spacing.x = gap;
            ui.vertical(|ui| {
                ui.set_width(width);
                theme::card(ui, |ui| {
                    theme::card_head_bold(ui, tr!("CPU", "Процессор"), tr!("Cores, threads and socket", "Ядра, потоки и сокет"));
                    ui.add_space(6.0);
                    ui.label(
                        RichText::new(if hardware.cpu_name.is_empty() {
                            tr!("n/a", "н/д")
                        } else {
                            &hardware.cpu_name
                        })
                        .size(11.6)
                        .color(TEXT)
                        .family(theme::bold_family()),
                    );
                    ui.add_space(4.0);
                    win_row(
                        ui,
                        tr!("Cores / threads", "Ядра / потоки"),
                        &format!("{} / {}", hardware.cpu_cores, hardware.cpu_threads),
                        os_color,
                    );
                    win_row(
                        ui,
                        tr!("Base clock", "Базовая частота"),
                        &if hardware.cpu_clock_mhz > 0 {
                            tr_fmt!("{} MHz", "{} МГц", hardware.cpu_clock_mhz)
                        } else {
                            tr!("n/a", "н/д").to_owned()
                        },
                        MUTED,
                    );
                    win_row(
                        ui,
                        tr!("Socket", "Сокет"),
                        if hardware.cpu_socket.is_empty() {
                            tr!("n/a", "н/д")
                        } else {
                            &hardware.cpu_socket
                        },
                        MUTED,
                    );
                });
            });
            ui.vertical(|ui| {
                ui.set_width(width);
                theme::card(ui, |ui| {
                    theme::card_head_bold(ui, tr!("Graphics", "Графика"), tr!("GPU · discrete and integrated", "GPU · дискретная и встроенная"));
                    ui.add_space(6.0);
                    if hardware.gpus.is_empty() {
                        win_row(ui, "GPU", tr!("not detected", "не обнаружена"), FAINT);
                    }
                    for gpu in &hardware.gpus {
                        ui.horizontal(|ui| {
                            ui.add(
                                Label::new(
                                    RichText::new(&gpu.name)
                                        .size(10.8)
                                        .color(TEXT)
                                        .family(theme::bold_family()),
                                )
                                .wrap(),
                            );
                            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                                theme::pill(
                                    ui,
                                    if gpu.integrated { "iGPU" } else { tr!("discrete", "дискретная") },
                                    if gpu.integrated { AMBER } else { theme::GREEN },
                                );
                            });
                        });
                        if !gpu.driver.is_empty() {
                            ui.label(
                                RichText::new(tr_fmt!("driver {}", "драйвер {}", gpu.driver))
                                    .size(8.4)
                                    .color(FAINT)
                                    .family(FontFamily::Monospace),
                            );
                        }
                        ui.add_space(3.0);
                    }
                    if !hardware.gpus.iter().any(|gpu| gpu.integrated) {
                        win_row(ui, "iGPU", tr!("not detected", "не обнаружена"), FAINT);
                    }
                });
            });
        });

        ui.add_space(8.0);
        theme::card(ui, |ui| {
            let module_count = hardware.ram_modules.len();
            let slot_count = hardware.ram_slots;
            theme::card_head_bold(
                ui,
                tr!("RAM", "Оперативная память"),
                &format!(
                    "{} · {} {}",
                    format_size(hardware.ram_total_bytes),
                    module_count,
                    plural_ru(module_count, tr!("module", "планка"), tr!("modules", "планки"), tr!("modules", "плашек"))
                ),
            );
            ui.add_space(6.0);
            if module_count == 0 {
                ui.label(
                    RichText::new(tr!("Could not read memory modules via SMBIOS", "Модули не удалось прочитать через SMBIOS"))
                        .size(9.3)
                        .color(FAINT),
                );
            }
            for module in &hardware.ram_modules {
                ui.horizontal(|ui| {
                    ui.label(
                        RichText::new(format_size(module.size_bytes))
                            .size(11.2)
                            .color(TEXT)
                            .family(theme::overlay_font()),
                    );
                    let speed = if module.configured_mhz > 0 {
                        module.configured_mhz
                    } else {
                        module.speed_mhz
                    };
                    let kind = if module.kind.is_empty() {
                        "DDR".to_owned()
                    } else {
                        module.kind.clone()
                    };
                    ui.label(
                        RichText::new(format!("{kind}-{speed}"))
                            .size(9.4)
                            .color(theme::accent())
                            .family(theme::semibold_family()),
                    );
                    if !module.manufacturer.is_empty() {
                        ui.label(
                            RichText::new(&module.manufacturer)
                                .size(9.2)
                                .color(MUTED),
                        );
                    }
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        ui.label(
                            RichText::new(&module.slot)
                                .size(8.8)
                                .color(FAINT)
                                .family(FontFamily::Monospace),
                        );
                    });
                });
                let details = [module.part_number.clone()]
                    .into_iter()
                    .filter(|value| !value.is_empty())
                    .collect::<Vec<_>>()
                    .join(" · ");
                if !details.is_empty() {
                    ui.label(
                        RichText::new(details)
                            .size(8.4)
                            .color(FAINT)
                            .family(FontFamily::Monospace),
                    );
                }
                ui.add_space(2.0);
            }
            if slot_count > 0 {
                ui.add_space(2.0);
                ui.label(
                    RichText::new(tr_fmt!(
                        "Slots: {} · used {}", "Слотов: {} · занято {}",
                        slot_count,
                        module_count
                    ))
                    .size(9.0)
                    .color(MUTED),
                );
            }
        });

        ui.add_space(8.0);
        theme::card(ui, |ui| {
            let disk_count = hardware.disks.len();
            theme::card_head_bold(
                ui,
                tr!("Drives", "Накопители"),
                &format!(
                    "{} {} · NVMe / SATA SSD / HDD / USB",
                    disk_count,
                    plural_ru(disk_count, tr!("drive", "диск"), tr!("drives", "диска"), tr!("drives", "дисков"))
                ),
            );
            ui.add_space(6.0);
            if disk_count == 0 {
                ui.label(
                    RichText::new(tr!("Drive list unavailable", "Список накопителей недоступен"))
                        .size(9.3)
                        .color(FAINT),
                );
            }
            for disk in &hardware.disks {
                ui.horizontal(|ui| {
                    ui.vertical(|ui| {
                        ui.label(
                            RichText::new(&disk.model)
                                .size(10.8)
                                .color(TEXT)
                                .family(theme::bold_family()),
                        );
                        ui.label(
                            RichText::new(format!(
                                "{} · {}",
                                if disk.bus.is_empty() {
                                    tr!("bus n/a", "шина н/д")
                                } else {
                                    &disk.bus
                                },
                                format_size(disk.size_bytes)
                            ))
                            .size(8.6)
                            .color(FAINT)
                            .family(FontFamily::Monospace),
                        );
                    });
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        theme::pill(ui, &disk.kind, disk_color(&disk.kind));
                    });
                });
                ui.add_space(3.0);
            }
        });

        ui.add_space(6.0);
        let updated = self
            .hardware_updated
            .map(|at| tr_fmt!("updated {} ago", "обновлено {} назад", format_elapsed(at.elapsed())))
            .unwrap_or_else(|| tr!("not updated yet", "ещё не обновлялось").to_owned());
        ui.label(
            RichText::new(tr_fmt!("Source: {} · {updated}", "Источник: {} · {updated}", hardware.source))
                .size(8.8)
                .color(FAINT),
        );
    }

    fn page_overview(&mut self, ui: &mut Ui, _ctx: &egui::Context) {
        self.capture_strip_ui(ui);
        ui.add_space(8.0);

        let active = self.capture_active && self.fps > 0.0;
        let last_fps = last_positive(&self.fps_history);
        let last_frame = last_positive(&self.frame_history);
        let last_low1 = last_positive(&self.low1_history);
        let last_low01 = last_positive(&self.low01_history);
        let fps_text = if active {
            format!("{:.0}", self.fps)
        } else if let Some(value) = last_fps {
            format!("{value:.0}")
        } else {
            "—".to_owned()
        };
        let frame_text = if active {
            format!("{:.1}", self.frame_ms)
        } else if let Some(value) = last_frame {
            format!("{value:.1}")
        } else {
            "—".to_owned()
        };
        let low1_text = if active && self.low1 > 0.0 {
            short_fps(self.low1)
        } else if let Some(value) = last_low1 {
            short_fps(value as f64)
        } else {
            "—".to_owned()
        };
        let low01_text = if active && self.low01 > 0.0 {
            short_fps(self.low01)
        } else if let Some(value) = last_low01 {
            short_fps(value as f64)
        } else {
            "—".to_owned()
        };
        let spark_fps = history_tail(&self.fps_history, 90);
        let spark_frame = history_tail(&self.frame_history, 90);
        let spark_low1 = history_tail(&self.low1_history, 90);
        let spark_low01 = history_tail(&self.low01_history, 90);
        let gap = 7.0;
        let tile_width = ((ui.available_width() - gap * 3.0) / 4.0).max(40.0);
        ui.horizontal(|ui| {
            ui.spacing_mut().item_spacing.x = gap;
            theme::metric_card(
                ui,
                tile_width,
                "FPS",
                if active {
                    tr!("now", "сейчас")
                } else if last_fps.is_some() {
                    tr!("latest", "последнее")
                } else {
                    tr!("no data", "нет данных")
                },
                &fps_text,
                "fps",
                theme::accent(),
                &spark_fps,
            );
            theme::metric_card(
                ui,
                tile_width,
                "Frame",
                tr!("average", "среднее"),
                &frame_text,
                "ms",
                TEXT,
                &spark_frame,
            );
            theme::metric_card(
                ui,
                tile_width,
                "1% low",
                tr!("5 s", "5 с"),
                &low1_text,
                "fps",
                Self::low_color(self.low1, self.fps, active),
                &spark_low1,
            );
            theme::metric_card(
                ui,
                tile_width,
                "0.1% low",
                tr!("20 s", "20 с"),
                &low01_text,
                "fps",
                Self::low01_color(self.low01, self.fps, active),
                &spark_low01,
            );
        });

        theme::section_head(ui, tr!("Hardware", "Железо"), tr!("updated just now", "обновлено только что"));
        self.hardware_grid_ui(ui);

        ui.add_space(8.0);
        let fps_series = history_tail(&self.fps_history, 240);
        let low_series = history_tail(&self.low1_history, 240);
        theme::mini_chart(
            ui,
            tr!("FPS history · last 60 seconds", "Динамика FPS · последние 60 секунд"),
            &fps_series,
            &low_series,
            if active { tr!("live data", "живые данные") } else { tr!("session history", "история сеанса") },
            68.0,
        );

        theme::section_head(ui, tr!("System", "Система"), tr!("all set", "всё готово"));
        self.system_grid_ui(ui);
    }

    fn capture_strip_ui(&mut self, ui: &mut Ui) {
        let active = self.capture_active;
        let live = active && self.fps > 0.0;
        let (title, color) = if live {
            (tr!("Capture active", "Захват активен"), theme::accent())
        } else if active {
            (tr!("Waiting for first frames", "Ожидание первых кадров"), AMBER)
        } else if self.status_kind == StatusKind::Starting {
            (tr!("Starting ETW", "Запуск ETW"), AMBER)
        } else {
            (tr!("Capture stopped", "Захват остановлен"), MUTED)
        };
        let subtitle = if active {
            format!(
                "{} · {}",
                if self.cfg.capture_all {
                    tr!("All windows", "Все окна").to_owned()
                } else if self.target.trim().is_empty() {
                    tr!("No target selected", "Цель не выбрана").to_owned()
                } else {
                    self.target.clone()
                },
                self.capture_elapsed()
            )
        } else {
            tr!("Select a target and click Start", "Выберите цель и нажмите «Старт»").to_owned()
        };
        Frame::NONE
            .fill(CARD)
            .stroke(Stroke::new(1.0, BORDER))
            .corner_radius(CornerRadius::same(12))
            .inner_margin(Margin::symmetric(13, 9))
            .show(ui, |ui| {
                ui.set_width(ui.available_width());
                ui.horizontal(|ui| {
                    theme::status_dot(ui, color, active);
                    ui.add_space(1.0);
                    ui.vertical(|ui| {
                        ui.label(
                            RichText::new(title)
                                .size(10.5)
                                .color(TEXT)
                                .family(theme::semibold_family()),
                        );
                        ui.label(RichText::new(subtitle).size(8.5).color(MUTED));
                    });
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        if action_button(
                            ui,
                            theme::Icon::Stop,
                            tr!("Stop", "Стоп"),
                            RED,
                            Color32::WHITE,
                            active,
                            Vec2::new(68.0, 28.0),
                        ) {
                            self.stop_capture();
                        }
                        if action_button(
                            ui,
                            theme::Icon::Play,
                            tr!("Start", "Старт"),
                            theme::accent(),
                            Color32::from_rgb(0x0b, 0x10, 0x06),
                            !active,
                            Vec2::new(68.0, 28.0),
                        ) {
                            self.start_capture();
                        }
                        ui.add_space(4.0);
                        strip_stat(
                            ui,
                            &format!("{:.0}", self.fps),
                            "FPS",
                            if live { theme::accent() } else { MUTED },
                        );
                        strip_stat(
                            ui,
                            &if live {
                                format!("{:.1}", self.frame_ms)
                            } else {
                                "—".to_owned()
                            },
                            "ms",
                            if live { TEXT } else { MUTED },
                        );
                        strip_stat(ui, presentmon::PRESENTMON_VERSION, "ETW", MUTED);
                    });
                });
            });
    }

    fn hardware_grid_ui(&mut self, ui: &mut Ui) {
        let fresh = self.sensor_state.fresh();
        let cpu_temp = if fresh { self.sensor_state.cpu_temp_c } else { None };
        let gpu_temp = if fresh { self.sensor_state.gpu_temp_c } else { None };
        let gpu_hotspot = if fresh {
            self.sensor_state.gpu_hotspot_c
        } else {
            None
        };
        let gpu_clock = if fresh {
            self.sensor_state.gpu_clock_mhz
        } else {
            None
        };
        let cpu_power = if fresh { self.sensor_state.cpu_power_w } else { None };
        let gpu_power = if fresh { self.sensor_state.gpu_power_w } else { None };
        let gpu_voltage = if fresh {
            self.sensor_state.gpu_voltage_v
        } else {
            None
        };
        let vram_used = if fresh {
            self.sensor_state.gpu_vram_used_mb
        } else {
            None
        };
        let vram_total = if fresh {
            self.sensor_state.gpu_vram_total_mb
        } else {
            None
        };
        let vram_temp = if fresh {
            self.sensor_state.gpu_vram_temp_c
        } else {
            None
        };
        let vram_clock = if fresh {
            self.sensor_state.gpu_memory_clock_mhz
        } else {
            None
        };

        let cpu_name = strip_vendor(&self.summary.cpu_short);
        let gpu_name = strip_vendor(&self.summary.gpu_main);
        let mut cpu_meta = Vec::new();
        if let Some(temp) = cpu_temp {
            cpu_meta.push(format!("{temp:.0}°C"));
        }
        if let Some(mhz) = self.cpu_mhz {
            cpu_meta.push(tr_fmt!("{mhz:.0} MHz", "{mhz:.0} МГц"));
        }
        if let Some(power) = cpu_power {
            cpu_meta.push(tr_fmt!("{power:.0} W", "{power:.0} Вт"));
        }
        let mut gpu_meta = Vec::new();
        if let Some(temp) = gpu_temp {
            gpu_meta.push(format!("{temp:.0}°C"));
        }
        if let Some(hotspot) = gpu_hotspot {
            gpu_meta.push(format!("hotspot {hotspot:.0}°C"));
        }
        if let Some(clock) = gpu_clock {
            gpu_meta.push(tr_fmt!("{clock:.0} MHz", "{clock:.0} МГц"));
        }
        if let Some(power) = gpu_power {
            gpu_meta.push(tr_fmt!("{power:.0} W", "{power:.0} Вт"));
        }
        if let Some(voltage) = gpu_voltage.filter(|value| *value > 0.0) {
            gpu_meta.push(tr_fmt!("{voltage:.2} V", "{voltage:.2} В"));
        }

        let ram_total_gb = self.system.total_memory() as f64 / 1024.0 / 1024.0 / 1024.0;
        let ram_used_gb = self.system.used_memory() as f64 / 1024.0 / 1024.0 / 1024.0;
        let ram_meta = if ram_total_gb > 0.0 {
            tr_fmt!("{ram_used_gb:.1} / {ram_total_gb:.0} GB", "{ram_used_gb:.1} / {ram_total_gb:.0} ГБ")
        } else {
            tr!("n/a", "н/д").to_owned()
        };
        let mut vram_parts = Vec::new();
        match (vram_used, vram_total) {
            (Some(used), Some(total)) if total > 0.0 => {
                vram_parts.push(tr_fmt!("{:.1} / {:.1} GB", "{:.1} / {:.1} ГБ", used / 1024.0, total / 1024.0));
            }
            (_, Some(total)) if total > 0.0 => {
                vram_parts.push(tr_fmt!("{:.1} GB", "{:.1} ГБ", total / 1024.0));
            }
            _ => {}
        }
        if let Some(temp) = vram_temp {
            vram_parts.push(format!("{temp:.0}°C"));
        }
        if let Some(clock) = vram_clock.filter(|value| *value > 0.0) {
            vram_parts.push(tr_fmt!("{clock:.0} MHz", "{clock:.0} МГц"));
        }
        let vram_meta = if vram_parts.is_empty() {
            tr!("n/a", "н/д").to_owned()
        } else {
            vram_parts.join(" · ")
        };
        let vram_percent = match (vram_used, vram_total) {
            (Some(used), Some(total)) if total > 0.0 => {
                Some((used / total * 100.0).clamp(0.0, 100.0))
            }
            _ => None,
        };

        let gap = 8.0;
        let width = ((ui.available_width() - gap) / 2.0).max(120.0);
        let cpu_meta_text = if cpu_meta.is_empty() {
            tr!("sensors n/a", "датчики н/д").to_owned()
        } else {
            cpu_meta.join(" · ")
        };
        let gpu_meta_text = if gpu_meta.is_empty() {
            tr!("sensors n/a", "датчики н/д").to_owned()
        } else {
            gpu_meta.join(" · ")
        };
        ui.horizontal(|ui| {
            ui.spacing_mut().item_spacing.x = gap;
            ui.vertical(|ui| {
                ui.spacing_mut().item_spacing.y = gap;
                ui.set_width(width);
                theme::hw_card(
                    ui,
                    width,
                    "CPU",
                    &cpu_name,
                    &format!("{:.0}", self.cpu),
                    "%",
                    Some(self.cpu),
                    self.cfg_color("cpu"),
                    &cpu_meta_text,
                );
                theme::hw_card(
                    ui,
                    width,
                    "RAM",
                    &self.summary.ram,
                    &format!("{:.0}", self.ram),
                    "%",
                    Some(self.ram),
                    self.cfg_color("ram"),
                    &ram_meta,
                );
            });
            ui.vertical(|ui| {
                ui.spacing_mut().item_spacing.y = gap;
                ui.set_width(width);
                theme::hw_card(
                    ui,
                    width,
                    "GPU",
                    &gpu_name,
                    &self
                        .gpu_usage
                        .map(|value| format!("{value:.0}"))
                        .unwrap_or_else(|| "—".to_owned()),
                    "%",
                    self.gpu_usage,
                    self.cfg_color("gpu"),
                    &gpu_meta_text,
                );
                theme::hw_card(
                    ui,
                    width,
                    "VRAM",
                    tr!("VRAM", "Видеопамять"),
                    &vram_percent
                        .map(|value| format!("{value:.0}"))
                        .unwrap_or_else(|| "—".to_owned()),
                    "%",
                    vram_percent,
                    self.cfg_color("vram"),
                    &vram_meta,
                );
            });
        });
    }

    fn system_grid_ui(&mut self, ui: &mut Ui) {
        let fresh = self.sensor_state.fresh();
        let gap = 8.0;
        let width = ((ui.available_width() - gap * 2.0) / 3.0).max(120.0);
        ui.horizontal(|ui| {
            ui.spacing_mut().item_spacing.x = gap;
            theme::system_card(
                ui,
                width,
                theme::Icon::Bolt,
                tr!("ETW session", "ETW-сессия"),
                &if self.capture_active {
                    format!("FPSOverlay · ETW {}", presentmon::PRESENTMON_VERSION)
                } else {
                    tr!("Stopped · waiting to start", "Остановлена · ждёт старта").to_owned()
                },
                if self.capture_active { theme::GREEN } else { FAINT },
            );
            theme::system_card(
                ui,
                width,
                theme::Icon::Cpu,
                tr!("Sensors", "Датчики"),
                if fresh {
                    tr!("FOD.Sensors · fresh", "FOD.Sensors · свежие")
                } else {
                    tr!("FOD.Sensors · no data", "FOD.Sensors · нет данных")
                },
                if fresh { theme::GREEN } else { FAINT },
            );
            theme::system_card(
                ui,
                width,
                theme::Icon::Info,
                tr!("Privileges", "Права"),
                if self.admin {
                    tr!("Administrator · portable", "Администратор · portable")
                } else {
                    tr!("Without administrator rights", "Без прав администратора")
                },
                if self.admin { theme::GREEN } else { RED },
            );
        });
    }

    fn page_capture(&mut self, ui: &mut Ui, ctx: &egui::Context) {
        let gap = 8.0;
        let total = ui.available_width();
        let left = ((total - gap) * 0.55).max(160.0);
        let right = (total - gap - left).max(150.0);
        ui.horizontal_top(|ui| {
            ui.vertical(|ui| {
                ui.set_width(left);
                self.process_panel_ui(ui);
            });
            ui.add_space(gap);
            ui.vertical(|ui| {
                ui.set_width(right);
                self.mode_panel_ui(ui);
                ui.add_space(8.0);
                self.launch_panel_ui(ui);
                ui.add_space(8.0);
                theme::info_note(
                    ui,
                    tr!("ETW does not inject into the game and does not affect anti-cheat. Administrator rights are required to start; the session closes on exit.", "ETW не внедряется в игру и не влияет на античит. Для старта нужны права администратора; сессия закрывается при выходе."),
                );
            });
        });

        theme::section_head(ui, tr!("Quick start", "Быстрый запуск"), tr!("last target", "последняя цель"));
        self.quick_launch_ui(ui);

        theme::section_head(ui, tr!("Session", "Сеанс"), tr!("log and hotkeys", "журнал и клавиши"));
        self.session_ui(ui);
        let _ = ctx;
    }

    fn process_panel_ui(&mut self, ui: &mut Ui) {
        let mut refresh_clicked = false;
        theme::card(ui, |ui| {
            ui.horizontal(|ui| {
                ui.vertical(|ui| {
                    ui.label(
                        RichText::new(tr!("Capture target", "Цель захвата"))
                            .size(11.0)
                            .color(TEXT)
                            .family(theme::semibold_family()),
                    );
                    ui.add(
                        Label::new(
                            RichText::new(tr!("Game process from the list or manually", "Процесс игры из списка или вручную"))
                                .size(8.3)
                                .color(FAINT),
                        )
                        .wrap(),
                    );
                });
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    theme::pill(
                        ui,
                        if self.capture_active {
                            tr!("active", "активно")
                        } else {
                            tr!("waiting", "ожидание")
                        },
                        if self.capture_active {
                            theme::accent()
                        } else {
                            MUTED
                        },
                    );
                });
            });
            ui.add_space(7.0);
            let mut target = self.target.clone();
            ui.horizontal(|ui| {
                let (icon, _) = ui.allocate_exact_size(Vec2::splat(15.0), Sense::hover());
                theme::paint_icon(ui.painter(), icon, theme::Icon::Search, MUTED, 1.4);
                let width = (ui.available_width() - 36.0).max(50.0);
                let edit = TextEdit::singleline(&mut target)
                    .hint_text("game.exe")
                    .margin(Vec2::new(8.0, 5.0))
                    .font(FontId::new(10.0, FontFamily::Monospace));
                let changed = ui
                    .add_enabled_ui(!self.capture_active, |ui| {
                        ui.add_sized(Vec2::new(width, 27.0), edit)
                    })
                    .inner
                    .changed();
                if changed {
                    self.target = target.clone();
                }
                if icon_button(ui, theme::Icon::Refresh, 27.0) {
                    refresh_clicked = true;
                }
            });
            ui.add_space(6.0);
            let names = self.processes.clone();
            self.ensure_process_icons(ui.ctx(), &names);
            let icons = self.process_icons.clone();
            let current = self.target.trim().to_lowercase();
            let mut picked: Option<String> = None;
            if names.is_empty() {
                ui.label(
                    RichText::new(tr!("No visible processes — click refresh", "Нет видимых процессов — нажмите обновить"))
                        .size(9.0)
                        .color(FAINT),
                );
            } else {
                let mut ordered: Vec<&String> = Vec::with_capacity(names.len());
                if !current.is_empty() {
                    if let Some(selected) = names
                        .iter()
                        .find(|name| name.to_lowercase() == current)
                    {
                        ordered.push(selected);
                    }
                }
                for name in &names {
                    if !current.is_empty() && name.to_lowercase() == current {
                        continue;
                    }
                    ordered.push(name);
                }
                egui::ScrollArea::vertical()
                    .max_height(168.0)
                    .auto_shrink([false, true])
                    .show(ui, |ui| {
                        ui.set_width(ui.available_width());
                        ui.spacing_mut().item_spacing.y = 3.0;
                        for name in ordered {
                            let selected =
                                !current.is_empty() && name.to_lowercase() == current;
                            let letter = name.chars().next().unwrap_or('?');
                            if theme::process_row(
                                ui,
                                letter,
                                icons.get(name).and_then(|icon| icon.as_ref()),
                                name,
                                if selected { tr!("selected", "выбрано") } else { "" },
                                selected,
                            ) {
                                picked = Some(name.clone());
                            }
                        }
                    });
            }
            if let Some(name) = picked {
                self.target = name.clone();
                self.log_event(tr_fmt!("Capture target · {name}", "Цель захвата · {name}"));
            }
            ui.add_space(4.0);
            ui.label(
                RichText::new(tr_fmt!("{} visible processes", "{} видимых процессов", self.processes.len()))
                    .size(8.0)
                    .color(FAINT),
            );
        });
        if refresh_clicked {
            self.refresh_processes();
            self.log_event(tr!("Process list refreshed", "Список процессов обновлён"));
        }
    }

    fn mode_panel_ui(&mut self, ui: &mut Ui) {
        theme::card(ui, |ui| {
            theme::card_head(ui, tr!("Capture mode", "Режим захвата"), tr!("How PresentMon captures frames", "Как PresentMon собирает кадры"));
            ui.add_space(7.0);
            let width = ui.available_width();
            let all = self.cfg.capture_all;
            if theme::mode_tile(
                ui,
                width,
                tr!("Single application", "Одно приложение"),
                tr!("Only the selected process. Clean FPS and low metrics.", "Только выбранный процесс. Чистые FPS и low-показатели."),
                !all,
            ) && !self.capture_active
            {
                self.cfg.capture_all = false;
                self.mark_dirty();
                self.log_event(tr!("Mode · single application", "Режим · одно приложение"));
            }
            ui.add_space(6.0);
            if theme::mode_tile(
                ui,
                width,
                tr!("All windows", "Все окна"),
                tr!("All system presentations. FPS from the dominant application.", "Все показы системы. FPS по доминирующему приложению."),
                all,
            ) && !self.capture_active
            {
                self.cfg.capture_all = true;
                self.mark_dirty();
                self.log_event(tr!("Mode · all windows", "Режим · все окна"));
            }
            if self.capture_active {
                ui.add_space(5.0);
                ui.label(
                    RichText::new(tr!("Stop capture to change the mode", "Остановите захват, чтобы сменить режим"))
                        .size(8.0)
                        .color(FAINT),
                );
            }
        });
    }

    fn launch_panel_ui(&mut self, ui: &mut Ui) {
        let active = self.capture_active;
        Frame::NONE
            .fill(CARD)
            .stroke(Stroke::new(1.0, BORDER))
            .corner_radius(CornerRadius::same(12))
            .inner_margin(Margin::symmetric(12, 9))
            .show(ui, |ui| {
                ui.set_width(ui.available_width());
                ui.horizontal(|ui| {
                    theme::status_dot(
                        ui,
                        if active { theme::accent() } else { FAINT },
                        active,
                    );
                    ui.add_space(1.0);
                    ui.vertical(|ui| {
                        ui.label(
                            RichText::new(if active {
                                tr!("Capture active", "Захват активен")
                            } else {
                                tr!("Capture stopped", "Захват остановлен")
                            })
                            .size(9.5)
                            .color(TEXT)
                            .family(theme::semibold_family()),
                        );
                        ui.label(
                            RichText::new(if active {
                                format!("{} · ETW FPSOverlay", self.capture_elapsed())
                            } else {
                                tr!("Ready to start an ETW session", "Готов к запуску ETW-сессии").to_owned()
                            })
                            .size(8.0)
                            .color(MUTED),
                        );
                    });
                });
                ui.add_space(7.0);
                let width = ui.available_width();
                if action_button(
                    ui,
                    theme::Icon::Play,
                    tr!("Start", "Старт"),
                    theme::accent(),
                    Color32::from_rgb(0x0b, 0x10, 0x06),
                    !active,
                    Vec2::new(width, 30.0),
                ) {
                    self.start_capture();
                }
                ui.add_space(5.0);
                if action_button(
                    ui,
                    theme::Icon::Stop,
                    tr!("Stop", "Стоп"),
                    RED,
                    Color32::WHITE,
                    active,
                    Vec2::new(width, 30.0),
                ) {
                    self.stop_capture();
                }
            });
    }

    fn quick_launch_ui(&mut self, ui: &mut Ui) {
        let has_target = !self.target.trim().is_empty();
        let name = if self.cfg.capture_all {
            tr!("All windows", "Все окна").to_owned()
        } else if has_target {
            self.target.trim().to_owned()
        } else {
            tr!("No target selected", "Цель не выбрана").to_owned()
        };
        let icon_name = if has_target {
            self.target.trim().to_owned()
        } else {
            String::new()
        };
        if !icon_name.is_empty() {
            self.ensure_process_icons(ui.ctx(), std::slice::from_ref(&icon_name));
        }
        let quick_icon = self
            .process_icons
            .get(&icon_name)
            .and_then(|icon| icon.clone());
        Frame::NONE
            .fill(CARD)
            .stroke(Stroke::new(1.0, BORDER))
            .corner_radius(CornerRadius::same(12))
            .inner_margin(Margin::symmetric(12, 8))
            .show(ui, |ui| {
                ui.set_width(ui.available_width());
                ui.horizontal(|ui| {
                    let (icon, _) = ui.allocate_exact_size(Vec2::splat(27.0), Sense::hover());
                    if let Some(texture) = &quick_icon {
                        ui.painter().image(
                            texture.id(),
                            icon.shrink(1.0),
                            Rect::from_min_max(egui::pos2(0.0, 0.0), egui::pos2(1.0, 1.0)),
                            Color32::WHITE,
                        );
                    } else {
                        ui.painter()
                            .rect_filled(icon, CornerRadius::same(7), CARD2);
                        ui.painter().text(
                            icon.center(),
                            Align2::CENTER_CENTER,
                            name.chars().next().unwrap_or('?').to_uppercase().to_string(),
                            FontId::new(11.0, theme::semibold_family()),
                            if has_target || self.cfg.capture_all {
                                theme::accent()
                            } else {
                                FAINT
                            },
                        );
                    }
                    ui.add_space(2.0);
                    ui.vertical(|ui| {
                        ui.label(
                            RichText::new(&name)
                                .size(9.5)
                                .color(if has_target || self.cfg.capture_all {
                                    Color32::from_rgb(0xdc, 0xe5, 0xef)
                                } else {
                                    FAINT
                                })
                                .family(FontFamily::Monospace),
                        );
                        ui.label(
                            RichText::new(if self.cfg.capture_all {
                                tr!("All windows · last launch", "Все окна · последний запуск")
                            } else {
                                tr!("Single application · last launch", "Одно приложение · последний запуск")
                            })
                            .size(8.0)
                            .color(FAINT),
                        );
                    });
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        let button = Button::new(
                            RichText::new(tr!("Start again", "Запустить снова"))
                                .size(9.0)
                                .color(if self.capture_active {
                                    MUTED
                                } else {
                                    Color32::from_rgb(0x0b, 0x10, 0x06)
                                })
                                .family(theme::semibold_family()),
                        )
                        .fill(if self.capture_active {
                            CARD2
                        } else {
                            theme::accent()
                        })
                        .stroke(Stroke::NONE);
                        if ui
                            .add_enabled(
                                !self.capture_active && (has_target || self.cfg.capture_all),
                                button.min_size(Vec2::new(118.0, 26.0)),
                            )
                            .clicked()
                        {
                            self.start_capture();
                        }
                    });
                });
            });
    }

    fn session_ui(&mut self, ui: &mut Ui) {
        let gap = 8.0;
        let width = ((ui.available_width() - gap) / 2.0).max(140.0);
        ui.horizontal_top(|ui| {
            ui.spacing_mut().item_spacing.x = gap;
            ui.vertical(|ui| {
                ui.set_width(width);
                theme::card(ui, |ui| {
                    ui.label(
                        RichText::new(tr!("Hotkeys", "Горячие клавиши"))
                            .size(10.0)
                            .color(TEXT)
                            .family(theme::semibold_family()),
                    );
                    ui.add_space(6.0);
                    ui.horizontal(|ui| {
                        theme::keycap(ui, "Ctrl + Alt + F");
                        ui.label(
                            RichText::new(tr!("Show / hide", "Показать / скрыть"))
                                .size(8.5)
                                .color(MUTED),
                        );
                    });
                    ui.add_space(5.0);
                    ui.horizontal(|ui| {
                        theme::keycap(ui, "Ctrl + Alt + M");
                        ui.label(RichText::new(tr!("Move", "Перемещение")).size(8.5).color(MUTED));
                    });
                });
            });
            ui.vertical(|ui| {
                ui.set_width(width);
                theme::card(ui, |ui| {
                    ui.label(
                        RichText::new(tr!("Recent events", "Последние события"))
                            .size(10.0)
                            .color(TEXT)
                            .family(theme::semibold_family()),
                    );
                    ui.add_space(6.0);
                    let events: Vec<(u64, String)> = self
                        .session_log
                        .iter()
                        .rev()
                        .take(4)
                        .map(|(at, text)| (at.elapsed().as_secs(), text.clone()))
                        .collect();
                    if events.is_empty() {
                        ui.label(RichText::new(tr!("No events yet", "Событий пока нет")).size(8.5).color(FAINT));
                    }
                    for (age, text) in events {
                        ui.horizontal(|ui| {
                            ui.add_sized(
                                Vec2::new(38.0, 14.0),
                                Label::new(
                                    RichText::new(if age < 5 {
                                        tr!("now", "сейчас").to_owned()
                                    } else if age < 60 {
                                        tr_fmt!("{age} s", "{age} с")
                                    } else {
                                        tr_fmt!("{} m", "{} м", age / 60)
                                    })
                                    .size(7.5)
                                    .color(FAINT)
                                    .family(FontFamily::Monospace),
                                ),
                            );
                            ui.add(
                                Label::new(
                                    RichText::new(text)
                                        .size(8.3)
                                        .color(Color32::from_rgb(0x9f, 0xab, 0xba)),
                                )
                                .truncate(),
                            );
                        });
                        ui.add_space(2.0);
                    }
                });
            });
        });
    }

    fn page_stutter(&mut self, ui: &mut Ui) {
        if !self.cfg.stutter_enabled && !self.stutter_show_saved {
            self.stutter_disabled_ui(ui);
            return;
        }
        if !self.cfg.stutter_enabled {
            let mut back = false;
            let mut enable = false;
            theme::card(ui, |ui| {
                ui.horizontal(|ui| {
                    ui.vertical(|ui| {
                        ui.label(
                            RichText::new(tr!("Analysis disabled", "Анализ отключён"))
                                .size(11.0)
                                .color(TEXT)
                                .family(theme::semibold_family()),
                        );
                        ui.label(
                            RichText::new(tr!(
                                "Saved events are shown below. New freezes are not recorded.",
                                "Ниже показаны сохранённые события. Новые фризы не записываются."
                            ))
                            .size(8.6)
                            .color(MUTED),
                        );
                    });
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        if action_button(
                            ui,
                            theme::Icon::Play,
                            tr!("Enable", "Включить"),
                            theme::accent(),
                            Color32::from_rgb(0x0b, 0x10, 0x06),
                            true,
                            Vec2::new(96.0, 30.0),
                        ) {
                            enable = true;
                        }
                        if action_button(
                            ui,
                            theme::Icon::ChevronLeft,
                            tr!("Back", "Назад"),
                            CARD2,
                            TEXT,
                            true,
                            Vec2::new(86.0, 30.0),
                        ) {
                            back = true;
                        }
                    });
                });
            });
            if enable {
                self.cfg.stutter_enabled = true;
                self.stutter_show_saved = false;
                self.apply_stutter_settings();
                return;
            }
            if back {
                self.stutter_show_saved = false;
                return;
            }
        } else {
            self.stutter_settings_ui(ui);
        }

        let events = self.stutter.events();
        let summary = self.stutter.summary();
        ui.add_space(10.0);
        stutter_summary_row(
            ui,
            &summary,
            self.cfg.stutter_micro_ratio,
            self.cfg.stutter_freeze_ratio,
            self.cfg.stutter_min_freeze_ms,
        );
        ui.add_space(10.0);

        let freeze_count = events
            .iter()
            .filter(|event| event.kind == EventKind::Freeze)
            .count();
        let micro_count = events.len().saturating_sub(freeze_count);
        let labels = vec![
            tr_fmt!("All {}", "Все {}", events.len()),
            tr_fmt!("Stutters {}", "Фризы {}", freeze_count),
            tr_fmt!("Micro {}", "Микро {}", micro_count),
        ];
        let selected_filter = match self.stutter_filter {
            StutterFilter::All => 0,
            StutterFilter::Freeze => 1,
            StutterFilter::Micro => 2,
        };
        if let Some(index) = stutter_filter_bar(ui, &labels, selected_filter) {
            self.stutter_filter = match index {
                1 => StutterFilter::Freeze,
                2 => StutterFilter::Micro,
                _ => StutterFilter::All,
            };
        }
        ui.add_space(8.0);

        let filtered: Vec<EventSummary> = events
            .into_iter()
            .filter(|event| match self.stutter_filter {
                StutterFilter::All => true,
                StutterFilter::Freeze => event.kind == EventKind::Freeze,
                StutterFilter::Micro => event.kind == EventKind::Micro,
            })
            .collect();
        if !filtered
            .iter()
            .any(|event| Some(event.id) == self.stutter_selected)
        {
            self.stutter_selected = filtered.first().map(|event| event.id);
        }
        let selected_event = self
            .stutter_selected
            .and_then(|id| self.stutter.event(id));
        let available = ui.available_width();
        let list_width = 296.0f32.min((available * 0.36).max(240.0));
        let detail_width = (available - list_width - 14.0).max(320.0);
        let mut open_vram = false;
        ui.horizontal_top(|ui| {
            let mut picked = None;
            ui.allocate_ui_with_layout(
                Vec2::new(list_width, 12.0),
                Layout::top_down(Align::Min),
                |ui| {
                    ui.set_width(list_width);
                    ui.label(
                        RichText::new(tr!("EVENTS", "СОБЫТИЯ"))
                            .size(8.3)
                            .color(FAINT)
                            .family(theme::semibold_family()),
                    );
                    ui.add_space(4.0);
                    picked = stutter_event_list(ui, &filtered, self.stutter_selected);
                },
            );
            if let Some(id) = picked {
                self.stutter_selected = Some(id);
            }
            ui.add_space(14.0);
            ui.allocate_ui_with_layout(
                Vec2::new(detail_width, 12.0),
                Layout::top_down(Align::Min),
                |ui| {
                    ui.set_width(detail_width);
                    if let Some(event) = &selected_event {
                        open_vram = stutter_detail_ui(ui, event, self.cfg.stutter_enabled);
                    } else if filtered.is_empty() {
                        stutter_empty_detail(ui, tr!("No events in this filter", "В этом фильтре нет событий"));
                    } else {
                        stutter_empty_detail(
                            ui,
                            tr!(
                                "No freezes recorded yet — start capture and play",
                                "Фризов пока нет — запустите захват и играйте"
                            ),
                        );
                    }
                },
            );
        });
        if open_vram {
            self.page = Page::Vram;
            self.vram_request = true;
        }
    }

    fn stutter_settings_ui(&mut self, ui: &mut Ui) {
        let mut micro = self.cfg.stutter_micro_ratio;
        let mut freeze_ratio = self.cfg.stutter_freeze_ratio;
        let mut min_freeze = self.cfg.stutter_min_freeze_ms;
        let mut buffer = self.cfg.stutter_buffer_secs;
        let mut overlay = self.cfg.stutter_overlay_line;
        let mut sound = self.cfg.stutter_sound;

        theme::card(ui, |ui| {
            ui.columns(5, |columns| {
                let col = &mut columns[0];
                stutter_setting_label(col, tr!("Micro-stutter (spike)", "Микрофриз (рывок)"));
                egui::ComboBox::from_id_salt("stutter_micro_ratio")
                    .selected_text(tr_fmt!("> {micro:.1}× median", "> {micro:.1}× медианы"))
                    .width(col.available_width())
                    .show_ui(col, |ui| {
                        for value in [1.5f32, 2.0, 2.5, 3.0, 4.0] {
                            ui.selectable_value(
                                &mut micro,
                                value,
                                tr_fmt!("> {value:.1}× median", "> {value:.1}× медианы"),
                            );
                        }
                    });

                let col = &mut columns[1];
                stutter_setting_label(col, tr!("Stutter", "Фриз"));
                egui::ComboBox::from_id_salt("stutter_freeze_ratio")
                    .selected_text(stutter_freeze_text(freeze_ratio, min_freeze))
                    .width(col.available_width())
                    .show_ui(col, |ui| {
                        for (ratio, min_ms) in stutter_freeze_presets() {
                            let selected = (freeze_ratio - ratio).abs() < 0.01;
                            if ui
                                .selectable_label(selected, stutter_freeze_text(ratio, min_ms))
                                .clicked()
                            {
                                freeze_ratio = ratio;
                                min_freeze = min_ms;
                            }
                        }
                    });

                let col = &mut columns[2];
                stutter_setting_label(col, tr!("Buffer in memory", "Буфер в памяти"));
                egui::ComboBox::from_id_salt("stutter_buffer_secs")
                    .selected_text(tr_fmt!("{buffer} s", "{buffer} с"))
                    .width(col.available_width())
                    .show_ui(col, |ui| {
                        for value in [10u32, 15, 20, 30, 60] {
                            ui.selectable_value(
                                &mut buffer,
                                value,
                                tr_fmt!("{value} s", "{value} с"),
                            );
                        }
                    });

                let col = &mut columns[3];
                stutter_setting_label(col, tr!("Overlay line", "Строка в оверлее"));
                col.horizontal(|ui| {
                    let mut value = overlay;
                    if theme::switch_color(ui, &mut value, theme::accent()) {
                        overlay = value;
                    }
                    ui.label(
                        RichText::new(if value {
                            tr!("On", "Вкл")
                        } else {
                            tr!("Off", "Выкл")
                        })
                        .size(8.4)
                        .color(if value { TEXT } else { MUTED }),
                    );
                });

                let col = &mut columns[4];
                stutter_setting_label(col, tr!("Sound", "Звук"));
                col.horizontal(|ui| {
                    let mut value = sound;
                    if theme::switch_color(ui, &mut value, theme::accent()) {
                        sound = value;
                    }
                    ui.label(
                        RichText::new(if value {
                            tr!("On", "Вкл")
                        } else {
                            tr!("Off", "Выкл")
                        })
                        .size(8.4)
                        .color(if value { TEXT } else { MUTED }),
                    );
                });
            });
            ui.add_space(6.0);
            ui.label(
                RichText::new(tr!(
                    "Turning it off stops the buffer, analysis and overlay line. Saved events are kept.",
                    "Выключите — буфер перестанет писаться, анализ и строка в оверлее остановятся. Сохранённые события останутся."
                ))
                .size(8.4)
                .color(FAINT),
            );
        });

        if freeze_ratio <= micro + 0.09 {
            freeze_ratio = (micro + 1.0).min(20.0);
        }

        if (micro - self.cfg.stutter_micro_ratio).abs() > 0.001
            || (freeze_ratio - self.cfg.stutter_freeze_ratio).abs() > 0.001
            || (min_freeze - self.cfg.stutter_min_freeze_ms).abs() > 0.001
            || buffer != self.cfg.stutter_buffer_secs
            || overlay != self.cfg.stutter_overlay_line
            || sound != self.cfg.stutter_sound
        {
            self.cfg.stutter_micro_ratio = micro;
            self.cfg.stutter_freeze_ratio = freeze_ratio;
            self.cfg.stutter_min_freeze_ms = min_freeze;
            self.cfg.stutter_buffer_secs = buffer;
            self.cfg.stutter_overlay_line = overlay;
            self.cfg.stutter_sound = sound;
            self.apply_stutter_settings();
        }
    }

    fn stutter_disabled_ui(&mut self, ui: &mut Ui) {
        let has_events = self.stutter.has_events();
        let mut enable = false;
        let mut view = false;
        theme::card(ui, |ui| {
            ui.add_space(26.0);
            ui.vertical_centered(|ui| {
                let (rect, _) = ui.allocate_exact_size(Vec2::splat(46.0), Sense::hover());
                let painter = ui.painter();
                painter.rect_filled(rect, CornerRadius::same(13), CARD2);
                theme::paint_icon(
                    &painter.with_clip_rect(rect),
                    Rect::from_center_size(rect.center(), Vec2::splat(24.0)),
                    theme::Icon::Bolt,
                    theme::accent(),
                    2.0,
                );
                ui.add_space(12.0);
                ui.label(
                    RichText::new(tr!("Stutter analysis is off", "Разбор фризов отключён"))
                        .size(16.0)
                        .color(TEXT)
                        .family(theme::semibold_family()),
                );
                ui.label(
                    RichText::new(tr!(
                        "The context buffer, analysis and overlay line are stopped. Saved events remain available.",
                        "Буфер контекста, анализ и строка в оверлее остановлены. Сохранённые события остаются доступны."
                    ))
                    .size(9.0)
                    .color(MUTED),
                );
                ui.add_space(16.0);
                let buttons_width = 132.0 + 8.0 + 164.0;
                ui.horizontal(|ui| {
                    ui.add_space(((ui.available_width() - buttons_width) * 0.5).max(0.0));
                    if action_button(
                        ui,
                        theme::Icon::Play,
                        tr!("Enable", "Включить"),
                        theme::accent(),
                        Color32::from_rgb(0x0b, 0x10, 0x06),
                        true,
                        Vec2::new(132.0, 34.0),
                    ) {
                        enable = true;
                    }
                    if action_button(
                        ui,
                        theme::Icon::Search,
                        tr!("View events", "Посмотреть события"),
                        CARD2,
                        TEXT,
                        has_events,
                        Vec2::new(164.0, 34.0),
                    ) {
                        view = true;
                    }
                });
                if !has_events {
                    ui.add_space(6.0);
                    ui.label(
                        RichText::new(tr!("No saved events yet", "Сохранённых событий пока нет"))
                            .size(8.2)
                            .color(FAINT),
                    );
                }
            });
            ui.add_space(26.0);
        });
        if enable {
            self.cfg.stutter_enabled = true;
            self.apply_stutter_settings();
        } else if view {
            self.stutter_show_saved = true;
        }
    }

    fn page_vram(&mut self, ui: &mut Ui, ctx: &egui::Context) {
        if self.vram_request {
            self.vram_request = false;
            self.request_vram_refresh(ctx);
        }
        if self.last_ifeo_refresh.elapsed() >= Duration::from_secs(3) {
            self.refresh_ifeo_blocks();
        }
        let (mut report, mut loading, mut error) = self
            .vram_shared
            .lock()
            .map(|state| {
                (
                    state.report.clone(),
                    state.loading,
                    state.error.clone(),
                )
            })
            .unwrap_or((None, false, Some(tr!("status unavailable", "состояние недоступно").to_owned())));
        if report.is_none() && !loading && self.last_vram_attempt.elapsed() >= Duration::from_secs(2)
        {
            self.request_vram_refresh(ctx);
            loading = true;
        }
        if self.cfg.vram_auto_refresh
            && !loading
            && self.last_vram_attempt.elapsed() >= Duration::from_secs(7)
        {
            self.request_vram_refresh(ctx);
            loading = true;
        }
        if let Ok(state) = self.vram_shared.lock() {
            report = state.report.clone();
            loading = state.loading;
            error = state.error.clone();
        }

        let threshold = self.cfg.vram_threshold_mb.max(16) as u64;
        let above = report
            .as_ref()
            .map(|report| {
                report
                    .processes
                    .iter()
                    .filter(|process| process.mb > threshold)
                    .count()
            })
            .unwrap_or(0);
        let total_mb = report
            .as_ref()
            .map(|report| report.total_mb)
            .filter(|value| *value > 0)
            .unwrap_or_else(|| self.vram_total_hint());
        let used_mb = report.as_ref().map(|report| report.used_mb).unwrap_or(0);
        let free_mb = total_mb.saturating_sub(used_mb);
        let blocked: HashSet<String> = self
            .ifeo_blocks
            .iter()
            .map(|entry| entry.name.to_lowercase())
            .collect();
        let admin = self.admin;

        let status = if loading {
            tr!("collecting data…", "собираю данные…").to_owned()
        } else if let Some(report) = &report {
            let secs = report.at.elapsed().as_secs();
            if secs < 2 {
                tr!("updated just now", "обновлено только что").to_owned()
            } else {
                tr_fmt!("updated {secs} s ago", "обновлено {secs} с назад")
            }
        } else {
            tr!("no data yet", "данных ещё нет").to_owned()
        };

        ui.columns(3, |columns| {
            vram_stat_card(
                &mut columns[0],
                tr!("BUSY", "ЗАНЯТО"),
                &vram::format_gb(used_mb),
                &if total_mb > 0 {
                    tr_fmt!("of {}", "из {}", vram::format_gb(total_mb))
                } else {
                    tr!("VRAM size unknown", "объём видеопамяти неизвестен").to_owned()
                },
                if used_mb > 0 { theme::accent() } else { MUTED },
            );
            vram_stat_card(
                &mut columns[1],
                tr!("FREE", "СВОБОДНО"),
                &vram::format_gb(free_mb),
                &status,
                theme::GREEN,
            );
            vram_stat_card(
                &mut columns[2],
                tr!("ABOVE THRESHOLD", "ВЫШЕ ПОРОГА"),
                &format!("{above}"),
                plural_ru(above, tr!("process", "процесс"), tr!("processes", "процесса"), tr!("processes", "процессов")),
                if above > 0 { RED } else { MUTED },
            );
        });

        ui.add_space(8.0);
        theme::card(ui, |ui| {
            ui.horizontal(|ui| {
                ui.vertical(|ui| {
                    theme::card_head(
                        ui,
                        tr!("Threshold", "Порог"),
                        tr!("Highlight in the table and auto-kill by the watchdog", "Подсветка в таблице и автоубийство сторожем"),
                    );
                });
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    let mut value = self.cfg.vram_threshold_mb;
                    let response = ui.add_sized(
                        Vec2::new(96.0, 26.0),
                        DragValue::new(&mut value)
                            .range(16..=65_536)
                            .speed(10.0)
                            .suffix(tr!(" MB", " МБ")),
                    );
                    if response.changed() {
                        self.cfg.vram_threshold_mb = value;
                        self.mark_dirty();
                        self.sync_watchdog();
                    }
                    if action_button(
                        ui,
                        theme::Icon::Refresh,
                        if loading { tr!("Collecting…", "Сбор…") } else { tr!("Refresh", "Обновить") },
                        CARD2,
                        if loading { MUTED } else { TEXT },
                        !loading,
                        Vec2::new(86.0, 26.0),
                    ) {
                        self.vram_request = true;
                    }
                    let selected = if self.cfg.vram_auto_refresh { 1 } else { 0 };
                    if let Some(index) =
                        theme::segmented(ui, "vram_mode", &[tr!("Snapshot", "Снимок"), tr!("Auto", "Авто")], selected)
                    {
                        self.cfg.vram_auto_refresh = index == 1;
                        self.mark_dirty();
                    }
                });
            });
            if self.cfg.vram_auto_refresh {
                ui.add_space(4.0);
                ui.label(
                    RichText::new(
                        tr!("Auto-refresh polls system counters in the background and may affect FPS.", "Автообновление опрашивает системные счётчики в фоновом потоке и может влиять на FPS."),
                    )
                    .size(8.2)
                    .color(AMBER),
                );
            }
            if !admin {
                ui.add_space(4.0);
                theme::info_note(
                    ui,
                    tr!("IFEO blocking is unavailable: run as administrator. Kill and watchdog only work with processes you can access.", "IFEO-блокировка недоступна: нужен запуск от администратора. Убийство и сторож работают только с процессами, к которым есть доступ."),
                );
            }
        });

        ui.add_space(8.0);
        let mut pending = VramPendingActions::default();
        if let Some(report) = &report {
            self.ensure_vram_icons(ctx, &report.processes);
        }
        let vram_icons = self.vram_icons.clone();
        theme::card(ui, |ui| {
            let columns = VramColumns::from_width(ui.available_width());
            ui.horizontal(|ui| {
                ui.spacing_mut().item_spacing.x = columns.gap;
                ui.add_sized(
                    [columns.process, 16.0],
                    Label::new(RichText::new(tr!("Process", "Процесс")).size(8.2).color(FAINT)),
                );
                ui.add_sized(
                    [columns.vram, 16.0],
                    Label::new(RichText::new("VRAM").size(8.2).color(FAINT)),
                );
                ui.add_sized(
                    [columns.watch, 16.0],
                    Label::new(RichText::new(tr!("Watch", "Следить")).size(8.2).color(FAINT)),
                );
                ui.add_sized(
                    [columns.actions, 16.0],
                    Label::new(RichText::new(tr!("Blocking", "Блокировка")).size(8.2).color(FAINT)),
                );
            });
            ui.add_space(4.0);
            if let Some(err) = &error {
                ui.label(
                    RichText::new(tr_fmt!("Failed to get data: {err}", "Не удалось получить данные: {err}"))
                        .size(9.0)
                        .color(RED),
                );
                ui.add_space(4.0);
            }
            match &report {
                Some(report) if !report.processes.is_empty() => {
                    egui::ScrollArea::vertical()
                        .max_height(430.0)
                        .auto_shrink([false, true])
                        .show(ui, |ui| {
                            ui.set_width(ui.available_width());
                            ui.spacing_mut().item_spacing.y = 4.0;
                            for process in &report.processes {
                                let blocked_row =
                                    blocked.contains(&process.name.to_lowercase());
                                let watched = self
                                    .cfg
                                    .watch_processes
                                    .iter()
                                    .any(|name| name.eq_ignore_ascii_case(&process.name));
                                let icon = process
                                    .exe
                                    .as_ref()
                                    .and_then(|exe| vram_icons.get(exe))
                                    .and_then(|icon| icon.as_ref());
                                vram_row_ui(
                                    ui,
                                    process,
                                    icon,
                                    blocked_row,
                                    watched,
                                    threshold,
                                    columns,
                                    &mut pending,
                                );
                            }
                        });
                }
                Some(_) => {
                    theme::info_note(
                        ui,
                        tr!("No processes with VRAM found. Refresh the snapshot or start a game.", "Процессы с видеопамятью не найдены. Обновите снимок или запустите игру."),
                    );
                }
                None => {
                    theme::info_note(
                        ui,
                        if loading {
                            tr!("Collecting VRAM counters in the background…", "Собираю счётчики видеопамяти в фоновом потоке…")
                        } else {
                            tr!("Click Refresh to build the process table.", "Нажмите «Обновить», чтобы построить таблицу процессов.")
                        },
                    );
                }
            }
        });

        if !self.ifeo_blocks.is_empty() {
            ui.add_space(8.0);
            theme::card(ui, |ui| {
                theme::card_head(
                    ui,
                    tr!("Blocked via IFEO", "Заблокированные через IFEO"),
                    tr!("These processes will not start until the block is removed", "Эти процессы не запустятся, пока блокировка не снята"),
                );
                ui.add_space(5.0);
                let blocks = self.ifeo_blocks.clone();
                for entry in &blocks {
                    Frame::NONE
                        .fill(theme::CARD3)
                        .corner_radius(CornerRadius::same(8))
                        .inner_margin(Margin::symmetric(9, 6))
                        .show(ui, |ui| {
                            ui.set_width(ui.available_width());
                            ui.horizontal(|ui| {
                                ui.vertical(|ui| {
                                    ui.label(
                                        RichText::new(&entry.name)
                                            .size(10.5)
                                            .color(TEXT)
                                            .family(theme::semibold_family()),
                                    );
                                    ui.add(
                                        Label::new(
                                            RichText::new(if entry.target.is_empty() {
                                                tr!("path not saved", "путь не сохранён")
                                            } else {
                                                &entry.target
                                            })
                                            .size(8.0)
                                            .color(FAINT)
                                            .family(FontFamily::Monospace),
                                        )
                                        .truncate(),
                                    );
                                });
                                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                                    if action_button(
                                        ui,
                                        theme::Icon::Play,
                                        tr!("Unblock", "Разблокировать"),
                                        theme::with_alpha(theme::accent(), 22),
                                        theme::accent(),
                                        true,
                                        Vec2::new(130.0, 26.0),
                                    ) {
                                        pending.unblock = Some(entry.name.clone());
                                    }
                                });
                            });
                        });
                    ui.add_space(4.0);
                }
            });
        }

        ui.add_space(8.0);
        theme::info_note(
            ui,
            tr!("The Kill button asks for confirmation. System processes and files in the Windows folder are protected. IFEO blocking prevents a process from starting at all — from autostart, manually, or via a launcher; it is forbidden for system files. Services are not disabled by this mechanism.", "Кнопка «Убить» спрашивает подтверждение. Системные процессы и файлы из папки Windows защищены. Блокировка IFEO не даст процессу запуститься вообще — ни из автозагрузки, ни вручную, ни через лаунчер; для системных файлов она запрещена. Службы этим механизмом не отключаются."),
        );

        if let Some((pid, name)) = pending.kill {
            self.dialog = Some(Dialog {
                title: tr!("Kill process?", "Убить процесс?").to_owned(),
                text: tr_fmt!(
                    "Kill {name} (PID {pid})?\nThe process will be terminated and VRAM freed.", "Убить {name} (PID {pid})?\nПроцесс будет завершён, видеопамять освободится."
                ),
                action: Some(DialogAction::KillProcess { pid, name }),
            });
        }
        if let Some((exe, name)) = pending.block {
            if !self.admin {
                self.dialog = Some(Dialog {
                    title: tr!("Administrator rights required", "Нужен запуск от админа").to_owned(),
                    text: tr!("Administrator rights are required to write to IFEO.\nRestart FOD as administrator.", "Для записи в IFEO нужны права администратора.\nПерезапустите FOD от имени администратора.").to_owned(),
                    action: None,
                });
            } else {
                self.dialog = Some(Dialog {
                    title: tr!("Block process startup?", "Заблокировать запуск?").to_owned(),
                    text: tr_fmt!(
                        "Block {name} via IFEO?\n\nFOD will write a rule to the registry (Image File Execution Options). The process will not start at all: not manually, not from autostart, and not if a launcher starts it. You can remove the block with the Unblock button on this page.", "Заблокировать {name} через IFEO?\n\nFOD запишет правило в реестр (Image File Execution Options). Процесс не запустится вообще: ни вручную, ни из автозагрузки, ни если его вызовет лаунчер. Снять блокировку можно кнопкой «Разблокировать» на этой странице."
                    ),
                    action: Some(DialogAction::BlockProcess { exe, name }),
                });
            }
        }
        if let Some(name) = pending.unblock {
            self.unblock_vram_process(&name);
        }
        if let Some((name, enabled)) = pending.watch {
            if enabled {
                if !self
                    .cfg
                    .watch_processes
                    .iter()
                    .any(|item| item.eq_ignore_ascii_case(&name))
                {
                    self.cfg.watch_processes.push(name.clone());
                }
                self.log_event(tr_fmt!("Watchdog enabled · {name} · threshold {threshold} MB", "Сторож включён · {name} · порог {threshold} МБ"));
            } else {
                self.cfg
                    .watch_processes
                    .retain(|item| !item.eq_ignore_ascii_case(&name));
                self.log_event(tr_fmt!("Watchdog disabled · {name}", "Сторож выключен · {name}"));
            }
            self.cfg.normalize();
            self.mark_dirty();
            self.sync_watchdog();
        }
        if let Ok(state) = self.vram_shared.lock() {
            if state.loading {
                ctx.request_repaint_after(Duration::from_millis(250));
            }
        }
    }

    fn page_overlay(&mut self, ui: &mut Ui, ctx: &egui::Context) {
        ui.horizontal(|ui| {
            ui.vertical(|ui| {
                ui.label(
                    RichText::new(tr!("Preview", "Предпросмотр"))
                        .size(11.5)
                        .color(TEXT)
                        .family(theme::semibold_family()),
                );
                ui.label(
                    RichText::new(tr!("How the overlay looks over the game · changes apply instantly", "Так оверлей выглядит поверх игры · изменения сразу"))
                        .size(8.5)
                        .color(MUTED),
                );
            });
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                let mut show = self.preview_show;
                if theme::switch_color(ui, &mut show, theme::accent()) {
                    self.preview_show = show;
                }
                ui.label(RichText::new(tr!("Show", "Показать")).size(8.5).color(MUTED));
                ui.add_space(4.0);
                let selected = match self.preview_bg {
                    PreviewBg::Game => 0,
                    PreviewBg::Dark => 1,
                    PreviewBg::Light => 2,
                };
                if let Some(index) =
                    theme::segmented(ui, "preview_bg", &[tr!("Game", "Игра"), tr!("Dark", "Тёмный"), tr!("Light", "Светлый")], selected)
                {
                    self.preview_bg = match index {
                        1 => PreviewBg::Dark,
                        2 => PreviewBg::Light,
                        _ => PreviewBg::Game,
                    };
                }
            });
        });
        ui.add_space(6.0);
        self.overlay_preview_ui(ui);

        ui.add_space(8.0);
        let mut style_changed = false;
        theme::card(ui, |ui| {
            theme::card_head(
                ui,
                tr!("Overlay style", "Вид оверлея"),
                tr!("Classic rows, large panel or compact strip", "Классические строки, крупная панель или компактная полоса"),
            );
            ui.add_space(7.0);
            let current = OverlayStyle::from_key(&self.cfg.overlay_style);
            let gap = 6.0;
            let width = ((ui.available_width() - gap * 2.0) / 3.0).max(120.0);
            ui.horizontal(|ui| {
                ui.spacing_mut().item_spacing.x = gap;
                for (style, title, subtitle) in [
                    (
                        OverlayStyle::Classic,
                        tr!("Classic", "Классический"),
                        tr!("Rows like version 1.9", "Строки как в версии 1.9"),
                    ),
                    (OverlayStyle::Panel, tr!("Panel", "Панель"), tr!("Large FPS, graph and bars", "Крупный FPS, график и полосы")),
                    (
                        OverlayStyle::Compact,
                        tr!("Compact", "Компактный"),
                        tr!("One strip: FPS, rings and graph", "Одна полоса: FPS, кольца и график"),
                    ),
                ] {
                    if theme::mode_tile(ui, width, title, subtitle, current == style) {
                        self.cfg.overlay_style = style.key().to_owned();
                        style_changed = true;
                    }
                }
            });
            ui.add_space(6.0);
            ui.label(
                RichText::new(
                    tr!("Block, sub-metric and color toggles apply to all three styles: Classic, Panel and Compact.", "Тумблеры блоков, подметрик и цвета действуют на все три вида: классический, панель и компактный."),
                )
                .size(9.0)
                .color(theme::MUTED),
            );
        });
        if style_changed {
            self.mark_dirty();
            self.overlay_size_sent = None;
        }

        ui.add_space(8.0);
        self.appearance_ui(ui);

        ui.add_space(8.0);
        let mut fps_block_changed = false;
        theme::card(ui, |ui| {
            theme::card_head(
                ui,
                tr!("FPS block", "FPS-блок"),
                tr!("Which rows to show at the top of the overlay", "Какие строки показывать в верхней части оверлея"),
            );
            ui.add_space(7.0);
            ui.columns(4, |columns| {
                fps_block_changed |= theme::toggle_tile(
                    &mut columns[0],
                    "FPS",
                    &mut self.cfg.show_fps,
                    theme::accent(),
                );
                fps_block_changed |= theme::toggle_tile(
                    &mut columns[1],
                    "FRAME",
                    &mut self.cfg.show_frametime,
                    theme::accent(),
                );
                fps_block_changed |= theme::toggle_tile(
                    &mut columns[2],
                    "1% LOW",
                    &mut self.cfg.show_low,
                    theme::accent(),
                );
                fps_block_changed |= theme::toggle_tile(
                    &mut columns[3],
                    "0.1% LOW",
                    &mut self.cfg.show_low01,
                    theme::accent(),
                );
            });
        });
        if fps_block_changed {
            self.mark_dirty();
            self.overlay_size_sent = None;
        }

        ui.add_space(8.0);
        theme::card(ui, |ui| {
            theme::card_head(
                ui,
                tr!("Components", "Компоненты"),
                tr!("Master toggles, sub-metrics and color for each block", "Мастер-тумблеры, подметрики и цвет каждого блока"),
            );
            ui.add_space(7.0);
            let mut changed = false;
            ui.columns(2, |columns| {
                changed |= self.comp_cpu_ui(&mut columns[0]);
                changed |= self.comp_gpu_ui(&mut columns[1]);
            });
            ui.add_space(7.0);
            ui.columns(2, |columns| {
                changed |= self.comp_ram_ui(&mut columns[0]);
                changed |= self.comp_vram_ui(&mut columns[1]);
            });
            if changed {
                self.mark_dirty();
                self.overlay_size_sent = None;
            }
        });

        ui.add_space(8.0);
        theme::section(ui, "labels", tr!("Labels", "Надписи"), true, |ui| {
            self.labels_ui(ui, ctx);
        });
        ui.add_space(8.0);
        theme::section(ui, "position", tr!("Position and hotkeys", "Положение и клавиши"), true, |ui| {
            self.position_ui(ui, ctx);
        });
    }

    fn appearance_ui(&mut self, ui: &mut Ui) {
        let mut changed = false;
        theme::card(ui, |ui| {
            ui.horizontal(|ui| {
                theme::card_head(
                    ui,
                    tr!("Appearance", "Внешний вид"),
                    tr!("Font, background opacity and overlay color", "Шрифт, прозрачность фона и общий цвет оверлея"),
                );
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    theme::pill(
                        ui,
                        &format!("{} px", self.cfg.font_size),
                        theme::accent(),
                    );
                });
            });
            ui.add_space(4.0);
            changed |= theme::slider_row(
                ui,
                tr!("Font size", "Размер шрифта"),
                &mut self.cfg.font_size,
                8,
                28,
                " px",
                theme::accent(),
            );
            changed |= theme::slider_row(
                ui,
                tr!("Background opacity", "Прозрачность фона"),
                &mut self.cfg.opacity,
                0,
                100,
                "%",
                theme::accent(),
            );
            ui.label(
                RichText::new(tr!("0% — no background: numbers, labels and graphs remain", "0% — без фона: остаются цифры, подписи и графики"))
                    .size(8.0)
                    .color(FAINT),
            );
            ui.add_space(3.0);
            let mut unified = self.cfg.unified_color;
            let mut accent_color = theme::accent();
            ui.horizontal(|ui| {
                ui.vertical(|ui| {
                    ui.label(
                        RichText::new(tr!("Single color", "Единый цвет"))
                            .size(10.0)
                            .color(TEXT),
                    );
                    ui.label(
                        RichText::new(tr!("One color for FPS and all blocks", "Один цвет для FPS и всех блоков"))
                            .size(8.0)
                            .color(FAINT),
                    );
                });
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    if theme::switch_color(ui, &mut unified, theme::accent()) {
                        self.cfg.unified_color = unified;
                        changed = true;
                    }
                    if theme::color_dot(ui, &mut accent_color, 22.0) {
                        self.cfg.color = format!(
                            "#{:02x}{:02x}{:02x}",
                            accent_color.r(),
                            accent_color.g(),
                            accent_color.b()
                        );
                        theme::apply_style(ui.ctx(), accent_color);
                        changed = true;
                    }
                });
            });
            ui.add_space(4.0);
            ui.horizontal(|ui| {
                ui.label(RichText::new(tr!("Presets", "Пресеты")).size(8.3).color(FAINT));
                ui.add_space(2.0);
                for hex in [
                    "#80ff00", "#4fe3ff", "#ff7a45", "#c08bff", "#ffd166", "#ff5f6d",
                ] {
                    let (r, g, b) = hex_to_rgb(hex);
                    let color = Color32::from_rgb(r, g, b);
                    if theme::preset_dot(ui, color, color == theme::accent()) {
                        self.cfg.color = hex.to_owned();
                        theme::apply_style(ui.ctx(), color);
                        changed = true;
                    }
                }
            });
        });
        if changed {
            self.mark_dirty();
            self.overlay_size_sent = None;
        }
    }

    fn comp_cpu_ui(&mut self, ui: &mut Ui) -> bool {
        let manual = self.cfg.manual_mode();
        let name = if manual {
            self.cfg.label("cpu")
        } else {
            strip_vendor(&self.summary.cpu_short)
        };
        let fresh = self.sensor_state.fresh();
        let temp = if fresh { self.sensor_state.cpu_temp_c } else { None };
        let power = if fresh { self.sensor_state.cpu_power_w } else { None };
        let mut live = format!("{:.0}%", self.cpu);
        if let Some(value) = temp {
            live.push_str(&format!(" · {value:.0}°C"));
        }
        if let Some(value) = self.cpu_mhz {
            live.push_str(&tr_fmt!(" · {value:.0} MHz", " · {value:.0} МГц"));
        }
        if let Some(value) = power {
            live.push_str(&tr_fmt!(" · {value:.0} W", " · {value:.0} Вт"));
        }
        let mut show = self.cfg.show_cpu;
        let mut show_temp = self.cfg.show_cpu_temp;
        let mut show_mhz = self.cfg.show_cpu_mhz;
        let mut show_power = self.cfg.show_cpu_power;
        let mut color = self.cfg_color("cpu");
        let (action, chips) = theme::comp_card(
            ui,
            "CPU",
            &name,
            &live,
            &mut color,
            &mut show,
            |ui, color| {
                let mut changed = false;
                ui.horizontal_wrapped(|ui| {
                    ui.spacing_mut().item_spacing.x = 4.0;
                    changed |= theme::chip_color(ui, "°C", &mut show_temp, color);
                    changed |= theme::chip_color(ui, tr!("MHz", "МГц"), &mut show_mhz, color);
                    changed |= theme::chip_color(ui, tr!("W", "Вт"), &mut show_power, color);
                });
                changed
            },
        );
        let mut changed = false;
        if action.color_changed {
            let hex = format!("#{:02x}{:02x}{:02x}", color.r(), color.g(), color.b());
            self.cfg.set_component_color("cpu", &hex);
            self.cfg.unified_color = false;
            changed = true;
        }
        if action.toggled {
            self.cfg.show_cpu = show;
            changed = true;
        }
        if chips {
            self.cfg.show_cpu_temp = show_temp;
            self.cfg.show_cpu_mhz = show_mhz;
            self.cfg.show_cpu_power = show_power;
            changed = true;
        }
        changed
    }

    fn comp_gpu_ui(&mut self, ui: &mut Ui) -> bool {
        let manual = self.cfg.manual_mode();
        let name = if manual {
            self.cfg.label("gpu")
        } else {
            strip_vendor(&self.summary.gpu_main)
        };
        let fresh = self.sensor_state.fresh();
        let temp = if fresh { self.sensor_state.gpu_temp_c } else { None };
        let hotspot = if fresh {
            self.sensor_state.gpu_hotspot_c
        } else {
            None
        };
        let clock = if fresh {
            self.sensor_state.gpu_clock_mhz
        } else {
            None
        };
        let power = if fresh { self.sensor_state.gpu_power_w } else { None };
        let voltage = if fresh {
            self.sensor_state.gpu_voltage_v
        } else {
            None
        };
        let voltage_available = self.sensor_state.gpu_voltage_v.is_some();
        let mut live = self
            .gpu_usage
            .map(|value| format!("{value:.0}%"))
            .unwrap_or_else(|| tr!("n/a", "н/д").to_owned());
        if let Some(value) = temp {
            live.push_str(&format!(" · {value:.0}°C"));
        }
        if let Some(value) = hotspot {
            live.push_str(&format!(" · hotspot {value:.0}°C"));
        }
        if let Some(value) = clock {
            live.push_str(&tr_fmt!(" · {value:.0} MHz", " · {value:.0} МГц"));
        }
        if let Some(value) = power {
            live.push_str(&tr_fmt!(" · {value:.0} W", " · {value:.0} Вт"));
        }
        if let Some(value) = voltage {
            live.push_str(&tr_fmt!(" · {value:.2} V", " · {value:.2} В"));
        }
        let mut show = self.cfg.show_gpu;
        let mut show_temp = self.cfg.show_gpu_temp;
        let mut show_hotspot = self.cfg.show_gpu_hotspot;
        let mut show_mhz = self.cfg.show_gpu_mhz;
        let mut show_power = self.cfg.show_gpu_power;
        let mut show_voltage = self.cfg.show_gpu_voltage;
        let mut color = self.cfg_color("gpu");
        let (action, chips) = theme::comp_card(
            ui,
            "GPU",
            &name,
            &live,
            &mut color,
            &mut show,
            |ui, color| {
                let mut changed = false;
                ui.horizontal_wrapped(|ui| {
                    ui.spacing_mut().item_spacing.x = 4.0;
                    changed |= theme::chip_color(ui, "°C", &mut show_temp, color);
                    changed |= theme::chip_color(ui, "Hotspot", &mut show_hotspot, color);
                    changed |= theme::chip_color(ui, tr!("MHz", "МГц"), &mut show_mhz, color);
                    changed |= theme::chip_color(ui, tr!("W", "Вт"), &mut show_power, color);
                    changed |= theme::chip_color_available(
                        ui,
                        tr!("V", "В"),
                        &mut show_voltage,
                        color,
                        voltage_available,
                    );
                });
                changed
            },
        );
        let mut changed = false;
        if action.color_changed {
            let hex = format!("#{:02x}{:02x}{:02x}", color.r(), color.g(), color.b());
            self.cfg.set_component_color("gpu", &hex);
            self.cfg.unified_color = false;
            changed = true;
        }
        if action.toggled {
            self.cfg.show_gpu = show;
            changed = true;
        }
        if chips {
            self.cfg.show_gpu_temp = show_temp;
            self.cfg.show_gpu_hotspot = show_hotspot;
            self.cfg.show_gpu_mhz = show_mhz;
            self.cfg.show_gpu_power = show_power;
            self.cfg.show_gpu_voltage = show_voltage;
            changed = true;
        }
        changed
    }

    fn comp_ram_ui(&mut self, ui: &mut Ui) -> bool {
        let fresh = self.sensor_state.fresh();
        let total = self.system.total_memory() as f64 / 1024.0 / 1024.0 / 1024.0;
        let used = self.system.used_memory() as f64 / 1024.0 / 1024.0 / 1024.0;
        let live = if total > 0.0 {
            tr_fmt!("{:.0}% · {used:.1} / {total:.0} GB", "{:.0}% · {used:.1} / {total:.0} ГБ", self.ram)
        } else {
            format!("{:.0}%", self.ram)
        };
        let mut show = self.cfg.show_ram;
        let mut color = self.cfg_color("ram");
        let (action, _) = theme::comp_card(
            ui,
            "RAM",
            &self.summary.ram,
            &live,
            &mut color,
            &mut show,
            |ui, _color| {
                let _ = fresh;
                ui.label(
                    RichText::new(tr!("load and size · no sub-metrics", "загрузка и объём · без подметрик"))
                        .size(8.0)
                        .color(FAINT),
                );
                false
            },
        );
        let mut changed = false;
        if action.color_changed {
            let hex = format!("#{:02x}{:02x}{:02x}", color.r(), color.g(), color.b());
            self.cfg.set_component_color("ram", &hex);
            self.cfg.unified_color = false;
            changed = true;
        }
        if action.toggled {
            self.cfg.show_ram = show;
            changed = true;
        }
        changed
    }

    fn comp_vram_ui(&mut self, ui: &mut Ui) -> bool {
        let fresh = self.sensor_state.fresh();
        let used = if fresh {
            self.sensor_state.gpu_vram_used_mb
        } else {
            None
        };
        let total = if fresh {
            self.sensor_state.gpu_vram_total_mb
        } else {
            None
        };
        let temp = if fresh {
            self.sensor_state.gpu_vram_temp_c
        } else {
            None
        };
        let clock = if fresh {
            self.sensor_state.gpu_memory_clock_mhz
        } else {
            None
        };
        let temp_available = self.sensor_state.gpu_vram_temp_c.is_some();
        let clock_available = self.sensor_state.gpu_memory_clock_mhz.is_some();
        let mut live = match (used, total) {
            (Some(used), Some(total)) if total > 0.0 => tr_fmt!(
                "{:.0}% · {:.1} / {:.1} GB", "{:.0}% · {:.1} / {:.1} ГБ",
                used / total * 100.0,
                used / 1024.0,
                total / 1024.0
            ),
            (_, Some(total)) if total > 0.0 => tr_fmt!("{:.1} GB", "{:.1} ГБ", total / 1024.0),
            _ => tr!("n/a", "н/д").to_owned(),
        };
        if let Some(value) = temp {
            live.push_str(&format!(" · {value:.0}°C"));
        }
        if let Some(value) = clock {
            live.push_str(&tr_fmt!(" · {value:.0} MHz", " · {value:.0} МГц"));
        }
        let mut show = self.cfg.show_vram;
        let mut show_temp = self.cfg.show_vram_temp;
        let mut show_mhz = self.cfg.show_vram_mhz;
        let mut color = self.cfg_color("vram");
        let (action, chips) = theme::comp_card(
            ui,
            "VRAM",
            tr!("VRAM", "Видеопамять"),
            &live,
            &mut color,
            &mut show,
            |ui, color| {
                let mut changed = false;
                ui.horizontal_wrapped(|ui| {
                    ui.spacing_mut().item_spacing.x = 4.0;
                    changed |= theme::chip_color_available(
                        ui,
                        "°C",
                        &mut show_temp,
                        color,
                        temp_available,
                    );
                    changed |= theme::chip_color_available(
                        ui,
                        tr!("MHz", "МГц"),
                        &mut show_mhz,
                        color,
                        clock_available,
                    );
                });
                changed
            },
        );
        let mut changed = false;
        if action.color_changed {
            let hex = format!("#{:02x}{:02x}{:02x}", color.r(), color.g(), color.b());
            self.cfg.set_component_color("vram", &hex);
            self.cfg.unified_color = false;
            changed = true;
        }
        if action.toggled {
            self.cfg.show_vram = show;
            changed = true;
        }
        if chips {
            self.cfg.show_vram_temp = show_temp;
            self.cfg.show_vram_mhz = show_mhz;
            changed = true;
        }
        changed
    }

    fn page_graphs(&mut self, ui: &mut Ui) {
        ui.horizontal(|ui| {
            ui.vertical(|ui| {
                ui.label(
                    RichText::new(tr!("Live graphs", "Живые графики"))
                        .size(11.5)
                        .color(TEXT)
                        .family(theme::semibold_family()),
                );
                ui.label(
                    RichText::new(tr!("Load, temperature and frame history", "История загрузки, температур и кадров"))
                        .size(8.5)
                        .color(MUTED),
                );
            });
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                let selected = match self.graph_range {
                    GraphRange::Off => 0,
                    GraphRange::Min1 => 1,
                    GraphRange::Min5 => 2,
                    GraphRange::Min15 => 3,
                };
                if let Some(index) = theme::segmented(
                    ui,
                    "graph_range",
                    &[tr!("Off", "Выкл"), tr!("1 min", "1 мин"), tr!("5 min", "5 мин"), tr!("15 min", "15 мин")],
                    selected,
                ) {
                    let next = match index {
                        0 => GraphRange::Off,
                        2 => GraphRange::Min5,
                        3 => GraphRange::Min15,
                        _ => GraphRange::Min1,
                    };
                    if next != self.graph_range {
                        self.graph_range = next;
                        self.cfg.graph_range = next.key().to_owned();
                        if next == GraphRange::Off {
                            self.cfg.show_graph_logical = false;
                            self.cfg.show_graph_physical = false;
                            self.fps_history.clear();
                            self.frame_history.clear();
                            self.low1_history.clear();
                            self.low01_history.clear();
                            self.cpu_load_history.clear();
                            self.gpu_load_history.clear();
                            self.cpu_temp_history.clear();
                            self.gpu_temp_history.clear();
                            self.graph_logical.clear();
                            self.graph_physical.clear();
                            self.log_event(tr!("Live graphs are off", "Живые графики выключены"));
                        } else {
                            self.log_event(tr_fmt!("Graph range · {}", "Диапазон графиков · {}", next.label()));
                        }
                        self.mark_dirty();
                    }
                }
            });
        });
        ui.add_space(7.0);
        if self.graph_range == GraphRange::Off {
            theme::card(ui, |ui| {
                theme::card_head(
                    ui,
                    tr!("Live graphs are off", "Живые графики выключены"),
                    tr!("History is not collected; floating windows are closed", "История не собирается, плавающие окна закрыты"),
                );
                ui.add_space(8.0);
                ui.label(
                    RichText::new(
                        tr!("Choose “1 min”, “5 min” or “15 min” to enable graphs again.", "Выберите «1 мин», «5 мин» или «15 мин», чтобы снова включить графики."),
                    )
                    .size(9.5)
                    .color(MUTED),
                );
            });
            return;
        }
        theme::card(ui, |ui| {
            theme::card_head(
                ui,
                tr!("Graph windows", "Окна графиков"),
                tr!("Separate always-on-top windows", "Отдельные окна поверх всех приложений"),
            );
            ui.add_space(6.0);
            self.graphs_ui(ui);
        });

        let range = self.graph_range;
        let samples = range.samples();
        let fresh = self.sensor_state.fresh();
        let cpu_load = history_tail(&self.cpu_load_history, samples);
        let gpu_load = history_tail(&self.gpu_load_history, samples);
        let cpu_temp = if fresh {
            history_tail(&self.cpu_temp_history, samples)
        } else {
            Vec::new()
        };
        let gpu_temp = if fresh {
            history_tail(&self.gpu_temp_history, samples)
        } else {
            Vec::new()
        };
        let fps = history_tail(&self.fps_history, samples);
        let low1 = history_tail(&self.low1_history, samples);
        let cpu_color = self.cfg_color("cpu");
        let gpu_color = self.cfg_color("gpu");
        let active = self.capture_active && self.fps > 0.0;
        let range_label = tr_fmt!("scale {}", "шкала {}", range.label());

        ui.add_space(8.0);
        theme::graph_card(
            ui,
            tr!("CPU · load and temperature", "CPU · загрузка и температура"),
            &tr_fmt!(
                "{} · {} logical threads", "{} · {} логических потоков",
                strip_vendor(&self.summary.cpu_short),
                self.system.cpus().len()
            ),
            &format!("{:.0}", self.cpu),
            "%",
            theme::level_color(Some(self.cpu), self.sensor_state.cpu_temp_c, 255),
            &[
                theme::GraphSeries {
                    values: &cpu_load,
                    color: cpu_color,
                    dashed: false,
                    fill: true,
                },
                theme::GraphSeries {
                    values: &cpu_temp,
                    color: theme::accent(),
                    dashed: true,
                    fill: false,
                },
            ],
            100.0,
            "%",
            &[
                (cpu_color, tr!("Load", "Загрузка"), false),
                (theme::accent(), tr!("Temperature", "Температура"), true),
            ],
            &range_label,
            112.0,
        );

        ui.add_space(8.0);
        let gpu_max = self
            .gpu_usage
            .map(|value| value.max(30.0) * 1.35)
            .unwrap_or(100.0)
            .min(100.0);
        theme::graph_card(
            ui,
            tr!("GPU · load and temperature", "GPU · загрузка и температура"),
            &format!(
                "{} · {}",
                strip_vendor(&self.summary.gpu_main),
                tr!("video memory", "видеопамять")
            ),
            &self
                .gpu_usage
                .map(|value| format!("{value:.0}"))
                .unwrap_or_else(|| "—".to_owned()),
            "%",
            gpu_color,
            &[
                theme::GraphSeries {
                    values: &gpu_load,
                    color: gpu_color,
                    dashed: false,
                    fill: true,
                },
                theme::GraphSeries {
                    values: &gpu_temp,
                    color: theme::YELLOW,
                    dashed: true,
                    fill: false,
                },
            ],
            gpu_max.max(40.0),
            "%",
            &[
                (gpu_color, tr!("Load", "Загрузка"), false),
                (theme::YELLOW, tr!("Temperature", "Температура"), true),
            ],
            &range_label,
            112.0,
        );

        ui.add_space(8.0);
        let fps_max = fps
            .iter()
            .copied()
            .fold(0.0f32, f32::max)
            .max(60.0)
            * 1.12;
        theme::graph_card(
            ui,
            tr!("FPS · frames and 1% low", "FPS · кадры и 1% low"),
            if active {
                tr!("Current session · dominant application", "Текущая сессия · доминирующее приложение")
            } else {
                tr!("No active capture · session history", "Нет активного захвата · история сеанса")
            },
            &if active {
                format!("{:.0}", self.fps)
            } else {
                "—".to_owned()
            },
            "fps",
            theme::accent(),
            &[
                theme::GraphSeries {
                    values: &fps,
                    color: theme::accent(),
                    dashed: false,
                    fill: true,
                },
                theme::GraphSeries {
                    values: &low1,
                    color: theme::YELLOW,
                    dashed: true,
                    fill: false,
                },
            ],
            fps_max,
            "",
            &[
                (theme::accent(), "FPS", false),
                (theme::YELLOW, "1% low", true),
            ],
            &range_label,
            112.0,
        );
    }

    fn overlay_preview_ui(&mut self, ui: &mut Ui) {
        let opacity = self.cfg.opacity as f32 / 100.0;
        let style = self.overlay_style();
        let base = self.cfg.font_size as f32;
        let vis = self.cfg.overlay_visibility();
        let data = self.overlay_data(true);
        let available = (ui.available_width() - 26.0).max(40.0);
        let max_height = match style {
            OverlayStyle::Panel => 340.0,
            OverlayStyle::Compact => 210.0,
            OverlayStyle::Classic => 190.0,
        };
        let mut classic_layout = None;
        let width = ui.available_width();
        let height = match style {
            OverlayStyle::Classic => {
                let pad = overlay_pad(base);
                let lines = self.overlay_lines(base, 255, true);
                let natural = layout_overlay(ui, &lines, pad);
                let scale = (available / natural.width).min(max_height / natural.height).min(1.0);
                let (layout, draw_pad) = if scale < 0.995 {
                    let scaled = (base * scale).max(7.0);
                    let scaled_pad = overlay_pad(scaled);
                    let lines = self.overlay_lines(scaled, 255, true);
                    (layout_overlay(ui, &lines, scaled_pad), scaled_pad)
                } else {
                    (natural, pad)
                };
                let height = (layout.height + 28.0).clamp(150.0, max_height + 28.0);
                classic_layout = Some((layout, draw_pad));
                height
            }
            _ => {
                let natural = match style {
                    OverlayStyle::Panel => {
                        panel_geometry(ui.painter(), self.overlay_scale(), &data, &vis)
                            .size(self.overlay_scale())
                    }
                    _ => compact_geometry(ui.painter(), self.overlay_scale(), &data, &vis)
                        .size(self.overlay_scale()),
                };
                let fit = (available / natural.x)
                    .min(max_height / natural.y)
                    .min(1.0);
                (natural.y * fit + 28.0).clamp(120.0, max_height + 28.0)
            }
        };
        let (backdrop, _) = ui.allocate_exact_size(Vec2::new(width, height), Sense::hover());
        let painter = ui.painter().with_clip_rect(backdrop);
        if self.cfg.opacity == 0 {
            let cell = 14.0;
            let mut row = 0usize;
            let mut y = backdrop.top();
            while y < backdrop.bottom() {
                let mut col = 0usize;
                let mut x = backdrop.left();
                while x < backdrop.right() {
                    let color = if (row + col) % 2 == 0 {
                        Color32::from_rgb(0x16, 0x1c, 0x24)
                    } else {
                        Color32::from_rgb(0x1e, 0x25, 0x2f)
                    };
                    painter.rect_filled(
                        Rect::from_min_max(
                            egui::pos2(x, y),
                            egui::pos2(
                                (x + cell).min(backdrop.right()),
                                (y + cell).min(backdrop.bottom()),
                            ),
                        ),
                        CornerRadius::ZERO,
                        color,
                    );
                    x += cell;
                    col += 1;
                }
                y += cell;
                row += 1;
            }
            painter.text(
                backdrop.left_top() + Vec2::new(10.0, 8.0),
                Align2::LEFT_TOP,
                tr!("transparent background · 0%", "фон прозрачный · 0%"),
                FontId::new(8.0, FontFamily::Monospace),
                Color32::from_rgb(0x8c, 0x98, 0xa8),
            );
        } else {
            match self.preview_bg {
                PreviewBg::Game => {
                    painter.rect_filled(backdrop, CornerRadius::same(10), Color32::from_rgb(0x0e, 0x16, 0x1e));
                    painter.circle_filled(
                        backdrop.right_top() + Vec2::new(-52.0, 22.0),
                        95.0,
                        theme::with_alpha(theme::accent(), 16),
                    );
                    painter.circle_filled(
                        backdrop.left_bottom() + Vec2::new(36.0, -12.0),
                        90.0,
                        Color32::from_rgba_unmultiplied(0x3c, 0x7d, 0xff, 18),
                    );
                    painter.add(egui::Shape::convex_polygon(
                        vec![
                            backdrop.left_bottom() + Vec2::new(0.0, -34.0),
                            backdrop.right_bottom() + Vec2::new(0.0, -10.0),
                            backdrop.right_bottom(),
                            backdrop.left_bottom(),
                        ],
                        Color32::from_rgba_unmultiplied(0x0a, 0x0d, 0x11, 150),
                        Stroke::NONE,
                    ));
                }
                PreviewBg::Dark => {
                    painter.rect_filled(backdrop, CornerRadius::same(10), Color32::from_rgb(0x08, 0x0b, 0x0f));
                }
                PreviewBg::Light => {
                    painter.rect_filled(backdrop, CornerRadius::same(10), Color32::from_rgb(0xd3, 0xda, 0xe4));
                }
            }
            let grid = match self.preview_bg {
                PreviewBg::Light => Color32::from_rgba_unmultiplied(0x5c, 0x67, 0x78, 22),
                _ => Color32::from_white_alpha(4),
            };
            let grid_painter = ui.painter().with_clip_rect(backdrop.shrink(1.0));
            let mut x = backdrop.left() + 24.0;
            while x < backdrop.right() {
                grid_painter.line_segment(
                    [
                        egui::pos2(x, backdrop.top()),
                        egui::pos2(x, backdrop.bottom()),
                    ],
                    Stroke::new(1.0, grid),
                );
                x += 24.0;
            }
            let mut y = backdrop.top() + 24.0;
            while y < backdrop.bottom() {
                grid_painter.line_segment(
                    [
                        egui::pos2(backdrop.left(), y),
                        egui::pos2(backdrop.right(), y),
                    ],
                    Stroke::new(1.0, grid),
                );
                y += 24.0;
            }
        }
        painter.rect_stroke(
            backdrop,
            CornerRadius::same(10),
            Stroke::new(1.0, BORDER),
            egui::StrokeKind::Inside,
        );
        if !self.preview_show {
            painter.text(
                backdrop.center(),
                Align2::CENTER_CENTER,
                tr!("Overlay hidden", "Оверлей скрыт"),
                FontId::new(12.0, theme::semibold_family()),
                if matches!(self.preview_bg, PreviewBg::Light) {
                    Color32::from_rgb(0x55, 0x60, 0x70)
                } else {
                    MUTED
                },
            );
            painter.text(
                backdrop.center() + Vec2::new(0.0, 16.0),
                Align2::CENTER_CENTER,
                tr!("Enable Show to see the layout", "Включите «Показать», чтобы увидеть макет"),
                FontId::new(8.5, FontFamily::Proportional),
                FAINT,
            );
            return;
        }
        if style == OverlayStyle::Classic {
            if let Some((layout, draw_pad)) = &classic_layout {
                let origin = backdrop.left_top() + Vec2::new(13.0, 14.0);
                paint_overlay_layout(&painter, origin, layout, *draw_pad, opacity);
            }
        } else {
            let scale = self.overlay_scale();
            let natural = match style {
                OverlayStyle::Panel => {
                    panel_geometry(&painter, scale, &data, &vis).size(scale)
                }
                _ => compact_geometry(&painter, scale, &data, &vis).size(scale),
            };
            let fit = (available / natural.x)
                .min(max_height / natural.y)
                .min(1.0);
            let draw_scale = scale * fit;
            if style == OverlayStyle::Panel {
                let geometry = panel_geometry(&painter, draw_scale, &data, &vis);
                let size = geometry.size(draw_scale);
                let origin = egui::pos2(
                    backdrop.center().x - size.x / 2.0,
                    backdrop.center().y - size.y / 2.0,
                );
                paint_panel_overlay(
                    &painter,
                    origin,
                    draw_scale,
                    &data,
                    opacity,
                    &self.frame_history,
                    true,
                    &vis,
                    &geometry,
                );
            } else {
                let geometry = compact_geometry(&painter, draw_scale, &data, &vis);
                let size = geometry.size(draw_scale);
                let origin = egui::pos2(
                    backdrop.center().x - size.x / 2.0,
                    backdrop.center().y - size.y / 2.0,
                );
                paint_compact_overlay(
                    &painter,
                    origin,
                    draw_scale,
                    &data,
                    opacity,
                    &self.frame_history,
                    true,
                    &vis,
                    &geometry,
                );
            }
        }
        painter.text(
            backdrop.right_bottom() + Vec2::new(-9.0, -6.0),
            Align2::RIGHT_BOTTOM,
            tr!("preview · no game", "предпросмотр · без игры"),
            FontId::new(7.5, FontFamily::Proportional),
            if matches!(self.preview_bg, PreviewBg::Light) {
                Color32::from_rgb(0x6d, 0x78, 0x88)
            } else {
                FAINT
            },
        );
    }

    fn low_color(low: f64, fps: f64, active: bool) -> Color32 {
        if !active || low <= 0.0 || fps <= 0.0 {
            MUTED
        } else {
            let ratio = low / fps;
            if ratio >= 0.8 {
                theme::GREEN
            } else if ratio >= 0.6 {
                theme::YELLOW
            } else {
                RED
            }
        }
    }

    fn low01_color(low: f64, fps: f64, active: bool) -> Color32 {
        if !active || low <= 0.0 || fps <= 0.0 {
            MUTED
        } else {
            let ratio = low / fps;
            if ratio >= 0.6 {
                theme::GREEN
            } else if ratio >= 0.4 {
                theme::YELLOW
            } else {
                RED
            }
        }
    }

    fn capture_elapsed(&self) -> String {
        self.capture_started_at
            .map(|at| format_elapsed(at.elapsed()))
            .unwrap_or_else(|| "00:00:00".to_owned())
    }

    fn tokens_modal(&mut self, ctx: &egui::Context) {
        let mut close = false;
        egui::Modal::new(egui::Id::new("tokens_modal"))
            .frame(
                Frame::NONE
                    .fill(theme::CARD3)
                    .stroke(Stroke::new(1.0, BORDER))
                    .corner_radius(CornerRadius::same(14))
                    .inner_margin(Margin::same(16)),
            )
            .show(ctx, |ui| {
                ui.set_width(320.0);
                ui.horizontal(|ui| {
                    ui.vertical(|ui| {
                        ui.label(
                            RichText::new(tr!("Design tokens", "Токены дизайна"))
                                .size(12.0)
                                .color(TEXT)
                                .family(theme::semibold_family()),
                        );
                        ui.label(
                            RichText::new(format!("FPS Overlay Deteil · v{VERSION}"))
                                .size(8.5)
                                .color(FAINT),
                        );
                    });
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        if icon_button(ui, theme::Icon::Close, 26.0) {
                            close = true;
                        }
                    });
                });
                ui.add_space(10.0);
                token_section(ui, tr!("SURFACES", "ПОВЕРХНОСТИ"));
                token_row(ui, theme::BG, tr!("Window background", "Фон окна"), "#090c10");
                token_row(ui, theme::SIDEBAR, tr!("Sidebar", "Сайдбар"), "#0d1116");
                token_row(ui, theme::CARD, tr!("Card", "Карточка"), "#13181f");
                token_row(ui, theme::CARD2, tr!("Surface 2", "Поверхность 2"), "#181e27");
                token_row(ui, theme::BORDER, tr!("Border", "Рамка"), "#232b36");
                ui.add_space(6.0);
                token_section(ui, tr!("ACCENT AND COMPONENTS", "АКЦЕНТ И КОМПОНЕНТЫ"));
                token_row(ui, theme::accent(), tr!("Accent", "Акцент"), &self.cfg.color);
                token_row(ui, self.cfg_color("cpu"), "CPU", &self.cfg.color_hex("cpu"));
                token_row(ui, self.cfg_color("gpu"), "GPU", &self.cfg.color_hex("gpu"));
                token_row(ui, self.cfg_color("ram"), "RAM", &self.cfg.color_hex("ram"));
                token_row(ui, self.cfg_color("vram"), "VRAM", &self.cfg.color_hex("vram"));
                ui.add_space(6.0);
                token_section(ui, tr!("TYPOGRAPHY", "ТИПОГРАФИКА"));
                ui.horizontal(|ui| {
                    ui.label(RichText::new("Segoe UI").size(11.0).color(TEXT));
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        ui.label(RichText::new("12 px · body").size(8.0).color(FAINT));
                    });
                });
                ui.horizontal(|ui| {
                    ui.label(
                        RichText::new("Segoe UI Semibold")
                            .size(10.0)
                            .color(TEXT)
                            .family(theme::semibold_family()),
                    );
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        ui.label(RichText::new("11.5 px · titles").size(8.0).color(FAINT));
                    });
                });
                ui.horizontal(|ui| {
                    ui.label(
                        RichText::new("Consolas")
                            .size(10.0)
                            .color(TEXT)
                            .family(FontFamily::Monospace),
                    );
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        ui.label(RichText::new("10 px · numbers").size(8.0).color(FAINT));
                    });
                });
            });
        if close {
            self.tokens_open = false;
        }
    }

    fn sync_label_drafts(&mut self) {
        for key in LABEL_KEYS {
            let value = self
                .cfg
                .manual_labels
                .get(key)
                .cloned()
                .unwrap_or_else(|| default_label(key).to_owned());
            self.label_drafts.insert((*key).to_owned(), value);
        }
        self.label_errors.clear();
    }

    fn labels_ui(&mut self, ui: &mut Ui, _ctx: &egui::Context) {
        let manual = self.cfg.manual_mode();
        ui.horizontal(|ui| {
            let auto_fill = if manual {
                CARD2
            } else {
                theme::accent()
            };
            let manual_fill = if manual {
                theme::accent()
            } else {
                CARD2
            };
            let width = (ui.available_width() - 6.0) / 2.0;
            if ui
                .add_sized(
                    Vec2::new(width, 28.0),
                    Button::new(RichText::new(tr!("Automatic", "Автоматически")).size(11.0))
                        .fill(auto_fill)
                        .stroke(Stroke::NONE),
                )
                .clicked()
                && manual
            {
                self.cfg.overlay_mode = "auto".to_owned();
                self.mark_dirty();
                self.overlay_size_sent = None;
            }
            if ui
                .add_sized(
                    Vec2::new(width, 28.0),
                    Button::new(RichText::new(tr!("Manual", "Вручную")).size(11.0))
                        .fill(manual_fill)
                        .stroke(Stroke::NONE),
                )
                .clicked()
                && !manual
            {
                self.cfg.overlay_mode = "manual".to_owned();
                self.cfg.fill_manual_labels();
                self.sync_label_drafts();
                self.mark_dirty();
                self.overlay_size_sent = None;
            }
        });
        ui.add_space(4.0);
        ui.label(
            RichText::new(if manual {
                tr!("Change part names. Live values remain.", "Измените названия деталей. Живые значения останутся.")
            } else {
                tr!("Names are taken from the system automatically.", "Названия берутся из системы автоматически.")
            })
            .size(9.5)
            .color(MUTED),
        );
        ui.add_space(4.0);

        for (index, key) in LABEL_KEYS.iter().enumerate() {
            let key = (*key).to_owned();
            let title = default_label(&key);
            let hint = label_hints()[index];
            let mut draft = self
                .label_drafts
                .get(&key)
                .cloned()
                .unwrap_or_else(|| title.to_owned());
            let mut changed = false;
            ui.horizontal(|ui| {
                ui.add_sized(
                    Vec2::new(70.0, 18.0),
                    Label::new(
                        RichText::new(title)
                            .size(10.0)
                            .color(theme::accent())
                            .family(theme::semibold_family()),
                    ),
                );
                let enabled = self.cfg.manual_mode();
                ui.add_enabled_ui(enabled, |ui| {
                    let edit = TextEdit::singleline(&mut draft)
                        .hint_text(title)
                        .margin(Vec2::new(7.0, 3.0));
                    changed = ui
                        .add_sized(Vec2::new(ui.available_width(), 25.0), edit)
                        .changed();
                });
            });
            if changed {
                match validate_label(&draft) {
                    Ok(value) => {
                        self.cfg.manual_labels.insert(key.clone(), value);
                        self.label_errors.remove(&key);
                        self.mark_dirty();
                        self.overlay_size_sent = None;
                    }
                    Err(error) => {
                        self.label_errors.insert(key.clone(), error);
                    }
                }
            }
            self.label_drafts.insert(key.clone(), draft);
            if let Some(error) = self.label_errors.get(&key) {
                ui.label(RichText::new(tr_fmt!("Error: {error}", "Ошибка: {error}")).size(9.0).color(RED));
            } else {
                ui.label(RichText::new(hint).size(9.0).color(FAINT));
            }
        }
    }

    fn graphs_ui(&mut self, ui: &mut Ui) {
        let mut logical = self.cfg.show_graph_logical;
        let mut physical = self.cfg.show_graph_physical;
        ui.columns(2, |columns| {
            let mut logical_now = logical;
            if theme::toggle(&mut columns[0], &mut logical_now, tr!("16 logical", "16 логических")) {
                logical = logical_now;
            }
            let mut physical_now = physical;
            if theme::toggle(&mut columns[1], &mut physical_now, tr!("8 physical", "8 физических")) {
                physical = physical_now;
            }
        });
        if logical != self.cfg.show_graph_logical {
            self.cfg.show_graph_logical = logical;
            if logical {
                self.graph_position_frames[0] = 5;
            }
            self.mark_dirty();
        }
        if physical != self.cfg.show_graph_physical {
            self.cfg.show_graph_physical = physical;
            if physical {
                self.graph_position_frames[1] = 5;
            }
            self.mark_dirty();
        }
        ui.add_space(4.0);
        ui.label(
            RichText::new(tr!("Windows are always on top, draggable and resizable from the corner", "Окна всегда сверху, перетаскиваются и меняют размер углом"))
                .size(9.5)
                .color(MUTED),
        );
    }

    fn position_ui(&mut self, ui: &mut Ui, ctx: &egui::Context) {
        ui.columns(2, |columns| {
            let move_button = if self.move_mode {
                Button::new(
                    RichText::new(tr!("✓  Done", "✓  Готово"))
                        .size(11.0)
                        .color(Color32::WHITE)
                        .family(theme::semibold_family()),
                )
                .fill(theme::accent())
                .stroke(Stroke::NONE)
            } else {
                Button::new(RichText::new(tr!("Move", "Переместить")).size(11.0))
                    .fill(CARD2)
                    .stroke(Stroke::new(1.0, BORDER))
            };
            let width = columns[0].available_width();
            if columns[0]
                .add_sized(Vec2::new(width, 30.0), move_button)
                .clicked()
            {
                self.toggle_move_mode();
            }
            let width = columns[1].available_width();
            if columns[1]
                .add_sized(
                    Vec2::new(width, 30.0),
                    Button::new(RichText::new(tr!("Reset position", "Сброс позиции")).size(11.0))
                        .fill(CARD2)
                        .stroke(Stroke::new(1.0, BORDER)),
                )
                .clicked()
            {
                self.reset_position(ctx);
            }
        });
        ui.add_space(4.0);
        ui.label(
            RichText::new(
                tr!("Ctrl+Alt+F — show/hide  ·  Ctrl+Alt+M — move  ·  Ctrl+Alt+V — VRAM", "Ctrl+Alt+F — показать/скрыть  ·  Ctrl+Alt+M — перемещение  ·  Ctrl+Alt+V — Видеопамять"),
            )
            .size(9.5)
            .color(MUTED),
        );
    }

    #[allow(deprecated)]
    fn show_setup(&mut self, ctx: &egui::Context) {
        if !self.setup_open {
            return;
        }
        let mut close = false;
        let rows = self.setup_rows.clone();
        let copied = self
            .setup_copied_at
            .map(|at| at.elapsed() < Duration::from_millis(1800))
            .unwrap_or(false);
        let copy_text = self.setup_copy_text();

        egui::Modal::new(egui::Id::new("setup_modal"))
            .frame(
                Frame::NONE
                    .fill(BG)
                    .stroke(Stroke::new(1.0, BORDER))
                    .corner_radius(CornerRadius::same(14))
                    .inner_margin(Margin::same(18)),
            )
            .show(ctx, |ui| {
                ui.set_width(430.0);
                ui.label(
                    RichText::new(tr!("MY SETUP", "МОЙ СЕТАП"))
                        .size(18.0)
                        .color(TEXT)
                        .family(theme::semibold_family()),
                );
                ui.label(
                    RichText::new(tr!("Specifications of this computer", "Характеристики этого компьютера"))
                        .size(10.5)
                        .color(MUTED),
                );
                ui.add_space(10.0);
                for (title, value) in &rows {
                    Frame::NONE
                        .fill(CARD)
                        .corner_radius(CornerRadius::same(9))
                        .inner_margin(Margin::symmetric(12, 9))
                        .show(ui, |ui| {
                            ui.set_width(ui.available_width());
                            ui.label(
                                RichText::new(title.to_uppercase())
                                    .size(9.0)
                                    .color(theme::accent())
                                    .family(theme::semibold_family()),
                            );
                            ui.add(Label::new(RichText::new(value).size(12.0).color(TEXT)).wrap());
                        });
                    ui.add_space(6.0);
                }
                ui.add_space(8.0);
                ui.columns(2, |columns| {
                    let width = columns[0].available_width();
                    let copy_label = if copied {
                        tr!("Copied ✓", "Скопировано ✓")
                    } else {
                        tr!("Copy to clipboard", "Скопировать в буфер")
                    };
                    if columns[0]
                        .add_sized(
                            Vec2::new(width, 34.0),
                            Button::new(RichText::new(copy_label).size(12.0).color(Color32::WHITE))
                                .fill(theme::accent())
                                .stroke(Stroke::NONE),
                        )
                        .clicked()
                    {
                        ctx.copy_text(copy_text.clone());
                        self.setup_copied_at = Some(Instant::now());
                    }
                    let width = columns[1].available_width();
                    if columns[1]
                        .add_sized(
                            Vec2::new(width, 34.0),
                            Button::new(RichText::new(tr!("Close", "Закрыть")).size(12.0))
                                .fill(CARD2)
                                .stroke(Stroke::new(1.0, BORDER)),
                        )
                        .clicked()
                    {
                        close = true;
                    }
                });
            });

        if ctx.input(|i| i.key_pressed(Key::Escape)) {
            close = true;
        }
        if close {
            self.setup_open = false;
        }
    }

    #[allow(deprecated)]
    fn show_dialog(&mut self, ctx: &egui::Context) {
        let Some(dialog) = &self.dialog else {
            return;
        };
        let title = dialog.title.clone();
        let text = dialog.text.clone();
        let action = dialog.action.clone();
        let confirm = action.is_some();
        let kill = matches!(action, Some(DialogAction::KillProcess { .. }));
        let mut close = false;
        let mut confirmed = false;
        egui::Modal::new(egui::Id::new("dialog_modal"))
            .frame(
                Frame::NONE
                    .fill(BG)
                    .stroke(Stroke::new(1.0, BORDER))
                    .corner_radius(CornerRadius::same(14))
                    .inner_margin(Margin::same(18)),
            )
            .show(ctx, |ui| {
                ui.set_width(360.0);
                ui.label(
                    RichText::new(title)
                        .size(16.0)
                        .color(TEXT)
                        .family(theme::semibold_family()),
                );
                ui.add_space(6.0);
                ui.add(Label::new(RichText::new(text).size(12.5).color(MUTED)).wrap());
                ui.add_space(12.0);
                if confirm {
                    ui.horizontal(|ui| {
                        let width = (ui.available_width() - 8.0) / 2.0;
                        if ui
                            .add_sized(
                                Vec2::new(width, 32.0),
                                Button::new(RichText::new(tr!("Yes", "Да")).color(Color32::WHITE))
                                    .fill(if kill { RED } else { theme::accent() })
                                    .stroke(Stroke::NONE),
                            )
                            .clicked()
                        {
                            confirmed = true;
                            close = true;
                        }
                        if ui
                            .add_sized(
                                Vec2::new(width, 32.0),
                                Button::new(RichText::new(tr!("No", "Нет")).color(TEXT))
                                    .fill(CARD2)
                                    .stroke(Stroke::new(1.0, BORDER)),
                            )
                            .clicked()
                        {
                            close = true;
                        }
                    });
                } else {
                    ui.vertical_centered(|ui| {
                        if ui
                            .add_sized(
                                Vec2::new(120.0, 32.0),
                                Button::new(RichText::new("OK").color(Color32::WHITE))
                                    .fill(theme::accent())
                                    .stroke(Stroke::NONE),
                            )
                            .clicked()
                        {
                            close = true;
                        }
                    });
                }
            });
        if close || ctx.input(|i| i.key_pressed(Key::Escape)) {
            self.dialog = None;
            if confirmed {
                if let Some(action) = action {
                    self.run_dialog_action(action);
                }
            }
        }
    }

    fn show_overlay(&mut self, ctx: &egui::Context) {
        let visible = self.overlay_visible();
        if !visible {
            if self.overlay_visible_last {
                self.save_overlay_position();
            }
            self.overlay_visible_last = false;
            self.overlay_just_shown = false;
            self.overlay_position_frames = 0;
            return;
        }

        if !self.overlay_visible_last {
            self.overlay_just_shown = true;
            self.overlay_size_sent = None;
        }
        if self.overlay_just_shown {
            self.overlay_pos = Some(egui::pos2(app_x(&self.cfg), app_y(&self.cfg)));
            self.overlay_position_frames = 5;
        }
        let estimate = self.estimate_overlay_size();
        let desired_pos = if self.move_mode {
            self.overlay_pos
                .unwrap_or_else(|| egui::pos2(app_x(&self.cfg), app_y(&self.cfg)))
        } else {
            egui::pos2(self.cfg.x.max(0) as f32, self.cfg.y.max(0) as f32)
        };
        let mut builder = ViewportBuilder::default()
            .with_title(APP_NAME)
            .with_decorations(false)
            .with_resizable(false)
            .with_transparent(true)
            .with_always_on_top()
            .with_taskbar(false)
            .with_mouse_passthrough(!self.move_mode)
            .with_position(desired_pos);
        if self.overlay_just_shown {
            builder = builder.with_inner_size(estimate);
        }

        let just_shown = self.overlay_just_shown;
        ctx.show_viewport_immediate(overlay_viewport_id(), builder, |ui, _class| {
            self.overlay_ui(ui);
        });

        if just_shown {
            // Remove the 1px system strip right after the window is created.
            sysinfo_win::strip_overlay_window_frames();
        }
        if self.last_overlay_raise.elapsed() >= Duration::from_secs(2) {
            self.last_overlay_raise = Instant::now();
            ctx.send_viewport_cmd_to(
                overlay_viewport_id(),
                ViewportCommand::WindowLevel(egui::WindowLevel::AlwaysOnTop),
            );
            sysinfo_win::strip_overlay_window_frames();
        }
        self.overlay_just_shown = false;
        self.overlay_visible_last = true;
    }

    fn overlay_ui(&mut self, ui: &mut Ui) {
        if self.overlay_position_frames > 0 && !self.move_mode {
            let pos = egui::pos2(self.cfg.x.max(0) as f32, self.cfg.y.max(0) as f32);
            ui.ctx()
                .send_viewport_cmd(ViewportCommand::OuterPosition(pos));
            self.overlay_pos = Some(pos);
            self.overlay_position_frames -= 1;
        }
        if let Some(rect) = ui.ctx().input(|i| i.viewport().outer_rect) {
            self.overlay_pos = Some(rect.min);
            if self.move_mode {
                let x = rect.min.x.round() as i32;
                let y = rect.min.y.round() as i32;
                if self.cfg.x != x || self.cfg.y != y {
                    self.cfg.x = x;
                    self.cfg.y = y;
                    self.mark_dirty();
                }
            }
        }

        let opacity = self.cfg.opacity as f32 / 100.0;
        let font_size = self.cfg.font_size as f32;
        let style = self.overlay_style();
        let origin = ui.max_rect().min;
        let scale = self.overlay_scale();
        let data = self.overlay_data(false);
        let vis = self.cfg.overlay_visibility();
        let extra = self.overlay_extra_height(style);
        let notice_height = if style != OverlayStyle::Classic && data.notice.is_some() {
            27.0 * scale
        } else {
            0.0
        };
        let content_origin = origin + Vec2::new(0.0, notice_height);
        let mut classic_layout = None;
        let mut panel_geo = None;
        let mut compact_geo = None;
        let desired = match style {
            OverlayStyle::Classic => {
                let pad = overlay_pad(font_size);
                let lines = self.overlay_lines(font_size, 255, false);
                let layout = layout_overlay(ui, &lines, pad);
                let size = Vec2::new(layout.width, layout.height);
                classic_layout = Some((layout, pad));
                size
            }
            OverlayStyle::Panel => {
                let geometry = panel_geometry(ui.painter(), scale, &data, &vis);
                let mut size = geometry.size(scale);
                size.y += extra;
                panel_geo = Some(geometry);
                size
            }
            OverlayStyle::Compact => {
                let geometry = compact_geometry(ui.painter(), scale, &data, &vis);
                let mut size = geometry.size(scale);
                size.y += extra;
                compact_geo = Some(geometry);
                size
            }
        };
        let desired_changed = self
            .overlay_size_sent
            .map(|sent| (sent - desired).length() > 0.25)
            .unwrap_or(true);
        if desired_changed {
            self.overlay_resize_tries = 0;
        }
        let actual = ui
            .ctx()
            .input(|i| i.viewport().inner_rect.map(|rect| rect.size()));
        let size_mismatch = actual
            .map(|size| (size - desired).length() > 1.0)
            .unwrap_or(false);
        if desired_changed || (size_mismatch && self.overlay_resize_tries < 4) {
            if size_mismatch {
                self.overlay_resize_tries = self.overlay_resize_tries.saturating_add(1);
            }
            ui.ctx()
                .send_viewport_cmd(ViewportCommand::InnerSize(desired));
            self.overlay_size_sent = Some(desired);
        }

        if style == OverlayStyle::Classic {
            if let Some((layout, pad)) = &classic_layout {
                paint_overlay_layout(ui.painter(), origin, layout, *pad, opacity);
            }
        } else {
            let painter = ui.painter();
            let panel_height = panel_geo
                .as_ref()
                .map(|geometry| geometry.height * scale)
                .unwrap_or(0.0);
            let compact_height = compact_geo
                .as_ref()
                .map(|geometry| geometry.height * scale)
                .unwrap_or(0.0);
            let base_height = if style == OverlayStyle::Panel {
                panel_height
            } else {
                compact_height
            };
            if style == OverlayStyle::Panel {
                if let Some(geometry) = &panel_geo {
                    paint_panel_overlay(
                        painter,
                        content_origin,
                        scale,
                        &data,
                        opacity,
                        &self.frame_history,
                        self.demo_force,
                        &vis,
                        geometry,
                    );
                }
            } else if let Some(geometry) = &compact_geo {
                paint_compact_overlay(
                    painter,
                    content_origin,
                    scale,
                    &data,
                    opacity,
                    &self.frame_history,
                    self.demo_force,
                    &vis,
                    geometry,
                );
            }
            if let Some(text) = &data.notice {
                paint_overlay_notice(painter, origin, scale, text, opacity);
            }
            if let Some(text) = &data.watch_line {
                paint_overlay_watch_line(
                    painter,
                    egui::pos2(
                        origin.x + 8.0 * scale,
                        origin.y + notice_height + base_height + 3.0 * scale,
                    ),
                    scale,
                    text,
                    style_alpha(opacity),
                );
            }
        }

        // Click on the VRAM row (the window is not click-through in move mode).
        let watch_rect = data.watch_line.as_ref().and_then(|text| match style {
            OverlayStyle::Classic => classic_layout.as_ref().map(|(layout, pad)| {
                let mut y = origin.y + *pad;
                let mut top = y;
                for (index, line) in layout.lines.iter().enumerate() {
                    if index > 0 {
                        y += line.gap_before;
                    }
                    top = y;
                    y += line.height;
                }
                Rect::from_min_max(
                    egui::pos2(origin.x + *pad, top),
                    egui::pos2(origin.x + layout.width - *pad, y),
                )
            }),
            _ => {
                let font = FontId::new((10.0 * scale).max(6.5), FontFamily::Monospace);
                let galley = ui.painter().layout_no_wrap(
                    text.clone(),
                    font,
                    Color32::WHITE,
                );
                let pad = Vec2::new(7.0 * scale, 3.0 * scale);
                let base_height = if style == OverlayStyle::Panel {
                    panel_geo
                        .as_ref()
                        .map(|geometry| geometry.height * scale)
                        .unwrap_or(0.0)
                } else {
                    compact_geo
                        .as_ref()
                        .map(|geometry| geometry.height * scale)
                        .unwrap_or(0.0)
                };
                Some(Rect::from_min_size(
                    egui::pos2(
                        origin.x + 8.0 * scale,
                        origin.y + notice_height + base_height + 3.0 * scale,
                    ),
                    galley.size() + pad * 2.0,
                ))
            }
        });

        let response = ui.interact(
            ui.max_rect(),
            ui.scope_id().with("overlay_drag_area"),
            Sense::click_and_drag(),
        );
        if self.move_mode {
            if let Some(rect) = watch_rect {
                let watch_response = ui.interact(
                    rect,
                    ui.scope_id().with("overlay_vram_open"),
                    Sense::click(),
                );
                if watch_response.hovered() {
                    ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
                }
                if watch_response.clicked() {
                    self.page = Page::Vram;
                    self.vram_request = true;
                    ui.ctx().send_viewport_cmd_to(
                        ViewportId::ROOT,
                        ViewportCommand::Focus,
                    );
                }
            }
            if response.dragged() {
                ui.ctx().set_cursor_icon(egui::CursorIcon::Grabbing);
            } else if response.hovered() && watch_rect.map(|rect| !ui.rect_contains_pointer(rect)).unwrap_or(true) {
                ui.ctx().set_cursor_icon(egui::CursorIcon::Grab);
            }
            if response.drag_started() {
                ui.ctx().send_viewport_cmd(ViewportCommand::StartDrag);
            }
            if response.drag_stopped() {
                self.save_overlay_position();
            }
        }
    }

    fn graph_index(kind: GraphKind) -> usize {
        match kind {
            GraphKind::Logical => 0,
            GraphKind::Physical => 1,
        }
    }

    fn graph_cfg(&self, kind: GraphKind) -> &GraphWindowConfig {
        match kind {
            GraphKind::Logical => &self.cfg.graph_logical,
            GraphKind::Physical => &self.cfg.graph_physical,
        }
    }

    fn graph_cfg_mut(&mut self, kind: GraphKind) -> &mut GraphWindowConfig {
        match kind {
            GraphKind::Logical => &mut self.cfg.graph_logical,
            GraphKind::Physical => &mut self.cfg.graph_physical,
        }
    }

    fn graph_viewport_id(kind: GraphKind) -> ViewportId {
        match kind {
            GraphKind::Logical => ViewportId::from_hash_of("fod_graph_logical"),
            GraphKind::Physical => ViewportId::from_hash_of("fod_graph_physical"),
        }
    }

    fn show_graph(&mut self, ctx: &egui::Context, kind: GraphKind) {
        let config = *self.graph_cfg(kind);
        let core_count = match kind {
            GraphKind::Logical => self
                .graph_logical
                .back()
                .map(|sample| sample.len())
                .unwrap_or_else(|| self.system.cpus().len()),
            GraphKind::Physical => self
                .graph_physical
                .back()
                .map(|sample| sample.len())
                .unwrap_or_else(|| sensors::physical_core_groups().len().max(1)),
        };
        let title = format!("{APP_NAME} CPU {core_count}");
        let builder = ViewportBuilder::default()
            .with_title(title)
            .with_decorations(false)
            .with_resizable(false)
            .with_transparent(true)
            .with_always_on_top()
            .with_taskbar(false)
            .with_position(egui::pos2(config.x as f32, config.y as f32))
            .with_inner_size(Vec2::new(config.width as f32, config.height as f32));
        ctx.show_viewport_immediate(Self::graph_viewport_id(kind), builder, |ui, _class| {
            self.graph_ui(ui, kind);
        });
    }

    fn graph_ui(&mut self, ui: &mut Ui, kind: GraphKind) {
        let index = Self::graph_index(kind);
        if let Some(rect) = ui.ctx().input(|i| i.viewport().outer_rect) {
            let graph = self.graph_cfg_mut(kind);
            let x = rect.min.x.round() as i32;
            let y = rect.min.y.round() as i32;
            if graph.x != x || graph.y != y {
                graph.x = x;
                graph.y = y;
                self.mark_dirty();
            }
        }
        if self.graph_position_frames[index] > 0 {
            let graph = self.graph_cfg(kind);
            let pos = egui::pos2(graph.x.max(0) as f32, graph.y.max(0) as f32);
            ui.ctx()
                .send_viewport_cmd(ViewportCommand::OuterPosition(pos));
            self.graph_position_frames[index] -= 1;
        }

        let history: Vec<Vec<f32>> = match kind {
            GraphKind::Logical => self.graph_logical.clone().into(),
            GraphKind::Physical => self.graph_physical.clone().into(),
        };
        let last_sample = history.last().cloned().unwrap_or_default();
        let core_count = last_sample.len();
        let mut sorted_cores: Vec<usize> = (0..core_count).collect();
        sorted_cores.sort_by(|a, b| {
            let va = last_sample.get(*a).copied().unwrap_or(0.0);
            let vb = last_sample.get(*b).copied().unwrap_or(0.0);
            vb.partial_cmp(&va)
                .unwrap_or(std::cmp::Ordering::Equal)
                .then_with(|| a.cmp(b))
        });
        let title = match kind {
            GraphKind::Logical => format!("CPU {core_count} logical"),
            GraphKind::Physical => format!("CPU {core_count} physical"),
        };
        egui::CentralPanel::default()
            .frame(
                Frame::NONE
                    .fill(BG)
                    .stroke(Stroke::new(1.0, BORDER))
                    .corner_radius(CornerRadius::same(10))
                    .inner_margin(Margin::symmetric(8, 6)),
            )
            .show(ui, |ui| {
                let content = ui.available_rect_before_wrap();
                let bar = Rect::from_min_size(content.min, Vec2::new(content.width(), 20.0));
                let painter = ui.painter();
                painter.text(
                    bar.left_center(),
                    Align2::LEFT_CENTER,
                    title,
                    FontId::new(10.5, theme::semibold_family()),
                    TEXT,
                );
                let close_rect = Rect::from_min_size(
                    egui::pos2(bar.right() - 15.0, bar.top() + 2.0),
                    Vec2::new(14.0, 14.0),
                );
                painter.text(
                    close_rect.center(),
                    Align2::CENTER_CENTER,
                    "X",
                    FontId::new(9.0, FontFamily::Proportional),
                    MUTED,
                );
                let close =
                    ui.interact(close_rect, ui.scope_id().with("graph_close"), Sense::click());
                if close.clicked() {
                    match kind {
                        GraphKind::Logical => self.cfg.show_graph_logical = false,
                        GraphKind::Physical => self.cfg.show_graph_physical = false,
                    }
                    self.mark_dirty();
                }
                let drag = ui.interact(bar, ui.scope_id().with("graph_drag"), Sense::drag());
                if drag.drag_started() {
                    ui.ctx().send_viewport_cmd(ViewportCommand::StartDrag);
                }

                ui.add_space(22.0);
                let area = ui.available_rect_before_wrap();
                let rows_rect = Rect::from_min_max(
                    area.min,
                    egui::pos2(area.right(), area.bottom() - 12.0),
                );
                let painter = ui.painter();
                let row_height = rows_rect.height() / core_count.max(1) as f32;
                let number_w = 26.0;
                let value_w = 42.0;
                let strip_left = rows_rect.left() + number_w;
                let strip_right = (rows_rect.right() - value_w).max(strip_left + 10.0);
                let samples = history.len();

                for (position, &core) in sorted_cores.iter().enumerate() {
                    let value = last_sample.get(core).copied().unwrap_or(0.0);
                    let core_color = theme::core_color(core, core_count);
                    let load_color = theme::level_color(Some(value), None, 255);
                    let row_top = rows_rect.top() + position as f32 * row_height;
                    let row_rect = Rect::from_min_max(
                        egui::pos2(rows_rect.left(), row_top),
                        egui::pos2(rows_rect.right(), row_top + row_height),
                    );
                    if position % 2 == 1 {
                        painter.rect_filled(
                            row_rect,
                            egui::CornerRadius::same(0),
                            Color32::from_white_alpha(6),
                        );
                    }
                    painter.circle_filled(
                        egui::pos2(rows_rect.left() + 5.0, row_rect.center().y),
                        2.5,
                        core_color,
                    );
                    painter.text(
                        egui::pos2(rows_rect.left() + 11.0, row_rect.center().y),
                        Align2::LEFT_CENTER,
                        format!("{:>2}", core),
                        FontId::new(8.5, FontFamily::Monospace),
                        core_color,
                    );

                    let wave_height = (row_height - 2.0).max(2.0);
                    if samples > 1 {
                        let mut points = Vec::with_capacity(samples + 2);
                        points.push(egui::pos2(strip_left, row_rect.bottom() - 1.0));
                        for (index, sample) in history.iter().enumerate() {
                            let value = sample
                                .get(core)
                                .copied()
                                .unwrap_or(0.0)
                                .clamp(0.0, 100.0);
                            let x = strip_left
                                + index as f32 / (samples - 1) as f32 * (strip_right - strip_left);
                            let y = row_rect.bottom() - 1.0 - value / 100.0 * wave_height;
                            points.push(egui::pos2(x, y));
                        }
                        points.push(egui::pos2(strip_right, row_rect.bottom() - 1.0));
                        let fill = Color32::from_rgba_unmultiplied(
                            core_color.r(),
                            core_color.g(),
                            core_color.b(),
                            110,
                        );
                        painter.add(egui::epaint::Shape::Path(egui::epaint::PathShape {
                            points,
                            closed: true,
                            fill,
                            stroke: egui::epaint::PathStroke::new(1.0, core_color),
                        }));
                    }

                    painter.text(
                        egui::pos2(rows_rect.right() - 2.0, row_rect.center().y),
                        Align2::RIGHT_CENTER,
                        format!("{:3.0}", value),
                        FontId::new(8.5, FontFamily::Monospace),
                        load_color,
                    );
                }
                painter.text(
                    egui::pos2(rows_rect.right() - 2.0, area.bottom() - 4.0),
                    Align2::RIGHT_CENTER,
                    "40 s",
                    FontId::new(8.0, FontFamily::Monospace),
                    FAINT,
                );

                let grip = Rect::from_min_size(
                    egui::pos2(area.right() - 14.0, area.bottom() - 14.0),
                    Vec2::new(14.0, 14.0),
                );
                let resize = ui.interact(grip, ui.scope_id().with("graph_resize"), Sense::drag());
                if resize.hovered() || resize.dragged() {
                    ui.ctx().set_cursor_icon(egui::CursorIcon::ResizeNwSe);
                }
                if resize.dragged() {
                    let delta = resize.drag_delta();
                    let (width, height) = {
                        let graph = self.graph_cfg_mut(kind);
                        graph.width = (graph.width + delta.x.round() as i32).clamp(200, 800);
                        graph.height = (graph.height + delta.y.round() as i32).clamp(100, 500);
                        (graph.width as f32, graph.height as f32)
                    };
                    self.mark_dirty();
                    ui.ctx()
                        .send_viewport_cmd(ViewportCommand::InnerSize(Vec2::new(width, height)));
                }
            });
    }

    fn tick_automation(&mut self) {
        if let Some(at) = self.auto_start_at {
            if Instant::now() >= at {
                if let Some(target) = self.auto_target.take() {
                    if !target.is_empty() {
                        self.target = target;
                    }
                }
                self.auto_start_at = None;
                self.start_capture();
            }
        }
        if let Some(at) = self.setup_at {
            if Instant::now() >= at {
                self.setup_at = None;
                self.open_setup();
            }
        }
    }
}

impl App for FpsOverlayApp {
    fn ui(&mut self, root: &mut Ui, _frame: &mut eframe::Frame) {
        let ctx = root.ctx().clone();
        self.tick_language_switch(&ctx);
        self.poll_events();
        self.poll_hotkeys();
        self.refresh_metrics();
        self.poll_hardware();
        self.poll_watch_notices();
        self.tick_automation();
        if let Some(due) = self.vram_refresh_due {
            if Instant::now() >= due {
                self.vram_refresh_due = None;
                self.request_vram_refresh(&ctx);
            }
        }

        self.show_main_ui(root, &ctx);
        self.show_setup(&ctx);
        self.show_dialog(&ctx);
        self.language_switch_overlay(&ctx);
        self.show_overlay(&ctx);
        if self.graph_range != GraphRange::Off && self.cfg.show_graph_logical {
            self.show_graph(&ctx, GraphKind::Logical);
        }
        if self.graph_range != GraphRange::Off && self.cfg.show_graph_physical {
            self.show_graph(&ctx, GraphKind::Physical);
        }
        self.auto_save();

        ctx.request_repaint_after(Duration::from_millis(100));
    }

    fn on_exit(&mut self, _gl: Option<&eframe::glow::Context>) {
        if let Some(runner) = self.runner.take() {
            runner.stop();
        }
        self.cfg.process = self.target.trim().to_owned();
        self.save_overlay_position();
        self.cfg.save();
    }

    fn clear_color(&self, _visuals: &egui::Visuals) -> [f32; 4] {
        [0.0, 0.0, 0.0, 0.0]
    }
}

fn push_history(history: &mut VecDeque<f32>, value: f32, cap: usize) {
    history.push_back(value);
    while history.len() > cap {
        history.pop_front();
    }
}

fn history_tail(history: &VecDeque<f32>, count: usize) -> Vec<f32> {
    let skip = history.len().saturating_sub(count);
    history.iter().skip(skip).copied().collect()
}

fn last_positive(history: &VecDeque<f32>) -> Option<f32> {
    history.iter().rev().copied().find(|value| *value > 0.0)
}

fn format_elapsed(duration: Duration) -> String {
    let total = duration.as_secs();
    format!(
        "{:02}:{:02}:{:02}",
        total / 3600,
        (total % 3600) / 60,
        total % 60
    )
}

fn win_row(ui: &mut Ui, label: &str, value: &str, color: Color32) {
    ui.horizontal(|ui| {
        ui.label(RichText::new(label).size(9.3).color(MUTED));
        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
            ui.add(
                Label::new(
                    RichText::new(value)
                        .size(10.4)
                        .color(color)
                        .family(theme::semibold_family()),
                )
                .truncate(),
            );
        });
    });
}

fn plural_ru(count: usize, one: &'static str, few: &'static str, many: &'static str) -> &'static str {
    let last = count % 10;
    let last_two = count % 100;
    if last == 1 && last_two != 11 {
        one
    } else if (2..=4).contains(&last) && !(12..=14).contains(&last_two) {
        few
    } else {
        many
    }
}

fn format_size(bytes: u64) -> String {
    if bytes == 0 {
        return tr!("n/a", "н/д").to_owned();
    }
    let gb = bytes as f64 / 1024.0 / 1024.0 / 1024.0;
    if gb >= 1024.0 {
        tr_fmt!("{:.2} TB", "{:.2} ТБ", gb / 1024.0)
    } else if (gb - gb.round()).abs() < 0.05 {
        tr_fmt!("{:.0} GB", "{:.0} ГБ", gb)
    } else {
        tr_fmt!("{:.1} GB", "{:.1} ГБ", gb)
    }
}

fn disk_color(kind: &str) -> Color32 {
    if kind.contains("NVMe") {
        theme::accent()
    } else if kind.contains("SSD") {
        Color32::from_rgb(0x6d, 0xb3, 0xff)
    } else if kind.contains("HDD") {
        theme::YELLOW
    } else {
        MUTED
    }
}

fn strip_stat(ui: &mut Ui, value: &str, unit: &str, color: Color32) {
    ui.allocate_ui_with_layout(
        Vec2::new(46.0, 30.0),
        Layout::top_down(Align::Center),
        |ui| {
            ui.add_space(1.0);
            ui.label(
                RichText::new(value)
                    .size(12.0)
                    .color(color)
                    .family(FontFamily::Monospace),
            );
            ui.label(RichText::new(unit).size(7.0).color(FAINT));
        },
    );
}

fn stutter_freeze_presets() -> [(f32, f32); 5] {
    [(2.5, 40.0), (3.0, 50.0), (3.5, 60.0), (4.0, 70.0), (5.0, 100.0)]
}

fn stutter_freeze_text(ratio: f32, min_ms: f32) -> String {
    tr_fmt!(
        "> {ratio:.1}× or ≥ {min_ms:.0} ms",
        "> {ratio:.1}× или ≥ {min_ms:.0} мс"
    )
}

fn stutter_setting_label(ui: &mut Ui, text: &str) {
    ui.label(
        RichText::new(text)
            .size(8.3)
            .color(FAINT)
            .family(theme::semibold_family()),
    );
    ui.add_space(3.0);
}

fn stutter_summary_row(
    ui: &mut Ui,
    summary: &StutterSummary,
    micro_ratio: f32,
    freeze_ratio: f32,
    min_freeze_ms: f32,
) {
    let width = ui.available_width();
    let gap = 10.0;
    let card_width = ((width - gap * 3.0) / 4.0).max(120.0);
    ui.horizontal(|ui| {
        ui.spacing_mut().item_spacing.x = gap;
        stutter_summary_card(
            ui,
            card_width,
            tr!("MICRO-STUTTERS", "МИКРОФРИЗОВ"),
            &summary.micro.to_string(),
            &tr_fmt!("> {micro_ratio:.1}× median", "> {micro_ratio:.1}× медианы"),
            theme::YELLOW,
        );
        stutter_summary_card(
            ui,
            card_width,
            tr!("STUTTERS", "ФРИЗОВ"),
            &summary.freeze.to_string(),
            &stutter_freeze_text(freeze_ratio, min_freeze_ms),
            RED,
        );
        stutter_summary_card(
            ui,
            card_width,
            tr!("WORST FRAME", "ХУДШИЙ КАДР"),
            &if summary.worst_ms > 0.0 {
                tr_fmt!("{:.0} ms", "{:.0} мс", summary.worst_ms)
            } else {
                "—".to_owned()
            },
            tr!("frame time", "время кадра"),
            TEXT,
        );
        let (cause_value, cause_sub, cause_color) = match summary.top_cause {
            Some((cause, count, total)) => (
                short_cause_label(cause).to_owned(),
                tr_fmt!("{count} of {total}", "{count} из {total}"),
                cause_color(cause),
            ),
            None => (
                "—".to_owned(),
                tr!("no events yet", "событий пока нет").to_owned(),
                MUTED,
            ),
        };
        stutter_summary_card(
            ui,
            card_width,
            tr!("MOST OFTEN", "ЧАЩЕ ВСЕГО"),
            &cause_value,
            &cause_sub,
            cause_color,
        );
    });
}

fn stutter_summary_card(
    ui: &mut Ui,
    width: f32,
    label: &str,
    value: &str,
    sub: &str,
    color: Color32,
) {
    let (rect, _) = ui.allocate_exact_size(Vec2::new(width, 92.0), Sense::hover());
    let painter = ui.painter();
    painter.rect_filled(rect, CornerRadius::same(12), CARD);
    painter.rect_stroke(
        rect,
        CornerRadius::same(12),
        Stroke::new(1.0, BORDER),
        egui::StrokeKind::Inside,
    );
    painter.rect_filled(
        Rect::from_min_size(
            rect.left_top() + Vec2::new(10.0, 0.0),
            Vec2::new((rect.width() - 20.0).max(0.0), 1.0),
        ),
        CornerRadius::same(1),
        theme::with_alpha(color, 90),
    );
    painter.text(
        rect.left_top() + Vec2::new(12.0, 12.0),
        Align2::LEFT_TOP,
        label.to_uppercase(),
        FontId::new(8.3, theme::semibold_family()),
        MUTED,
    );
    painter.text(
        rect.left_top() + Vec2::new(12.0, 30.0),
        Align2::LEFT_TOP,
        value,
        FontId::new(21.0, theme::numeric_family()),
        color,
    );
    painter.text(
        rect.left_top() + Vec2::new(12.0, 68.0),
        Align2::LEFT_TOP,
        sub,
        FontId::new(8.0, FontFamily::Proportional),
        FAINT,
    );
}

fn stutter_filter_bar(ui: &mut Ui, labels: &[String], selected: usize) -> Option<usize> {
    let mut clicked = None;
    ui.horizontal(|ui| {
        ui.spacing_mut().item_spacing.x = 6.0;
        for (index, label) in labels.iter().enumerate() {
            let width = label.chars().count() as f32 * 5.3 + 22.0;
            let (rect, response) =
                ui.allocate_exact_size(Vec2::new(width, 24.0), Sense::click());
            let active = index == selected;
            let painter = ui.painter();
            painter.rect_filled(
                rect,
                CornerRadius::same(12),
                if active {
                    theme::accent()
                } else if response.hovered() {
                    CARD2
                } else {
                    CARD
                },
            );
            if !active {
                painter.rect_stroke(
                    rect,
                    CornerRadius::same(12),
                    Stroke::new(1.0, BORDER),
                    egui::StrokeKind::Inside,
                );
            }
            painter.text(
                rect.center(),
                Align2::CENTER_CENTER,
                label,
                FontId::new(8.6, theme::semibold_family()),
                if active {
                    Color32::from_rgb(0x0b, 0x10, 0x06)
                } else {
                    MUTED
                },
            );
            if response.hovered() {
                ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
            }
            if response.clicked() {
                clicked = Some(index);
            }
        }
    });
    clicked
}

fn stutter_event_list(
    ui: &mut Ui,
    events: &[EventSummary],
    selected: Option<u64>,
) -> Option<u64> {
    if events.is_empty() {
        theme::subcard(ui, |ui| {
            ui.label(
                RichText::new(tr!(
                    "No events in this list yet",
                    "В этом списке пока нет событий"
                ))
                .size(8.6)
                .color(FAINT),
            );
        });
        return None;
    }
    let mut picked = None;
    for event in events {
        if stutter_event_card(ui, event, Some(event.id) == selected) {
            picked = Some(event.id);
        }
        ui.add_space(6.0);
    }
    picked
}

fn stutter_event_card(ui: &mut Ui, event: &EventSummary, selected: bool) -> bool {
    let height = if event.repeat_every_s.is_some() {
        106.0
    } else {
        90.0
    };
    let width = ui.available_width();
    let (rect, response) = ui.allocate_exact_size(Vec2::new(width, height), Sense::click());
    let painter = ui.painter();
    let fill = if selected {
        theme::mix(CARD, theme::accent(), 0.12)
    } else if response.hovered() {
        theme::mix(CARD, CARD2, 0.55)
    } else {
        CARD
    };
    painter.rect_filled(rect, CornerRadius::same(11), fill);
    painter.rect_stroke(
        rect,
        CornerRadius::same(11),
        Stroke::new(
            if selected { 1.3 } else { 1.0 },
            if selected { theme::accent() } else { BORDER },
        ),
        egui::StrokeKind::Inside,
    );
    let kind_color = match event.kind {
        EventKind::Freeze => RED,
        EventKind::Micro => theme::YELLOW,
    };
    painter.text(
        rect.left_top() + Vec2::new(12.0, 10.0),
        Align2::LEFT_TOP,
        &event.time,
        FontId::new(10.2, theme::semibold_family()),
        TEXT,
    );
    painter.text(
        rect.right_top() + Vec2::new(-12.0, 10.0),
        Align2::RIGHT_TOP,
        tr_fmt!("{:.0} ms", "{:.0} мс", event.duration_ms),
        FontId::new(10.2, theme::numeric_family()),
        kind_color,
    );
    let badge_y = rect.top() + 34.0;
    let x = rect.left() + 12.0;
    let kind_width = stutter_badge(
        painter,
        egui::pos2(x, badge_y),
        kind_short_label(event.kind),
        kind_color,
    );
    stutter_badge(
        painter,
        egui::pos2(x + kind_width + 6.0, badge_y),
        short_cause_label(event.cause),
        cause_color(event.cause),
    );
    painter.text(
        rect.left_top() + Vec2::new(12.0, height - 26.0),
        Align2::LEFT_TOP,
        tr_fmt!(
            "confidence: {}",
            "уверенность: {}",
            confidence_label(event.confidence)
        ),
        FontId::new(8.3, FontFamily::Proportional),
        MUTED,
    );
    if let Some(seconds) = event.repeat_every_s {
        painter.text(
            rect.left_top() + Vec2::new(12.0, height - 15.0),
            Align2::LEFT_TOP,
            tr_fmt!(
                "repeats every ~{:.0} s",
                "повторяется каждые ~{:.0} с",
                seconds
            ),
            FontId::new(7.9, FontFamily::Proportional),
            FAINT,
        );
    }
    if response.hovered() {
        ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
    }
    response.clicked()
}

fn stutter_badge(painter: &egui::Painter, pos: egui::Pos2, text: &str, color: Color32) -> f32 {
    let galley = painter.layout_no_wrap(
        text.to_owned(),
        FontId::new(7.8, theme::semibold_family()),
        color,
    );
    let width = galley.size().x + 12.0;
    let rect = Rect::from_min_size(pos, Vec2::new(width, 17.0));
    painter.rect_filled(rect, CornerRadius::same(5), theme::with_alpha(color, 26));
    painter.galley(
        rect.left_center() + Vec2::new(6.0, -galley.size().y / 2.0),
        galley,
        color,
    );
    width
}

fn stutter_ratio_text(event: &StutterEvent) -> String {
    if event.median_ms > 0.0 {
        let ratio = event.duration_ms / event.median_ms;
        if ratio >= 9.5 {
            tr_fmt!(
                "frame {:.0} ms — {:.0}× the median ({:.0} ms)",
                "кадр {:.0} мс — в {:.0}× дольше медианы ({:.0} мс)",
                event.duration_ms,
                ratio,
                event.median_ms
            )
        } else {
            tr_fmt!(
                "frame {:.0} ms — {:.1}× the median ({:.0} ms)",
                "кадр {:.0} мс — в {:.1}× дольше медианы ({:.0} мс)",
                event.duration_ms,
                ratio,
                event.median_ms
            )
        }
    } else {
        tr_fmt!(
            "frame {:.0} ms",
            "кадр {:.0} мс",
            event.duration_ms
        )
    }
}

fn stutter_confidence_detail(event: &StutterEvent) -> String {
    let causes = event
        .checks
        .iter()
        .filter(|check| check.status == CheckStatus::Cause && check.rule != CheckRule::Game)
        .count();
    let consequences = event
        .checks
        .iter()
        .filter(|check| check.status == CheckStatus::Consequence)
        .count();
    let excluded = event
        .checks
        .iter()
        .filter(|check| check.status == CheckStatus::Excluded)
        .count();
    let unknown = event
        .checks
        .iter()
        .filter(|check| check.status == CheckStatus::Unknown)
        .count();
    let signs = causes + consequences;
    let repeated = event
        .checks
        .iter()
        .find(|check| check.rule == CheckRule::Game)
        .map(|check| check.a as usize)
        .unwrap_or(0);
    if event.cause == Cause::Game {
        if event.confidence == Confidence::Medium {
            return tr_fmt!(
                "No hardware limits found — likely a game issue. Repeated {repeated} times this session. Data 3 s before and after.",
                "Аппаратных ограничений не найдено — вероятно, проблема в самой игре. Повторялось {repeated} раз за сессию. Данные за 3 с до и после."
            );
        }
        return tr!(
            "No hardware limits found — likely a game issue. Shader compilation or asset loading is a common reason. Data 3 s before and after.",
            "Аппаратных ограничений не найдено — вероятно, проблема в самой игре. Частая причина — компиляция шейдеров или загрузка ассетов. Данные за 3 с до и после."
        )
        .to_owned();
    }
    if event.cause == Cause::Undetermined {
        return tr_fmt!(
            "Not determined: {unknown} checks had no data. Likely shader compilation or asset loading — repeat the scene to check. Data 3 s before and after.",
            "Не определено: {unknown} проверок без данных. Вероятно, компиляция шейдеров или загрузка ассетов — повторите сцену для проверки. Данные за 3 с до и после."
        );
    }
    let data = tr!("Data 3 s before and after.", "Данные за 3 с до и после.");
    match event.confidence {
        Confidence::High => tr_fmt!(
            "Confidence high: {signs} signs matched, {excluded} other causes excluded. {}",
            "Уверенность высокая: {signs} признака совпали, {excluded} других причин исключены. {}",
            data
        ),
        Confidence::Medium => tr_fmt!(
            "Confidence medium: {signs} sign matched. {}",
            "Уверенность средняя: совпал {signs} признак. {}",
            data
        ),
        Confidence::Low => {
            if unknown > 0 {
                tr_fmt!(
                    "Confidence low: no clear signs, {unknown} checks had no data. {}",
                    "Уверенность низкая: явных признаков нет, {unknown} проверок без данных. {}",
                    data
                )
            } else {
                tr_fmt!(
                    "Confidence low: no clear signs. {}",
                    "Уверенность низкая: явных признаков нет. {}",
                    data
                )
            }
        }
    }
}

fn stutter_detail_ui(ui: &mut Ui, event: &StutterEvent, enabled: bool) -> bool {
    ui.horizontal(|ui| {
        ui.label(
            RichText::new(format!(
                "{} · {}",
                if event.time.is_empty() {
                    "--:--:--"
                } else {
                    event.time.as_str()
                },
                kind_label(event.kind)
            ))
            .size(14.0)
            .color(TEXT)
            .family(theme::semibold_family()),
        );
        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
            ui.label(
                RichText::new(stutter_ratio_text(event))
                    .size(8.5)
                    .color(MUTED),
            );
        });
    });
    ui.add_space(6.0);

    let color = cause_color(event.cause);
    Frame::NONE
        .fill(theme::mix(CARD, color, 0.12))
        .stroke(Stroke::new(1.0, theme::with_alpha(color, 80)))
        .corner_radius(CornerRadius::same(10))
        .inner_margin(Margin::symmetric(12, 9))
        .show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.label(
                RichText::new(tr_fmt!(
                    "Probable cause: {}",
                    "Вероятная причина: {}",
                    cause_label(event.cause)
                ))
                .size(11.0)
                .color(color)
                .family(theme::semibold_family()),
            );
            ui.label(
                RichText::new(stutter_confidence_detail(event))
                    .size(8.6)
                    .color(MUTED),
            );
            if let Some(seconds) = event.repeat_every_s {
                ui.label(
                    RichText::new(tr_fmt!(
                        "Repeats every ~{:.0} s (possibly autosave or zone loading).",
                        "Повторяется каждые ~{:.0} с (возможно, автосохранение или загрузка зоны).",
                        seconds
                    ))
                    .size(8.4)
                    .color(theme::YELLOW),
                );
            }
            if !enabled {
                ui.label(
                    RichText::new(tr!(
                        "Saved event · analysis is disabled",
                        "Сохранённое событие · анализ отключён"
                    ))
                    .size(8.0)
                    .color(FAINT),
                );
            }
        });
    ui.add_space(10.0);

    let available = ui.available_width();
    let mut open_vram = false;
    if available >= 720.0 {
        let left = (available * 0.55).clamp(320.0, 560.0);
        let right = (available - left - 12.0).max(260.0);
        ui.horizontal_top(|ui| {
            ui.allocate_ui_with_layout(
                Vec2::new(left, 12.0),
                Layout::top_down(Align::Min),
                |ui| {
                    ui.set_width(left);
                    stutter_chart(ui, event);
                    ui.add_space(8.0);
                    stutter_breakdown(ui, event);
                },
            );
            ui.add_space(12.0);
            ui.allocate_ui_with_layout(
                Vec2::new(right, 12.0),
                Layout::top_down(Align::Min),
                |ui| {
                    ui.set_width(right);
                    stutter_timeline(ui, event);
                    ui.add_space(8.0);
                    stutter_checks(ui, event);
                },
            );
        });
    } else {
        stutter_chart(ui, event);
        ui.add_space(8.0);
        stutter_breakdown(ui, event);
        ui.add_space(8.0);
        stutter_timeline(ui, event);
        ui.add_space(8.0);
        stutter_checks(ui, event);
    }
    ui.add_space(8.0);
    if stutter_advice(ui, event) {
        open_vram = true;
    }
    open_vram
}

fn stutter_chart(ui: &mut Ui, event: &StutterEvent) {
    theme::card(ui, |ui| {
        ui.label(
            RichText::new(tr!(
                "FRAME TIME · GPU LOAD · VRAM",
                "ВРЕМЯ КАДРА · ЗАГРУЗКА GPU · VRAM"
            ))
            .size(7.9)
            .color(FAINT)
            .family(theme::semibold_family()),
        );
        ui.add_space(4.0);
        let width = ui.available_width();
        let height = 342.0;
        let (rect, _) = ui.allocate_exact_size(Vec2::new(width, height), Sense::hover());
        let painter = ui.painter().with_clip_rect(rect);
        let plot_left = rect.left() + 34.0;
        let plot_right = rect.right() - 8.0;
        let frame_top = rect.top() + 18.0;
        let frame_bottom = frame_top + 140.0;
        let gpu_top = frame_bottom + 30.0;
        let gpu_bottom = gpu_top + 56.0;
        let vram_top = gpu_bottom + 28.0;
        let vram_bottom = vram_top + 42.0;
        let span = (plot_right - plot_left).max(1.0);
        let x_at = |t: i32| {
            plot_left + ((t.clamp(-3000, 3000) as f32 + 3000.0) / 6000.0) * span
        };
        let max_frame = event
            .samples
            .iter()
            .map(|sample| sample.frame_ms)
            .fold(event.duration_ms.max(23.0), f32::max)
            * 1.12;
        let max_frame = ((max_frame / 10.0).ceil() * 10.0).max(30.0);
        let y_frame =
            |value: f32| frame_bottom - (value.clamp(0.0, max_frame) / max_frame) * (frame_bottom - frame_top);
        let y_percent =
            |value: f32, top: f32, bottom: f32| bottom - (value.clamp(0.0, 100.0) / 100.0) * (bottom - top);

        let faint = theme::with_alpha(FAINT, 70);
        for (value, label) in [
            (0.0, "0".to_owned()),
            (max_frame / 2.0, format!("{:.0}", max_frame / 2.0)),
            (max_frame, format!("{:.0}", max_frame)),
        ] {
            let y = y_frame(value);
            painter.line_segment(
                [egui::pos2(plot_left, y), egui::pos2(plot_right, y)],
                Stroke::new(1.0, faint),
            );
            painter.text(
                egui::pos2(plot_left - 4.0, y),
                Align2::RIGHT_CENTER,
                label,
                FontId::new(7.4, FontFamily::Proportional),
                FAINT,
            );
        }
        for (value, label) in [(0.0, "0".to_owned()), (50.0, "50".to_owned()), (100.0, "100".to_owned())] {
            let y = y_percent(value, gpu_top, gpu_bottom);
            painter.line_segment(
                [egui::pos2(plot_left, y), egui::pos2(plot_right, y)],
                Stroke::new(1.0, faint),
            );
            painter.text(
                egui::pos2(plot_left - 4.0, y),
                Align2::RIGHT_CENTER,
                label,
                FontId::new(7.4, FontFamily::Proportional),
                FAINT,
            );
        }
        for (value, label) in [(0.0, "0".to_owned()), (100.0, "100".to_owned())] {
            let y = y_percent(value, vram_top, vram_bottom);
            painter.line_segment(
                [egui::pos2(plot_left, y), egui::pos2(plot_right, y)],
                Stroke::new(1.0, faint),
            );
            painter.text(
                egui::pos2(plot_left - 4.0, y),
                Align2::RIGHT_CENTER,
                label,
                FontId::new(7.4, FontFamily::Proportional),
                FAINT,
            );
        }

        painter.text(
            egui::pos2(plot_left, rect.top()),
            Align2::LEFT_TOP,
            tr!("frame, ms", "кадр, мс"),
            FontId::new(7.4, FontFamily::Proportional),
            MUTED,
        );
        painter.text(
            egui::pos2(plot_left, gpu_top - 4.0),
            Align2::LEFT_BOTTOM,
            tr!("GPU, %", "GPU, %"),
            FontId::new(7.4, FontFamily::Proportional),
            MUTED,
        );
        painter.text(
            egui::pos2(plot_left, vram_top - 4.0),
            Align2::LEFT_BOTTOM,
            tr!("VRAM, %", "VRAM, %"),
            FontId::new(7.4, FontFamily::Proportional),
            MUTED,
        );

        let marker_x = x_at(0);
        painter.add(egui::Shape::dashed_line(
            &[
                egui::pos2(marker_x, frame_top),
                egui::pos2(marker_x, vram_bottom),
            ],
            Stroke::new(1.0, theme::with_alpha(RED, 150)),
            3.0,
            4.0,
        ));
        painter.text(
            egui::pos2(marker_x, vram_bottom + 10.0),
            Align2::CENTER_TOP,
            kind_label(event.kind).to_lowercase(),
            FontId::new(7.8, theme::semibold_family()),
            RED,
        );

        let frame_points: Vec<egui::Pos2> = event
            .samples
            .iter()
            .filter(|sample| sample.frame_ms > 0.0)
            .map(|sample| egui::pos2(x_at(sample.t_ms), y_frame(sample.frame_ms)))
            .collect();
        if frame_points.len() >= 2 {
            painter.add(egui::Shape::line(
                frame_points,
                Stroke::new(1.9, theme::GREEN),
            ));
        }
        let reference = 16.7f32.min(max_frame);
        painter.add(egui::Shape::dashed_line(
            &[
                egui::pos2(plot_left, y_frame(reference)),
                egui::pos2(plot_right, y_frame(reference)),
            ],
            Stroke::new(1.0, theme::with_alpha(MUTED, 120)),
            3.0,
            4.0,
        ));
        painter.text(
            egui::pos2(plot_right - 3.0, y_frame(reference) - 2.0),
            Align2::RIGHT_BOTTOM,
            tr!("16.7 ms", "16.7 мс"),
            FontId::new(7.3, FontFamily::Proportional),
            FAINT,
        );
        painter.text(
            egui::pos2(x_at(0) + 6.0, y_frame(event.duration_ms) - 9.0),
            Align2::LEFT_CENTER,
            tr_fmt!("{:.0} ms", "{:.0} мс", event.duration_ms),
            FontId::new(8.0, theme::semibold_family()),
            RED,
        );

        let gpu_points: Vec<egui::Pos2> = event
            .samples
            .iter()
            .map(|sample| {
                egui::pos2(
                    x_at(sample.t_ms),
                    y_percent(sample.gpu_load, gpu_top, gpu_bottom),
                )
            })
            .collect();
        if gpu_points.len() >= 2 {
            painter.add(egui::Shape::line(
                gpu_points,
                Stroke::new(1.5, theme::GPU),
            ));
        }
        let vram_points: Vec<egui::Pos2> = event
            .samples
            .iter()
            .map(|sample| {
                egui::pos2(
                    x_at(sample.t_ms),
                    y_percent(sample.vram_pct, vram_top, vram_bottom),
                )
            })
            .collect();
        if vram_points.len() >= 2 {
            painter.add(egui::Shape::line(
                vram_points,
                Stroke::new(1.5, theme::VRAM),
            ));
        }
        for (t, label) in [
            (-3000, tr!("-3 s", "−3 с").to_owned()),
            (3000, tr!("+3 s", "+3 с").to_owned()),
        ] {
            let align = if t < 0 {
                Align2::LEFT_TOP
            } else {
                Align2::RIGHT_TOP
            };
            painter.text(
                egui::pos2(x_at(t), vram_bottom + 10.0),
                align,
                label,
                FontId::new(7.5, FontFamily::Proportional),
                FAINT,
            );
        }
    });
}

fn stutter_timeline_entry(
    entries: &mut Vec<(i32, String, Color32)>,
    t_ms: i32,
    text: String,
    color: Color32,
) {
    entries.push((t_ms, text, color));
}

fn stutter_timeline(ui: &mut Ui, event: &StutterEvent) {
    let mut entries: Vec<(i32, String, Color32)> = Vec::new();
    for check in &event.checks {
        let status = check.status;
        match check.rule {
            CheckRule::Vram if status == CheckStatus::Cause => stutter_timeline_entry(
                &mut entries,
                -400,
                tr_fmt!(
                    "VRAM reached {:.0}% before the frame",
                    "VRAM достигла {:.0}% перед кадром",
                    check.a
                ),
                RED,
            ),
            CheckRule::Gpu if status == CheckStatus::Consequence => stutter_timeline_entry(
                &mut entries,
                -100,
                tr_fmt!(
                    "GPU load fell {:.0} → {:.0}%; waiting for textures",
                    "Загрузка GPU упала {:.0} → {:.0}%; видеокарта ждёт текстуры",
                    check.a,
                    check.b
                ),
                theme::YELLOW,
            ),
            CheckRule::Gpu if status == CheckStatus::Cause => stutter_timeline_entry(
                &mut entries,
                -100,
                tr_fmt!(
                    "GPU busy {:.0}% of the frame",
                    "GPU занята {:.0}% кадра",
                    check.a
                ),
                theme::GPU,
            ),
            CheckRule::Cpu if status == CheckStatus::Cause => stutter_timeline_entry(
                &mut entries,
                -100,
                tr_fmt!(
                    "CPU game thread busy {:.0}%",
                    "Поток игры занят {:.0}%",
                    check.a
                ),
                theme::CPU,
            ),
            CheckRule::Ram if status == CheckStatus::Cause => stutter_timeline_entry(
                &mut entries,
                -300,
                tr_fmt!(
                    "RAM {:.0}%, paging {:.0}/s",
                    "RAM {:.0}%, подкачка {:.0}/с",
                    check.a,
                    check.b
                ),
                theme::RAM,
            ),
            CheckRule::Disk if status == CheckStatus::Cause => stutter_timeline_entry(
                &mut entries,
                -300,
                tr_fmt!(
                    "Disk {:.0}%, queue {:.1}",
                    "Диск {:.0}%, очередь {:.1}",
                    check.a,
                    check.b
                ),
                theme::YELLOW,
            ),
            CheckRule::Background if status == CheckStatus::Cause => {
                let text = if check.name.is_empty() {
                    tr_fmt!(
                        "Background load {:.0}% CPU",
                        "Фоновая нагрузка {:.0}% CPU",
                        check.a
                    )
                } else {
                    tr_fmt!(
                        "{} used {:.0}% CPU",
                        "{} использовал {:.0}% CPU",
                        check.name,
                        check.a
                    )
                };
                stutter_timeline_entry(&mut entries, -200, text, theme::YELLOW);
            }
            CheckRule::Thermal if status == CheckStatus::Cause => stutter_timeline_entry(
                &mut entries,
                -300,
                tr_fmt!(
                    "Clocks dropped {:.0}% at {:.0}°C",
                    "Частоты упали на {:.0}% при {:.0}°C",
                    check.a,
                    check.b
                ),
                RED,
            ),
            _ => {}
        }
    }
    let event_color = if event.kind == EventKind::Freeze {
        RED
    } else {
        theme::YELLOW
    };
    if event.frame.display_latency_ms > 0.0 {
        stutter_timeline_entry(
            &mut entries,
            0,
            tr_fmt!(
                "Frame {:.0} ms; display latency {:.0} ms — visible stutter",
                "Кадр {:.0} мс; задержка вывода {:.0} мс — заметный рывок",
                event.duration_ms,
                event.frame.display_latency_ms
            ),
            event_color,
        );
    } else {
        stutter_timeline_entry(
            &mut entries,
            0,
            tr_fmt!(
                "Frame {:.0} ms — visible stutter",
                "Кадр {:.0} мс — заметный рывок",
                event.duration_ms
            ),
            event_color,
        );
    }
    let vram_cause = event
        .checks
        .iter()
        .any(|check| check.rule == CheckRule::Vram && check.status == CheckStatus::Cause);
    if vram_cause {
        let after_min = event
            .samples
            .iter()
            .filter(|sample| sample.t_ms >= 100 && sample.t_ms <= 1500)
            .map(|sample| sample.vram_pct)
            .fold(100.0f32, f32::min);
        if after_min < 99.0 {
            stutter_timeline_entry(
                &mut entries,
                150,
                tr_fmt!(
                    "VRAM fell to {:.0}% — driver moved data to RAM",
                    "VRAM снизилась до {:.0}% — драйвер вытеснил данные в RAM",
                    after_min
                ),
                theme::YELLOW,
            );
        }
    }
    let recovery = event
        .samples
        .iter()
        .find(|sample| sample.t_ms >= 150 && sample.frame_ms > 0.0)
        .map(|sample| sample.frame_ms);
    if let Some(frame_ms) = recovery {
        stutter_timeline_entry(
            &mut entries,
            200,
            tr_fmt!(
                "Frame back to {:.0} ms",
                "Время кадра снова {:.0} мс",
                frame_ms
            ),
            theme::GREEN,
        );
    }
    entries.sort_by_key(|entry| entry.0);
    theme::card(ui, |ui| {
        ui.label(
            RichText::new(tr!("WHAT HAPPENED", "ЧТО ПРОИЗОШЛО"))
                .size(8.3)
                .color(FAINT)
                .family(theme::semibold_family()),
        );
        ui.add_space(5.0);
        for (index, (t_ms, text, color)) in entries.iter().enumerate() {
            if index > 0 {
                ui.add_space(3.0);
            }
            ui.horizontal_top(|ui| {
                let label = if *t_ms == 0 {
                    tr!("0 s", "0 с").to_owned()
                } else {
                    tr_fmt!("{:+.2} s", "{:+.2} с", *t_ms as f32 / 1000.0)
                };
                ui.add_sized(
                    [34.0, 12.0],
                    Label::new(RichText::new(label).size(7.5).color(FAINT)),
                );
                let (dot, _) = ui.allocate_exact_size(Vec2::new(6.0, 12.0), Sense::hover());
                ui.painter()
                    .circle_filled(dot.center() + Vec2::new(0.0, 1.0), 2.4, *color);
                ui.add(
                    Label::new(RichText::new(text).size(8.1).color(TEXT))
                        .wrap()
                        .selectable(false),
                );
            });
        }
    });
}

fn stutter_breakdown_bar(
    ui: &mut Ui,
    label: String,
    work: f32,
    wait: f32,
    work_color: Color32,
    wait_color: Color32,
) {
    ui.label(RichText::new(label).size(8.2).color(MUTED));
    ui.add_space(2.0);
    let (rect, _) = ui.allocate_exact_size(
        Vec2::new(ui.available_width(), 15.0),
        Sense::hover(),
    );
    let painter = ui.painter();
    painter.rect_filled(rect, CornerRadius::same(4), CARD3);
    let total = (work + wait).max(0.1);
    let work_width = rect.width() * (work / total).clamp(0.0, 1.0);
    if work_width > 0.0 {
        painter.rect_filled(
            Rect::from_min_size(rect.min, Vec2::new(work_width, rect.height())),
            CornerRadius::same(4),
            work_color,
        );
    }
    if wait > 0.0 {
        let wait_rect = Rect::from_min_max(
            egui::pos2(rect.left() + work_width, rect.top()),
            rect.right_bottom(),
        );
        painter.rect_filled(wait_rect, CornerRadius::same(4), wait_color);
    }
    ui.add_space(3.0);
    ui.horizontal(|ui| {
        ui.spacing_mut().item_spacing.x = 4.0;
        ui.label(
            RichText::new(tr_fmt!("worked {:.0} ms", "работал {:.0} мс", work))
                .size(8.0)
                .color(work_color),
        );
        ui.label(
            RichText::new(tr_fmt!("waited {:.0} ms", "ждал {:.0} мс", wait))
                .size(8.0)
                .color(wait_color),
        );
    });
}

fn stutter_breakdown(ui: &mut Ui, event: &StutterEvent) {
    theme::card(ui, |ui| {
        ui.label(
            RichText::new(tr_fmt!(
                "WHAT MAKES UP {:.0} ms",
                "ИЗ ЧЕГО СОСТОИТ {:.0} мс",
                event.duration_ms
            ))
            .size(8.3)
            .color(FAINT)
            .family(theme::semibold_family()),
        );
        ui.add_space(5.0);
        let frame = &event.frame;
        stutter_breakdown_bar(
            ui,
            tr_fmt!(
                "CPU: game thread",
                "CPU: поток игры"
            ),
            frame.cpu_busy_ms,
            frame.cpu_wait_ms,
            theme::CPU,
            theme::YELLOW,
        );
        ui.add_space(5.0);
        stutter_breakdown_bar(
            ui,
            tr!("GPU: work", "GPU: работа").to_owned(),
            frame.gpu_busy_ms,
            frame.gpu_wait_ms,
            theme::GPU,
            theme::VRAM,
        );
        ui.add_space(6.0);
        let explanation = match event.cause {
            Cause::Vram => tr!(
                "The frame waited in both CPU and GPU — the bottleneck is not compute, but data delivery to VRAM.",
                "Кадр ждал и CPU, и GPU — узкое место не в расчётах, а в доставке данных в видеопамять."
            ),
            Cause::Ram => tr!(
                "Waiting for data from RAM or the page file.",
                "Ожидание данных из RAM или файла подкачки."
            ),
            Cause::Disk => tr!(
                "Waiting for data from the disk.",
                "Ожидание данных с диска."
            ),
            Cause::GpuLimited => tr!(
                "The GPU was busy almost the whole frame — lower graphics settings or resolution.",
                "GPU была занята почти весь кадр — снизьте настройки графики или разрешение."
            ),
            Cause::CpuLimited => tr!(
                "The CPU game thread was busy almost the whole frame — the game is CPU-limited.",
                "Поток игры был занят почти весь кадр — игра упирается в CPU."
            ),
            Cause::Background => tr!(
                "A background process took CPU time from the game.",
                "Фоновый процесс забрал время CPU у игры."
            ),
            Cause::Thermal => tr!(
                "Reduced clocks stretched the frame.",
                "Снижение частот растянуло кадр."
            ),
            Cause::Game => tr!(
                "No hardware bottleneck found — likely shader compilation or asset loading.",
                "Аппаратного узкого места нет — вероятно, компиляция шейдеров или загрузка ассетов."
            ),
            Cause::Undetermined => tr!(
                "Not enough data to break the frame down.",
                "Недостаточно данных, чтобы разложить кадр."
            ),
        };
        ui.add(
            Label::new(RichText::new(explanation).size(8.2).color(MUTED)).wrap(),
        );
    });
}

fn stutter_check_text(check: &stutter::Check) -> String {
    let status = check_status_label(check.status);
    match check.rule {
        CheckRule::Vram => tr_fmt!(
            "VRAM {:.0}% — {}",
            "VRAM {:.0}% — {}",
            check.a,
            status
        ),
        CheckRule::Gpu => {
            if check.status == CheckStatus::Consequence {
                tr_fmt!(
                    "GPU {:.0} → {:.0}% — consequence of the VRAM shortage",
                    "GPU {:.0} → {:.0}% — следствие нехватки VRAM",
                    check.a,
                    check.b
                )
            } else {
                tr_fmt!(
                    "GPU busy {:.0}% of the frame — {}",
                    "GPU занята {:.0}% кадра — {}",
                    check.a,
                    status
                )
            }
        }
        CheckRule::Cpu => tr_fmt!(
            "CPU game thread {:.0}%, GPU {:.0}% — {}",
            "Поток игры {:.0}%, GPU {:.0}% — {}",
            check.a,
            check.b,
            status
        ),
        CheckRule::Ram => tr_fmt!(
            "RAM {:.0}%, paging {:.0}/s, hard faults {:.0}/s — {}",
            "RAM {:.0}%, подкачка {:.0}/с, жёсткие ошибки {:.0}/с — {}",
            check.a,
            check.b,
            check.c,
            status
        ),
        CheckRule::Disk => tr_fmt!(
            "Disk {:.0}%, queue {:.1} — {}",
            "Диск {:.0}%, очередь {:.1} — {}",
            check.a,
            check.b,
            status
        ),
        CheckRule::Background => {
            if check.name.is_empty() {
                tr_fmt!(
                    "Background load {:.0}% CPU — {}",
                    "Фоновая нагрузка {:.0}% CPU — {}",
                    check.a,
                    status
                )
            } else {
                tr_fmt!(
                    "Background: {} {:.0}% CPU — {}",
                    "Фон: {} {:.0}% CPU — {}",
                    check.name,
                    check.a,
                    status
                )
            }
        }
        CheckRule::Thermal => tr_fmt!(
            "{:.0}°C, clocks -{:.0}% — {}",
            "{:.0}°C, частоты -{:.0}% — {}",
            check.b,
            check.a,
            status
        ),
        CheckRule::Game => match check.status {
            CheckStatus::Cause => tr!(
                "All hardware causes excluded — likely the game",
                "Все аппаратные причины исключены — вероятно, игра"
            )
            .to_owned(),
            CheckStatus::Unknown => tr!(
                "Some checks had no data",
                "Часть проверок без данных"
            )
            .to_owned(),
            _ => tr!(
                "A hardware cause was found — the game is not blamed",
                "Найдена аппаратная причина — игра не виновата"
            )
            .to_owned(),
        },
    }
}

fn stutter_checks(ui: &mut Ui, event: &StutterEvent) {
    theme::card(ui, |ui| {
        ui.label(
            RichText::new(tr!("WHAT WAS CHECKED", "ЧТО ПРОВЕРЕНО"))
                .size(8.3)
                .color(FAINT)
                .family(theme::semibold_family()),
        );
        ui.add_space(5.0);
        for (index, check) in event.checks.iter().enumerate() {
            if index > 0 {
                ui.add_space(3.0);
            }
            let color = match check.status {
                CheckStatus::Cause => RED,
                CheckStatus::Consequence => theme::YELLOW,
                CheckStatus::Excluded => FAINT,
                CheckStatus::Unknown => MUTED,
            };
            ui.horizontal_top(|ui| {
                let (dot, _) = ui.allocate_exact_size(Vec2::new(6.0, 12.0), Sense::hover());
                ui.painter()
                    .circle_filled(dot.center() + Vec2::new(0.0, 1.0), 2.4, color);
                ui.add(
                    Label::new(
                        RichText::new(stutter_check_text(check))
                            .size(8.2)
                            .color(if check.status == CheckStatus::Excluded {
                                MUTED
                            } else {
                                TEXT
                            }),
                    )
                    .wrap()
                    .selectable(false),
                );
            });
        }
    });
}

fn stutter_advice(ui: &mut Ui, event: &StutterEvent) -> bool {
    let background_name = event
        .checks
        .iter()
        .find(|check| check.rule == CheckRule::Background)
        .map(|check| check.name.clone())
        .unwrap_or_default();
    let (advice, show_vram) = match event.cause {
        Cause::Vram => (
            tr!(
                "Close apps that hold VRAM (browser tabs, overlays, capture tools). If that does not help, lower texture quality — the game is hitting the VRAM limit.",
                "Закройте приложения, занимающие видеопамять (вкладки браузера, оверлеи, средства захвата). Если не поможет — снизьте качество текстур: игра упирается в лимит VRAM."
            )
            .to_owned(),
            true,
        ),
        Cause::Ram => (
            tr!(
                "Close memory-heavy apps and make sure the page file is enabled.",
                "Закройте приложения, занимающие много памяти, и убедитесь, что включён файл подкачки."
            )
            .to_owned(),
            false,
        ),
        Cause::Disk => (
            tr!(
                "Move the game to an SSD and close disk-heavy tasks.",
                "Перенесите игру на SSD и закройте задачи, нагружающие диск."
            )
            .to_owned(),
            false,
        ),
        Cause::Background => {
            let text = if background_name.is_empty() {
                tr!(
                    "Close background apps or limit their CPU usage.",
                    "Закройте фоновые приложения или ограничьте их загрузку CPU."
                )
                .to_owned()
            } else {
                tr_fmt!(
                    "Close {background_name} or limit its CPU usage.",
                    "Закройте {background_name} или ограничьте его загрузку CPU."
                )
            };
            (text, false)
        }
        Cause::Thermal => (
            tr!(
                "Check cooling, clean the dust filters and reduce overclock or voltage.",
                "Проверьте охлаждение, очистите пылевые фильтры и снизьте разгон или напряжение."
            )
            .to_owned(),
            false,
        ),
        Cause::GpuLimited => (
            tr!(
                "Lower graphics settings or resolution — the GPU is at its limit.",
                "Снизьте настройки графики или разрешение — GPU на пределе."
            )
            .to_owned(),
            false,
        ),
        Cause::CpuLimited => (
            tr!(
                "Limit background CPU load and reduce CPU-heavy settings (draw distance, crowd density).",
                "Ограничьте фоновую нагрузку CPU и снизьте нагружающие CPU настройки (дальность прорисовки, плотность толпы)."
            )
            .to_owned(),
            false,
        ),
        Cause::Game => (
            tr!(
                "No hardware limit found — likely shader compilation or asset loading. Update GPU drivers and pre-warm shaders.",
                "Аппаратного ограничения нет — вероятно, компиляция шейдеров или загрузка ассетов. Обновите драйверы GPU и прогрейте шейдеры."
            )
            .to_owned(),
            false,
        ),
        Cause::Undetermined => (
            tr!(
                "Not enough data — keep capture running longer; the cause will be refined.",
                "Недостаточно данных — играйте дольше с запущенным захватом; причина уточнится."
            )
            .to_owned(),
            false,
        ),
    };
    let mut clicked = false;
    Frame::NONE
        .fill(theme::mix(CARD, theme::accent(), 0.07))
        .stroke(Stroke::new(1.0, theme::with_alpha(theme::accent(), 72)))
        .corner_radius(CornerRadius::same(11))
        .inner_margin(Margin::symmetric(12, 10))
        .show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.horizontal_top(|ui| {
                ui.vertical(|ui| {
                    ui.label(
                        RichText::new(tr!("WHAT TO DO", "ЧТО СДЕЛАТЬ"))
                            .size(8.3)
                            .color(FAINT)
                            .family(theme::semibold_family()),
                    );
                    ui.add(
                        Label::new(RichText::new(advice).size(8.6).color(TEXT)).wrap(),
                    );
                });
                if show_vram {
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        if action_button(
                            ui,
                            theme::Icon::Search,
                            tr!("Open “VRAM”", "Открыть «Видеопамять»"),
                            theme::accent(),
                            Color32::from_rgb(0x0b, 0x10, 0x06),
                            true,
                            Vec2::new(176.0, 32.0),
                        ) {
                            clicked = true;
                        }
                    });
                }
            });
        });
    clicked
}

fn stutter_empty_detail(ui: &mut Ui, text: &str) {
    theme::card(ui, |ui| {
        ui.add_space(28.0);
        ui.vertical_centered(|ui| {
            ui.label(
                RichText::new(text)
                    .size(12.0)
                    .color(MUTED)
                    .family(theme::semibold_family()),
            );
            ui.add_space(4.0);
            ui.label(
                RichText::new(tr!(
                    "Events appear automatically while capture is running.",
                    "События появляются автоматически во время захвата."
                ))
                .size(8.5)
                .color(FAINT),
            );
        });
        ui.add_space(28.0);
    });
}

fn vram_stat_card(ui: &mut Ui, title: &str, value: &str, sub: &str, color: Color32) {
    theme::card(ui, |ui| {
        ui.label(
            RichText::new(title)
                .size(8.2)
                .color(FAINT)
                .family(theme::semibold_family()),
        );
        ui.label(
            RichText::new(value)
                .size(21.0)
                .color(color)
                .family(theme::numeric_family()),
        );
        ui.add(
            Label::new(RichText::new(sub).size(8.0).color(MUTED)).truncate(),
        );
    });
}

fn vram_row_ui(
    ui: &mut Ui,
    process: &vram::ProcessVram,
    icon_texture: Option<&egui::TextureHandle>,
    blocked: bool,
    watched: bool,
    threshold: u64,
    columns: VramColumns,
    pending: &mut VramPendingActions,
) {
    let above = process.mb > threshold;
    let reason = vram::protected_reason(&process.name, process.exe.as_deref());
    let can_manage = reason.is_none();
    let value_color = if above { RED } else { TEXT };

    Frame::NONE
        .fill(theme::CARD3)
        .corner_radius(CornerRadius::same(9))
        .inner_margin(Margin::symmetric(9, 6))
        .show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.horizontal_top(|ui| {
                ui.spacing_mut().item_spacing.x = columns.gap;

                ui.allocate_ui_with_layout(
                    Vec2::new(columns.process, 40.0),
                    Layout::left_to_right(Align::Center),
                    |ui| {
                        vram_process_icon(ui, icon_texture);
                        ui.add_space(2.0);
                        ui.vertical(|ui| {
                            let text_width = (columns.process - 30.0).max(40.0);
                            ui.set_width(text_width);
                            let name_font = FontId::new(10.4, theme::semibold_family());
                            let pid_text = format!("PID {}", process.pid);
                            let pid_font = FontId::new(8.2, FontFamily::Monospace);
                            let pid_width = ui
                                .painter()
                                .layout_no_wrap(pid_text.clone(), pid_font.clone(), FAINT)
                                .size()
                                .x;
                            let name_avail = (text_width - pid_width - 5.0).max(30.0);
                            let name_width = ui
                                .painter()
                                .layout_no_wrap(process.name.clone(), name_font.clone(), TEXT)
                                .size()
                                .x;
                            let name_elided = name_width > name_avail;
                            ui.horizontal(|ui| {
                                ui.spacing_mut().item_spacing.x = 4.0;
                                let name_response = ui.add_sized(
                                    [name_avail, 16.0],
                                    Label::new(
                                        RichText::new(&process.name)
                                            .font(name_font)
                                            .color(TEXT),
                                    )
                                    .truncate()
                                    .show_tooltip_when_elided(false)
                                    .sense(if name_elided {
                                        Sense::click()
                                    } else {
                                        Sense::hover()
                                    }),
                                );
                                if name_elided {
                                    attach_full_text_tooltip(name_response, &process.name);
                                }
                                ui.label(
                                    RichText::new(pid_text).font(pid_font).color(FAINT),
                                );
                            });

                            let path = process.exe.as_deref();
                            let path_text = path.unwrap_or(tr!("process path unavailable", "путь процесса недоступен"));
                            let path_font = FontId::new(8.0, FontFamily::Monospace);
                            let path_width = ui
                                .painter()
                                .layout_no_wrap(path_text.to_owned(), path_font, FAINT)
                                .size()
                                .x;
                            let path_avail = ui.available_width().max(30.0);
                            let path_elided = path.is_some() && path_width > path_avail;
                            let path_response = ui.add(
                                Label::new(
                                    RichText::new(path_text)
                                        .size(8.0)
                                        .color(FAINT)
                                        .family(FontFamily::Monospace),
                                )
                                .truncate()
                                .show_tooltip_when_elided(false)
                                .sense(if path_elided {
                                    Sense::click()
                                } else {
                                    Sense::hover()
                                }),
                            );
                            if path_elided
                                && let Some(path) = path
                            {
                                attach_full_text_tooltip(path_response, path);
                            }
                        });
                    },
                );

                ui.allocate_ui_with_layout(
                    Vec2::new(columns.vram, 40.0),
                    Layout::top_down(Align::LEFT),
                    |ui| {
                        ui.label(
                            RichText::new(vram::format_mb(process.mb))
                                .size(12.5)
                                .color(value_color)
                                .family(theme::numeric_family()),
                        );
                        if above {
                            ui.label(RichText::new(tr!("above threshold", "выше порога")).size(7.4).color(RED));
                        } else if !can_manage {
                            ui.label(
                                RichText::new(tr!("system process", "системный процесс"))
                                    .size(7.4)
                                    .color(FAINT),
                            );
                        }
                    },
                );

                ui.allocate_ui_with_layout(
                    Vec2::new(columns.watch, 40.0),
                    Layout::left_to_right(Align::Center),
                    |ui| {
                        ui.add_space((columns.watch - 36.0) * 0.5);
                        let mut watch_on = watched;
                        let watch = ui.add_enabled_ui(can_manage, |ui| {
                            theme::switch_color(ui, &mut watch_on, theme::accent())
                        });
                        let watch_changed = watch.inner;
                        let watch_response = watch.response;
                        if !can_manage {
                            watch_response.on_disabled_hover_text(
                                reason.unwrap_or(tr!("action forbidden", "действие запрещено")),
                            );
                        }
                        if watch_changed {
                            pending.watch = Some((process.name.clone(), watch_on));
                        }
                    },
                );

                ui.allocate_ui_with_layout(
                    Vec2::new(columns.actions, 40.0),
                    Layout::right_to_left(Align::Center),
                    |ui| {
                        let can_block =
                            vram::can_block(&process.name, process.exe.as_deref());
                        let block_label = if blocked {
                            tr!("Unblock", "Разблокировать")
                        } else {
                            tr!("Block…", "Заблокировать…")
                        };
                        let block_color = if blocked { GREEN } else { AMBER };
                        let mut block_response =
                            vram_button(ui, block_label, block_color, 112.0, can_block);
                        if !can_block {
                            let hint = if !can_manage {
                                reason.unwrap_or(tr!("action forbidden", "действие запрещено"))
                            } else {
                                tr!("administrator rights required", "нужен запуск от админа")
                            };
                            block_response = block_response.on_disabled_hover_text(hint);
                        }
                        if block_response.clicked() {
                            if blocked {
                                pending.unblock = Some(process.name.clone());
                            } else if let Some(exe) = &process.exe {
                                pending.block = Some((exe.clone(), process.name.clone()));
                            }
                        }

                        let mut kill_response =
                            vram_button(ui, tr!("Kill", "Убить"), RED, 62.0, can_manage);
                        if !can_manage {
                            kill_response = kill_response
                                .on_disabled_hover_text(reason.unwrap_or(tr!("action forbidden", "действие запрещено")));
                        }
                        if kill_response.clicked() {
                            pending.kill = Some((process.pid, process.name.clone()));
                        }
                    },
                );
            });
        });
}

fn vram_process_icon(ui: &mut Ui, texture: Option<&egui::TextureHandle>) {
    let (rect, _) = ui.allocate_exact_size(Vec2::splat(25.0), Sense::hover());
    let painter = ui.painter();
    if let Some(texture) = texture {
        painter.image(
            texture.id(),
            rect.shrink(1.0),
            Rect::from_min_max(egui::pos2(0.0, 0.0), egui::pos2(1.0, 1.0)),
            Color32::WHITE,
        );
    } else {
        painter.rect_filled(rect, CornerRadius::same(7), Color32::from_rgb(0x1c, 0x24, 0x2e));
        theme::paint_icon(
            &painter.with_clip_rect(rect),
            rect.shrink(6.0),
            theme::Icon::Layers,
            MUTED,
            1.2,
        );
    }
}

fn vram_button(
    ui: &mut Ui,
    label: &str,
    color: Color32,
    width: f32,
    enabled: bool,
) -> egui::Response {
    let text_color = if enabled { color } else { FAINT };
    let button = Button::new(
        RichText::new(label)
            .size(9.0)
            .color(text_color)
            .family(theme::semibold_family()),
    )
    .fill(if enabled {
        theme::with_alpha(color, 14)
    } else {
        theme::CARD3
    })
    .stroke(Stroke::new(
        1.0,
        if enabled {
            theme::with_alpha(color, 80)
        } else {
            theme::BORDER_SOFT
        },
    ))
    .corner_radius(CornerRadius::same(7))
    .min_size(Vec2::new(width, 26.0));
    ui.add_enabled(enabled, button)
}

fn attach_full_text_tooltip(response: egui::Response, text: &str) -> egui::Response {
    if !response.hovered() && !response.has_focus() {
        return response;
    }
    let text = text.to_owned();
    if response.hovered() {
        egui::Tooltip::for_enabled(&response)
            .width(470.0)
            .show(|ui| tooltip_text(ui, &text));
    } else {
        egui::Tooltip::for_widget(&response)
            .width(470.0)
            .show(|ui| tooltip_text(ui, &text));
    }
    response
}

fn tooltip_text(ui: &mut Ui, text: &str) {
    ui.set_max_width(440.0);
    ui.add(
        Label::new(
            RichText::new(text)
                .size(9.0)
                .color(TEXT)
                .family(FontFamily::Monospace),
        )
        .wrap(),
    );
}

fn action_button(
    ui: &mut Ui,
    icon: theme::Icon,
    label: &str,
    fill: Color32,
    text: Color32,
    enabled: bool,
    size: Vec2,
) -> bool {
    let (rect, response) = ui.allocate_exact_size(size, Sense::click());
    let hovered = response.hovered() && enabled;
    let painter = ui.painter();
    painter.rect_filled(
        rect,
        CornerRadius::same(8),
        if !enabled {
            CARD2
        } else if hovered {
            theme::mix(fill, Color32::WHITE, 0.10)
        } else {
            fill
        },
    );
    let fg = if enabled { text } else { MUTED };
    let galley = painter.layout_no_wrap(
        label.to_owned(),
        FontId::new(10.0, theme::semibold_family()),
        fg,
    );
    let icon_w = 11.0;
    let gap = 6.0;
    let total = icon_w + gap + galley.size().x;
    let left = rect.center().x - total / 2.0;
    theme::paint_icon(
        painter,
        Rect::from_center_size(
            egui::pos2(left + icon_w / 2.0, rect.center().y),
            Vec2::splat(icon_w),
        ),
        icon,
        fg,
        1.5,
    );
    painter.galley(
        egui::pos2(left + icon_w + gap, rect.center().y - galley.size().y / 2.0),
        galley,
        fg,
    );
    if hovered {
        ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
    }
    enabled && response.clicked()
}

fn icon_button(ui: &mut Ui, icon: theme::Icon, size: f32) -> bool {
    let (rect, response) = ui.allocate_exact_size(Vec2::splat(size), Sense::click());
    let painter = ui.painter();
    painter.rect_filled(
        rect,
        CornerRadius::same(7),
        if response.hovered() {
            CARD2
        } else {
            theme::CARD3
        },
    );
    painter.rect_stroke(
        rect,
        CornerRadius::same(7),
        Stroke::new(1.0, BORDER),
        egui::StrokeKind::Inside,
    );
    theme::paint_icon(
        &painter.with_clip_rect(rect),
        Rect::from_center_size(rect.center(), Vec2::splat(size * 0.46)),
        icon,
        if response.hovered() { TEXT } else { MUTED },
        1.5,
    );
    if response.hovered() {
        ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
    }
    response.clicked()
}

fn top_pill(ui: &mut Ui, icon: Option<theme::Icon>, text: &str, strong: bool) {
    let icon_space = if icon.is_some() { 15.0 } else { 10.0 };
    let width = text.chars().count() as f32 * 5.2 + icon_space + 12.0;
    let (rect, _) = ui.allocate_exact_size(Vec2::new(width, 23.0), Sense::hover());
    let painter = ui.painter();
    painter.rect_filled(rect, CornerRadius::same(6), CARD);
    painter.rect_stroke(
        rect,
        CornerRadius::same(6),
        Stroke::new(1.0, BORDER),
        egui::StrokeKind::Inside,
    );
    let mut x = rect.left() + 8.0;
    if let Some(icon) = icon {
        theme::paint_icon(
            painter,
            Rect::from_center_size(egui::pos2(x + 5.0, rect.center().y), Vec2::splat(11.0)),
            icon,
            if strong { MUTED } else { FAINT },
            1.3,
        );
        x += 13.0;
    } else {
        painter.circle_filled(egui::pos2(x + 3.0, rect.center().y), 2.3, theme::GREEN);
        x += 10.0;
    }
    painter.text(
        egui::pos2(x, rect.center().y),
        Align2::LEFT_CENTER,
        text,
        FontId::new(8.2, theme::semibold_family()),
        if strong {
            Color32::from_rgb(0xdf, 0xe7, 0xf0)
        } else {
            MUTED
        },
    );
}

fn tokens_button(ui: &mut Ui) -> bool {
    let width = ui.available_width();
    let (rect, response) = ui.allocate_exact_size(Vec2::new(width, 30.0), Sense::click());
    let painter = ui.painter();
    painter.rect_filled(
        rect,
        CornerRadius::same(8),
        if response.hovered() {
            CARD2
        } else {
            theme::CARD3
        },
    );
    painter.rect_stroke(
        rect,
        CornerRadius::same(8),
        Stroke::new(1.0, BORDER),
        egui::StrokeKind::Inside,
    );
    theme::paint_icon(
        painter,
        Rect::from_center_size(
            egui::pos2(rect.left() + 15.0, rect.center().y),
            Vec2::splat(12.0),
        ),
        theme::Icon::Sliders,
        if response.hovered() {
            theme::accent()
        } else {
            MUTED
        },
        1.4,
    );
    painter.text(
        egui::pos2(rect.left() + 28.0, rect.center().y),
        Align2::LEFT_CENTER,
        tr!("Design tokens", "Токены дизайна"),
        FontId::new(9.0, FontFamily::Proportional),
        MUTED,
    );
    if response.hovered() {
        ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
    }
    response.clicked()
}

fn token_section(ui: &mut Ui, title: &str) {
    ui.label(
        RichText::new(title)
            .size(8.0)
            .color(FAINT)
            .family(theme::semibold_family()),
    );
    ui.add_space(3.0);
}

fn token_row(ui: &mut Ui, color: Color32, name: &str, hex: &str) {
    ui.horizontal(|ui| {
        let (swatch, _) = ui.allocate_exact_size(Vec2::splat(13.0), Sense::hover());
        ui.painter()
            .rect_filled(swatch, CornerRadius::same(3), color);
        ui.painter().rect_stroke(
            swatch,
            CornerRadius::same(3),
            Stroke::new(1.0, BORDER),
            egui::StrokeKind::Inside,
        );
        ui.label(RichText::new(name).size(9.0).color(MUTED));
        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
            ui.label(
                RichText::new(hex)
                    .size(8.0)
                    .color(FAINT)
                    .family(FontFamily::Monospace),
            );
        });
    });
    ui.add_space(1.0);
}

fn overlay_pad(font_size: f32) -> f32 {
    (font_size * 0.16).clamp(3.0, 6.0)
}

fn layout_overlay_segments(ui: &mut Ui, segments: &[OverlaySegment]) -> Arc<egui::Galley> {
    let mut job = egui::text::LayoutJob::default();
    for segment in segments {
        job.append(
            &segment.text,
            0.0,
            egui::TextFormat {
                font_id: FontId::new(segment.size, theme::overlay_font()),
                color: segment.color,
                ..Default::default()
            },
        );
    }
    ui.fonts_mut(|fonts| fonts.layout_job(job))
}

fn layout_overlay(ui: &mut Ui, lines: &[OverlayLine], pad: f32) -> OverlayLayout {
    const RIGHT_GAP: f32 = 12.0;
    let mut entries = Vec::with_capacity(lines.len());
    let mut max_width = 0.0f32;
    for line in lines {
        let left = if line.segments.is_empty() {
            None
        } else {
            Some(layout_overlay_segments(ui, &line.segments))
        };
        let right = line
            .right
            .as_ref()
            .map(|segment| layout_overlay_segments(ui, std::slice::from_ref(segment)));
        let left_width = left.as_ref().map(|galley| galley.size().x).unwrap_or(0.0);
        let right_width = right.as_ref().map(|galley| galley.size().x).unwrap_or(0.0);
        let width = line.indent
            + left_width
            + if right.is_some() {
                RIGHT_GAP + right_width
            } else {
                0.0
            };
        max_width = max_width.max(width);
        let height = left
            .as_ref()
            .map(|galley| galley.size().y)
            .unwrap_or(0.0)
            .max(
                right
                    .as_ref()
                    .map(|galley| galley.size().y)
                    .unwrap_or(0.0),
            );
        entries.push(OverlayLineLayout {
            left,
            right,
            indent: line.indent,
            gap_before: line.gap_before,
            height,
        });
    }
    let mut height = 0.0f32;
    for (index, line) in entries.iter().enumerate() {
        if index > 0 {
            height += line.gap_before;
        }
        height += line.height;
    }
    OverlayLayout {
        lines: entries,
        width: (max_width + pad * 2.0).max(80.0),
        height: (height + pad * 2.0).max(26.0),
    }
}

fn paint_overlay_layout(
    painter: &egui::Painter,
    origin: egui::Pos2,
    layout: &OverlayLayout,
    pad: f32,
    opacity: f32,
) {
    let panel = Rect::from_min_size(origin, Vec2::new(layout.width, layout.height));
    let accent = theme::accent();
    if opacity > 0.0 {
        painter.rect_filled(
            panel,
            CornerRadius::same(7),
            Color32::from_black_alpha((120.0 * opacity) as u8),
        );
        painter.rect_stroke(
            panel,
            CornerRadius::same(7),
            Stroke::new(
                1.0,
                Color32::from_rgba_unmultiplied(
                    accent.r(),
                    accent.g(),
                    accent.b(),
                    (100.0 * opacity) as u8,
                ),
            ),
            egui::StrokeKind::Inside,
        );
    }
    let mut y = origin.y + pad;
    for (index, line) in layout.lines.iter().enumerate() {
        if index > 0 {
            y += line.gap_before;
        }
        if let Some(left) = &line.left {
            painter.galley(
                egui::pos2(origin.x + pad + line.indent, y),
                left.clone(),
                Color32::WHITE,
            );
        }
        if let Some(right) = &line.right {
            let x = origin.x + layout.width - pad - right.size().x;
            let right_y = y + (line.height - right.size().y) * 0.5;
            painter.galley(egui::pos2(x, right_y), right.clone(), Color32::WHITE);
        }
        y += line.height;
    }
}

fn paint_overlay_notice(
    painter: &egui::Painter,
    origin: egui::Pos2,
    scale: f32,
    text: &str,
    opacity: f32,
) {
    let font = FontId::new((10.5 * scale).max(7.0), theme::semibold_family());
    let galley = painter.layout_no_wrap(text.to_owned(), font, Color32::WHITE);
    let pad = Vec2::new(9.0 * scale, 4.0 * scale);
    let rect = Rect::from_min_size(
        origin + Vec2::new(8.0 * scale, 3.0 * scale),
        galley.size() + pad * 2.0,
    );
    let radius = CornerRadius::same((7.0 * scale).round().max(2.0) as u8);
    if opacity > 0.0 {
        painter.rect_filled(
            rect,
            radius,
            Color32::from_rgba_unmultiplied(
                0x2b,
                0x12,
                0x15,
                (235.0 * opacity).round().clamp(0.0, 255.0) as u8,
            ),
        );
        painter.rect_stroke(
            rect,
            radius,
            Stroke::new(
                1.0,
                theme::with_alpha(theme::RED, (170.0 * opacity).round().clamp(0.0, 255.0) as u8),
            ),
            egui::StrokeKind::Inside,
        );
        painter.galley(rect.min + pad, galley, Color32::WHITE);
    } else {
        // At 0% the background is removed entirely: text keeps a dark outline.
        let text_pos = rect.min + pad;
        for offset in [
            Vec2::new(-1.0, 0.0),
            Vec2::new(1.0, 0.0),
            Vec2::new(0.0, -1.0),
            Vec2::new(0.0, 1.0),
        ] {
            painter.galley(text_pos + offset, galley.clone(), Color32::BLACK);
        }
        painter.galley(text_pos, galley, Color32::WHITE);
    }
}

fn paint_overlay_watch_line(
    painter: &egui::Painter,
    pos: egui::Pos2,
    scale: f32,
    text: &str,
    background_alpha: u8,
) {
    let font = FontId::new((10.0 * scale).max(6.5), FontFamily::Monospace);
    let color = Color32::from_rgb(0x9f, 0xe8, 0xcf);
    let galley = painter.layout_no_wrap(text.to_owned(), font, color);
    let pad = Vec2::new(7.0 * scale, 3.0 * scale);
    let rect = Rect::from_min_size(pos, galley.size() + pad * 2.0);
    let radius = CornerRadius::same((6.0 * scale).round().max(2.0) as u8);
    painter.rect_filled(
        rect,
        radius,
        style_color(0x0b, 0x10, 0x15, background_alpha),
    );
    if background_alpha > 0 {
        painter.rect_stroke(
            rect,
            radius,
            Stroke::new(
                1.0,
                style_color(0x4f, 0xd1, 0xa5, (background_alpha as f32 * 0.30) as u8),
            ),
            egui::StrokeKind::Inside,
        );
    }
    painter.galley(rect.min + pad, galley, color);
}

fn text_w_value(painter: &egui::Painter, text: &str, size: f32, scale: f32) -> f32 {
    painter
        .layout_no_wrap(text.to_owned(), style_value_font(size, scale), Color32::WHITE)
        .size()
        .x
        / scale
}

fn text_w_label(
    painter: &egui::Painter,
    text: &str,
    size: f32,
    scale: f32,
    bold: bool,
) -> f32 {
    painter
        .layout_no_wrap(text.to_owned(), style_font(size, scale, bold), Color32::WHITE)
        .size()
        .x
        / scale
}

fn metric_temp(value: Option<f32>) -> String {
    value
        .map(|value| format!("{value:.0}°C"))
        .unwrap_or_else(|| tr!("n/a", "н/д").to_owned())
}

fn metric_mhz(value: Option<f32>) -> String {
    value
        .map(|value| tr_fmt!("{value:.0} MHz", "{value:.0} МГц"))
        .unwrap_or_else(|| tr!("n/a MHz", "н/д МГц").to_owned())
}

fn metric_power(value: Option<f32>) -> String {
    value
        .filter(|value| *value > 0.0)
        .map(|value| tr_fmt!("{value:.0} W", "{value:.0} Вт"))
        .unwrap_or_else(|| tr!("n/a", "н/д").to_owned())
}

fn metric_voltage(value: Option<f32>) -> Option<String> {
    value
        .filter(|value| *value > 0.0)
        .map(|value| tr_fmt!("{value:.2} V", "{value:.2} В"))
}

fn overlay_cpu_clock_text(average: Option<f32>, maximum: Option<f32>) -> String {
    match (average, maximum) {
        (Some(average), Some(maximum)) if (average - maximum).abs() >= 1.0 => {
            tr_fmt!("{average:.0} / {maximum:.0} MHz", "{average:.0} / {maximum:.0} МГц")
        }
        (Some(average), _) => tr_fmt!("{average:.0} MHz", "{average:.0} МГц"),
        _ => tr!("n/a MHz", "н/д МГц").to_owned(),
    }
}

fn panel_load_text(value: Option<f32>) -> String {
    value
        .map(|value| format!("{value:.0}%"))
        .unwrap_or_else(|| tr!("n/a", "н/д").to_owned())
}

fn panel_cpu_metrics(data: &OverlayData, vis: &OverlayVisibility) -> Option<String> {
    let mut parts = Vec::new();
    if vis.cpu_temp {
        parts.push(metric_temp(data.cpu_temp));
    }
    if vis.cpu_mhz {
        parts.push(overlay_cpu_clock_text(data.cpu_mhz, data.cpu_mhz_max));
    }
    if vis.cpu_power {
        parts.push(metric_power(data.cpu_power));
    }
    if parts.is_empty() {
        None
    } else {
        Some(parts.join("  ·  "))
    }
}

fn panel_gpu_metrics(data: &OverlayData, vis: &OverlayVisibility) -> Option<String> {
    let mut parts = Vec::new();
    if vis.gpu_temp {
        parts.push(metric_temp(data.gpu_temp));
    }
    if vis.gpu_hotspot {
        parts.push(format!("hotspot {}", metric_temp(data.hotspot)));
    }
    if vis.gpu_mhz {
        parts.push(metric_mhz(data.gpu_clock));
    }
    if vis.gpu_power {
        parts.push(metric_power(data.gpu_power));
    }
    if vis.gpu_voltage {
        if let Some(value) = metric_voltage(data.gpu_voltage) {
            parts.push(value);
        }
    }
    if parts.is_empty() {
        None
    } else {
        Some(parts.join("  ·  "))
    }
}

fn panel_vram_text(data: &OverlayData, vis: &OverlayVisibility) -> String {
    let mut text = match (data.vram_used, data.vram_total) {
        (Some(used), Some(total)) if total > 0.0 => tr_fmt!(
            "{:.1} / {:.1} GB · {:.0}%", "{:.1} / {:.1} ГБ · {:.0}%",
            used / 1024.0,
            total / 1024.0,
            used / total * 100.0
        ),
        (_, Some(total)) if total > 0.0 => tr_fmt!("{:.1} GB", "{:.1} ГБ", total / 1024.0),
        _ => tr!("n/a", "н/д").to_owned(),
    };
    if vis.vram_temp {
        if let Some(value) = data.vram_temp.filter(|value| *value > 0.0) {
            text.push_str(&format!(" · {value:.0}°C"));
        }
    }
    if vis.vram_mhz {
        if let Some(value) = data.gpu_memory_clock.filter(|value| *value > 0.0) {
            text.push_str(&tr_fmt!(" · {value:.0} MHz", " · {value:.0} МГц"));
        }
    }
    text
}

fn panel_ram_text(data: &OverlayData) -> String {
    if data.ram_total_gb > 0.0 {
        tr_fmt!(
            "{:.1} / {:.0} GB · {:.0}%", "{:.1} / {:.0} ГБ · {:.0}%",
            data.ram_used_gb, data.ram_total_gb, data.ram_load
        )
    } else {
        tr!("n/a", "н/д").to_owned()
    }
}

fn panel_ram_speed(data: &OverlayData) -> String {
    if !data.ram_name.is_empty() && data.ram_name.chars().all(|ch| ch.is_ascii_digit()) {
        tr_fmt!("{} MHz", "{} МГц", data.ram_name)
    } else if data.ram_name.contains(tr!("MHz", "МГц")) {
        data.ram_name.clone()
    } else if data.ram_speed_mhz > 0 {
        tr_fmt!("{} MHz", "{} МГц", data.ram_speed_mhz)
    } else {
        String::new()
    }
}

fn panel_block_height(scale: f32, has_metrics: bool) -> f32 {
    if has_metrics {
        86.0 * scale
    } else {
        52.0 * scale
    }
}

struct PanelGeometry {
    width: f32,
    height: f32,
    cpu_y: Option<f32>,
    gpu_y: Option<f32>,
    vram_y: Option<f32>,
    ram_y: Option<f32>,
}

impl PanelGeometry {
    fn size(&self, scale: f32) -> Vec2 {
        Vec2::new(self.width * scale, self.height * scale)
    }
}

fn panel_geometry(
    painter: &egui::Painter,
    scale: f32,
    data: &OverlayData,
    vis: &OverlayVisibility,
) -> PanelGeometry {
    let cpu_metrics = panel_cpu_metrics(data, vis);
    let gpu_metrics = panel_gpu_metrics(data, vis);
    let vram_text = panel_vram_text(data, vis);
    let ram_text = panel_ram_text(data);
    let ram_speed = panel_ram_speed(data);

    let fps_w = text_w_value(painter, &format!("{:.0}", data.fps), 100.0, scale);
    let fps_label_w = text_w_label(painter, &data.fps_label, 24.0, scale, false);
    let frame_w = text_w_value(painter, &format!("{:.1}", data.frame_ms), 44.0, scale)
        + 26.0
        + text_w_label(painter, tr!("ms", "мс"), 20.0, scale, false)
        + 22.0;
    let low01_title = if data.low01_label.trim().eq_ignore_ascii_case("0.1% LOW") {
        tr_fmt!("{} · stutters", "{} · фризы", data.low01_label)
    } else {
        data.low01_label.clone()
    };
    let low1_card_w = text_w_label(painter, &data.low1_label, 15.0, scale, false)
        .max(text_w_value(painter, &overlay_low_text(data.low1), 42.0, scale))
        + 32.0;
    let low01_card_w = text_w_label(painter, &low01_title, 15.0, scale, false)
        .max(text_w_value(painter, &overlay_low_text(data.low01), 42.0, scale))
        + 32.0;
    let mut width = (low1_card_w + low01_card_w + 18.0 + 32.0).max(360.0);
    width = width.max(22.0 + fps_w + 23.0 + fps_label_w + 22.0);
    width = width.max(22.0 + frame_w + 22.0);
    width = width.max(2.0 * 150.0 + 18.0 + 32.0);

    if vis.cpu {
        let title = 18.0
            + text_w_label(painter, "CPU", 24.0, scale, true)
            + 4.0
            + text_w_label(painter, &data.cpu_name, 24.0, scale, false)
            + 12.0
            + text_w_value(painter, &format!("{:.0}%", data.cpu_load), 26.0, scale)
            + 18.0;
        width = width.max(title);
        if let Some(metrics) = &cpu_metrics {
            width = width.max(32.0 + text_w_value(painter, metrics, 20.0, scale));
        }
    }
    if vis.gpu {
        let title = 18.0
            + text_w_label(painter, "GPU", 24.0, scale, true)
            + 4.0
            + text_w_label(painter, &data.gpu_name, 24.0, scale, false)
            + 12.0
            + text_w_value(painter, &panel_load_text(data.gpu_load), 26.0, scale)
            + 18.0;
        width = width.max(title);
        if let Some(metrics) = &gpu_metrics {
            width = width.max(32.0 + text_w_value(painter, metrics, 20.0, scale));
        }
    }
    if vis.vram {
        width = width.max(
            18.0
                + text_w_label(painter, "VRAM", 24.0, scale, true)
                + 12.0
                + text_w_value(painter, &vram_text, 24.0, scale)
                + 18.0,
        );
    }
    if vis.ram {
        let speed_w = if ram_speed.is_empty() {
            0.0
        } else {
            8.0 + text_w_label(painter, &ram_speed, 20.0, scale, false)
        };
        width = width.max(
            18.0
                + text_w_label(painter, "RAM", 24.0, scale, true)
                + speed_w
                + 12.0
                + text_w_value(painter, &ram_text, 24.0, scale)
                + 18.0,
        );
    }
    let width = width.clamp(360.0, 900.0);

    let header_h = 380.0;
    let gap = 22.0;
    let mut y = header_h;
    let mut cpu_y = None;
    let mut gpu_y = None;
    let mut vram_y = None;
    let mut ram_y = None;
    let mut any = false;
    if vis.cpu {
        cpu_y = Some(y);
        y += panel_block_height(scale, cpu_metrics.is_some()) / scale + gap;
        any = true;
    }
    if vis.gpu {
        gpu_y = Some(y);
        y += panel_block_height(scale, gpu_metrics.is_some()) / scale + gap;
        any = true;
    }
    if vis.vram {
        vram_y = Some(y);
        y += 56.0 + gap;
        any = true;
    }
    if vis.ram {
        ram_y = Some(y);
        y += 56.0 + gap;
        any = true;
    }
    let height = if any { y - gap + 16.0 } else { header_h + 16.0 };

    PanelGeometry {
        width,
        height,
        cpu_y,
        gpu_y,
        vram_y,
        ram_y,
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum CompactColumnKind {
    Cpu,
    Gpu,
    Vram,
    Ram,
}

struct CompactColumn {
    kind: CompactColumnKind,
    x: f32,
}

struct CompactGeometry {
    width: f32,
    height: f32,
    sep1_x: f32,
    frame_x: f32,
    lows_x: f32,
    low_col_w: f32,
    sep2_x: f32,
    cpu_x: Option<f32>,
    gpu_x: Option<f32>,
    right_x: Option<f32>,
    right_w: f32,
    row2_y: f32,
    row3_y: Option<f32>,
    bottom: Vec<CompactColumn>,
}

impl CompactGeometry {
    fn size(&self, scale: f32) -> Vec2 {
        Vec2::new(self.width * scale, self.height * scale)
    }
}

fn compact_cpu_details(data: &OverlayData, vis: &OverlayVisibility) -> String {
    let mut parts = Vec::new();
    if vis.cpu_temp {
        parts.push(metric_temp(data.cpu_temp));
    }
    if vis.cpu_power {
        parts.push(metric_power(data.cpu_power));
    }
    parts.join("  ·  ")
}

fn compact_gpu_details(data: &OverlayData, vis: &OverlayVisibility) -> String {
    let mut parts = Vec::new();
    if vis.gpu_temp {
        parts.push(metric_temp(data.gpu_temp));
    }
    if vis.gpu_power {
        parts.push(metric_power(data.gpu_power));
    }
    if vis.gpu_voltage {
        if let Some(value) = metric_voltage(data.gpu_voltage) {
            parts.push(value);
        }
    }
    parts.join("  ·  ")
}

fn compact_gpu_bottom(data: &OverlayData, vis: &OverlayVisibility) -> String {
    let mut parts = Vec::new();
    if vis.gpu_mhz {
        parts.push(metric_mhz(data.gpu_clock));
    }
    if vis.gpu_hotspot {
        parts.push(format!("hotspot {}", metric_temp(data.hotspot)));
    }
    parts.join("  ·  ")
}

fn compact_vram_right(data: &OverlayData, vis: &OverlayVisibility) -> String {
    let mut text = match (data.vram_used, data.vram_total) {
        (Some(used), Some(total)) if total > 0.0 => {
            format!("{:.1}/{:.1}", used / 1024.0, total / 1024.0)
        }
        _ => tr!("n/a", "н/д").to_owned(),
    };
    if vis.vram_temp {
        if let Some(value) = data.vram_temp.filter(|value| *value > 0.0) {
            text.push_str(&format!(" · {value:.0}°C"));
        }
    }
    text
}

fn compact_ram_right(data: &OverlayData) -> String {
    if data.ram_total_gb > 0.0 {
        format!("{:.1}/{:.0}", data.ram_used_gb, data.ram_total_gb)
    } else {
        tr!("n/a", "н/д").to_owned()
    }
}

fn compact_ram_bottom(data: &OverlayData) -> String {
    if data.ram_name.contains(tr!("MHz", "МГц")) {
        data.ram_name.clone()
    } else if !data.ram_name.is_empty() && data.ram_name.chars().all(|ch| ch.is_ascii_digit()) {
        tr_fmt!("DDR4 {} MHz", "DDR4 {} МГц", data.ram_name)
    } else if data.ram_speed_mhz > 0 {
        tr_fmt!("DDR4 {} MHz", "DDR4 {} МГц", data.ram_speed_mhz)
    } else if data.ram_name.trim().is_empty() {
        tr!("n/a", "н/д").to_owned()
    } else {
        data.ram_name.clone()
    }
}

fn compact_geometry(
    painter: &egui::Painter,
    scale: f32,
    data: &OverlayData,
    vis: &OverlayVisibility,
) -> CompactGeometry {
    let margin = 18.0;
    let fps_w = (text_w_value(painter, &format!("{:.0}", data.fps), 30.0, scale)
        + 9.0
        + text_w_label(painter, &data.fps_label, 11.0, scale, false))
    .max(56.0);
    let sep1_x = margin + fps_w;
    let frame_x = sep1_x + 22.0;
    let frame_text = tr_fmt!("{:.1}  ms", "{:.1}  мс", data.frame_ms);
    let frame_w = text_w_value(painter, &frame_text, 15.5, scale)
        .max(text_w_label(painter, tr!("frame", "кадр"), 10.0, scale, false));
    let lows_x = frame_x + frame_w + 18.0;

    let low1_label = if data.low1_label.eq_ignore_ascii_case("1% low") {
        "1% low".to_owned()
    } else {
        data.low1_label.clone()
    };
    let low01_label = if data.low01_label.eq_ignore_ascii_case("0.1% low") {
        "0.1% low".to_owned()
    } else {
        data.low01_label.clone()
    };
    let low1_w = text_w_value(painter, &overlay_low_text(data.low1), 14.0, scale)
        .max(text_w_label(painter, &low1_label, 9.5, scale, false));
    let low01_w = text_w_value(painter, &overlay_low_text(data.low01), 14.0, scale)
        .max(text_w_label(painter, &low01_label, 9.5, scale, false));
    let low_col_w = low1_w.max(low01_w);
    let lows_w = low_col_w * 2.0 + 10.0;
    let sep2_x = lows_x + lows_w;

    let cpu_details = compact_cpu_details(data, vis);
    let cpu_header_w = text_w_label(painter, "CPU", 12.0, scale, true)
        + 4.0
        + text_w_value(painter, &format!("{:.0}%", data.cpu_load), 13.0, scale);
    let cpu_text_w = cpu_header_w.max(text_w_label(painter, &cpu_details, 11.0, scale, false));
    let cpu_block_w = 50.0 + cpu_text_w;
    let mut x = sep2_x + 18.0;
    let cpu_x = if vis.cpu {
        let value = x;
        x += cpu_block_w + 14.0;
        Some(value)
    } else {
        None
    };

    let gpu_details = compact_gpu_details(data, vis);
    let gpu_header_w = text_w_label(painter, "GPU", 12.0, scale, true)
        + 4.0
        + text_w_value(painter, &panel_load_text(data.gpu_load), 13.0, scale);
    let gpu_text_w = gpu_header_w.max(text_w_label(painter, &gpu_details, 11.0, scale, false));
    let gpu_block_w = 50.0 + gpu_text_w;
    let gpu_x = if vis.gpu {
        let value = x;
        x += gpu_block_w + 14.0;
        Some(value)
    } else {
        None
    };

    let vram_right = compact_vram_right(data, vis);
    let ram_right = compact_ram_right(data);
    let right_w = if vis.vram || vis.ram {
        let mut value = 100.0f32;
        if vis.vram {
            value = value.max(
                text_w_label(painter, "VRAM", 9.5, scale, false)
                    + 8.0
                    + text_w_value(painter, &vram_right, 11.5, scale),
            );
        }
        if vis.ram {
            value = value.max(
                text_w_label(painter, "RAM", 9.5, scale, false)
                    + 8.0
                    + text_w_value(painter, &ram_right, 11.5, scale),
            );
        }
        value
    } else {
        0.0
    };
    let top_total = if right_w > 0.0 {
        x + 14.0 + right_w + margin
    } else {
        x + margin
    };

    let mut bottom_specs: Vec<(CompactColumnKind, String, String, Color32)> = Vec::new();
    let vram_color = Color32::from_rgb(0xc9, 0xa6, 0xff);
    let ram_color = Color32::from_rgb(0x7c, 0xf0, 0xc2);
    if vis.cpu {
        let value = if vis.cpu_mhz {
            overlay_cpu_clock_text(data.cpu_mhz, data.cpu_mhz_max)
        } else {
            String::new()
        };
        bottom_specs.push((
            CompactColumnKind::Cpu,
            data.cpu_name.to_uppercase(),
            value,
            Color32::from_rgb(0x7d, 0xb8, 0xff),
        ));
    }
    if vis.gpu {
        bottom_specs.push((
            CompactColumnKind::Gpu,
            data.gpu_name.to_uppercase(),
            compact_gpu_bottom(data, vis),
            Color32::from_rgb(0xff, 0x8f, 0xa8),
        ));
    }
    if vis.vram {
        let value = if vis.vram_mhz {
            data.gpu_memory_clock
                .filter(|value| *value > 0.0)
                .map(|value| tr_fmt!("{value:.0} MHz", "{value:.0} МГц"))
                .unwrap_or_default()
        } else {
            String::new()
        };
        bottom_specs.push((
            CompactColumnKind::Vram,
            "VRAM".to_owned(),
            value,
            vram_color,
        ));
    }
    if vis.ram {
        bottom_specs.push((
            CompactColumnKind::Ram,
            "RAM".to_owned(),
            compact_ram_bottom(data),
            ram_color,
        ));
    }
    let mut bottom = Vec::new();
    let mut bx = margin;
    for (kind, header, value, _) in bottom_specs {
        let width = text_w_label(painter, &header, 11.5, scale, true)
            .max(text_w_value(painter, &value, 13.0, scale))
            + 6.0;
        bottom.push(CompactColumn {
            kind,
            x: bx,
        });
        bx += width + 24.0;
    }
    let bottom_total = if bottom.is_empty() {
        0.0
    } else {
        bx - 24.0 + margin
    };

    let width = top_total.max(bottom_total).max(300.0).min(1000.0);
    let right_x = if right_w > 0.0 {
        Some(width - margin - right_w)
    } else {
        None
    };
    let row2_y = 72.0;
    let row3_y = if bottom.is_empty() { None } else { Some(122.0) };
    let height = if bottom.is_empty() { 109.0 } else { 171.0 };

    CompactGeometry {
        width,
        height,
        sep1_x,
        frame_x,
        lows_x,
        low_col_w,
        sep2_x,
        cpu_x,
        gpu_x,
        right_x,
        right_w,
        row2_y,
        row3_y,
        bottom,
    }
}

fn style_alpha(opacity: f32) -> u8 {
    (255.0 * opacity).round().clamp(0.0, 255.0) as u8
}

fn style_font(size: f32, scale: f32, bold: bool) -> FontId {
    FontId::new(
        size * scale,
        if bold {
            theme::semibold_family()
        } else {
            FontFamily::Proportional
        },
    )
}

fn style_value_font(size: f32, scale: f32) -> FontId {
    FontId::new(size * scale, theme::numeric_family())
}

fn style_color(r: u8, g: u8, b: u8, alpha: u8) -> Color32 {
    Color32::from_rgba_unmultiplied(r, g, b, alpha)
}

fn paint_style_bar(
    painter: &egui::Painter,
    rect: Rect,
    fraction: f32,
    fill: Color32,
    track: Color32,
    radius: u8,
) {
    painter.rect_filled(rect, CornerRadius::same(radius), track);
    let fraction = fraction.clamp(0.0, 1.0);
    if fraction > 0.0 {
        let filled = Rect::from_min_size(
            rect.min,
            Vec2::new((rect.width() * fraction).max(radius as f32 * 1.2), rect.height()),
        );
        painter.rect_filled(filled, CornerRadius::same(radius), fill);
    }
}

fn paint_style_ring(
    painter: &egui::Painter,
    center: egui::Pos2,
    radius: f32,
    thickness: f32,
    fraction: f32,
    color: Color32,
    track: Color32,
) {
    painter.circle_stroke(center, radius, Stroke::new(thickness, track));
    let fraction = fraction.clamp(0.0, 1.0);
    if fraction <= 0.001 {
        return;
    }
    let start = -std::f32::consts::FRAC_PI_2;
    let sweep = fraction * std::f32::consts::TAU;
    let steps = (fraction * 72.0).ceil().max(4.0) as usize;
    let mut points = Vec::with_capacity(steps + 1);
    for index in 0..=steps {
        let angle = start + sweep * index as f32 / steps as f32;
        points.push(center + Vec2::angled(angle) * radius);
    }
    painter.add(egui::Shape::line(points, Stroke::new(thickness, color)));
}

fn demo_overlay_series(n: usize, base: f32, amplitude: f32, peak_at: f32, peak: f32) -> Vec<f32> {
    (0..n)
        .map(|index| {
            let t = index as f32 / (n.max(2) - 1) as f32;
            let wave = (t * 137.0).sin() * amplitude + (t * 31.0 + 1.0).sin() * amplitude * 0.5;
            let bump = (-((t - peak_at) * 34.0).powi(2)).exp() * peak;
            base + wave + bump
        })
        .collect()
}

fn paint_style_spark(
    painter: &egui::Painter,
    rect: Rect,
    values: &[f32],
    color: Color32,
    width: f32,
    peak_color: Color32,
    show_peak: bool,
    fixed_max: Option<f32>,
    peak_radius: f32,
) {
    if values.len() < 2 {
        return;
    }
    let (min, max) = if let Some(fixed) = fixed_max {
        (0.0, fixed.max(0.001))
    } else {
        let mut min = f32::INFINITY;
        let mut max = f32::NEG_INFINITY;
        for value in values {
            min = min.min(*value);
            max = max.max(*value);
        }
        if !min.is_finite() || !max.is_finite() {
            return;
        }
        if (max - min).abs() < 0.001 {
            max = min + 1.0;
        }
        let pad = (max - min) * 0.08;
        (min - pad, max + pad)
    };
    let span = (max - min).max(0.001);
    let mut points = Vec::with_capacity(values.len());
    let mut peak_index = 0usize;
    for (index, value) in values.iter().enumerate() {
        let x = rect.left() + rect.width() * index as f32 / (values.len() - 1) as f32;
        let y = rect.bottom() - rect.height() * ((*value - min) / span).clamp(0.0, 1.0);
        points.push(egui::pos2(x, y));
        if *value > values[peak_index] {
            peak_index = index;
        }
    }
    painter.add(egui::Shape::line(points.clone(), Stroke::new(width, color)));
    if show_peak {
        painter.circle_filled(points[peak_index], peak_radius, peak_color);
    }
}

fn paint_panel_overlay(
    painter: &egui::Painter,
    origin: egui::Pos2,
    scale: f32,
    data: &OverlayData,
    opacity: f32,
    history: &VecDeque<f32>,
    preview: bool,
    vis: &OverlayVisibility,
    geometry: &PanelGeometry,
) {
    let background_alpha = style_alpha(opacity);
    let p = |x: f32, y: f32| origin + Vec2::new(x * scale, y * scale);
    let cr = |value: f32| CornerRadius::same((value * scale).round().max(0.0) as u8);
    let c = |r: u8, g: u8, b: u8| style_color(r, g, b, 255);
    let bgc = |r: u8, g: u8, b: u8| style_color(r, g, b, background_alpha);
    let accent = c(0x4f, 0xd1, 0xa5);
    let white = c(0xc9, 0xd1, 0xdc);
    let muted = c(0xa3, 0xad, 0xbb);
    let line = bgc(0x23, 0x28, 0x2e);
    let cpu_color = c(0x6d, 0xb3, 0xff);
    let gpu_color = c(0xff, 0x7f, 0x73);
    let vram_color = c(0xbe, 0x9b, 0xff);
    let ram_color = c(0x4f, 0xd1, 0xa5);
    let amber = c(0xf5, 0x9e, 0x0b);
    let dashed = bgc(0x21, 0x26, 0x2c);

    let panel = Rect::from_min_size(origin, geometry.size(scale));
    painter.rect_filled(panel, cr(20.0), bgc(0x11, 0x16, 0x1d));

    let fps_galley = painter.layout_no_wrap(
        format!("{:.0}", data.fps),
        style_value_font(100.0, scale),
        accent,
    );
    painter.galley(p(22.0, -4.0), fps_galley.clone(), accent);
    painter.text(
        p(22.0 + fps_galley.size().x / scale + 23.0, 76.0),
        Align2::LEFT_TOP,
        &data.fps_label,
        style_font(24.0, scale, false),
        muted,
    );

    let frame_galley = painter.layout_no_wrap(
        format!("{:.1}", data.frame_ms),
        style_value_font(44.0, scale),
        white,
    );
    let unit_galley =
        painter.layout_no_wrap(tr!("ms", "мс").to_owned(), style_font(20.0, scale, false), muted);
    let unit_x = panel.right() - 22.0 * scale - unit_galley.size().x;
    let frame_x = unit_x - 26.0 * scale - frame_galley.size().x;
    painter.galley(
        egui::pos2(frame_x, origin.y + 36.0 * scale),
        frame_galley,
        white,
    );
    painter.galley(
        egui::pos2(unit_x, origin.y + 57.0 * scale),
        unit_galley,
        muted,
    );
    painter.text(
        p(geometry.width - 20.0, 92.0),
        Align2::RIGHT_TOP,
        tr!("frame time", "время кадра"),
        style_font(18.0, scale, false),
        muted,
    );

    let chart = Rect::from_min_max(p(16.0, 141.0), p(geometry.width - 16.0, 216.0));
    painter.rect_stroke(
        chart,
        CornerRadius::ZERO,
        Stroke::new(1.0, bgc(0x1e, 0x5c, 0xa2)),
        egui::StrokeKind::Inside,
    );
    let average_y = 216.0 - 75.0 * (data.frame_ms as f32 / 25.0).clamp(0.0, 1.0);
    painter.extend(egui::Shape::dashed_line(
        &[p(18.0, average_y), p(geometry.width - 18.0, average_y)],
        Stroke::new(1.0, dashed),
        (5.0 * scale).max(1.0),
        (6.0 * scale).max(1.0),
    ));
    let values: Vec<f32> = if preview {
        demo_overlay_series(120, 12.2, 0.8, 0.585, 10.0)
    } else {
        history_tail(history, 120)
            .into_iter()
            .filter(|value| *value > 0.0)
            .collect()
    };
    paint_style_spark(
        painter,
        Rect::from_min_max(p(18.0, 142.0), p(geometry.width - 18.0, 214.0)),
        &values,
        accent,
        2.0 * scale,
        amber,
        true,
        Some(25.0),
        4.5 * scale,
    );

    let card_gap = 18.0;
    let card_w = (geometry.width - 32.0 - card_gap) / 2.0;
    let left_card = Rect::from_min_max(p(16.0, 242.0), p(16.0 + card_w, 337.0));
    let right_card = Rect::from_min_max(
        p(16.0 + card_w + card_gap, 242.0),
        p(16.0 + card_w * 2.0 + card_gap, 337.0),
    );
    painter.rect_filled(left_card, cr(16.0), bgc(0x1f, 0x22, 0x2a));
    painter.rect_filled(right_card, cr(16.0), bgc(0x32, 0x2b, 0x1d));
    painter.rect_stroke(
        right_card,
        cr(16.0),
        Stroke::new(1.0, bgc(0x76, 0x5b, 0x1d)),
        egui::StrokeKind::Inside,
    );
    let low01_title = if data.low01_label.trim().eq_ignore_ascii_case("0.1% LOW") {
        tr_fmt!("{} · stutters", "{} · фризы", data.low01_label)
    } else {
        data.low01_label.clone()
    };
    let right_left = right_card.left() + 16.0 * scale;
    let right_top = origin.y + 254.0 * scale;
    painter.text(
        p(32.0, 254.0),
        Align2::LEFT_TOP,
        &data.low1_label,
        style_font(15.0, scale, false),
        muted,
    );
    painter.text(
        p(32.0, 272.0),
        Align2::LEFT_TOP,
        overlay_low_text(data.low1),
        style_value_font(42.0, scale),
        white,
    );
    painter.text(
        egui::pos2(right_left, right_top),
        Align2::LEFT_TOP,
        &low01_title,
        style_font(15.0, scale, false),
        amber,
    );
    painter.text(
        egui::pos2(right_left, origin.y + 272.0 * scale),
        Align2::LEFT_TOP,
        overlay_low_text(data.low01),
        style_value_font(42.0, scale),
        amber,
    );

    painter.line_segment(
        [p(16.0, 366.0), p(geometry.width - 16.0, 366.0)],
        Stroke::new(1.0, line),
    );

    if let Some(y) = geometry.cpu_y {
        let cpu_word =
            painter.layout_no_wrap("CPU".to_owned(), style_font(24.0, scale, true), cpu_color);
        painter.galley(p(18.0, y), cpu_word.clone(), cpu_color);
        painter.text(
            p(18.0 + cpu_word.size().x / scale + 4.0, y),
            Align2::LEFT_TOP,
            &data.cpu_name,
            style_font(24.0, scale, false),
            white,
        );
        painter.text(
            p(geometry.width - 18.0, y - 2.0),
            Align2::RIGHT_TOP,
            format!("{:.0}%", data.cpu_load),
            style_value_font(26.0, scale),
            white,
        );
        paint_style_bar(
            painter,
            Rect::from_min_max(p(16.0, y + 40.0), p(geometry.width - 16.0, y + 50.0)),
            data.cpu_load / 100.0,
            cpu_color,
            line,
            5,
        );
        if let Some(metrics) = panel_cpu_metrics(data, vis) {
            painter.text(
                p(16.0, y + 58.0),
                Align2::LEFT_TOP,
                metrics,
                style_value_font(20.0, scale),
                white,
            );
        }
    }

    if let Some(y) = geometry.gpu_y {
        let gpu_word =
            painter.layout_no_wrap("GPU".to_owned(), style_font(24.0, scale, true), gpu_color);
        painter.galley(p(18.0, y), gpu_word.clone(), gpu_color);
        painter.text(
            p(18.0 + gpu_word.size().x / scale + 4.0, y),
            Align2::LEFT_TOP,
            &data.gpu_name,
            style_font(24.0, scale, false),
            white,
        );
        painter.text(
            p(geometry.width - 18.0, y - 2.0),
            Align2::RIGHT_TOP,
            panel_load_text(data.gpu_load),
            style_value_font(26.0, scale),
            white,
        );
        paint_style_bar(
            painter,
            Rect::from_min_max(p(16.0, y + 40.0), p(geometry.width - 16.0, y + 50.0)),
            data.gpu_load.unwrap_or(0.0) / 100.0,
            gpu_color,
            line,
            5,
        );
        if let Some(metrics) = panel_gpu_metrics(data, vis) {
            painter.text(
                p(16.0, y + 58.0),
                Align2::LEFT_TOP,
                metrics,
                style_value_font(20.0, scale),
                white,
            );
        }
    }

    if let Some(y) = geometry.vram_y {
        painter.text(
            p(18.0, y),
            Align2::LEFT_TOP,
            "VRAM",
            style_font(24.0, scale, true),
            vram_color,
        );
        painter.text(
            p(geometry.width - 18.0, y - 2.0),
            Align2::RIGHT_TOP,
            panel_vram_text(data, vis),
            style_value_font(24.0, scale),
            white,
        );
        let percent = match (data.vram_used, data.vram_total) {
            (Some(used), Some(total)) if total > 0.0 => used / total,
            _ => 0.0,
        };
        paint_style_bar(
            painter,
            Rect::from_min_max(p(16.0, y + 40.0), p(geometry.width - 16.0, y + 50.0)),
            percent,
            vram_color,
            line,
            5,
        );
    }

    if let Some(y) = geometry.ram_y {
        let ram_word =
            painter.layout_no_wrap("RAM".to_owned(), style_font(24.0, scale, true), ram_color);
        painter.galley(p(18.0, y), ram_word.clone(), ram_color);
        let speed = panel_ram_speed(data);
        if !speed.is_empty() {
            painter.text(
                p(18.0 + ram_word.size().x / scale + 4.0, y + 3.0),
                Align2::LEFT_TOP,
                speed,
                style_font(20.0, scale, false),
                white,
            );
        }
        painter.text(
            p(geometry.width - 18.0, y - 2.0),
            Align2::RIGHT_TOP,
            panel_ram_text(data),
            style_value_font(24.0, scale),
            white,
        );
        paint_style_bar(
            painter,
            Rect::from_min_max(p(16.0, y + 40.0), p(geometry.width - 16.0, y + 50.0)),
            data.ram_load / 100.0,
            ram_color,
            line,
            5,
        );
    }
}

fn paint_compact_overlay(
    painter: &egui::Painter,
    origin: egui::Pos2,
    scale: f32,
    data: &OverlayData,
    opacity: f32,
    history: &VecDeque<f32>,
    preview: bool,
    vis: &OverlayVisibility,
    geometry: &CompactGeometry,
) {
    let background_alpha = style_alpha(opacity);
    let p = |x: f32, y: f32| origin + Vec2::new(x * scale, y * scale);
    let cr = |value: f32| CornerRadius::same((value * scale).round().max(0.0) as u8);
    let c = |r: u8, g: u8, b: u8| style_color(r, g, b, 255);
    let bgc = |r: u8, g: u8, b: u8| style_color(r, g, b, background_alpha);
    let accent = c(0x7c, 0xf0, 0xc2);
    let white = c(0xeb, 0xed, 0xf3);
    let muted = c(0xae, 0xb5, 0xc7);
    let bg = bgc(0x13, 0x11, 0x27);
    let line = bgc(0x2d, 0x2c, 0x3b);
    let track = bgc(0x2b, 0x2a, 0x3a);
    let cpu_color = c(0x7d, 0xb8, 0xff);
    let gpu_color = c(0xff, 0x8f, 0xa8);
    let vram_color = c(0xc9, 0xa6, 0xff);
    let ram_color = accent;
    let amber = c(0xff, 0xc2, 0x4d);
    let dash_alpha = (background_alpha as f32 * 0.42).round().clamp(0.0, 255.0) as u8;
    let dash = style_color(0xff, 0xc2, 0x4d, dash_alpha);

    let row1 = Rect::from_min_max(p(0.0, 0.0), p(geometry.width, 59.0));
    painter.rect_filled(row1, cr(20.0), bg);

    let fps_galley = painter.layout_no_wrap(
        format!("{:.0}", data.fps),
        style_value_font(30.0, scale),
        accent,
    );
    painter.galley(p(19.0, 5.0), fps_galley.clone(), accent);
    painter.text(
        p(19.0 + fps_galley.size().x / scale + 9.0, 26.5),
        Align2::LEFT_TOP,
        &data.fps_label,
        style_font(11.0, scale, false),
        muted,
    );
    painter.line_segment(
        [p(geometry.sep1_x, 8.0), p(geometry.sep1_x, 51.0)],
        Stroke::new(1.0, line),
    );

    painter.text(
        p(geometry.frame_x, 8.0),
        Align2::LEFT_TOP,
        tr_fmt!("{:.1}  ms", "{:.1}  мс", data.frame_ms),
        style_value_font(15.5, scale),
        white,
    );
    painter.text(
        p(geometry.frame_x, 29.0),
        Align2::LEFT_TOP,
        tr!("frame", "кадр"),
        style_font(10.0, scale, false),
        muted,
    );

    let low1_label = if data.low1_label.eq_ignore_ascii_case("1% low") {
        "1% low".to_owned()
    } else {
        data.low1_label.clone()
    };
    let low01_label = if data.low01_label.eq_ignore_ascii_case("0.1% low") {
        "0.1% low".to_owned()
    } else {
        data.low01_label.clone()
    };
    painter.text(
        p(geometry.lows_x, 9.0),
        Align2::LEFT_TOP,
        overlay_low_text(data.low1),
        style_value_font(14.0, scale),
        white,
    );
    painter.text(
        p(geometry.lows_x, 29.0),
        Align2::LEFT_TOP,
        &low1_label,
        style_font(9.5, scale, false),
        muted,
    );
    let low01_x = geometry.lows_x + geometry.low_col_w + 10.0;
    painter.text(
        p(low01_x, 9.0),
        Align2::LEFT_TOP,
        overlay_low_text(data.low01),
        style_value_font(14.0, scale),
        amber,
    );
    painter.text(
        p(low01_x, 29.0),
        Align2::LEFT_TOP,
        &low01_label,
        style_font(9.5, scale, false),
        amber,
    );
    if vis.cpu || vis.gpu || vis.vram || vis.ram {
        painter.line_segment(
            [p(geometry.sep2_x, 8.0), p(geometry.sep2_x, 51.0)],
            Stroke::new(1.0, line),
        );
    }

    if let Some(x) = geometry.cpu_x {
        let center = p(x + 20.0, 29.5);
        paint_style_ring(painter, center, 20.0 * scale, 3.5 * scale, data.cpu_load / 100.0, cpu_color, track);
        let word_x = x + 50.0;
        let cpu_word =
            painter.layout_no_wrap("CPU".to_owned(), style_font(12.0, scale, true), white);
        painter.galley(p(word_x, 10.0), cpu_word.clone(), white);
        painter.text(
            p(word_x + cpu_word.size().x / scale + 4.0, 10.0),
            Align2::LEFT_TOP,
            format!("{:.0}%", data.cpu_load),
            style_value_font(13.0, scale),
            white,
        );
        let details = compact_cpu_details(data, vis);
        if !details.is_empty() {
            painter.text(
                p(word_x, 28.0),
                Align2::LEFT_TOP,
                details,
                style_font(11.0, scale, false),
                muted,
            );
        }
    }

    if let Some(x) = geometry.gpu_x {
        let center = p(x + 20.0, 29.5);
        paint_style_ring(
            painter,
            center,
            20.0 * scale,
            3.5 * scale,
            data.gpu_load.unwrap_or(0.0) / 100.0,
            gpu_color,
            track,
        );
        let word_x = x + 50.0;
        let gpu_word =
            painter.layout_no_wrap("GPU".to_owned(), style_font(12.0, scale, true), white);
        painter.galley(p(word_x, 10.0), gpu_word.clone(), white);
        painter.text(
            p(word_x + gpu_word.size().x / scale + 4.0, 10.0),
            Align2::LEFT_TOP,
            panel_load_text(data.gpu_load),
            style_value_font(13.0, scale),
            white,
        );
        let details = compact_gpu_details(data, vis);
        if !details.is_empty() {
            painter.text(
                p(word_x, 28.0),
                Align2::LEFT_TOP,
                details,
                style_font(11.0, scale, false),
                muted,
            );
        }
    }

    if let Some(right_x) = geometry.right_x {
        let rows = if vis.vram && vis.ram {
            vec![(true, 2.5), (false, 28.5)]
        } else if vis.vram {
            vec![(true, 16.0)]
        } else {
            vec![(false, 16.0)]
        };
        for (is_vram, y) in rows {
            let (label, value, color) = if is_vram {
                ("VRAM", compact_vram_right(data, vis), vram_color)
            } else {
                ("RAM", compact_ram_right(data), ram_color)
            };
            painter.text(
                p(right_x, y),
                Align2::LEFT_TOP,
                label,
                style_font(9.5, scale, false),
                muted,
            );
            painter.text(
                p(right_x + geometry.right_w, y),
                Align2::RIGHT_TOP,
                value,
                style_value_font(11.5, scale),
                white,
            );
            let percent = if is_vram {
                match (data.vram_used, data.vram_total) {
                    (Some(used), Some(total)) if total > 0.0 => used / total,
                    _ => 0.0,
                }
            } else {
                data.ram_load / 100.0
            };
            paint_style_bar(
                painter,
                Rect::from_min_max(
                    p(right_x, y + 19.0),
                    p(right_x + geometry.right_w, y + 22.0),
                ),
                percent,
                color,
                track,
                2,
            );
        }
    }

    let row2 = Rect::from_min_max(p(0.0, geometry.row2_y), p(geometry.width, 109.0));
    painter.rect_filled(row2, cr(18.0), bg);
    painter.text(
        p(18.0, 82.0),
        Align2::LEFT_TOP,
        tr!("FRAME", "КАДР"),
        style_font(10.5, scale, true),
        accent,
    );
    let graph = Rect::from_min_max(
        p(63.0, 77.0),
        p(geometry.width - 178.0, 104.0),
    );
    let frame_values: Vec<f32> = if preview {
        demo_overlay_series(96, 13.0, 0.9, 0.53, 9.5)
    } else {
        history_tail(history, 120)
            .into_iter()
            .filter(|value| *value > 0.0)
            .collect()
    };
    let budget_y = 104.0 - 27.0 * (16.7 / 25.0);
    painter.extend(egui::Shape::dashed_line(
        &[p(63.0, budget_y), p(geometry.width - 178.0, budget_y)],
        Stroke::new(1.0, dash),
        (4.0 * scale).max(1.0),
        (5.0 * scale).max(1.0),
    ));
    paint_style_spark(
        painter,
        graph,
        &frame_values,
        accent,
        1.8 * scale,
        amber,
        true,
        Some(25.0),
        2.6 * scale,
    );
    let peak = frame_values
        .iter()
        .copied()
        .fold(f32::NEG_INFINITY, f32::max)
        .max(data.frame_ms as f32);
    let y = p(0.0, 79.0).y;
    let peak_galley = painter.layout_no_wrap(
        tr_fmt!("·  peak {peak:.1}", "·  пик {peak:.1}"),
        style_value_font(13.5, scale),
        amber,
    );
    painter.galley(
        egui::pos2(p(geometry.width - 46.0, 79.0).x - peak_galley.size().x, y),
        peak_galley,
        amber,
    );
    let frame_num = format!("{:.1}", data.frame_ms);
    let spaced_num = frame_num
        .chars()
        .map(|ch| ch.to_string())
        .collect::<Vec<_>>()
        .join("\u{2009}");
    let frame_galley = painter.layout_no_wrap(
        tr_fmt!("{spaced_num}  ms", "{spaced_num}  мс"),
        style_value_font(13.5, scale),
        white,
    );
    painter.galley(
        egui::pos2(p(geometry.width - 107.0, 79.0).x - frame_galley.size().x, y),
        frame_galley,
        white,
    );

    if let Some(row3_y) = geometry.row3_y {
        let row3 = Rect::from_min_max(
            p(0.0, row3_y),
            p(geometry.width, row3_y + 49.0),
        );
        painter.rect_filled(row3, cr(18.0), bg);
        for column in &geometry.bottom {
            let header_y = row3_y + 7.0;
            let value_y = row3_y + 20.0;
            let (color, header, value) = match column.kind {
                CompactColumnKind::Cpu => (
                    cpu_color,
                    data.cpu_name.to_uppercase(),
                    if vis.cpu_mhz {
                        overlay_cpu_clock_text(data.cpu_mhz, data.cpu_mhz_max)
                    } else {
                        String::new()
                    },
                ),
                CompactColumnKind::Gpu => (
                    gpu_color,
                    data.gpu_name.to_uppercase(),
                    compact_gpu_bottom(data, vis),
                ),
                CompactColumnKind::Vram => (
                    vram_color,
                    "VRAM".to_owned(),
                    if vis.vram_mhz {
                        data.gpu_memory_clock
                            .filter(|value| *value > 0.0)
                            .map(|value| tr_fmt!("{value:.0} MHz", "{value:.0} МГц"))
                            .unwrap_or_default()
                    } else {
                        String::new()
                    },
                ),
                CompactColumnKind::Ram => {
                    (ram_color, "RAM".to_owned(), compact_ram_bottom(data))
                }
            };
            painter.text(
                p(column.x, header_y),
                Align2::LEFT_TOP,
                header,
                style_font(11.5, scale, true),
                color,
            );
            if !value.is_empty() {
                painter.text(
                    p(column.x, value_y),
                    Align2::LEFT_TOP,
                    value,
                    style_value_font(13.0, scale),
                    white,
                );
            }
        }
    }
}

fn short_fps(value: f64) -> String {
    if value < 10.0 {
        format!("{:.1}", value)
    } else {
        format!("{:.0}", value)
    }
}

fn overlay_low_text(value: f64) -> String {
    if value > 0.0 {
        short_fps(value)
    } else {
        "—".to_owned()
    }
}

fn strip_vendor(name: &str) -> String {
    let name = name.trim();
    for prefix in ["AMD ", "NVIDIA ", "Intel(R) ", "Intel "] {
        if let Some(rest) = name.strip_prefix(prefix) {
            return rest.trim().to_owned();
        }
    }
    name.to_owned()
}

fn app_x(cfg: &Config) -> f32 {
    cfg.x as f32
}

fn app_y(cfg: &Config) -> f32 {
    cfg.y as f32
}

fn overlay_viewport_id() -> ViewportId {
    ViewportId::from_hash_of(OVERLAY_VIEWPORT)
}

