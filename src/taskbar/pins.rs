//! Pinned apps: imported once from Windows' own taskbar, then kept in the
//! config as paths or `shell:AppsFolder\<app id>` entries.

use std::cell::RefCell;
use std::collections::HashMap;
use std::sync::Once;
use std::sync::atomic::{AtomicIsize, Ordering};

use windows::Win32::Foundation::{HWND, LPARAM, PROPERTYKEY, WPARAM};
use windows::Win32::System::Com::{CLSCTX_INPROC_SERVER, CLSIDFromString, CoCreateInstance, CoTaskMemFree, IPersistFile, STGM_READ};
use windows::Win32::System::Registry::{
    HKEY, HKEY_CURRENT_USER, KEY_NOTIFY, REG_NOTIFY_CHANGE_LAST_SET, RRF_RT_REG_BINARY, RegGetValueW, RegNotifyChangeKeyValue, RegOpenKeyExW,
};
use windows::Win32::UI::Shell::Common::ITEMIDLIST;
use windows::Win32::UI::Shell::PropertiesSystem::IPropertyStore;
use windows::Win32::UI::Shell::{
    IShellItem, IShellItem2, IShellLinkW, KF_FLAG_DEFAULT, SEE_MASK_FLAG_NO_UI, SEE_MASK_INVOKEIDLIST, SEE_MASK_NOASYNC, SHCreateItemFromIDList,
    SHCreateItemFromParsingName, SHELLEXECUTEINFOW, SHGetIDListFromObject, SHGetKnownFolderPath, SHGetNameFromIDList, SIGDN_DESKTOPABSOLUTEPARSING,
    ShellExecuteExW, ShellLink,
};
use windows::Win32::UI::WindowsAndMessaging::{PostMessageW, SW_SHOWNORMAL};
use windows::core::{HSTRING, Interface, PWSTR, w};

use super::tasks::{PinKeys, TaskWindow};
use crate::events::WM_APP_PINS;
use super::winwatch::PKEY_APP_USER_MODEL_ID;

/// The shell's own place for File Explorer: what Windows' pin of it opens.
const FILE_EXPLORER: &str = "::{52205FD8-5DFB-447D-801A-D0B52F2E83E1}";
/// The Applications folder's parsing prefix (`shell:AppsFolder`).
const APPS_FOLDER_PARSING: &str = "::{4234D49B-0245-4DF3-B780-3893943456E1}\\";
const APPS_FOLDER_SHELL: &str = "shell:AppsFolder\\";
/// Where Windows keeps its taskbar pins.
const TASKBAND: windows::core::PCWSTR = w!("Software\\Microsoft\\Windows\\CurrentVersion\\Explorer\\Taskband");

/// Splits Windows' `Taskband\Favorites` value into its item lists:
/// repeated `[0x00][u32 LE length][item list]`, ending at `0xFF`. Stops at
/// any other marker or a length that runs past the end.
pub fn parse_favorites(blob: &[u8]) -> Vec<&[u8]> {
    let mut out = Vec::new();
    let mut i = 0;
    while blob.get(i) == Some(&0x00) {
        let Some(len) = blob.get(i + 1..i + 5) else { break };
        let len = u32::from_le_bytes([len[0], len[1], len[2], len[3]]) as usize;
        let start = i + 5;
        let Some(item) = start.checked_add(len).and_then(|end| blob.get(start..end)) else { break };
        out.push(item);
        i = start + len;
    }
    out
}

/// `shell:AppsFolder\<id>` for an Applications-folder item, else `None`.
pub fn apps_folder_entry(parsing: &str) -> Option<String> {
    let head = parsing.get(..APPS_FOLDER_PARSING.len())?;
    let rest = &parsing[APPS_FOLDER_PARSING.len()..];
    (head.eq_ignore_ascii_case(APPS_FOLDER_PARSING) && !rest.is_empty()).then(|| format!("{APPS_FOLDER_SHELL}{rest}"))
}

/// The config entry for a pinned item from its parsing name and its parent
/// folder's. Store-app pins name only their app id, so their parent
/// (the Applications folder) is what tells them apart from paths.
pub fn pin_entry(parsing: &str, parent: Option<&str>) -> String {
    if let Some(e) = apps_folder_entry(parsing) {
        return e;
    }
    let in_apps = parent.is_some_and(|p| p.trim_end_matches('\\').eq_ignore_ascii_case(APPS_FOLDER_PARSING.trim_end_matches('\\')));
    if in_apps && !parsing.is_empty() { format!("{APPS_FOLDER_SHELL}{parsing}") } else { parsing.to_string() }
}

