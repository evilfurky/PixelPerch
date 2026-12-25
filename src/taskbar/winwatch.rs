//! Reads windows for the task list and watches them change: Windows'
//! shell hook (created, destroyed, activated, title changes, flashing) and
//! a cloak/uncloak event hook (virtual desktops, suspended apps). Nothing
//! polls.

use std::cell::Cell;

use windows::Win32::Foundation::{CloseHandle, ERROR_SUCCESS, HWND, LPARAM, PROPERTYKEY, RECT, WPARAM};
use windows::Win32::Storage::Packaging::Appx::GetApplicationUserModelId;
use windows::Win32::System::Threading::{OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION};
use windows::Win32::Graphics::Dwm::{DWMWA_CLOAKED, DwmGetWindowAttribute};
use windows::Win32::UI::Input::KeyboardAndMouse::{GetAsyncKeyState, VK_ESCAPE, VK_LBUTTON, VK_LWIN, VK_MENU, VK_TAB};
use windows::Win32::UI::Accessibility::{HWINEVENTHOOK, SetWinEventHook, UnhookWinEvent};
use windows::Win32::UI::Shell::PropertiesSystem::{IPropertyStore, SHGetPropertyStoreForWindow};
use windows::Win32::UI::WindowsAndMessaging::{
    ChangeWindowMessageFilterEx, DeregisterShellHookWindow, EVENT_OBJECT_CLOAKED, EVENT_OBJECT_UNCLOAKED, EnumWindows, FindWindowExW, GA_ROOT,
    GW_OWNER, GWL_EXSTYLE, GetAncestor, GetClassNameW, GetForegroundWindow, GetPropW, GetWindow, GetWindowLongPtrW,
    GetWindowTextLengthW, GetWindowTextW, GetWindowThreadProcessId, IsWindow, IsWindowVisible, MSGFLT_ALLOW, OBJID_WINDOW, PostMessageW,
    IsIconic, IsZoomed, RegisterShellHookWindow, RegisterWindowMessageW, SC_RESTORE, SC_TASKLIST, SW_MAXIMIZE, SW_MINIMIZE, SW_RESTORE, SetForegroundWindow, ShowWindow,
    GetWindowRect, SWP_NOACTIVATE, SWP_NOSIZE, SWP_NOZORDER, SetWindowPos, SwitchToThisWindow, WINEVENT_OUTOFCONTEXT, WINEVENT_SKIPOWNPROCESS, WM_CLOSE, WM_SYSCOMMAND, WS_EX_APPWINDOW, WS_EX_NOACTIVATE,
    WS_EX_TOOLWINDOW,
};
use windows::core::{BOOL, PWSTR, w};

use super::tasks::{TaskWindow, WinFacts, counts_as_task};
use crate::events::WM_APP_TASKS;
use crate::layout::RectI;
use crate::taskmgr::sys::exe_path;

/// `PKEY_AppUserModel_ID` (propkey.h), the app a window belongs to.
pub(super) const PKEY_APP_USER_MODEL_ID: PROPERTYKEY =
    PROPERTYKEY { fmtid: windows::core::GUID::from_u128(0x9f4c2855_9f79_4b39_a8d0_e1d42de1d5f3), pid: 5 };

thread_local! {
    /// The cloak hook and the window it reports to.
    static CLOAK_HOOK: Cell<isize> = const { Cell::new(0) };
    static TARGET: Cell<isize> = const { Cell::new(0) };
}

pub fn class_of(hwnd: HWND) -> String {
    let mut buf = [0u16; 256];
    let n = unsafe { GetClassNameW(hwnd, &mut buf) };
    String::from_utf16_lossy(&buf[..n.max(0) as usize])
}

