use std::ffi::c_void;
use std::mem::size_of;
use std::os::windows::ffi::OsStrExt;
use std::os::windows::process::CommandExt;
use std::path::Path;
use std::process::Command;
use std::ptr::null;

use sysinfo::System;
use windows_sys::Win32::Foundation::{CloseHandle, HWND, INVALID_HANDLE_VALUE, LPARAM};
use windows_sys::Win32::Graphics::Dwm::{
    DWMWA_BORDER_COLOR, DWMWA_NCRENDERING_POLICY, DWMWA_USE_IMMERSIVE_DARK_MODE,
    DwmSetWindowAttribute,
};
use windows_sys::Win32::Graphics::Gdi::{
    BI_RGB, BITMAP, BITMAPINFO, CreateRectRgn, DIB_RGB_COLORS, DISPLAY_DEVICEW, DeleteObject,
    EnumDisplayDevicesW, GetDC, GetDIBits, GetObjectW, GetWindowRgn, RGN_ERROR, ReleaseDC,
    SetWindowRgn,
};
use windows_sys::Win32::Storage::FileSystem::{
    CreateFileW, FILE_SHARE_READ, FILE_SHARE_WRITE, OPEN_EXISTING,
};
use windows_sys::Win32::System::IO::DeviceIoControl;
use windows_sys::Win32::System::Ioctl::{
    DEVICE_SEEK_PENALTY_DESCRIPTOR, IOCTL_STORAGE_QUERY_PROPERTY, PropertyStandardQuery,
    STORAGE_PROPERTY_QUERY, StorageDeviceSeekPenaltyProperty,
};
use windows_sys::Win32::System::Performance::{
    PDH_FMT_COUNTERVALUE_ITEM_W, PDH_FMT_DOUBLE, PDH_HCOUNTER, PDH_HQUERY, PdhAddEnglishCounterW,
    PdhCloseQuery, PdhCollectQueryData, PdhGetFormattedCounterArrayW, PdhOpenQueryW,
};
use windows_sys::Win32::System::Threading::GetCurrentProcessId;
use windows_sys::Win32::UI::Shell::{ExtractIconExW, IsUserAnAdmin, ShellExecuteW};
use windows_sys::Win32::UI::WindowsAndMessaging::{
    DestroyIcon, EnumWindows, GWL_EXSTYLE, GetForegroundWindow, GetIconInfo, GetWindowLongW,
    GetWindowThreadProcessId, HWND_TOPMOST, ICONINFO, IsWindowVisible, SW_SHOWNORMAL,
    SWP_NOACTIVATE, SWP_NOMOVE, SWP_NOOWNERZORDER, SWP_NOSIZE, SetWindowPos, WS_EX_TOPMOST,
};
use winreg::RegKey;
use winreg::enums::{HKEY_LOCAL_MACHINE, KEY_READ};

fn unknown() -> &'static str {
    tr!("Unknown", "Неизвестно")
}

#[allow(dead_code)]
#[derive(Clone, Debug)]
pub struct SystemSummary {
    pub cpu_full: String,
    pub cpu_short: String,
    pub cpu_extra: String,
    pub gpu_full: String,
    pub gpu_main: String,
    pub gpu_short: String,
    pub ram: String,
    pub ram_speed_mhz: u32,
    pub board: String,
    pub board_short: String,
    pub os_full: String,
    pub os_short: String,
}

impl Default for SystemSummary {
    fn default() -> Self {
        Self {
            cpu_full: unknown().to_owned(),
            cpu_short: unknown().to_owned(),
            cpu_extra: String::new(),
            gpu_full: unknown().to_owned(),
            gpu_main: unknown().to_owned(),
            gpu_short: unknown().to_owned(),
            ram: unknown().to_owned(),
            ram_speed_mhz: 0,
            board: unknown().to_owned(),
            board_short: unknown().to_owned(),
            os_full: unknown().to_owned(),
            os_short: unknown().to_owned(),
        }
    }
}

fn reg_string(path: &str, name: &str) -> Option<String> {
    let hklm = RegKey::predef(HKEY_LOCAL_MACHINE);
    let key = hklm.open_subkey_with_flags(path, KEY_READ).ok()?;
    key.get_value::<String, _>(name).ok()
}

fn reg_u32(path: &str, name: &str) -> Option<u32> {
    let hklm = RegKey::predef(HKEY_LOCAL_MACHINE);
    let key = hklm.open_subkey_with_flags(path, KEY_READ).ok()?;
    key.get_value::<u32, _>(name).ok()
}

fn ram_speed_mhz() -> u32 {
    const CREATE_NO_WINDOW: u32 = 0x0800_0000;
    let output = Command::new("powershell.exe")
        .args([
            "-NoProfile",
            "-NonInteractive",
            "-Command",
            "(Get-CimInstance Win32_PhysicalMemory | Select-Object -First 1 -ExpandProperty Speed)",
        ])
        .creation_flags(CREATE_NO_WINDOW)
        .output();
    if let Ok(output) = output {
        if output.status.success() {
            if let Ok(value) = String::from_utf8_lossy(&output.stdout)
                .trim()
                .parse::<u32>()
            {
                return value;
            }
        }
    }
    0
}