/// Replaces a leading `{known folder GUID}` with its path when `resolve`
/// knows it. Desktop apps in the Applications folder are named this way.
pub fn expand_known_folder(path: &str, resolve: impl Fn(&str) -> Option<String>) -> String {
    if path.starts_with('{')
        && let Some(end) = path.find('}')
        && let Some(dir) = resolve(&path[..=end])
    {
        return format!("{dir}{}", &path[end + 1..]);
    }
    path.to_string()
}

/// What a pin entry opens.
#[derive(Clone, Debug, PartialEq)]
pub enum PinTarget {
    /// An app id in the Applications folder.
    App(String),
    /// A program, shortcut or file.
    Path(String),
}

pub fn pin_target(entry: &str) -> PinTarget {
    match entry.get(..APPS_FOLDER_SHELL.len()) {
        Some(head) if head.eq_ignore_ascii_case(APPS_FOLDER_SHELL) => PinTarget::App(entry[APPS_FOLDER_SHELL.len()..].to_string()),
        _ => PinTarget::Path(entry.to_string()),
    }
}

/// The pins with `entry` added at the end, unless it's already there (in
/// any case) or empty.
pub fn pinned_with(list: &[String], entry: &str) -> Vec<String> {
    let mut out = list.to_vec();
    if !entry.is_empty() && !list.iter().any(|e| e.eq_ignore_ascii_case(entry)) {
        out.push(entry.to_string());
    }
    out
}

/// The pins without the one in slot `index`.
pub fn pinned_without(list: &[String], index: usize) -> Vec<String> {
    list.iter().enumerate().filter(|(i, _)| *i != index).map(|(_, e)| e.clone()).collect()
}

/// Reads a string the shell allocated, then frees it.
unsafe fn take_shell_string(p: PWSTR) -> Option<String> {
    let s = unsafe { p.to_string() }.ok();
    unsafe { CoTaskMemFree(Some(p.0 as *const _)) };
    s.filter(|s| !s.is_empty())
}

/// A known folder's path from its `{GUID}`.
pub fn known_folder(guid: &str) -> Option<String> {
    unsafe {
        let id = CLSIDFromString(&HSTRING::from(guid)).ok()?;
        let p = SHGetKnownFolderPath(&id, KF_FLAG_DEFAULT, None).ok()?;
        take_shell_string(p)
    }
}

fn read_favorites() -> Option<Vec<u8>> {
    let mut len = 0u32;
    unsafe { RegGetValueW(HKEY_CURRENT_USER, TASKBAND, w!("Favorites"), RRF_RT_REG_BINARY, None, None, Some(&mut len)) }
        .ok()
        .ok()?;
    let mut buf = vec![0u8; len as usize];
    unsafe {
        RegGetValueW(HKEY_CURRENT_USER, TASKBAND, w!("Favorites"), RRF_RT_REG_BINARY, None, Some(buf.as_mut_ptr().cast()), Some(&mut len))
    }
    .ok()
    .ok()?;
    buf.truncate(len as usize);
    Some(buf)
}

/// The entry for one pinned item list: an Applications-folder entry or a
/// file path.
fn item_entry(list: &[u8]) -> Option<String> {
    // A u16-aligned copy with spare zeros, so the list always ends.
    let mut buf = vec![0u16; list.len() / 2 + 2];
    unsafe { std::ptr::copy_nonoverlapping(list.as_ptr(), buf.as_mut_ptr().cast::<u8>(), list.len()) };
    let item: IShellItem = unsafe { SHCreateItemFromIDList(buf.as_ptr().cast::<ITEMIDLIST>()) }.ok()?;
    let name = unsafe { take_shell_string(item.GetDisplayName(SIGDN_DESKTOPABSOLUTEPARSING).ok()?) }?;
    let parent = unsafe { item.GetParent() }
        .ok()
        .and_then(|p| unsafe { take_shell_string(p.GetDisplayName(SIGDN_DESKTOPABSOLUTEPARSING).ok()?) });
    Some(pin_entry(&name, parent.as_deref()))
}

/// Windows' own taskbar pins, in its order.
/// Pins of apps that are no longer installed are left out.
pub fn import_windows_pins() -> Vec<String> {
    read_favorites()
        .map(|blob| parse_favorites(&blob).into_iter().filter_map(item_entry).filter(|e| super::icons::opens(e)).collect())
        .unwrap_or_default()
}

