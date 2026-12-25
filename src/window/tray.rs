//! Notification-area (tray) icon and its right-click menu.

use windows::Win32::Foundation::{HWND, POINT};
use windows::Win32::System::LibraryLoader::{GetModuleHandleW, GetProcAddress, LOAD_LIBRARY_SEARCH_SYSTEM32, LoadLibraryExW};
use windows::Win32::UI::Shell::{NIF_ICON, NIF_MESSAGE, NIF_TIP, NIM_ADD, NIM_DELETE, NOTIFYICONDATAW, Shell_NotifyIconW};
use windows::Win32::UI::WindowsAndMessaging::{
    AppendMenuW, CreatePopupMenu, DestroyMenu, GetCursorPos, LoadIconW, MF_SEPARATOR, MF_STRING, SetForegroundWindow,
    TPM_BOTTOMALIGN, TPM_NONOTIFY, TPM_RETURNCMD, TPM_RIGHTBUTTON, TrackPopupMenu,
};
use windows::core::{HSTRING, PCSTR, PCWSTR, w};

use crate::i18n::tr;
use crate::events::WM_APP_TRAY;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum TrayCommand {
    OpenSettings,
    TogglePause,
    ToggleFocus,
    Restart,
    Quit,
    /// Turn our taskbar off and give Windows' back.
    ShowWindowsTaskbar,
    UsePixelPerchTaskbar,
    /// Put the fetched update in place.
    Update,
}

const ID_SETTINGS: u32 = 1;
const ID_PAUSE: u32 = 2;
const ID_RESTART: u32 = 3;
const ID_QUIT: u32 = 4;
const ID_SHOW_TASKBAR: u32 = 5;
const ID_UPDATE: u32 = 6;
const ID_USE_PIXELPERCH: u32 = 7;
const ID_FOCUS: u32 = 8;
/// A separator line in `menu_items`.
const SEPARATOR: u32 = 0;

/// The menu's entries, top to bottom: (command id, label); id 0 is a
/// separator. "Show Windows taskbar" appears only while our bar replaces it,
/// "Install update" only when there is one.
pub fn menu_items(paused: bool, focus: bool, taskbar: bool, update: bool) -> Vec<(u32, &'static str)> {
    let mut items = if update { vec![(ID_UPDATE, tr("Install update")), (SEPARATOR, "")] } else { Vec::new() };
    items.extend([(ID_SETTINGS, tr("Settings")), (ID_PAUSE, if paused { tr("Show notch") } else { tr("Pause notch") })]);
    items.push((ID_FOCUS, if focus { tr("Turn focus off") } else { tr("Turn focus on") }));
    if taskbar {
        items.push((ID_SHOW_TASKBAR, tr("Show Windows taskbar")));
    } else {
        items.push((ID_USE_PIXELPERCH, tr("Use PixelPerch's taskbar")));
    }
    items.extend([(SEPARATOR, ""), (ID_RESTART, tr("Restart")), (ID_QUIT, tr("Quit"))]);
    items
}

pub struct Tray {
    hwnd: HWND,
    /// Whether the icon is added right now (off in Settings: hidden).
    shown: bool,
}

impl Tray {
    /// Adds the icon when `show`. Call again after Explorer restarts
    /// (`TaskbarCreated`) to re-add it.
    pub fn add(hwnd: HWND, show: bool) -> Tray {
        let mut tray = Tray { hwnd, shown: false };
        tray.set_visible(show);
        tray
    }

    /// Shows or hides the icon (the `general.show_tray_icon` setting).
    pub fn set_visible(&mut self, show: bool) {
        if show == self.shown {
            return;
        }
        self.shown = show;
        if show {
            self.add_icon();
        } else {
            self.remove_icon();
        }
    }

    /// Re-adds the icon after Explorer restarted (it drops them all); does
    /// nothing while it is hidden.
    pub fn readd(&self) {
        if self.shown {
            self.add_icon();
        }
    }

    fn add_icon(&self) {
        unsafe {
            let mut nid = self.data();
            nid.uFlags = NIF_ICON | NIF_MESSAGE | NIF_TIP;
            nid.uCallbackMessage = WM_APP_TRAY;
            // Icon resource 1 from res/app.rc.
            if let Ok(inst) = GetModuleHandleW(None) {
                nid.hIcon = LoadIconW(Some(inst.into()), PCWSTR(1 as _)).unwrap_or_default();
            }
            let tip: Vec<u16> = "PixelPerch".encode_utf16().collect();
            nid.szTip[..tip.len()].copy_from_slice(&tip);
            let _ = Shell_NotifyIconW(NIM_ADD, &nid);
        }
    }

    fn remove_icon(&self) {
        unsafe {
            let _ = Shell_NotifyIconW(NIM_DELETE, &self.data());
        }
    }

    fn data(&self) -> NOTIFYICONDATAW {
        NOTIFYICONDATAW { cbSize: size_of::<NOTIFYICONDATAW>() as u32, hWnd: self.hwnd, uID: 1, ..Default::default() }
    }

