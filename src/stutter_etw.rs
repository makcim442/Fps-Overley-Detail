//! Minimal real-time ETW consumer for file I/O.
//!
//! The stutter page needs file names and operation durations on the same QPC
//! timeline as PresentMon. Kernel-File is the only provider that gives both
//! without a second kernel logger (which would conflict with the one Windows
//! already runs). The session is optional: if Windows or the permissions
//! refuse it, the cause engine marks the affected checks as "no data".

use std::collections::{HashMap, VecDeque};
use std::ffi::c_void;
use std::mem::size_of;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::thread;
use std::time::{Duration, Instant};

use windows_sys::Win32::Foundation::ERROR_SUCCESS;
use windows_sys::Win32::Storage::FileSystem::QueryDosDeviceW;
use windows_sys::Win32::System::Diagnostics::Etw::{
    CONTROLTRACE_HANDLE, CloseTrace, ControlTraceW, EVENT_CONTROL_CODE_ENABLE_PROVIDER,
    EVENT_RECORD, EVENT_TRACE_CONTROL_STOP, EVENT_TRACE_LOGFILEW, EVENT_TRACE_PROPERTIES,
    EVENT_TRACE_REAL_TIME_MODE, EnableTraceEx2, OpenTraceW, PROCESS_TRACE_MODE_EVENT_RECORD,
    PROCESS_TRACE_MODE_RAW_TIMESTAMP, PROCESS_TRACE_MODE_REAL_TIME, ProcessTrace, StartTraceW,
    TRACE_LEVEL_VERBOSE, WNODE_FLAG_TRACED_GUID,
};
use windows_sys::Win32::System::Performance::{QueryPerformanceCounter, QueryPerformanceFrequency};
use windows_sys::Win32::System::Threading::{
    OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION, QueryFullProcessImageNameW,
};
use windows_sys::core::GUID;

const KERNEL_FILE_GUID: GUID = GUID {
    data1: 0xEDD08927,
    data2: 0x9CC4,
    data3: 0x4E65,
    data4: [0xB9, 0x70, 0xC2, 0x56, 0x0F, 0xB5, 0xC2, 0x89],
};

const EVENT_NAME_CREATE: u16 = 10;
const EVENT_NAME_DELETE: u16 = 11;
const EVENT_CREATE: u16 = 12;
const EVENT_READ: u16 = 15;
const EVENT_WRITE: u16 = 16;
const EVENT_OPERATION_END: u16 = 24;

const MAX_OPS: usize = 4096;
const MAX_NAMES: usize = 8192;
const MAX_STARTS: usize = 16384;

#[derive(Clone, Debug)]
pub struct FileOp {
    pub at: Instant,
    pub qpc_ms: f64,
    pub duration_ms: f32,
    pub bytes: u64,
    pub file: String,
    pub pid: u32,
    pub thread_id: u32,
    pub write: bool,
}

pub struct EtwShared {
    pub available: bool,
    pub error: Option<String>,
    pub ops: VecDeque<FileOp>,
    pub frames_seen: u64,
    pub ops_seen: u64,
    pub start_instant: Instant,
    pub start_qpc: i64,
    pub qpc_freq: i64,
    pub anchor_instant: Instant,
    pub anchor_qpc_ms: f64,
    starts: HashMap<u64, StartOp>,
    names: HashMap<u64, String>,
    name_order: VecDeque<u64>,
}

impl EtwShared {
    pub fn unavailable(error: impl Into<String>) -> Self {
        Self {
            available: false,
            error: Some(error.into()),
            ops: VecDeque::new(),
            frames_seen: 0,
            ops_seen: 0,
            start_instant: Instant::now(),
            start_qpc: 0,
            qpc_freq: 1,
            anchor_instant: Instant::now(),
            anchor_qpc_ms: 0.0,
            starts: HashMap::new(),
            names: HashMap::new(),
            name_order: VecDeque::new(),
        }
    }

    pub fn file_ops_between(&self, from: Instant, to: Instant) -> Vec<FileOp> {
        self.ops
            .iter()
            .filter(|op| op.at >= from && op.at <= to)
            .cloned()
            .collect()
    }

    pub fn recent_ops(&self, since: Instant) -> Vec<FileOp> {
        self.ops
            .iter()
            .filter(|op| op.at >= since)
            .cloned()
            .collect()
    }
}