fn wide_to_string(wide: &[u16]) -> String {
    let end = wide.iter().position(|c| *c == 0).unwrap_or(wide.len());
    String::from_utf16_lossy(&wide[..end]).trim().to_owned()
}

fn pwstr_to_string(ptr: *const u16) -> String {
    if ptr.is_null() {
        return String::new();
    }
    let mut len = 0usize;
    unsafe {
        while *ptr.add(len) != 0 && len < 1024 {
            len += 1;
        }
        String::from_utf16_lossy(std::slice::from_raw_parts(ptr, len))
    }
}

pub fn get_gpu_names() -> Vec<String> {
    let mut names = Vec::new();
    let mut index = 0u32;
    loop {
        let mut device = DISPLAY_DEVICEW {
            cb: size_of::<DISPLAY_DEVICEW>() as u32,
            ..Default::default()
        };
        let ok = unsafe { EnumDisplayDevicesW(null(), index, &mut device, 0) };
        if ok == 0 {
            break;
        }
        // DISPLAY_DEVICE_ATTACHED_TO_DESKTOP
        if device.StateFlags & 0x1 != 0 {
            let name = wide_to_string(&device.DeviceString);
            if !name.is_empty() && !names.iter().any(|n| n == &name) {
                names.push(name);
            }
        }
        index += 1;
    }
    names
}

fn os_parts() -> (String, String, String, Option<u32>) {
    let path = r"SOFTWARE\Microsoft\Windows NT\CurrentVersion";
    let mut product = reg_string(path, "ProductName").unwrap_or_else(|| "Windows".to_owned());
    let display = reg_string(path, "DisplayVersion").unwrap_or_default();
    let build = reg_string(path, "CurrentBuildNumber")
        .or_else(|| reg_string(path, "CurrentBuild"))
        .unwrap_or_default();
    let ubr = reg_u32(path, "UBR");
    if build.parse::<u32>().map(|b| b >= 22000).unwrap_or(false) {
        product = product.replace("Windows 10", "Windows 11");
    }
    (product, display, build, ubr)
}

fn get_os_full() -> String {
    let (product, display, build, ubr) = os_parts();
    let mut parts = vec![product];
    if !display.is_empty() {
        parts.push(tr_fmt!("version {display}", "версия {display}"));
    }
    if !build.is_empty() {
        let build_text = match ubr {
            Some(ubr) => tr_fmt!("build {build}.{ubr}", "сборка {build}.{ubr}"),
            None => tr_fmt!("build {build}", "сборка {build}"),
        };
        parts.push(build_text);
    }
    parts.push(if std::env::consts::ARCH == "x86" {
        "32-bit".to_owned()
    } else {
        "64-bit".to_owned()
    });
    parts.join(", ")
}

fn get_os_short() -> String {
    let (product, display, _, _) = os_parts();
    if display.is_empty() {
        product
    } else {
        format!("{product} ({display})")
    }
}

fn short_cpu(name: &str) -> String {
    let mut s = name.split('\n').next().unwrap_or(name).to_owned();
    for token in [
        "(R)",
        "(TM)",
        "CPU",
        "Processor",
        "Dual-Core",
        "Quad-Core",
        "Hexa-Core",
        "Octa-Core",
        "4-Core",
        "6-Core",
        "8-Core",
        "10-Core",
        "12-Core",
        "16-Core",
        "20-Core",
        "24-Core",
        "32-Core",
    ] {
        s = s.replace(token, "");
    }
    s.split_whitespace().collect::<Vec<_>>().join(" ")
}

fn short_gpu(name: &str) -> String {
    let s = name.trim();
    for prefix in ["AMD ", "NVIDIA ", "Intel(R) ", "Intel "] {
        if let Some(rest) = s.strip_prefix(prefix) {
            return rest.trim().to_owned();
        }
    }
    s.to_owned()
}

fn board_short(manufacturer: &str, product: &str) -> String {
    let mut man = manufacturer.trim().to_owned();
    for token in [
        " Technology Co., Ltd.",
        " Technology Corporation",
        " Co., Ltd.",
        " Corporation",
        " Inc.",
        " Ltd.",
    ] {
        man = man.replace(token, "");
    }
    let man = man.trim();
    let product = product.trim();
    if !man.is_empty() && !product.is_empty() {
        if product.to_lowercase().starts_with(&man.to_lowercase()) {
            product.to_owned()
        } else {
            format!("{man} {product}")
        }
    } else if !product.is_empty() {
        product.to_owned()
    } else if !man.is_empty() {
        man.to_owned()
    } else {
        unknown().to_owned()
    }
}

