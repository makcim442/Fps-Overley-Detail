use std::collections::HashMap;
use std::path::Path;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use sysinfo::{ProcessesToUpdate, System};
use windows_sys::Win32::Foundation::CloseHandle;
use windows_sys::Win32::System::Performance::{
    PDH_FMT_COUNTERVALUE_ITEM_W, PDH_FMT_DOUBLE, PDH_HCOUNTER, PDH_HQUERY, PdhAddEnglishCounterW,
    PdhCloseQuery, PdhCollectQueryData, PdhGetFormattedCounterArrayW, PdhOpenQueryW,
};
use windows_sys::Win32::System::Threading::{OpenProcess, PROCESS_TERMINATE, TerminateProcess};
use winreg::RegKey;
use winreg::enums::{HKEY_LOCAL_MACHINE, KEY_READ, KEY_WRITE};

use crate::sysinfo_win::is_admin;

const IFEO_PATH: &str =
    r"SOFTWARE\Microsoft\Windows NT\CurrentVersion\Image File Execution Options";
const IFEO_DEBUGGER: &str = "Debugger";
const IFEO_MARKER: &str = "FodBlocked";
const IFEO_TARGET: &str = "FodTarget";

const SYSTEM_PROCESS_NAMES: &[&str] = &[
    "system",
    "registry",
    "memory compression",
    "smss.exe",
    "csrss.exe",
    "wininit.exe",
    "winlogon.exe",
    "services.exe",
    "lsass.exe",
    "svchost.exe",
    "dwm.exe",
    "explorer.exe",
    "fontdrvhost.exe",
    "sihost.exe",
    "taskhostw.exe",
    "ctfmon.exe",
    "conhost.exe",
    "runtimebroker.exe",
    "searchhost.exe",
    "searchapp.exe",
    "startmenuexperiencehost.exe",
    "shellexperiencehost.exe",
    "textinputhost.exe",
    "applicationframehost.exe",
    "audiodg.exe",
    "spoolsv.exe",
    "searchindexer.exe",
    "securityhealthservice.exe",
    "securityhealthsystray.exe",
    "msmpeng.exe",
    "nissrv.exe",
    "dllhost.exe",
    "wmiprvse.exe",
    "wudfhost.exe",
    "taskmgr.exe",
    "lockapp.exe",
    "logonui.exe",
    "userinit.exe",
    "wslservice.exe",
    "vmmem",
    "vmmemwsl",
    "fod.exe",
    "fps_overlay_rs.exe",
    "fod.sensors.exe",
    "presentmon.exe",
    "presentmon-2.6.0.exe",
    "presentmon-2.6.0-x64.exe",
];

/// A single process and its dedicated video memory (MB).
#[derive(Clone, Debug)]
pub struct ProcessVram {
    pub pid: u32,
    pub name: String,
    pub exe: Option<String>,
    pub mb: u64,
}

#[derive(Clone, Debug)]
pub struct VramReport {
    pub processes: Vec<ProcessVram>,
    pub used_mb: u64,
    pub total_mb: u64,
    pub free_mb: u64,
    pub at: Instant,
}

#[derive(Default)]
pub struct MonitorShared {
    pub report: Option<VramReport>,
    pub loading: bool,
    pub error: Option<String>,
}

#[derive(Clone, Debug, Default)]
pub struct WatchConfig {
    pub names: Vec<String>,
    pub threshold_mb: u64,
}

#[derive(Clone, Debug)]
pub struct WatchNotice {
    pub text: String,
    pub at: Instant,
}

pub struct Watchdog {
    config: Arc<Mutex<WatchConfig>>,
    total_hint: Arc<AtomicU64>,
    notices: Arc<Mutex<Vec<WatchNotice>>>,
}