struct CallbackContext {
    shared: Arc<Mutex<EtwShared>>,
}

struct StartOp {
    at: Instant,
    qpc: i64,
    file_key: u64,
    bytes: u64,
    write: bool,
    pid: u32,
    thread_id: u32,
    file: Option<String>,
}

pub struct EtwLogger {
    stop: Arc<AtomicBool>,
    session_name: Vec<u16>,
    thread: Option<thread::JoinHandle<()>>,
    callback_context: *mut CallbackContext,
    shared: Arc<Mutex<EtwShared>>,
}

impl EtwLogger {
    pub fn shared(&self) -> Arc<Mutex<EtwShared>> {
        Arc::clone(&self.shared)
    }
}

impl Drop for EtwLogger {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::SeqCst);
        stop_session(&self.session_name);
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
        if !self.callback_context.is_null() {
            unsafe {
                drop(Box::from_raw(self.callback_context));
            }
            self.callback_context = std::ptr::null_mut();
        }
    }
}

/// Start a real-time Kernel-File session. Returns a logger even when Windows
/// refuses the session: `shared.available` then contains the reason.
pub fn start(
    pid: u32,
    frame_qpc_ms: f64,
    frame_at: Instant,
) -> (Option<EtwLogger>, Arc<Mutex<EtwShared>>) {
    let mut freq = 0i64;
    unsafe {
        QueryPerformanceFrequency(&mut freq);
    }
    if freq <= 0 {
        freq = 10_000_000;
    }
    let mut qpc = 0i64;
    unsafe {
        QueryPerformanceCounter(&mut qpc);
    }
    let start_instant = Instant::now();
    let (anchor_instant, anchor_qpc_ms) = if frame_qpc_ms > 0.0 {
        (frame_at, frame_qpc_ms)
    } else {
        (start_instant, qpc as f64 * 1000.0 / freq as f64)
    };
    let shared = Arc::new(Mutex::new(EtwShared {
        available: false,
        error: None,
        ops: VecDeque::new(),
        frames_seen: 0,
        ops_seen: 0,
        start_instant,
        start_qpc: qpc,
        qpc_freq: freq,
        anchor_instant,
        anchor_qpc_ms,
        starts: HashMap::new(),
        names: HashMap::new(),
        name_order: VecDeque::new(),
    }));

    match start_inner(pid, Arc::clone(&shared)) {
        Ok(logger) => (Some(logger), shared),
        Err(err) => {
            if let Ok(mut guard) = shared.lock() {
                guard.available = false;
                guard.error = Some(err);
            }
            (None, shared)
        }
    }
}

fn start_inner(pid: u32, shared: Arc<Mutex<EtwShared>>) -> Result<EtwLogger, String> {
    let name = format!("FODStutterFiles-{pid}");
    let wide: Vec<u16> = name.encode_utf16().chain(std::iter::once(0)).collect();
    let mut properties = properties_buffer(&wide)?;
    let props = properties.as_mut_ptr() as *mut EVENT_TRACE_PROPERTIES;
    unsafe {
        (*props).Wnode.ClientContext = 1;
        (*props).LogFileMode = EVENT_TRACE_REAL_TIME_MODE;
        (*props).FlushTimer = 1;
    }
    let mut handle = CONTROLTRACE_HANDLE { Value: 0 };
    let mut status = unsafe { StartTraceW(&mut handle, wide.as_ptr(), props) };
    if status == 183 {
        stop_session(&wide);
        status = unsafe { StartTraceW(&mut handle, wide.as_ptr(), props) };
    }
    if status != ERROR_SUCCESS {
        return Err(format!(
            "StartTraceW failed: {}",
            windows_error_text(status)
        ));
    }

    let provider = KERNEL_FILE_GUID;
    let status = unsafe {
        EnableTraceEx2(
            handle,
            &provider,
            EVENT_CONTROL_CODE_ENABLE_PROVIDER,
            TRACE_LEVEL_VERBOSE as u8,
            u64::MAX,
            0,
            0,
            std::ptr::null(),
        )
    };
    if status != ERROR_SUCCESS {
        stop_session(&wide);
        return Err(format!(
            "Kernel-File provider unavailable: {}",
            windows_error_text(status)
        ));
    }
    if let Ok(mut guard) = shared.lock() {
        guard.available = true;
        guard.error = None;
    }

    let context = Box::into_raw(Box::new(CallbackContext {
        shared: Arc::clone(&shared),
    }));
    let stop = Arc::new(AtomicBool::new(false));
    let thread_stop = Arc::clone(&stop);
    let thread_wide = wide.clone();
    let thread_context = context as usize;
    let thread = thread::Builder::new()
        .name("stutter-etw".to_owned())
        .spawn(move || {
            trace_loop(thread_wide, thread_stop, thread_context);
        });
    let thread = match thread {
        Ok(thread) => thread,
        Err(err) => {
            stop_session(&wide);
            unsafe {
                drop(Box::from_raw(context));
            }
            return Err(err.to_string());
        }
    };

    Ok(EtwLogger {
        stop,
        session_name: wide,
        thread: Some(thread),
        callback_context: context,
        shared,
    })
}