pub fn facts(hwnd: HWND) -> WinFacts {
    unsafe {
        let mut cloaked = 0u32;
        let cloaked_ok = DwmGetWindowAttribute(hwnd, DWMWA_CLOAKED, (&mut cloaked as *mut u32).cast(), size_of::<u32>() as u32);
        let ex = GetWindowLongPtrW(hwnd, GWL_EXSTYLE) as u32;
        WinFacts {
            visible: IsWindowVisible(hwnd).as_bool(),
            cloaked: cloaked_ok.is_ok() && cloaked != 0,
            owned: GetWindow(hwnd, GW_OWNER).is_ok_and(|o| !o.is_invalid()),
            tool: ex & WS_EX_TOOLWINDOW.0 != 0,
            app_window: ex & WS_EX_APPWINDOW.0 != 0,
            no_activate: ex & WS_EX_NOACTIVATE.0 != 0,
            deleted: !GetPropW(hwnd, w!("ITaskList_Deleted")).is_invalid(),
            class: class_of(hwnd),
        }
    }
}

fn title_of(hwnd: HWND) -> String {
    unsafe {
        let n = GetWindowTextLengthW(hwnd);
        if n <= 0 {
            return String::new();
        }
        let mut buf = vec![0u16; n as usize + 1];
        let got = GetWindowTextW(hwnd, &mut buf);
        String::from_utf16_lossy(&buf[..got.max(0) as usize])
    }
}

fn aumid_of(hwnd: HWND) -> Option<String> {
    unsafe {
        let store: IPropertyStore = SHGetPropertyStoreForWindow(hwnd).ok()?;
        let v = store.GetValue(&PKEY_APP_USER_MODEL_ID).ok()?;
        Some(v.to_string()).filter(|s| !s.is_empty())
    }
}

/// The process behind a window and its program. A Store app's frame
/// belongs to ApplicationFrameHost; the app itself runs the frame's
/// CoreWindow child.
pub fn process_of(hwnd: HWND) -> (u32, String) {
    let mut pid = 0u32;
    unsafe { GetWindowThreadProcessId(hwnd, Some(&mut pid)) };
    let exe = exe_path(pid).unwrap_or_default();
    if exe.to_lowercase().ends_with("\\applicationframehost.exe")
        && let Ok(core) = unsafe { FindWindowExW(Some(hwnd), None, w!("Windows.UI.Core.CoreWindow"), None) }
    {
        let mut app_pid = 0u32;
        unsafe { GetWindowThreadProcessId(core, Some(&mut app_pid)) };
        if let Some(app) = exe_path(app_pid) {
            return (app_pid, app);
        }
    }
    (pid, exe)
}

/// A packaged (Store) process's app id; desktop programs have none.
fn process_aumid(pid: u32) -> Option<String> {
    unsafe {
        let h = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid).ok()?;
        let mut buf = [0u16; 256];
        let mut len = buf.len() as u32;
        let r = GetApplicationUserModelId(h, &mut len, Some(PWSTR(buf.as_mut_ptr())));
        let _ = CloseHandle(h);
        if r != ERROR_SUCCESS || len == 0 {
            return None;
        }
        // len counts the terminating null.
        Some(String::from_utf16_lossy(&buf[..(len as usize - 1).min(buf.len())]))
    }
}

/// Whether the window is one of this program's.
pub fn is_this_program(h: isize) -> bool {
    let mut pid = 0u32;
    unsafe { GetWindowThreadProcessId(HWND(h as *mut _), Some(&mut pid)) };
    pid == std::process::id()
}

/// This running PixelPerch process's app id, when packaged.
pub fn own_aumid() -> Option<String> {
    process_aumid(std::process::id())
}

pub fn describe(hwnd: HWND) -> Option<TaskWindow> {
    if hwnd.is_invalid() {
        return None;
    }
    let (pid, exe) = process_of(hwnd);
    let aumid = aumid_of(hwnd).or_else(|| process_aumid(pid));
    Some(TaskWindow { hwnd: hwnd.0 as isize, title: title_of(hwnd), aumid, exe })
}

/// The window as a task, or `None` when it shouldn't have a button.
pub fn task(hwnd: HWND) -> Option<TaskWindow> {
    counts_as_task(&facts(hwnd)).then(|| describe(hwnd)).flatten()
}

/// Every window that has a button right now, in Z order.
pub fn enum_tasks() -> Vec<TaskWindow> {
    unsafe extern "system" fn each(hwnd: HWND, lp: LPARAM) -> BOOL {
        // SAFETY: lp is the &mut Vec passed below, alive for the call.
        let out = unsafe { &mut *(lp.0 as *mut Vec<TaskWindow>) };
        out.extend(task(hwnd));
        BOOL(1)
    }
    let mut out: Vec<TaskWindow> = Vec::new();
    unsafe {
        let _ = EnumWindows(Some(each), LPARAM(&mut out as *mut Vec<TaskWindow> as isize));
    }
    out
}

