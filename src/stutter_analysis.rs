//! Cause engine for the stutter page.
//!
//! Every check answers one question with numbers from the same event window.
//! A missing source is "no data"; only real measurements can be "not the
//! cause". Disk, driver and background programs must explain more than half
//! of the delay before they become a cause. VRAM, RAM and temperatures are
//! context only.

use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use crate::stutter::{
    Cause, Certainty, Check, CheckRule, CheckStatus, EventSample, SOURCE_DRIVER, SOURCE_MEMORY,
    SOURCE_PROCESSES, SOURCE_SENSORS,
};
use crate::stutter_etw::FileOp;

pub struct AnalysisInput<'a> {
    pub manual: bool,
    pub duration_ms: f32,
    pub median_ms: f32,
    pub frame_ms: f32,
    pub display_ms: f32,
    pub cpu_busy_ms: f32,
    pub cpu_wait_ms: f32,
    pub gpu_busy_ms: f32,
    pub gpu_wait_ms: f32,
    pub process_id: u32,
    /// Start of the measured freeze on the same monotonic clock as `ops`.
    pub event_from: Instant,
    pub samples: &'a [EventSample],
    pub ops: &'a [FileOp],
    pub log: &'a EventLogData,
    pub etw_available: bool,
}

pub struct AnalysisResult {
    pub cause: Cause,
    pub certainty: Certainty,
    pub checks: Vec<Check>,
}

#[derive(Clone, Copy, Debug, Default)]
pub struct EventLogData {
    pub checked: bool,
    pub error: Option<&'static str>,
    pub tdr: bool,
    pub whea: bool,
    pub power: bool,
    pub disk_error: bool,
}

#[derive(Clone, Debug)]
struct LogRecord {
    unix_ms: u64,
    id: u32,
    provider: String,
}

#[derive(Default)]
pub struct EventLogCache {
    at: Option<Instant>,
    records: Vec<LogRecord>,
    checked: bool,
    error: Option<&'static str>,
}

/// Query the System log at most once every 10 s; an event only needs entries
/// within 15 s of it, so one query serves a burst of freezes.
pub fn system_events(unix_ms: u64, cache: &mut EventLogCache) -> EventLogData {
    let stale = cache
        .at
        .map(|at| at.elapsed() > Duration::from_secs(10))
        .unwrap_or(true);
    if stale {
        cache.at = Some(Instant::now());
        match query_system_log() {
            Ok(records) => {
                cache.records = records;
                cache.checked = true;
                cache.error = None;
            }
            Err(error) => {
                cache.records.clear();
                cache.checked = false;
                cache.error = Some(error);
            }
        }
    }
    let mut data = EventLogData {
        checked: cache.checked,
        error: cache.error,
        ..EventLogData::default()
    };
    for record in &cache.records {
        if record.unix_ms.abs_diff(unix_ms) > 15_000 {
            continue;
        }
        let provider = record.provider.to_ascii_lowercase();
        if record.id == 4101 || provider == "display" {
            data.tdr = true;
        }
        if provider.contains("whea") && matches!(record.id, 17 | 18 | 19 | 47) {
            data.whea = true;
        }
        if provider.contains("kernel-power") && record.id == 41 {
            data.power = true;
        }
        if matches!(record.id, 55 | 98 | 129 | 153 | 157)
            || provider == "disk"
            || provider == "ntfs"
            || provider == "volmgr"
            || provider == "storahci"
        {
            data.disk_error = true;
        }
    }
    data
}

fn query_system_log() -> Result<Vec<LogRecord>, &'static str> {
    let filter = "*[System[((EventID=41) or (EventID=17) or (EventID=18) or (EventID=19) or (EventID=47) or (EventID=4101) or (EventID=55) or (EventID=98) or (EventID=129) or (EventID=153) or (EventID=157)) and TimeCreated[timediff(@SystemTime) <= 300000]]]";
    let mut command = Command::new("wevtutil");
    command
        .args(["qe", "System", "/q:", filter, "/c:60", "/rd:true", "/f:xml"])
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        command.creation_flags(0x0800_0000);
    }
    let output = command.output().map_err(|_| "wevtutil unavailable")?;
    if !output.status.success() {
        return Err("event log access denied");
    }
    let text = decode_text(&output.stdout);
    Ok(parse_events(&text))
}