pub fn collect_summary() -> SystemSummary {
    let cpu_full = reg_string(
        r"HARDWARE\DESCRIPTION\System\CentralProcessor\0",
        "ProcessorNameString",
    )
    .or_else(|| std::env::var("PROCESSOR_IDENTIFIER").ok())
    .unwrap_or_else(|| unknown().to_owned())
    .trim()
    .to_owned();

    let Ok(system) = System::new_all() else {
        return SystemSummary::default();
    };
    let logical = system.cpus().len();
    let physical = System::physical_core_count().unwrap_or(0);
    let cpu_extra = if physical > 0 && logical > 0 {
        tr_fmt!(
            "{physical} cores / {logical} threads",
            "{physical} ядер / {logical} потоков"
        )
    } else {
        String::new()
    };

    let gpus = get_gpu_names();
    let gpu_full = if gpus.is_empty() {
        unknown().to_owned()
    } else {
        gpus.join(", ")
    };
    let gpu_main = gpus
        .first()
        .map(|s| s.trim().to_owned())
        .unwrap_or_else(|| unknown().to_owned());
    let gpu_short = gpus
        .first()
        .map(|s| short_gpu(s))
        .unwrap_or_else(|| unknown().to_owned());

    let total_bytes = system.total_memory();
    let ram = if total_bytes > 0 {
        tr_fmt!(
            "{} GB",
            "{} ГБ",
            (total_bytes as f64 / 1024.0 / 1024.0 / 1024.0).round() as u64
        )
    } else {
        unknown().to_owned()
    };

    let board_man = reg_string(r"HARDWARE\DESCRIPTION\System\BIOS", "BaseBoardManufacturer")
        .unwrap_or_default();
    let board_prod =
        reg_string(r"HARDWARE\DESCRIPTION\System\BIOS", "BaseBoardProduct").unwrap_or_default();
    let board = format!("{} {}", board_man.trim(), board_prod.trim())
        .trim()
        .to_owned();
    let board = if board.is_empty() {
        unknown().to_owned()
    } else {
        board
    };

    SystemSummary {
        cpu_short: short_cpu(&cpu_full),
        cpu_full,
        cpu_extra,
        gpu_full,
        gpu_main,
        gpu_short,
        ram,
        ram_speed_mhz: ram_speed_mhz(),
        board_short: board_short(&board_man, &board_prod),
        board,
        os_full: get_os_full(),
        os_short: get_os_short(),
    }
}

pub struct GpuMonitor {
    query: PDH_HQUERY,
    counter: PDH_HCOUNTER,
    ok: bool,
}

impl GpuMonitor {
    pub fn new() -> Self {
        let mut monitor = Self {
            query: std::ptr::null_mut(),
            counter: std::ptr::null_mut(),
            ok: false,
        };
        unsafe {
            if PdhOpenQueryW(std::ptr::null(), 0, &mut monitor.query) != 0 {
                return monitor;
            }
            let path: Vec<u16> = r"\GPU Engine(*)\Utilization Percentage"
                .encode_utf16()
                .chain(std::iter::once(0))
                .collect();
            if PdhAddEnglishCounterW(monitor.query, path.as_ptr(), 0, &mut monitor.counter) != 0 {
                return monitor;
            }
            PdhCollectQueryData(monitor.query);
            monitor.ok = true;
        }
        monitor
    }

    pub fn get(&mut self) -> Option<f32> {
        if !self.ok {
            return None;
        }
        unsafe {
            if PdhCollectQueryData(self.query) != 0 {
                return None;
            }
            let mut size = 0u32;
            let mut count = 0u32;
            let _ = PdhGetFormattedCounterArrayW(
                self.counter,
                PDH_FMT_DOUBLE,
                &mut size,
                &mut count,
                std::ptr::null_mut(),
            );
            if size == 0 || count == 0 {
                return None;
            }
            let mut buffer = vec![0u64; (size as usize).div_ceil(8)];
            let rc = PdhGetFormattedCounterArrayW(
                self.counter,
                PDH_FMT_DOUBLE,
                &mut size,
                &mut count,
                buffer.as_mut_ptr() as *mut PDH_FMT_COUNTERVALUE_ITEM_W,
            );
            if rc != 0 {
                return None;
            }
            let items = std::slice::from_raw_parts(
                buffer.as_ptr() as *const PDH_FMT_COUNTERVALUE_ITEM_W,
                count as usize,
            );
            let mut total = 0.0f64;
            for item in items {
                let name = pwstr_to_string(item.szName).to_lowercase();
                if name.contains("engtype_3d") {
                    total += item.FmtValue.Anonymous.doubleValue;
                }
            }
            Some(total.min(100.0) as f32)
        }
    }
}

impl Drop for GpuMonitor {
    fn drop(&mut self) {
        if !self.query.is_null() {
            unsafe {
                PdhCloseQuery(self.query);
            }
            self.query = std::ptr::null_mut();
        }
    }
}

pub fn is_admin() -> bool {
    unsafe { IsUserAnAdmin() != 0 }
}

pub fn relaunch_elevated() -> bool {
    let Ok(exe) = std::env::current_exe() else {
        return false;
    };
    let args = std::env::args().skip(1).collect::<Vec<_>>();
    let command_line = args
        .iter()
        .map(|arg| quote_arg(arg))
        .collect::<Vec<_>>()
        .join(" ");
    let exe_w: Vec<u16> = exe
        .as_os_str()
        .encode_wide()
        .chain(std::iter::once(0))
        .collect();
    let args_w: Vec<u16> = command_line
        .encode_utf16()
        .chain(std::iter::once(0))
        .collect();
    let operation: Vec<u16> = "runas\0".encode_utf16().collect();
    let result = unsafe {
        ShellExecuteW(
            std::ptr::null_mut(),
            operation.as_ptr(),
            exe_w.as_ptr(),
            args_w.as_ptr(),
            std::ptr::null(),
            SW_SHOWNORMAL,
        )
    };
    result as isize > 32
}

