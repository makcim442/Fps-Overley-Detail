# Сторонние компоненты

FOD использует и распространяет следующие сторонние компоненты. У каждого из
них своя лицензия; условия этих лицензий применяются к соответствующим частям
поставки.

## Intel PresentMon 2.6.0

- Файл: `bin/PresentMon.exe` (встраивается в `FOD.exe` и распаковывается в `%TEMP%`).
- Лицензия: MIT.
- Copyright (c) 2017 Intel Corporation.
- Источник: <https://github.com/GameTechDev/PresentMon>
- Текст лицензии: <https://github.com/GameTechDev/PresentMon/blob/master/LICENSE>

## LibreHardwareMonitorLib

- Файл: `sensors/FodSensors/lib/LibreHardwareMonitorLib.dll` (встраивается в
  `FOD.Sensors.exe`).
- Лицензия: Mozilla Public License 2.0 (MPL-2.0).
- Copyright (c) LibreHardwareMonitor contributors.
- Источник: <https://github.com/LibreHardwareMonitor/LibreHardwareMonitor>
- Текст лицензии: <https://github.com/LibreHardwareMonitor/LibreHardwareMonitor/blob/master/LICENSE>
- Исходный код библиотеки доступен по ссылке выше. Изменения самой библиотеки
  в этом репозитории не публикуются.

## PawnIO

- В поставку FOD **не входит**; устанавливается пользователем отдельно.
- Лицензия: GNU GPL v2 с особым исключением для программ, взаимодействующих
  с драйвером через IOCTL.
- Copyright (C) 2026 namazso.
- Источник: <https://github.com/namazso/PawnIO>
- Текст лицензии: <https://github.com/namazso/PawnIO/blob/master/COPYING>

LibreHardwareMonitor использует PawnIO для доступа к части датчиков. FOD лишь
требует установленный драйвер PawnIO 2.2+ и не распространяет его файлы.

## Microsoft .NET Runtime

- Входит в состав self-contained `FOD.Sensors.exe`.
- Лицензия: MIT.
- Источник: <https://github.com/dotnet/runtime>
- Текст лицензии: <https://github.com/dotnet/runtime/blob/main/LICENSE.TXT>

## Rust-зависимости

Список закреплён в `Cargo.lock`. Каждый крейт распространяется по своей
лицензии (как правило MIT и/или Apache-2.0); тексты лицензий находятся в
исходных пакетах соответствующих версий.

## Шрифты

Segoe UI не распространяется вместе с FOD. Приложение загружает шрифты
`segoeui.ttf` и `segoeuib.ttf` из системной папки `C:\Windows\Fonts` во время
запуска.