/// The windows that have a button right now: cheaper than `enum_tasks`.
pub fn task_handles() -> Vec<isize> {
    unsafe extern "system" fn each(hwnd: HWND, lp: LPARAM) -> BOOL {
        // SAFETY: lp is the &mut Vec passed below, alive for the call.
        let out = unsafe { &mut *(lp.0 as *mut Vec<isize>) };
        if counts_as_task(&facts(hwnd)) {
            out.push(hwnd.0 as isize);
        }
        BOOL(1)
    }
    let mut out: Vec<isize> = Vec::new();
    unsafe {
        let _ = EnumWindows(Some(each), LPARAM(&mut out as *mut Vec<isize> as isize));
    }
    out
}

/// Whether the window is still there.
pub fn is_open(h: isize) -> bool {
    unsafe { IsWindow(Some(HWND(h as *mut _))).as_bool() }
}

/// Whether the window is minimised.
pub fn is_minimised(h: isize) -> bool {
    unsafe { IsIconic(HWND(h as *mut _)).as_bool() }
}

/// Where Windows puts minimised windows.
const PARKED_AT: i32 = -32000;

/// Whether a window is where the minimised ones are without being minimised:
/// Visual Studio can end up there maximised, out of every screen (#131).
fn is_parked(hwnd: HWND) -> bool {
    let mut r = RECT::default();
    unsafe { !IsIconic(hwnd).as_bool() && GetWindowRect(hwnd, &mut r).is_ok() && parked_at(r.left, r.top) }
}

fn parked_at(left: i32, top: i32) -> bool {
    left <= PARKED_AT && top <= PARKED_AT
}

/// How long after a click past Start or Search the app that was there before
/// may still be put in front again.
const GIVEN_BACK_MS: u64 = 2000;

thread_local! {
    /// The window last brought forward past Start or Search, and when.
    static PAST_PANEL: Cell<Option<(isize, u64)>> = const { Cell::new(None) };
}

/// Brings a window forward, restoring it if minimised or left off-screen. The dock just took
/// the user's click, so Windows lets us set the foreground.
pub fn activate(h: isize) {
    let past = shell_panel_in_front().is_some();
    bring_forward(h);
    PAST_PANEL.set(past.then(|| (h, crate::clipboard::panel::tick_ms())));
}

/// Window `front` has come to the front. As Start closes, Windows gives the
/// front back to the fullscreen app from before, over the app the user has
/// just chosen on the dock (#304): that one comes forward again, once.
pub fn on_front(front: isize) {
    let Some((wanted, at)) = PAST_PANEL.get() else { return };
    let hwnd = HWND(front as *mut _);
    // News of a window that isn't in front any more says nothing.
    if unsafe { GetForegroundWindow() } != hwnd {
        return;
    }
    let pid = |h: HWND| {
        let mut p = 0u32;
        unsafe { GetWindowThreadProcessId(h, Some(&mut p)) };
        p
    };
    let same_app = front == wanted || pid(hwnd) == pid(HWND(wanted as *mut _));
    let since = crate::clipboard::panel::tick_ms().saturating_sub(at);
    // With the taskbar tucked away a maximised window is as large as the
    // screen too, but it is no fullscreen app.
    let fullscreen = !unsafe { IsZoomed(hwnd) }.as_bool() && crate::monitors::fills_its_screen(hwnd);
    match given_back(since, same_app, fullscreen, user_is_pressing()) {
        GivenBack::Wait => {}
        GivenBack::Over => PAST_PANEL.set(None),
        GivenBack::Again => {
            PAST_PANEL.set(None);
            crate::log::debug("taskbar: the fullscreen app was given the front back; again");
            bring_forward(wanted);
        }
    }
}

#[derive(Debug, PartialEq)]
enum GivenBack {
    /// Not this window; one may still come.
    Wait,
    Over,
    Again,
}