    /// Shows the menu at the cursor and returns the chosen command.
    /// `taskbar`: our bar is replacing Windows' (offers to undo that);
    /// `update`: one can be installed.
    pub fn show_menu(&self, paused: bool, taskbar: bool, update: bool, dark: bool) -> Option<TrayCommand> {
        theme_menus(dark);
        unsafe {
            let menu = CreatePopupMenu().ok()?;
            for (id, label) in menu_items(paused, crate::focus::on(), taskbar, update) {
                if id == SEPARATOR {
                    let _ = AppendMenuW(menu, MF_SEPARATOR, 0, None);
                } else {
                    let _ = AppendMenuW(menu, MF_STRING, id as usize, &HSTRING::from(label));
                }
            }

            let mut pt = POINT::default();
            let _ = GetCursorPos(&mut pt);
            // Required so the menu closes when clicking elsewhere (documented quirk).
            let _ = SetForegroundWindow(self.hwnd);
            let cmd = TrackPopupMenu(
                menu,
                TPM_RETURNCMD | TPM_NONOTIFY | TPM_RIGHTBUTTON | TPM_BOTTOMALIGN,
                pt.x,
                pt.y,
                None,
                self.hwnd,
                None,
            );
            let _ = DestroyMenu(menu);
            match cmd.0 as u32 {
                ID_SETTINGS => Some(TrayCommand::OpenSettings),
                ID_PAUSE => Some(TrayCommand::TogglePause),
                ID_FOCUS => Some(TrayCommand::ToggleFocus),
                ID_RESTART => Some(TrayCommand::Restart),
                ID_QUIT => Some(TrayCommand::Quit),
                ID_SHOW_TASKBAR => Some(TrayCommand::ShowWindowsTaskbar),
                ID_USE_PIXELPERCH => Some(TrayCommand::UsePixelPerchTaskbar),
                ID_UPDATE => Some(TrayCommand::Update),
                _ => None,
            }
        }
    }
}

impl Drop for Tray {
    fn drop(&mut self) {
        self.remove_icon();
    }
}

/// Whether menus should be dark to match `theme` (#22): its words are light.
pub fn wants_dark_menu(theme: &crate::config::Theme) -> bool {
    let crate::config::Rgba(r, g, b, _) = theme.text;
    // Rec. 709 luma, 0..=255.
    0.2126 * r as f32 + 0.7152 * g as f32 + 0.0722 * b as f32 > 128.0
}

/// Makes this program's menus dark or light, as Windows' own (Explorer's,
/// Notepad's) follow its colour mode. Windows offers this only by number in
/// uxtheme.dll (since 2018's 1809); where those aren't there, menus stay as
/// Windows draws them.
fn theme_menus(dark: bool) {
    type SetPreferredAppMode = unsafe extern "system" fn(i32) -> i32;
    type FlushMenuThemes = unsafe extern "system" fn();
    const FORCE_DARK: i32 = 2;
    const FORCE_LIGHT: i32 = 3;
    unsafe {
        let Ok(ux) = LoadLibraryExW(w!("uxtheme.dll"), None, LOAD_LIBRARY_SEARCH_SYSTEM32) else { return };
        let (Some(set), Some(flush)) = (GetProcAddress(ux, PCSTR(135 as *const u8)), GetProcAddress(ux, PCSTR(136 as *const u8))) else { return };
        let set: SetPreferredAppMode = std::mem::transmute(set);
        let flush: FlushMenuThemes = std::mem::transmute(flush);
        set(if dark { FORCE_DARK } else { FORCE_LIGHT });
        flush();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_menu_is_dark_when_the_theme_has_light_words() {
        use crate::config::{Rgba, Theme};
        assert!(wants_dark_menu(&Theme::default()));
        let light = Theme { text: Rgba(0x10, 0x10, 0x12, 0xFF), ..Theme::default() };
        assert!(!wants_dark_menu(&light));
    }

    #[test]
    fn app_menu_offers_only_the_other_taskbar() {
        for update in [true, false] {
            for enabled in [true, false] {
                let entries = menu_items(false, false, enabled, update);
                let actions: Vec<_> = entries.iter().filter(|(id, _)| matches!(*id, ID_SHOW_TASKBAR | ID_USE_PIXELPERCH)).copied().collect();
                assert_eq!(actions, [if enabled { (ID_SHOW_TASKBAR, "Show Windows taskbar") } else { (ID_USE_PIXELPERCH, "Use PixelPerch's taskbar") }]);
            }
        }
        assert!(menu_items(false, false, true, false).iter().any(|(_, s)| *s == "Show Windows taskbar"));
        assert!(!menu_items(false, false, false, false).iter().any(|(_, s)| *s == "Show Windows taskbar"));
        assert!(menu_items(true, false, false, false).iter().any(|(_, s)| *s == "Show notch"));
        let has = |update| menu_items(false, false, false, update).iter().any(|(_, s)| *s == "Install update");
        assert!(has(true) && !has(false));
        let says = |focus| menu_items(false, focus, false, false).iter().any(|(_, s)| *s == "Turn focus off");
        assert!(says(true) && !says(false));
    }
}