/// The dock's pins once Windows' own taskbar gained some: each Windows pin
/// not `seen` last time, and not on the dock already, goes at the end. Pins
/// are only ever added, so one taken off the dock stays off (#30).
pub fn merge_new_pins(dock: &[String], windows: &[String], seen: &[String], same: impl Fn(&str, &str) -> bool) -> Vec<String> {
    let mut out = dock.to_vec();
    for w in windows {
        let known = seen.iter().chain(out.iter()).any(|s| same(s, w));
        if !known {
            out.push(w.clone());
        }
    }
    out
}

/// The dock's pins once some left Windows' own taskbar: each one that was
/// there last time (`seen`) and isn't now comes off the dock too, as when
/// "Unpin from taskbar" is chosen in Start (#38). Pins only ever on the
/// dock stay.
pub fn drop_unpinned(dock: &[String], windows: &[String], seen: &[String], same: impl Fn(&str, &str) -> bool) -> Vec<String> {
    let gone = |d: &String| seen.iter().any(|s| same(s, d)) && !windows.iter().any(|w| same(w, d));
    dock.iter().filter(|d| !gone(d)).cloned().collect()
}

/// Which of Windows' pins (their entries, `None` where unreadable) is the
/// same app as `entry`: the same entry, else the only one of the same app.
/// With several (browser profiles, two shortcuts to one program) none is
/// taken, rather than perhaps the wrong one.
pub fn windows_pin_of(windows: &[Option<String>], entry: &str, same: impl Fn(&str, &str) -> bool) -> Option<usize> {
    let is = |w: &Option<String>, f: &dyn Fn(&str) -> bool| w.as_deref().is_some_and(f);
    if let Some(k) = windows.iter().position(|w| is(w, &|w| w.eq_ignore_ascii_case(entry))) {
        return Some(k);
    }
    let alike: Vec<usize> = windows.iter().enumerate().filter(|(_, w)| is(w, &|w| same(w, entry))).map(|(k, _)| k).collect();
    match alike[..] {
        [k] => Some(k),
        _ => None,
    }
}

/// Takes the app off Windows' own taskbar too, so Start stops offering
/// "Unpin from taskbar" for it (#38). It runs the shell's own unpin
/// command on Windows' pin of that app. False when Windows has no such
/// pin, or refused.
pub fn unpin_from_windows(entry: &str) -> bool {
    let Some(blob) = read_favorites() else { return false };
    let lists = parse_favorites(&blob);
    let entries: Vec<Option<String>> = lists.iter().map(|l| item_entry(l)).collect();
    let known = Known::new(keys_for);
    let Some(k) = windows_pin_of(&entries, entry, |a, b| known.same_app(a, b)) else { return false };
    invoke_verb(lists[k], w!("taskbarunpin"))
}

/// Runs the shell command `verb` on the item an ID list names.
fn invoke_verb(list: &[u8], verb: windows::core::PCWSTR) -> bool {
    // A u16-aligned copy with spare zeros, so the list always ends.
    let mut buf = vec![0u16; list.len() / 2 + 2];
    unsafe { std::ptr::copy_nonoverlapping(list.as_ptr(), buf.as_mut_ptr().cast::<u8>(), list.len()) };
    let mut info = SHELLEXECUTEINFOW {
        cbSize: size_of::<SHELLEXECUTEINFOW>() as u32,
        fMask: SEE_MASK_INVOKEIDLIST | SEE_MASK_FLAG_NO_UI,
        lpVerb: verb,
        lpIDList: buf.as_mut_ptr().cast(),
        nShow: SW_SHOWNORMAL.0,
        ..Default::default()
    };
    unsafe { ShellExecuteExW(&mut info) }.is_ok()
}

/// Pin entries' keys, each read once: reading a shortcut can take long (a
/// slow disk, a program that is gone), and comparing two lists asks for the
/// same ones over and over (#183).
pub struct Known<F: Fn(&str) -> PinKeys> {
    read: F,
    keys: RefCell<HashMap<String, PinKeys>>,
}

impl<F: Fn(&str) -> PinKeys> Known<F> {
    pub fn new(read: F) -> Known<F> {
        Known { read, keys: RefCell::new(HashMap::new()) }
    }

    pub fn keys(&self, entry: &str) -> PinKeys {
        if let Some(k) = self.keys.borrow().get(entry) {
            return k.clone();
        }
        let k = (self.read)(entry);
        self.keys.borrow_mut().insert(entry.to_string(), k.clone());
        k
    }

    /// Whether two pin entries open the same app, however they're written.
    pub fn same_app(&self, a: &str, b: &str) -> bool {
        a.eq_ignore_ascii_case(b) || same_keys(&self.keys(a), &self.keys(b))
    }
}