fn given_back(since_ms: u64, same_app: bool, fills_screen: bool, pressing: bool) -> GivenBack {
    if since_ms > GIVEN_BACK_MS {
        return GivenBack::Over;
    }
    if same_app || !fills_screen {
        return GivenBack::Wait;
    }
    // A click or Alt+Tab: the user went back on their own.
    if pressing { GivenBack::Over } else { GivenBack::Again }
}

fn user_is_pressing() -> bool {
    [VK_LBUTTON, VK_MENU, VK_TAB].into_iter().any(|k| unsafe { GetAsyncKeyState(i32::from(k.0)) } < 0)
}

fn bring_forward(h: isize) {
    let hwnd = HWND(h as *mut _);
    unsafe {
        if IsIconic(hwnd).as_bool() {
            let _ = ShowWindow(hwnd, SW_RESTORE);
        }
        // A window can leave the minimised state but stay parked (#131).
        if is_parked(hwnd) {
            let maximised = IsZoomed(hwnd).as_bool();
            let _ = ShowWindow(hwnd, SW_RESTORE);
            if maximised {
                let _ = ShowWindow(hwnd, SW_MAXIMIZE);
            }
        }
        if SetForegroundWindow(hwnd).as_bool() {
            // ShowWindow does nothing to the windows of a program run as
            // administrator: it would be in front, and still minimised.
            if IsIconic(hwnd).as_bool() {
                SwitchToThisWindow(hwnd, true);
            }
            return;
        }
        // With Start or Search open Windows refuses to hand the foreground
        // over (nothing else gets past that), and SwitchToThisWindow then only
        // flashes the button. Closing the panel first lets the switch through.
        let Some(panel) = shell_panel_in_front() else {
            SwitchToThisWindow(hwnd, true);
            return;
        };
        let front = GetForegroundWindow();
        crate::controls::system::send_keys(&[VK_ESCAPE.0]);
        let closed = wait_until(|| GetForegroundWindow() != front);
        let done = SetForegroundWindow(hwnd).as_bool();
        crate::log::debug(&format!("taskbar: activate past {panel:?}; closed {closed}; done {done}"));
        if !done {
            SwitchToThisWindow(hwnd, true);
        }
    }
}

/// The same from a click on our window `from`, which stays until this is done.
/// A minimised window is restored from the foreground, and asked to do it
/// itself when it is minimised still (#285).
pub fn activate_from(from: HWND, h: isize) {
    if is_minimised(h) {
        unsafe {
            let _ = SetForegroundWindow(from);
        }
    }
    activate(h);
    if is_minimised(h) {
        unsafe {
            let _ = PostMessageW(Some(HWND(h as *mut _)), WM_SYSCOMMAND, WPARAM(SC_RESTORE as usize), LPARAM(0));
        }
    }
}

/// Start and Search, Windows' own panels that hold on to the foreground.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ShellPanel {
    Start,
    Search,
}

/// The panel a program path belongs to.
fn panel_of_exe(path: &str) -> Option<ShellPanel> {
    let name = path.rsplit(['\\', '/']).next()?.to_ascii_lowercase();
    match name.as_str() {
        "startmenuexperiencehost.exe" => Some(ShellPanel::Start),
        "searchhost.exe" => Some(ShellPanel::Search),
        _ => None,
    }
}

/// Start or Search, when one of them is the window in front.
pub fn shell_panel_in_front() -> Option<ShellPanel> {
    let front = unsafe { GetForegroundWindow() };
    if front.is_invalid() {
        return None;
    }
    let mut pid = 0u32;
    unsafe { GetWindowThreadProcessId(front, Some(&mut pid)) };
    panel_of_exe(&exe_path(pid)?)
}

/// Opens Windows' Search straight away, as Windows' own button does. Placed
/// for Windows' hidden taskbar it would cover the dock; the dock moves it
/// clear when it comes to the front (`lift_search`).
pub fn open_search() {
    crate::controls::system::send_keys(&[VK_LWIN.0, u16::from(b'S')]);
}

pub fn search_is_open() -> bool {
    shell_panel_in_front() == Some(ShellPanel::Search)
}

/// Closes Search, if the press on its button hasn't already (#132). Escape
/// goes to it alone: nothing else is in front.
pub fn close_search() {
    if search_is_open() {
        crate::controls::system::send_keys(&[VK_ESCAPE.0]);
    }
}

