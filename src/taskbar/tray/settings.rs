//! Which icons the person keeps on the taskbar rather than under "^":
//! Windows' own choices, from `HKCU\Control Panel\NotifyIconSettings`.

use windows::Win32::Foundation::{ERROR_SUCCESS, FILETIME};
use windows::Win32::System::Registry::{
    HKEY, HKEY_CURRENT_USER, KEY_READ, RRF_RT_REG_BINARY, RRF_RT_REG_DWORD, RRF_RT_REG_SZ, RegCloseKey, RegEnumKeyExW, RegGetValueW,
    RegOpenKeyExW, RegQueryInfoKeyW,
};
use windows::core::{HSTRING, PCWSTR, PWSTR, w};

use crate::taskbar::pins::{expand_known_folder, known_folder};

/// One icon Windows remembers.
#[derive(Clone, Debug, PartialEq)]
pub struct IconSetting {
    /// Its name under the settings key.
    pub key: String,
    pub guid: Option<u128>,
    pub uid: Option<u32>,
    /// The app's program, known folders expanded.
    pub exe: String,
    /// Shown on the taskbar itself.
    pub promoted: bool,
}

/// Every icon Windows remembers; empty when the key can't be read.
pub fn read_settings() -> Vec<IconSetting> {
    let mut root = HKEY::default();
    if unsafe { RegOpenKeyExW(HKEY_CURRENT_USER, KEY, None, KEY_READ, &mut root) } != ERROR_SUCCESS {
        return Vec::new();
    }
    let mut out = Vec::new();
    for i in 0.. {
        let mut name = [0u16; 256];
        let mut len = name.len() as u32;
        let r = unsafe { RegEnumKeyExW(root, i, Some(PWSTR(name.as_mut_ptr())), &mut len, None, None, None, None) };
        if r != ERROR_SUCCESS {
            break;
        }
        let sub = PCWSTR(name.as_ptr());
        let exe = reg_text(root, sub, w!("ExecutablePath")).unwrap_or_default();
        out.push(IconSetting {
            key: String::from_utf16_lossy(&name[..len as usize]),
            guid: reg_guid(root, sub),
            uid: reg_dword(root, sub, w!("UID")),
            exe: expand_known_folder(&exe, known_folder),
            promoted: reg_dword(root, sub, w!("IsPromoted")).is_some_and(|v| v != 0),
        });
    }
    unsafe {
        let _ = RegCloseKey(root);
    }
    out
}

/// How many icons Windows has settings for, and when one was last added or
/// taken away: cheap to ask, unlike reading them all.
pub fn stamp() -> Option<(u32, u64)> {
    let mut root = HKEY::default();
    if unsafe { RegOpenKeyExW(HKEY_CURRENT_USER, KEY, None, KEY_READ, &mut root) } != ERROR_SUCCESS {
        return None;
    }
    let (mut count, mut at) = (0u32, FILETIME::default());
    let r = unsafe { RegQueryInfoKeyW(root, None, None, None, Some(&mut count), None, None, None, None, None, None, Some(&mut at)) };
    unsafe {
        let _ = RegCloseKey(root);
    }
    (r == ERROR_SUCCESS).then_some((count, u64::from(at.dwHighDateTime) << 32 | u64::from(at.dwLowDateTime)))
}

/// An icon's tip and picture (PNG) as Windows last kept them.
pub fn read_look(key: &str) -> (String, Option<Vec<u8>>) {
    let sub = HSTRING::from(format!(r"Control Panel\NotifyIconSettings\{key}"));
    let sub = PCWSTR(sub.as_ptr());
    let tip = reg_text(HKEY_CURRENT_USER, sub, w!("InitialTooltip")).unwrap_or_default();
    (tip, reg_bytes(HKEY_CURRENT_USER, sub, w!("IconSnapshot")))
}

/// Whether an icon is kept on the taskbar: the setting with its GUID, else
/// the one for its program with its id (or no id).
pub fn is_promoted(s: &[IconSetting], guid: Option<u128>, uid: u32, exe: &str) -> bool {
    let by_guid = guid.and_then(|g| s.iter().find(|x| x.guid == Some(g)));
    let by_exe = || s.iter().find(|x| x.exe.eq_ignore_ascii_case(exe) && x.uid.is_none_or(|u| u == uid));
    by_guid.or_else(by_exe).is_some_and(|x| x.promoted)
}

/// A GUID as `{xxxxxxxx-xxxx-xxxx-xxxx-xxxxxxxxxxxx}`, in the same form the
/// tray message carries it (its 16 bytes, little-endian).
pub fn guid_from_text(s: &str) -> Option<u128> {
    let hex: String = s.trim().trim_start_matches('{').trim_end_matches('}').split('-').collect();
    if hex.len() != 32 || !hex.bytes().all(|b| b.is_ascii_hexdigit()) {
        return None;
    }
    let mut b = [0u8; 16];
    for (i, slot) in b.iter_mut().enumerate() {
        *slot = u8::from_str_radix(&hex[i * 2..i * 2 + 2], 16).ok()?;
    }
    // A GUID keeps its first three groups little-endian.
    b[0..4].reverse();
    b[4..6].reverse();
    b[6..8].reverse();
    Some(u128::from_le_bytes(b))
}