fn trace_loop(name: Vec<u16>, stop: Arc<AtomicBool>, context: usize) {
    let mut logfile: EVENT_TRACE_LOGFILEW = unsafe { std::mem::zeroed() };
    logfile.LoggerName = name.as_ptr() as *mut u16;
    logfile.Anonymous1.ProcessTraceMode = PROCESS_TRACE_MODE_REAL_TIME
        | PROCESS_TRACE_MODE_EVENT_RECORD
        | PROCESS_TRACE_MODE_RAW_TIMESTAMP;
    logfile.Anonymous2.EventRecordCallback = Some(event_callback);
    logfile.Context = context as *mut c_void;
    let trace = unsafe { OpenTraceW(&mut logfile) };
    if trace.Value == u64::MAX {
        set_error(context, "OpenTraceW failed");
        stop_session(&name);
        return;
    }
    unsafe {
        ProcessTrace(&trace, 1, std::ptr::null(), std::ptr::null());
        CloseTrace(trace);
    }
    if stop.load(Ordering::SeqCst) {
        return;
    }
    set_error(context, "ETW session stopped");
    stop_session(&name);
}

fn set_error(context: usize, text: &str) {
    let context = context as *const CallbackContext;
    let Some(context) = (unsafe { context.as_ref() }) else {
        return;
    };
    if let Ok(mut shared) = context.shared.lock() {
        shared.available = false;
        shared.error = Some(text.to_owned());
    }
}

