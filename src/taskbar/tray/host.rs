//! Our `Shell_TrayWnd`: receives the icons apps add and passes every
//! message on to Windows' taskbar.
//!
//! Apps send their icons to the first window of that class. Ours is made
//! topmost so it comes first. It runs on its own thread, so a slow app or a
//! busy Explorer never holds up the bar.

use std::cell::RefCell;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, mpsc};
use std::thread::JoinHandle;
use std::time::Duration;

use windows::Win32::Foundation::{ERROR_CLASS_ALREADY_EXISTS, GetLastError, HWND, LPARAM, LRESULT, WPARAM};
use windows::Win32::System::DataExchange::COPYDATASTRUCT;
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::WindowsAndMessaging::{
    CopyIcon, CreateWindowExW, DefWindowProcW, DestroyIcon, DestroyWindow, DispatchMessageW, FindWindowW, GetMessageW,
    GetPropW, GetWindowThreadProcessId, HICON, HWND_TOPMOST, InSendMessage, IsWindow, MSG, PostMessageW, PostQuitMessage, RegisterClassExW, RemovePropW,
    SMTO_ABORTIFHUNG, SWP_NOACTIVATE, SWP_NOMOVE, SWP_NOSIZE, SWP_NOZORDER, SendMessageTimeoutW, SetPropW, SetWindowPos, TranslateMessage,
    WINDOW_EX_STYLE, WM_CLOSE, WM_COMMAND, WM_COPYDATA, WM_DESTROY, WM_USER, WNDCLASSEXW, WNDPROC, WS_CHILD, WS_EX_TOOLWINDOW,
    WS_EX_TOPMOST, WS_POPUP,
};
use windows::core::{PCWSTR, w};

use super::parse::{NIF_ICON, NIM_ADD, NIM_MODIFY, TrayId, TrayMsg, parse_icon_query, parse_tray};
use super::store::{TrayIcon, TrayStore};
use super::held::{self, Finder, Whose};
use super::wide_handle;
use crate::events::{AppEvent, EventSender};
use crate::layout::RectI;
use crate::log;
use crate::taskbar::explorer;

/// An icon's picture: our own copy, destroyed with the last reference.
#[derive(Debug)]
pub struct OwnedIcon(isize);

impl OwnedIcon {
    /// Takes over `h`, which must be ours to destroy.
    pub fn new(h: HICON) -> OwnedIcon {
        OwnedIcon(h.0 as isize)
    }

    pub fn handle(&self) -> HICON {
        HICON(self.0 as *mut _)
    }
}

impl Drop for OwnedIcon {
    fn drop(&mut self) {
        unsafe {
            let _ = DestroyIcon(self.handle());
        }
    }
}

/// An icon as the bar sees it.
pub type Icon = TrayIcon<Arc<OwnedIcon>>;

/// What the tray thread and the bar share.
struct Shared {
    store: Mutex<TrayStore<Arc<OwnedIcon>>>,
    /// Where each shown icon is on screen, for apps that ask.
    rects: Mutex<Vec<(TrayId, RectI)>>,
    /// Set by `stop`; any other `WM_CLOSE` is not ours to act on.
    stopping: AtomicBool,
    tx: EventSender,
}

thread_local! {
    /// The tray thread's view of `Shared` (its window procedure has no
    /// other way in).
    static SHARED: RefCell<Option<Arc<Shared>>> = const { RefCell::new(None) };
}