impl Watchdog {
    pub fn start(shared: Arc<Mutex<MonitorShared>>) -> Self {
        let config = Arc::new(Mutex::new(WatchConfig::default()));
        let total_hint = Arc::new(AtomicU64::new(0));
        let notices = Arc::new(Mutex::new(Vec::new()));
        let thread_config = Arc::clone(&config);
        let thread_shared = Arc::clone(&shared);
        let thread_total = Arc::clone(&total_hint);
        let thread_notices = Arc::clone(&notices);
        let _ = thread::Builder::new()
            .name("fod-vram-watchdog".to_owned())
            .spawn(move || {
                loop {
                    thread::sleep(Duration::from_secs(10));
                    let cfg = thread_config
                        .lock()
                        .map(|lock| lock.clone())
                        .unwrap_or_default();
                    if cfg.names.is_empty() || cfg.threshold_mb == 0 {
                        continue;
                    }
                    let total = thread_total.load(Ordering::Relaxed);
                    let Ok(report) = collect_report(total) else {
                        continue;
                    };
                    if let Ok(mut state) = thread_shared.lock() {
                        if !state.loading {
                            state.report = Some(report.clone());
                            state.error = None;
                        }
                    }
                    for name in &cfg.names {
                        let matching: Vec<&ProcessVram> = report
                            .processes
                            .iter()
                            .filter(|process| process.name.eq_ignore_ascii_case(name))
                            .collect();
                        if matching.is_empty() {
                            continue;
                        }
                        let total_mb: u64 = matching.iter().map(|process| process.mb).sum();
                        if total_mb <= cfg.threshold_mb {
                            continue;
                        }
                        let mut killed = 0u32;
                        for process in &matching {
                            if is_system_process(&process.name, process.exe.as_deref()) {
                                continue;
                            }
                            if kill_process(process.pid).is_ok() {
                                killed += 1;
                            }
                        }
                        if killed > 0 {
                            push_notice(
                                &thread_notices,
                                tr_fmt!(
                                    "{} killed ({} VRAM)",
                                    "{} убит ({} видеопамяти)",
                                    name,
                                    format_mb(total_mb)
                                ),
                            );
                        }
                    }
                }
            });
        Self {
            config,
            total_hint,
            notices,
        }
    }

    pub fn set_config(&self, names: Vec<String>, threshold_mb: u64) {
        if let Ok(mut lock) = self.config.lock() {
            *lock = WatchConfig {
                names,
                threshold_mb,
            };
        }
    }

    pub fn set_total_hint(&self, total_mb: u64) {
        self.total_hint.store(total_mb, Ordering::Relaxed);
    }

    pub fn take_notices(&self) -> Vec<WatchNotice> {
        self.notices
            .lock()
            .map(|mut lock| std::mem::take(&mut *lock))
            .unwrap_or_default()
    }

    pub fn clear_notices(&self) {
        if let Ok(mut notices) = self.notices.lock() {
            notices.clear();
        }
    }
}

fn push_notice(notices: &Arc<Mutex<Vec<WatchNotice>>>, text: String) {
    if let Ok(mut lock) = notices.lock() {
        lock.push(WatchNotice {
            text,
            at: Instant::now(),
        });
        if lock.len() > 8 {
            lock.remove(0);
        }
    }
}