fn quote_arg(arg: &str) -> String {
    if arg.is_empty() {
        return "\"\"".to_owned();
    }
    if arg
        .chars()
        .any(|c| c.is_whitespace() || c == '"' || c == '\t')
    {
        let mut out = String::from("\"");
        let mut backslashes = 0;
        for ch in arg.chars() {
            match ch {
                '\\' => backslashes += 1,
                '"' => {
                    out.push_str(&"\\".repeat(backslashes * 2 + 1));
                    out.push('"');
                    backslashes = 0;
                }
                _ => {
                    out.push_str(&"\\".repeat(backslashes));
                    backslashes = 0;
                    out.push(ch);
                }
            }
        }
        out.push_str(&"\\".repeat(backslashes));
        out.push('"');
        out
    } else {
        arg.to_owned()
    }
}

pub fn visible_process_ids() -> std::collections::HashSet<u32> {
    let mut ids = std::collections::HashSet::new();
    unsafe extern "system" fn callback(hwnd: HWND, lparam: LPARAM) -> i32 {
        if unsafe { IsWindowVisible(hwnd) } != 0 {
            let mut pid = 0u32;
            unsafe {
                GetWindowThreadProcessId(hwnd, &mut pid);
            }
            if pid != 0 {
                let ids = unsafe { &mut *(lparam as *mut std::collections::HashSet<u32>) };
                ids.insert(pid);
            }
        }
        1
    }
    unsafe {
        EnumWindows(Some(callback), &mut ids as *mut _ as LPARAM);
    }
    ids
}

pub fn set_dark_titlebar(hwnd: *mut c_void) {
    if hwnd.is_null() {
        return;
    }
    let enabled: i32 = 1;
    unsafe {
        let _ = DwmSetWindowAttribute(
            hwnd,
            DWMWA_USE_IMMERSIVE_DARK_MODE as u32,
            &enabled as *const _ as *const c_void,
            size_of::<i32>() as u32,
        );
    }
}

/// Removes the system frame and shadow from transparent always-on-top overlay windows.
pub fn strip_overlay_window_frames() {
    unsafe extern "system" fn callback(hwnd: HWND, lparam: LPARAM) -> i32 {
        let pid = lparam as u32;
        let mut window_pid = 0u32;
        unsafe {
            GetWindowThreadProcessId(hwnd, &mut window_pid);
        }
        if window_pid != pid || unsafe { IsWindowVisible(hwnd) } == 0 {
            return 1;
        }
        let ex_style = unsafe { GetWindowLongW(hwnd, GWL_EXSTYLE) } as u32;
        if ex_style & WS_EX_TOPMOST == 0 {
            return 1;
        }
        let border_none: u32 = 0xFFFF_FFFE;
        let nc_disabled: i32 = 1;
        unsafe {
            let _ = DwmSetWindowAttribute(
                hwnd,
                DWMWA_BORDER_COLOR as u32,
                &border_none as *const _ as *const c_void,
                size_of::<u32>() as u32,
            );
            let _ = DwmSetWindowAttribute(
                hwnd,
                DWMWA_NCRENDERING_POLICY as u32,
                &nc_disabled as *const _ as *const c_void,
                size_of::<i32>() as u32,
            );
        }
        // For borderless windows with a shadow, winit reserves 1px of non-client area
        // at the top (WM_NCCALCSIZE), and DWM draws a dark strip there. We clip
        // only that pixel: the client area and its size stay unchanged.
        let probe = unsafe { CreateRectRgn(0, 0, 0, 0) };
        if !probe.is_null() {
            let region_type = unsafe { GetWindowRgn(hwnd, probe) };
            unsafe {
                DeleteObject(probe);
            }
            if region_type == RGN_ERROR {
                let clip = unsafe { CreateRectRgn(0, 1, 32767, 32767) };
                if !clip.is_null() {
                    // After a successful SetWindowRgn the region is owned by the system.
                    unsafe {
                        SetWindowRgn(hwnd, clip, 1);
                    }
                }
            }
        }
        1
    }
    unsafe {
        EnumWindows(Some(callback), GetCurrentProcessId() as LPARAM);
    }
}

/// PID of the process owning the foreground window.
pub fn foreground_process_id() -> Option<u32> {
    let hwnd = unsafe { GetForegroundWindow() };
    if hwnd.is_null() {
        return None;
    }
    let mut pid = 0u32;
    unsafe {
        GetWindowThreadProcessId(hwnd, &mut pid);
    }
    (pid != 0).then_some(pid)
}

/// Keeps the overlay above games without touching DWM frame attributes.
/// Re-applying `DWMWA_NCRENDERING_POLICY` makes Windows repaint the window
/// border, which briefly shows a white outline over the game.
pub fn raise_overlay_window() {
    unsafe extern "system" fn callback(hwnd: HWND, lparam: LPARAM) -> i32 {
        let pid = lparam as u32;
        let mut window_pid = 0u32;
        unsafe {
            GetWindowThreadProcessId(hwnd, &mut window_pid);
        }
        if window_pid != pid || unsafe { IsWindowVisible(hwnd) } == 0 {
            return 1;
        }
        let ex_style = unsafe { GetWindowLongW(hwnd, GWL_EXSTYLE) } as u32;
        if ex_style & WS_EX_TOPMOST == 0 {
            return 1;
        }
        unsafe {
            SetWindowPos(
                hwnd,
                HWND_TOPMOST,
                0,
                0,
                0,
                0,
                SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE | SWP_NOOWNERZORDER,
            );
        }
        1
    }
    unsafe {
        EnumWindows(Some(callback), GetCurrentProcessId() as LPARAM);
    }
}