/// Running apps get this long to add their icons again before the rest are
/// taken from Windows' taskbar, and then to answer when asked again. Several
/// times: at sign-in everything starts at once, and slowly.
const ADOPT_AFTER: [Duration; 4] = [Duration::from_secs(3), Duration::from_secs(5), Duration::from_secs(15), Duration::from_secs(40)];
/// After that, how often the icons only Windows' taskbar is told about are
/// checked: Explorer adds and removes its own (Bluetooth's) without us.
const FOLLOW_EVERY: Duration = Duration::from_secs(5);
/// Every how many of those looks other apps' icons are looked for too: they
/// tell us themselves, so one only Explorer knows is rare, and slow to find.
const EVERYONE: u32 = 6;
/// How long Windows' taskbar gets to answer a passed-on message.
const FORWARD_MS: u32 = 2000;
/// `COPYDATASTRUCT::dwData` of an icon message.
const DATA_ICON: usize = 1;
/// `COPYDATASTRUCT::dwData` of "where is my icon?".
pub(super) const DATA_ICON_RECT: usize = 3;
/// What "where is my icon?" asks: its top-left corner, or its size.
const QUERY_POS: u32 = 1;
pub(super) const QUERY_SIZE: u32 = 2;
/// Registered messages (broadcasts such as TaskbarCreated) start here.
pub(super) const FIRST_REGISTERED: u32 = 0xC000;

/// The running receiver. Dropping it (or `stop`) takes the window down.
pub struct TrayHost {
    hwnd: isize,
    shared: Arc<Shared>,
    thread: Option<JoinHandle<()>>,
}

impl TrayHost {
    /// Starts the tray thread and its window; returns once apps can reach it.
    pub fn start(tx: EventSender) -> Result<TrayHost, String> {
        let shared = Arc::new(Shared {
            store: Mutex::new(TrayStore::default()),
            rects: Mutex::new(Vec::new()),
            stopping: AtomicBool::new(false),
            tx,
        });
        let (ready_tx, ready_rx) = mpsc::channel::<Result<isize, String>>();
        let theirs = shared.clone();
        let thread = std::thread::Builder::new()
            .name("tray".into())
            .spawn(move || run(theirs, ready_tx))
            .map_err(|e| format!("tray thread: {e}"))?;
        match ready_rx.recv() {
            Ok(Ok(hwnd)) => Ok(TrayHost { hwnd, shared, thread: Some(thread) }),
            Ok(Err(e)) => {
                let _ = thread.join();
                Err(e)
            }
            Err(_) => {
                let _ = thread.join();
                Err("tray thread ended before it was ready".into())
            }
        }
    }

    /// Takes the window down and ends the thread.
    pub fn stop(self) {
        drop(self);
    }

    pub fn hwnd(&self) -> HWND {
        HWND(self.hwnd as *mut _)
    }

    /// Once running apps have had time to add their icons again, takes the
    /// ones only Windows' taskbar has (see `held`), and asks their apps where
    /// the clicks go.
    pub fn adopt_missing_later(&self) {
        let (shared, hwnd) = (self.shared.clone(), self.hwnd);
        let spawned = std::thread::Builder::new().name("tray-held".into()).spawn(move || {
            let mut finder = Finder::default();
            for wait in ADOPT_AFTER {
                std::thread::sleep(wait);
                if shared.stopping.load(Ordering::SeqCst) {
                    return;
                }
                adopt_missing(&shared, &mut finder);
                ask_silent(&shared, HWND(hwnd as *mut _));
            }
            for look in 1u32.. {
                std::thread::sleep(FOLLOW_EVERY);
                if shared.stopping.load(Ordering::SeqCst) {
                    return;
                }
                follow_explorer(&shared, HWND(hwnd as *mut _), &mut finder, whose_turn(look));
            }
        });
        if let Err(e) = spawned {
            log::debug(&format!("tray: held icons skipped: {e}"));
        }
    }

    /// Asks the apps of icons that can't be clicked yet once more.
    pub fn ask_silent(&self) {
        ask_silent(&self.shared, self.hwnd());
    }

    /// Whether clicks on this icon have nowhere to go: it was taken from
    /// Windows' taskbar and its app hasn't answered.
    pub fn is_silent(&self, id: TrayId) -> bool {
        lock(&self.shared.store).silent().contains(&id)
    }

    /// Every icon, in the order apps added them.
    pub fn snapshot(&self) -> Vec<Icon> {
        lock(&self.shared.store).icons().to_vec()
    }

    /// Where the icons are on screen now (only those shown).
    pub fn set_rects(&self, rects: Vec<(TrayId, RectI)>) {
        *lock(&self.shared.rects) = rects;
    }