unsafe extern "system" fn event_callback(record: *mut EVENT_RECORD) {
    if record.is_null() {
        return;
    }
    let record = unsafe { &*record };
    let context = record.UserContext as *const CallbackContext;
    if context.is_null() {
        return;
    }
    let context = unsafe { &*context };
    let Ok(mut shared) = context.shared.lock() else {
        return;
    };
    if !shared.available {
        return;
    }
    shared.frames_seen = shared.frames_seen.saturating_add(1);
    let header = &record.EventHeader;
    let id = header.EventDescriptor.Id;
    let pid = header.ProcessId;
    let thread_id = header.ThreadId;
    let user = record.UserData as *const u8;
    let len = record.UserDataLength as usize;
    if user.is_null() || len == 0 {
        return;
    }
    let payload = unsafe { std::slice::from_raw_parts(user, len) };
    let ts = header.TimeStamp;
    let qpc_ms = ((ts - shared.start_qpc) as f64) * 1000.0 / shared.qpc_freq.max(1) as f64;
    if !(0.0..=86_400_000.0).contains(&qpc_ms) {
        return;
    }
    let absolute_ms = shared.start_qpc as f64 * 1000.0 / shared.qpc_freq.max(1) as f64 + qpc_ms;
    let offset_ms = absolute_ms - shared.anchor_qpc_ms;
    if !(-60_000.0..=86_400_000.0).contains(&offset_ms) {
        return;
    }
    let at = if offset_ms >= 0.0 {
        shared.anchor_instant + Duration::from_secs_f64(offset_ms / 1000.0)
    } else {
        shared
            .anchor_instant
            .checked_sub(Duration::from_secs_f64(-offset_ms / 1000.0))
            .unwrap_or(shared.anchor_instant)
    };
    match id {
        EVENT_NAME_CREATE => {
            if payload.len() >= 8 {
                let file_key = read_u64(payload, 0);
                let raw = read_utf16(payload, 8);
                if !raw.is_empty() {
                    remember_name(&mut shared, file_key, normalize_path(&raw));
                }
            }
        }
        EVENT_NAME_DELETE => {
            if payload.len() >= 8 {
                let file_key = read_u64(payload, 0);
                shared.names.remove(&file_key);
            }
        }
        EVENT_CREATE => {
            if payload.len() >= 32 {
                let irp = read_u64(payload, 0);
                let file = read_utf16(payload, 32);
                let file = if file.is_empty() {
                    None
                } else {
                    Some(normalize_path(&file))
                };
                remember_start(
                    &mut shared,
                    irp,
                    StartOp {
                        at,
                        qpc: ts,
                        file_key: 0,
                        bytes: 0,
                        write: false,
                        pid,
                        thread_id,
                        file,
                    },
                );
            }
        }
        EVENT_READ | EVENT_WRITE => {
            if payload.len() >= 48 {
                let irp = read_u64(payload, 8);
                let file_key = read_u64(payload, 24);
                let bytes = read_u32(payload, 36) as u64;
                remember_start(
                    &mut shared,
                    irp,
                    StartOp {
                        at,
                        qpc: ts,
                        file_key,
                        bytes,
                        write: id == EVENT_WRITE,
                        pid,
                        thread_id,
                        file: None,
                    },
                );
            }
        }
        EVENT_OPERATION_END => {
            if payload.len() >= 8 {
                let irp = read_u64(payload, 0);
                if let Some(start) = shared.starts.remove(&irp) {
                    if start.qpc > 0 && ts >= start.qpc {
                        let duration_ms =
                            ((ts - start.qpc) as f64) * 1000.0 / shared.qpc_freq.max(1) as f64;
                        if duration_ms >= 0.05 && duration_ms <= 60_000.0 {
                            let file = start
                                .file
                                .clone()
                                .or_else(|| shared.names.get(&start.file_key).cloned());
                            let op = FileOp {
                                at: start.at,
                                qpc_ms: ((start.qpc - shared.start_qpc) as f64) * 1000.0
                                    / shared.qpc_freq.max(1) as f64,
                                duration_ms: duration_ms as f32,
                                bytes: start.bytes,
                                file: file.unwrap_or_else(|| "unknown".to_owned()),
                                pid: if start.pid == 4 { pid } else { start.pid },
                                thread_id: start.thread_id,
                                write: start.write,
                            };
                            shared.ops_seen = shared.ops_seen.saturating_add(1);
                            shared.ops.push_back(op);
                            while shared.ops.len() > MAX_OPS {
                                shared.ops.pop_front();
                            }
                        }
                    }
                }
            }
        }
        _ => {}
    }
    if shared.starts.len() > MAX_STARTS {
        let cutoff = at.checked_sub(Duration::from_secs(30)).unwrap_or(at);
        shared.starts.retain(|_, start| start.at >= cutoff);
    }
}

fn remember_start(shared: &mut EtwShared, irp: u64, op: StartOp) {
    if irp == 0 {
        return;
    }
    shared.starts.insert(irp, op);
}

fn remember_name(shared: &mut EtwShared, key: u64, name: String) {
    if key == 0 || name.is_empty() {
        return;
    }
    shared.names.insert(key, name);
    shared.name_order.push_back(key);
    while shared.name_order.len() > MAX_NAMES {
        if let Some(old) = shared.name_order.pop_front() {
            shared.names.remove(&old);
        }
    }
}

fn read_u32(data: &[u8], offset: usize) -> u32 {
    data.get(offset..offset + 4)
        .and_then(|slice| slice.try_into().ok())
        .map(u32::from_le_bytes)
        .unwrap_or(0)
}

fn read_u64(data: &[u8], offset: usize) -> u64 {
    data.get(offset..offset + 8)
        .and_then(|slice| slice.try_into().ok())
        .map(u64::from_le_bytes)
        .unwrap_or(0)
}

fn read_utf16(data: &[u8], offset: usize) -> String {
    let Some(rest) = data.get(offset..) else {
        return String::new();
    };
    if rest.len() < 2 {
        return String::new();
    }
    let mut units = Vec::with_capacity(rest.len() / 2);
    let mut index = 0;
    while index + 1 < rest.len() {
        let unit = u16::from_le_bytes([rest[index], rest[index + 1]]);
        if unit == 0 {
            break;
        }
        units.push(unit);
        index += 2;
        if units.len() >= 1024 {
            break;
        }
    }
    String::from_utf16_lossy(&units)
}

