use global_hotkey::hotkey::{Code, HotKey, Modifiers};
use global_hotkey::{GlobalHotKeyEvent, GlobalHotKeyManager, HotKeyState};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum HotkeyAction {
    ToggleOverlay,
    ToggleMove,
    OpenVram,
}

pub struct Hotkeys {
    _manager: GlobalHotKeyManager,
    overlay_id: u32,
    move_id: u32,
    vram_id: u32,
    pub error: Option<String>,
}

impl Hotkeys {
    pub fn new() -> Result<Self, String> {
        let manager = GlobalHotKeyManager::new().map_err(|err| err.to_string())?;
        let mods = Modifiers::CONTROL | Modifiers::ALT;
        let overlay = HotKey::new(Some(mods), Code::KeyF);
        let moving = HotKey::new(Some(mods), Code::KeyM);
        let vram = HotKey::new(Some(mods), Code::KeyV);
        let mut error = None;
        if let Err(err) = manager.register(overlay) {
            error = Some(tr_fmt!("Ctrl+Alt+F failed to register: {err}", "Ctrl+Alt+F не зарегистрирована: {err}"));
        }
        if let Err(err) = manager.register(moving) {
            error = Some(tr_fmt!("Ctrl+Alt+M failed to register: {err}", "Ctrl+Alt+M не зарегистрирована: {err}"));
        }
        if let Err(err) = manager.register(vram) {
            error = Some(tr_fmt!("Ctrl+Alt+V failed to register: {err}", "Ctrl+Alt+V не зарегистрирована: {err}"));
        }
        Ok(Self {
            _manager: manager,
            overlay_id: overlay.id(),
            move_id: moving.id(),
            vram_id: vram.id(),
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
            }
        }
        actions
    }
}