const KEY: PCWSTR = w!(r"Control Panel\NotifyIconSettings");

fn reg_dword(root: HKEY, sub: PCWSTR, name: PCWSTR) -> Option<u32> {
    let mut v = 0u32;
    let mut len = 4u32;
    let r = unsafe { RegGetValueW(root, sub, name, RRF_RT_REG_DWORD, None, Some((&mut v as *mut u32).cast()), Some(&mut len)) };
    (r == ERROR_SUCCESS).then_some(v)
}

fn reg_text(root: HKEY, sub: PCWSTR, name: PCWSTR) -> Option<String> {
    let mut buf = [0u16; 1024];
    let mut len = (buf.len() * 2) as u32;
    let r = unsafe { RegGetValueW(root, sub, name, RRF_RT_REG_SZ, None, Some(buf.as_mut_ptr().cast()), Some(&mut len)) };
    if r != ERROR_SUCCESS {
        return None;
    }
    let n = buf.iter().position(|&u| u == 0).unwrap_or(buf.len());
    Some(String::from_utf16_lossy(&buf[..n]))
}

fn reg_bytes(root: HKEY, sub: PCWSTR, name: PCWSTR) -> Option<Vec<u8>> {
    let mut len = 0u32;
    let r = unsafe { RegGetValueW(root, sub, name, RRF_RT_REG_BINARY, None, None, Some(&mut len)) };
    if r != ERROR_SUCCESS || len == 0 {
        return None;
    }
    let mut buf = vec![0u8; len as usize];
    let r = unsafe { RegGetValueW(root, sub, name, RRF_RT_REG_BINARY, None, Some(buf.as_mut_ptr().cast()), Some(&mut len)) };
    buf.truncate(len as usize);
    (r == ERROR_SUCCESS).then_some(buf)
}

/// `IconGuid`, stored as 16 bytes or as text.
fn reg_guid(root: HKEY, sub: PCWSTR) -> Option<u128> {
    let mut b = [0u8; 16];
    let mut len = 16u32;
    let r = unsafe { RegGetValueW(root, sub, w!("IconGuid"), RRF_RT_REG_BINARY, None, Some(b.as_mut_ptr().cast()), Some(&mut len)) };
    let guid = if r == ERROR_SUCCESS && len == 16 {
        Some(u128::from_le_bytes(b))
    } else {
        reg_text(root, sub, w!("IconGuid")).and_then(|t| guid_from_text(&t))
    };
    guid.filter(|&g| g != 0)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn setting(guid: Option<u128>, uid: Option<u32>, exe: &str, promoted: bool) -> IconSetting {
        IconSetting { key: String::new(), guid, uid, exe: exe.into(), promoted }
    }

    #[test]
    fn promoted_lookup_matches_guid_or_exe_and_uid() {
        let s = [
            setting(Some(9), None, r"C:\A\a.exe", true),
            setting(None, Some(1), r"C:\B\b.exe", true),
            setting(None, Some(2), r"C:\B\b.exe", false),
            setting(None, None, r"C:\C\c.exe", true),
        ];
        assert!(is_promoted(&s, Some(9), 0, r"C:\Other\o.exe"));
        assert!(is_promoted(&s, None, 1, r"c:\b\B.EXE"));
        assert!(!is_promoted(&s, None, 2, r"C:\B\b.exe"));
        assert!(!is_promoted(&s, None, 3, r"C:\B\b.exe"));
        assert!(is_promoted(&s, None, 42, r"C:\C\c.exe"));
        assert!(!is_promoted(&s, None, 1, r"C:\D\d.exe"));
    }

    /// Live check (run with --ignored): Windows' icon settings read. Counts only.
    #[test]
    #[ignore]
    fn live_icon_settings_read() {
        let s = read_settings();
        let promoted = s.iter().filter(|x| x.promoted).count();
        let guids = s.iter().filter(|x| x.guid.is_some()).count();
        let paths = s.iter().filter(|x| !x.exe.is_empty() && !x.exe.starts_with('{')).count();
        println!("settings {}, promoted {promoted}, with guid {guids}, with a program path {paths}", s.len());
        assert!(!s.is_empty());
    }

    #[test]
    fn a_guid_reads_the_same_as_the_message_carries_it() {
        // {00112233-4455-6677-8899-AABBCCDDEEFF} as GUID bytes.
        let bytes = [0x33, 0x22, 0x11, 0x00, 0x55, 0x44, 0x77, 0x66, 0x88, 0x99, 0xAA, 0xBB, 0xCC, 0xDD, 0xEE, 0xFF];
        let want = u128::from_le_bytes(bytes);
        assert_eq!(guid_from_text("{00112233-4455-6677-8899-AABBCCDDEEFF}"), Some(want));
        assert_eq!(guid_from_text("00112233-4455-6677-8899-aabbccddeeff"), Some(want));
        assert_eq!(guid_from_text("{not a guid}"), None);
    }
}