    /// Our window takes the bar's place (apps read it to find the taskbar);
    /// it is never shown.
    pub fn set_frame(&self, r: RectI) {
        unsafe {
            let _ = SetWindowPos(self.hwnd(), None, r.left, r.top, r.width(), r.height(), SWP_NOZORDER | SWP_NOACTIVATE);
        }
    }

    /// Puts ours back in front if Windows' taskbar came above it; whether it
    /// had to.
    pub fn ensure_first(&self) -> bool {
        link_band(self.hwnd());
        come_first(self.hwnd())
    }

    /// Drops the icons of a window that is gone; whether there were any.
    pub fn remove_window(&self, hwnd: u32) -> bool {
        lock(&self.shared.store).remove_window(hwnd)
    }

    /// Drops the icons of apps that ended without saying so (Windows'
    /// own taskbar waits for the pointer to find them); whether any went.
    pub fn remove_dead(&self) -> bool {
        lock(&self.shared.store).remove_dead(|h| unsafe { IsWindow(Some(HWND(wide_handle(h) as *mut _))) }.as_bool())
    }
}

impl Drop for TrayHost {
    fn drop(&mut self) {
        self.shared.stopping.store(true, Ordering::SeqCst);
        unsafe {
            let _ = PostMessageW(Some(self.hwnd()), WM_CLOSE, WPARAM(0), LPARAM(0));
        }
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
    }
}

/// A lock that survives a panic elsewhere (the data stays usable).
fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

fn come_first(hwnd: HWND) -> bool {
    let first = unsafe { FindWindowW(w!("Shell_TrayWnd"), PCWSTR::null()) }.ok();
    let behind = first != Some(hwnd);
    if behind {
        bring_to_front(hwnd);
    }
    behind
}

fn bring_to_front(hwnd: HWND) {
    unsafe {
        let _ = SetWindowPos(hwnd, Some(HWND_TOPMOST), 0, 0, 0, 0, SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE);
    }
}

/// Where Windows looks for the part of the taskbar that holds the buttons.
const BAND: PCWSTR = w!("TaskbandHWND");

/// Apps take their windows off the taskbar and put them back through the
/// first `Shell_TrayWnd`. Ours leads them on to Windows' taskbar: without it
/// every such call fails, and a window once taken off never comes back.
fn link_band(hwnd: HWND) {
    let Some(theirs) = explorer::explorer_main_tray() else { return };
    unsafe {
        let band = GetPropW(theirs, BAND);
        if !band.is_invalid()
            && GetPropW(hwnd, BAND) != band
            && let Err(e) = SetPropW(hwnd, BAND, Some(band))
        {
            log::debug(&format!("tray: the taskbar's buttons can't be linked: {e}"));
        }
    }
}

/// The answers go to the first `Shell_TrayWnd`, so ours is put there first.
fn ask_silent(shared: &Shared, hwnd: HWND) {
    let owners: Vec<u32> = {
        let store = lock(&shared.store);
        let silent = store.silent();
        store.icons().iter().filter(|i| silent.contains(&i.id)).map(|i| i.hwnd).collect()
    };
    if !owners.is_empty() {
        log::debug(&format!("tray: asking about {} icon(s) that can't be clicked", owners.len()));
        come_first(hwnd);
        held::ask_again(&owners);
    }
}

/// Drops the taken icons Explorer let go of and takes any new ones.
fn follow_explorer(shared: &Shared, hwnd: HWND, finder: &mut Finder, whose: Whose) {
    let Some(explorer) = explorer::explorer_main_tray() else { return };
    // Asked outside the lock: Explorer may be slow.
    let adopted = lock(&shared.store).adopted();
    let gone: Vec<TrayId> = adopted.into_iter().filter(|&(_, hwnd, uid)| held::still_holds(explorer, hwnd, uid) == Some(false)).map(|(id, ..)| id).collect();
    if !gone.is_empty() && lock(&shared.store).drop_adopted(&gone) {
        log::debug(&format!("tray: {} icon(s) Windows' taskbar let go of", gone.len()));
        shared.tx.send(AppEvent::TrayChanged);
    }
    if adopt_from(shared, explorer, finder, whose) > 0 {
        ask_silent(shared, hwnd);
    }
}

