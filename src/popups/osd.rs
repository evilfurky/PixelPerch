//! Keeps Windows' own volume and brightness popup away while the notch
//! shows the same thing.
//!
//! Most volume keys never reach Windows (see `volume_keys`), but a headset,
//! a touchpad gesture or the brightness keys still bring up its popup: a
//! small Explorer window near the bottom of the screen. It is hidden as it
//! comes, and only while the notch shows a level itself, so every other use
//! of that window (aeroplane mode, for one) stays.

use std::cell::Cell;
use std::sync::atomic::{AtomicU64, Ordering};

use windows::Win32::Foundation::{HWND, RECT};
use windows::Win32::System::SystemInformation::GetTickCount64;
use windows::Win32::UI::Accessibility::{HWINEVENTHOOK, SetWinEventHook, UnhookWinEvent};
use windows::Win32::UI::HiDpi::GetDpiForWindow;
use windows::Win32::UI::WindowsAndMessaging::{
    EVENT_OBJECT_SHOW, FindWindowExW, FindWindowW, GetClassNameW, GetWindowRect, GetWindowThreadProcessId, IsWindowVisible, OBJID_WINDOW, SW_HIDE,
    ShowWindowAsync, WINEVENT_OUTOFCONTEXT,
};
use windows::core::{PCWSTR, w};

const CLASS: PCWSTR = w!("XamlExplorerHostIslandWindow");
/// Windows 10's popup is in a window of this class, which has this child.
const CLASS_10: PCWSTR = w!("NativeHWNDHost");
const CHILD_10: PCWSTR = w!("DirectUIHWND");
/// Windows' popup is smaller than this (DIP). The same class also carries
/// Alt+Tab and Task View, which are far larger.
const MAX_W: i32 = 420;
const MAX_H: i32 = 130;

/// Until when (ms) the notch shows a level.
static UNTIL: AtomicU64 = AtomicU64::new(0);

thread_local! {
    static HOOK: Cell<Option<HWINEVENTHOOK>> = const { Cell::new(None) };
}

/// Whether a window of that class and size (px) is the popup.
fn is_popup_size(w: i32, h: i32, dpi: u32) -> bool {
    let dip = |v: i32| v * 96 / dpi.max(96) as i32;
    w > 0 && h > 0 && dip(w) <= MAX_W && dip(h) <= MAX_H
}

fn shell_process() -> u32 {
    let mut pid = 0;
    unsafe {
        if let Ok(tray) = FindWindowW(w!("Shell_TrayWnd"), None) {
            GetWindowThreadProcessId(tray, Some(&mut pid));
        }
    }
    pid
}

/// Watches for Windows' popup (again after Explorer restarted).
pub fn watch() {
    stop();
    let pid = shell_process();
    if pid == 0 {
        return;
    }
    let hook = unsafe { SetWinEventHook(EVENT_OBJECT_SHOW, EVENT_OBJECT_SHOW, None, Some(on_show), pid, 0, WINEVENT_OUTOFCONTEXT) };
    HOOK.set((!hook.is_invalid()).then_some(hook));
}

pub fn stop() {
    if let Some(h) = HOOK.take() {
        unsafe {
            let _ = UnhookWinEvent(h);
        }
    }
}

/// The notch shows a level for the next `ms`: Windows' popup goes.
pub fn keep_away(ms: u64) {
    UNTIL.store(unsafe { GetTickCount64() } + ms, Ordering::Relaxed);
    let pid = shell_process();
    let class = popup_class();
    let mut at = None;
    // Explorer has a handful of these; the bound only guards against a loop.
    for _ in 0..64 {
        let Ok(h) = (unsafe { FindWindowExW(None, at, class, None) }) else { break };
        hide_if_popup(h, pid);
        at = Some(h);
    }
}

fn popup_class() -> PCWSTR {
    if crate::winver::is_11() { CLASS } else { CLASS_10 }
}

fn hide_if_popup(h: HWND, pid: u32) {
    let (mut r, mut owner) = (RECT::default(), 0);
    unsafe {
        GetWindowThreadProcessId(h, Some(&mut owner));
        if owner != pid || !IsWindowVisible(h).as_bool() || GetWindowRect(h, &mut r).is_err() {
            return;
        }
        let is_popup = if crate::winver::is_11() {
            is_popup_size(r.right - r.left, r.bottom - r.top, GetDpiForWindow(h))
        } else {
            FindWindowExW(Some(h), None, CHILD_10, None).is_ok()
        };
        if is_popup {
            let _ = ShowWindowAsync(h, SW_HIDE);
        }
    }
}

unsafe extern "system" fn on_show(_hook: HWINEVENTHOOK, _event: u32, hwnd: HWND, object: i32, child: i32, _thread: u32, _time: u32) {
    if object != OBJID_WINDOW.0 || child != 0 || unsafe { GetTickCount64() } >= UNTIL.load(Ordering::Relaxed) {
        return;
    }
    let mut buf = [0u16; 64];
    let n = unsafe { GetClassNameW(hwnd, &mut buf) } as usize;
    let class = popup_class();
    // SAFETY: the class is a static string literal.
    if buf[..n.min(buf.len())] == *unsafe { class.as_wide() } {
        hide_if_popup(hwnd, shell_process());
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_the_small_popup_is_hidden_never_alt_tab() {
        // As measured at 125%.
        assert!(is_popup_size(211, 76, 120));
        assert!(!is_popup_size(1920, 1080, 120));
        assert!(!is_popup_size(0, 0, 120));
        assert!(is_popup_size(800, 240, 192) && !is_popup_size(800, 300, 192));
    }
}