fn decode_text(bytes: &[u8]) -> String {
    if bytes.len() > 2 && bytes[0] == 0xFF && bytes[1] == 0xFE {
        let units: Vec<u16> = bytes[2..]
            .chunks_exact(2)
            .map(|pair| u16::from_le_bytes([pair[0], pair[1]]))
            .collect();
        return String::from_utf16_lossy(&units);
    }
    if bytes.iter().take(64).filter(|byte| **byte == 0).count() > 8 {
        let units: Vec<u16> = bytes
            .chunks_exact(2)
            .map(|pair| u16::from_le_bytes([pair[0], pair[1]]))
            .collect();
        return String::from_utf16_lossy(&units);
    }
    String::from_utf8_lossy(bytes).into_owned()
}

fn parse_events(text: &str) -> Vec<LogRecord> {
    let mut records = Vec::new();
    for block in text.split("<Event ").skip(1) {
        let Some(time) = quoted_after(block, "SystemTime") else {
            continue;
        };
        let Some(unix_ms) = parse_unix_ms(time) else {
            continue;
        };
        let Some(id) = tag_value(block, "EventID") else {
            continue;
        };
        let provider = block
            .find("<Provider ")
            .and_then(|at| quoted_after(&block[at..], "Name"))
            .unwrap_or_default()
            .to_owned();
        records.push(LogRecord {
            unix_ms,
            id,
            provider,
        });
    }
    records
}

/// Read an XML attribute value written with either `"` or `'` quotes.
fn quoted_after<'a>(text: &'a str, marker: &str) -> Option<&'a str> {
    let at = text.find(marker)?;
    let rest = text[at + marker.len()..].trim_start();
    let rest = rest.strip_prefix('=')?.trim_start();
    let quote = rest.chars().next()?;
    if quote != '"' && quote != '\'' {
        return None;
    }
    let body = &rest[quote.len_utf8()..];
    let end = body.find(quote)?;
    Some(&body[..end])
}

fn tag_value(block: &str, tag: &str) -> Option<u32> {
    let open = format!("<{tag}");
    let close = format!("</{tag}>");
    let at = block.find(&open)?;
    let rest = &block[at + open.len()..];
    let start = rest.find('>')? + 1;
    let end = rest[start..].find(&close)? + start;
    rest[start..end].trim().parse().ok()
}

fn parse_unix_ms(text: &str) -> Option<u64> {
    let (date, time) = text.split_once('T')?;
    let mut parts = date.split('-');
    let year: i64 = parts.next()?.parse().ok()?;
    let month: i64 = parts.next()?.parse().ok()?;
    let day: i64 = parts.next()?.parse().ok()?;
    if !(1..=12).contains(&month) || !(1..=31).contains(&day) {
        return None;
    }
    let mut time = time.trim_end_matches('Z');
    let mut offset_secs = 0i64;
    if let Some(index) = time.rfind(['+', '-']) {
        if index > 8 {
            let sign = if &time[index..index + 1] == "+" {
                1
            } else {
                -1
            };
            let offset = &time[index + 1..];
            let mut pieces = offset.split(':');
            let hours: i64 = pieces.next()?.parse().ok()?;
            let minutes: i64 = pieces.next().and_then(|v| v.parse().ok()).unwrap_or(0);
            offset_secs = sign * (hours * 3600 + minutes * 60);
            time = &time[..index];
        }
    }
    let (clock, fraction) = time.split_once('.').unwrap_or((time, ""));
    let mut pieces = clock.split(':');
    let hour: i64 = pieces.next()?.parse().ok()?;
    let minute: i64 = pieces.next()?.parse().ok()?;
    let second: i64 = pieces.next()?.parse().ok()?;
    let millis: u64 = fraction
        .chars()
        .take(3)
        .collect::<String>()
        .parse()
        .unwrap_or(0);
    let days = days_from_civil(year, month, day);
    let seconds = days * 86_400 + hour * 3600 + minute * 60 + second - offset_secs;
    if seconds < 0 {
        return None;
    }
    Some(seconds as u64 * 1000 + millis)
}