/// Whose icons a look for new ones is about.
fn whose_turn(look: u32) -> Whose {
    if look.is_multiple_of(EVERYONE) { Whose::Everyone } else { Whose::Explorer }
}

fn adopt_missing(shared: &Shared, finder: &mut Finder) {
    if let Some(tray) = explorer::explorer_main_tray() {
        adopt_from(shared, tray, finder, Whose::Everyone);
    }
}

/// Takes the icons only Explorer holds; how many.
fn adopt_from(shared: &Shared, explorer: HWND, finder: &mut Finder, whose: Whose) -> usize {
    // Not under the lock: Explorer may be slow, and apps may be adding.
    let known: Vec<TrayId> = lock(&shared.store).icons().iter().map(|i| i.id).collect();
    let found = finder.missing(explorer, &known, whose);
    let added = found.into_iter().filter(|i| lock(&shared.store).adopt(i.clone())).count();
    if added > 0 {
        log::debug(&format!("tray: {added} icon(s) taken from Windows' taskbar"));
        shared.tx.send(AppEvent::TrayChanged);
    }
    added
}

/// The tray thread: our windows, then their messages until `stop`.
fn run(shared: Arc<Shared>, ready: mpsc::Sender<Result<isize, String>>) {
    SHARED.with_borrow_mut(|s| *s = Some(shared));
    let hwnd = match create_windows() {
        Ok(h) => h,
        Err(e) => {
            let _ = ready.send(Err(e));
            return;
        }
    };
    link_band(hwnd);
    bring_to_front(hwnd);
    let _ = ready.send(Ok(hwnd.0 as isize));
    let mut msg = MSG::default();
    unsafe {
        while GetMessageW(&mut msg, None, 0, 0).0 > 0 {
            let _ = TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }
    }
    SHARED.with_borrow_mut(|s| *s = None);
}

fn register(class: PCWSTR, proc: WNDPROC) -> Result<(), String> {
    let instance = unsafe { GetModuleHandleW(None) }.map_err(|e| e.to_string())?;
    let wc = WNDCLASSEXW {
        cbSize: size_of::<WNDCLASSEXW>() as u32,
        lpfnWndProc: proc,
        hInstance: instance.into(),
        lpszClassName: class,
        ..Default::default()
    };
    // A second start in the same run finds the class already there.
    if unsafe { RegisterClassExW(&wc) } == 0 {
        let e = unsafe { GetLastError() };
        if e != ERROR_CLASS_ALREADY_EXISTS {
            return Err(format!("tray class: {e:?}"));
        }
    }
    Ok(())
}

/// `Shell_TrayWnd` (a never-shown topmost tool window) and the
/// `TrayNotifyWnd` child some apps look for inside it.
fn create_windows() -> Result<HWND, String> {
    register(w!("Shell_TrayWnd"), Some(tray_proc))?;
    register(w!("TrayNotifyWnd"), Some(plain_proc))?;
    let instance = unsafe { GetModuleHandleW(None) }.map_err(|e| e.to_string())?;
    let ex = WS_EX_TOOLWINDOW | WS_EX_TOPMOST;
    let hwnd = unsafe { CreateWindowExW(ex, w!("Shell_TrayWnd"), w!(""), WS_POPUP, 0, 0, 0, 0, None, None, Some(instance.into()), None) }
        .map_err(|e| format!("tray window: {e}"))?;
    let child = unsafe {
        CreateWindowExW(WINDOW_EX_STYLE(0), w!("TrayNotifyWnd"), w!(""), WS_CHILD, 0, 0, 0, 0, Some(hwnd), None, Some(instance.into()), None)
    };
    if let Err(e) = child {
        log::debug(&format!("tray: TrayNotifyWnd failed: {e}"));
    }
    Ok(hwnd)
}

unsafe extern "system" fn plain_proc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    unsafe { DefWindowProcW(hwnd, msg, wp, lp) }
}

