Fps Overlay Deteil 1.10.6 — FPS / diagnostics overlay
=========================================

A lightweight overlay for FPS, frame time, 1% and 0.1% lows, power draw and
live CPU/GPU/VRAM sensors. Frames are captured through ETW (Intel PresentMon
2.6.0), with no injection and no hooks. Temperatures, clocks, watts and video
memory are read by the bundled FOD.Sensors.exe helper built on
LibreHardwareMonitorLib + PawnIO.

The application interface is in English by default and can be switched to
Russian with the globe button in the sidebar; this repository and its
documentation are in English. UI names below are in English.

Version 1.10 added the Video Memory page: per-process video memory control,
process termination, launch blocking through IFEO and a background watcher.
Version 1.10.2 fixed the video memory calculation: "used" now comes from the
adapter's Dedicated Usage and matches Task Manager instead of the sum of Total
Committed across processes, which included shared memory and overstated the
value.
Version 1.10.3 added the WiN page with a full hardware inventory; added an
"Off" mode to the live graphs; the capture target list now shows real
application icons; the header was cleaned up; background transparency at 0%
removes the overlay background entirely, leaving only text and graphics; the
percentages under the loads on the Overview page were fixed.
Version 1.10.4 removed the dark strip along the top edge of the borderless
overlay: the system 1px window area is clipped while the text stays in place.
Version 1.10.5 renamed the "Detect" page to "Video Memory" and rebuilt it:
three summary cards, a separate threshold card and a compact process table
with icons. Launch blocking is now a "Block..." button with a confirmation of
the consequences before writing to the registry. Truncated paths and process
names show the full text in a tooltip on hover and keyboard focus.
Version 1.10.5 also added the Stutter analysis page: live micro-stutter and
freeze detection, probable causes, saved event slices and an optional overlay
line.
Version 1.10.6 reworked Stutter analysis: a frame must now be both above the
configured millisecond thresholds and clearly above the 5 s median, every
freeze gets a cause with evidence and a proof level, and a configurable manual
mark hotkey saves the last 10 s even when frames are smooth.
The 1.10.6 build also restores FPS capture when PresentMon's process filter
returns no frames: it falls back to a client-side filter and then to the
foreground application. The overlay re-asserts topmost with SetWindowPos and
no longer re-applies DWM frame attributes, removing the brief white outline.

File: FOD.exe — a standalone portable executable. PresentMon and FOD.Sensors
are embedded and extracted to %TEMP% on first launch.

LAUNCH
------
1. Run FOD.exe. Administrator rights are required (ETW and sensors).
   On first launch SmartScreen may appear: "More info" -> "Run anyway".
2. Choose a capture mode and press "Start".

TWO CAPTURE MODES
-----------------
  Single application — PresentMon receives --process_name <exe>.
                       The name can be picked from a list or entered manually.
                       The list shows real application icons.
  All windows        — PresentMon runs without a process filter. The overlay
                       calculates FPS/FRAME/1% low across all system presents,
                       plus CPU/GPU/VRAM/RAM load and sensors. 0.1% low is
                       calculated from the most active application (usually
                       the game) so that rare windows and the desktop do not
                       lower the value.

DISPLAYED VALUES
----------------
  FPS      — average FPS over ~1.5 s
  FRAME    — average frame time, ms
  1% LOW   — 1% low FPS over ~5 s
  0.1% LOW — 0.1% low FPS over the last ~20 s (requires >=1000 frames):
             the heaviest drops and micro-stutters
  CPU      — name, load %, temperature °C, clock MHz, power W
  GPU      — name, load %, temperature °C, hot spot, clock MHz, power W
  VRAM     — used/total video memory, GB
  RAM      — capacity and load %

Temperature, clock, power and VRAM are enabled separately. CPU and GPU are
shown as two lines: tag and load on the right, details below in a smaller
font. VRAM and RAM are compact rows. Example:
FPS  118
FRAME  8.5 ms
1% LOW 28
0.1% LOW 48
CPU  Ryzen 7 5700X  20%
  49°C · 4394/4809 MHz · 53 W
GPU  Radeon RX 9060 XT  27%
  37°C · hotspot 39°C · 2458 MHz · 49 W
VRAM  3.1/8.0 GB · 38%
RAM  3200 · 16 GB  52%
The CPU clock is the average across all logical cores/threads, calculated the
same way as in Windows Task Manager: base clock × current performance
percentage (PDH). On a Ryzen 7 5700X all 16 threads are counted; on other PCs
the thread count is provided by the system. The overlay shows the average and
the maximum: 4730/4770 MHz — the maximum is close to Task Manager's value.
When no sensor is available, "n/a" is shown, never 0.

OVERLAY LAYOUTS
---------------
On the Overlay page choose one of three layouts:
  Classic — rows as in 1.9: FPS/FRAME/1%/0.1%, CPU/GPU, VRAM/RAM. Block
            toggles, a shared color and per-component colors work.
  Panel   — a large portrait card 591×837: big FPS, frame time graph,
            1%/0.1% cards, CPU/GPU/VRAM/RAM bars.
  Compact — a wide strip 710×171: FPS, timings, CPU/GPU rings, VRAM/RAM,
            frame graph and hardware labels.