/// Per-process video memory usage snapshot.
///
/// Per-process values come from `\GPU Process Memory(*)\Dedicated Usage` (in
/// bytes) — the same value as Task Manager's "Dedicated GPU memory" column.
/// Total usage comes from `\GPU Adapter Memory(*)\Dedicated Usage`: the
/// physically used dedicated memory of the adapter, matching the Task Manager
/// graph. The sum across processes can be larger because of evicted and
/// shared allocations, so it is not used for the summary.
pub fn collect_report(total_hint_mb: u64) -> Result<VramReport, String> {
    let counters = read_gpu_counters()?;
    let adapter_dedicated_bytes = counters.adapter_dedicated_bytes;
    let mut names = process_names();
    let mut by_pid: HashMap<u32, u64> = HashMap::new();
    for (pid, bytes) in counters.processes {
        let mb = bytes / (1024 * 1024);
        if mb == 0 {
            continue;
        }
        *by_pid.entry(pid).or_insert(0) += mb;
    }
    let mut processes = Vec::with_capacity(by_pid.len());
    for (pid, mb) in by_pid {
        let (name, exe) = names
            .remove(&pid)
            .unwrap_or_else(|| (format!("pid_{pid}"), None));
        processes.push(ProcessVram { pid, name, exe, mb });
    }
    processes.sort_by(|a, b| b.mb.cmp(&a.mb).then_with(|| a.name.cmp(&b.name)));
    let used_mb = adapter_dedicated_bytes
        .map(|bytes| bytes / (1024 * 1024))
        .filter(|mb| *mb > 0)
        .unwrap_or_else(|| processes.iter().map(|process| process.mb).sum());
    let total_mb = if total_hint_mb > 0 {
        total_hint_mb
    } else {
        total_vram_mb()
    };
    // On laptops with an iGPU the combined adapter Dedicated Usage can be
    // slightly above the discrete card capacity — never show used above total.
    let used_mb = if total_mb > 0 {
        used_mb.min(total_mb)
    } else {
        used_mb
    };
    let free_mb = total_mb.saturating_sub(used_mb);
    Ok(VramReport {
        processes,
        used_mb,
        total_mb,
        free_mb,
        at: Instant::now(),
    })
}

fn process_names() -> HashMap<u32, (String, Option<String>)> {
    let mut map = HashMap::new();
    let Ok(mut system) = System::new() else {
        return map;
    };
    system.refresh_processes(ProcessesToUpdate::All, true);
    for process in system.processes().values() {
        let name = process.name().to_string_lossy().to_string();
        let exe = process.exe().map(|path| path.to_string_lossy().to_string());
        map.insert(process.pid().as_u32(), (name, exe));
    }
    map
}

struct GpuCounters {
    processes: Vec<(u32, u64)>,
    adapter_dedicated_bytes: Option<u64>,
}

fn read_gpu_counters() -> Result<GpuCounters, String> {
    let mut query: PDH_HQUERY = std::ptr::null_mut();
    unsafe {
        if PdhOpenQueryW(std::ptr::null(), 0, &mut query) != 0 {
            return Err(
                tr!("failed to open PDH query", "не удалось открыть запрос PDH").to_owned(),
            );
        }
    }
    let process_path: Vec<u16> = "\\GPU Process Memory(*)\\Dedicated Usage\0"
        .encode_utf16()
        .collect();
    let adapter_path: Vec<u16> = "\\GPU Adapter Memory(*)\\Dedicated Usage\0"
        .encode_utf16()
        .collect();
    let mut process_counter: PDH_HCOUNTER = std::ptr::null_mut();
    let mut adapter_counter: PDH_HCOUNTER = std::ptr::null_mut();
    let process_rc =
        unsafe { PdhAddEnglishCounterW(query, process_path.as_ptr(), 0, &mut process_counter) };
    let adapter_rc =
        unsafe { PdhAddEnglishCounterW(query, adapter_path.as_ptr(), 0, &mut adapter_counter) };
    if process_rc != 0 {
        unsafe {
            PdhCloseQuery(query);
        }
        return Err(tr!(
            "GPU Process Memory counter unavailable",
            "счётчик GPU Process Memory недоступен"
        )
        .to_owned());
    }
    unsafe {
        let _ = PdhCollectQueryData(query);
    }
    thread::sleep(Duration::from_millis(120));
    if unsafe { PdhCollectQueryData(query) } != 0 {
        unsafe {
            PdhCloseQuery(query);
        }
        return Err(tr!(
            "failed to read GPU Process Memory",
            "не удалось снять показания GPU Process Memory"
        )
        .to_owned());
    }
    let process_items = unsafe { counter_items(process_counter) };
    let adapter_items = if adapter_rc == 0 {
        unsafe { counter_items(adapter_counter) }.ok()
    } else {
        None
    };
    unsafe {
        PdhCloseQuery(query);
    }

    let processes = process_items?
        .into_iter()
        .filter_map(|(name, bytes)| instance_pid(&name).map(|pid| (pid, bytes as u64)))
        .collect();
    let adapter_dedicated_bytes =
        adapter_items.map(|items| items.iter().map(|(_, bytes)| *bytes as u64).sum());
    Ok(GpuCounters {
        processes,
        adapter_dedicated_bytes,
    })
}