unsafe extern "system" fn tray_proc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    match msg {
        WM_COPYDATA => on_copydata(wp, lp),
        WM_CLOSE => {
            if SHARED.with_borrow(|s| s.as_ref().is_some_and(|s| s.stopping.load(Ordering::SeqCst))) {
                unsafe {
                    let _ = DestroyWindow(hwnd);
                }
            }
            LRESULT(0)
        }
        WM_DESTROY => {
            unsafe {
                let _ = RemovePropW(hwnd, BAND);
                PostQuitMessage(0);
            }
            LRESULT(0)
        }
        // Explorer's own messages. Registered ones are broadcasts, which
        // reach Explorer by themselves.
        m if m == WM_COMMAND || (WM_USER..FIRST_REGISTERED).contains(&m) => {
            if unsafe { InSendMessage() }.as_bool() {
                forward(m, wp, lp)
            } else {
                post_on(m, wp, lp);
                LRESULT(0)
            }
        }
        _ => unsafe { DefWindowProcW(hwnd, msg, wp, lp) },
    }
}

fn on_copydata(wp: WPARAM, lp: LPARAM) -> LRESULT {
    if lp.0 == 0 {
        return LRESULT(0);
    }
    // SAFETY: WM_COPYDATA's lParam is a COPYDATASTRUCT for the whole call.
    let cds = unsafe { &*(lp.0 as *const COPYDATASTRUCT) };
    let bytes: &[u8] = if cds.lpData.is_null() || cds.cbData == 0 {
        &[]
    } else {
        // SAFETY: lpData holds cbData bytes for the whole call.
        unsafe { std::slice::from_raw_parts(cds.lpData as *const u8, cds.cbData as usize) }
    };
    match cds.dwData {
        DATA_ICON => match parse_tray(bytes) {
            Some(m) => on_icon(&m, wp, lp),
            None => forward(WM_COPYDATA, wp, lp),
        },
        DATA_ICON_RECT => {
            let Some((what, id)) = parse_icon_query(bytes) else { return LRESULT(0) };
            let rect = SHARED.with_borrow(|s| s.as_ref().and_then(|s| lock(&s.rects).iter().find(|(i, _)| *i == id).map(|(_, r)| *r)));
            LRESULT(rect_answer(what, rect))
        }
        // App bars and anything else are Windows' taskbar's business.
        _ => forward(WM_COPYDATA, wp, lp),
    }
}

/// One `Shell_NotifyIcon` call: kept for our bar, then passed on so
/// Windows' taskbar keeps the same icons.
fn on_icon(m: &TrayMsg, wp: WPARAM, lp: LPARAM) -> LRESULT {
    let icon = if m.flags & NIF_ICON != 0 && m.icon != 0 { copy_icon(m.icon) } else { None };
    let m = &with_usable_picture(m, icon.is_some());
    let exe = if m.op == NIM_ADD { exe_of(m.hwnd) } else { String::new() };
    let Some((mut accepted, mut changed)) = SHARED.with_borrow(|s| s.as_ref().map(|s| lock(&s.store).apply(m, icon.clone(), &exe))) else {
        return forward(WM_COPYDATA, wp, lp);
    };
    let answer = forward(WM_COPYDATA, wp, lp);
    if !accepted && m.op == NIM_MODIFY && answer.0 != 0 {
        let exe = exe_of(m.hwnd);
        let taken = SHARED.with_borrow(|s| s.as_ref().is_some_and(|s| lock(&s.store).take_missed(m, icon, &exe)));
        (accepted, changed) = (true, taken);
    }
    if changed {
        SHARED.with_borrow(|s| s.iter().for_each(|s| s.tx.send(AppEvent::TrayChanged)));
    }
    LRESULT(accepted as isize)
}

/// `m` without its new picture when that couldn't be copied: the icon then
/// keeps the one it has, rather than going blank.
fn with_usable_picture(m: &TrayMsg, copied: bool) -> TrayMsg {
    let failed = m.flags & NIF_ICON != 0 && m.icon != 0 && !copied;
    TrayMsg { flags: if failed { m.flags & !NIF_ICON } else { m.flags }, ..m.clone() }
}

