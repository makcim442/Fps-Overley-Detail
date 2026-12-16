use global_hotkey::hotkey::{Code, HotKey, Modifiers};
use global_hotkey::{GlobalHotKeyEvent, GlobalHotKeyManager, HotKeyState};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum HotkeyAction {
    ToggleOverlay,
    ToggleMove,
    OpenVram,
    ManualFreeze,
}

pub struct Hotkeys {
    _manager: GlobalHotKeyManager,
    overlay_id: u32,
    move_id: u32,
    vram_id: u32,
    manual_id: Option<u32>,
    pub error: Option<String>,
}

impl Hotkeys {
    pub fn new(manual: &str) -> Result<Self, String> {
        let manager = GlobalHotKeyManager::new().map_err(|err| err.to_string())?;
        let mods = Modifiers::CONTROL | Modifiers::ALT;
        let overlay = HotKey::new(Some(mods), Code::KeyF);
        let moving = HotKey::new(Some(mods), Code::KeyM);
        let vram = HotKey::new(Some(mods), Code::KeyV);
        let mut error = None;
        if let Err(err) = manager.register(overlay) {
            error = Some(tr_fmt!(
                "Ctrl+Alt+F failed to register: {err}",
                "Ctrl+Alt+F не зарегистрирована: {err}"
            ));
        }
        if let Err(err) = manager.register(moving) {
            error = Some(tr_fmt!(
                "Ctrl+Alt+M failed to register: {err}",
                "Ctrl+Alt+M не зарегистрирована: {err}"
            ));
        }
        if let Err(err) = manager.register(vram) {
            error = Some(tr_fmt!(
                "Ctrl+Alt+V failed to register: {err}",
                "Ctrl+Alt+V не зарегистрирована: {err}"
            ));
        }

        let mut manual_id = None;
        match parse_hotkey(manual) {
            Ok(hotkey) => {
                if hotkey == overlay || hotkey == moving || hotkey == vram {
                    error = Some(tr_fmt!(
                        "{manual} is already used by another FOD action",
                        "{manual} уже занята другим действием FOD"
                    ));
                } else {
                    let id = hotkey.id();
                    match manager.register(hotkey) {
                        Ok(()) => manual_id = Some(id),
                        Err(err) => {
                            error = Some(tr_fmt!(
                                "{manual} failed to register: {err}",
                                "{manual} не зарегистрирована: {err}"
                            ));
                        }
                    }
                }
            }
            Err(err) => {
                error = Some(tr_fmt!(
                    "Manual freeze hotkey: {err}",
                    "Клавиша ручной отметки: {err}"
                ));
            }
        }

        Ok(Self {
            _manager: manager,
            overlay_id: overlay.id(),
            move_id: moving.id(),
            vram_id: vram.id(),
            manual_id,
            error,
        })
    }

    pub fn poll(&self) -> Vec<HotkeyAction> {
        let mut actions = Vec::new();
        while let Ok(event) = GlobalHotKeyEvent::receiver().try_recv() {
            if event.state() != HotKeyState::Pressed {
                continue;
            }
            if event.id() == self.overlay_id {
                actions.push(HotkeyAction::ToggleOverlay);
            } else if event.id() == self.move_id {
                actions.push(HotkeyAction::ToggleMove);
            } else if event.id() == self.vram_id {
                actions.push(HotkeyAction::OpenVram);
            } else if Some(event.id()) == self.manual_id {
                actions.push(HotkeyAction::ManualFreeze);
            }
        }
        actions
    }
}

/// Parse a config string such as `Ctrl+Alt+S` or `Ctrl+Shift+F8`.
pub fn parse_hotkey(text: &str) -> Result<HotKey, String> {
    let mut parts = text
        .split('+')
        .map(|part| part.trim())
        .filter(|part| !part.is_empty())
        .collect::<Vec<_>>();
    if parts.len() < 2 {
        return Err(tr!(
            "use Ctrl+Alt and a key, for example Ctrl+Alt+S",
            "используйте Ctrl+Alt и клавишу, например Ctrl+Alt+S"
        )
        .to_owned());
    }
    let key = parts.pop().unwrap_or_default().to_ascii_uppercase();
    let mut modifiers = Modifiers::empty();
    for modifier in parts {
        match modifier.to_ascii_lowercase().as_str() {
            "ctrl" | "control" => modifiers |= Modifiers::CONTROL,
            "alt" => modifiers |= Modifiers::ALT,
            "shift" => modifiers |= Modifiers::SHIFT,
            _ => {
                return Err(tr_fmt!(
                    "unknown modifier: {modifier}",
                    "неизвестный модификатор: {modifier}"
                ));
            }
        }
    }
    if !modifiers.contains(Modifiers::CONTROL) {
        return Err(tr!("Ctrl is required", "Нужен Ctrl").to_owned());
    }
    let code = key_code(&key)?;
    Ok(HotKey::new(Some(modifiers), code))
}

fn key_code(key: &str) -> Result<Code, String> {
    let code = match key {
        "A" => Code::KeyA,
        "B" => Code::KeyB,
        "C" => Code::KeyC,
        "D" => Code::KeyD,
        "E" => Code::KeyE,
        "F" => Code::KeyF,
        "G" => Code::KeyG,
        "H" => Code::KeyH,
        "I" => Code::KeyI,
        "J" => Code::KeyJ,
        "K" => Code::KeyK,
        "L" => Code::KeyL,
        "M" => Code::KeyM,
        "N" => Code::KeyN,
        "O" => Code::KeyO,
        "P" => Code::KeyP,
        "Q" => Code::KeyQ,
        "R" => Code::KeyR,
        "S" => Code::KeyS,
        "T" => Code::KeyT,
        "U" => Code::KeyU,
        "V" => Code::KeyV,
        "W" => Code::KeyW,
        "X" => Code::KeyX,
        "Y" => Code::KeyY,
        "Z" => Code::KeyZ,
        "0" => Code::Digit0,
        "1" => Code::Digit1,
        "2" => Code::Digit2,
        "3" => Code::Digit3,
        "4" => Code::Digit4,
        "5" => Code::Digit5,
        "6" => Code::Digit6,
        "7" => Code::Digit7,
        "8" => Code::Digit8,
        "9" => Code::Digit9,
        "F1" => Code::F1,
        "F2" => Code::F2,
        "F3" => Code::F3,
        "F4" => Code::F4,
        "F5" => Code::F5,
        "F6" => Code::F6,
        "F7" => Code::F7,
        "F8" => Code::F8,
        "F9" => Code::F9,
        "F10" => Code::F10,
        "F11" => Code::F11,
        "F12" => Code::F12,
        _ => {
            return Err(tr_fmt!(
                "unsupported key: {key}",
                "неподдерживаемая клавиша: {key}"
            ));
        }
    };
    Ok(code)
}