fn same_keys(x: &PinKeys, y: &PinKeys) -> bool {
    let eq = |p: &Option<String>, q: &Option<String>| matches!((p, q), (Some(p), Some(q)) if !p.is_empty() && p.eq_ignore_ascii_case(q));
    eq(&x.aumid, &y.aumid) || eq(&x.exe, &y.exe)
}

/// The dock window told when Windows' pins change; 0 for none.
static PIN_TARGET: AtomicIsize = AtomicIsize::new(0);
static PIN_WATCH: Once = Once::new();

/// Sends `WM_APP_PINS` to `hwnd` (0: to nobody) whenever Windows' own pin
/// list changes. The watching thread starts once and lives with the app.
pub fn watch_windows_pins(hwnd: isize) {
    PIN_TARGET.store(hwnd, Ordering::Relaxed);
    if hwnd == 0 {
        return;
    }
    PIN_WATCH.call_once(|| {
        std::thread::spawn(|| {
            let mut key = HKEY::default();
            if unsafe { RegOpenKeyExW(HKEY_CURRENT_USER, TASKBAND, Some(0), KEY_NOTIFY, &mut key) }.is_err() {
                crate::log::debug("taskbar: can't watch Windows' pins");
                return;
            }
            crate::log::debug("taskbar: watching Windows' pins");
            // Blocks until the key's values change.
            while unsafe { RegNotifyChangeKeyValue(key, false, REG_NOTIFY_CHANGE_LAST_SET, None, false) }.is_ok() {
                let target = PIN_TARGET.load(Ordering::Relaxed);
                if target != 0 {
                    let _ = unsafe { PostMessageW(Some(HWND(target as *mut _)), WM_APP_PINS, WPARAM(0), LPARAM(0)) };
                }
            }
        });
    });
}

/// A shortcut's target program and app id.
fn link_keys(path: &str) -> PinKeys {
    let read = || -> windows::core::Result<PinKeys> {
        unsafe {
            let link: IShellLinkW = CoCreateInstance(&ShellLink, None, CLSCTX_INPROC_SERVER)?;
            link.cast::<IPersistFile>()?.Load(&HSTRING::from(path), STGM_READ)?;
            let mut buf = [0u16; 1024];
            let exe = link.GetPath(&mut buf, std::ptr::null_mut(), 0).ok().map(|_| {
                let n = buf.iter().position(|&c| c == 0).unwrap_or(buf.len());
                String::from_utf16_lossy(&buf[..n])
            });
            let aumid = link
                .cast::<IPropertyStore>()
                .ok()
                .and_then(|s| s.GetValue(&PKEY_APP_USER_MODEL_ID).ok())
                .map(|v| v.to_string());
            let keys = PinKeys { aumid: aumid.filter(|s| !s.is_empty()), exe: exe.filter(|s| !s.is_empty()) };
            Ok(if keys.exe.is_none() && opens_file_explorer(&link) { file_explorer_keys() } else { keys })
        }
    };
    read().unwrap_or_else(|_| PinKeys { aumid: None, exe: Some(path.to_string()) })
}

/// Whether a shortcut that names no program opens File Explorer, as
/// Windows' own pin of it does (#176).
fn opens_file_explorer(link: &IShellLinkW) -> bool {
    unsafe {
        let Ok(pidl) = link.GetIDList() else { return false };
        if pidl.is_null() {
            return false;
        }
        let name = SHGetNameFromIDList(pidl, SIGDN_DESKTOPABSOLUTEPARSING).ok().and_then(|s| take_shell_string(s));
        CoTaskMemFree(Some(pidl as *const _));
        name.is_some_and(|n| n.eq_ignore_ascii_case(FILE_EXPLORER))
    }
}

/// What File Explorer's windows go by.
fn file_explorer_keys() -> PinKeys {
    let windows = std::env::var("SystemRoot").unwrap_or_else(|_| "C:\\Windows".into());
    PinKeys { aumid: Some("Microsoft.Windows.Explorer".into()), exe: Some(format!("{windows}\\explorer.exe")) }
}

/// What identifies a pin's windows.
pub fn keys_for(entry: &str) -> PinKeys {
    match pin_target(entry) {
        PinTarget::App(id) if id.starts_with('{') => PinKeys { aumid: None, exe: Some(expand_known_folder(&id, known_folder)) },
        PinTarget::App(id) => PinKeys { aumid: Some(id), exe: None },
        PinTarget::Path(p) if p.to_lowercase().ends_with(".lnk") => link_keys(&p),
        PinTarget::Path(p) => PinKeys { aumid: None, exe: Some(p) },
    }
}