fn copy_icon(v: u32) -> Option<Arc<OwnedIcon>> {
    let copy = unsafe { CopyIcon(HICON(wide_handle(v) as *mut _)) }.ok()?;
    Some(Arc::new(OwnedIcon(copy.0 as isize)))
}

/// The program of the window an icon belongs to.
fn exe_of(hwnd: u32) -> String {
    let mut pid = 0u32;
    unsafe { GetWindowThreadProcessId(HWND(wide_handle(hwnd) as *mut _), Some(&mut pid)) };
    if pid == 0 {
        return String::new();
    }
    crate::taskmgr::sys::exe_path(pid).unwrap_or_default()
}

/// Sends a message on to Windows' taskbar and returns its answer (0 when
/// Explorer isn't there or doesn't answer in time).
fn forward(msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    let Some(tray) = explorer::explorer_main_tray() else { return LRESULT(0) };
    let mut result = 0usize;
    let ok = unsafe { SendMessageTimeoutW(tray, msg, wp, lp, SMTO_ABORTIFHUNG, FORWARD_MS, Some(&mut result)) };
    if ok.0 == 0 { LRESULT(0) } else { LRESULT(result as isize) }
}

/// Posts a message on to Windows' taskbar (it was posted to us).
fn post_on(msg: u32, wp: WPARAM, lp: LPARAM) {
    if let Some(tray) = explorer::explorer_main_tray() {
        unsafe {
            let _ = PostMessageW(Some(tray), msg, wp, lp);
        }
    }
}