unsafe fn counter_items(counter: PDH_HCOUNTER) -> Result<Vec<(String, f64)>, String> {
    unsafe {
        let mut size = 0u32;
        let mut count = 0u32;
        let _ = PdhGetFormattedCounterArrayW(
            counter,
            PDH_FMT_DOUBLE,
            &mut size,
            &mut count,
            std::ptr::null_mut(),
        );
        if size == 0 || count == 0 {
            return Ok(Vec::new());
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
            return Err(tr!(
                "failed to read counter array",
                "не удалось прочитать массив счётчика"
            )
            .to_owned());
        }
        let items = std::slice::from_raw_parts(
            buffer.as_ptr() as *const PDH_FMT_COUNTERVALUE_ITEM_W,
            count as usize,
        );
        let mut result = Vec::with_capacity(items.len());
        for item in items {
            let bytes = item.FmtValue.Anonymous.doubleValue;
            if bytes.is_finite() && bytes > 0.0 {
                result.push((pwstr(item.szName), bytes));
            }
        }
        Ok(result)
    }
}

fn instance_pid(name: &str) -> Option<u32> {
    let rest = name.strip_prefix("pid_")?;
    let digits: String = rest.chars().take_while(|ch| ch.is_ascii_digit()).collect();
    digits.parse().ok()
}

fn pwstr(ptr: *const u16) -> String {
    if ptr.is_null() {
        return String::new();
    }
    unsafe {
        let mut len = 0usize;
        while *ptr.add(len) != 0 && len < 512 {
            len += 1;
        }
        String::from_utf16_lossy(std::slice::from_raw_parts(ptr, len))
    }
}

/// Maximum video memory in MB from the graphics driver registry keys.
pub fn total_vram_mb() -> u64 {
    let hklm = RegKey::predef(HKEY_LOCAL_MACHINE);
    let Ok(base) = hklm.open_subkey_with_flags(
        r"SYSTEM\CurrentControlSet\Control\Class\{4d36e968-e325-11ce-bfc1-08002be10318}",
        KEY_READ,
    ) else {
        return 0;
    };
    let mut best = 0u64;
    for name in base.enum_keys().flatten() {
        let Ok(key) = base.open_subkey_with_flags(&name, KEY_READ) else {
            continue;
        };
        if let Ok(bytes) = key.get_value::<u64, _>("HardwareInformation.qwMemorySize") {
            best = best.max(bytes);
        }
    }
    best / (1024 * 1024)
}

pub fn kill_process(pid: u32) -> Result<(), String> {
    if pid <= 4 || pid == std::process::id() {
        return Err(tr!("protected process", "защищённый процесс").to_owned());
    }
    unsafe {
        let handle = OpenProcess(PROCESS_TERMINATE, 0, pid);
        if handle.is_null() {
            return Err(tr!(
                "no access to process (run as administrator)",
                "нет доступа к процессу (нужен запуск от админа)"
            )
            .to_owned());
        }
        let ok = TerminateProcess(handle, 1);
        CloseHandle(handle);
        if ok == 0 {
            return Err(tr!(
                "Windows did not allow the process to be terminated",
                "Windows не позволила завершить процесс"
            )
            .to_owned());
        }
    }
    Ok(())
}

pub fn is_system_process(name: &str, exe: Option<&str>) -> bool {
    let lower = name.trim().to_lowercase();
    if SYSTEM_PROCESS_NAMES.contains(&lower.as_str()) {
        return true;
    }
    if let Some(exe) = exe {
        if is_windows_path(exe) {
            return true;
        }
    }
    false
}