/// `PKEY_Link_TargetParsingPath`: the program behind a Start entry.
const PKEY_LINK_TARGET: PROPERTYKEY = PROPERTYKEY { fmtid: windows::core::GUID::from_u128(0xb9b4b3fc_2b51_4a42_b5d8_324146afcf25), pid: 2 };

/// The program of a desktop app known by its id.
pub fn program_of_app(id: &str) -> Option<String> {
    if !valid_app_id(id) {
        return None;
    }
    unsafe {
        let item: IShellItem2 = SHCreateItemFromParsingName(&HSTRING::from(format!("{APPS_FOLDER_SHELL}{id}")), None).ok()?;
        take_shell_string(item.GetString(&PKEY_LINK_TARGET).ok()?)
    }
}

/// The longest app id accepted (Windows allows 128 for packaged apps;
/// desktop ids are paths).
const MAX_APP_ID: usize = 512;

/// Whether an app id is safe to look up and open. Any program can set its
/// window's app id, so ids with quotes, control characters or the like are
/// refused rather than passed on.
pub fn valid_app_id(id: &str) -> bool {
    !id.is_empty()
        && id.len() <= MAX_APP_ID
        && id.trim() == id
        && !id.chars().any(|c| c.is_control() || matches!(c, '"' | '<' | '>' | '|' | '*' | '?' | '/' | '%'))
}

/// Opens what the shell finds at `parsing` by invoking its item directly,
/// so nothing is ever parsed as a command line.
pub fn invoke_item(parsing: &str) -> bool {
    unsafe {
        let item: windows::core::Result<IShellItem> = SHCreateItemFromParsingName(&HSTRING::from(parsing), None);
        let Ok(item) = item else { return false };
        let Ok(pidl) = SHGetIDListFromObject(&item) else { return false };
        let mut info = SHELLEXECUTEINFOW {
            cbSize: size_of::<SHELLEXECUTEINFOW>() as u32,
            fMask: SEE_MASK_INVOKEIDLIST | SEE_MASK_FLAG_NO_UI | SEE_MASK_NOASYNC,
            lpIDList: pidl.cast(),
            nShow: SW_SHOWNORMAL.0,
            ..Default::default()
        };
        let ok = ShellExecuteExW(&mut info).is_ok();
        CoTaskMemFree(Some(pidl as *const _));
        ok
    }
}

/// Opens an app by its id (packaged or desktop) from the Applications
/// folder.
pub fn launch_app(id: &str) -> bool {
    valid_app_id(id) && invoke_item(&format!("{APPS_FOLDER_SHELL}{id}"))
}

/// The version in a folder named `app-<version>`, to compare.
fn version_of(dir: &str) -> Option<Vec<u64>> {
    dir.to_lowercase().strip_prefix("app-")?.split('.').map(|p| p.parse().ok()).collect()
}

/// The newest `app-<version>` among a folder's `dirs`.
pub fn newest_version(dirs: &[String]) -> Option<&str> {
    dirs.iter().filter_map(|d| version_of(d).map(|v| (v, d))).max_by(|a, b| a.0.cmp(&b.0)).map(|(_, d)| d.as_str())
}

/// Where `exe`, in an app's version folder, is in the newest of `dirs`
/// (its root's folders); None when `exe` isn't in a version folder.
pub fn moved_to(exe: &str, dirs: &[String]) -> Option<String> {
    let (rest, name) = exe.rsplit_once('\\')?;
    let (root, dir) = rest.rsplit_once('\\')?;
    version_of(dir)?;
    Some(format!("{root}\\{}\\{name}", newest_version(dirs)?))
}

/// A pinned program that updated itself into a newer version folder.
fn current_path(p: &str) -> String {
    if std::path::Path::new(p).exists() {
        return p.to_string();
    }
    let root = p.rsplitn(3, '\\').nth(2).unwrap_or_default();
    let dirs: Vec<String> = std::fs::read_dir(root)
        .map(|it| it.filter_map(|e| e.ok()?.file_name().into_string().ok()).collect())
        .unwrap_or_default();
    moved_to(p, &dirs).filter(|n| std::path::Path::new(n).exists()).unwrap_or_else(|| p.to_string())
}

/// Opens a pin (or a new window of an app). False when it couldn't.
pub fn launch(entry: &str) -> bool {
    let ok = match pin_target(entry) {
        PinTarget::App(id) => launch_app(&id),
        PinTarget::Path(p) => !p.chars().any(char::is_control) && invoke_item(&current_path(&p)),
    };
    if !ok {
        crate::log::debug("taskbar: an app failed to open");
    }
    ok
}