/// The answer to "where is my icon?": its corner or its size packed as two
/// 16-bit halves, 0 when we don't show it.
pub fn rect_answer(what: u32, rect: Option<RectI>) -> isize {
    let pack = |lo: i32, hi: i32| ((lo as u16 as u32) | ((hi as u16 as u32) << 16)) as isize;
    match (what, rect) {
        (QUERY_POS, Some(r)) => pack(r.left, r.top),
        (QUERY_SIZE, Some(r)) => pack(r.width(), r.height()),
        _ => 0,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn explorers_own_icons_are_looked_for_each_time_the_rest_twice_a_minute() {
        let turns: Vec<Whose> = (1..=12).map(whose_turn).collect();
        assert_eq!(turns.iter().filter(|t| **t == Whose::Everyone).count(), 2);
        assert_eq!((turns[0], turns[5], turns[11]), (Whose::Explorer, Whose::Everyone, Whose::Everyone));
        assert_eq!(FOLLOW_EVERY * EVERYONE, Duration::from_secs(30));
    }

    #[test]
    fn a_picture_that_cannot_be_copied_leaves_the_old_one() {
        let m = TrayMsg { flags: NIF_ICON | 4, icon: 9, ..TrayMsg::default() };
        assert_eq!(with_usable_picture(&m, true), m);
        assert_eq!(with_usable_picture(&m, false).flags, 4);
        // An app may take its picture away on purpose.
        let none = TrayMsg { icon: 0, ..m };
        assert_eq!(with_usable_picture(&none, false), none);
    }

    #[test]
    fn an_icon_rect_is_answered_as_corner_then_size() {
        let r = RectI { left: -40, top: 1000, right: -10, bottom: 1032 };
        assert_eq!(rect_answer(QUERY_POS, Some(r)), ((-40i32 as u16 as u32) | (1000 << 16)) as isize);
        assert_eq!(rect_answer(QUERY_SIZE, Some(r)), (30 | (32 << 16)) as isize);
        assert_eq!(rect_answer(QUERY_POS, None), 0);
        assert_eq!(rect_answer(7, Some(r)), 0);
    }

    /// Live check (run with --ignored): running apps re-add their icons to
    /// us when asked, as when Explorer restarts. Counts only.
    #[test]
    #[ignore]
    fn live_running_apps_add_their_icons() {
        use windows::Win32::UI::WindowsAndMessaging::{HWND_BROADCAST, RegisterWindowMessageW};
        let (tx, _rx) = EventSender::new(HWND::default());
        let host = TrayHost::start(tx).expect("tray host");
        host.ensure_first();
        unsafe {
            let created = RegisterWindowMessageW(w!("TaskbarCreated"));
            let _ = PostMessageW(Some(HWND_BROADCAST), created, WPARAM(0), LPARAM(0));
        }
        std::thread::sleep(std::time::Duration::from_secs(3));
        let icons = host.snapshot();
        host.stop();
        let settings = super::super::settings::read_settings();
        let count = |f: &dyn Fn(&Icon) -> bool| icons.iter().filter(|i| f(i)).count();
        println!(
            "icons {}, with picture {}, with tip {}, with program {}, with callback {}, hidden {}, guid {}, promoted {}",
            icons.len(),
            count(&|i| i.icon.is_some()),
            count(&|i| !i.tip.is_empty()),
            count(&|i| !i.exe.is_empty()),
            count(&|i| i.callback != 0),
            count(&|i| i.hidden),
            count(&|i| matches!(i.id, TrayId::Guid(_))),
            count(&|i| super::super::settings::is_promoted(&settings, match i.id { TrayId::Guid(g) => Some(g), _ => None }, i.uid, &i.exe)),
        );
        assert!(!icons.is_empty());
    }

    /// Live check (run with --ignored): at sign-in apps may add their icons
    /// while Windows' taskbar is in front, so we only take them over, with no
    /// way to click them. Asked again, their apps tell us. Counts only.
    #[test]
    #[ignore]
    fn live_icons_we_only_took_over_can_be_clicked_after_asking() {
        use windows::Win32::UI::WindowsAndMessaging::{FindWindowExW, GetShellWindow};
        let (tx, _rx) = EventSender::new(HWND::default());
        let host = TrayHost::start(tx).expect("tray host");
        // Explorer's own, also while the app runs with its dock.
        let pid_of = |h: HWND| {
            let mut pid = 0u32;
            unsafe { GetWindowThreadProcessId(h, Some(&mut pid)) };
            pid
        };
        let shell = pid_of(unsafe { GetShellWindow() });
        let mut tray = None;
        while let Ok(h) = unsafe { FindWindowExW(None, tray, w!("Shell_TrayWnd"), None) } {
            tray = Some(h);
            if pid_of(h) == shell {
                break;
            }
        }
        adopt_from(&host.shared, tray.expect("Windows' taskbar"), &mut Finder::default(), Whose::Everyone);
        let (all, before) = (host.snapshot().len(), lock(&host.shared.store).silent().len());
        host.ask_silent();
        std::thread::sleep(Duration::from_secs(3));
        let after = lock(&host.shared.store).silent().len();
        host.stop();
        println!("icons {all}, not clickable: {before} before asking, {after} after");
        assert!(before > 0 && after < before);
    }

    /// Live check (run with --ignored): an app asking where its icon is
    /// (Shell_NotifyIconGetRect) reaches our window and gets our rect back.
    /// Everything else in that moment is passed on to Windows' taskbar.
    #[test]
    #[ignore]
    fn live_icon_rect_query_reaches_us() {
        use windows::Win32::Foundation::RECT;
        use windows::Win32::UI::Shell::{NOTIFYICONIDENTIFIER, Shell_NotifyIconGetRect};
        let (tx, _rx) = EventSender::new(HWND::default());
        let host = TrayHost::start(tx).expect("tray host");
        let me = host.hwnd();
        let r = RectI { left: 11, top: 22, right: 43, bottom: 54 };
        host.set_rects(vec![(TrayId::Window(me.0 as isize as u32, 7), r)]);
        host.ensure_first();
        let nii = NOTIFYICONIDENTIFIER { cbSize: size_of::<NOTIFYICONIDENTIFIER>() as u32, hWnd: me, uID: 7, ..Default::default() };
        let got = unsafe { Shell_NotifyIconGetRect(&nii) };
        host.stop();
        assert_eq!(got.ok(), Some(RECT { left: 11, top: 22, right: 43, bottom: 54 }));
    }
}