fn days_from_civil(year: i64, month: i64, day: i64) -> i64 {
    let year = if month <= 2 { year - 1 } else { year };
    let era = if year >= 0 { year } else { year - 399 } / 400;
    let yoe = year - era * 400;
    let month = month + if month > 2 { -3 } else { 9 };
    let doy = (153 * month + 2) / 5 + day - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + doe - 719_468
}

pub fn analyze(input: &AnalysisInput<'_>) -> AnalysisResult {
    let duration = input.duration_ms.max(input.display_ms).max(0.1);
    let event_start = input
        .samples
        .iter()
        .position(|sample| sample.t_ms >= 0)
        .unwrap_or(0);
    let baseline = &input.samples[..event_start.min(input.samples.len())];
    let has_cpu = input.samples.iter().any(|sample| sample.cpu_busy_ms > 0.01);
    let has_gpu = input.samples.iter().any(|sample| sample.gpu_busy_ms > 0.01);
    let has_sensors = input
        .samples
        .iter()
        .any(|sample| sample.has(SOURCE_SENSORS));
    let has_processes = input
        .samples
        .iter()
        .any(|sample| sample.has(SOURCE_PROCESSES));
    let has_driver = input.samples.iter().any(|sample| sample.has(SOURCE_DRIVER));

    let display = input.display_ms.max(0.1);
    let cpu_ratio = (input.cpu_busy_ms / display).clamp(0.0, 2.0);
    let gpu_ratio = (input.gpu_busy_ms / display).clamp(0.0, 2.0);
    let normal_cpu = median(
        baseline
            .iter()
            .filter(|sample| sample.frame_ms > 0.1)
            .map(|sample| (sample.cpu_busy_ms / sample.frame_ms).clamp(0.0, 2.0)),
    );
    let normal_gpu = median(
        baseline
            .iter()
            .filter(|sample| sample.frame_ms > 0.1)
            .map(|sample| (sample.gpu_busy_ms / sample.frame_ms).clamp(0.0, 2.0)),
    );
    // "Above normal" needs a measured baseline; without one the check stays
    // open instead of blaming the CPU/GPU by default.
    let has_cpu_baseline =
        normal_cpu > 0.0 && baseline.iter().any(|sample| sample.cpu_busy_ms > 0.01);
    let has_gpu_baseline =
        normal_gpu > 0.0 && baseline.iter().any(|sample| sample.gpu_busy_ms > 0.01);

    let (disk_overlap, disk_max_op, disk_name) = disk_evidence(input, duration);
    let disk_latency = input
        .samples
        .iter()
        .map(|sample| sample.disk_latency_ms)
        .fold(0.0f32, f32::max);
    let disk_half = disk_overlap > duration * 0.5 && (disk_max_op >= 10.0 || disk_latency >= 20.0);
    let mut disk_check = if !input.etw_available {
        Check::new(CheckRule::Disk, CheckStatus::NoData)
            .values(0.0, 0.0, disk_latency.clamp(0.0, 5000.0))
            .named("ETW file session unavailable")
    } else if disk_half {
        Check::new(CheckRule::Disk, CheckStatus::Cause)
            .values(disk_overlap, disk_max_op, disk_latency)
            .named(disk_name.clone())
    } else {
        Check::new(CheckRule::Disk, CheckStatus::NotCause)
            .values(disk_overlap, disk_max_op, disk_latency)
            .named(disk_name.clone())
    };
    if input.log.disk_error && disk_check.status != CheckStatus::NoData {
        disk_check.name = if disk_check.name.is_empty() {
            "system log: disk error".to_owned()
        } else {
            format!("{} · system log: disk error", disk_check.name)
        };
    }

    let mut cpu_check = if !has_cpu || !has_cpu_baseline {
        Check::new(CheckRule::Cpu, CheckStatus::NoData)
    } else {
        Check::new(CheckRule::Cpu, CheckStatus::NotCause)
    };
    cpu_check.a = input.cpu_busy_ms;
    cpu_check.b = display;
    cpu_check.c = cpu_ratio * 100.0;

    let mut gpu_check = if !has_gpu || !has_gpu_baseline {
        Check::new(CheckRule::Gpu, CheckStatus::NoData)
    } else {
        Check::new(CheckRule::Gpu, CheckStatus::NotCause)
    };
    gpu_check.a = input.gpu_busy_ms;
    gpu_check.b = display;
    gpu_check.c = gpu_ratio * 100.0;

    let dpc = input
        .samples
        .iter()
        .map(|sample| sample.dpc_pct)
        .fold(0.0f32, f32::max);
    let driver_busy = duration * (dpc / 100.0).min(0.9);
    let wait_ratio = (input.cpu_wait_ms / display).clamp(0.0, 1.0);
    let driver_half = has_driver && dpc >= 50.0 && wait_ratio >= 0.2;
    let mut driver_check = if !has_driver {
        Check::new(CheckRule::Driver, CheckStatus::NoData)
    } else if driver_half {
        Check::new(CheckRule::Driver, CheckStatus::Cause)
    } else {
        Check::new(CheckRule::Driver, CheckStatus::NotCause)
    };
    driver_check.a = dpc;
    driver_check.b = driver_busy;
    driver_check.c = wait_ratio * 100.0;

    let (background_name, background_cpu, background_busy) = background_evidence(input, duration);
    let peak_game_cpu = input
        .samples
        .iter()
        .filter(|sample| sample.t_ms >= -250 && sample.t_ms as f32 <= duration + 250.0)
        .map(|sample| sample.game_cpu_pct)
        .fold(0.0f32, f32::max);
    let background_half = has_processes
        && background_busy > duration * 0.5
        && background_cpu >= 15.0
        && background_cpu > peak_game_cpu
        && wait_ratio >= 0.1;
    let mut background_check = if !has_processes {
        Check::new(CheckRule::Background, CheckStatus::NoData)
    } else if background_half {
        Check::new(CheckRule::Background, CheckStatus::Cause)
    } else {
        Check::new(CheckRule::Background, CheckStatus::NotCause)
    };
    background_check.a = background_cpu;
    background_check.b = background_busy;
    background_check.c = wait_ratio * 100.0;
    background_check.name = background_name.clone();

    let gpu_suspect = has_gpu && gpu_ratio >= 0.45 && cpu_ratio < 0.6;
    let mut shaders_check = if !has_gpu {
        Check::new(CheckRule::Shaders, CheckStatus::NoData)
    } else {
        Check::new(CheckRule::Shaders, CheckStatus::NotCause)
    };
    shaders_check.a = gpu_ratio * 100.0;
    shaders_check.b = input.gpu_wait_ms;
    shaders_check.c = 0.0;

    let clock_drop = clock_drop_percent(input);
    let has_clock = input
        .samples
        .iter()
        .any(|sample| sample.cpu_mhz > 0.0 || sample.gpu_mhz > 0.0);
    let event_log = input.log.checked;
    let overclock_event = input.log.tdr || input.log.whea || input.log.power;
    let overclock_suspect = overclock_event || clock_drop >= 12.0;
    let mut overclock_check = if overclock_event || clock_drop >= 12.0 {
        Check::new(CheckRule::Overclock, CheckStatus::Cause)
    } else if !event_log || !has_clock {
        Check::new(CheckRule::Overclock, CheckStatus::NoData)
    } else {
        Check::new(CheckRule::Overclock, CheckStatus::NotCause)
    };
    overclock_check.a = clock_drop;
    overclock_check.b = if input.log.tdr { 1.0 } else { 0.0 };
    overclock_check.c = if input.log.whea { 1.0 } else { 0.0 };
    if input.log.tdr {
        overclock_check.name = "display driver reset (4101)".to_owned();
    } else if input.log.whea {
        overclock_check.name = "WHEA hardware error".to_owned();
    } else if input.log.power {
        overclock_check.name = "Kernel-Power 41".to_owned();
    }

    let vram = input
        .samples
        .iter()
        .map(|sample| sample.vram_pct)
        .fold(0.0f32, f32::max);
    let ram = input
        .samples
        .iter()
        .map(|sample| sample.ram_pct)
        .fold(0.0f32, f32::max);
    let vram_check = if has_sensors && vram > 0.0 {
        Check::new(CheckRule::Vram, CheckStatus::Context).values(vram, 0.0, 0.0)
    } else {
        Check::new(CheckRule::Vram, CheckStatus::NoData)
    };
    let ram_check = if input.samples.iter().any(|sample| sample.has(SOURCE_MEMORY)) && ram > 0.0 {
        Check::new(CheckRule::Ram, CheckStatus::Context).values(ram, 0.0, 0.0)
    } else {
        Check::new(CheckRule::Ram, CheckStatus::NoData)
    };
    let cpu_temp = input
        .samples
        .iter()
        .map(|sample| sample.cpu_temp_c)
        .fold(0.0f32, f32::max);
    let gpu_temp = input
        .samples
        .iter()
        .map(|sample| sample.gpu_temp_c)
        .fold(0.0f32, f32::max);
    let temp_check = if has_sensors && (cpu_temp > 0.0 || gpu_temp > 0.0) {
        Check::new(CheckRule::Temperatures, CheckStatus::Context).values(cpu_temp, gpu_temp, 0.0)
    } else {
        Check::new(CheckRule::Temperatures, CheckStatus::NoData)
    };

    let cpu_cause =
        has_cpu && has_cpu_baseline && cpu_ratio >= 0.8 && cpu_ratio >= normal_cpu + 0.1;
    let gpu_cause =
        has_gpu && has_gpu_baseline && gpu_ratio >= 0.8 && gpu_ratio >= normal_gpu + 0.1;
    if cpu_cause {
        cpu_check.status = CheckStatus::Cause;
    }
    if gpu_cause {
        gpu_check.status = CheckStatus::Cause;
    }

    // Pick the cause that explains the largest share. A disk op only wins when
    // it covers more than half of the delay; the same rule guards DPC and
    // background programs.
    let mut best: Option<(Cause, Certainty, f32, String)> = None;
    if disk_half {
        let certainty =
            if (disk_max_op >= duration * 0.8 && disk_max_op >= 50.0) || input.log.disk_error {
                Certainty::Proven
            } else {
                Certainty::Likely
            };
        consider(
            &mut best,
            Cause::Disk,
            certainty,
            disk_overlap / duration,
            disk_name.clone(),
        );
    }
    if cpu_cause {
        let certainty = if cpu_ratio >= 0.95 && normal_cpu < 0.5 {
            Certainty::Proven
        } else {
            Certainty::Likely
        };
        consider(&mut best, Cause::Cpu, certainty, cpu_ratio, String::new());
    }
    if gpu_cause {
        let certainty = if gpu_ratio >= 0.95 && normal_gpu < 0.5 {
            Certainty::Proven
        } else {
            Certainty::Likely
        };
        consider(
            &mut best,
            Cause::Gpu,
            certainty,
            gpu_ratio * 0.98,
            String::new(),
        );
    }
    if background_half {
        consider(
            &mut best,
            Cause::Background,
            Certainty::Likely,
            (background_cpu / 100.0).min(1.0),
            background_name.clone(),
        );
    }
    if driver_half {
        consider(
            &mut best,
            Cause::Driver,
            Certainty::Likely,
            dpc / 100.0,
            String::new(),
        );
    }
    if overclock_suspect {
        consider(
            &mut best,
            Cause::Overclock,
            Certainty::Suspicion,
            if overclock_event { 1.0 } else { 0.55 },
            overclock_check.name.clone(),
        );
    }
    if best.is_none() && gpu_suspect {
        shaders_check.status = CheckStatus::Cause;
        consider(
            &mut best,
            Cause::Shaders,
            Certainty::Likely,
            gpu_ratio * 0.5,
            String::new(),
        );
    }

    let core_complete = [
        disk_check.status,
        cpu_check.status,
        gpu_check.status,
        driver_check.status,
        background_check.status,
        overclock_check.status,
    ]
    .iter()
    .all(|status| !matches!(status, CheckStatus::NoData));
    let manual_smooth = input.manual && best.is_none();
    let (cause, certainty) = match best {
        Some((cause, certainty, _, _)) => (cause, certainty),
        None if manual_smooth => (Cause::GameNetwork, Certainty::Undetermined),
        None if core_complete && shaders_check.status != CheckStatus::Cause => {
            (Cause::GameNetwork, Certainty::Undetermined)
        }
        None => (Cause::Undetermined, Certainty::Undetermined),
    };

    let mut game_check = if cause == Cause::GameNetwork {
        Check::new(CheckRule::Game, CheckStatus::Cause)
    } else if best.is_some() {
        Check::new(CheckRule::Game, CheckStatus::NotCause)
    } else {
        Check::new(CheckRule::Game, CheckStatus::NoData)
    };
    game_check.a = duration;
    game_check.b = input.median_ms;
    game_check.c = if input.manual { 1.0 } else { 0.0 };
    if input.manual && cause == Cause::GameNetwork {
        game_check.name = "manual mark: PC frames did not stutter".to_owned();
    }
    if cause == Cause::Undetermined {
        let missing = [
            disk_check.status,
            cpu_check.status,
            gpu_check.status,
            driver_check.status,
            background_check.status,
        ]
        .iter()
        .filter(|status| matches!(status, CheckStatus::NoData))
        .count();
        game_check.name = format!("{missing} data source(s) missing");
    }

    let checks = vec![
        disk_check,
        cpu_check,
        gpu_check,
        driver_check,
        background_check,
        shaders_check,
        overclock_check,
        vram_check,
        ram_check,
        temp_check,
        game_check,
    ];
    let _ = input.frame_ms;
    let _ = input.process_id;
    AnalysisResult {
        cause,
        certainty,
        checks,
    }
}