Panel and Compact have their own layout and fixed accents, so block toggles
and color settings do not apply to them. Both layouts scale with the font size
slider (8–28).
The Background transparency slider (0–100%) affects all three layouts and
removes only the background: cards, tracks and separators. Numbers, labels,
bars and graphs stay fully opaque; at 0% the overlay is shown without any
background.
The RAM clock (for example DDR4 3200 MHz) is detected automatically; if the
system does not report it, the manual RAM label is used.

VIDEO MEMORY — PER-PROCESS CONTROL
----------------------------------
A dedicated Video Memory page (header button, sidebar item or Ctrl+Alt+V)
shows dedicated video memory per process.

Data comes from Windows performance counters:
  \GPU Process Memory(*)\Dedicated Usage — per process (in bytes);
  \GPU Adapter Memory(*)\Dedicated Usage — actually used by the adapter;
  free = VRAM capacity − used.
Per-process values, as in Task Manager, can add up to more than the actual
usage: Windows accounts for evicted and shared allocations. The "used"
summary comes from the adapter and matches the Task Manager graph.

The top row contains three cards: used, free and the number of processes above
the threshold. The table shows a process icon and name, PID, executable path,
video memory in MB and actions. Rows are sorted in descending order; processes
above the threshold (300 MB by default) are highlighted in red. The threshold
is changed on the page and saved to the config. Truncated paths and names show
the full text in a tooltip on hover and keyboard focus.

Collection modes:
  Snapshot — a single poll on the Refresh button, with no background load.
  Auto     — a poll every 7 seconds in a separate thread. It may affect FPS,
             so enable it only when needed.

The Kill button terminates a process via TerminateProcess. A confirmation
dialog is always shown first: "Kill <name> (PID <N>)? Yes / No" — clicks in
the overlay can be accidental. System processes (dwm.exe, csrss.exe,
explorer.exe, svchost.exe and similar) and files in the Windows folder are
protected: the button is disabled and a tooltip explains why. An unknown
executable path also disables the actions.

The Block... button writes a block rule to
Image File Execution Options (HKLM\...\Image File Execution Options\<exe>)
only after a confirmation that describes the consequences:
Debugger points to FOD.exe with the --ifeo-block argument, so the process
will not start at all — not manually, not from autostart and not through a
launcher. The key is marked with FodBlocked/FodTarget so FOD only shows and
removes its own blocks. The Unblock button deletes the key.

  IMPORTANT: IFEO requires administrator rights. Without them the button is
  disabled and reports that an administrator launch is required. Blocking
  files in the Windows folder and system processes is prohibited. Services
  are not disabled by this mechanism. A block prevents the process from
  starting at all: if it is a suspicious program, close it with Kill first and
  use blocking only for user applications. A block can be removed on the same
  page in the "Blocked via IFEO" list.

The Watch checkbox stores the process name (not PID) in config.json. A
background watcher reads video memory every 10 seconds and, if the total for
processes with that name exceeds the threshold, terminates them. The overlay
shows a notification such as "game.exe killed (1.2 GB of video memory)". If
the process is not running, the watcher simply waits.
While the watch list is not empty, the overlay shows a row:
  VRAM: 4.6 GB / 8.0 GB | Top: game.exe 2.2 GB  ·  Ctrl+Alt+V
Clicking the row in move mode opens the table; in normal mode the overlay is
click-through, so use Ctrl+Alt+V.

STUTTER ANALYSIS
----------------
The Stutter analysis page detects freezes and micro-stutters during capture.
It keeps a 20-second ring buffer of frame time, PresentMon CPU/GPU busy and
wait times, display latency, CPU/GPU/RAM/VRAM load, paging and hard faults,
disk activity, temperatures/clocks and the busiest background process.

Frame time is compared with the median over the last 5 seconds:
  micro-stutter — above 2× median;
  stutter       — above 3× median or at least 50 ms.
Both thresholds, the minimum stutter duration and the buffer size are
configurable on the page. The analysis runs on a background thread.

For every event the page shows a probable cause, confidence, a ±3-second
frame-time chart, the CPU/GPU breakdown, a timeline, the checks performed and
advice. Possible causes: GPU limit, CPU game thread, VRAM, RAM/paging, disk,
background process (with its name), thermal/clock drop, or the game itself.
When no hardware limit is found, the page says the game is the likely cause.
Repeating events with a similar duration are marked with their interval,
for example "repeats every ~42 s (possibly autosave or zone loading)".

Events are saved as ±3-second numeric slices to
%APPDATA%\FPSOverlay\events.json (maximum 200). The summary shows the number
of micro-stutters, stutters, the worst frame and the most frequent cause; the
list can be filtered by All / Stutters / Micro. Saved events stay available
when analysis is disabled with the Enabled switch.

