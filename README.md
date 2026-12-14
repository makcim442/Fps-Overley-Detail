# Fps Overlay Detail

A lightweight FPS overlay and hardware diagnostics dashboard for Windows: frame
times, 1% and 0.1% lows, CPU/GPU load and temperatures, VRAM, power draw and
live sensor data.

Frame capture uses ETW (Intel PresentMon 2.6.0) — no injection into games and no
hooks. Temperatures, clocks, power and VRAM are read by the bundled
`FOD.Sensors.exe` helper built on LibreHardwareMonitorLib and PawnIO.

**Download:** [latest release](https://github.com/makcim442/Fps-Overley-Detail/releases/latest) — `FOD.exe` (portable, no installation required).

## Features

- FPS, frame time, 1% low and 0.1% low.
- CPU: name, load, temperature, clock, power.
- GPU: name, load, temperature, hot spot, clock, power.
- VRAM and RAM: used/total and load.
- Three overlay layouts: Classic, Panel and Compact.
- Per-process VRAM control: terminate, block launch (IFEO), background watcher
  and auto-refresh.
- **System** page: full hardware inventory — OS, motherboard, BIOS, CPU, GPU, RAM
  and storage.
- Stutter analysis: 20-second context buffer, automatic micro-stutter and freeze
  detection, probable causes, saved event slices and an optional overlay line.
- Live CPU load graphs (16 logical or 8 physical threads) and FPS history.
- Configurable colors, font size, background transparency and labels.
- Dark graphite theme with a seven-section sidebar.

## Quick start

1. Run `FOD.exe` as administrator (required for ETW and sensor access).
2. On first launch, SmartScreen may appear: **More info** → **Run anyway**.
3. Choose a capture mode and press **Start**.

All settings are stored in `%APPDATA%\FPSOverlay\config.json`.

## Capture modes

| Mode | Description |
|---|---|
| **Single application** | PresentMon receives `--process_name <exe>`. The process can be picked from a list or entered manually; the list shows real application icons. |
| **All windows** | PresentMon runs without a process filter. FPS/FRAME/1% low are calculated across all system presents. 0.1% low is calculated from the most active application so rare windows and the desktop do not lower the value. |

## Application pages

- **Overview** — capture status, live FPS/FRAME/1%/0.1% tiles, CPU/GPU/RAM/VRAM
  cards and a 60-second FPS history graph.
- **Capture** — process search and selection, Single application/All windows
  mode, ETW start/stop, quick relaunch of the last target, hotkeys and the
  session event log.
- **Overlay** — overlay layout, live preview on a game/dark/light background,
  font size 8–28, background transparency, colors and block toggles, labels,
  position and hotkeys.
- **Graphs** — CPU load windows and an FPS graph with
  Off / 1 min / 5 min / 15 min / session ranges, plus a per-window FPS list in
  All windows mode.
- **VRAM** — VRAM control: summary, threshold, process table, Kill,
  Block…/Unblock (IFEO), Watch and the list of blocked applications.
- **Stutter analysis** — live micro-stutter and freeze detection with probable
  causes, confidence, event slices, summary and advice.
- **System** — OS and build, motherboard and BIOS, CPU (cores/threads, clock,
  socket), GPU and iGPU, RAM (capacity, modules, slots, model and speed) and
  storage with NVMe SSD / SATA SSD / HDD / USB type detection.

## Stutter analysis

The page keeps a 20-second ring buffer of frame times, PresentMon CPU/GPU busy
and wait times, display latency, loads, VRAM/RAM, paging and disk activity,
temperatures/clocks and the busiest background process. Frame times are compared
with a 5-second median: spikes above 2× are micro-stutters, and frames above 3×
or 50 ms are stutters.

Each event is saved as a ±3-second slice in `%APPDATA%\FPSOverlay\events.json`
(max 200). The detail view shows the probable cause, confidence, a frame-time
chart, the CPU/GPU breakdown, a ±3-second timeline, the checks performed and
advice. Repeating events with a similar duration are marked with their interval.
The analysis runs on a background thread; the overlay can show a 5-second
`freeze N ms · cause` line and play a sound for stutters. Detection thresholds,
buffer size, the overlay line and sound can be changed on the page.

## Video Memory

Open the page from the sidebar, the header button or with **Ctrl+Alt+V**.

Data comes from Windows performance counters:

- `\GPU Process Memory(*)\Dedicated Usage` — per process;
- `\GPU Adapter Memory(*)\Dedicated Usage` — actually used by the adapter;
- free = VRAM capacity − used.

The top row contains three cards: used, free and the number of processes above
the threshold. The table shows a process icon and name, PID, executable path,
VRAM in MB and actions. Processes above the threshold (300 MB by default) are
highlighted in red. Truncated paths and process names show the full text in a
tooltip on hover and keyboard focus.

Collection modes:

- **Snapshot** — a single poll on the Refresh button, with no background load.
- **Auto** — a poll every 7 seconds in a separate thread. It may affect FPS, so
  enable it only when needed.

**Kill** terminates a process via `TerminateProcess` and always asks for
confirmation first. System processes (`dwm.exe`, `csrss.exe`, `explorer.exe`,
`svchost.exe` and similar) and files in the Windows folder are protected: the
button is disabled and a tooltip explains why. An unknown executable path also
disables the actions.

**Block…** writes a rule to
`HKLM\...\Image File Execution Options\<exe>` only after a confirmation dialog
that describes the consequences. `Debugger` points to
`FOD.exe --ifeo-block`, so the process will not start at all — not manually, not
from autostart and not through a launcher. The rule is marked with
`FodBlocked`/`FodTarget` so FOD only shows and removes its own blocks.
**Unblock** deletes the rule.

> **Important:** IFEO requires administrator rights. Without them the button is
> disabled. Blocking Windows files and system processes is prohibited. Services
> are not disabled by this mechanism. A block prevents the process from starting
> at all — use it only for user applications.

The **Watch** checkbox stores the process name (not PID) in `config.json`. A
background watcher reads VRAM every 10 seconds and terminates matching processes
when their total exceeds the threshold. The overlay shows a notification such as
`game.exe killed (1.2 GB of VRAM)`.

## Hotkeys

| Shortcut | Action |
|---|---|
| `Ctrl+Alt+F` | Show/hide the overlay |
| `Ctrl+Alt+M` | Move mode; **Done** saves the position |
| `Ctrl+Alt+V` | Open the Video Memory page |

## Build from source

Requirements:

- Windows 10/11 x64;
- Rust 1.85+ (edition 2024);
- .NET 10 SDK — only if you need to rebuild the `FOD.Sensors.exe` helper.

The repository already contains the prebuilt binaries that are embedded into the
application via `include_bytes!`:

- `bin/PresentMon.exe`;
- `sensors/FodSensors/publish/FOD.Sensors.exe`;
- `sensors/FodSensors/lib/LibreHardwareMonitorLib.dll`.

Build the application:

```powershell
cargo build --release --bin fps_overlay_rs
```

The output is `target/release/fps_overlay_rs.exe`; rename it to `FOD.exe` if
needed.

Rebuild the helper (optional):

```powershell
dotnet publish sensors/FodSensors/FodSensors.csproj -c Release -r win-x64 `
  --self-contained true -p:PublishSingleFile=true `
  -p:EnableCompressionInSingleFile=true `
  -o sensors/FodSensors/publish
```

## Notes

- Some sensors (for example, AMD CPU temperature) require the
  [PawnIO](https://pawnio.eu) 2.2+ driver to be installed. Antivirus or
  anti-cheat software may block the driver; in that case the temperature is
  shown as `n/a°C`.
- PresentMon and FOD.Sensors are embedded in `FOD.exe` and extracted to `%TEMP%`
  on first launch.
- The application does not inject code into games and does not use hooks.

## License

The project source code is distributed under the [MIT](LICENSE) license.

Third-party components are distributed under their own licenses — see
[THIRD_PARTY_NOTICES.md](THIRD_PARTY_NOTICES.md). Segoe UI is not included and is
loaded from the Windows system font folder.