pub fn start_is_open() -> bool {
    shell_panel_in_front() == Some(ShellPanel::Start)
}

/// Closes Start, if the press on its button hasn't already.
pub fn close_start() {
    if start_is_open() {
        crate::controls::system::send_keys(&[VK_ESCAPE.0]);
    }
}

/// Opens Windows' Start menu via Explorer's taskbar window so the dock
/// never steals foreground from the active app and elevated or fullscreen
/// windows cannot drop or swallow a synthetic Win key.
pub fn open_start() {
    if let Some(tray) = super::explorer::explorer_main_tray() {
        unsafe {
            let _ = PostMessageW(Some(tray), WM_SYSCOMMAND, WPARAM(SC_TASKLIST as usize), LPARAM(0));
        }
    } else {
        crate::controls::system::send_keys(&[VK_LWIN.0]);
    }
}

/// Moves Search, when it is in front, to `spot` (its new top-left, physical
/// px). Windows keeps it there the next times it opens.
pub fn move_search(spot: impl FnOnce(RectI) -> Option<(i32, i32)>) {
    if shell_panel_in_front() != Some(ShellPanel::Search) {
        return;
    }
    unsafe {
        let front = GetForegroundWindow();
        let mut r = RECT::default();
        if GetWindowRect(front, &mut r).is_err() {
            return;
        }
        let Some((x, y)) = spot(RectI { left: r.left, top: r.top, right: r.right, bottom: r.bottom }) else { return };
        if let Err(e) = SetWindowPos(front, None, x, y, 0, 0, SWP_NOSIZE | SWP_NOZORDER | SWP_NOACTIVATE) {
            crate::log::debug(&format!("taskbar: search stays where it is: {e}"));
        }
    }
}

/// Polls `done` for a short while; true once it holds.
fn wait_until(mut done: impl FnMut() -> bool) -> bool {
    const STEP: std::time::Duration = std::time::Duration::from_millis(15);
    const TRIES: u32 = 40;
    for _ in 0..TRIES {
        if done() {
            return true;
        }
        std::thread::sleep(STEP);
    }
    done()
}

pub fn minimize(h: isize) {
    unsafe {
        let _ = ShowWindow(HWND(h as *mut _), SW_MINIMIZE);
    }
}

/// Use the caption button's command. A custom frame can handle it before
/// DefWindowProc translates it to WM_CLOSE. Never terminate the process.
pub fn request_close(h: isize) -> windows::core::Result<()> {
    use windows::Win32::UI::WindowsAndMessaging::{SC_CLOSE, WM_SYSCOMMAND};
    let hwnd = HWND(h as *mut _);
    if hwnd.is_invalid() { return Err(windows::core::Error::from_hresult(windows::Win32::Foundation::E_INVALIDARG)); }
    unsafe {
        PostMessageW(Some(hwnd), WM_SYSCOMMAND, WPARAM(SC_CLOSE as usize), LPARAM(0))
            .or_else(|_| PostMessageW(Some(hwnd), WM_CLOSE, WPARAM(0), LPARAM(0)))
    }
}

/// Asks a window to close, as its own close button would.
pub fn close(h: isize) {
    unsafe {
        let _ = PostMessageW(Some(HWND(h as *mut _)), WM_CLOSE, WPARAM(0), LPARAM(0));
    }
}

/// The foreground window, as a raw handle.
pub fn foreground() -> Option<isize> {
    let h = unsafe { GetForegroundWindow() };
    (!h.is_invalid()).then_some(h.0 as isize)
}

unsafe extern "system" fn on_cloak(_hook: HWINEVENTHOOK, _event: u32, hwnd: HWND, id_object: i32, id_child: i32, _thread: u32, _time: u32) {
    // Top-level windows only.
    if id_object != OBJID_WINDOW.0 || id_child != 0 || hwnd.is_invalid() || unsafe { GetAncestor(hwnd, GA_ROOT) } != hwnd {
        return;
    }
    let target = TARGET.get();
    if target != 0 {
        unsafe {
            let _ = PostMessageW(Some(HWND(target as *mut _)), WM_APP_TASKS, WPARAM(hwnd.0 as usize), LPARAM(0));
        }
    }
}