fn properties_buffer(name: &[u16]) -> Result<Vec<u8>, String> {
    let size = size_of::<EVENT_TRACE_PROPERTIES>();
    let total = size + name.len() * 2 + 8;
    let mut buffer = vec![0u8; total];
    let props = buffer.as_mut_ptr() as *mut EVENT_TRACE_PROPERTIES;
    unsafe {
        (*props).Wnode.BufferSize = total as u32;
        (*props).Wnode.Flags = WNODE_FLAG_TRACED_GUID;
        (*props).LoggerNameOffset = size as u32;
    }
    let name_bytes =
        unsafe { std::slice::from_raw_parts(name.as_ptr() as *const u8, name.len() * 2) };
    buffer[size..size + name_bytes.len()].copy_from_slice(name_bytes);
    Ok(buffer)
}

fn stop_session(name: &[u16]) {
    let Ok(mut buffer) = properties_buffer(name) else {
        return;
    };
    let props = buffer.as_mut_ptr() as *mut EVENT_TRACE_PROPERTIES;
    unsafe {
        ControlTraceW(
            CONTROLTRACE_HANDLE { Value: 0 },
            name.as_ptr(),
            props,
            EVENT_TRACE_CONTROL_STOP,
        );
    }
}

fn windows_error_text(code: u32) -> String {
    match code {
        5 => "access denied (run as administrator)".to_owned(),
        183 => "session already exists".to_owned(),
        _ => format!("Windows error {code}"),
    }
}

fn normalize_path(path: &str) -> String {
    let path = path.trim_end_matches(char::from(0));
    static DOS_DEVICES: OnceLock<Vec<(String, String)>> = OnceLock::new();
    let devices = DOS_DEVICES.get_or_init(|| {
        let mut result = Vec::new();
        for letter in b'A'..=b'Z' {
            let device = format!("{}:", letter as char);
            let wide: Vec<u16> = device.encode_utf16().chain(std::iter::once(0)).collect();
            let mut buffer = vec![0u16; 1024];
            let len =
                unsafe { QueryDosDeviceW(wide.as_ptr(), buffer.as_mut_ptr(), buffer.len() as u32) };
            if len > 0 {
                let target = String::from_utf16_lossy(&buffer[..len as usize]);
                // QueryDosDeviceW returns a MULTI_SZ list; only the first
                // string is the volume target.
                let target = target.trim_end_matches(char::from(0)).to_owned();
                if !target.is_empty() {
                    result.push((target, device));
                }
            }
        }
        result
    });
    for (target, drive) in devices {
        if let Some(rest) = path.strip_prefix(target) {
            return format!("{drive}{rest}");
        }
    }
    path.to_owned()
}

/// Foreground window owner and process name. Returns `None` for the desktop,
/// the FOD process and windows with no process.
pub fn foreground_process(exclude_pid: u32) -> Option<(u32, String)> {
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        GetForegroundWindow, GetWindowThreadProcessId, IsIconic,
    };
    unsafe {
        let hwnd = GetForegroundWindow();
        if hwnd.is_null() || IsIconic(hwnd) != 0 {
            return None;
        }
        let mut pid = 0u32;
        GetWindowThreadProcessId(hwnd, &mut pid);
        if pid == 0 || pid == exclude_pid {
            return None;
        }
        let name = process_name(pid)?;
        Some((pid, name))
    }
}

pub fn process_name(pid: u32) -> Option<String> {
    unsafe {
        let handle = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid);
        if handle.is_null() {
            return None;
        }
        let mut buffer = vec![0u16; 1024];
        let mut size = buffer.len() as u32;
        let ok = QueryFullProcessImageNameW(handle, 0, buffer.as_mut_ptr(), &mut size);
        windows_sys::Win32::Foundation::CloseHandle(handle);
        if ok == 0 || size == 0 {
            return None;
        }
        let full = String::from_utf16_lossy(&buffer[..size as usize]);
        let name = full.rsplit(['\\', '/']).next().unwrap_or(&full);
        Some(name.to_owned())
    }
}

// EtwShared carries the parse maps while the callback runs. Keeping them in a
// separate struct would need a second lock on the hot path.