With "Overlay line" enabled, the overlay shows "freeze N ms · cause" for
5 seconds after a stutter. With "Sound" enabled, a system sound is played for
stutters. Turning the page off stops the buffer, analysis and overlay line but
keeps saved events.

OVERLAY COLORS
--------------
  The settings below apply to the Classic layout.
  Shared color (accent) — FPS rows, overlay border and UI elements.
  "Single overlay color" — all blocks are drawn in the shared color.
  Turn it off to set individual colors for CPU, GPU, RAM and VRAM: the
  palette opens in the component card. Toggles and sub-metric chips are
  colored to match their component.
  Row names and details are highlighted brighter so the overlay stays
  readable on any background.
  Load bars in the dashboard still change color by threshold:
  load <60% green, 60–85% yellow, >85% red;
  temperature <70°C green, 70–85°C yellow, >85°C red.

INTERFACE
---------
  Version 1.10.5 — a dark graphite theme with a seven-section sidebar:
  Overview, Capture, Overlay, Graphs, VRAM, Stutter analysis, System. The
  accent color comes from the overlay settings. The header contains only the
  PresentMon version and status; extra buttons were removed.

  Overview      — capture status, live FPS/FRAME/1%/0.1% tiles,
                  CPU/GPU/RAM/VRAM cards and a 60-second FPS history graph.
  Capture       — process search and selection, Single application/All windows
                  modes, ETW start/stop, quick relaunch of the last target,
                  hotkeys and the session event log.
  Overlay       — layout selection (Classic, Panel, Compact), live preview on
                  a game/dark/light background, font size 8–28, background
                  transparency, shared color and presets, FPS block toggles,
                  CPU/GPU/RAM/VRAM cards with sub-metrics and colors, plus
                  Labels and Position and hotkeys.
  Graphs        — CPU graph windows (16 logical / 8 physical), an FPS graph
                  with Off / 1 min / 5 min / 15 min / session switching and a
                  list of windows with FPS when All windows mode is enabled.
                  Off completely disables history collection and closes the
                  floating graph windows; the state is saved to the config.
  VRAM          — video memory control: summary, threshold, process table,
                  Kill, Block.../Unblock (IFEO), Watch, the list of blocked
                  applications and auto-refresh mode.
  Stutter       — live micro-stutter and freeze detection with probable
                  causes, confidence, event slices, summary, filters and
                  advice.
  System        — full hardware inventory: OS and build, motherboard and BIOS,
                  CPU (cores/threads, clock, socket), GPU and iGPU, RAM
                  (capacity, module count, slots, model and speed) and storage
                  with an exact type: NVMe SSD, SATA SSD, HDD or USB. The type
                  is detected from MediaType, BusType and seek penalty, so
                  drives reporting "Unspecified" are recognized too. Data is
                  collected in the background and refreshed with the Refresh
                  button.

  All cards and sections collapse. The window is 800×760 with a minimum size
  of 740×620; position and size are saved. The Overlay section contains a live
  preview, font size 8–28, background transparency, shared color, FPS block
  toggles and CPU/GPU/RAM/VRAM cards with master toggles, sub-metric chips and
  color selection.

OVERLAY LABELS
--------------
  Automatic — CPU/GPU/RAM names come from the system.
  Manual    — each label can be replaced with custom text; live values
              (% / °C / MHz) keep updating.
  Every field has a hint and input validation (not empty, up to 32 characters,
  no line breaks). The error is shown in red under the field.

CPU LOAD GRAPHS
---------------
There are two independent switches in the settings:
  16 logical — a separate window with all CPU threads,
  8 physical — a window with averaged SMT pairs.

Both windows are always on top of games, can be dragged by the title bar and
resized from the bottom-right corner. Position and size are saved to the
config. Inside are per-core load "waves": each row starts at the bottom and
rises with load. Rows are sorted top to bottom by current load, and each core
has a unique color matching the legend.

HOTKEYS
-------
  Ctrl+Alt+F — show/hide the overlay
  Ctrl+Alt+M — move mode; "Done" saves the position.
  Ctrl+Alt+V — open the Video Memory page.

NOTE
----
  Real CPU temperature on AMD requires an installed PawnIO 2.2+ driver
  (it is installed on this PC). Antivirus or anti-cheat software may block the
  driver; in that case the temperature is shown as "n/a°C".

  Settings: %APPDATA%\FPSOverlay\config.json (compatible with version 1.2).
  New fields in 1.10: vram_threshold_mb (threshold, MB), vram_auto_refresh
  (table auto-refresh), watch_processes (names for the watcher).
  Field in 1.10.4: graph_range — "off", "1m", "5m" or "15m".
  Fields in 1.10.5: stutter_enabled, stutter_overlay_line, stutter_sound.
  Fields in 1.10.6: stutter_micro_ms, stutter_freeze_ms,
  stutter_median_extra_ms, stutter_manual_hotkey and stutter_schema_version.
  The "My setup" button shows the full PC specifications and copies them.