#[derive(Clone, Debug, Default)]
pub struct GpuInventory {
    pub name: String,
    pub driver: String,
    pub integrated: bool,
}

#[derive(Clone, Debug, Default)]
pub struct RamInventory {
    pub size_bytes: u64,
    pub speed_mhz: u32,
    pub configured_mhz: u32,
    pub manufacturer: String,
    pub part_number: String,
    pub slot: String,
    pub kind: String,
}

#[derive(Clone, Debug, Default)]
pub struct DiskInventory {
    pub model: String,
    pub size_bytes: u64,
    pub media: String,
    pub bus: String,
    pub kind: String,
    pub device_id: u32,
}

#[derive(Clone, Debug, Default)]
pub struct HardwareInventory {
    pub os_name: String,
    pub os_version: String,
    pub os_build: String,
    pub os_arch: String,
    pub cpu_name: String,
    pub cpu_cores: u32,
    pub cpu_threads: u32,
    pub cpu_clock_mhz: u32,
    pub cpu_socket: String,
    pub gpus: Vec<GpuInventory>,
    pub ram_total_bytes: u64,
    pub ram_slots: u32,
    pub ram_modules: Vec<RamInventory>,
    pub disks: Vec<DiskInventory>,
    pub board: String,
    pub bios: String,
    pub source: String,
}

/// Full hardware inventory. PowerShell/CIM works without administrator rights.
pub fn collect_hardware_inventory() -> HardwareInventory {
    collect_inventory_powershell().unwrap_or_else(fallback_inventory)
}

fn collect_inventory_powershell() -> Option<HardwareInventory> {
    const CREATE_NO_WINDOW: u32 = 0x0800_0000;
    let script = r#"
$ErrorActionPreference='SilentlyContinue'
[Console]::OutputEncoding=[System.Text.Encoding]::UTF8
$os=Get-CimInstance Win32_OperatingSystem
$cv=Get-ItemProperty 'HKLM:\SOFTWARE\Microsoft\Windows NT\CurrentVersion'
$cpu=Get-CimInstance Win32_Processor | Select-Object -First 1
$gpu=@(Get-CimInstance Win32_VideoController)
$ram=@(Get-CimInstance Win32_PhysicalMemory)
$arr=Get-CimInstance Win32_PhysicalMemoryArray | Select-Object -First 1
$disk=@(Get-PhysicalDisk)
if($disk.Count -eq 0){$disk=@(Get-CimInstance -Namespace root\Microsoft\Windows\Storage -ClassName MSFT_PhysicalDisk)}
$board=Get-CimInstance Win32_BaseBoard | Select-Object -First 1
$bios=Get-CimInstance Win32_BIOS | Select-Object -First 1
[pscustomobject]@{
 osCaption=$os.Caption
 osVersion=$os.Version
 osBuild=$os.BuildNumber
 osArch=$os.OSArchitecture
 displayVersion=$cv.DisplayVersion
 ubr=$cv.UBR
 edition=$cv.EditionID
 product=$cv.ProductName
 cpuName=$cpu.Name
 cpuCores=$cpu.NumberOfCores
 cpuThreads=$cpu.NumberOfLogicalProcessors
 cpuClock=$cpu.MaxClockSpeed
 cpuSocket=$cpu.SocketDesignation
 gpus=@($gpu | Select-Object Name,DriverVersion,PNPDeviceID,AdapterRAM)
 ram=@($ram | Select-Object Capacity,Speed,ConfiguredClockSpeed,Manufacturer,PartNumber,DeviceLocator,BankLabel,SMBIOSMemoryType)
 ramSlots=$arr.MemoryDevices
 disks=@($disk | Select-Object DeviceId,FriendlyName,MediaType,BusType,SpindleSpeed,Size)
 boardManufacturer=$board.Manufacturer
 boardProduct=$board.Product
 biosVendor=$bios.Manufacturer
 biosVersion=$bios.SMBIOSBIOSVersion
} | ConvertTo-Json -Depth 5 -Compress
"#;
    let output = Command::new("powershell.exe")
        .args([
            "-NoProfile",
            "-NonInteractive",
            "-ExecutionPolicy",
            "Bypass",
            "-Command",
            script,
        ])
        .creation_flags(CREATE_NO_WINDOW)
        .output()
        .ok()?;
    if !output.status.success() {
        return None;
    }
    let text = String::from_utf8_lossy(&output.stdout);
    let start = text.find('{')?;
    let end = text.rfind('}')?;
    let value: serde_json::Value = serde_json::from_str(&text[start..=end]).ok()?;
    Some(inventory_from_json(&value))
}