/// Starts watching windows for `hwnd`: shell hook messages, and
/// `WM_APP_TASKS` (wParam = the window) when a window is cloaked or
/// uncloaked. Returns the shell hook's message id.
pub fn start(hwnd: HWND) -> u32 {
    TARGET.set(hwnd.0 as isize);
    unsafe {
        let _ = RegisterShellHookWindow(hwnd);
        if CLOAK_HOOK.get() == 0 {
            let h = SetWinEventHook(
                EVENT_OBJECT_CLOAKED,
                EVENT_OBJECT_UNCLOAKED,
                None,
                Some(on_cloak),
                0,
                0,
                WINEVENT_OUTOFCONTEXT | WINEVENT_SKIPOWNPROCESS,
            );
            CLOAK_HOOK.set(h.0 as isize);
        }
        let msg = RegisterWindowMessageW(w!("SHELLHOOK"));
        if msg != 0 {
            // Let elevated windows (UAC, programs run as administrator) post shell
            // hook messages past UIPI.
            let _ = ChangeWindowMessageFilterEx(hwnd, msg, MSGFLT_ALLOW, None);
        }
        msg
    }
}

pub fn stop(hwnd: HWND) {
    unsafe {
        let _ = DeregisterShellHookWindow(hwnd);
        let h = CLOAK_HOOK.replace(0);
        if h != 0 {
            let _ = UnhookWinEvent(HWINEVENTHOOK(h as *mut _));
        }
    }
    TARGET.set(0);
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::taskbar::tasks::TaskList;

    #[test]
    fn a_fullscreen_app_given_the_front_back_makes_way_once() {
        // The game comes back by itself, a second after the click.
        assert_eq!(given_back(1000, false, true, false), GivenBack::Again);
        // The chosen app itself, its other windows, or a small window.
        assert_eq!(given_back(100, true, true, false), GivenBack::Wait);
        assert_eq!(given_back(100, false, false, false), GivenBack::Wait);
        // The user clicked the game or pressed Alt+Tab; or it is long ago.
        assert_eq!(given_back(1000, false, true, true), GivenBack::Over);
        assert_eq!(given_back(GIVEN_BACK_MS + 1, false, true, false), GivenBack::Over);
    }

    #[test]
    fn only_a_window_where_minimised_ones_go_is_parked() {
        assert!(parked_at(-32000, -32000));
        // Maximised on this screen, and on ones left of and above it.
        assert!(!parked_at(-8, -8) && !parked_at(-1928, -56) && !parked_at(-32000, 0));
    }

    /// A maximised window of ours put off-screen comes back maximised.
    #[test]
    #[ignore = "opens a window for a moment"]
    fn live_a_parked_window_comes_back() {
        use windows::Win32::UI::WindowsAndMessaging::{CreateWindowExW, DestroyWindow, WINDOW_EX_STYLE, WS_MAXIMIZE, WS_OVERLAPPEDWINDOW, WS_VISIBLE};
        unsafe {
            let h = CreateWindowExW(WINDOW_EX_STYLE(0), w!("STATIC"), w!("PixelPerch test"), WS_OVERLAPPEDWINDOW | WS_VISIBLE | WS_MAXIMIZE, 100, 100, 400, 300, None, None, None, None).unwrap();
            let _ = ShowWindow(h, SW_MAXIMIZE);
            let _ = SetWindowPos(h, None, PARKED_AT, PARKED_AT, 160, 28, SWP_NOZORDER | SWP_NOACTIVATE);
            assert!(is_parked(h) && IsZoomed(h).as_bool(), "set up as reported");
            activate(h.0 as isize);
            let (parked, zoomed) = (is_parked(h), IsZoomed(h).as_bool());
            let _ = DestroyWindow(h);
            assert!(!parked && zoomed, "parked {parked}, maximised {zoomed}");
        }
    }

    #[test]
    #[ignore = "opens a window for a moment"]
    fn live_one_click_recovers_a_window_parked_during_restore() {
        use windows::Win32::Foundation::LRESULT;
        use windows::Win32::UI::Shell::{DefSubclassProc, RemoveWindowSubclass, SetWindowSubclass};
        use windows::Win32::UI::WindowsAndMessaging::{CreateWindowExW, DestroyWindow, SIZE_MAXIMIZED, WINDOW_EX_STYLE, WM_SIZE, WS_OVERLAPPEDWINDOW};

        thread_local! { static PARKED: Cell<bool> = const { Cell::new(false) }; }

        // Reproduce #131 on the first restore, leaving the next one free to work.
        unsafe extern "system" fn park_once(h: HWND, msg: u32, wp: WPARAM, lp: LPARAM, id: usize, _: usize) -> LRESULT {
            unsafe {
                if msg == WM_SIZE && wp.0 == SIZE_MAXIMIZED as usize && RemoveWindowSubclass(h, Some(park_once), id).as_bool() {
                    let _ = SetWindowPos(h, None, PARKED_AT, PARKED_AT, 160, 28, SWP_NOZORDER | SWP_NOACTIVATE);
                    PARKED.set(is_parked(h) && IsZoomed(h).as_bool());
                }
                DefSubclassProc(h, msg, wp, lp)
            }
        }

        unsafe {
            let h = CreateWindowExW(WINDOW_EX_STYLE(0), w!("STATIC"), w!("PixelPerch test"), WS_OVERLAPPEDWINDOW, 100, 100, 400, 300, None, None, None, None).unwrap();
            let _ = ShowWindow(h, SW_MAXIMIZE);
            let _ = ShowWindow(h, SW_MINIMIZE);
            assert!(IsIconic(h).as_bool());
            assert!(SetWindowSubclass(h, Some(park_once), 1, 0).as_bool());
            activate(h.0 as isize);
            let recovered = !is_parked(h) && IsZoomed(h).as_bool();
            let _ = DestroyWindow(h);
            assert!(PARKED.get(), "the first restore must leave the window parked");
            assert!(recovered, "one activation should bring it back maximised");
        }
    }

    /// Live check on this PC (run with --ignored): counts only, never titles
    /// or program names.
    #[test]
    #[ignore]
    fn live_windows_group_into_buttons() {
        let all = enum_tasks();
        let mut t = TaskList::new();
        for w in all.clone() {
            t.upsert(w);
        }
        let with_id = all.iter().filter(|w| w.aumid.is_some()).count();
        let with_exe = all.iter().filter(|w| !w.exe.is_empty()).count();
        println!("windows {} (app id {with_id}, program {with_exe}), buttons {}", all.len(), t.groups().len());
        assert!(!all.is_empty());

        // Windows' own packaged shell processes always run: their windows
        // must report an app id through the process lookup.
        unsafe extern "system" fn each(hwnd: HWND, lp: LPARAM) -> BOOL {
            // SAFETY: lp is the &mut usize passed below, alive for the call.
            let n = unsafe { &mut *(lp.0 as *mut usize) };
            let mut pid = 0u32;
            unsafe { GetWindowThreadProcessId(hwnd, Some(&mut pid)) };
            if process_aumid(pid).is_some() {
                *n += 1;
            }
            BOOL(1)
        }
        let mut packaged = 0usize;
        unsafe {
            let _ = EnumWindows(Some(each), LPARAM(&mut packaged as *mut usize as isize));
        }
        println!("top-level windows of packaged apps: {packaged}");
        assert!(packaged > 0);
    }

    #[test]
    fn a_process_that_cannot_be_opened_has_no_app_id() {
        // PixelPerch itself has a package identity on the owner's PC (for
        // notifications), so only processes that can't be opened are
        // certain to have none.
        assert_eq!(process_aumid(0), None);
        assert_eq!(process_aumid(u32::MAX), None);
    }

    #[test]
    fn start_and_search_are_told_apart_by_their_program() {
        assert_eq!(panel_of_exe(r"C:\Windows\SystemApps\Microsoft.Windows.StartMenuExperienceHost_cw5n1h2txyewy\StartMenuExperienceHost.exe"), Some(ShellPanel::Start));
        assert_eq!(panel_of_exe(r"C:\Windows\SystemApps\MicrosoftWindows.Client.CBS_cw5n1h2txyewy\SearchHost.exe"), Some(ShellPanel::Search));
        assert_eq!(panel_of_exe(r"C:\Windows\explorer.exe"), None);
    }

}
