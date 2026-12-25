//! Our own taskbar, replacing Windows' (see CLAUDE.md, "The dock").
//!
//! A thread-local `Host` on the UI thread owns the bars. `App` calls in
//! with `sync`/`on_event`/`on_foreground`/`on_displays_changed`/`shutdown`;
//! every taskbar window procedure calls `route`.
//!
//! Re-entrancy: Win32 calls the host makes (moving or destroying a window,
//! app-bar messages) can send messages straight back into a bar's window
//! procedure. While the host is busy those go to `DefWindowProc`, and work
//! that must not be lost (a sync, the clock tick) is queued and run once
//! the outer call returns.


pub mod appbar;
mod net;
mod ontop;
pub mod badges;
pub mod bar;
mod buttons;
pub mod clock;
mod drag;
pub mod drop;
pub mod explorer;
pub mod flyout;
pub mod geometry;
pub mod hide;
pub mod icons;
pub mod jumplist;
pub mod layout;
pub mod lang;
pub mod lens;
pub mod numkeys;
pub mod peek;
mod peekbar;
mod quick;
pub mod pins;
mod relaunch;
pub mod tasks;
mod tip;
pub mod tray;
mod traybar;
mod tuck;
pub mod watchdog;
pub mod winwatch;
pub mod workarea;

use std::cell::{Cell, RefCell};

thread_local! {
    /// How long the dock's animations take next to the usual ones (see
    /// `BarSpeed`), for the popups it opens.
    static PACE: Cell<f32> = const { Cell::new(1.0) };
}

/// The dock's animation pace, for a popup's visual.
pub(super) fn pace() -> f32 {
    PACE.with(Cell::get)
}
use std::collections::{HashMap, VecDeque};

use windows::Win32::Foundation::{HANDLE, HWND, LPARAM, LRESULT, WPARAM};
use windows::Win32::System::Power::{HPOWERNOTIFY, RegisterPowerSettingNotification, UnregisterPowerSettingNotification};
use windows::Win32::System::SystemServices::{GUID_ACDC_POWER_SOURCE, GUID_BATTERY_PERCENTAGE_REMAINING, MK_LBUTTON};
use windows::Win32::UI::Input::KeyboardAndMouse::{TME_HOVER, TME_LEAVE, TRACKMOUSEEVENT, TRACKMOUSEEVENT_FLAGS, TrackMouseEvent, VK_LWIN};

use windows::Win32::UI::WindowsAndMessaging::{
    DEVICE_NOTIFY_WINDOW_HANDLE, HSHELL_GETMINRECT, HWND_BROADCAST, KillTimer, PBT_POWERSETTINGCHANGE, PostMessageW, RegisterWindowMessageW, SPI_SETWORKAREA, SetTimer, WM_CLOSE, WM_SETTINGCHANGE, WM_LBUTTONUP, WM_MBUTTONUP,
    WM_CAPTURECHANGED, WM_LBUTTONDBLCLK, WM_LBUTTONDOWN, WM_MOUSEMOVE, WM_MOUSEWHEEL, WM_POWERBROADCAST, WM_RBUTTONUP, WM_TIMER,
};

use windows::core::w;

use crate::config::{BatteryOpens, Config, TaskbarCfg, Theme};
use crate::controls::system::send_keys;
use crate::events::{AppEvent, EventSender, WM_APP_ANIM_DONE, WM_APP_APPBAR, WM_APP_NET, WM_APP_NUMBER, WM_APP_PINS, WM_APP_TASKS};
use windows::Win32::UI::Shell::ABN_POSCHANGED;
use crate::layout::RectI;
use crate::log;
use crate::monitors::{self, MonitorInfo};
use crate::notifications::store::NotifItem;
use crate::render::device::RenderDevice;
use crate::ui::painter::TextCache;
use bar::{Bar, BarHit, BarScene, Mic, Net, Sound};
use geometry::Side;
use hide::Place;
use tasks::{ShellEvent, TaskList};
use explorer::Marker;
use watchdog::Watchdog;

/// Redraws the clock at the top of each minute (on the first bar).
/// Between the dock's strip and Windows' Search moved clear of it.
const SEARCH_GAP_DIP: f32 = 8.0;
const TIMER_CLOCK: usize = 1;
/// Drops flyouts once their closing fade is over.
const TIMER_FADE: usize = 2;
/// After Explorer came back: hides its taskbar again as it finishes starting.
const TIMER_EXPLORER: usize = 5;
/// The next frame of the icons growing or shrinking.
const TIMER_LENS: usize = 7;
/// A second look at the windows; see `look_again`.
const TIMER_LOOK: usize = 8;
/// A work area change the guard held back, tried again (issue #9).
const TIMER_SPACE: usize = 9;
/// Looks for tray icons of an ended app (peekbar has 6 and 10).
const TIMER_DEAD: usize = 11;
/// A look at the keyboard language after switching it from the dock.
const TIMER_LANG: usize = 12;
/// The network button's speed, read again each second while it shows.
const TIMER_NET: usize = 14;
/// A look at the keyboard language each second: Win+Space changes it
/// without a reliable word from Windows (#37).
const TIMER_LANG_WATCH: usize = 15;
const LANG_WATCH_MS: u32 = 300;
const NET_MS: u32 = 1000;
/// Each second, the network's speed that always shows.
const TIMER_NET_LIVE: usize = 16;
/// On the "^" flyout: looks whether an icon's menu is still open.
const TIMER_TRAY_MENU: usize = 17;
/// The docks come above other topmost windows once the windows have settled.
const TIMER_RAISE: usize = 18;
/// Longer than Windows takes to bring every window back after Win+D.
const RAISE_MS: u32 = 700;
const LANG_MS: u32 = 300;
const DEAD_MS: u32 = 1000;
/// How many looks: a big app can take a few seconds to end.
const DEAD_LOOKS: u32 = 4;
const LOOK_MS: u32 = 500;
const EXPLORER_MS: u32 = 500;
const EXPLORER_LOOKS: u32 = 20;
const WM_MOUSELEAVE: u32 = 0x02A3;
const WM_MOUSEHOVER: u32 = 0x02A1;

/// How the taskbar runs.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Mode {
    /// Replaces Windows' taskbar (hides it, reserves screen space).
    Real,
    /// Drawn over Windows' taskbar for a look; changes nothing in Windows.
    Preview,
}

/// `preview` wins over `enabled`, so a look never hides Windows' bar.
/// Whether the dock will take Windows' taskbar's place: then a taskbar left
/// hidden by the last run stays hidden for it, instead of blinking back first.
pub fn takes_over(t: &TaskbarCfg) -> bool {
    mode_of(t) == Some(Mode::Real)
}

fn mode_of(t: &TaskbarCfg) -> Option<Mode> {
    if t.preview {
        Some(Mode::Preview)
    } else if t.enabled {
        Some(Mode::Real)
    } else {
        None
    }
}

/// Whether a config change needs the bars re-created (rather than redrawn).
fn same_bars(a: &TaskbarCfg, b: &TaskbarCfg) -> bool {
    a.monitors == b.monitors
        && a.shape == b.shape
        && a.edge == b.edge
        && a.vertical_align == b.vertical_align
        && a.width == b.width
        && a.height_dip() == b.height_dip()
        && a.gap_dip() == b.gap_dip()
        && a.icon_scale() == b.icon_scale()
}

/// Work queued while the host was busy.
enum Deferred {
    Sync(Box<Config>, RenderDevice, EventSender),
    Foreground,
    Displays,
    Shutdown,
    Clock,
    /// A dock's resize animation ended (its raw HWND).
    AnimDone(isize),
    /// Windows reported a battery or power source change.
    Battery,
    /// The microphone was muted or unmuted, or is another one now.
    Mic,
    /// The volume changed (level, muted), or the speaker may be another
    /// one (`None`: read it again).
    Sound(Option<(f32, bool)>),
    /// Windows' own taskbar pins changed.
    Pins,
    /// The network connection changed.
    Net,
    /// A shell hook message (code, lParam).
    Shell(usize, isize),
    /// A window was cloaked or uncloaked.
    Window(isize),
    PeekClick(isize, u32, isize),
    /// A flyout asked to close (its raw HWND).
    Close(isize),
    /// An app added, changed or removed a tray icon.
    Tray,
    /// Explorer made a taskbar (it restarted), or changed the work area.
    Explorer,
    /// Every notification Windows holds.
    Notifications(Vec<NotifItem>),
    /// Win and a digit (the app, and whether for a new window).
    Number(usize, bool),
}

thread_local! {
    static HOST: RefCell<Option<Host>> = const { RefCell::new(None) };
    /// True while the host runs; see the module notes.
    static BUSY: Cell<bool> = const { Cell::new(false) };
    static QUEUE: RefCell<VecDeque<Deferred>> = const { RefCell::new(VecDeque::new()) };
    /// Whether our bar is replacing Windows' (readable while busy).
    static ENABLED: Cell<bool> = const { Cell::new(false) };
    /// Whether the island is paused, as `App` last said; the dock menu's
    /// "Pause notch" line reads it.
    static PAUSED: Cell<bool> = const { Cell::new(false) };
    /// The shell hook's message id (0 until registered; readable while busy).
    static SHELL_MSG: Cell<u32> = const { Cell::new(0) };
    /// The notifications as last reported, for a dock started later.
    static NOTES: RefCell<Vec<NotifItem>> = const { RefCell::new(Vec::new()) };
    /// What Explorer broadcasts when it has made its taskbar.
    static CREATED_MSG: u32 = unsafe { RegisterWindowMessageW(w!("TaskbarCreated")) };
}