fn inventory_from_json(value: &serde_json::Value) -> HardwareInventory {
    let mut os_name = field_str(value, "osCaption");
    let product = field_str(value, "product");
    if os_name.is_empty() {
        os_name = product.clone();
    }
    let build = field_str(value, "osBuild");
    if build.parse::<u32>().unwrap_or(0) >= 22_000 && os_name.contains("Windows 10") {
        os_name = os_name.replace("Windows 10", "Windows 11");
    }
    let mut os_version = field_str(value, "displayVersion");
    if os_version.is_empty() {
        os_version = field_str(value, "edition");
    }
    let ubr = field_str(value, "ubr");
    let os_build = if ubr.is_empty() {
        build
    } else {
        format!("{build}.{ubr}")
    };
    let mut os_arch = field_str(value, "osArch");
    if os_arch.eq_ignore_ascii_case("64-bit") || os_arch == "64-разрядная" {
        os_arch = tr!("64-bit", "64-разрядная").to_owned();
    } else if os_arch.eq_ignore_ascii_case("32-bit") || os_arch == "32-разрядная" {
        os_arch = tr!("32-bit", "32-разрядная").to_owned();
    }

    let mut gpus = Vec::new();
    for gpu in field_array(value, "gpus") {
        let name = field_str(gpu, "Name");
        if name.is_empty() {
            continue;
        }
        gpus.push(GpuInventory {
            integrated: gpu_is_integrated(&name),
            driver: field_str(gpu, "DriverVersion"),
            name,
        });
    }

    let mut ram_modules = Vec::new();
    let mut ram_total_bytes = 0u64;
    for module in field_array(value, "ram") {
        let size = field_u64(module, "Capacity");
        let speed = field_u64(module, "Speed").min(u32::MAX as u64) as u32;
        let configured = field_u64(module, "ConfiguredClockSpeed").min(u32::MAX as u64) as u32;
        let kind_code = field_u64(module, "SMBIOSMemoryType");
        let kind = match kind_code {
            18 => "DDR",
            19 => "DDR2",
            24 => "DDR3",
            26 => "DDR4",
            27 => "LPDDR",
            28 => "LPDDR2",
            29 => "LPDDR3",
            30 => "LPDDR4",
            34 => "DDR5",
            35 => "LPDDR5",
            _ => "",
        }
        .to_owned();
        let slot = {
            let locator = field_str(module, "DeviceLocator");
            if locator.is_empty() {
                field_str(module, "BankLabel")
            } else {
                locator
            }
        };
        ram_total_bytes = ram_total_bytes.saturating_add(size);
        ram_modules.push(RamInventory {
            size_bytes: size,
            speed_mhz: speed,
            configured_mhz: configured,
            manufacturer: field_str(module, "Manufacturer"),
            part_number: field_str(module, "PartNumber"),
            slot,
            kind,
        });
    }
    if ram_total_bytes == 0 {
        if let Ok(system) = System::new_all() {
            ram_total_bytes = system.total_memory();
        }
    }
    let mut ram_slots = field_u64(value, "ramSlots").min(u32::MAX as u64) as u32;
    if ram_slots == 0 {
        ram_slots = ram_modules.len() as u32;
    }

    let mut disks = Vec::new();
    for disk in field_array(value, "disks") {
        let model = field_str(disk, "FriendlyName");
        if model.is_empty() {
            continue;
        }
        let device_id = field_u64(disk, "DeviceId").min(u32::MAX as u64) as u32;
        let media = media_text(obj_value(disk, "MediaType"));
        let bus = bus_text(obj_value(disk, "BusType"));
        let spindle = field_u64(disk, "SpindleSpeed");
        let kind = disk_kind(&media, &bus, spindle, device_id, &model);
        disks.push(DiskInventory {
            model,
            size_bytes: field_u64(disk, "Size"),
            media,
            bus,
            kind,
            device_id,
        });
    }

    let board_man = field_str(value, "boardManufacturer");
    let board_prod = field_str(value, "boardProduct");
    let board = format!("{} {}", board_man.trim(), board_prod.trim())
        .trim()
        .to_owned();
    let bios_vendor = field_str(value, "biosVendor");
    let bios_version = field_str(value, "biosVersion");
    let bios = format!("{} {}", bios_vendor.trim(), bios_version.trim())
        .trim()
        .to_owned();

    HardwareInventory {
        os_name,
        os_version,
        os_build,
        os_arch,
        cpu_name: field_str(value, "cpuName"),
        cpu_cores: field_u64(value, "cpuCores").min(u32::MAX as u64) as u32,
        cpu_threads: field_u64(value, "cpuThreads").min(u32::MAX as u64) as u32,
        cpu_clock_mhz: field_u64(value, "cpuClock").min(u32::MAX as u64) as u32,
        cpu_socket: field_str(value, "cpuSocket"),
        gpus,
        ram_total_bytes,
        ram_slots,
        ram_modules,
        disks,
        board: if board.is_empty() {
            tr!("Unknown", "Неизвестно").to_owned()
        } else {
            board
        },
        bios: if bios.is_empty() {
            tr!("Unknown", "Неизвестно").to_owned()
        } else {
            bios
        },
        source: "WMI / CIM".to_owned(),
    }
}