fn consider(
    best: &mut Option<(Cause, Certainty, f32, String)>,
    cause: Cause,
    certainty: Certainty,
    score: f32,
    name: String,
) {
    let better = best
        .as_ref()
        .map(|(_, current_certainty, current_score, _)| {
            score > *current_score
                || (score == *current_score
                    && certainty_rank(certainty) > certainty_rank(*current_certainty))
        })
        .unwrap_or(true);
    if better {
        *best = Some((cause, certainty, score, name));
    }
}

fn certainty_rank(certainty: Certainty) -> u8 {
    match certainty {
        Certainty::Proven => 3,
        Certainty::Likely => 2,
        Certainty::Suspicion => 1,
        Certainty::Undetermined => 0,
    }
}

fn disk_evidence(input: &AnalysisInput<'_>, duration: f32) -> (f32, f32, String) {
    // Merge overlapping file operations: two parallel reads must not count
    // twice when measuring how much of the freeze the disk explains.
    let mut intervals: Vec<(f32, f32)> = Vec::new();
    let mut max_op = 0.0f32;
    let mut name = String::new();
    for op in input.ops {
        if op.duration_ms <= 0.0 {
            continue;
        }
        let start = op
            .at
            .saturating_duration_since(input.event_from)
            .as_secs_f32()
            * 1000.0;
        let end = start + op.duration_ms;
        let start = start.max(0.0);
        let end = end.min(duration);
        if end <= start {
            continue;
        }
        intervals.push((start, end));
        let clipped = end - start;
        if clipped > max_op {
            max_op = clipped;
            name = op.file.clone();
        }
    }
    intervals.sort_by(|a, b| a.0.partial_cmp(&b.0).unwrap_or(std::cmp::Ordering::Equal));
    let mut overlap = 0.0f32;
    let mut current: Option<(f32, f32)> = None;
    for (start, end) in intervals {
        match current {
            Some((cur_start, cur_end)) if start <= cur_end => {
                current = Some((cur_start, cur_end.max(end)));
            }
            Some((cur_start, cur_end)) => {
                overlap += cur_end - cur_start;
                current = Some((start, end));
            }
            None => current = Some((start, end)),
        }
    }
    if let Some((start, end)) = current {
        overlap += end - start;
    }
    (overlap.min(duration), max_op, name)
}