/// Win+X: Windows' quick link menu, what its own Start gives on a right-click.
const WIN_X: [u16; 2] = [VK_LWIN.0, b'X' as u16];

/// What a right-click on the dock opens.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum RightMenu {
    WinX,
    Task(usize),
    Tray(usize),
    Nothing,
    Dock,
}

fn right_menu(hit: Option<BarHit>) -> RightMenu {
    match hit {
        Some(BarHit::Start) => RightMenu::WinX,
        Some(BarHit::Task(g)) => RightMenu::Task(g),
        Some(BarHit::Tray(k)) => RightMenu::Tray(k),
        Some(BarHit::More) => RightMenu::Nothing,
        _ => RightMenu::Dock,
    }
}

/// Explorer's taskbar may have changed: it is new, or the space it holds is.
fn is_explorer_news(msg: u32, wp: WPARAM) -> bool {
    (msg != 0 && msg == CREATED_MSG.with(|m| *m))
        || (msg == WM_SETTINGCHANGE && wp.0 as u32 == SPI_SETWORKAREA.0)
        || (msg == WM_APP_APPBAR && wp.0 as u32 == ABN_POSCHANGED)
}

struct Host {
    mode: Mode,
    side: Side,
    /// Where Windows' bar was before it was hidden: later it can't be asked.
    windows_side: Option<Side>,
    cfg: TaskbarCfg,
    theme: Theme,
    dev: RenderDevice,
    tx: EventSender,
    text: TextCache,
    bars: Vec<Bar>,
    /// What to put back in Windows (Real mode, once Windows' bar is hidden).
    marker: Option<Marker>,
    /// Keeps Windows' taskbar hidden meanwhile.
    keeper: Option<explorer::Keeper>,
    watchdog: Option<Watchdog>,
    /// Windows' main taskbar window as last hidden: another one means
    /// Explorer restarted.
    explorer: Option<isize>,
    /// Looks left at a restarted Explorer (see `TIMER_EXPLORER`).
    explorer_looks: u32,
    /// Looks left for tray icons of an app End task ended.
    dead_looks: u32,
    work_guard: workarea::Guard,
    /// The strips our docks last kept from maximised windows.
    held: Vec<RectI>,
    /// The strips our docks last kept, so the island hears only of changes.
    kept: Vec<RectI>,
    /// The bar (raw HWND) and part under the pointer.
    hover: Option<(isize, BarHit)>,
    /// Whether the microphone is muted; `None` without one.
    mic: Option<bool>,
    /// The speaker as its button last showed it; `None` without one.
    sound: Option<Sound>,
    /// The keyboard language as last drawn; `None` with only one.
    lang: Option<lang::LangLabel>,
    /// The layout `lang` is for, so looking again is only a question.
    lang_of: isize,
    /// The input method's mode last read, when that is on (#274).
    ime: Option<&'static str>,
    /// (percent, charging) as last drawn; `None` without a battery.
    battery: Option<(u8, bool)>,
    /// Windows' quick settings had focus as the battery was pressed.
    quick_was_open: bool,
    /// Whether Windows' Start was open when its button was pressed.
    start_was_open: bool,
    /// Whether Windows' Search was open when its button was pressed.
    search_was_open: bool,
    /// The network as its button last showed it.
    net: Net,
    /// The network's speed, while its popup shows.
    speed: Option<net::Speed>,
    /// The speed that always shows, when it is on.
    live: Option<net::Live>,
    /// Battery and power source notifications, on the first bar.
    power: Vec<HPOWERNOTIFY>,
    /// Running windows and pins, grouped into buttons.
    tasks: TaskList,
    /// The window in front when last looked at.
    front: Option<isize>,
    /// Windows that Show desktop leaves on top by mistake.
    ontop: ontop::OnTop,
    /// The app a language picked on the dock goes to.
    lang_target: isize,
    /// The bar (raw HWND) the shell hook reports to.
    watching: Option<isize>,
    icons: icons::IconCache,
    flyout: Option<buttons::OpenFlyout>,
    /// The last flyout to close, which bar it was on, and when (ms since boot).
    last_close: Option<(flyout::FlyoutKind, usize, u64)>,
    /// When a right click went to an icon in the "^" flyout (ms since boot):
    /// its menu is coming.
    tray_menu: Option<u64>,
    /// Closed flyouts still fading out.
    fading: Vec<flyout::Flyout>,
    /// Receives apps' tray icons while ours replaces Windows' bar.
    tray: Option<tray::host::TrayHost>,
    tray_view: traybar::TrayView,
    /// The label naming what the pointer rests on.
    tip: tip::Tip,
    /// Previews of an app's windows.
    peek: Option<peek::Peek>,
    /// Where the pointer was as it came onto the button it is on (screen px).
    aim: Option<(i32, i32)>,
    /// A button crossed on the way to the previews (bar, group): it shows
    /// its own only if the pointer stays on it.
    aim_wait: Option<(usize, usize)>,
    badges: badges::Badges,
    /// The screen (monitor id) each window is on.
    screens: HashMap<isize, String>,
    /// A button held down, or dragged.
    press: Option<drag::Press>,
    /// A press on an icon in the "^" flyout.
    flyout_press: Option<drag::FlyoutPress>,
    /// Something dragged over the dock from elsewhere.
    over: drop::DragOver,
    /// Win+1 to 9, while ours replaces Windows' taskbar.
    number_keys: Option<numkeys::NumberKeys>,
}

/// Runs `f` on the host unless it is already running; `None` when busy.
fn enter<R>(f: impl FnOnce(&mut Option<Host>) -> R) -> Option<R> {
    if BUSY.get() {
        return None;
    }
    BUSY.set(true);
    let r = HOST.with_borrow_mut(f);
    ENABLED.set(HOST.with_borrow(|h| h.as_ref().is_some_and(|h| h.mode == Mode::Real)));
    BUSY.set(false);
    while let Some(job) = QUEUE.with_borrow_mut(|q| q.pop_front()) {
        run(job);
    }
    Some(r)
}

fn run(job: Deferred) {
    if BUSY.get() {
        QUEUE.with_borrow_mut(|q| q.push_back(job));
        return;
    }
    enter(|slot| match job {
        Deferred::Sync(cfg, dev, tx) => sync_slot(slot, &cfg, &dev, &tx),
        Deferred::Foreground => slot.iter_mut().for_each(Host::on_foreground),
        Deferred::Displays => slot.iter_mut().for_each(Host::on_displays_changed),
        Deferred::Shutdown => drop(slot.take()),
        Deferred::Clock => slot.iter_mut().for_each(Host::tick),
        Deferred::AnimDone(key) => slot.iter_mut().for_each(|h| h.on_anim_done(key)),
        Deferred::Battery => slot.iter_mut().for_each(Host::refresh_battery),
        Deferred::Mic => slot.iter_mut().for_each(Host::refresh_mic),
        Deferred::Sound(now) => slot.iter_mut().for_each(|h| h.refresh_sound(now)),
        Deferred::Shell(code, lp) => slot.iter_mut().for_each(|h| h.on_shell(code, lp)),
        Deferred::Window(w) => slot.iter_mut().for_each(|h| h.on_window(w)),
        Deferred::PeekClick(w, msg, lp) => {
            if let Some(h) = slot.as_mut()
                && h.peek.as_ref().is_some_and(|p| p.hwnd.0 as isize == w)
            {
                h.on_peek(msg, LPARAM(lp));
            }
        }
        Deferred::Close(w) => slot.iter_mut().for_each(|h| h.on_close(w)),
        Deferred::Tray => slot.iter_mut().for_each(Host::on_tray_changed),
        Deferred::Explorer => slot.iter_mut().for_each(Host::check_explorer),
        Deferred::Notifications(all) => slot.iter_mut().for_each(|h| h.on_notifications(&all)),
        Deferred::Number(n, new) => slot.iter_mut().for_each(|h| h.on_number(n, new)),
        Deferred::Pins => slot.iter_mut().for_each(Host::on_windows_pins),
        Deferred::Net => slot.iter_mut().for_each(Host::on_net_changed),
    });
}

/// Starts, changes or stops the taskbar to match `cfg.taskbar`.
pub fn sync(cfg: &Config, dev: &RenderDevice, tx: &EventSender) {
    run(Deferred::Sync(Box::new(cfg.clone()), dev.clone(), tx.clone()));
}

