//! Focus: no notification pops up, neither on the island nor from Windows.
//!
//! It is Windows' own Do not disturb, so there is one switch and not two:
//! turned on here it is on in Windows too, and the other way round. What
//! comes meanwhile waits in the Notifications tab. Reminders and the timer
//! still show, as the person asked for those.
//!
//! Windows has no documented way to switch it. This is the object its own
//! settings use, unchanged since Windows 10; where it isn't there, the
//! switch is grey.

use std::ffi::c_void;
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use windows::Win32::System::Com::{CLSCTX_ALL, CoCreateInstance, CoTaskMemFree};
use windows::core::{GUID, HRESULT, HSTRING, IUnknown, Interface, PCWSTR, PWSTR, Result, interface};

use crate::events::{AppEvent, EventSender};
use crate::log;

const SETTINGS: GUID = GUID::from_u128(0xf53321fa_34f8_4b7f_b9a3_361877cb94cf);
const OFF: &str = "Microsoft.QuietHoursProfile.Unrestricted";
/// What Windows' own switch chooses: apps the person gave priority in
/// Windows' settings still get through there.
const PRIORITY: &str = "Microsoft.QuietHoursProfile.PriorityOnly";
const ALARMS: &str = "Microsoft.QuietHoursProfile.AlarmsOnly";

#[interface("6bff4732-81ec-4ffb-ae67-b6c1bc29631f")]
unsafe trait IQuietHoursSettings: IUnknown {
    fn profile(&self, id: *mut PWSTR) -> HRESULT;
    fn set_profile(&self, id: PCWSTR) -> HRESULT;
}

/// How long Windows may still change its mind, and how often it is asked.
const SETTLE: Duration = Duration::from_millis(600);
const TRIES: usize = 3;

/// As last read or set.
static ON: AtomicBool = AtomicBool::new(false);

/// Whether notifications are held back. Costs nothing: the UI thread asks.
pub fn on() -> bool {
    ON.load(Ordering::Relaxed)
}

/// What a profile's name says; `None` for one we don't know.
fn is_quiet(profile: &str) -> Option<bool> {
    match profile {
        OFF => Some(false),
        PRIORITY | ALARMS => Some(true),
        _ => None,
    }
}

fn settings() -> Result<IQuietHoursSettings> {
    let any: IUnknown = unsafe { CoCreateInstance(&SETTINGS, None, CLSCTX_ALL)? };
    any.cast()
}

fn profile() -> Result<String> {
    unsafe {
        let mut id = PWSTR::null();
        settings()?.profile(&mut id).ok()?;
        if id.is_null() {
            return Ok(String::new());
        }
        let name = id.to_string().unwrap_or_default();
        CoTaskMemFree(Some(id.0 as *const c_void));
        Ok(name)
    }
}

/// Asks Windows; `None` when it can't say. Another process answers, so never
/// on the UI thread.
pub fn read() -> Option<bool> {
    let on = profile().inspect_err(|e| log::debug(&format!("focus can't be read: {e}"))).ok().and_then(|p| is_quiet(&p))?;
    ON.store(on, Ordering::Relaxed);
    Some(on)
}

/// Switches it in Windows. Never on the UI thread either: this waits.
///
/// Switched twice within a moment, Windows says yes to both, names the second
/// state, and then goes back to the first. So one switch at a time, each looked
/// at again once it has settled.
pub fn set(on: bool) -> std::result::Result<(), String> {
    static ONE_AT_A_TIME: Mutex<()> = Mutex::new(());
    let _turn = ONE_AT_A_TIME.lock();
    // The island needn't wait for that.
    ON.store(on, Ordering::Relaxed);
    let id = HSTRING::from(if on { PRIORITY } else { OFF });
    for _ in 0..TRIES {
        if let Err(e) = settings().and_then(|s| unsafe { s.set_profile(PCWSTR(id.as_ptr())).ok() }) {
            log::debug(&format!("focus can't be switched: {e}"));
            break;
        }
        std::thread::sleep(SETTLE);
        if read() == Some(on) {
            return Ok(());
        }
    }
    // What Windows says counts.
    if read().is_none() {
        ON.store(false, Ordering::Relaxed);
    }
    Err(k!("Focus can't be changed on this Windows build").into())
}

/// Reads it in the background; the island is drawn again when it changed.
pub fn look(tx: EventSender) {
    crate::net::spawn("focus", move || {
        let was = on();
        if read().is_some_and(|now| now != was) {
            tx.send(AppEvent::Focus(None));
        }
    });
}

/// Switches to the other state in the background and says so.
pub fn toggle(tx: EventSender) {
    crate::net::spawn("focus", move || {
        let now = read().unwrap_or_else(on);
        tx.send(AppEvent::Focus(Some(set(!now))));
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn windows_profiles_are_quiet_or_not() {
        assert_eq!((is_quiet(OFF), is_quiet(PRIORITY), is_quiet(ALARMS)), (Some(false), Some(true), Some(true)));
        assert_eq!((is_quiet(""), is_quiet("Something.New")), (None, None));
    }

    /// Live check (run with --ignored): switches Do not disturb there and back.
    #[test]
    #[ignore]
    fn windows_takes_the_switch_and_gives_it_back() {
        unsafe {
            let _ = windows::Win32::System::Com::CoInitializeEx(None, windows::Win32::System::Com::COINIT_MULTITHREADED);
        }
        let was = read().expect("Windows says");
        let there = set(!was);
        let back = set(was);
        std::thread::sleep(Duration::from_secs(2));
        assert_eq!((there, back, read()), (Ok(()), Ok(()), Some(was)));
    }
}