pub fn is_windows_path(path: &str) -> bool {
    let mut normalized = path.replace('/', "\\").to_lowercase();
    if let Some(rest) = normalized.strip_prefix(r"\\?\") {
        normalized = rest.to_owned();
    }
    let root = std::env::var("SystemRoot")
        .unwrap_or_else(|_| r"C:\Windows".to_owned())
        .replace('/', "\\")
        .to_lowercase();
    normalized.starts_with(&format!("{root}\\"))
        || normalized.starts_with(r"c:\windows\")
        || normalized.starts_with(r"c:\windows")
}

/// Reason why a process cannot be killed or blocked.
pub fn protected_reason(name: &str, exe: Option<&str>) -> Option<&'static str> {
    let lower = name.trim().to_lowercase();
    if SYSTEM_PROCESS_NAMES.contains(&lower.as_str()) {
        return Some(tr!(
            "system process, killing is forbidden",
            "системный процесс, убийство запрещено"
        ));
    }
    let Some(exe) = exe else {
        return Some(tr!(
            "process path unavailable — action forbidden",
            "путь процесса недоступен — действие запрещено"
        ));
    };
    if is_windows_path(exe) {
        return Some(tr!(
            "file in the Windows folder — action forbidden",
            "файл из папки Windows — действие запрещено"
        ));
    }
    if !Path::new(exe)
        .extension()
        .map(|ext| ext.eq_ignore_ascii_case("exe"))
        .unwrap_or(false)
    {
        return Some(tr!(
            "not an exe file — action forbidden",
            "это не exe-файл — действие запрещено"
        ));
    }
    None
}

pub fn can_block(name: &str, exe: Option<&str>) -> bool {
    is_admin() && protected_reason(name, exe).is_none()
}

#[derive(Clone, Debug)]
pub struct BlockedEntry {
    pub name: String,
    pub target: String,
}

pub fn block_process(exe: &str) -> Result<(), String> {
    if !is_admin() {
        return Err(tr!("administrator rights required", "нужен запуск от админа").to_owned());
    }
    if is_windows_path(exe) {
        return Err(tr!(
            "Files in the Windows folder cannot be blocked.",
            "Нельзя блокировать файлы из папки Windows."
        )
        .to_owned());
    }
    let file_name = Path::new(exe)
        .file_name()
        .map(|name| name.to_string_lossy().to_string())
        .ok_or_else(|| {
            tr!(
                "Failed to determine the exe file name.",
                "Не удалось определить имя exe-файла."
            )
            .to_owned()
        })?;
    if file_name.trim().is_empty() {
        return Err(tr!("Empty exe file name.", "Пустое имя exe-файла.").to_owned());
    }
    let lower = file_name.to_lowercase();
    if SYSTEM_PROCESS_NAMES.contains(&lower.as_str()) {
        return Err(tr!(
            "System processes cannot be blocked.",
            "Системные процессы блокировать запрещено."
        )
        .to_owned());
    }
    let own = std::env::current_exe()
        .map(|path| path.to_string_lossy().to_lowercase())
        .unwrap_or_default();
    if !own.is_empty() && exe.to_lowercase() == own {
        return Err(tr!(
            "FOD itself cannot be blocked.",
            "Нельзя блокировать сам FOD."
        )
        .to_owned());
    }
    let debugger = format!(
        "\"{}\" --ifeo-block",
        std::env::current_exe()
            .map_err(|err| err.to_string())?
            .display()
    );
    let hklm = RegKey::predef(HKEY_LOCAL_MACHINE);
    let ifeo = hklm
        .open_subkey_with_flags(IFEO_PATH, KEY_READ | KEY_WRITE)
        .map_err(|err| tr_fmt!("No access to IFEO: {err}", "Нет доступа к IFEO: {err}"))?;
    let (key, _) = ifeo.create_subkey(&file_name).map_err(|err| {
        tr_fmt!(
            "Failed to create IFEO entry: {err}",
            "Не удалось создать запись IFEO: {err}"
        )
    })?;
    if let Ok(existing) = key.get_value::<String, _>(IFEO_DEBUGGER) {
        if !existing.contains("--ifeo-block") {
            return Err(tr_fmt!(
                "Another debugger is already configured for {file_name}. Remove the entry manually.",
                "Для {file_name} уже настроен другой отладчик. Удалите запись вручную."
            ));
        }
    }
    key.set_value(IFEO_DEBUGGER, &debugger).map_err(|err| {
        tr_fmt!(
            "Failed to write Debugger: {err}",
            "Не удалось записать Debugger: {err}"
        )
    })?;
    key.set_value(IFEO_MARKER, &1u32).map_err(|err| {
        tr_fmt!(
            "Failed to write FOD marker: {err}",
            "Не удалось записать маркер FOD: {err}"
        )
    })?;
    key.set_value(IFEO_TARGET, &exe).map_err(|err| {
        tr_fmt!(
            "Failed to write process path: {err}",
            "Не удалось записать путь процесса: {err}"
        )
    })?;
    Ok(())
}