fn background_evidence(input: &AnalysisInput<'_>, duration: f32) -> (String, f32, f32) {
    let mut name = String::new();
    let mut cpu = 0.0f32;
    let mut busy = 0.0f32;
    // Process CPU is refreshed once per second; the context ring samples every
    // 200 ms and repeats that snapshot five times. Count each distinct refresh
    // once so a single measurement cannot look like a long burst.
    let mut last: Option<(String, u32)> = None;
    for sample in input.samples {
        if sample.t_ms < -250 || sample.t_ms as f32 > duration + 250.0 {
            continue;
        }
        let Some(process) = &sample.top_process else {
            continue;
        };
        if !sample.has(SOURCE_PROCESSES) {
            continue;
        }
        if process.cpu > cpu {
            cpu = process.cpu;
            name = process.name.clone();
        }
        let key = (process.name.clone(), process.cpu.to_bits());
        if last.as_ref() == Some(&key) {
            continue;
        }
        last = Some(key);
        if process.cpu >= 10.0 {
            busy += 1000.0;
        }
    }
    (name, cpu, busy.min(duration))
}

fn clock_drop_percent(input: &AnalysisInput<'_>) -> f32 {
    let mut drop = 0.0f32;
    for value in input
        .samples
        .iter()
        .map(|sample| sample.gpu_mhz)
        .filter(|value| *value > 0.0)
    {
        let baseline = median(
            input
                .samples
                .iter()
                .filter(|sample| sample.t_ms < -500)
                .map(|sample| sample.gpu_mhz)
                .filter(|value| *value > 0.0),
        );
        if baseline > 0.0 {
            drop = drop.max((1.0 - value / baseline) * 100.0);
        }
    }
    for value in input
        .samples
        .iter()
        .map(|sample| sample.cpu_mhz)
        .filter(|value| *value > 0.0)
    {
        let baseline = median(
            input
                .samples
                .iter()
                .filter(|sample| sample.t_ms < -500)
                .map(|sample| sample.cpu_mhz)
                .filter(|value| *value > 0.0),
        );
        if baseline > 0.0 {
            drop = drop.max((1.0 - value / baseline) * 100.0);
        }
    }
    drop.clamp(0.0, 100.0)
}

