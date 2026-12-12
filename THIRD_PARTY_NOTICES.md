# Third-Party Components

FOD uses and distributes the following third-party components. Each component
has its own license, and those terms apply to the corresponding parts of the
distribution.

## Intel PresentMon 2.6.0

- File: `bin/PresentMon.exe` (embedded in `FOD.exe` and extracted to `%TEMP%`).
- License: MIT.
- Copyright (c) 2017 Intel Corporation.
- Source: <https://github.com/GameTechDev/PresentMon>
- License text: <https://github.com/GameTechDev/PresentMon/blob/master/LICENSE>

## LibreHardwareMonitorLib

- File: `sensors/FodSensors/lib/LibreHardwareMonitorLib.dll` (embedded in
  `FOD.Sensors.exe`).
- License: Mozilla Public License 2.0 (MPL-2.0).
- Copyright (c) LibreHardwareMonitor contributors.
- Source: <https://github.com/LibreHardwareMonitor/LibreHardwareMonitor>
- License text: <https://github.com/LibreHardwareMonitor/LibreHardwareMonitor/blob/master/LICENSE>
- The library source code is available at the link above. Modifications to the
  library itself are not published in this repository.

## PawnIO

- **Not included** in the FOD distribution; the user installs it separately.
- License: GNU GPL v2 with a special exception for programs that communicate
  with the driver through the IOCTL interface.
- Copyright (C) 2026 namazso.
- Source: <https://github.com/namazso/PawnIO>
- License text: <https://github.com/namazso/PawnIO/blob/master/COPYING>

LibreHardwareMonitor uses PawnIO to access some sensors. FOD only requires an
installed PawnIO 2.2+ driver and does not distribute its files.

## Microsoft .NET Runtime

- Included in the self-contained `FOD.Sensors.exe`.
- License: MIT.
- Source: <https://github.com/dotnet/runtime>
- License text: <https://github.com/dotnet/runtime/blob/main/LICENSE.TXT>

## Rust dependencies

The dependency set is pinned in `Cargo.lock`. Each crate is distributed under
its own license (usually MIT and/or Apache-2.0); the license texts are included
in the source packages of the respective versions.

## Fonts

Segoe UI is not distributed with FOD. The application loads `segoeui.ttf` and
`segoeuib.ttf` from the `C:\Windows\Fonts` system folder at runtime.