fn fallback_inventory() -> HardwareInventory {
    let summary = collect_summary();
    let system = System::new_all().ok();
    let (cores, threads, total_memory) = system
        .as_ref()
        .map(|system| {
            (
                System::physical_core_count().unwrap_or(0) as u32,
                system.cpus().len() as u32,
                system.total_memory(),
            )
        })
        .unwrap_or((0, 0, 0));
    HardwareInventory {
        os_name: summary.os_full,
        os_version: summary.os_short,
        os_build: String::new(),
        os_arch: tr!("64-bit", "64-разрядная").to_owned(),
        cpu_name: summary.cpu_full,
        cpu_cores: cores,
        cpu_threads: threads,
        cpu_clock_mhz: 0,
        cpu_socket: String::new(),
        gpus: get_gpu_names()
            .into_iter()
            .map(|name| GpuInventory {
                integrated: gpu_is_integrated(&name),
                name,
                driver: String::new(),
            })
            .collect(),
        ram_total_bytes: total_memory,
        ram_slots: 0,
        ram_modules: Vec::new(),
        disks: Vec::new(),
        board: summary.board,
        bios: tr!("Unknown", "Неизвестно").to_owned(),
        source: tr!("local polling", "локальный опрос").to_owned(),
    }
}

fn obj_value<'a>(value: &'a serde_json::Value, key: &str) -> Option<&'a serde_json::Value> {
    let object = value.as_object()?;
    if let Some(found) = object.get(key) {
        return Some(found);
    }
    let lower = key.to_lowercase();
    object
        .iter()
        .find(|(name, _)| name.to_lowercase() == lower)
        .map(|(_, found)| found)
}

fn field_str(value: &serde_json::Value, key: &str) -> String {
    match obj_value(value, key) {
        Some(serde_json::Value::String(text)) => text.trim().to_owned(),
        Some(serde_json::Value::Number(number)) => number.to_string(),
        Some(serde_json::Value::Bool(flag)) => flag.to_string(),
        _ => String::new(),
    }
}

fn field_u64(value: &serde_json::Value, key: &str) -> u64 {
    match obj_value(value, key) {
        Some(serde_json::Value::Number(number)) => number
            .as_u64()
            .or_else(|| number.as_f64().map(|value| value.max(0.0) as u64))
            .unwrap_or(0),
        Some(serde_json::Value::String(text)) => text.trim().parse::<u64>().unwrap_or(0),
        _ => 0,
    }
}

fn field_array<'a>(value: &'a serde_json::Value, key: &str) -> Vec<&'a serde_json::Value> {
    match obj_value(value, key) {
        Some(serde_json::Value::Array(items)) => items.iter().collect(),
        Some(serde_json::Value::Null) | None => Vec::new(),
        Some(item) => vec![item],
    }
}

fn gpu_is_integrated(name: &str) -> bool {
    let name = name.to_lowercase();
    name.contains("intel")
        || name.contains("uhd graphics")
        || name.contains("iris")
        || name.contains("radeon graphics")
        || name.contains("radeon(tm) graphics")
        || name.contains("vega")
        || name.contains("apu")
        || name.contains("microsoft basic")
}

fn media_text(value: Option<&serde_json::Value>) -> String {
    let Some(value) = value else {
        return "Unspecified".to_owned();
    };
    if let Some(text) = value.as_str() {
        return text.to_owned();
    }
    match value.as_u64().unwrap_or(0) {
        3 => "HDD",
        4 => "SSD",
        5 => "SCM",
        _ => "Unspecified",
    }
    .to_owned()
}

fn bus_text(value: Option<&serde_json::Value>) -> String {
    let Some(value) = value else {
        return "Unknown".to_owned();
    };
    if let Some(text) = value.as_str() {
        return text.to_owned();
    }
    match value.as_u64().unwrap_or(0) {
        1 => "SCSI",
        2 => "ATAPI",
        3 => "ATA",
        6 => "Fibre",
        7 => "USB",
        8 => "RAID",
        10 => "SAS",
        11 => "SATA",
        12 => "SD",
        13 => "MMC",
        14 => "Virtual",
        16 => "StorageSpaces",
        17 => "NVMe",
        _ => "Unknown",
    }
    .to_owned()
}

fn disk_kind(media: &str, bus: &str, spindle: u64, device_id: u32, model: &str) -> String {
    let media_upper = media.to_uppercase();
    let bus_upper = bus.to_uppercase();
    let usb = bus_upper.contains("USB");
    let nvme = bus_upper.contains("NVME");
    let sata = bus_upper.contains("SATA") || bus_upper.contains("ATA");
    let mut rotational = if media_upper.contains("HDD") || spindle > 0 {
        Some(true)
    } else if media_upper.contains("SSD") {
        Some(false)
    } else {
        query_seek_penalty(device_id)
    };
    if rotational.is_none() {
        let model_upper = model.to_uppercase();
        if model_upper.contains("SSD") || model_upper.contains("NVME") {
            rotational = Some(false);
        } else if model_upper.starts_with("WD")
            || model_upper.starts_with("ST")
            || model_upper.contains("HDWD")
            || model_upper.starts_with("MQ01")
        {
            rotational = Some(true);
        }
    }
    let base = match rotational {
        Some(true) if usb => "USB HDD",
        Some(true) => "HDD",
        Some(false) if nvme => "NVMe SSD",
        Some(false) if usb => "USB SSD",
        Some(false) if sata => "SATA SSD",
        Some(false) => "SSD",
        None if nvme => "NVMe SSD",
        None if usb => "USB",
        None if sata => "SATA",
        None => tr!("Drive", "Накопитель"),
    };
    base.to_owned()
}