fn median(values: impl Iterator<Item = f32>) -> f32 {
    let mut values: Vec<f32> = values.filter(|value| value.is_finite()).collect();
    if values.is_empty() {
        return 0.0;
    }
    values.sort_by(|a, b| a.partial_cmp(b).unwrap_or(std::cmp::Ordering::Equal));
    let middle = values.len() / 2;
    if values.len() % 2 == 0 {
        (values[middle - 1] + values[middle]) * 0.5
    } else {
        values[middle]
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::stutter::SOURCE_RAM;

    #[test]
    fn iso_time_with_offset_matches_unix() {
        let value = parse_unix_ms("1970-01-01T00:00:00.000+00:00").unwrap();
        assert_eq!(value, 0);
    }

    #[test]
    fn parses_event_xml() {
        let text = r#"<Events><Event xmlns="x"><System><Provider Name="Microsoft-Windows-WHEA-Logger" Guid="{1}" /><EventID>17</EventID><TimeCreated SystemTime="2026-12-15T08:20:03.000+00:00" /></System></Event></Events>"#;
        let records = parse_events(text);
        assert_eq!(records.len(), 1);
        assert_eq!(records[0].id, 17);
        assert!(records[0].provider.contains("WHEA"));
    }

    #[test]
    fn parses_wevtutil_single_quotes() {
        let text = r#"<Event xmlns='x'><System><Provider Name='Microsoft-Windows-Kernel-Power' Guid='{1}'/><EventID>41</EventID><TimeCreated SystemTime='2026-12-15T05:11:16.7007111Z'/></System></Event>"#;
        let records = parse_events(text);
        assert_eq!(records.len(), 1);
        assert_eq!(records[0].id, 41);
        assert_eq!(records[0].provider, "Microsoft-Windows-Kernel-Power");
    }

    fn sample(t_ms: i32, display: f32, cpu: f32, gpu: f32, wait: f32) -> EventSample {
        EventSample {
            t_ms,
            frame_ms: display,
            display_ms: display,
            cpu_busy_ms: display * cpu,
            cpu_wait_ms: display * wait,
            gpu_busy_ms: display * gpu,
            gpu_wait_ms: 0.0,
            cpu_mhz: 5000.0,
            gpu_mhz: 2500.0,
            sources: SOURCE_DRIVER | SOURCE_PROCESSES | SOURCE_SENSORS | SOURCE_MEMORY | SOURCE_RAM,
            ..EventSample::default()
        }
    }

    fn analyze_case(samples: &[EventSample], ops: &[FileOp], manual: bool) -> AnalysisResult {
        let log = EventLogData {
            checked: true,
            ..EventLogData::default()
        };
        analyze(&AnalysisInput {
            manual,
            duration_ms: samples
                .iter()
                .find(|sample| sample.t_ms == 0)
                .map(|sample| sample.display_ms)
                .unwrap_or(0.0),
            median_ms: 10.0,
            frame_ms: 10.0,
            display_ms: samples
                .iter()
                .find(|sample| sample.t_ms == 0)
                .map(|sample| sample.display_ms)
                .unwrap_or(10.0),
            cpu_busy_ms: samples
                .iter()
                .find(|sample| sample.t_ms == 0)
                .map(|sample| sample.cpu_busy_ms)
                .unwrap_or(0.0),
            cpu_wait_ms: samples
                .iter()
                .find(|sample| sample.t_ms == 0)
                .map(|sample| sample.cpu_wait_ms)
                .unwrap_or(0.0),
            gpu_busy_ms: samples
                .iter()
                .find(|sample| sample.t_ms == 0)
                .map(|sample| sample.gpu_busy_ms)
                .unwrap_or(0.0),
            gpu_wait_ms: 0.0,
            process_id: 42,
            event_from: ops.first().map(|op| op.at).unwrap_or_else(Instant::now),
            samples,
            ops,
            log: &log,
            etw_available: true,
        })
    }

    #[test]
    fn cpu_above_normal_is_the_cause() {
        let samples = vec![
            sample(-2000, 10.0, 0.3, 0.2, 0.1),
            sample(-1000, 10.0, 0.3, 0.2, 0.1),
            sample(0, 60.0, 0.95, 0.1, 0.02),
        ];
        let result = analyze_case(&samples, &[], false);
        assert_eq!(result.cause, Cause::Cpu);
        assert_eq!(result.certainty, Certainty::Proven);
    }

    #[test]
    fn high_cpu_without_rise_above_normal_is_not_a_cause() {
        let samples = vec![
            sample(-2000, 10.0, 0.9, 0.2, 0.1),
            sample(-1000, 10.0, 0.9, 0.2, 0.1),
            sample(0, 60.0, 0.91, 0.1, 0.02),
        ];
        let result = analyze_case(&samples, &[], false);
        assert_eq!(result.cause, Cause::GameNetwork);
    }

    #[test]
    fn disk_covering_most_of_the_freeze_is_the_cause() {
        let samples = vec![
            sample(-2000, 10.0, 0.3, 0.2, 0.1),
            sample(-1000, 10.0, 0.3, 0.2, 0.1),
            sample(0, 100.0, 0.2, 0.1, 0.6),
        ];
        let event_from = Instant::now();
        let ops = vec![FileOp {
            at: event_from + Duration::from_millis(10),
            qpc_ms: 0.0,
            duration_ms: 70.0,
            bytes: 4096,
            file: "C:\\game\\level.pak".to_owned(),
            pid: 42,
            thread_id: 1,
            write: false,
        }];
        let result = analyze_case(&samples, &ops, false);
        assert_eq!(result.cause, Cause::Disk);
        let disk = result
            .checks
            .iter()
            .find(|check| check.rule == CheckRule::Disk)
            .unwrap();
        assert_eq!(disk.status, CheckStatus::Cause);
        assert!(disk.a > 50.0);
    }

    #[test]
    fn manual_mark_on_smooth_frames_points_to_game_or_network() {
        let samples = vec![
            sample(-2000, 8.0, 0.4, 0.3, 0.1),
            sample(-1000, 8.0, 0.4, 0.3, 0.1),
            sample(0, 7.0, 0.4, 0.3, 0.1),
        ];
        let result = analyze_case(&samples, &[], true);
        assert_eq!(result.cause, Cause::GameNetwork);
        assert_eq!(result.certainty, Certainty::Undetermined);
    }

    #[test]
    fn all_checked_and_clean_points_to_game_or_network() {
        let samples = vec![
            sample(-2000, 10.0, 0.3, 0.2, 0.1),
            sample(-1000, 10.0, 0.3, 0.2, 0.1),
            sample(0, 60.0, 0.2, 0.2, 0.02),
        ];
        let result = analyze_case(&samples, &[], false);
        assert_eq!(result.cause, Cause::GameNetwork);
        assert_eq!(result.certainty, Certainty::Undetermined);
    }
}