pub fn unblock_process(name: &str) -> Result<(), String> {
    if !is_admin() {
        return Err(tr!("administrator rights required", "нужен запуск от админа").to_owned());
    }
    let hklm = RegKey::predef(HKEY_LOCAL_MACHINE);
    let ifeo = hklm
        .open_subkey_with_flags(IFEO_PATH, KEY_READ | KEY_WRITE)
        .map_err(|err| tr_fmt!("No access to IFEO: {err}", "Нет доступа к IFEO: {err}"))?;
    let key = ifeo
        .open_subkey_with_flags(name, KEY_READ | KEY_WRITE)
        .map_err(|err| {
            tr_fmt!(
                "IFEO entry not found: {err}",
                "Запись IFEO не найдена: {err}"
            )
        })?;
    let marked = key.get_value::<u32, _>(IFEO_MARKER).unwrap_or(0);
    if marked != 1 {
        return Err(tr!(
            "This entry was not created by FOD — remove it manually.",
            "Эта запись создана не FOD — удалите её вручную."
        )
        .to_owned());
    }
    let debugger = key
        .get_value::<String, _>(IFEO_DEBUGGER)
        .unwrap_or_default();
    if !debugger.contains("--ifeo-block") {
        return Err(tr!(
            "The Debugger entry was changed by another program — remove it manually.",
            "Запись Debugger изменена другой программой — удалите её вручную."
        )
        .to_owned());
    }
    key.delete_value(IFEO_DEBUGGER).map_err(|err| {
        tr_fmt!(
            "Failed to delete Debugger: {err}",
            "Не удалось удалить Debugger: {err}"
        )
    })?;
    let _ = key.delete_value(IFEO_MARKER);
    let _ = key.delete_value(IFEO_TARGET);
    // Delete the key entirely only when no third-party values or subkeys
    // (for example PerfOptions) remain. Otherwise leave them untouched:
    // the block is already removed by deleting Debugger.
    let has_values = key.enum_values().next().is_some();
    let has_subkeys = key.enum_keys().next().is_some();
    drop(key);
    if !has_values && !has_subkeys {
        let _ = ifeo.delete_subkey(name);
    }
    Ok(())
}

pub fn list_ifeo_blocks() -> Vec<BlockedEntry> {
    let hklm = RegKey::predef(HKEY_LOCAL_MACHINE);
    let Ok(ifeo) = hklm.open_subkey_with_flags(IFEO_PATH, KEY_READ) else {
        return Vec::new();
    };
    let mut entries = Vec::new();
    for name in ifeo.enum_keys().flatten() {
        let Ok(key) = ifeo.open_subkey_with_flags(&name, KEY_READ) else {
            continue;
        };
        let marked = key.get_value::<u32, _>(IFEO_MARKER).unwrap_or(0);
        if marked != 1 {
            continue;
        }
        let debugger = key
            .get_value::<String, _>(IFEO_DEBUGGER)
            .unwrap_or_default();
        if !debugger.contains("--ifeo-block") {
            continue;
        }
        let target = key.get_value::<String, _>(IFEO_TARGET).unwrap_or_default();
        entries.push(BlockedEntry { name, target });
    }
    entries.sort_by_key(|entry| entry.name.to_lowercase());
    entries
}