fn sync_slot(slot: &mut Option<Host>, cfg: &Config, dev: &RenderDevice, tx: &EventSender) {
    let want = mode_of(&cfg.taskbar);
    if let Some(h) = slot.as_mut()
        && Some(h.mode) == want
    {
        let pins_changed = h.cfg.pinned != cfg.taskbar.pinned;
        // A change to the bars themselves only makes them again, in place:
        // taking the host down would give Windows' bar back for a moment.
        if same_bars(&h.cfg, &cfg.taskbar) || h.remake_bars(cfg) {
            sync_in_place(h, cfg, pins_changed);
            return;
        }
    }
    // Dropping the old host takes its bars down and gives Windows' bar back.
    drop(slot.take());
    *slot = want.and_then(|mode| Host::start(mode, cfg, dev, tx));
}

/// Applies a changed config to a running host whose bars are in place.
fn sync_in_place(h: &mut Host, cfg: &Config, pins_changed: bool) {
    h.cfg = cfg.taskbar.clone();
    PACE.with(|p| p.set(h.cfg.speed.pace()));
    for b in &mut h.bars {
        b.visual.set_pace(h.cfg.speed.pace());
        b.set_status_order(&h.cfg.status_order);
    }
    if pins_changed {
        h.load_pins();
    }
    h.set_theme(cfg.active_theme());
    h.read_lang();
    h.refresh_tray();
    if h.flyout.as_ref().is_some_and(|f| f.flyout.kind == flyout::FlyoutKind::TrayOverflow && !h.bar_has_tray(f.bar)) {
        h.close_flyout();
    }
    h.arm_live_speed();
    h.redraw_all();
    h.keep_space();
    h.refresh_hiding();
}

/// Events the bar reacts to.
pub fn on_event(e: &AppEvent) {
    match e {
        AppEvent::TrayChanged => run(Deferred::Tray),
        AppEvent::MicMuted(_) => run(Deferred::Mic),
        AppEvent::AudioDeviceChanged => {
            run(Deferred::Mic);
            run(Deferred::Sound(None));
        }
        AppEvent::Volume { level, muted, .. } => run(Deferred::Sound(Some((*level, *muted)))),
        AppEvent::Notifications(all) => {
            // An app turned off in Windows gets no badge either.
            use crate::notifications::windows_settings::{Allowed, for_app};
            let all: Vec<NotifItem> = all.iter().filter(|i| for_app(&i.aumid) != Allowed::Nothing).cloned().collect();
            NOTES.with_borrow_mut(|n| *n = all.clone());
            run(Deferred::Notifications(all));
        }
        _ => {}
    }
}

/// The foreground window changed.
pub fn on_foreground() {
    run(Deferred::Foreground);
}

/// Monitors were added, removed, moved or rescaled.
pub fn on_displays_changed() {
    run(Deferred::Displays);
}

/// Takes the bars down and gives Windows' taskbar back.
pub fn shutdown() {
    run(Deferred::Shutdown);
}

/// Whether our bar is replacing Windows' right now (not a preview).
pub fn enabled() -> bool {
    ENABLED.get()
}

/// Tells the dock whether the island is paused (App on the UI thread).
pub fn set_paused(paused: bool) {
    PAUSED.with(|p| p.set(paused));
}

/// Whether the island is paused, as `App` last said.
pub(super) fn paused() -> bool {
    PAUSED.with(|p| p.get())
}