fn query_seek_penalty(device_id: u32) -> Option<bool> {
    if device_id > 64 {
        return None;
    }
    let path = format!(r"\\.\PhysicalDrive{device_id}");
    let wide: Vec<u16> = path.encode_utf16().chain(std::iter::once(0)).collect();
    let handle = unsafe {
        CreateFileW(
            wide.as_ptr(),
            0,
            FILE_SHARE_READ | FILE_SHARE_WRITE,
            std::ptr::null(),
            OPEN_EXISTING,
            0,
            std::ptr::null_mut(),
        )
    };
    if handle == INVALID_HANDLE_VALUE {
        return None;
    }
    let query = STORAGE_PROPERTY_QUERY {
        PropertyId: StorageDeviceSeekPenaltyProperty,
        QueryType: PropertyStandardQuery,
        AdditionalParameters: [0],
    };
    let mut descriptor = DEVICE_SEEK_PENALTY_DESCRIPTOR::default();
    let mut returned = 0u32;
    let ok = unsafe {
        DeviceIoControl(
            handle,
            IOCTL_STORAGE_QUERY_PROPERTY,
            &query as *const _ as *const c_void,
            size_of::<STORAGE_PROPERTY_QUERY>() as u32,
            &mut descriptor as *mut _ as *mut c_void,
            size_of::<DEVICE_SEEK_PENALTY_DESCRIPTOR>() as u32,
            &mut returned,
            std::ptr::null_mut(),
        )
    };
    unsafe {
        CloseHandle(handle);
    }
    if ok == 0 || returned == 0 {
        return None;
    }
    Some(descriptor.IncursSeekPenalty)
}

#[derive(Clone)]
pub struct IconBitmap {
    pub width: u32,
    pub height: u32,
    pub rgba: Vec<u8>,
}

pub fn extract_process_icon(path: &Path) -> Option<IconBitmap> {
    let wide: Vec<u16> = path
        .as_os_str()
        .encode_wide()
        .chain(std::iter::once(0))
        .collect();
    let mut large: windows_sys::Win32::UI::WindowsAndMessaging::HICON = std::ptr::null_mut();
    let mut small: windows_sys::Win32::UI::WindowsAndMessaging::HICON = std::ptr::null_mut();
    let count = unsafe { ExtractIconExW(wide.as_ptr(), 0, &mut large, &mut small, 1) };
    if count == 0 || large.is_null() {
        return None;
    }
    let result = icon_to_bitmap(large);
    unsafe {
        DestroyIcon(large);
        if !small.is_null() {
            DestroyIcon(small);
        }
    }
    result
}

fn icon_to_bitmap(icon: windows_sys::Win32::UI::WindowsAndMessaging::HICON) -> Option<IconBitmap> {
    let mut info = ICONINFO::default();
    if unsafe { GetIconInfo(icon, &mut info) } == 0 {
        return None;
    }
    let result = (|| {
        let mut bitmap = BITMAP::default();
        let got = unsafe {
            GetObjectW(
                info.hbmColor,
                size_of::<BITMAP>() as i32,
                &mut bitmap as *mut _ as *mut c_void,
            )
        };
        if got == 0 || bitmap.bmWidth <= 0 || bitmap.bmHeight <= 0 {
            return None;
        }
        let width = bitmap.bmWidth as u32;
        let height = bitmap.bmHeight as u32;
        let mut bmi = BITMAPINFO::default();
        bmi.bmiHeader.biSize =
            size_of::<windows_sys::Win32::Graphics::Gdi::BITMAPINFOHEADER>() as u32;
        bmi.bmiHeader.biWidth = width as i32;
        bmi.bmiHeader.biHeight = -(height as i32);
        bmi.bmiHeader.biPlanes = 1;
        bmi.bmiHeader.biBitCount = 32;
        bmi.bmiHeader.biCompression = BI_RGB;
        let mut rgba = vec![0u8; width as usize * height as usize * 4];
        let hdc = unsafe { GetDC(std::ptr::null_mut()) };
        if hdc.is_null() {
            return None;
        }
        let lines = unsafe {
            GetDIBits(
                hdc,
                info.hbmColor,
                0,
                height,
                rgba.as_mut_ptr() as *mut c_void,
                &mut bmi,
                DIB_RGB_COLORS,
            )
        };
        unsafe {
            ReleaseDC(std::ptr::null_mut(), hdc);
        }
        if lines == 0 {
            return None;
        }
        let mut has_alpha = false;
        for pixel in rgba.chunks_exact_mut(4) {
            pixel.swap(0, 2);
            if pixel[3] > 0 {
                has_alpha = true;
            }
        }
        if !has_alpha {
            for pixel in rgba.chunks_exact_mut(4) {
                pixel[3] = 255;
            }
        }
        Some(IconBitmap {
            width,
            height,
            rgba,
        })
    })();
    unsafe {
        if !info.hbmColor.is_null() {
            let _ = DeleteObject(info.hbmColor);
        }
        if !info.hbmMask.is_null() {
            let _ = DeleteObject(info.hbmMask);
        }
    }
    result
}