pub fn format_mb(mb: u64) -> String {
    if mb >= 1024 {
        tr_fmt!("{:.1} GB", "{:.1} ГБ", mb as f64 / 1024.0)
    } else {
        tr_fmt!("{mb} MB", "{mb} МБ")
    }
}

pub fn format_gb(mb: u64) -> String {
    format!("{:.1} ГБ", mb as f64 / 1024.0)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::process::Command;

    #[test]
    fn pdh_report_smoke() {
        let report = collect_report(0).expect("GPU Process Memory должен читаться");
        assert!(!report.processes.is_empty());
        assert!(report.used_mb > 0);
        println!(
            "processes={} used={} MB total={} MB top={:?}",
            report.processes.len(),
            report.used_mb,
            report.total_mb,
            report.processes.first().map(|p| (&p.name, p.mb))
        );
    }

    #[test]
    fn kill_spawned_process() {
        let mut child = Command::new(r"C:\Windows\System32\ping.exe")
            .args(["-n", "60", "127.0.0.1"])
            .spawn()
            .expect("ping должен запуститься");
        thread::sleep(Duration::from_millis(350));
        kill_process(child.id()).expect("ping должен завершиться");
        let _ = child.wait();
    }

    #[test]
    fn ifeo_roundtrip() {
        if !is_admin() {
            return;
        }
        let name = "fod_ifeo_test.exe";
        let _ = unblock_process(name);
        let temp = std::env::temp_dir().join(name);
        std::fs::copy(r"C:\Windows\System32\ping.exe", &temp).expect("копия ping");
        let exe = temp.to_string_lossy().to_string();

        // A third-party setting inside the same IFEO key must survive unblocking.
        let hklm = winreg::RegKey::predef(winreg::enums::HKEY_LOCAL_MACHINE);
        let ifeo = hklm
            .open_subkey_with_flags(IFEO_PATH, KEY_READ | KEY_WRITE)
            .expect("открытие IFEO");
        {
            let (root, _) = ifeo.create_subkey(name).expect("ветка теста");
            root.set_value("ForeignValue", &42u32)
                .expect("чужое значение");
            let (perf, _) = root.create_subkey("PerfOptions").expect("PerfOptions");
            perf.set_value("CpuPriorityClass", &3u32)
                .expect("значение PerfOptions");
        }

        block_process(&exe).expect("блокировка IFEO");
        assert!(
            list_ifeo_blocks()
                .iter()
                .any(|entry| entry.name.eq_ignore_ascii_case(name))
        );
        unblock_process(name).expect("снятие блокировки IFEO");
        assert!(
            !list_ifeo_blocks()
                .iter()
                .any(|entry| entry.name.eq_ignore_ascii_case(name))
        );
        {
            let root = ifeo
                .open_subkey_with_flags(name, KEY_READ | KEY_WRITE)
                .expect("ветка с PerfOptions должна остаться: удалять чужие настройки нельзя");
            assert!(root.get_value::<String, _>(IFEO_DEBUGGER).is_err());
            assert_eq!(root.get_value::<u32, _>("ForeignValue").unwrap_or(0), 42);
            let perf = root
                .open_subkey_with_flags("PerfOptions", KEY_READ)
                .expect("PerfOptions сохранён");
            assert_eq!(perf.get_value::<u32, _>("CpuPriorityClass").unwrap_or(0), 3);
            root.delete_value("ForeignValue")
                .expect("удаление чужого значения");
            root.delete_subkey("PerfOptions")
                .expect("удаление PerfOptions");
        }
        ifeo.delete_subkey(name).expect("удаление тестовой ветки");
        let _ = std::fs::remove_file(&temp);
    }
}