/// Window procedure hook for every taskbar window.
pub fn route(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> Option<LRESULT> {
    if BUSY.get() {
        if msg == WM_TIMER && wp.0 == TIMER_CLOCK {
            QUEUE.with_borrow_mut(|q| q.push_back(Deferred::Clock));
            return Some(LRESULT(0));
        }
        if msg == WM_APP_ANIM_DONE {
            QUEUE.with_borrow_mut(|q| q.push_back(Deferred::AnimDone(hwnd.0 as isize)));
            return Some(LRESULT(0));
        }
        if msg == WM_POWERBROADCAST && wp.0 as u32 == PBT_POWERSETTINGCHANGE {
            QUEUE.with_borrow_mut(|q| q.push_back(Deferred::Battery));
            return Some(LRESULT(0));
        }
        if msg != 0 && msg == SHELL_MSG.get() {
            QUEUE.with_borrow_mut(|q| q.push_back(Deferred::Shell(wp.0, lp.0)));
            return Some(LRESULT(0));
        }
        if msg == WM_APP_TASKS {
            QUEUE.with_borrow_mut(|q| q.push_back(Deferred::Window(wp.0 as isize)));
            return Some(LRESULT(0));
        }
        if msg == WM_APP_NET {
            QUEUE.with_borrow_mut(|q| q.push_back(Deferred::Net));
            return Some(LRESULT(0));
        }
        if msg == WM_APP_PINS {
            QUEUE.with_borrow_mut(|q| q.push_back(Deferred::Pins));
            return Some(LRESULT(0));
        }
        if msg == WM_APP_NUMBER {
            QUEUE.with_borrow_mut(|q| q.push_back(Deferred::Number(wp.0, lp.0 != 0)));
            return Some(LRESULT(0));
        }
        if is_explorer_news(msg, wp) {
            QUEUE.with_borrow_mut(|q| q.push_back(Deferred::Explorer));
            return Some(LRESULT(0));
        }
        if msg == WM_CLOSE {
            QUEUE.with_borrow_mut(|q| q.push_back(Deferred::Close(hwnd.0 as isize)));
            return Some(LRESULT(0));
        }
        return None;
    }
    enter(|slot| slot.as_mut().and_then(|h| h.on_message(hwnd, msg, wp, lp))).flatten()
}

/// Client point from a mouse message's lParam (signed 16-bit halves).
fn point(lp: LPARAM) -> (i32, i32) {
    (i32::from(lp.0 as u16 as i16), i32::from((lp.0 >> 16) as u16 as i16))
}

impl Host {
    /// Builds the bars; in Real mode hides Windows' bar first. `None` (with
    /// Windows' bar given back) when no bar could be made.
    fn start(mode: Mode, cfg: &Config, dev: &RenderDevice, tx: &EventSender) -> Option<Host> {
        PACE.with(|p| p.set(cfg.taskbar.speed.pace()));
        let windows_side = explorer::windows_side();
        let mut h = Host {
            mode,
            side: geometry::resolve_side(cfg.taskbar.edge, windows_side),
            windows_side,
            cfg: cfg.taskbar.clone(),
            theme: cfg.active_theme().clone(),
            dev: dev.clone(),
            tx: tx.clone(),
            text: TextCache::default(),
            bars: Vec::new(),
            marker: None,
            keeper: None,
            watchdog: None,
            explorer: None,
            explorer_looks: 0,
            dead_looks: 0,
            work_guard: workarea::Guard::default(),
            held: Vec::new(),
            kept: Vec::new(),
            hover: None,
            mic: mic_muted(),
            sound: speaker(),
            lang: shown_lang(cfg.taskbar.language),
            lang_of: lang::current_hkl(),
            ime: None,
            battery: crate::controls::system::battery(),
            quick_was_open: false,
            start_was_open: false,
            search_was_open: false,
            net: net::link(),
            speed: None,
            live: None,
            power: Vec::new(),
            tasks: TaskList::new(),
            front: None,
            ontop: ontop::OnTop::default(),
            lang_target: 0,
            watching: None,
            icons: icons::IconCache::default(),
            flyout: None,
            last_close: None,
            tray_menu: None,
            fading: Vec::new(),
            tray: None,
            tray_view: traybar::TrayView::default(),
            tip: tip::Tip::default(),
            peek: None,
            aim: None,
            aim_wait: None,
            badges: badges::Badges::default(),
            screens: HashMap::new(),
            press: None,
            flyout_press: None,
            over: drop::DragOver::default(),
            number_keys: None,
        };
        if mode == Mode::Real {
            // The watchdog first: from the moment Windows' bar is hidden,
            // something outside this process can put it back.
            h.watchdog = watchdog::spawn().map_err(|e| log::debug(&format!("taskbar: {e}"))).ok();
            h.marker = explorer::hide().map_err(|e| log::debug(&format!("taskbar: {e}"))).ok();
            // Only with a marker: without one nothing could bring it back.
            h.keeper = h.marker.and_then(|_| explorer::Keeper::start());
        }
        h.explorer = explorer::explorer_main_tray().map(|t| t.0 as isize);
        h.add_bars(geometry::wanted_monitors(&monitors::enumerate(), h.cfg.monitors));
        if h.bars.is_empty() {
            log::debug("taskbar: no bar could be created; leaving Windows' taskbar as it was");
            return None; // Drop gives Windows' bar back.
        }
        h.keep_space();
        h.load_pins();
        h.watch_tasks();
        for w in winwatch::enum_tasks() {
            h.tasks.upsert(w);
        }
        h.tasks.set_active(winwatch::foreground());
        log::debug(&format!("taskbar: watching windows, {} buttons", h.tasks.groups().len()));
        // A preview shows the real icons too: everything still reaches
        // Windows' own bar.
        h.start_tray();
        NOTES.with_borrow(|n| h.badges.update(n));
        h.redraw_all();
        h.refresh_hiding();
        h.arm_clock();
        h.arm_live_speed();
        h.watch_power();
        Some(h)
    }

    /// Starts receiving tray icons, then asks running apps to add theirs
    /// again (as when Explorer restarts).
    fn start_tray(&mut self) {
        match tray::host::TrayHost::start(self.tx.clone()) {
            Ok(t) => {
                self.tray = Some(t);
                self.place_tray();
                unsafe {
                    let _ = PostMessageW(Some(HWND_BROADCAST), CREATED_MSG.with(|m| *m), WPARAM(0), LPARAM(0));
                }
                if let Some(t) = &self.tray {
                    t.adopt_missing_later();
                }
            }
            Err(e) => log::debug(&format!("taskbar: no tray icons: {e}")),
        }
    }

    /// Our tray window stands where the primary monitor's bar is.
    fn place_tray(&self) {
        let primary = self.bars.iter().find(|b| b.monitor.primary).or(self.bars.first());
        if let (Some(t), Some(b)) = (&self.tray, primary) {
            t.set_frame(b.rect);
        }
    }

    fn on_tray_changed(&mut self) {
        let was = self.mic_button();
        self.refresh_tray();
        self.refresh_overflow();
        if self.mic_button() != was {
            // On every screen's dock.
            return self.redraw_all();
        }
        self.redraw_tray_bars();
    }

    /// Makes the bars again for `cfg`, with Windows' bar left as it is.
    /// False when none could be made: the host then starts afresh.
    fn remake_bars(&mut self, cfg: &Config) -> bool {
        self.cfg = cfg.taskbar.clone();
        self.side = geometry::resolve_side(self.cfg.edge, self.windows_side);
        self.close_flyout();
        // Previews and the wait before them name a dock by its index, which
        // may be gone (or another one) after the bars are made again.
        self.peek = None;
        self.aim_wait = None;
        self.hover = None;
        self.press = None;
        self.flyout_press = None;
        self.stop_speed();
        self.fading.clear();
        // Another size needs other icons.
        self.icons.clear();
        self.unwatch_power();
        self.unwatch_tasks();
        self.bars.clear();
        self.add_bars(geometry::wanted_monitors(&monitors::enumerate(), self.cfg.monitors));
        self.report_to_first_bar();
        !self.bars.is_empty()
    }

    /// What Windows tells the dock goes to its first bar, and that may be a
    /// new one: without this, a dock made again hears of no new window.
    fn report_to_first_bar(&mut self) {
        self.arm_clock();
        self.watch_power();
        self.watch_tasks();
        self.place_tray();
    }

    fn add_bars(&mut self, mons: Vec<MonitorInfo>) {
        for m in mons {
            match Bar::new(&self.dev, &m, &self.cfg, self.side) {
                Ok(mut b) => {
                    if let Err(e) = b.visual.set_theme(&self.theme) {
                        log::debug(&format!("taskbar theme failed: {e}"));
                    }
                    self.bars.push(b);
                }
                Err(e) => log::debug(&format!("taskbar bar for {} failed: {e}", m.id)),
            }
        }
    }

    /// Maximised windows get the space Windows' hidden taskbar held, except
    /// the strip of a dock that stays. One that hides leaves them all of it.
    fn keep_space(&mut self) {
        if self.mode != Mode::Real {
            return;
        }
        let stays = self.cfg.keeps_room();
        // Windows keeps a staying dock's strip itself; only if it refuses
        // do we set the work area for that dock (issue #11's flicker).
        for b in &mut self.bars {
            b.appbar = appbar::apply(b.hwnd, b.side, b.appbar, stays.then_some(b.area));
        }
        let ours: Vec<RectI> = self.bars.iter().filter_map(|b| b.appbar).collect();
        let here: Vec<RectI> = self.bars.iter().filter(|b| stays && b.appbar.is_none()).map(|b| b.area).collect();
        let mut gone = explorer::hidden_tray_rects();
        gone.append(&mut self.held);
        let now = buttons::now_ms();
        let held_back = workarea::keep(&gone, &here, &ours, &mut self.work_guard, now);
        let kept: Vec<RectI> = ours.iter().chain(&here).copied().collect();
        self.held = here;
        // The island sits below a dock along the top, so it looks again.
        if kept != self.kept {
            self.kept = kept;
            self.tx.send(AppEvent::WorkArea);
        }
        if held_back && let Some(b) = self.bars.first() {
            let wait = self.work_guard.opens_in(now).max(1).min(u32::MAX as u64) as u32;
            unsafe {
                SetTimer(Some(b.hwnd), TIMER_SPACE, wait, None);
            }
        }
    }

    /// Hides Explorer's taskbar again when it restarted (it then made a new
    /// one), and keeps the space it held free.
    fn check_explorer(&mut self) {
        let now = explorer::explorer_main_tray().map(|t| t.0 as isize);
        if now.is_some() && now != self.explorer {
            log::debug("taskbar: Explorer restarted");
            self.explorer = now;
            self.explorer_looks = EXPLORER_LOOKS;
            // The app bars it kept went with the old one.
            for b in &mut self.bars {
                if b.appbar.take().is_some() {
                    appbar::remove(b.hwnd);
                }
            }
            // The marker on disk still says what to put back.
            if self.mode == Mode::Real {
                let hidden = explorer::hide().map_err(|e| log::debug(&format!("taskbar: {e}"))).ok();
                self.keeper = hidden.and_then(|_| explorer::Keeper::start());
            }
            if let Some(t) = &self.tray {
                t.ensure_first();
                t.adopt_missing_later();
            }
            if let Some(b) = self.bars.first() {
                unsafe {
                    SetTimer(Some(b.hwnd), TIMER_EXPLORER, EXPLORER_MS, None);
                }
            }
        }
        self.keep_space();
    }

    /// Looks for the tray icons of an app End task ended, a few times.
    fn sweep_tray_soon(&mut self, hwnd: HWND) {
        self.dead_looks = DEAD_LOOKS;
        unsafe {
            SetTimer(Some(hwnd), TIMER_DEAD, DEAD_MS, None);
        }
    }

    fn on_dead_timer(&mut self, hwnd: HWND) {
        self.dead_looks = self.dead_looks.saturating_sub(1);
        if self.dead_looks == 0 {
            unsafe {
                let _ = KillTimer(Some(hwnd), TIMER_DEAD);
            }
        }
        self.sweep_tray();
    }

    /// A restarted Explorer shows its taskbar at some point while starting.
    fn on_explorer_timer(&mut self, hwnd: HWND) {
        self.explorer_looks = self.explorer_looks.saturating_sub(1);
        if self.explorer_looks == 0 {
            unsafe {
                let _ = KillTimer(Some(hwnd), TIMER_EXPLORER);
            }
        }
        if self.mode == Mode::Real {
            explorer::rehide();
        }
        if let Some(t) = &self.tray {
            t.ensure_first();
        }
        self.keep_space();
    }

    fn set_theme(&mut self, t: &Theme) {
        self.theme = t.clone();
        for b in &mut self.bars {
            if let Err(e) = b.visual.set_theme(t) {
                log::debug(&format!("taskbar theme failed: {e}"));
            }
        }
    }

    fn scene(&mut self, i: usize) -> BarScene {
        let hwnd = self.bars[i].hwnd;
        let tasks = self.task_cells(i);
        let (tray, chevron) = self.tray_scene(i);
        BarScene {
            clock: self.cfg.clock.then(|| if self.side.is_vertical() { clock::clock_text_short() } else { clock::clock_text() }),
            accent: self.theme.accent,
            hover: self.hover.filter(|(h, _)| *h == hwnd.0 as isize).map(|(_, p)| p),
            search: self.cfg.search,
            mic: self.mic_button(),
            lang: self.lang.clone(),
            start_logo: self.cfg.start_logo,
            start: self.cfg.start,
            battery: self.battery,
            net: self.cfg.network.then_some(self.net),
            net_rates: self.live.as_ref().map(|l| l.rates),
            sound: self.sound.filter(|_| self.cfg.sound),
            quick: self.cfg.quick.shows(self.battery.is_some()),
            tasks,
            tray,
            chevron,
            desktop: self.cfg.desktop,
            desktop_line: self.cfg.desktop_line,
        }.with_tray(self.bar_has_tray(i))
    }

    /// Draws dock `i`; one that is tucked away is drawn when it comes out.
    pub(super) fn redraw(&mut self, i: usize) {
        if self.bars[i].hiding.place() != Place::Out {
            return;
        }
        let scene = self.scene(i);
        self.bars[i].draw(&self.dev, &self.text, &self.theme, scene);
        if self.main_bar() == Some(i) {
            self.publish_tray_rects_for(Some(i));
        }
    }

    fn redraw_all(&mut self) {
        for i in 0..self.bars.len() {
            self.redraw(i);
        }
    }

    /// One-shot timer for the next minute; re-armed on every tick.
    fn arm_clock(&self) {
        if let Some(b) = self.bars.first() {
            unsafe {
                SetTimer(Some(b.hwnd), TIMER_CLOCK, clock::delay_now(), None);
                SetTimer(Some(b.hwnd), TIMER_LANG_WATCH, LANG_WATCH_MS, None);
            }
        }
    }

    /// Battery and power source changes, reported to the first bar.
    fn watch_power(&mut self) {
        self.unwatch_power();
        let Some(b) = self.bars.first() else { return };
        for guid in [&GUID_BATTERY_PERCENTAGE_REMAINING, &GUID_ACDC_POWER_SOURCE] {
            match unsafe { RegisterPowerSettingNotification(HANDLE(b.hwnd.0), guid, DEVICE_NOTIFY_WINDOW_HANDLE) } {
                Ok(h) => self.power.push(h),
                Err(e) => log::debug(&format!("taskbar battery watch failed: {e}")),
            }
        }
    }

    fn unwatch_power(&mut self) {
        for h in self.power.drain(..) {
            unsafe {
                let _ = UnregisterPowerSettingNotification(h);
            }
        }
    }

    /// The microphone's button, when this PC has one and it is on.
    fn mic_button(&self) -> Option<Mic> {
        let muted = self.mic.filter(|_| self.cfg.mic)?;
        Some(Mic { muted, in_use: self.tray_view.mic_use.is_some() })
    }

    fn refresh_mic(&mut self) {
        let now = mic_muted();
        if now != self.mic {
            self.mic = now;
            self.refresh_tray();
            self.redraw_all();
        }
    }

    /// Redraws only when the speaker's glyph would change.
    fn refresh_sound(&mut self, now: Option<(f32, bool)>) {
        self.update_sound_tip(now);
        let now = match now {
            Some((level, muted)) => Some(Sound::of(level, muted)),
            None => speaker(),
        };
        if now != self.sound {
            self.sound = now;
            self.redraw_all();
        }
    }

    /// Redraws only when the battery changed (its cell can come or go).
    fn refresh_battery(&mut self) {
        let now = crate::controls::system::battery();
        if now != self.battery {
            self.battery = now;
            self.redraw_all();
        }
    }

    /// The keyboard language may have changed: draw it again if so.
    fn refresh_lang(&mut self) {
        if self.read_lang() {
            self.redraw_all();
        }
    }

    /// Reads the keyboard language and the input method's mode; true when
    /// what the dock shows changed.
    fn read_lang(&mut self) -> bool {
        let hkl = lang::current_hkl();
        // An app that can't be asked (one run as administrator) keeps the mode last seen.
        let last = self.ime.filter(|_| hkl == self.lang_of);
        self.ime = if self.cfg.ime { lang::ime_mode().or(last) } else { None };
        self.lang_of = hkl;
        let now = lang::with_mode(shown_lang(self.cfg.language), self.ime);
        let changed = now != self.lang;
        self.lang = now;
        changed
    }

    fn tick(&mut self) {
        // Explorer may have taken its strip back without a word.
        self.keep_space();
        self.battery = crate::controls::system::battery();
        self.read_lang();
        // Signal bars change without a word from Windows.
        self.net = net::link();
        self.redraw_all();
        self.arm_clock();
    }

    fn on_foreground(&mut self) {
        // Explorer can show its bar again (e.g. around the Start menu).
        if self.mode == Mode::Real {
            explorer::rehide();
        }
        self.keep_ordinary();
        if self.tray.as_ref().is_some_and(|t| t.ensure_first()) {
            self.bars.iter_mut().for_each(Bar::raise_again);
        }
        self.check_explorer();
        self.refresh_hiding();
        self.keep_search_clear();
        // Also called as the front window moves: the rest is only for a new one.
        let front = winwatch::foreground();
        if front != self.front {
            self.front = front;
            self.raise_later();
            self.recheck_tray_settings();
            // Each app can keep its own language.
            self.refresh_lang();
        }
    }

    /// A window that Show desktop brought back on top of all others by
    /// mistake becomes an ordinary one again (see `ontop`).
    fn keep_ordinary(&mut self) {
        // Between two windows there is none in front for a moment.
        let Some(front) = winwatch::foreground() else { return };
        let desktop = monitors::is_desktop(&winwatch::class_of(HWND(front as *mut _)));
        let windows: Vec<ontop::Now> =
            self.tasks.handles().map(|h| ontop::Now { hwnd: h, topmost: ontop::is_topmost(h), minimised: winwatch::is_minimised(h) }).collect();
        let marked = self.ontop.look(unsafe { windows::Win32::System::SystemInformation::GetTickCount64() }, desktop, &windows);
        if marked.is_empty() {
            return;
        }
        log::debug(&format!("taskbar: {} window(s) left on top by Show desktop", marked.len()));
        // The frontmost first.
        let marked: Vec<isize> = winwatch::task_handles().into_iter().filter(|h| marked.contains(h)).collect();
        ontop::clear(&marked, Some(front));
    }

    /// Windows' Search, placed for Windows' hidden taskbar, would cover the
    /// dock on its screen: it goes just clear of it.
    fn keep_search_clear(&self) {
        winwatch::move_search(|panel| {
            let bar = self.bars.iter().find(|b| {
                let m = b.monitor.rect;
                panel.left < m.right && m.left < panel.right && panel.top < m.bottom && m.top < panel.bottom
            })?;
            let gap = (SEARCH_GAP_DIP * bar.monitor.scale).round() as i32;
            geometry::clear_of(panel, bar.area, bar.monitor.rect, bar.side, gap)
        });
    }

    fn on_displays_changed(&mut self) {
        let all = monitors::enumerate();
        let wanted = geometry::wanted_monitors(&all, self.cfg.monitors);
        let ids: Vec<String> = self.bars.iter().map(|b| b.monitor.id.clone()).collect();
        let (create, remove) = geometry::reconcile(&ids, &wanted);
        self.bars.retain(|b| !remove.contains(&b.monitor.id));
        for b in &mut self.bars {
            if let Some(m) = wanted.iter().find(|m| m.id == b.monitor.id) {
                b.monitor = m.clone();
            }
            if let Err(e) = b.place(&self.dev) {
                log::debug(&format!("taskbar place failed: {e}"));
            }
        }
        self.add_bars(create);
        self.keep_space();
        self.hover = None;
        // New scales need new icons, and a flyout may hang from a gone bar.
        self.icons.clear();
        self.flyout = None;
        self.peek = None;
        self.fading.clear();
        self.redraw_all();
        self.refresh_hiding();
        self.arm_live_speed();
        self.report_to_first_bar();
    }

    /// Windows' own pins changed: picks up new ones, drops unpinned ones.
    fn on_windows_pins(&mut self) {
        log::debug("taskbar: Windows' pins changed");
        self.load_pins();
        self.redraw_all();
    }

    /// Feeds the pins to the task list. The first time, they're imported
    /// from Windows' own taskbar; after that, apps pinned there since (from
    /// Start, say) join the dock's list (#30), and apps unpinned there leave
    /// it (#38). Both are saved to the config.
    fn load_pins(&mut self) {
        use crate::settings::edit::{save_key, toml_array};
        let started = std::time::Instant::now();
        let windows = pins::import_windows_pins();
        let known = pins::Known::new(pins::keys_for);
        let same = |a: &str, b: &str| known.same_app(a, b);
        let entries = match &self.cfg.pinned {
            None => windows.clone(),
            Some(list) => {
                let seen = self.cfg.windows_pins.as_deref().unwrap_or(list);
                // Only against what Windows really had, and not on an empty
                // read: that may be a failed one.
                let kept = match &self.cfg.windows_pins {
                    Some(before) if !windows.is_empty() => pins::drop_unpinned(list, &windows, before, same),
                    _ => list.clone(),
                };
                pins::merge_new_pins(&kept, &windows, seen, same)
            }
        };
        log::debug(&format!(
            "taskbar: pins {} -> {}, Windows has {}, seen {}",
            self.cfg.pinned.as_ref().map_or(0, Vec::len),
            entries.len(),
            windows.len(),
            self.cfg.windows_pins.as_ref().map_or(0, Vec::len)
        ));
        if self.cfg.pinned.as_ref() != Some(&entries) {
            if let Err(e) = save_key("taskbar", "pinned", &toml_array(&entries)) {
                log::debug(&format!("taskbar: {e}"));
            }
            self.cfg.pinned = Some(entries.clone());
        }
        // An empty read may be a failed one; keeping the old list then means
        // pins taken off the dock can't come back.
        if !windows.is_empty() && self.cfg.windows_pins.as_ref() != Some(&windows) {
            if let Err(e) = save_key("taskbar", "windows_pins", &toml_array(&windows)) {
                log::debug(&format!("taskbar: {e}"));
            }
            self.cfg.windows_pins = Some(windows);
        }
        self.tasks.set_pins(entries.iter().map(|e| known.keys(e)).collect());
        log::debug(&format!("taskbar: pins took {} ms", started.elapsed().as_millis()));
    }

    fn unwatch_tasks(&mut self) {
        if let Some(old) = self.watching.take() {
            winwatch::stop(HWND(old as *mut _));
            SHELL_MSG.set(0);
            pins::watch_windows_pins(0);
            net::watch(0);
        }
    }

    /// Window events go to the first bar; moves them when it changes.
    fn watch_tasks(&mut self) {
        let first = self.bars.first().map(|b| b.hwnd.0 as isize);
        if first == self.watching {
            return;
        }
        self.unwatch_tasks();
        if let Some(f) = first {
            SHELL_MSG.set(winwatch::start(HWND(f as *mut _)));
            pins::watch_windows_pins(f);
            net::watch(f);
            self.watching = first;
        }
        self.watch_numbers();
    }

    /// Win+1 to 9 are reported to the first bar too.
    fn watch_numbers(&mut self) {
        let Some(b) = self.bars.first().filter(|_| self.mode == Mode::Real) else { return };
        match &self.number_keys {
            Some(k) => k.report_to(b.hwnd),
            None => self.number_keys = numkeys::NumberKeys::start(b.hwnd).map_err(|e| log::debug(&format!("taskbar: {e}"))).ok(),
        }
    }

    fn on_notifications(&mut self, all: &[NotifItem]) {
        self.badges.update(all);
        self.saw_active();
        self.redraw_all();
    }

    /// The pointer is at `at` (px along dock `i`), or has left it: the icons
    /// grow or shrink.
    fn move_lens(&mut self, i: usize, at: Option<i32>) {
        let b = &mut self.bars[i];
        if b.hiding.place() != Place::Out {
            return;
        }
        let next = match at {
            Some(px) if self.cfg.zoom => lens::Lens { at: px as f32 / b.monitor.scale, on: true, ..b.lens },
            _ => lens::Lens { on: false, ..b.lens },
        };
        if next == b.lens {
            return;
        }
        let turned = next.on != b.lens.on;
        b.lens = next;
        if turned {
            unsafe {
                SetTimer(Some(b.hwnd), TIMER_LENS, lens::FRAME_MS, None);
            }
            // Come in over a gap between buttons, no part armed the leave
            // message: without it the dock stayed swollen against the
            // windows above it (#37) and kept a stale highlight.
            if next.on {
                track_leave(b.hwnd, TME_LEAVE);
            }
        } else if next.step(self.cfg.speed.pace()).is_none() {
            // Still coming in, the timer paints it.
            self.bars[i].repaint(&self.dev, &self.text, &self.theme);
        }
    }

    fn on_lens_timer(&mut self, i: usize) {
        let out = self.bars[i].hiding.place() == Place::Out;
        match self.bars[i].lens.step(self.cfg.speed.pace()).filter(|_| out) {
            Some(l) => {
                self.bars[i].lens = l;
                self.bars[i].draw_lens(&self.dev, &self.text, &self.theme);
            }
            None => unsafe {
                let _ = KillTimer(Some(self.bars[i].hwnd), TIMER_LENS);
            },
        }
    }

    /// Runs `f` on the task list and redraws when a button changed (a title
    /// alone changes nothing on the dock).
    fn update_tasks(&mut self, f: impl FnOnce(&mut TaskList) -> bool) {
        let (groups, active) = (self.tasks.groups().to_vec(), self.tasks.active());
        if f(&mut self.tasks) && (self.tasks.groups() != groups.as_slice() || self.tasks.active() != active) {
            log::debug(&format!("taskbar: {} buttons", self.tasks.groups().len()));
            self.redraw_all();
            self.refresh_flyout();
            self.refresh_peek();
            self.refresh_hiding();
        }
    }

    fn on_shell(&mut self, code: usize, lp: isize) {
        match tasks::shell_event(code, lp) {
            Some(ShellEvent::Created(w)) => {
                self.on_window(w);
                self.look_again();
            }
            Some(ShellEvent::Redraw(w)) => self.on_window(w),
            Some(ShellEvent::Destroyed(w)) => self.update_tasks(|t| t.remove(w)),
            // Our own dock, menus and flyouts coming forward change nothing.
            Some(ShellEvent::Activated(Some(h))) if self.is_ours(h) => {}
            Some(ShellEvent::Activated(w)) => {
                if let Some(h) = w {
                    winwatch::on_front(h);
                }
                self.read_if_new(&ShellEvent::Activated(w));
                self.update_tasks(|t| t.set_active(w));
                self.saw_active();
                self.redraw_all();
                self.look_again();
            }
            Some(ShellEvent::Flash(w)) => {
                self.read_if_new(&ShellEvent::Flash(w));
                let mut began = false;
                self.update_tasks(|t| {
                    began = t.flash(w);
                    began
                });
                if began {
                    self.show_flash(w);
                }
            }
            Some(ShellEvent::Language) => {
                // The front app may take its new language a moment later.
                self.refresh_lang();
                if let Some(b) = self.bars.first() {
                    unsafe {
                        SetTimer(Some(b.hwnd), TIMER_LANG, LANG_MS, None);
                    }
                }
            }
            None => {}
        }
    }

    /// Reads the window `e` tells of when it has no button yet.
    fn read_if_new(&mut self, e: &ShellEvent) {
        if let Some(w) = unheard_of(e, |h| self.tasks.window(h).is_some()) {
            self.on_window(w);
        }
    }

    /// Re-reads one window: it gains, keeps or loses its button.
    fn on_window(&mut self, w: isize) {
        let task = winwatch::task(HWND(w as *mut _));
        self.update_tasks(|t| match task {
            Some(tw) => t.upsert(tw),
            None => t.remove(w),
        });
    }

    /// The docks come in front a moment from now; asked again, later still.
    fn raise_later(&self) {
        if let Some(b) = self.bars.first() {
            unsafe {
                SetTimer(Some(b.hwnd), TIMER_RAISE, RAISE_MS, None);
            }
        }
    }

    /// Some apps (Discord, when opened from the tray) show a window first and
    /// ask for its button a moment later, which nobody is told about.
    fn look_again(&self) {
        if let Some(b) = self.bars.first() {
            unsafe {
                SetTimer(Some(b.hwnd), TIMER_LOOK, LOOK_MS, None);
            }
        }
    }

    fn on_look_timer(&mut self, hwnd: HWND) {
        unsafe {
            let _ = KillTimer(Some(hwnd), TIMER_LOOK);
        }
        let (come, gone) = self.tasks.differences(&winwatch::task_handles());
        for w in come.into_iter().chain(gone) {
            self.on_window(w);
        }
    }

    /// The window follows a dock that finished shrinking.
    fn on_anim_done(&mut self, key: isize) {
        let Some(i) = self.bars.iter().position(|b| b.hwnd.0 as isize == key) else { return };
        match self.bars[i].finish_shrink() {
            Ok(true) => self.redraw(i),
            Ok(false) => {}
            Err(e) => log::debug(&format!("taskbar resize failed: {e}")),
        }
    }

    fn bar_index(&self, hwnd: HWND) -> Option<usize> {
        self.bars.iter().position(|b| b.hwnd == hwnd)
    }

    /// A flyout asked to close (while the host was busy).
    fn on_close(&mut self, w: isize) {
        if self.flyout.as_ref().is_some_and(|f| f.flyout.hwnd.0 as isize == w) {
            self.on_flyout_left();
        }
    }

    fn on_message(&mut self, hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> Option<LRESULT> {
        if self.flyout.as_ref().is_some_and(|f| f.flyout.hwnd == hwnd) {
            return self.on_flyout(msg, wp, lp);
        }
        if self.peek.as_ref().is_some_and(|p| p.hwnd == hwnd) {
            return self.on_peek(msg, lp);
        }
        let i = self.bar_index(hwnd)?;
        if msg != 0 && msg == SHELL_MSG.get() {
            if wp.0 as u32 == HSHELL_GETMINRECT {
                return Some(self.min_rect(lp.0));
            }
            self.on_shell(wp.0, lp.0);
            return Some(LRESULT(0));
        }
        if is_explorer_news(msg, wp) {
            self.check_explorer();
            return Some(LRESULT(0));
        }
        // A click leaves the previews to what it opens.
        let clicked = matches!(msg, WM_LBUTTONUP | WM_MBUTTONUP | WM_RBUTTONUP);
        if clicked {
            self.close_peek();
        }
        let open_before = self.open_flyout();
        match msg {
            WM_TIMER if wp.0 == peekbar::TIMER_PEEK => self.on_peek_timer(i),
            WM_TIMER if wp.0 == peekbar::TIMER_AIM => self.on_aim_timer(i),
            WM_TIMER if wp.0 == TIMER_LENS => self.on_lens_timer(i),
            WM_APP_NUMBER => self.on_number(wp.0, lp.0 != 0),
            WM_APP_PINS => self.on_windows_pins(),
            WM_APP_NET => self.on_net_changed(),
            WM_TIMER if wp.0 == TIMER_NET => self.on_speed_timer(),
            WM_TIMER if wp.0 == TIMER_NET_LIVE => self.on_live_timer(),
            // The end of a drag isn't a click.
            WM_LBUTTONUP if self.end_press() => {}
            WM_CAPTURECHANGED => {
                self.end_press();
            }
            WM_TIMER if wp.0 == TIMER_LOOK => self.on_look_timer(hwnd),
            WM_TIMER if wp.0 == TIMER_RAISE => {
                unsafe {
                    let _ = KillTimer(Some(hwnd), TIMER_RAISE);
                }
                self.keep_ordinary();
                self.bars.iter_mut().for_each(Bar::raise);
            }
            WM_TIMER if wp.0 == TIMER_EXPLORER => self.on_explorer_timer(hwnd),
            WM_TIMER if wp.0 == TIMER_DEAD => self.on_dead_timer(hwnd),
            // The clock looks for layouts added or removed each minute.
            WM_TIMER if wp.0 == TIMER_LANG_WATCH => {
                // An input method changes its mode without a word.
                if lang::current_hkl() != self.lang_of || (self.cfg.ime && lang::types_with_ime(self.lang_of as u16)) {
                    self.refresh_lang();
                }
            }
            WM_TIMER if wp.0 == TIMER_LANG => {
                unsafe {
                    let _ = KillTimer(Some(hwnd), TIMER_LANG);
                }
                self.refresh_lang();
            }
            WM_TIMER if wp.0 == TIMER_SPACE => {
                unsafe {
                    let _ = KillTimer(Some(hwnd), TIMER_SPACE);
                }
                self.keep_space();
            }
            WM_TIMER if wp.0 == tuck::TIMER_EDGE => self.on_edge_timer(i),
            WM_TIMER if wp.0 == tuck::TIMER_AWAY => self.on_away_timer(i),
            WM_MOUSEMOVE if self.bars[i].hiding.place() != Place::Out => self.on_edge_touch(i),
            // Clicks on the edge aren't clicks on the tucked dock's buttons.
            WM_LBUTTONUP | WM_LBUTTONDBLCLK | WM_MBUTTONUP | WM_RBUTTONUP if self.bars[i].hiding.place() != Place::Out => {}
            WM_LBUTTONDOWN => {
                let (x, y) = point(lp);
                let hit = self.bars[i].hit(x, y);
                self.quick_was_open = matches!(hit, Some(BarHit::Battery | BarHit::Quick | BarHit::Sound)) && quick::is_open();
                self.start_was_open = hit == Some(BarHit::Start) && winwatch::start_is_open();
                self.search_was_open = hit == Some(BarHit::Search) && winwatch::search_is_open();
                self.on_press(i, x, y);
            }
            WM_MOUSEMOVE => {
                let (x, y) = point(lp);
                // Whatever the pointer is over, its leaving is heard (a part
                // also asks for the hover; this leaves that be).
                track_leave(self.bars[i].hwnd, TME_LEAVE);
                self.move_lens(i, Some(if self.side.is_vertical() { y } else { x }));
                if wp.0 & MK_LBUTTON.0 as usize == 0 {
                    self.press = None;
                } else if self.on_drag(i, x, y) {
                    return Some(LRESULT(0));
                }
                self.set_hover(i, self.bars[i].hit(x, y));
            }
            WM_MOUSELEAVE => self.on_bar_left(i),
            WM_MOUSEHOVER => self.on_bar_hover(i),
            WM_LBUTTONDBLCLK => {
                let (x, y) = point(lp);
                if let Some(BarHit::Tray(k)) = self.bars[i].hit(x, y) {
                    self.click_tray(i, k, msg);
                }
            }
            WM_LBUTTONUP => {
                self.tip.hide();
                let (x, y) = point(lp);
                match self.bars[i].hit(x, y) {
                    Some(BarHit::Tray(k)) => self.click_tray(i, k, msg),
                    Some(BarHit::Chevron) => self.toggle_overflow(i),
                    Some(h @ BarHit::Task(g)) => {
                        let anchor = self.bars[i].part_on_screen(h);
                        self.click_task(i, g, anchor);
                    }
                    Some(BarHit::More) => self.more_menu(i),
                    Some(BarHit::Lang) => self.lang_menu(i),
                    Some(BarHit::Net) => self.toggle_speed(i),
                    Some(BarHit::Start) if self.start_was_open => winwatch::close_start(),
                    Some(BarHit::Search) if self.search_was_open => winwatch::close_search(),
                    Some(h) => click(h, &self.tx, self.cfg.battery, self.quick_was_open),
                    None => {}
                }
            }
            WM_MBUTTONUP => {
                let (x, y) = point(lp);
                if let Some(BarHit::Task(g)) = self.bars[i].hit(x, y)
                    && let Some(group) = self.bar_groups(i).get(g).cloned()
                {
                    self.launch_group(&group);
                }
            }
            // Over the speaker the wheel always turns the volume, as on Windows' bar.
            WM_MOUSEWHEEL if self.cfg.wheel_volume || self.hover.is_some_and(|(_, p)| p == BarHit::Sound) => turn_volume((wp.0 >> 16) as u16 as i16),
            WM_RBUTTONUP => {
                self.tip.hide();
                let (x, y) = point(lp);
                match right_menu(self.bars[i].hit(x, y)) {
                    RightMenu::WinX => send_keys(&WIN_X),
                    RightMenu::Task(g) => self.task_menu(i, g),
                    RightMenu::Tray(k) => self.click_tray(i, k, msg),
                    RightMenu::Nothing => {}
                    RightMenu::Dock => self.dock_menu(i, x, y),
                }
            }
            WM_TIMER if wp.0 == TIMER_CLOCK => self.tick(),
            WM_TIMER if wp.0 == TIMER_FADE => self.drop_faded(),
            WM_APP_ANIM_DONE => self.on_anim_done(hwnd.0 as isize),
            WM_APP_TASKS => self.on_window(wp.0 as isize),
            WM_POWERBROADCAST if wp.0 as u32 == PBT_POWERSETTINGCHANGE => self.refresh_battery(),

            _ => return None,
        }
        // The dock never takes the focus, so a click on it doesn't close an
        // open menu by itself (#187).
        if clicked && left_open(open_before, self.open_flyout()) {
            self.close_flyout();
        }
        Some(LRESULT(0))
    }

    /// The window of the open menu or list, if any.
    fn open_flyout(&self) -> Option<isize> {
        self.flyout.as_ref().map(|f| f.flyout.hwnd.0 as isize)
    }

    fn set_hover(&mut self, i: usize, part: Option<BarHit>) {
        let key = self.bars[i].hwnd.0 as isize;
        let new = part.map(|p| (key, p));
        if new == self.hover {
            return;
        }
        self.hover = new;
        self.tip.hide();
        if new.is_some() {
            // Hover tracking ends with each hover: armed again per part.
            track_leave(self.bars[i].hwnd, TME_HOVER | TME_LEAVE);
        }
        self.bars[i].show_hover(part, &self.theme);
        self.peek_follows(i, part);
    }
}

/// Asks Windows for `WM_MOUSELEAVE` (and `WM_MOUSEHOVER` with `TME_HOVER`)
/// on dock window `hwnd`.
fn track_leave(hwnd: HWND, flags: TRACKMOUSEEVENT_FLAGS) {
    let mut t = TRACKMOUSEEVENT { cbSize: size_of::<TRACKMOUSEEVENT>() as u32, dwFlags: flags, hwndTrack: hwnd, dwHoverTime: 0 };
    unsafe {
        let _ = TrackMouseEvent(&mut t);
    }
}

/// Whether a menu open `before` a click is still there `after` it: the click
/// neither closed it nor opened another in its place.
fn left_open(before: Option<isize>, after: Option<isize>) -> bool {
    before.is_some() && before == after
}

/// How much one notch of the wheel turns the volume, as on Windows' own icon.
const VOLUME_PER_NOTCH: f32 = 0.02;
const WHEEL_NOTCH: f32 = 120.0;

/// The speaker level after the wheel turned by `delta`.
fn volume_after_wheel(level: f32, delta: i16) -> f32 {
    (level + f32::from(delta) / WHEEL_NOTCH * VOLUME_PER_NOTCH).clamp(0.0, 1.0)
}

/// The wheel turned over the dock; the island shows the new level.
fn turn_volume(delta: i16) {
    let Ok(audio) = crate::controls::audio::Audio::new() else { return };
    let Some((level, _)) = audio.volume() else { return };
    if let Err(e) = audio.set_volume(volume_after_wheel(level, delta)) {
        log::debug(&format!("taskbar: volume from the wheel failed: {e}"));
    }
}

/// The speaker's level and mute; `None` without one.
fn speaker() -> Option<Sound> {
    let (level, muted) = crate::controls::audio::Audio::new().ok()?.volume()?;
    Some(Sound::of(level, muted))
}

fn mic_muted() -> Option<bool> {
    crate::controls::audio::Audio::new().ok()?.mic_muted()
}

/// The keyboard language to show: `None` when off or with only one.
fn shown_lang(on: bool) -> Option<lang::LangLabel> {
    lang::worth_showing(on, lang::layouts()).then(lang::current).flatten()
}

/// The window an event tells of that has no button yet. A window can come
/// forward, or flash like a UAC prompt in the background, before Windows
/// says it was created, or without saying it at all (#205).
fn unheard_of(e: &ShellEvent, known: impl Fn(isize) -> bool) -> Option<isize> {
    let w = match e {
        ShellEvent::Activated(Some(w)) | ShellEvent::Flash(w) => *w,
        _ => return None,
    };
    (!known(w)).then_some(w)
}

fn click(h: BarHit, tx: &EventSender, battery: BatteryOpens, quick_was_open: bool) {
    let win = VK_LWIN.0;
    match h {
        BarHit::Start => winwatch::open_start(),
        BarHit::Search => winwatch::open_search(),
        BarHit::Clock => send_keys(&[win, u16::from(b'N')]),
        BarHit::Desktop => send_keys(&[win, u16::from(b'D')]),
        BarHit::Mic => crate::controls::system::open(tray::MIC_SETTINGS),
        BarHit::Battery | BarHit::Quick | BarHit::Sound => match battery {
            BatteryOpens::Island => tx.send(AppEvent::OpenControls),
            BatteryOpens::Windows => quick::toggle(quick_was_open),
        },
        BarHit::Task(_) | BarHit::More | BarHit::Tray(_) | BarHit::Chevron | BarHit::Lang | BarHit::Net => {}
    }
}

impl Drop for Host {
    /// Takes the bars down; in Real mode gives Windows' bar back, then
    /// ends the watchdog.
    fn drop(&mut self) {
        self.number_keys = None;
        // Apps' icons go back to Windows' bar alone before it returns.
        self.tray = None;
        self.tip.hide();
        self.peek = None;
        self.flyout = None;
        self.fading.clear();
        self.unwatch_power();
        if let Some(w) = self.watching.take() {
            winwatch::stop(HWND(w as *mut _));
            SHELL_MSG.set(0);
        }
        self.bars.clear();
        self.keeper = None;
        self.tx.send(AppEvent::WorkArea);
        if self.mode == Mode::Real
            && let Some(m) = self.marker.take().or_else(explorer::read_marker)
        {
            explorer::restore(&m, &self.held);
        }
        self.watchdog = None;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_window_that_flashes_or_comes_forward_before_it_has_a_button_is_read() {
        let known = |h: isize| h == 1;
        // A UAC prompt in the background only flashes (#205).
        assert_eq!(unheard_of(&ShellEvent::Flash(2), known), Some(2));
        assert_eq!(unheard_of(&ShellEvent::Activated(Some(2)), known), Some(2));
        assert_eq!(unheard_of(&ShellEvent::Flash(1), known), None, "it has its button");
        assert_eq!(unheard_of(&ShellEvent::Activated(None), known), None);
        assert_eq!(unheard_of(&ShellEvent::Redraw(2), known), None, "read anyway");
    }

    /// A preview dock goes from edge to edge in every shape (#108). A crash
    /// ends the test run. Run: cargo test live_the_dock_changes_edges -- --ignored
    #[test]
    #[ignore = "shows docks on screen for a while"]
    fn live_the_dock_changes_edges() {
        use crate::config::BarEdge::{Bottom, Left, Right, Top};
        use crate::config::BarShape;
        use windows::Win32::UI::WindowsAndMessaging::{DispatchMessageW, MSG, PM_REMOVE, PeekMessageW, TranslateMessage};
        let pump = |ms| {
            let until = std::time::Instant::now() + std::time::Duration::from_millis(ms);
            let mut m = MSG::default();
            while std::time::Instant::now() < until {
                while unsafe { PeekMessageW(&mut m, None, 0, 0, PM_REMOVE) }.as_bool() {
                    unsafe {
                        let _ = TranslateMessage(&m);
                        DispatchMessageW(&m);
                    }
                }
                std::thread::sleep(std::time::Duration::from_millis(5));
            }
        };
        let _queue = crate::ui_thread().unwrap();
        let dev = RenderDevice::new().unwrap();
        let (tx, _rx) = EventSender::new(HWND::default());
        let mut cfg = Config::default();
        cfg.taskbar.preview = true;
        for shape in [BarShape::Notch, BarShape::Island] {
            for hide in [false, true] {
                for (n, edge) in [Top, Bottom, Left, Top, Right, Top, Bottom].into_iter().enumerate() {
                    cfg.taskbar = TaskbarCfg { shape, edge, autohide: hide, ..cfg.taskbar.clone() };
                    sync(&cfg, &dev, &tx);
                    // Also changed again before it has settled.
                    pump(if n % 2 == 0 { 40 } else { 500 });
                    assert!(HOST.with_borrow(|h| h.as_ref().is_some_and(|h| !h.bars.is_empty())), "{shape:?} {edge:?}");
                }
            }
        }
        shutdown();
    }

    #[test]
    fn the_dock_timers_never_share_an_id() {
        let ids = [TIMER_CLOCK, TIMER_FADE, TIMER_EXPLORER, TIMER_LENS, TIMER_LOOK, TIMER_SPACE, TIMER_DEAD, TIMER_LANG, TIMER_NET, TIMER_LANG_WATCH, TIMER_NET_LIVE, TIMER_TRAY_MENU, TIMER_RAISE];
        let mut seen = std::collections::HashSet::new();
        assert!(ids.iter().all(|i| seen.insert(*i)), "{ids:?}");
        // Win+Space changes it without a reliable word from Windows (#37),
        // and it should show at once (#60).
        assert!(LANG_WATCH_MS <= 300);
    }

    #[test]
    fn only_a_real_dock_takes_over_at_startup() {
        assert!(takes_over(&TaskbarCfg { enabled: true, ..TaskbarCfg::default() }));
        assert!(!takes_over(&TaskbarCfg { enabled: true, preview: true, ..TaskbarCfg::default() }));
        assert!(!takes_over(&TaskbarCfg::default()));
    }

    #[test]
    fn right_click_on_start_opens_windows_quick_link_menu() {
        assert_eq!(right_menu(Some(BarHit::Start)), RightMenu::WinX);
        assert_eq!(right_menu(Some(BarHit::Task(2))), RightMenu::Task(2));
        assert_eq!(right_menu(Some(BarHit::More)), RightMenu::Nothing);
        assert_eq!(right_menu(None), RightMenu::Dock, "an empty part keeps the dock's menu");
        assert_eq!(right_menu(Some(BarHit::Clock)), RightMenu::Dock);
        assert_eq!(WIN_X, [VK_LWIN.0, b'X' as u16]);
    }

    #[test]
    fn a_click_on_the_dock_closes_only_a_menu_it_left_alone() {
        assert!(left_open(Some(1), Some(1)), "a click beside it: closes");
        assert!(!left_open(Some(1), Some(2)), "the click opened another menu");
        assert!(!left_open(Some(1), None), "the click closed it already");
        assert!(!left_open(None, Some(2)), "the click opened it");
    }

    #[test]
    fn the_wheel_turns_the_volume_two_percent_a_notch() {
        let near = |a: f32, b: f32| (a - b).abs() < 1e-4;
        assert!(near(volume_after_wheel(0.5, 120), 0.52));
        assert!(near(volume_after_wheel(0.5, -240), 0.46));
        // A touchpad's small steps move it as far as the fingers go.
        assert!(near(volume_after_wheel(0.5, 30), 0.505));
        assert_eq!(volume_after_wheel(0.99, 120), 1.0);
        assert_eq!(volume_after_wheel(0.01, -120), 0.0);
    }

    #[test]
    fn preview_never_hides_windows_taskbar() {
        let t = |enabled, preview| TaskbarCfg { enabled, preview, ..TaskbarCfg::default() };
        assert_eq!(mode_of(&t(true, true)), Some(Mode::Preview));
        assert_eq!(mode_of(&t(false, true)), Some(Mode::Preview));
        assert_eq!(mode_of(&t(true, false)), Some(Mode::Real));
        assert_eq!(mode_of(&t(false, false)), None);
    }

    #[test]
    fn changing_the_status_order_keeps_the_same_bars() {
        let base = TaskbarCfg::default();
        let changed = TaskbarCfg { status_order: vec![crate::config::StatusItem::Clock], ..base.clone() };
        assert!(same_bars(&base, &changed));
    }

    #[test]
    fn pins_redraw_but_size_shape_gap_and_edge_rebuild() {
        use crate::config::BarShape;
        let base = TaskbarCfg::default();
        assert!(same_bars(&base, &TaskbarCfg { pinned: Some(vec![]), ..base.clone() }));
        assert!(!same_bars(&base, &TaskbarCfg { height: 40.0, ..base.clone() }));
        assert!(!same_bars(&base, &TaskbarCfg { shape: BarShape::Island, gap: 0.0, ..base.clone() }));
        // A notch ignores the gap; an island moves with it.
        assert!(same_bars(&base, &TaskbarCfg { gap: 0.0, ..base.clone() }));
        let island = TaskbarCfg { shape: BarShape::Island, ..base.clone() };
        assert!(!same_bars(&island, &TaskbarCfg { gap: 0.0, ..island.clone() }));
        assert!(!same_bars(&base, &TaskbarCfg { edge: crate::config::BarEdge::Left, ..base.clone() }));
        // Turning auto-hide on or off moves windows, not the docks.
        assert!(same_bars(&base, &TaskbarCfg { autohide: false, ..base.clone() }));
    }
}