/// The pin entry for a running window's app: its app id when it has a
/// sound one, else its program.
pub fn entry_for_window(w: &TaskWindow) -> String {
    match w.aumid.as_deref() {
        Some(id) if valid_app_id(id) => format!("{APPS_FOLDER_SHELL}{id}"),
        _ => w.exe.clone(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_pin_into_a_version_folder_that_is_gone_opens_the_newest_one() {
        let dirs = ["app-1.0.9100".to_string(), "app-1.0.10".to_string(), "packages".to_string(), "app-1.0.9213".to_string()];
        assert_eq!(newest_version(&dirs), Some("app-1.0.9213"));
        assert_eq!(newest_version(&["packages".to_string()]), None);
        let old = r"C:\L\Discord\app-1.0.9100\Discord.exe";
        assert_eq!(moved_to(old, &dirs), Some(r"C:\L\Discord\app-1.0.9213\Discord.exe".to_string()));
        // Not a version folder: nothing to look for.
        assert_eq!(moved_to(r"C:\Tools\Discord.exe", &dirs), None);
    }

    /// Windows' own File Explorer pin names no program and no app id, only
    /// the shell's place for it (#176).
    #[test]
    fn windows_own_file_explorer_pin_is_explorers() {
        use windows::Win32::System::Com::{COINIT_APARTMENTTHREADED, CoInitializeEx};
        let _ = unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED) };
        let file = std::env::temp_dir().join(format!("pixelperch-explorer-{}.lnk", std::process::id()));
        let path = file.to_string_lossy().into_owned();
        unsafe {
            let item: IShellItem = SHCreateItemFromParsingName(&HSTRING::from(format!("shell:{FILE_EXPLORER}")), None).unwrap();
            let pidl = SHGetIDListFromObject(&item).unwrap();
            let link: IShellLinkW = CoCreateInstance(&ShellLink, None, CLSCTX_INPROC_SERVER).unwrap();
            link.SetIDList(pidl).unwrap();
            CoTaskMemFree(Some(pidl as *const _));
            link.cast::<IPersistFile>().unwrap().Save(&HSTRING::from(path.as_str()), true).unwrap();
        }
        let keys = keys_for(&path);
        let _ = std::fs::remove_file(&file);
        assert_eq!(keys.aumid.as_deref(), Some("Microsoft.Windows.Explorer"));
        assert!(keys.exe.is_some_and(|e| e.to_lowercase().ends_with("\\explorer.exe") && std::path::Path::new(&e).exists()));
    }

    #[test]
    fn unpinning_finds_windows_own_pin_of_the_same_app() {
        let windows = [Some("a.exe".to_string()), None, Some("B.EXE".to_string())];
        let same = |a: &str, b: &str| a.eq_ignore_ascii_case(b);
        assert_eq!(windows_pin_of(&windows, "b.exe", same), Some(2));
        assert_eq!(windows_pin_of(&windows, "c.exe", same), None, "not pinned in Windows: nothing to do");
        // Two shortcuts to one browser: only the exact one, never a guess.
        let profiles = [Some("p1.lnk".to_string()), Some("p2.lnk".to_string())];
        let browser = |_: &str, _: &str| true;
        assert_eq!(windows_pin_of(&profiles, "P2.lnk", browser), Some(1));
        assert_eq!(windows_pin_of(&profiles, "other.lnk", browser), None);
    }

    #[test]
    fn favorites_blob_splits_into_item_lists_and_stops_at_the_end_mark() {
        let blob = [0u8, 2, 0, 0, 0, 0, 0, 0, 3, 0, 0, 0, 1, 0, 0, 0xFF, 0, 9];
        assert_eq!(parse_favorites(&blob), vec![&[0u8, 0][..], &[1u8, 0, 0][..]]);
    }

    #[test]
    fn truncated_favorites_blob_is_read_safely() {
        assert!(parse_favorites(&[0, 200, 0, 0, 0, 1, 2]).is_empty());
        assert!(parse_favorites(&[]).is_empty());
        assert!(parse_favorites(&[0, 1]).is_empty());
        // A marker that isn't 0x00 ends the list too.
        assert_eq!(parse_favorites(&[0, 1, 0, 0, 0, 7, 5, 1, 0, 0, 0, 8]), vec![&[7u8][..]]);
    }

    #[test]
    fn apps_folder_items_become_shell_entries() {
        assert_eq!(
            apps_folder_entry("::{4234d49b-0245-4df3-b780-3893943456e1}\\Microsoft.WindowsStore_8wekyb3d8bbwe!App"),
            Some("shell:AppsFolder\\Microsoft.WindowsStore_8wekyb3d8bbwe!App".into())
        );
        assert_eq!(apps_folder_entry("C:\\x.lnk"), None);
    }

    #[test]
    fn store_app_pins_named_by_their_bare_id_become_shell_entries() {
        let apps = Some("::{4234D49B-0245-4DF3-B780-3893943456E1}");
        assert_eq!(pin_entry("Pkg.Name_abc123!App", apps), "shell:AppsFolder\\Pkg.Name_abc123!App");
        assert_eq!(pin_entry("::{4234d49b-0245-4df3-b780-3893943456e1}\\Pkg!App", None), "shell:AppsFolder\\Pkg!App");
        assert_eq!(pin_entry("C:\\a\\b.lnk", Some("C:\\a")), "C:\\a\\b.lnk");
        assert_eq!(pin_entry("C:\\a\\b.exe", None), "C:\\a\\b.exe");
    }

    #[test]
    fn known_folder_prefix_is_expanded() {
        let r = |g: &str| (g == "{6D809377-6AF0-444B-8957-A3773F02200E}").then(|| "C:\\Program Files".to_string());
        assert_eq!(
            expand_known_folder("{6D809377-6AF0-444B-8957-A3773F02200E}\\Steam\\steam.exe", r),
            "C:\\Program Files\\Steam\\steam.exe"
        );
        assert_eq!(expand_known_folder("D:\\a.exe", r), "D:\\a.exe");
        // An unknown folder is left as it was.
        assert_eq!(expand_known_folder("{00000000-0000-0000-0000-000000000000}\\a.exe", r), "{00000000-0000-0000-0000-000000000000}\\a.exe");
    }

    /// Live check on this PC (run with --ignored): counts only, never app
    /// names or paths.
    #[test]
    #[ignore]
    fn live_windows_pins_import_and_resolve() {
        use windows::Win32::System::Com::{COINIT_APARTMENTTHREADED, CoInitializeEx};
        let _ = unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED) };
        let blob = read_favorites().unwrap_or_default();
        let lists = parse_favorites(&blob).len();
        let list = import_windows_pins();
        let apps = list.iter().filter(|e| matches!(pin_target(e), PinTarget::App(_))).count();
        let links = list.iter().filter(|e| e.to_lowercase().ends_with(".lnk")).count();
        let keys: Vec<PinKeys> = list.iter().map(|e| keys_for(e)).collect();
        let ids = keys.iter().filter(|k| k.aumid.is_some()).count();
        let exes = keys.iter().filter(|k| k.exe.as_deref().is_some_and(|e| std::path::Path::new(e).exists())).count();
        let none = keys.iter().filter(|k| k.aumid.is_none() && k.exe.is_none()).count();
        println!(
            "blob {} bytes, end mark {}, item lists {lists}, pins {} (apps {apps}, shortcuts {links}), keys: app id {ids}, existing program {exes}, nothing {none}",
            blob.len(),
            blob.last() == Some(&0xFF),
            list.len()
        );
        let time = |same: &dyn Fn(&str, &str) -> bool| {
            let at = std::time::Instant::now();
            let n = merge_new_pins(&drop_unpinned(&list, &list, &list, same), &list, &[], same).len();
            (n, at.elapsed().as_millis())
        };
        let known = Known::new(keys_for);
        println!("comparing: {:?} (pins, ms) reading each time, {:?} once", time(&|a, b| same_keys(&keys_for(a), &keys_for(b))), time(&|a, b| known.same_app(a, b)));
        // An uninstalled app's pin can linger in Windows' list; it's skipped.
        assert!(list.len() <= lists);
        let opens = list.iter().filter(|e| super::super::icons::opens(e)).count();
        println!("pins that open something: {opens} of {}", list.len());
        assert_eq!(opens, list.len(), "every imported pin opens something");
        assert_eq!(none, 0);
    }

    #[test]
    fn pinning_adds_once_and_unpinning_removes_by_slot() {
        let list = vec!["E:\\a.exe".to_string(), "shell:AppsFolder\\Pkg!App".to_string()];
        assert_eq!(pinned_with(&list, "E:\\c.exe"), vec!["E:\\a.exe", "shell:AppsFolder\\Pkg!App", "E:\\c.exe"]);
        assert_eq!(pinned_with(&list, "SHELL:APPSFOLDER\\pkg!app"), list);
        assert_eq!(pinned_with(&list, ""), list);
        assert_eq!(pinned_without(&list, 0), vec!["shell:AppsFolder\\Pkg!App"]);
        assert_eq!(pinned_without(&list, 5), list);
    }

    #[test]
    fn app_ids_from_windows_are_checked_before_use() {
        assert!(valid_app_id("Microsoft.WindowsStore_8wekyb3d8bbwe!App"));
        assert!(valid_app_id("{6D809377-6AF0-444B-8957-A3773F02200E}\\Steam\\steam.exe"));
        assert!(valid_app_id("Chrome"));
        assert!(!valid_app_id(""));
        assert!(!valid_app_id("a!b\" /root,C:\\x"));
        assert!(!valid_app_id("a!b\nc"));
        assert!(!valid_app_id(&"a".repeat(600)));
        let w = |id: &str| TaskWindow { hwnd: 1, title: String::new(), aumid: Some(id.into()), exe: "C:\\p.exe".into() };
        assert_eq!(entry_for_window(&w("Pkg!App")), "shell:AppsFolder\\Pkg!App");
        assert_eq!(entry_for_window(&w("x\" /select,C:\\y")), "C:\\p.exe");
    }

    #[test]
    fn pin_entries_name_an_app_or_a_path() {
        assert_eq!(pin_target("SHELL:AppsFolder\\Pkg!App"), PinTarget::App("Pkg!App".into()));
        assert_eq!(pin_target("E:\\x.exe"), PinTarget::Path("E:\\x.exe".into()));
    }

    fn list(v: &[&str]) -> Vec<String> {
        v.iter().map(|s| s.to_string()).collect()
    }

    #[test]
    fn a_pin_made_in_windows_since_last_time_joins_the_end_of_the_dock() {
        let same = |a: &str, b: &str| a.eq_ignore_ascii_case(b);
        let dock = list(&["a", "b"]);
        let merged = merge_new_pins(&dock, &list(&["a", "b", "c"]), &list(&["a", "b"]), same);
        assert_eq!(merged, list(&["a", "b", "c"]));
    }

    #[test]
    fn a_pin_taken_off_the_dock_stays_off_while_windows_keeps_it() {
        let same = |a: &str, b: &str| a.eq_ignore_ascii_case(b);
        // "b" was seen before and the person unpinned it from the dock.
        let merged = merge_new_pins(&list(&["a"]), &list(&["a", "b"]), &list(&["a", "b"]), same);
        assert_eq!(merged, list(&["a"]));
    }

    #[test]
    fn an_app_already_on_the_dock_is_not_added_twice() {
        // Written differently, but the same app.
        let same = |a: &str, b: &str| a.trim_start_matches("x:").eq_ignore_ascii_case(b.trim_start_matches("x:"));
        let merged = merge_new_pins(&list(&["x:C"]), &list(&["c", "d"]), &list(&[]), same);
        assert_eq!(merged, list(&["x:C", "d"]));
    }

    #[test]
    fn comparing_the_pins_reads_each_shortcut_once() {
        let reads = std::cell::Cell::new(0);
        let known = Known::new(|e: &str| {
            reads.set(reads.get() + 1);
            PinKeys { aumid: None, exe: Some(e.trim_start_matches("x:").to_string()) }
        });
        let all: Vec<String> = (0..20).map(|i| format!("{i}.exe")).collect();
        let dock: Vec<String> = all.iter().map(|e| format!("x:{e}")).collect();
        let same = |a: &str, b: &str| known.same_app(a, b);
        assert_eq!(drop_unpinned(&dock, &all, &all, same), dock);
        assert_eq!(merge_new_pins(&dock, &all, &[], same), dock);
        assert_eq!(reads.get(), 40, "20 pins written two ways");
    }

    #[test]
    fn a_pin_unpinned_in_windows_comes_off_the_dock_too() {
        let same = |a: &str, b: &str| a.eq_ignore_ascii_case(b);
        // "b" was on Windows' taskbar and was unpinned there, from Start say.
        let kept = drop_unpinned(&list(&["a", "b", "c"]), &list(&["a"]), &list(&["a", "b"]), same);
        // "c" was only ever on the dock: it stays.
        assert_eq!(kept, list(&["a", "c"]));
    }

    #[test]
    fn written_differently_an_unpinned_app_still_comes_off() {
        let same = |a: &str, b: &str| a.trim_start_matches("x:").eq_ignore_ascii_case(b.trim_start_matches("x:"));
        let kept = drop_unpinned(&list(&["x:B", "a"]), &list(&["a"]), &list(&["a", "b"]), same);
        assert_eq!(kept, list(&["a"]));
    }
}
