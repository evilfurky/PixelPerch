//! App: owns config, devices, the island visual, panels and the tray; reacts
//! to window messages and `AppEvent`s on the UI thread.
//!
//! By default the closed island lets clicks through and opens on hover.
//! In click mode only the visible island takes clicks. The cursor poll
//! still follows the pointer between monitors.

use std::sync::mpsc::Receiver;

use windows::Foundation::Numerics::Vector2;
use windows::Win32::Foundation::{CloseHandle, HANDLE, HWND, LPARAM, LRESULT, POINT, WPARAM};
use windows::Win32::System::SystemInformation::GetTickCount64;
use windows::Win32::UI::Input::Ime::{GCS_COMPSTR, GCS_RESULTSTR, IME_COMPOSITION_STRING, ISC_SHOWUICOMPOSITIONWINDOW, ImmGetCompositionStringW, ImmGetContext, ImmReleaseContext};
use windows::Win32::UI::Input::KeyboardAndMouse::{GetCapture, ReleaseCapture, SetCapture, TME_LEAVE, TRACKMOUSEEVENT, TrackMouseEvent, VIRTUAL_KEY, VK_BACK, VK_LWIN};
use windows::Win32::UI::Shell::ShellExecuteW;
use windows::Win32::UI::WindowsAndMessaging::{
    GetCursorPos, HWND_TOPMOST, KillTimer, PostMessageW, RegisterWindowMessageW, SW_HIDE, SW_SHOWNOACTIVATE,
    SPI_SETDESKWALLPAPER, SW_SHOWNORMAL, SWP_NOACTIVATE, SWP_NOMOVE, SWP_NOSIZE, SetTimer, SetWindowPos, ShowWindow, WM_CAPTURECHANGED, WM_DISPLAYCHANGE, WM_DPICHANGED, WM_SETTINGCHANGE, WM_LBUTTONDOWN,
    WM_LBUTTONUP,
    DefWindowProcW, WM_CHAR, WM_CLIPBOARDUPDATE, WM_IME_COMPOSITION, WM_IME_ENDCOMPOSITION, WM_IME_SETCONTEXT, WM_IME_STARTCOMPOSITION, WM_CLOSE, WM_HOTKEY, WM_KEYDOWN, WM_MOUSEMOVE, WM_SYSCHAR, WM_SYSKEYUP, WM_MOUSEWHEEL, WM_MOUSEHWHEEL, WM_RBUTTONUP, WM_TIMER,
};
use windows::core::{HSTRING, Result, w};

use crate::i18n::{tr, trf};
use crate::config::{self, ClockDate, Config, ConfigHolder, Dodge, FollowMode};
use crate::events::{
    AppEvent, EventSender, WM_APP_ANIM_DONE, WM_APP_EVENT, WM_APP_FOREGROUND, WM_APP_FRAME, WM_APP_GPU_LOST, WM_APP_PICKER, WM_APP_PREVIEW, WM_APP_QUIT, WM_APP_SHOW, WM_APP_TRAY,
};
use crate::layout::{RectF, RectI, SizeClass, corner_radius, frame_rect, island_rect, island_size_dip};
use crate::log;
use crate::monitors::{self, MonitorInfo};

use crate::music::panel::MusicPanel;
use crate::panels::{Ctx, Panel, PanelId, panel_order};
use crate::popups::sources::{self, AudioWatch, BluetoothWatch, WifiWatch};
use crate::popups::volume_keys::{self, VolumeKeys};
use crate::setup::identity::Outcome;
use crate::popups::{self as popup, PopupKind, PopupQueue};
use crate::preview::{Preview, Signal};
use crate::presence::{HoverDwell, Presence, ToggleDecision, catch_zone, closed_click_through, hover_zone, opens_on_hover, presence, rest_size, toggle_action, unseen};
use crate::render::device::RenderDevice;
use crate::render::island::IslandVisual;
use crate::search::panel::SearchAction;
use crate::taskbar::{self, clock};
use crate::tools::{self, News, capture, picker::{self, Picked, Picker}};
use crate::ui::hit::{Action, HitRegion, drag_action, drag_out, hit_test};
use crate::ui::painter::{Align, Painter, TextCache, TextStyle, draw_on};
use crate::ui::tabs::{TAB_ROW_HEIGHT, TabSlide, TabWheel, draw_tabs, draw_update, step_tab};
use crate::ui::touch::{self, Lift, TouchDrag};
use crate::update::{self, Finished, Status};
use crate::window::tray::{Tray, TrayCommand};
use crate::window::hotkeys::{Hotkeys, JOBS, Job, Refused};
use crate::window::{foreground, overlay};

/// How strong the highlight under the pointer is (alpha of the text colour).
const HOVER_ALPHA: u8 = 0x1C;

const TIMER_COLLAPSE: usize = 1;
const TIMER_POLL: usize = 2;
const TIMER_POPUP: usize = 3;
/// Twice a second while the open panel shows something that moves (seek bar, lyrics).
const TIMER_TICK: usize = 4;
/// Waits after a clipboard change before reading it, so the copying app
/// can finish writing (reading at once makes its write fail).
const TIMER_CLIP: usize = 5;
const CLIP_SETTLE_MS: u32 = 150;
/// Windows' volume popup can come a little after ours.
const OSD_AWAY_MS: u64 = 2500;
/// The idle island's clock moves on.
const TIMER_IDLE: usize = 6;
/// Now and then, with "Change every day" on: is there a new wallpaper?
const TIMER_DAILY: usize = 7;
/// The file preview follows the selection.
const TIMER_PREVIEW: usize = 8;
/// The island closes before a screenshot asked for in it.
const TIMER_SHOT: usize = 9;
const SHOT_WAIT_MS: u32 = 450;
const GLYPH_UPDATE: char = '\u{E896}';
const GLYPH_BELL: char = '\u{EA8F}';
pub const GLYPH_BELL_OFF: char = '\u{E7ED}';
/// Windows have settled after another one came to the front.
const TIMER_SETTLE: usize = 11;
const SETTLE_MS: u32 = 400;
/// A browser can finish going fullscreen late: look again a few times after
/// each window event, then rest.
const TIMER_RECHECK: usize = 12;
const RECHECK_MS: u32 = 500;
const RECHECK_LOOKS: u32 = 6;
/// Asks again for keys another program had.
const TIMER_KEYS: usize = 10;
/// A second look at the work area: Windows can finish moving it a little later.
const TIMER_AREA: usize = 13;
/// Windows has changed its colours: a look at the accent once they have settled.
const TIMER_ACCENT: usize = 15;
/// The graphics device is gone: starts again once there is one (#189).
const TIMER_GPU: usize = 17;
const GPU_CHECK_MS: u32 = 2000;
/// The island has been closed for a while: spare memory goes back.
const TIMER_REST: usize = 16;
/// How long after it closes (and after the start).
const REST_MS: u32 = 15_000;
const ACCENT_WAIT_MS: u32 = 300;
/// One-shot timer for the next synced lyric line on the closed island.
const TIMER_LYRIC: usize = 18;
/// The pointer moving over a scrolling tab wakes its bar this often at most (ms).
const BAR_WAKE_MS: u64 = 500;
const AREA_AGAIN_MS: u32 = 400;
/// Room between a bar along the top and the island below it (DIP): more
/// than a dock grows under the pointer.
const BAR_CLEAR_DIP: f32 = 6.0;
/// How far below such a bar the closed island catches the pointer (DIP).
const BAR_CATCH_DIP: f32 = 30.0;
/// How near the top edge the pointer makes a hidden island look again (DIP).
const HIDDEN_RECHECK_BAND_DIP: f32 = 40.0;
const DAILY_MS: u32 = 30 * 60_000;
/// The idle island while a timer runs.
const COUNTDOWN_MS: u32 = 1000;
/// The idle island's text (DIP), and the gap between time and day.
const IDLE_TEXT: f32 = 12.5;
const IDLE_GAP: f32 = 8.0;
/// Room kept at each end of the closed clock.
const IDLE_PAD: f32 = 8.0;
/// The clock gets this much smaller at most before the day is left out.
const IDLE_MIN_SCALE: f32 = 0.82;
/// Pointer travel (DIP) with the button down that turns a click into a drag.
const DRAG_START_DIP: f32 = 6.0;
/// Live activity on the closed island: art at the left, bars at the right (DIP).
const LIVE_ART: f32 = 22.0;
const LIVE_BARS_W: f32 = 19.5;
const LIVE_BARS_H: f32 = 14.0;
const LIVE_PAD: f32 = 7.0;
const WM_INPUT: u32 = 0x00FF;
const WM_POWERBROADCAST: u32 = 0x0218;
/// Cursor poll while the island is visible: hover dwell and monitor follow.
const POLL_MS: u32 = 100;
/// From Win32_UI_Controls; defined here to avoid pulling in that whole feature.
const WM_MOUSELEAVE: u32 = 0x02A3;
/// One wheel notch: a finger's swipe turns the tabs by this much.
const WHEEL_NOTCH: i32 = 120;
/// Content fades: out fast when closing, in once the shape has mostly grown.
const FADE_OUT_MS: i64 = 90;
const FADE_IN_MS: i64 = 160;
const FADE_IN_DELAY_MS: i64 = 90;

pub struct App {
    pub cfg: ConfigHolder,
    started: std::time::Instant,
    /// The graphics device is gone, and a new start waits for one.
    gpu_lost: bool,
    config_text: String,
    tx: EventSender,
    rx: Receiver<AppEvent>,
    dev: RenderDevice,
    visual: IslandVisual,
    /// The music's colour the island is tinted with, while it plays.
    tinted: Option<crate::config::Rgba>,
    /// Whether the island is solid now (see `solid_closed`).
    solid_now: bool,
    text: TextCache,
    monitor: MonitorInfo,
    monitor_count: usize,
    size: SizeClass,
    presence: Presence,
    dwell: HoverDwell,
    /// Where the window currently is (physical px).
    window_rect: RectI,
    /// Where the island is heading (physical px).
    target_rect: RectI,
    /// An interrupted spring also posts a completion. Only the last one can restore the clip.
    shape_animations: usize,
    shrinking: bool,
    /// Where the island may sit: the screen less any bar along its top.
    area: RectI,
    /// The strip Windows keeps free for the island, when it does (#28).
    reserved: Option<RectI>,
    paused: bool,
    /// Search was called over a fullscreen app: until it closes, that app
    /// doesn't hide the island.
    over_fullscreen: bool,
    polling: bool,
    tracking_leave: bool,
    collapse_pending: bool,
    panels: Vec<Box<dyn Panel>>,
    active: usize,
    hits: Vec<HitRegion>,
    /// What the pointer is over in the open island, lit by the compositor.
    hover: crate::ui::hover::Hover,
    /// Where the wheel is taking the open tab's scroll, and the display's beat
    /// that moves it (only while it moves).
    glide: crate::ui::glide::Glide,
    frames: Option<crate::ui::glide::Frames>,
    last_frame: Option<std::time::Instant>,
    /// Where the glide was when the tab was last drawn.
    glide_drawn: f32,
    /// How the open tab scrolls, from its last drawing, and where its bar is.
    scroll: Option<crate::ui::scroll::ScrollInfo>,
    /// The bar being dragged: how far into the thumb it was taken.
    bar_drag: Option<f32>,
    bar_shown: Option<RectF>,
    /// When the bar last woke (ms): moving over the tab wakes it at most this often.
    bar_woke: u64,
    /// The seek bar being dragged (DIP rect), while the button is down.
    /// A slider or seek bar being dragged: its rect and its action.
    dragging: Option<(RectF, Action)>,
    /// Looks left before the re-check timer stops.
    recheck_looks: u32,
    /// A tab pressed in the top row: which, where, and whether it has moved.
    tab_drag: Option<(PanelId, f32, bool)>,
    /// Something that can be dragged out is pressed (DIP point): moving
    /// 6 DIP does this.
    press: Option<(f32, f32, Action)>,
    /// The wheel over the tabs (or sideways) going from tab to tab.
    tab_wheel: TabWheel,
    tab_slide: TabSlide,
    /// A finger on the open island, from touch-down to lift.
    touch: Option<TouchDrag>,
    /// The active panel follows the pointer until the button is up.
    pressed_in: bool,
    /// The first half of a character that comes in two.
    half_char: Option<u16>,
    /// What a keyboard that composes (Vietnamese Telex, Chinese, Japanese) is
    /// still putting together, as typed into the field so far.
    ime_typed: String,
    popups: PopupQueue,
    /// Popups that wait until the island can show them.
    waiting: Vec<PopupKind>,
    audio: Option<AudioWatch>,
    bluetooth: Option<BluetoothWatch>,
    /// Wi-Fi networks joined and left, while their popup is on (#74).
    wifi: Option<WifiWatch>,
    /// Holds the volume keys so only the notch shows the volume popup.
    volume_keys: Option<VolumeKeys>,
    /// Opened from elsewhere: give the pointer until this tick (ms) to arrive.
    held_until: Option<u64>,
    brightness: Option<windows::Win32::System::Power::HPOWERNOTIFY>,
    /// The first brightness broadcast after registering is the current value.
    brightness_primed: bool,
    caps_registered: bool,
    hotkeys: Hotkeys,
    refused: Refused,
    preview: Option<Preview>,
    picker: Option<Picker>,
    /// The screenshot waiting for the island to close is of the whole screen.
    shot_whole: bool,
    /// The wallpaper section a new picture comes from every day.
    daily_from: Option<crate::wallpaper::sources::Section>,
    /// The calendar was opened for want of music, not picked.
    stood_in: bool,
    tray: Tray,
    taskbar_created: u32,
    /// Single-instance mutex; released early on Restart.
    mutex: HANDLE,
}

/// Corner radius (px), whether the top is flush with the screen edge, and
/// shoulder width (px) for a state.
/// Whether an event that changed the panels needs the island redrawn. The slim
/// line only shows the music colour, so it redraws just when that changes.
fn needs_redraw(size: SizeClass, changed: bool, before: Option<crate::config::Rgba>, after: Option<crate::config::Rgba>) -> bool {
    changed && (size != SizeClass::Slim || before != after)
}

fn shape_of(island: &crate::config::IslandCfg, size: SizeClass, scale: f32) -> (f32, Option<crate::render::shoulder::Edge>, f32) {
    let hang = island.shape == crate::config::Shape::Hanging || size == SizeClass::Slim;
    let edge = hang.then_some(crate::render::shoulder::Edge::Top);
    (corner_radius(island, size, scale), edge, crate::layout::shoulder_dip(island, size) * scale)
}

/// Whether the island brings its window in front of other topmost windows
/// at `size`: open or with a popup, a top bar shown since (a dock sliding
/// out, Windows' taskbar) would cover it, but never over a game (#37).
fn comes_to_front(size: SizeClass, game_holds_screen: bool) -> bool {
    !game_holds_screen && (size == SizeClass::Expanded || size.is_popup())
}

/// What fills the closed island between the cover and the bars while
/// something plays.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum LiveMiddle {
    Title,
    Clock,
    Empty,
}

/// The wider island shows the song; the narrow one the time, if chosen (#57).
fn live_middle(size: SizeClass, clock: bool) -> LiveMiddle {
    match (size, clock) {
        (SizeClass::Music, _) => LiveMiddle::Title,
        (_, true) => LiveMiddle::Clock,
        (_, false) => LiveMiddle::Empty,
    }
}

/// Between the cover and the moving bars: where the song's title goes.
fn live_title_area(full: RectF) -> RectF {
    const GAP: f32 = 9.0;
    let x = full.x + LIVE_PAD + LIVE_ART + GAP;
    let end = full.x + full.w - LIVE_PAD - 4.0 - LIVE_BARS_W - GAP;
    RectF { x, w: (end - x).max(0.0), ..full }
}

/// The subtitle line on the wider closed music island: the active lyric when
/// available, otherwise the artist.
fn live_subtitle(l: &crate::panels::Live) -> &str {
    l.lyric.as_deref().filter(|s| !s.is_empty()).unwrap_or(&l.artist)
}

/// One-shot wait (ms) until the closed island's next lyric line, only while
/// closed in `SizeClass::Music`, visible, not paused, and playing.
fn closed_lyric_delay(size: SizeClass, paused: bool, presence: Presence, live: Option<&crate::panels::Live>) -> Option<u32> {
    if size != SizeClass::Music || paused || presence == Presence::Hidden {
        return None;
    }
    live.filter(|l| l.playing)?.next_lyric_ms
}

/// The song's title over its artist (or current synced lyric), each cut short with "…".
fn draw_live_title(p: &mut Painter, area: RectF, l: &crate::panels::Live, theme: &crate::config::Theme) {
    let mid = area.y + area.h / 2.0;
    let title = TextStyle { size: 12.0, weight: 600, color: theme.text, ..TextStyle::default() };
    let sub = live_subtitle(l);
    if sub.is_empty() {
        p.text(&l.title, RectF { y: mid - 8.0, h: 16.0, ..area }, &title);
        return;
    }
    p.text(&l.title, RectF { y: mid - 15.0, h: 15.0, ..area }, &title);
    let artist = TextStyle { size: 11.0, color: theme.subtext, ..TextStyle::default() };
    p.text(sub, RectF { y: mid, h: 14.0, ..area }, &artist);
}

/// The unread count on the closed island (#73): small, in the accent colour.
const STRIP_BADGE_H: f32 = 13.0;
const STRIP_BADGE_TEXT: f32 = 8.5;
/// Dark text on the accent, as on the island's accent buttons.
const STRIP_BADGE_INK: crate::config::Rgba = crate::config::Rgba(0x10, 0x10, 0x12, 0xFF);

/// A badge whose text is `text_w` wide, from `x`, centred on the line at `mid`.
fn strip_badge_rect(x: f32, mid: f32, text_w: f32) -> RectF {
    let w = (text_w + 6.0).max(STRIP_BADGE_H);
    RectF { x, y: mid - STRIP_BADGE_H / 2.0, w, h: STRIP_BADGE_H }
}

fn strip_badge_style() -> TextStyle {
    TextStyle { size: STRIP_BADGE_TEXT, weight: 700, color: STRIP_BADGE_INK, align: Align::Center, ..TextStyle::default() }
}

/// What the closed island says beside the time. In focus a struck-out bell
/// takes the place of the unread count: a number going up is a notification
/// too.
fn strip_indicators(panels: &[Box<dyn Panel>], theme: &crate::config::Theme) -> Vec<crate::panels::StripIndicator> {
    let focus = crate::focus::on();
    let bell = focus.then(|| crate::panels::StripIndicator { glyph: GLYPH_BELL_OFF, color: theme.subtext, badge: None });
    let rest = panels.iter().filter(|p| !(focus && p.id() == PanelId::Notifications)).filter_map(|p| p.strip_indicator());
    // A reminder that was missed comes first.
    rest.chain(bell).collect()
}

/// How wide an indicator is drawn: `glyph_w` for a glyph, else its badge.
fn indicator_width(p: &mut Painter, ind: &crate::panels::StripIndicator, glyph_w: f32) -> f32 {
    match &ind.badge {
        Some(n) => strip_badge_rect(0.0, 0.0, p.text_width(n, &strip_badge_style()).ceil()).w,
        None => glyph_w,
    }
}

/// An indicator in `slot`: its glyph at `size`, or its count as a badge.
fn draw_indicator(p: &mut Painter, ind: &crate::panels::StripIndicator, slot: RectF, size: f32, accent: crate::config::Rgba) {
    match &ind.badge {
        Some(n) => {
            let st = strip_badge_style();
            let r = strip_badge_rect(slot.x, slot.y + slot.h / 2.0, p.text_width(n, &st).ceil());
            p.round_rect(r, STRIP_BADGE_H / 2.0, accent);
            p.text(n, r, &st);
        }
        None => p.icon(ind.glyph, slot, size, ind.color),
    }
}

/// The closed island with nothing going on: the time, the day (or what is
/// left of a running timer), and a dot for unread notifications.
fn draw_idle(p: &mut Painter, area: RectF, theme: &crate::config::Theme, date: ClockDate, dot: Option<crate::panels::StripIndicator>, countdown: Option<String>, scale: f32) {
    let time = clock::clock_text().0;
    let soft_color = if countdown.is_some() { theme.accent } else { theme.subtext };
    let day = countdown.unwrap_or_else(|| clock::day_text(date));
    let base_text = IDLE_TEXT * scale;
    let base_gap = IDLE_GAP * scale;
    let base_pad = IDLE_PAD * scale;
    let bold = TextStyle { size: base_text, weight: 600, color: theme.text, ..TextStyle::default() };
    let soft = TextStyle { size: base_text, color: soft_color, ..TextStyle::default() };
    let mark = match &dot {
        Some(d) => indicator_width(p, d, 12.0 * scale) + 2.0,
        None => 0.0,
    };
    let width = |p: &mut Painter, s: &str, st: &TextStyle| p.text_width(s, st).ceil() + 1.0;
    let (tw, dw) = (width(p, &time, &bold), if day.is_empty() { 0.0 } else { width(p, &day, &soft) });
    // Longer words in some languages: smaller, then without the day (#47).
    let (k, show_day) = idle_fit_scaled(area.w, tw, dw, mark, base_gap, base_pad);
    let (bold, soft) = (TextStyle { size: base_text * k, ..bold }, TextStyle { size: base_text * k, ..soft });
    let tw = width(p, &time, &bold);
    let (gap, dw) = if show_day { (base_gap * k, width(p, &day, &soft)) } else { (0.0, 0.0) };
    let x = area.x + ((area.w - tw - gap - dw - mark) / 2.0).max(base_pad);
    p.text(&time, RectF { x, y: area.y, w: tw, h: area.h }, &bold);
    if show_day {
        p.text(&day, RectF { x: x + tw + gap, y: area.y, w: dw, h: area.h }, &soft);
    }
    if let Some(d) = dot {
        draw_indicator(p, &d, RectF { x: x + tw + gap + dw + 2.0, y: area.y, w: mark - 2.0, h: area.h }, 9.0 * scale, theme.accent);
    }
}

/// How the closed clock fits in `w`: the text's scale, and whether the day
/// still shows. `tw` and `dw` are the time's and day's widths at full size.
fn idle_fit(w: f32, tw: f32, dw: f32, mark: f32) -> (f32, bool) {
    idle_fit_scaled(w, tw, dw, mark, IDLE_GAP, IDLE_PAD)
}

fn idle_fit_scaled(w: f32, tw: f32, dw: f32, mark: f32, gap: f32, pad: f32) -> (f32, bool) {
    let room = w - 2.0 * pad;
    // Only the time is wanted (#163).
    if dw <= 0.0 {
        return ((room / (tw + mark)).min(1.0), false);
    }
    let all = tw + gap + dw + mark;
    if all <= room {
        return (1.0, true);
    }
    let k = room / all;
    if k >= IDLE_MIN_SCALE {
        return (k, true);
    }
    ((room / (tw + mark)).min(1.0), false)
}

fn make_panel(id: PanelId, tx: &EventSender) -> Box<dyn Panel> {
    match id {
        PanelId::Music => Box::new(MusicPanel::new(tx.clone())),
        PanelId::Ai => Box::new(crate::ai::panel::AiPanel::default()),
        PanelId::Calendar => Box::new(crate::calendar::panel::CalendarPanel::new(tx)),
        PanelId::Todo => Box::new(crate::todo::panel::TodoPanel::new()),
        PanelId::Notes => Box::new(crate::notes::panel::NotesPanel::new()),
        PanelId::Shelf => Box::new(crate::shelf::panel::ShelfPanel::new()),
        PanelId::ScreenTime => Box::new(crate::screentime::panel::TimePanel::new()),
        PanelId::Widgets => Box::new(crate::widgets::panel::WidgetsPanel::new()),
        PanelId::Wallpapers => Box::new(crate::wallpaper::panel::WallPanel::new()),
        PanelId::Search => Box::new(crate::search::panel::SearchPanel::new()),
        PanelId::Tools => Box::new(tools::panel::ToolsPanel::new()),
        PanelId::TaskMgr => Box::new(crate::taskmgr::panel::TaskPanel::new()),
        PanelId::Clipboard => Box::new(crate::clipboard::panel::ClipPanel::new()),
        PanelId::Notifications => Box::new(crate::notifications::panel::NotifPanel::new(tx)),
        PanelId::Controls => Box::new(crate::controls::panel::ControlsPanel::new()),
    }
}

/// The tab the island opens on: a notification's own while one shows.
fn tab_on_open(popup: Option<&PopupKind>, ids: &[PanelId], active: usize) -> usize {
    match popup {
        Some(PopupKind::Notification { .. }) => ids.iter().position(|i| *i == PanelId::Notifications).unwrap_or(active),
        _ => active,
    }
}

/// The app (its id and name) a click on `popup` opens: a notification's,
/// when known.
fn app_of_popup(popup: Option<&PopupKind>) -> Option<(&str, &str)> {
    match popup {
        Some(PopupKind::Notification { aumid, app, .. }) if !aumid.is_empty() => Some((aumid, app)),
        _ => None,
    }
}

fn panel_ids(cfg: &Config) -> Vec<PanelId> {
    // The dock's battery opens Windows' quick settings instead.
    let windows_quick = cfg.taskbar.enabled && cfg.taskbar.battery == crate::config::BatteryOpens::Windows;
    let order: Vec<PanelId> = panel_order(&cfg.panels).into_iter().filter(|id| !(windows_quick && *id == PanelId::Controls)).collect();
    if order.is_empty() { vec![PanelId::Music] } else { order }
}

/// Whether the tray icon shows: the setting, or the dock is off. With the
/// dock off there is no other menu, so the icon is the way to Settings,
/// Pause, Restart and Quit. A preview dock counts as on: its menu is there.
/// Without it, a right-click on the island (or the dock) has its menu.
fn tray_visible(cfg: &Config) -> bool {
    cfg.general.show_tray_icon
}

/// Builds panels in config order, reusing existing ones (they keep their
/// state and background services).
fn arrange_panels(ids: &[PanelId], mut old: Vec<Box<dyn Panel>>, tx: &EventSender) -> Vec<Box<dyn Panel>> {
    ids.iter()
        .map(|id| match old.iter().position(|p| p.id() == *id) {
            Some(i) => old.swap_remove(i),
            None => make_panel(*id, tx),
        })
        .collect()
}

fn read_config_text() -> String {
    std::fs::read_to_string(config::config_path()).unwrap_or_default()
}

impl App {
    pub fn new(cfg: Config, tx: EventSender, rx: Receiver<AppEvent>, mutex: HANDLE) -> Result<Self> {
        let hwnd = tx.hwnd();
        let dev = RenderDevice::new()?;
        let mut visual = IslandVisual::new(&dev, hwnd)?;
        visual.content_from_island();
        visual.set_theme(cfg.active_theme())?;
        let monitor = choose_monitor(&cfg).unwrap_or(MonitorInfo {
            id: String::new(),
            rect: RectI { left: 0, top: 0, right: 1920, bottom: 1080 },
            scale: 1.0,
            primary: true,
        });
        let tray = Tray::add(hwnd, tray_visible(&cfg));
        let taskbar_created = unsafe { RegisterWindowMessageW(w!("TaskbarCreated")) };
        crate::calendar::feeds::set_notes(cfg.calendar.notes);
        crate::music::session::set_player(&cfg.music.player);
        let panels = arrange_panels(&panel_ids(&cfg), Vec::new(), &tx);
        config::watch::spawn(config::data_dir(), tx.clone());
        crate::render::lost::tell(hwnd);
        let mut app = App {
            started: std::time::Instant::now(),
            gpu_lost: false,
            cfg: ConfigHolder { current: cfg },
            config_text: read_config_text(),
            tx,
            rx,
            dev,
            visual,
            tinted: None,
            solid_now: false,
            text: TextCache::default(),
            monitor,
            monitor_count: monitors::enumerate().len(),
            size: SizeClass::Collapsed,
            presence: Presence::Normal,
            dwell: HoverDwell::default(),
            window_rect: RectI::default(),
            target_rect: RectI::default(),
            shape_animations: 0,
            shrinking: false,
            area: RectI::default(),
            reserved: None,
            paused: false,
            over_fullscreen: false,
            polling: false,
            tracking_leave: false,
            collapse_pending: false,
            panels,
            active: 0,
            hits: Vec::new(),
            hover: Default::default(),
            glide: Default::default(),
            frames: None,
            last_frame: None,
            glide_drawn: 0.0,
            scroll: None,
            bar_drag: None,
            bar_shown: None,
            bar_woke: 0,
            dragging: None,
            recheck_looks: 0,
            tab_drag: None,
            press: None,
            tab_wheel: TabWheel::default(),
            tab_slide: TabSlide::default(),
            touch: None,
            pressed_in: false,
            half_char: None,
            ime_typed: String::new(),
            popups: PopupQueue::default(),
            waiting: Vec::new(),
            audio: None,
            bluetooth: None,
            wifi: None,
            volume_keys: None,
            held_until: None,
            brightness: None,
            brightness_primed: false,
            caps_registered: false,
            hotkeys: Hotkeys::default(),
            refused: Refused::default(),
            preview: None,
            picker: None,
            shot_whole: false,
            daily_from: None,
            stood_in: false,
            tray,
            taskbar_created,
            mutex,
        };
        app.resize_content()?;
        taskbar::sync(&app.cfg.current, &app.dev, &app.tx);
        app.update_foreground_watch();
        app.presence = app.compute_presence();
        app.place(app.rest_size(), false)?;
        app.redraw();
        app.apply_visibility();
        app.update_sources();
        popup::osd::watch();
        app.tell_tabs();
        crate::shelf::drop::accept(hwnd, app.tx.clone());
        if let Err(e) = crate::clipboard::watch::listen(hwnd) {
            log::debug(&format!("clipboard listener failed: {e}"));
        }
        crate::focus::look(app.tx.clone());
        app.apply_autostart();
        app.look_at_wallpaper(false);
        match update::finish() {
            Some(Finished::New) => app.note(GLYPH_UPDATE, tr("Updated"), &trf("This is PixelPerch {}", &[&env!("CARGO_PKG_VERSION")])),
            Some(Finished::Not) => app.push_popup(PopupKind::Error(tr("The update couldn't be put in place. Nothing has changed.").into())),
            None => {}
        }
        Ok(app)
    }

    /// Starts/stops popup sources to match `popups.*` flags.
    fn update_sources(&mut self) {
        let p = self.cfg.current.popups.clone();
        let hwnd = self.hwnd();
        let t = &self.cfg.current.taskbar;
        if p.volume || p.mic || (t.enabled && t.mic) {
            if self.audio.is_none() {
                self.audio = AudioWatch::new(self.tx.clone())
                    .inspect_err(|e| log::debug(&format!("audio watch failed: {e}")))
                    .ok();
            }
        } else {
            self.audio = None;
        }
        if p.caps_lock != self.caps_registered {
            if p.caps_lock {
                self.caps_registered = sources::register_caps_lock(hwnd).is_ok();
            } else {
                sources::unregister_caps_lock();
                self.caps_registered = false;
            }
        }
        if p.brightness && self.brightness.is_none() {
            self.brightness_primed = false;
            self.brightness = sources::register_brightness(hwnd);
        } else if !p.brightness {
            if let Some(h) = self.brightness.take() {
                sources::unregister_brightness(h);
            }
        }
        if p.bluetooth || p.bluetooth_gone {
            if self.bluetooth.is_none() {
                self.bluetooth = BluetoothWatch::new(self.tx.clone())
                    .inspect_err(|e| log::debug(&format!("bluetooth watch failed: {e}")))
                    .ok();
            }
        } else {
            self.bluetooth = None;
        }
        if p.wifi {
            if self.wifi.is_none() {
                self.wifi = WifiWatch::new(self.tx.clone()).inspect_err(|e| log::debug(&format!("wifi watch failed: {e}"))).ok();
            }
        } else {
            self.wifi = None;
        }
        if p.volume {
            if self.volume_keys.is_none() {
                self.volume_keys = VolumeKeys::start().inspect_err(|e| log::debug(e)).ok();
            }
        } else {
            self.volume_keys = None;
        }
        self.update_volume_keys();
        self.update_daily();
        self.rest_later();
        update::sync(self.cfg.current.general.updates, &self.tx);
        self.update_hotkeys();
        if !self.cfg.current.preview.enabled {
            self.preview = None;
        } else if self.preview.is_none() {
            self.preview = Some(Preview::start(self.tx.clone(), TIMER_PREVIEW));
        }
    }

    /// Asks Windows for the keys in the settings.
    fn update_hotkeys(&mut self) {
        let hwnd = self.hwnd();
        let mut refused = Vec::new();
        for job in JOBS {
            let has = |id| self.panels.iter().any(|p| p.id() == id);
            let key = match job {
                Job::Search if has(PanelId::Search) => self.cfg.current.search.key,
                Job::Screenshot if has(PanelId::Tools) => self.cfg.current.screenshots.key,
                Job::ToggleIsland => self.cfg.current.island.key,
                _ => Default::default(),
            };
            if !self.hotkeys.set(hwnd, job, key) {
                refused.push(key);
            }
        }
        for key in self.refused.note(&refused) {
            self.push_popup(PopupKind::Error(trf("{} is taken by another app. Pick other keys in Settings.", &[&key])));
        }
        unsafe {
            match self.refused.wait() {
                Some(ms) => {
                    SetTimer(Some(hwnd), TIMER_KEYS, ms, None);
                }
                None => {
                    let _ = KillTimer(Some(hwnd), TIMER_KEYS);
                }
            }
        }
    }

    fn toggle_island(&mut self) {
        match toggle_action(self.size == SizeClass::Expanded, self.paused) {
            ToggleDecision::Collapse => self.collapse(),
            ToggleDecision::Expand if self.presence != Presence::Hidden => {
                self.open_from_closed();
                if self.size == SizeClass::Expanded {
                    self.held_until = Some(Self::now_ms() + DOCK_HOLD_MS);
                }
            }
            ToggleDecision::Expand | ToggleDecision::Ignore => {}
        }
    }

    /// The search key: opens the Search tab ready to type, or closes it.
    fn toggle_search(&mut self) {
        let Some(idx) = self.panels.iter().position(|p| p.id() == PanelId::Search) else { return };
        if self.size == SizeClass::Expanded && self.active == idx && self.panels[idx].holds_open() {
            self.collapse();
            return;
        }
        if calls_over_fullscreen(self.paused, self.presence, crate::monitors::game_holds_screen()) {
            self.over_fullscreen = true;
            self.on_foreground();
        }
        if self.show_tab(PanelId::Search) {
            self.panel_action(&Action::Search(SearchAction::Focus));
        } else {
            self.give_back_fullscreen();
        }
    }

    /// Search over a fullscreen app has closed: the island hides from it again.
    fn give_back_fullscreen(&mut self) {
        if std::mem::take(&mut self.over_fullscreen) {
            self.on_foreground();
        }
    }

    /// The screenshot key, or the Tools tab once the island has closed.
    fn take_shot(&mut self, whole: bool) {
        // Pressed again: never mind.
        if self.picker.take().is_some() {
            return;
        }
        let at = if whole { self.monitor.rect } else { capture::whole() };
        let grabbed = capture::grab(at).and_then(|shot| {
            if whole {
                capture::save(shot, self.tx.clone());
            } else {
                self.picker = Some(Picker::open(shot, self.hwnd(), &self.dev, &self.text, self.cfg.current.active_theme())?);
            }
            Ok(())
        });
        if let Err(e) = grabbed {
            log::debug(&format!("screenshot failed: {e}"));
            self.note(tools::panel::GLYPH_TROUBLE, tr("No screenshot"), tr("Windows didn't allow it just now"));
        }
    }

    fn on_picker(&mut self, s: picker::Signal, lparam: LPARAM) {
        let Some(p) = &mut self.picker else { return };
        let Some(end) = p.on_signal(s, lparam, &self.dev, &self.text, self.cfg.current.active_theme()) else { return };
        self.picker = None;
        if let Picked::Part(shot) = end {
            capture::save(shot, self.tx.clone());
        }
    }

    fn note(&mut self, glyph: char, title: &str, detail: &str) {
        self.push_popup(PopupKind::Note { glyph, title: title.into(), detail: detail.into() });
    }

    /// News for the Tools tab: what the island itself does about it.
    fn on_tool(&mut self, n: &News) {
        match n {
            News::DragIn => {
                self.select_tab(PanelId::Tools);
            }
            News::Files(_) => {
                if self.show_tab(PanelId::Tools) {
                    self.held_until = Some(Self::now_ms() + DOCK_HOLD_MS);
                }
            }
            News::Shot(Ok(s)) => {
                use crate::clipboard::watch::{Payload, write};
                let copied = self.cfg.current.screenshots.copy
                    && write(self.hwnd(), Payload::Image { png: &s.png, dib: &s.dib }).inspect_err(|e| log::debug(&format!("screenshot copy failed: {e}"))).is_ok();
                let detail = if copied { tr("Copied, and kept in the Tools tab") } else { tr("Kept in the Tools tab") };
                self.note(tools::panel::GLYPH_SHOT, tr("Screenshot taken"), detail);
            }
            News::Shot(Err(e)) => {
                log::debug(&format!("screenshot not kept: {e}"));
                self.note(tools::panel::GLYPH_TROUBLE, tr("No screenshot"), tr("It couldn't be saved"));
            }
            News::Shots(_) | News::Progress { .. } | News::Converted { .. } => {}
        }
    }

    /// Files dragged over the island: the shelf shows where to drop them.
    fn on_shelf(&mut self, n: &crate::shelf::News) {
        use crate::shelf::News;
        let (News::Over { x, y, .. } | News::Dropped { x, y, .. }) = n else { return };
        if !self.show_tab(PanelId::Shelf) {
            return;
        }
        if matches!(n, News::Dropped { .. }) {
            self.held_until = Some(Self::now_ms() + DOCK_HOLD_MS);
        }
        let s = self.monitor.scale;
        let (x, y) = ((x - self.target_rect.left) as f32 / s, (y - self.target_rect.top) as f32 / s);
        self.with_active(|p, _| p.on_hover(x, y));
    }

    /// Opens the island on a tab; false when it can't open now.
    fn show_tab(&mut self, id: PanelId) -> bool {
        if self.size == SizeClass::Expanded {
            self.select_tab(id);
        } else if let Some(idx) = self.panels.iter().position(|p| p.id() == id) {
            // Straight onto the tab (expanding opens it).
            self.active = idx;
            self.stood_in = false;
            self.expand();
        }
        self.size == SizeClass::Expanded && self.panels[self.active].id() == id
    }

    /// Looks for the picture of the day now and then while that is on.
    fn update_daily(&mut self) {
        let from = self.cfg.current.wallpapers.section();
        if from == self.daily_from {
            return;
        }
        self.daily_from = from;
        unsafe {
            if from.is_some() {
                SetTimer(Some(self.hwnd()), TIMER_DAILY, DAILY_MS, None);
                self.tx.send(AppEvent::DailyWallpaper);
            } else {
                let _ = KillTimer(Some(self.hwnd()), TIMER_DAILY);
            }
        }
    }

    /// The volume keys are ours exactly while the notch would show their
    /// popup; otherwise Windows handles them and shows its own.
    fn update_volume_keys(&self) {
        let shows = self.cfg.current.popups.volume
            && allows_island_action(self.paused, self.presence)
            && self.size != SizeClass::Expanded;
        volume_keys::set_taking(shows && self.volume_keys.is_some());
    }

    fn now_ms() -> u64 {
        unsafe { GetTickCount64() }
    }

    /// Queues a popup and shows it unless the island is open, hidden or paused.
    fn push_popup(&mut self, k: PopupKind) {
        if !allows_island_action(self.paused, self.presence) || self.size == SizeClass::Expanded {
            if k.can_wait() {
                self.waiting.push(k);
            }
            return;
        }
        let dur = self.cfg.current.popups.duration_ms as u64;
        if k.doubles_windows() {
            popup::osd::keep_away(dur.max(OSD_AWAY_MS));
        }
        self.popups.push(k, Self::now_ms(), dur);
        self.show_current_popup();
    }

    /// The island can be seen again, closed: what has waited for that.
    fn show_waiting(&mut self) {
        for k in std::mem::take(&mut self.waiting) {
            self.push_popup(k);
        }
    }

    /// Shows the current popup (growing into popup size if needed) or, when
    /// none is left, returns to the closed island (or opens it if hovered).
    fn show_current_popup(&mut self) {
        let now = Self::now_ms();
        let showing = self.popups.current(now).map(PopupKind::size);
        let Some(size) = showing else {
            unsafe {
                let _ = KillTimer(Some(self.hwnd()), TIMER_POPUP);
            }
            if self.size.is_popup() {
                if opens_on_hover(self.cfg.current.island.open_on) && self.cursor_inside() {
                    self.expand();
                } else {
                    self.close_popup();
                }
            }
            return;
        };
        if self.size != size {
            let _ = self.visual.set_content_opacity(0.0);
            let _ = self.visual.set_bars(None);
            // A shrink (from the music's wider island) would show the popup at
            // its old place, on the left, until the shape settled.
            self.visual.snap_content_next_shape();
            if let Err(e) = self.place(size, true) {
                log::debug(&format!("popup place failed: {e}"));
                return;
            }
            self.redraw();
            let _ = self.visual.fade_content(1.0, FADE_IN_MS, FADE_IN_DELAY_MS);
        } else {
            // A notification can replace a passive popup of the same size.
            self.sync_closed_input(!self.shrinking);
            self.redraw();
        }
        if let Some(deadline) = self.popups.deadline() {
            let wait = deadline.saturating_sub(now).max(1) as u32;
            unsafe {
                SetTimer(Some(self.hwnd()), TIMER_POPUP, wait, None);
            }
        }
    }

    /// Back to the closed island from a popup.
    fn close_popup(&mut self) {
        let _ = self.visual.fade_content(0.0, FADE_OUT_MS, 0);
        if let Err(e) = self.place(self.rest_size(), true) {
            log::debug(&format!("popup close failed: {e}"));
        }
    }

    fn hwnd(&self) -> HWND {
        self.tx.hwnd()
    }

    /// Whether something (music) is going on.
    fn is_live(&self) -> bool {
        self.panels.iter().any(|p| p.live().is_some())
    }

    /// The size the island takes while closed.
    fn rest_size(&self) -> SizeClass {
        let island = &self.cfg.current.island;
        let wide_music = island.music_title || (self.cfg.current.music.lyrics && self.cfg.current.music.closed_lyrics);
        rest_size(self.presence, self.is_live(), island.idle, island.music_line, wide_music)
    }

    /// Whether music started or ended while closed, for another size, or to
    /// be seen or not at the same one.
    fn rest_changed(&self) -> bool {
        let closed = self.size != SizeClass::Expanded && !self.size.is_popup();
        let rest = self.rest_size();
        let seen = !unseen(rest, self.is_live(), self.cfg.current.island.idle);
        closed && !self.paused && self.presence != Presence::Hidden && (self.size != rest || self.visual.is_seen() != seen)
    }

    /// The closed island takes its new size.
    fn refresh_rest(&mut self) {
        if !self.rest_changed() {
            return;
        }
        let _ = self.visual.fade_content(0.0, FADE_OUT_MS, 0);
        let _ = self.visual.set_bars(None);
        if let Err(e) = self.place(self.rest_size(), true) {
            log::debug(&format!("rest size failed: {e}"));
        }
    }

    /// The content surface is always expanded-size; the island clip reveals part of it.
    fn resize_content(&mut self) -> Result<()> {
        let (w, h) = island_size_dip(&self.cfg.current.island, SizeClass::Expanded);
        let s = self.monitor.scale;
        self.visual.resize_content(&self.dev, (w * s).ceil(), (h * s).ceil())
    }

    /// Moves/resizes the island to `size` on the current monitor.
    ///
    /// The window stays where it is (`frame_rect`, room for every size) and
    /// the island springs to its new size and place inside it. The window
    /// moves only for another monitor or island settings.
    pub fn place(&mut self, size: SizeClass, animate: bool) -> Result<()> {
        let island = &self.cfg.current.island;
        let scale = self.monitor.scale;
        let area = self.island_area();
        let target = island_rect(area, scale, island, size);
        let (radius, hang, shoulder) = shape_of(island, size, scale);
        let seen = !unseen(size, self.is_live(), island.idle);
        let tsize = Vector2 { x: target.width() as f32, y: target.height() as f32 };
        let frame = frame_rect(area, scale, island);
        let moved = self.window_rect != frame;
        if moved {
            self.move_window(frame)?;
        } else if comes_to_front(size, crate::monitors::game_holds_screen()) || self.presence == Presence::FullscreenClock {
            self.come_to_front();
        }
        let offset = Vector2 { x: (target.left - frame.left) as f32, y: (target.top - frame.top) as f32 };
        let animate = animate && !moved;
        self.visual.set_shape(tsize, offset, radius, hang, shoulder, animate)?;
        if animate {
            self.shape_animations += 1;
        }
        self.visual.set_seen(seen, animate)?;
        // Clipping to the smaller target would cut the spring short.
        self.shrinking = animate && size != SizeClass::Expanded
            && (self.shrinking || target.width() < self.target_rect.width() || target.height() < self.target_rect.height());
        self.size = size;
        self.target_rect = target;
        self.area = area;
        self.sync_closed_input(!self.shrinking);
        self.keep_room();
        self.update_volume_keys();
        Ok(())
    }

    /// The screen less any bar along its top (#18).
    fn island_area(&self) -> RectI {
        let screen = self.monitor.rect;
        let clear = (BAR_CLEAR_DIP * self.monitor.scale).round() as i32;
        crate::layout::island_space(screen, crate::monitors::work_area(screen), clear, self.cfg.current.island.reserve)
    }

    /// Has Windows keep the strip above the closed island free, or stop (#28).
    fn keep_room(&mut self) {
        let island = &self.cfg.current.island;
        let want = island.reserve.then(|| crate::layout::reserved_strip(self.monitor.rect, self.monitor.scale, island));
        self.reserved = taskbar::appbar::apply(self.hwnd(), taskbar::geometry::Side::Top, self.reserved, want);
        if want.is_some() && self.reserved.is_none() {
            log::debug("island: Windows wouldn't keep room for it");
        }
    }

    /// A bar came, went or moved: the island goes below it, or back up.
    fn follow_work_area(&mut self) {
        let frame = frame_rect(self.island_area(), self.monitor.scale, &self.cfg.current.island);
        if frame != self.window_rect
            && let Err(e) = self.place(self.size, false)
        {
            log::debug(&format!("place after work area change failed: {e}"));
        }
    }

    /// In front of other topmost windows, where it is.
    fn come_to_front(&self) {
        unsafe {
            let _ = SetWindowPos(self.hwnd(), Some(HWND_TOPMOST), 0, 0, 0, 0, SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE);
        }
    }

    fn move_window(&mut self, r: RectI) -> Result<()> {
        unsafe {
            SetWindowPos(self.hwnd(), Some(HWND_TOPMOST), r.left, r.top, r.width(), r.height(), SWP_NOACTIVATE)?;
        }
        self.window_rect = r;
        Ok(())
    }

    fn idle_hidden(&self) -> bool {
        !allows_island_action(self.paused, self.presence) || unseen(self.size, self.is_live(), self.cfg.current.island.idle)
    }

    /// The window has room for the open island. Only the pill should catch clicks when closed.
    fn sync_closed_input(&mut self, allow_region: bool) {
        let hwnd = self.hwnd();
        let through = if self.size == SizeClass::Expanded {
            false
        } else if !allow_region {
            true
        } else if self.size.is_popup() {
            app_of_popup(self.popups.current(Self::now_ms())).is_none()
        } else {
            closed_click_through(self.cfg.current.island.open_on, false, self.idle_hidden())
        };
        let region = (!through && self.size != SizeClass::Expanded).then(|| island_region(self.target_rect, self.window_rect));
        overlay::set_click_through(hwnd, through);
        overlay::set_region(hwnd, region);
    }

    /// A shape animation finished: fade the closed island's content back in.
    fn finish_shrink(&mut self) {
        self.shape_animations = self.shape_animations.saturating_sub(1);
        if self.shape_animations != 0 {
            return;
        }
        self.shrinking = false;
        self.sync_closed_input(true);
        if let Err(e) = self.visual.settle_content() {
            log::debug(&format!("content settle failed: {e}"));
        }
        if self.size != SizeClass::Expanded {
            self.redraw();
            let _ = self.visual.fade_content(1.0, FADE_IN_MS, 0);
        }
        self.update_bars();
    }

    /// Redraws the content surface for the current state.
    fn redraw(&mut self) {
        let theme = self.cfg.current.active_theme().clone();
        let (cw, ch) = island_size_dip(&self.cfg.current.island, self.size);
        // Draw inside the body: a hanging notch's shoulders take the outer columns.
        let sh = crate::layout::shoulder_dip(&self.cfg.current.island, self.size);
        let full = RectF { x: sh, y: 0.0, w: cw - 2.0 * sh, h: ch };
        let size = self.size;
        let active = self.active;
        let marker = self.tab_slide.frame(Self::now_ms());
        let order: Vec<PanelId> = self.panels.iter().map(|p| p.id()).collect();
        let popup_kind = self.popups.current(Self::now_ms()).cloned();
        let live = self.panels.iter().find_map(|p| p.live());
        let glow = slim_glow(live.as_ref().map(|l| l.color), self.cfg.current.music.tint);
        // Without a picture there is no colour of its own to take.
        self.follow_music_colour(live.as_ref().filter(|l| l.art.is_some()).map(|l| l.color));
        let clock_on = self.cfg.current.music.clock;
        let date = self.cfg.current.island.clock_date;
        let clock_scale = self.cfg.current.island.clock_scale();
        let panels = &mut self.panels;
        let mut hits = Vec::new();
        let mut shapes = Vec::new();
        let res = draw_on(self.visual.content_surface(), &self.dev.dwrite, &self.text, &theme, self.monitor.scale, |p| {
            match size {
                SizeClass::Expanded => {
                    p.keep_shapes();
                    let area = draw_tabs(p, full, &order, order[active], marker, &mut hits);
                    if matches!(update::status(), Status::Ready(_)) {
                        draw_update(p, full, order.len(), &mut hits);
                    }
                    panels[active].draw(p, area, &mut hits);
                    shapes = p.take_shapes();
                }
                SizeClass::Slim => {
                    // No room for art here: the line may glow in the music's colour.
                    if let Some(c) = glow {
                        p.round_rect(full, full.h / 2.0, c);
                    }
                }
                SizeClass::Idle => {
                    let dot = strip_indicators(panels, &theme).into_iter().next();
                    draw_idle(p, full, &theme, date, dot, panels.iter().find_map(|p| p.countdown()), clock_scale);
                }
                SizeClass::Level | SizeClass::Popup if popup_kind.is_some() => {
                    if let Some(k) = &popup_kind {
                        popup::draw(p, full, k);
                    }
                }
                SizeClass::Collapsed | SizeClass::Music if live.is_some() => {
                    if let Some(l) = &live {
                        let r = RectF { x: full.x + LIVE_PAD, y: (full.h - LIVE_ART) / 2.0, w: LIVE_ART, h: LIVE_ART };
                        match &l.art {
                            Some(bmp) => p.image(bmp, r, 7.0),
                            None => p.icon('\u{E8D6}', r, 13.0, l.color),
                        }
                        match live_middle(size, clock_on) {
                            LiveMiddle::Title => draw_live_title(p, live_title_area(full), l, &theme),
                            LiveMiddle::Clock => {
                                let dot = strip_indicators(panels, &theme).into_iter().next();
                                draw_idle(p, live_title_area(full), &theme, date, dot, panels.iter().find_map(|p| p.countdown()), 1.0);
                            }
                            LiveMiddle::Empty => {}
                        }
                    }
                }
                // A popup on its way out has nothing left to show.
                SizeClass::Level | SizeClass::Popup => {}
                SizeClass::Collapsed | SizeClass::Music => {
                    let indicators = strip_indicators(panels, &theme);
                    let widths: Vec<f32> = indicators.iter().map(|i| indicator_width(p, i, 16.0).max(16.0)).collect();
                    let mut x = full.x + full.w - 14.0 - widths.iter().sum::<f32>();
                    for (ind, w) in indicators.iter().zip(widths) {
                        draw_indicator(p, ind, RectF { x, y: 0.0, w, h: full.h }, 11.0, theme.accent);
                        x += w;
                    }
                }
            }
        });
        if let Err(e) = res {
            log::debug(&format!("redraw failed: {e}"));
        }
        let seen = crate::ui::scroll::take();
        self.hits = hits;
        self.hover.set_shapes(shapes);
        // What is under a pointer that stands still may have changed.
        self.apply_hover();
        self.sync_scrollbar(seen, false);
        if let Some(i) = seen {
            self.glide.limit(i.max());
            if !self.glide.moving() {
                self.glide.jump(i.offset);
            }
        }
        self.update_tick();
    }

    /// Moves the scrollbar to the tab's thumb. It shows when the tab has been
    /// scrolled (by anything), or the pointer is over the part that scrolls.
    fn sync_scrollbar(&mut self, now: Option<crate::ui::scroll::ScrollInfo>, hovered: bool) {
        let before = self.scroll;
        self.scroll = now;
        let thumb = now.and_then(|i| i.thumb());
        let moved = before.zip(now).is_some_and(|(a, b)| a.offset != b.offset || a.view != b.view);
        let near = now.zip(self.hover.pointer()).is_some_and(|(i, (x, y))| i.over(x, y));
        let wake = thumb.is_some() && (moved || hovered || near || self.bar_drag.is_some());
        if thumb == self.bar_shown && !wake {
            return;
        }
        if wake {
            self.bar_woke = Self::now_ms();
        }
        self.bar_shown = thumb;
        let s = self.monitor.scale;
        let px = thumb.map(|t| RectF { x: t.x * s, y: t.y * s, w: t.w * s, h: t.h * s });
        let text = self.cfg.current.active_theme().text;
        let col = crate::config::Rgba(text.0, text.1, text.2, 0x8C);
        if let Err(e) = self.visual.set_scrollbar(px, crate::ui::scroll::THICK / 2.0 * s, col, wake, crate::ui::hover::animations_on()) {
            log::debug(&format!("scrollbar failed: {e}"));
        }
    }

    /// The display's beat starts, if it isn't running: the glide moves on each frame.
    fn start_glide(&mut self) {
        if self.frames.is_none() {
            self.glide_drawn = self.glide.pos();
            self.last_frame = Some(std::time::Instant::now());
            self.frames = Some(crate::ui::glide::Frames::start(self.hwnd().0 as isize, WM_APP_FRAME));
        }
    }

    /// Nothing glides any more (or the tab changed): the beat ends.
    fn stop_glide(&mut self) {
        self.frames = None;
        self.last_frame = None;
    }

    /// One frame of the glide: the tab is scrolled to where it has got.
    fn glide_frame(&mut self) {
        let now = std::time::Instant::now();
        let dt = self.last_frame.map_or(0.016, |t| now.duration_since(t).as_secs_f32());
        self.last_frame = Some(now);
        if self.size != SizeClass::Expanded || !self.glide.moving() {
            self.glide = Default::default();
            return self.stop_glide();
        }
        let at = self.glide.step(dt);
        // Text sits at whole pixels: a move of less than half of one shows
        // nothing, so the tab isn't drawn again for it.
        if self.glide.moving() && (at - self.glide_drawn).abs() * self.monitor.scale < 0.5 {
            if let Some(f) = &self.frames {
                f.done();
            }
            return;
        }
        self.glide_drawn = at;
        self.panels[self.active].set_scroll(at);
        self.redraw();
        match &self.frames {
            Some(f) if self.glide.moving() => f.done(),
            _ => self.stop_glide(),
        }
    }

    /// A press on the scrollbar's thumb starts dragging it.
    fn grab_bar(&mut self, lparam: LPARAM) -> bool {
        let (x, y) = self.dip_from_lparam(lparam);
        let Some(info) = self.scroll.filter(|i| i.grabs(x, y)) else { return false };
        self.bar_drag = Some(info.along(x, y) - info.thumb_start());
        self.press = None;
        self.touch = None;
        unsafe {
            SetCapture(self.hwnd());
        }
        true
    }

    /// The thumb follows the pointer, and so does the tab.
    fn drag_bar(&mut self, x: f32, y: f32) {
        let (Some(info), Some(into)) = (self.scroll, self.bar_drag) else { return };
        let to = info.offset_for(info.along(x, y) - into);
        self.panels[self.active].set_scroll(to);
        self.glide.jump(to);
        self.redraw();
    }

    /// Lights what the pointer is over (or puts the light out), from the hit
    /// regions of the last drawing.
    fn apply_hover(&mut self) {
        if self.size != SizeClass::Expanded {
            self.hover.set_pointer(None);
        }
        let (cw, ch) = island_size_dip(&self.cfg.current.island, self.size);
        self.hover.set_area(RectF { x: 0.0, y: 0.0, w: cw, h: ch });
        if !self.hover.sync(&self.hits) {
            return;
        }
        let s = self.monitor.scale;
        let text = self.cfg.current.active_theme().text;
        let lit = self.hover.lit().map(|(r, radius)| (RectF { x: r.x * s, y: r.y * s, w: r.w * s, h: r.h * s }, radius * s));
        let (r, radius) = lit.unzip();
        if let Err(e) = self.visual.set_hover(r, radius.unwrap_or(0.0), crate::config::Rgba(text.0, text.1, text.2, HOVER_ALPHA), crate::ui::hover::animations_on()) {
            log::debug(&format!("hover failed: {e}"));
        }
    }

    /// Whether the closed island shows the time, which then moves on each
    /// minute: when idle, or beside the music (#57).
    fn shows_clock(&self) -> bool {
        let live = self.panels.iter().any(|p| p.live().is_some());
        self.size == SizeClass::Idle
            || (matches!(self.size, SizeClass::Collapsed | SizeClass::Music) && live && live_middle(self.size, self.cfg.current.music.clock) == LiveMiddle::Clock)
    }

    /// Use the panel rate again as soon as the tab marker settles.
    fn update_tick(&self) {
        let want = if self.size == SizeClass::Expanded {
            let panel = self.panels[self.active].tick_ms();
            if self.tab_slide.running() { Some(panel.unwrap_or(16).min(16)) } else { panel }
        } else {
            None
        };
        unsafe {
            if let Some(ms) = want {
                SetTimer(Some(self.hwnd()), TIMER_TICK, ms, None);
            } else {
                let _ = KillTimer(Some(self.hwnd()), TIMER_TICK);
            }
            if self.shows_clock() {
                let counting = self.panels.iter().any(|p| p.countdown().is_some());
                SetTimer(Some(self.hwnd()), TIMER_IDLE, if counting { COUNTDOWN_MS } else { clock::delay_now() }, None);
            } else {
                let _ = KillTimer(Some(self.hwnd()), TIMER_IDLE);
            }
            let live = (self.size == SizeClass::Music && !self.paused && self.presence != Presence::Hidden)
                .then(|| self.panels.iter().find_map(|p| p.live()))
                .flatten();
            if let Some(ms) = closed_lyric_delay(self.size, self.paused, self.presence, live.as_ref()) {
                SetTimer(Some(self.hwnd()), TIMER_LYRIC, ms, None);
            } else {
                let _ = KillTimer(Some(self.hwnd()), TIMER_LYRIC);
            }
        }
    }

    /// Equaliser bars on the closed pill while something plays.
    fn update_bars(&mut self) {
        let live = self.panels.iter().find_map(|p| p.live());
        let show = matches!(self.size, SizeClass::Collapsed | SizeClass::Music) && allows_island_action(self.paused, self.presence);
        let place = match (show, live) {
            (true, Some(l)) => {
                let (w, h) = island_size_dip(&self.cfg.current.island, self.size);
                let sh = crate::layout::shoulder_dip(&self.cfg.current.island, self.size);
                let s = self.monitor.scale;
                Some(((w - sh - LIVE_PAD - 4.0 - LIVE_BARS_W) * s, (h - LIVE_BARS_H) / 2.0 * s, LIVE_BARS_H * s, s, l.color))
            }
            _ => None,
        };
        if let Err(e) = self.visual.set_bars(place) {
            log::debug(&format!("bars failed: {e}"));
        }
    }

    /// Gives an event to every panel; redraws if any of them changed.
    fn route_to_panels(&mut self, e: &AppEvent) {
        let hwnd = self.tx.hwnd();
        let before = self.panels.iter().find_map(|p| p.live()).map(|l| l.color);
        let mut changed = false;
        for p in self.panels.iter_mut() {
            let mut ctx = Ctx { cfg: &self.cfg.current, tx: &self.tx, hwnd, dev: &self.dev };
            changed |= p.on_event(e, &mut ctx);
        }
        let after = self.panels.iter().find_map(|p| p.live()).map(|l| l.color);
        // About to change size: drawn again once it has.
        if !self.rest_changed() {
            if needs_redraw(self.size, changed, before, after) {
                self.redraw();
            }
            self.update_bars();
        }
        self.refresh_rest();
        let popups: Vec<PopupKind> = self.panels.iter_mut().flat_map(|p| p.take_popups()).collect();
        for k in popups {
            self.push_popup(k);
        }
    }

    fn open_from_closed(&mut self) {
        self.pick_first_tab();
        let ids: Vec<PanelId> = self.panels.iter().map(|p| p.id()).collect();
        self.active = tab_on_open(self.popups.current(Self::now_ms()), &ids, self.active);
        self.expand();
    }

    fn expand(&mut self) {
        if !allows_island_action(self.paused, self.presence) || self.size == SizeClass::Expanded {
            return;
        }
        self.tab_slide = TabSlide::default();
        // Reminders behind the one showing come once it is closed again.
        self.waiting.extend(self.popups.clear());
        unsafe {
            let _ = KillTimer(Some(self.hwnd()), TIMER_POPUP);
        }
        let _ = self.visual.set_content_opacity(0.0);
        let _ = self.visual.set_bars(None);
        if let Err(e) = self.place(SizeClass::Expanded, true) {
            log::debug(&format!("expand failed: {e}"));
            return;
        }
        self.with_active(|p, ctx| p.on_open(ctx));
        // It may have been switched in Windows since.
        crate::focus::look(self.tx.clone());
        self.redraw();
        self.look_at_wallpaper(false);
        let _ = self.visual.fade_content(1.0, FADE_IN_MS, FADE_IN_DELAY_MS);
    }

    fn collapse(&mut self) {
        self.collapse_pending = false;
        self.held_until = None;
        if self.size != SizeClass::Expanded {
            return;
        }
        self.end_tab_drag();
        self.dragging = None;
        self.bar_drag = None;
        self.glide = Default::default();
        self.stop_glide();
        self.press = None;
        self.pressed_in = false;
        self.touch = None;
        unsafe {
            // The toggle key can close the island in the middle of a drag.
            if GetCapture() == self.hwnd() {
                let _ = ReleaseCapture();
            }
            let _ = KillTimer(Some(self.hwnd()), TIMER_TICK);
        }
        let _ = self.visual.fade_content(0.0, FADE_OUT_MS, 0);
        self.with_active(|p, ctx| p.on_close(ctx));
        if let Err(e) = self.place(self.rest_size(), true) {
            log::debug(&format!("collapse failed: {e}"));
        }
        if self.cursor_inside() {
            self.dwell.block_until_leave();
        } else {
            self.dwell = HoverDwell::default();
        }
        self.rest_later();
        self.give_back_fullscreen();
    }

    fn rest_later(&self) {
        unsafe {
            SetTimer(Some(self.hwnd()), TIMER_REST, REST_MS, None);
        }
    }

    /// Runs `f` on the active panel with a context.
    fn with_active<R>(&mut self, f: impl FnOnce(&mut dyn Panel, &mut Ctx) -> R) -> R {
        let hwnd = self.tx.hwnd();
        let mut ctx = Ctx { cfg: &self.cfg.current, tx: &self.tx, hwnd, dev: &self.dev };
        f(self.panels[self.active].as_mut(), &mut ctx)
    }

    /// The dock's battery was clicked: the notch's Quick Controls, or
    /// Windows' own quick settings when the notch can't show them.
    fn open_controls(&mut self) {
        let tab = self.panels.iter().position(|p| p.id() == PanelId::Controls);
        let can = tab.is_some() && allows_island_action(self.paused, self.presence);
        let open = self.size == SizeClass::Expanded;
        match (controls_action(can), tab) {
            // A second click closes it, like Windows' own quick settings.
            (ControlsAction::Notch, Some(idx)) if open && self.active == idx => self.collapse(),
            (ControlsAction::Notch, Some(_)) if open => self.select_tab(PanelId::Controls),
            (ControlsAction::Notch, Some(idx)) => {
                // Collapsed: open straight onto the tab (expand opens it).
                self.active = idx;
                self.expand();
                if self.size == SizeClass::Expanded {
                    self.held_until = Some(unsafe { GetTickCount64() } + DOCK_HOLD_MS);
                }
            }
            _ => crate::controls::system::send_keys(&[VK_LWIN.0, u16::from(b'A')]),
        }
    }

    /// Show the calendar instead of an empty Music tab.
    fn pick_first_tab(&mut self) {
        let at = |id| self.panels.iter().position(|p| p.id() == id);
        let playing = self.panels.iter().any(|p| p.live().is_some());
        (self.active, self.stood_in) = first_tab(self.active, at(PanelId::Music), at(PanelId::Calendar), playing, self.stood_in);
    }

    /// Wheel steps towards the next tab (`delta` > 0) or the one before.
    fn turn_tabs(&mut self, delta: i32) {
        let step = self.tab_wheel.turn(delta);
        let to = step_tab(self.active, self.panels.len(), step);
        if to != self.active {
            self.select_tab(self.panels[to].id());
        }
    }

    fn select_tab(&mut self, id: PanelId) {
        self.stood_in = false;
        let Some(idx) = self.panels.iter().position(|p| p.id() == id) else { return };
        if idx == self.active {
            return;
        }
        self.with_active(|p, ctx| p.on_close(ctx));
        self.glide = Default::default();
        self.stop_glide();
        if !matches!(self.tab_drag, Some((_, _, true))) {
            self.tab_slide.start(self.active, idx, Self::now_ms());
        }
        self.active = idx;
        self.with_active(|p, ctx| p.on_open(ctx));
        self.redraw();
    }

    /// Moves the pressed tab to the place under the pointer.
    fn drag_tab(&mut self, x: f32) {
        let Some((id, start, moved)) = self.tab_drag else { return };
        // A shaky click is still a click.
        if !moved && (x - start).abs() < 6.0 {
            return;
        }
        self.tab_drag = Some((id, start, true));
        self.tab_slide = TabSlide::default();
        // The dragged tab is the open one, so the island comes back to it.
        if !moved {
            self.select_tab(id);
        }
        let under = self.hits.iter().find_map(|h| match h.action {
            Action::SelectTab(t) if x >= h.rect.x && x < h.rect.x + h.rect.w => Some(t),
            _ => None,
        });
        let at = |t| self.panels.iter().position(|p| p.id() == t);
        let (Some(from), Some(to)) = (at(id), under.and_then(at)) else { return };
        if from == to {
            return;
        }
        let active = self.panels[self.active].id();
        let panel = self.panels.remove(from);
        self.panels.insert(to, panel);
        self.active = self.panels.iter().position(|p| p.id() == active).unwrap_or(0);
        self.redraw();
    }

    /// Lets go of a tab and saves the new order; whether it had been dragged.
    fn end_tab_drag(&mut self) -> bool {
        let Some((_, _, moved)) = self.tab_drag.take() else { return false };
        if moved {
            let shown: Vec<PanelId> = self.panels.iter().map(|p| p.id()).collect();
            let list = crate::panels::reordered(&self.cfg.current.panels, &shown);
            let toml = crate::settings::edit::toml_array(&list);
            let version = config::PANELS_VERSION.to_string();
            match crate::settings::edit::save_keys("", &[("panels", &toml), ("panels_version", &version)]) {
                Ok(_) => {
                    self.cfg.current.panels = list;
                    crate::settings::window::reread();
                }
                Err(e) => log::debug(&e.to_string()),
            }
        }
        moved
    }

    /// A mouse message's point, from the island's top-left (pixels).
    fn island_px(&self, lparam: LPARAM) -> (i32, i32) {
        let r = island_region(self.target_rect, self.window_rect);
        ((lparam.0 & 0xFFFF) as i16 as i32 - r.left, ((lparam.0 >> 16) & 0xFFFF) as i16 as i32 - r.top)
    }

    fn dip_from_lparam(&self, lparam: LPARAM) -> (f32, f32) {
        let (x, y) = self.island_px(lparam);
        (x as f32 / self.monitor.scale, y as f32 / self.monitor.scale)
    }

    fn drag_to(&mut self, x: f32, done: bool) {
        let Some((r, base)) = &self.dragging else { return };
        let f = ((x - r.x) / r.w).clamp(0.0, 1.0);
        let a = drag_action(base, f, done);
        self.panel_action(&a);
    }

    fn panel_action(&mut self, a: &Action) {
        if self.with_active(|p, ctx| p.on_action(a, ctx)) {
            self.redraw();
        }
        self.glide_request();
    }

    /// A click that scrolls (the month buttons) glides there.
    fn glide_request(&mut self) {
        use crate::ui::glide::Request;
        match self.panels[self.active].glide_request() {
            Some(Request::By(by)) => {
                let Some(info) = self.scroll else { return };
                if !self.glide.moving() {
                    self.glide.jump(info.offset);
                }
                self.glide.shift(by, info.max());
                self.start_glide();
            }
            Some(Request::Stop) => self.glide = Default::default(),
            None => {}
        }
    }

    fn on_click(&mut self, x_px: i32, y_px: i32) {
        let s = self.monitor.scale;
        let Some(hit) = hit_test(&self.hits, x_px as f32 / s, y_px as f32 / s).cloned() else { return };
        let redraw = match &hit.action {
            Action::SelectTab(id) => {
                self.select_tab(*id);
                // Clicked to search: type at once.
                *id == PanelId::Search && self.with_active(|p, ctx| p.on_action(&Action::Search(SearchAction::Focus), ctx))
            }
            Action::Update => {
                self.install_update();
                false
            }
            #[allow(unreachable_patterns)]
            a => self.with_active(|p, ctx| p.on_action(a, ctx)),
        };
        if redraw {
            self.redraw();
        }
        self.glide_request();
    }

    pub fn on_event(&mut self, e: AppEvent) {
        taskbar::on_event(&e);
        // The Quick Controls tab shows these too.
        if matches!(e, AppEvent::Volume { .. } | AppEvent::MicMuted(_) | AppEvent::Brightness(_)) {
            self.route_to_panels(&e);
        }
        match e {
            AppEvent::ConfigChanged => self.reload_config(),
            AppEvent::WorkArea => {
                self.follow_work_area();
                unsafe {
                    SetTimer(Some(self.hwnd()), TIMER_AREA, AREA_AGAIN_MS, None);
                }
            }
            AppEvent::Run(cmd) => self.run_tray(cmd),
            AppEvent::OpenControls => self.open_controls(),
            AppEvent::CloseIsland => self.collapse(),
            AppEvent::Tool(n) => {
                self.on_tool(&n);
                self.route_to_panels(&AppEvent::Tool(n));
            }
            AppEvent::Shelf(n) => {
                self.on_shelf(&n);
                self.route_to_panels(&AppEvent::Shelf(n));
            }
            AppEvent::Screenshot { whole } => {
                self.collapse();
                self.shot_whole = whole;
                unsafe {
                    SetTimer(Some(self.hwnd()), TIMER_SHOT, SHOT_WAIT_MS, None);
                }
            }
            AppEvent::Preview(n) => {
                if let Some(p) = &mut self.preview {
                    p.on_news(n, &self.dev, self.cfg.current.active_theme());
                }
            }
            AppEvent::WallpaperColours => self.on_wallpaper_colours(),
            AppEvent::AppIcon { aumid, size, pixels } => {
                crate::ui::app_icons::add(&self.dev, aumid, size, &pixels);
                self.redraw();
            }
            AppEvent::Update(s) => self.on_update(s),
            AppEvent::Identity(ref how) => {
                self.on_identity(how);
                self.route_to_panels(&e);
            }
            AppEvent::ShowRequested => self.set_paused(false),
            AppEvent::Focus(how) => self.on_focus(how),
            AppEvent::ConfigError(e) => {
                log::debug(&format!("config.toml: {e}"));
                self.push_popup(PopupKind::Error(e.to_string()));
            }
            AppEvent::AudioDeviceChanged => {
                if let Some(a) = &mut self.audio {
                    a.rebind();
                }
            }
            AppEvent::Volume { level, muted, popup: true } if self.cfg.current.popups.volume => {
                self.push_popup(PopupKind::Volume { level, muted });
            }
            AppEvent::MicMuted(m) if self.cfg.current.popups.mic => self.push_popup(PopupKind::Mic(m)),
            AppEvent::CapsLock(on) if self.cfg.current.popups.caps_lock => self.push_popup(PopupKind::Caps(on)),
            AppEvent::Brightness(b) if self.cfg.current.popups.brightness => {
                self.push_popup(PopupKind::Brightness(b));
            }
            AppEvent::BluetoothConnected { name, battery } if self.cfg.current.popups.bluetooth => {
                self.push_popup(PopupKind::Bluetooth { name, battery });
            }
            AppEvent::BluetoothDisconnected { name } if self.cfg.current.popups.bluetooth_gone => {
                self.push_popup(PopupKind::BluetoothGone { name });
            }
            AppEvent::WifiChanged { name, connected } if self.cfg.current.popups.wifi => {
                self.push_popup(PopupKind::Wifi { name, connected });
            }
            AppEvent::Media(_)
            | AppEvent::Lyrics { .. }
            | AppEvent::Weather { .. }
            | AppEvent::Places { .. }
            | AppEvent::TimerEnded(_)
            | AppEvent::ReminderDue
            | AppEvent::CalendarsChanged
            | AppEvent::EventSoon { .. }
            | AppEvent::Wallpaper(_)
            | AppEvent::DailyWallpaper
            | AppEvent::Search(_)
            | AppEvent::TaskSample(_)
            | AppEvent::ClipboardChanged
            | AppEvent::Notifications(_)
            | AppEvent::NotificationAccess(_)
            | AppEvent::Controls(_) => self.route_to_panels(&e),
            AppEvent::Volume { .. }
            | AppEvent::MicMuted(_)
            | AppEvent::CapsLock(_)
            | AppEvent::Brightness(_)
            | AppEvent::BluetoothConnected { .. }
            | AppEvent::BluetoothDisconnected { .. }
            | AppEvent::WifiChanged { .. }
            | AppEvent::TrayChanged => {}
        }
    }

    /// Re-reads config.toml; on a parse error the last good config stays.
    fn reload_config(&mut self) {
        let text = read_config_text();
        if text == self.config_text {
            return;
        }
        self.config_text = text;
        if let Err(e) = self.cfg.reload(&self.config_text) {
            self.on_event(AppEvent::ConfigError(e));
            return;
        }
        self.apply_config();
        self.apply_autostart();
        self.look_at_wallpaper(false);
    }

    /// The desktop's picture has other colours: the config means them now.
    fn on_wallpaper_colours(&mut self) {
        if self.cfg.reload(&self.config_text).is_ok() && self.cfg.current.theme == config::WALLPAPER_THEME {
            self.apply_config();
        }
        crate::settings::window::reread();
    }

    /// Windows' accent colour may have changed: the themes that follow it get
    /// the new one, with no restart.
    fn follow_windows_accent(&mut self) {
        if !self.cfg.current.general.windows_accent || !config::accent::set(config::accent::read()) {
            return;
        }
        if self.cfg.reload(&self.config_text).is_ok() {
            self.apply_config();
            self.redraw();
        }
        crate::settings::window::reread();
    }

    /// Looks whether the island's colours still are the desktop's.
    fn look_at_wallpaper(&self, changed: bool) {
        if self.cfg.current.theme == config::WALLPAPER_THEME {
            crate::wallpaper::colours::look(changed, self.tx.clone());
        }
    }

    fn apply_autostart(&self) {
        // A test's app is never the one Windows starts.
        if cfg!(test) {
            return;
        }
        if let Err(e) = crate::autostart::apply(self.cfg.current.general.start_with_windows) {
            log::debug(&format!("start with windows failed: {e}"));
        }
    }

    /// The island's theme, its tint leaning towards the music's colour
    /// while it plays (with that option on).
    fn island_theme(&self) -> crate::config::Theme {
        let theme = self.cfg.current.active_theme().clone();
        let theme = match self.tinted {
            Some(c) => crate::config::Theme { tint: crate::render::music_tint(theme.tint, c), ..theme },
            None => theme,
        };
        if self.solid_now { solid_of(theme) } else { theme }
    }

    fn set_island_theme(&mut self) {
        if let Err(e) = self.visual.set_theme(&self.island_theme()) {
            log::debug(&format!("theme failed: {e}"));
        }
    }

    /// Tints the island with the playing music's colour, or stops.
    fn follow_music_colour(&mut self, live: Option<crate::config::Rgba>) {
        let want = music_colour(live, self.cfg.current.music.tint, self.size);
        let solid = solid_closed(self.cfg.current.island.solid, self.size);
        if want != self.tinted || solid != self.solid_now {
            self.tinted = want;
            self.solid_now = solid;
            self.set_island_theme();
        }
    }

    fn apply_config(&mut self) {
        // Settings may have switched it already; the words are drawn again below.
        if crate::i18n::apply(&self.cfg.current.general.language) {
            // Changed in the file: an open Settings window follows too.
            crate::settings::window::reread();
        }
        self.set_island_theme();
        crate::calendar::feeds::set_notes(self.cfg.current.calendar.notes);
        crate::music::session::set_player(&self.cfg.current.music.player);
        self.tray.set_visible(tray_visible(&self.cfg.current));
        let cfg = &self.cfg.current;
        taskbar::sync(cfg, &self.dev, &self.tx);
        let new_order = panel_ids(cfg);
        let old_order: Vec<PanelId> = self.panels.iter().map(|p| p.id()).collect();
        if new_order != old_order {
            self.tab_slide = TabSlide::default();
            let active_id = old_order.get(self.active).copied();
            let old = std::mem::take(&mut self.panels);
            self.panels = arrange_panels(&new_order, old, &self.tx);
            self.active = active_id.and_then(|id| self.panels.iter().position(|p| p.id() == id)).unwrap_or(0);
        }
        self.update_foreground_watch();
        self.tell_tabs();
        let hwnd = self.tx.hwnd();
        for p in self.panels.iter_mut() {
            let mut ctx = Ctx { cfg: &self.cfg.current, tx: &self.tx, hwnd, dev: &self.dev };
            p.on_event(&AppEvent::ConfigChanged, &mut ctx);
        }
        self.presence = self.compute_presence();
        if self.size != SizeClass::Expanded && !self.size.is_popup() {
            self.size = self.rest_size();
        }
        self.refresh_monitor();
        self.apply_visibility();
        self.update_sources();
        self.redraw();
    }

    fn set_paused(&mut self, paused: bool) {
        self.paused = paused;
        taskbar::set_paused(paused);
        if paused {
            self.collapse();
        }
        self.apply_visibility();
        self.refresh_rest();
    }

    /// Shows/hides the window for pause and fullscreen, and runs the poll only
    /// while the island is visible.
    fn apply_visibility(&mut self) {
        let show = !self.paused && self.presence != Presence::Hidden;
        self.sync_closed_input(!self.shrinking);
        self.update_volume_keys();
        let _ = self.visual.set_visible(show);
        unsafe {
            let _ = ShowWindow(self.hwnd(), if show { SW_SHOWNOACTIVATE } else { SW_HIDE });
        }
        let follow = self.cfg.current.general.follow == FollowMode::Follow;
        self.set_polling(polls(show, self.paused, self.presence, follow, self.monitor_count));
        for p in self.panels.iter_mut() {
            p.on_visibility(show);
        }
        self.update_tick();
    }

    fn set_polling(&mut self, on: bool) {
        if on == self.polling {
            return;
        }
        self.polling = on;
        unsafe {
            if on {
                SetTimer(Some(self.hwnd()), TIMER_POLL, POLL_MS, None);
            } else {
                let _ = KillTimer(Some(self.hwnd()), TIMER_POLL);
            }
        }
    }

    fn refresh_monitor(&mut self) {
        self.monitor_count = monitors::enumerate().len();
        if let Some(m) = choose_monitor(&self.cfg.current) {
            self.monitor = m;
        }
        if let Err(e) = self.resize_content().and_then(|_| self.place(self.size, false)) {
            log::debug(&format!("place failed: {e}"));
        }
        self.redraw();
    }

    /// Dragged files go to the tabs there are.
    fn tell_tabs(&self) {
        let has = |id| self.panels.iter().any(|p| p.id() == id);
        crate::shelf::drop::set_tabs(has(PanelId::Shelf), has(PanelId::Tools));
    }

    /// Foreground hooks run only when something depends on them.
    fn update_foreground_watch(&self) {
        let i = &self.cfg.current.island;
        if i.hide_in_fullscreen || i.fullscreen_clock || i.dodge != Dodge::Off || taskbar::enabled() {
            foreground::start(self.hwnd());
        } else {
            foreground::stop();
        }
    }

    fn compute_presence(&self) -> Presence {
        let cfg = &self.cfg.current.island;
        let screen = self.monitor.rect;
        let (fullscreen, maximized) = foreground::screen_state(&foreground::app_windows(screen), screen);
        presence(fullscreen && !self.over_fullscreen, maximized, cfg)
    }

    fn on_foreground(&mut self) {
        let new = self.compute_presence();
        if new == self.presence {
            return;
        }
        let was_hidden = self.presence == Presence::Hidden;
        self.presence = new;
        if new == Presence::Hidden {
            self.collapse();
            self.dwell = HoverDwell::default();
        } else if new == Presence::FullscreenClock {
            self.collapse();
            self.waiting.extend(self.popups.clear());
            unsafe {
                let _ = KillTimer(Some(self.hwnd()), TIMER_POPUP);
            }
            if let Err(e) = self.place(self.rest_size(), !was_hidden) {
                log::debug(&format!("presence place failed: {e}"));
            }
            self.redraw();
            let _ = self.visual.set_content_opacity(1.0);
        } else if self.size != SizeClass::Expanded {
            let _ = self.visual.fade_content(0.0, FADE_OUT_MS, 0);
            // Coming back from hidden: jump, don't animate from a stale shape.
            if let Err(e) = self.place(self.rest_size(), !was_hidden) {
                log::debug(&format!("presence place failed: {e}"));
            }
            if was_hidden {
                if !crate::monitors::game_holds_screen() {
                    self.come_to_front();
                }
                self.redraw();
                let _ = self.visual.set_content_opacity(1.0);
            }
        }
        let _ = self.visual.set_bars(None);
        self.apply_visibility();
    }

    /// Cursor poll: hover dwell opens the island; follows the cursor across
    /// monitors while closed; collapses if the cursor left without a leave event.
    fn on_poll(&mut self) {
        let mut pt = POINT::default();
        if unsafe { GetCursorPos(&mut pt) }.is_err() {
            return;
        }
        if self.presence.blocks_island() {
            // Hidden or clock-only for a fullscreen app: only follow the cursor to a
            // screen without one, and at this screen's top edge look again whether
            // the fullscreen app is still there.
            self.follow_cursor();
            let band = (HIDDEN_RECHECK_BAND_DIP * self.monitor.scale).round() as i32;
            if self.presence.blocks_island()
                && self.monitor.rect.contains(pt.x, pt.y)
                && pt.y <= self.monitor.rect.top + band
            {
                foreground::refresh_hook();
                self.on_foreground();
            }
            if self.presence.blocks_island() {
                return;
            }
        }
        if self.dragging.is_some() || self.bar_drag.is_some() || self.tab_drag.is_some() || self.pressed_in || self.picker.is_some() {
            return;
        }
        let inside = self.hot_zone().contains(pt.x, pt.y);
        let now = unsafe { GetTickCount64() };
        let delay = self.cfg.current.island.hover_delay_ms;
        if self.size == SizeClass::Expanded {
            self.dwell.update(inside, now, delay);
            if inside {
                self.held_until = None;
            }
            if !inside && !self.collapse_pending && !held_open(self.held_until, now) && !self.panels[self.active].holds_open() {
                self.schedule_collapse();
            }
            return;
        }
        if opens_on_hover(self.cfg.current.island.open_on) && self.dwell.update(inside, now, delay) {
            self.open_from_closed();
            return;
        }
        if !self.waiting.is_empty() {
            self.show_waiting();
        }
        if !inside {
            self.follow_cursor();
        }
    }

    /// Moves the island to the cursor's monitor when it follows the cursor.
    fn follow_cursor(&mut self) {
        let follow = self.cfg.current.general.follow == FollowMode::Follow;
        if follow && self.monitor_count > 1 {
            if let Some(m) = monitors::cursor_monitor() {
                if m.id != self.monitor.id {
                    self.refresh_monitor();
                    self.on_foreground();
                }
            }
        }
    }

    fn schedule_collapse(&mut self) {
        self.collapse_pending = true;
        let delay = self.cfg.current.island.collapse_delay_ms;
        unsafe {
            SetTimer(Some(self.hwnd()), TIMER_COLLAPSE, delay, None);
        }
    }

    fn open_settings(&self) {
        crate::settings::window::open(&self.dev);
        // For the card of the theme made from it.
        crate::wallpaper::colours::look(false, self.tx.clone());
    }

    fn run_tray(&mut self, cmd: TrayCommand) {
        match cmd {
            TrayCommand::OpenSettings => self.open_settings(),
            TrayCommand::TogglePause => self.set_paused(!self.paused),
            TrayCommand::ToggleFocus => crate::focus::toggle(self.tx.clone()),
            TrayCommand::Restart => self.restart(),
            TrayCommand::Quit => self.quit(),
            TrayCommand::Update => self.install_update(),
            TrayCommand::ShowWindowsTaskbar | TrayCommand::UsePixelPerchTaskbar => {
                let enabled = cmd == TrayCommand::UsePixelPerchTaskbar;
                let value = if enabled { "true" } else { "false" };
                let saved = if self.cfg.current.taskbar.preview {
                    crate::settings::edit::save_keys("taskbar", &[("preview", "false"), ("enabled", value)])
                } else {
                    crate::settings::edit::save_key("taskbar", "enabled", value)
                };
                match saved {
                    // Act at once; the config watcher's reload then finds nothing to change.
                    Ok(cfg) => taskbar::sync(&cfg, &self.dev, &self.tx),
                    Err(e) => {
                        log::debug(&format!("taskbar switch failed: {e}"));
                        self.push_popup(PopupKind::Error(e.to_string()));
                    }
                }
            }
        }
    }

    fn restart(&mut self) {
        // Release the single-instance mutex so the new copy can start.
        unsafe {
            let _ = CloseHandle(self.mutex);
        }
        self.mutex = HANDLE::default();
        if let Ok(exe) = std::env::current_exe() {
            let _ = std::process::Command::new(exe).spawn();
        }
        self.quit();
    }

    /// Nothing can be drawn any more: starts again as soon as that helps.
    fn on_gpu_timer(&mut self) {
        if !crate::render::lost::may_restart(self.started.elapsed(), crate::render::device::works()) {
            return;
        }
        unsafe {
            let _ = KillTimer(Some(self.hwnd()), TIMER_GPU);
        }
        log::debug("the graphics device is back: starting again");
        self.restart();
    }

    /// The setup takes over, and starts the new version.
    fn install_update(&mut self) {
        match update::install() {
            Ok(()) => self.quit(),
            Err(e) => self.push_popup(PopupKind::Error(e)),
        }
    }

    fn on_update(&mut self, s: Status) {
        let version = match &s {
            Status::Ready(o) => o.version.clone(),
            _ => String::new(),
        };
        if update::note(s) && !crate::focus::on() {
            self.note(GLYPH_UPDATE, tr("Update ready"), &trf("{}: open the island and click Update", &[&version]));
        }
        crate::settings::window::refresh();
        self.redraw();
    }

    /// Focus was switched from a menu (says how that went), or elsewhere.
    fn on_focus(&mut self, how: Option<std::result::Result<(), String>>) {
        self.redraw();
        match how {
            Some(Ok(())) if crate::focus::on() => self.note(GLYPH_BELL_OFF, tr("Focus is on"), tr("Notifications wait in their tab")),
            Some(Ok(())) => self.note(GLYPH_BELL, tr("Focus is off"), tr("Notifications show up again")),
            Some(Err(e)) => self.note(GLYPH_BELL_OFF, tr("Focus"), tr(&e)),
            None => {}
        }
    }

    /// Notifications were set up, or not.
    fn on_identity(&mut self, how: &Outcome) {
        match how {
            // It counts from the next start on.
            Outcome::Done => self.run_tray(TrayCommand::Restart),
            Outcome::Declined => self.note(GLYPH_BELL_OFF, tr("Not set up"), tr("Permission wasn't given")),
            Outcome::Failed(e) => self.push_popup(PopupKind::Error(trf("Notifications couldn't be set up: {}", &[e]))),
        }
    }

    /// Not at once: destroying the window frees what is running here.
    fn quit(&self) {
        unsafe {
            let _ = PostMessageW(Some(self.hwnd()), WM_APP_QUIT, WPARAM(0), LPARAM(0));
        }
    }

    /// The tray icon's menu, at the cursor.
    fn show_app_menu(&mut self) {
        if let Some(cmd) = self.tray.show_menu(self.paused, taskbar::enabled(), matches!(update::status(), Status::Ready(_)), crate::window::tray::wants_dark_menu(self.cfg.current.active_theme())) {
            self.run_tray(cmd);
        }
    }

    fn track_leave(&mut self) {
        if self.tracking_leave {
            return;
        }
        let mut tme = TRACKMOUSEEVENT {
            cbSize: size_of::<TRACKMOUSEEVENT>() as u32,
            dwFlags: TME_LEAVE,
            hwndTrack: self.hwnd(),
            dwHoverTime: 0,
        };
        self.tracking_leave = unsafe { TrackMouseEvent(&mut tme).is_ok() };
    }

    /// The area that counts as "on the island" right now.
    fn hot_zone(&self) -> RectI {
        if self.size == SizeClass::Expanded {
            hover_zone(self.target_rect, self.area.top)
        } else {
            let px = |d: f32| (d * self.monitor.scale).round() as i32;
            catch_zone(self.target_rect, self.area.top, self.monitor.rect.top, px(BAR_CLEAR_DIP), px(BAR_CATCH_DIP))
        }
    }

    fn cursor_inside(&self) -> bool {
        let mut pt = POINT::default();
        unsafe { GetCursorPos(&mut pt).is_ok() && self.hot_zone().contains(pt.x, pt.y) }
    }

    /// Returns `Some` when the message was fully handled.
    /// Makes the field show `want` where the composition was: Backspace
    /// over the part that changed, then the rest typed, as keys would.
    fn ime_retype(&mut self, want: &str) {
        let (back, add) = ime_steps(&self.ime_typed, want);
        let mut changed = false;
        for _ in 0..back {
            changed |= self.with_active(|p, ctx| p.on_key(VK_BACK, ctx));
            changed |= self.with_active(|p, ctx| p.on_char('\u{8}', ctx));
        }
        for c in add.chars() {
            changed |= self.with_active(|p, ctx| p.on_char(c, ctx));
        }
        self.ime_typed = want.to_string();
        if changed {
            self.redraw();
        }
    }

    pub fn handle_message(&mut self, msg: u32, wparam: WPARAM, lparam: LPARAM) -> Option<LRESULT> {
        match msg {
            WM_APP_EVENT => {
                while let Ok(e) = self.rx.try_recv() {
                    self.on_event(e);
                }
                Some(LRESULT(0))
            }
            WM_SETTINGCHANGE => {
                // Transparency effects switched on/off: glass or dense tint.
                self.set_island_theme();
                // The colours changed (the accent too): look again in a moment.
                if colours_changed(lparam) {
                    if self.cfg.current.general.windows_accent {
                        unsafe {
                            SetTimer(Some(self.hwnd()), TIMER_ACCENT, ACCENT_WAIT_MS, None);
                        }
                    } else {
                        // Forgotten, so switching the option on later reads the new one.
                        config::accent::set(None);
                    }
                }
                if wparam.0 == SPI_SETDESKWALLPAPER.0 as usize {
                    self.look_at_wallpaper(true);
                }
                // A bar along the top came, went or moved: the island goes below it.
                if wparam.0 == windows::Win32::UI::WindowsAndMessaging::SPI_SETWORKAREA.0 as usize {
                    self.follow_work_area();
                }
                None
            }
            WM_APP_SHOW => {
                self.set_paused(false);
                // Only an explicit Settings request or a manual relaunch sends this.
                self.open_settings();
                Some(LRESULT(0))
            }
            WM_APP_ANIM_DONE => {
                self.finish_shrink();
                Some(LRESULT(0))
            }
            WM_APP_FOREGROUND => {
                // Once more in a moment: some change after they have said so.
                self.recheck_looks = RECHECK_LOOKS;
                unsafe {
                    SetTimer(Some(self.hwnd()), TIMER_SETTLE, SETTLE_MS, None);
                    SetTimer(Some(self.hwnd()), TIMER_RECHECK, RECHECK_MS, None);
                }
                if self.size != SizeClass::Expanded {
                    self.follow_cursor();
                }
                self.on_foreground();
                taskbar::on_foreground();
                Some(LRESULT(0))
            }
            WM_LBUTTONDOWN if self.size == SizeClass::Expanded && self.grab_bar(lparam) => Some(LRESULT(0)),
            WM_MOUSEMOVE if self.bar_drag.is_some() => {
                let (x, y) = self.dip_from_lparam(lparam);
                self.drag_bar(x, y);
                Some(LRESULT(0))
            }
            WM_LBUTTONUP if self.bar_drag.is_some() => {
                self.bar_drag = None;
                unsafe {
                    let _ = ReleaseCapture();
                }
                if !self.cursor_inside() {
                    self.schedule_collapse();
                }
                Some(LRESULT(0))
            }
            WM_LBUTTONDOWN => {
                let (x, y) = self.dip_from_lparam(lparam);
                // A mouse may drag a tab; a finger swipes between them.
                if self.size == SizeClass::Expanded && y < TAB_ROW_HEIGHT && !touch::from_finger() {
                    if let Some(Action::SelectTab(id)) = hit_test(&self.hits, x, y).map(|h| h.action.clone()) {
                        self.tab_drag = Some((id, x, false));
                        self.press = None;
                        self.touch = None;
                        unsafe {
                            SetCapture(self.hwnd());
                        }
                        return Some(LRESULT(0));
                    }
                }
                if let Some(h) = hit_test(&self.hits, x, y).filter(|h| h.drag).cloned() {
                    unsafe {
                        SetCapture(self.hwnd());
                    }
                    self.dragging = Some((h.rect, h.action.clone()));
                    self.drag_to(x, false);
                }
                self.press = hit_test(&self.hits, x, y).and_then(|h| drag_out(&h.action)).map(|a| (x, y, a));
                if self.dragging.is_none() && self.size == SizeClass::Expanded && self.with_active(|p, ctx| p.on_press(x, y, ctx)) {
                    unsafe {
                        SetCapture(self.hwnd());
                    }
                    self.pressed_in = true;
                    self.redraw();
                }
                self.touch = None;
                // A finger may swipe or scroll: it doesn't drag items out.
                if self.size == SizeClass::Expanded && self.dragging.is_none() && !self.pressed_in && touch::from_finger() {
                    self.press = None;
                    self.touch = Some(TouchDrag::new(x, y, y < TAB_ROW_HEIGHT));
                    unsafe {
                        SetCapture(self.hwnd());
                    }
                }
                Some(LRESULT(0))
            }
            WM_CLIPBOARDUPDATE => {
                unsafe {
                    SetTimer(Some(self.hwnd()), TIMER_CLIP, CLIP_SETTLE_MS, None);
                }
                Some(LRESULT(0))
            }
            WM_TIMER if wparam.0 == TIMER_ACCENT => {
                unsafe {
                    let _ = KillTimer(Some(self.hwnd()), TIMER_ACCENT);
                }
                self.follow_windows_accent();
                Some(LRESULT(0))
            }
            WM_APP_GPU_LOST => {
                // Every failed drawing says so; the first one is enough.
                if !std::mem::replace(&mut self.gpu_lost, true) {
                    log::debug("the graphics device is gone");
                    unsafe {
                        SetTimer(Some(self.hwnd()), TIMER_GPU, GPU_CHECK_MS, None);
                    }
                }
                Some(LRESULT(0))
            }
            WM_TIMER if wparam.0 == TIMER_GPU => {
                self.on_gpu_timer();
                Some(LRESULT(0))
            }
            WM_APP_FRAME => {
                self.glide_frame();
                Some(LRESULT(0))
            }
            WM_TIMER if wparam.0 == TIMER_AREA => {
                unsafe {
                    let _ = KillTimer(Some(self.hwnd()), TIMER_AREA);
                }
                self.follow_work_area();
                None
            }
            WM_TIMER if wparam.0 == TIMER_IDLE => {
                // The next minute (redrawing sets the timer again).
                self.redraw();
                Some(LRESULT(0))
            }
            WM_TIMER if wparam.0 == TIMER_REST => {
                // Open again: it rests once it is closed.
                unsafe {
                    let _ = KillTimer(Some(self.hwnd()), TIMER_REST);
                }
                if self.size != SizeClass::Expanded {
                    self.dev.rest();
                }
                Some(LRESULT(0))
            }
            WM_TIMER if wparam.0 == TIMER_LYRIC => {
                // One-shot: kill immediately; redraw arms the next boundary if still needed.
                unsafe {
                    let _ = KillTimer(Some(self.hwnd()), TIMER_LYRIC);
                }
                if self.size == SizeClass::Music && !self.paused && self.presence != Presence::Hidden {
                    self.redraw();
                }
                Some(LRESULT(0))
            }
            WM_TIMER if wparam.0 == TIMER_RECHECK => {
                self.recheck_looks = self.recheck_looks.saturating_sub(1);
                if self.recheck_looks == 0 {
                    unsafe {
                        let _ = KillTimer(Some(self.hwnd()), TIMER_RECHECK);
                    }
                }
                self.on_foreground();
                Some(LRESULT(0))
            }
            WM_TIMER if wparam.0 == TIMER_SETTLE => {
                unsafe {
                    let _ = KillTimer(Some(self.hwnd()), TIMER_SETTLE);
                }
                foreground::refresh_hook();
                self.on_foreground();
                taskbar::on_foreground();
                Some(LRESULT(0))
            }
            WM_TIMER if wparam.0 == TIMER_DAILY => {
                self.route_to_panels(&AppEvent::DailyWallpaper);
                Some(LRESULT(0))
            }
            WM_TIMER if wparam.0 == TIMER_CLIP => {
                unsafe {
                    let _ = KillTimer(Some(self.hwnd()), TIMER_CLIP);
                }
                self.route_to_panels(&AppEvent::ClipboardChanged);
                Some(LRESULT(0))
            }
            WM_CHAR if self.size == SizeClass::Expanded => {
                let c = joined(&mut self.half_char, wparam.0 as u16);
                if c.is_some_and(|c| self.with_active(|p, ctx| p.on_char(c, ctx))) {
                    self.redraw();
                }
                Some(LRESULT(0))
            }
            // A keyboard that composes shows what it puts together in a box of
            // its own, away from our drawn field. The box is turned off and
            // the composition is typed into the field as it changes.
            WM_IME_SETCONTEXT => {
                let lp = LPARAM(lparam.0 & !(ISC_SHOWUICOMPOSITIONWINDOW as isize));
                Some(unsafe { DefWindowProcW(self.hwnd(), msg, wparam, lp) })
            }
            WM_IME_STARTCOMPOSITION if self.size == SizeClass::Expanded => {
                self.ime_typed.clear();
                Some(LRESULT(0))
            }
            WM_IME_COMPOSITION if self.size == SizeClass::Expanded => {
                let flags = lparam.0 as u32;
                if flags & GCS_RESULTSTR.0 != 0 {
                    let done = ime_string(self.hwnd(), GCS_RESULTSTR);
                    self.ime_retype(&done);
                    self.ime_typed.clear();
                }
                if flags & GCS_COMPSTR.0 != 0 || flags & GCS_RESULTSTR.0 == 0 {
                    // Nothing named: the composition was taken back.
                    let now = if flags & GCS_COMPSTR.0 != 0 { ime_string(self.hwnd(), GCS_COMPSTR) } else { String::new() };
                    self.ime_retype(&now);
                }
                Some(LRESULT(0))
            }
            WM_IME_ENDCOMPOSITION if self.size == SizeClass::Expanded => {
                // Ended with nothing given: what was shown goes.
                self.ime_retype("");
                Some(LRESULT(0))
            }
            WM_APP_PREVIEW => {
                if let (Some(p), Some(s)) = (&mut self.preview, Signal::from_id(wparam.0)) {
                    p.on_signal(s, lparam, &self.dev, self.cfg.current.active_theme());
                }
                Some(LRESULT(0))
            }
            WM_APP_PICKER => {
                if let Some(s) = picker::Signal::from_id(wparam.0) {
                    self.on_picker(s, lparam);
                }
                Some(LRESULT(0))
            }
            WM_CLOSE => {
                // Alt+F4 while typing in the island.
                self.collapse();
                Some(LRESULT(0))
            }
            WM_TIMER if wparam.0 == TIMER_KEYS => {
                self.update_hotkeys();
                Some(LRESULT(0))
            }
            WM_TIMER if wparam.0 == TIMER_SHOT => {
                unsafe {
                    let _ = KillTimer(Some(self.hwnd()), TIMER_SHOT);
                }
                self.take_shot(self.shot_whole);
                Some(LRESULT(0))
            }
            WM_TIMER if wparam.0 == TIMER_PREVIEW => {
                if let Some(p) = &mut self.preview {
                    p.on_timer();
                }
                Some(LRESULT(0))
            }
            WM_HOTKEY => {
                match Job::from_id(wparam.0) {
                    Some(Job::Search) if self.picker.is_none() => self.toggle_search(),
                    Some(Job::Screenshot) => self.take_shot(false),
                    Some(Job::ToggleIsland) if self.picker.is_none() => self.toggle_island(),
                    _ => {}
                }
                Some(LRESULT(0))
            }
            WM_KEYDOWN if self.size == SizeClass::Expanded => {
                let key = VIRTUAL_KEY(wparam.0 as u16);
                if self.with_active(|p, ctx| p.on_key(key, ctx)) {
                    self.redraw();
                }
                Some(LRESULT(0))
            }
            // Alt let go after Alt+Space: no menu to go into.
            WM_SYSKEYUP | WM_SYSCHAR if self.size == SizeClass::Expanded => Some(LRESULT(0)),
            // Sideways (a tilted wheel, two fingers on a touchpad) goes from tab
            // to tab anywhere on the island: right is the next one.
            WM_MOUSEHWHEEL if self.size == SizeClass::Expanded => {
                self.turn_tabs(((wparam.0 >> 16) & 0xFFFF) as i16 as i32);
                Some(LRESULT(0))
            }
            WM_MOUSEWHEEL if self.size == SizeClass::Expanded => {
                let delta = ((wparam.0 >> 16) & 0xFFFF) as i16 as i32;
                // The wheel tells where on the screen, everything else where in the window.
                let (sx, sy) = ((lparam.0 & 0xFFFF) as i16 as i32, ((lparam.0 >> 16) & 0xFFFF) as i16 as i32);
                let s = self.monitor.scale;
                let (x, y) = ((sx - self.target_rect.left) as f32 / s, (sy - self.target_rect.top) as f32 / s);
                // Over the tabs it goes from tab to tab: down is the next one.
                if y < TAB_ROW_HEIGHT {
                    self.turn_tabs(-delta);
                    return Some(LRESULT(0));
                }
                self.panels[self.active].on_hover(x, y);
                if let Some(info) = self.scroll.filter(|i| i.over(x, y)).filter(|_| self.panels[self.active].smooth_wheel() && crate::ui::hover::animations_on()) {
                    // The tab glides to where the turn takes it; a turn in the
                    // middle of a glide carries on from the speed it has.
                    if !self.glide.moving() {
                        self.glide.jump(info.offset);
                    }
                    if info.bar {
                        self.glide.wheel(delta, info.step * crate::ui::glide::BOOST, info.max());
                    } else {
                        // Pages (months, Quick Controls' tiles) snap one by one.
                        self.glide.wheel_pages(delta, info.step, info.max(), crate::ui::glide::now_ms());
                    }
                    self.start_glide();
                    return Some(LRESULT(0));
                }
                if self.panels[self.active].on_wheel(delta) {
                    self.redraw();
                }
                Some(LRESULT(0))
            }
            WM_MOUSEMOVE if self.touch.is_some() => {
                // A finger still down keeps the island open.
                self.collapse_pending = false;
                unsafe {
                    let _ = KillTimer(Some(self.hwnd()), TIMER_COLLAPSE);
                }
                let (x, y) = self.dip_from_lparam(lparam);
                let notches = self.touch.as_mut().map_or(0, |t| t.move_to(x, y));
                if notches != 0 && y >= TAB_ROW_HEIGHT {
                    self.panels[self.active].on_hover(x, y);
                    if self.panels[self.active].on_wheel(notches) {
                        self.redraw();
                    }
                }
                Some(LRESULT(0))
            }
            WM_MOUSEMOVE if self.press.is_some() => {
                let (x, y) = self.dip_from_lparam(lparam);
                if let Some((_, _, a)) = self.press.take_if(|(px, py, _)| (x - *px).hypot(y - *py) >= DRAG_START_DIP) {
                    self.panel_action(&a);
                }
                Some(LRESULT(0))
            }
            // Taken away (another window came up): no button-up follows.
            WM_CAPTURECHANGED => {
                self.end_tab_drag();
                if std::mem::take(&mut self.pressed_in) && self.with_active(|p, ctx| p.on_press_end(false, ctx)) {
                    self.redraw();
                }
                self.dragging = None;
                self.bar_drag = None;
                self.press = None;
                // A finger kept the island open; with it gone, close as a
                // pointer that left would.
                if self.touch.take().is_some() && !self.cursor_inside() {
                    self.schedule_collapse();
                }
                None
            }
            WM_MOUSEMOVE if self.tab_drag.is_some() => {
                let (x, _) = self.dip_from_lparam(lparam);
                self.drag_tab(x);
                Some(LRESULT(0))
            }
            WM_MOUSEMOVE if self.pressed_in => {
                let (x, y) = self.dip_from_lparam(lparam);
                self.panels[self.active].on_press_move(x, y);
                self.redraw();
                Some(LRESULT(0))
            }
            WM_MOUSEMOVE if self.dragging.is_some() => {
                let (x, _) = self.dip_from_lparam(lparam);
                self.drag_to(x, false);
                Some(LRESULT(0))
            }
            WM_MOUSEMOVE => {
                self.collapse_pending = false;
                unsafe {
                    let _ = KillTimer(Some(self.hwnd()), TIMER_COLLAPSE);
                }
                self.track_leave();
                if self.size == SizeClass::Expanded && !touch::from_finger() {
                    let (x, y) = self.dip_from_lparam(lparam);
                    self.hover.set_pointer(Some((x, y)));
                    self.apply_hover();
                    // The pointer over a scrolling tab shows its bar.
                    if self.scroll.is_some_and(|i| i.over(x, y)) && Self::now_ms().saturating_sub(self.bar_woke) > BAR_WAKE_MS {
                        self.sync_scrollbar(self.scroll, true);
                    }
                }
                Some(LRESULT(0))
            }
            WM_MOUSELEAVE => {
                self.tracking_leave = false;
                self.hover.set_pointer(None);
                self.apply_hover();
                self.schedule_collapse();
                Some(LRESULT(0))
            }
            WM_TIMER if wparam.0 == TIMER_COLLAPSE => {
                unsafe {
                    let _ = KillTimer(Some(self.hwnd()), TIMER_COLLAPSE);
                }
                self.collapse_pending = false;
                if self.tab_drag.is_none() && self.bar_drag.is_none() && !self.cursor_inside()
                    && !held_open(self.held_until, Self::now_ms()) && !self.panels[self.active].holds_open()
                {
                    self.collapse();
                }
                Some(LRESULT(0))
            }
            WM_TIMER if wparam.0 == TIMER_POLL => {
                self.on_poll();
                Some(LRESULT(0))
            }
            WM_TIMER if wparam.0 == TIMER_POPUP => {
                self.show_current_popup();
                Some(LRESULT(0))
            }
            WM_INPUT => {
                if let Some(on) = sources::caps_lock_from_raw_input(lparam) {
                    self.on_event(AppEvent::CapsLock(on));
                }
                // DefWindowProc must still run for WM_INPUT cleanup.
                None
            }
            WM_POWERBROADCAST => {
                if let Some(b) = sources::brightness_from_broadcast(wparam, lparam) {
                    if self.brightness_primed {
                        self.on_event(AppEvent::Brightness(b));
                    }
                    self.brightness_primed = true;
                }
                Some(LRESULT(1))
            }
            WM_LBUTTONUP if self.size.is_popup() => {
                if let Some((id, name)) = app_of_popup(self.popups.current(Self::now_ms())) {
                    // Checked and opened as a shell item, never as a command line.
                    crate::search::running::go_to(id, name);
                    self.waiting.extend(self.popups.clear());
                    unsafe {
                        let _ = KillTimer(Some(self.hwnd()), TIMER_POPUP);
                    }
                    // The app is coming: the island doesn't open under the pointer.
                    self.dwell.block_until_leave();
                    self.close_popup();
                }
                Some(LRESULT(0))
            }
            WM_LBUTTONUP if self.size != SizeClass::Expanded => {
                let (x, y) = self.island_px(lparam);
                if !opens_on_hover(self.cfg.current.island.open_on) && !self.idle_hidden() && !self.shrinking
                    && (0..self.target_rect.width()).contains(&x) && (0..self.target_rect.height()).contains(&y)
                {
                    self.open_from_closed();
                }
                Some(LRESULT(0))
            }
            WM_LBUTTONUP => {
                if self.tab_drag.is_some() {
                    // Saved before letting go, as with sliders below.
                    let moved = self.end_tab_drag();
                    unsafe {
                        let _ = ReleaseCapture();
                    }
                    if !moved {
                        let (x, y) = self.island_px(lparam);
                        self.on_click(x, y);
                    } else if !self.cursor_inside() {
                        self.schedule_collapse();
                    }
                    return Some(LRESULT(0));
                }
                if let Some(t) = self.touch.take() {
                    unsafe {
                        let _ = ReleaseCapture();
                    }
                    let (x, y) = self.dip_from_lparam(lparam);
                    let lift = t.lift(x, y);
                    match lift {
                        Lift::Tap => {}
                        Lift::NextTab => self.turn_tabs(WHEEL_NOTCH),
                        Lift::PreviousTab => self.turn_tabs(-WHEEL_NOTCH),
                        Lift::Close => self.collapse(),
                        Lift::Nothing => {}
                    }
                    // The finger held the close back; lifted off the island,
                    // it closes as a pointer that left would.
                    if !matches!(lift, Lift::Close) && !self.cursor_inside() {
                        self.schedule_collapse();
                    }
                    if t.moved() {
                        self.press = None;
                        return Some(LRESULT(0));
                    }
                }
                if self.dragging.is_some() {
                    // Finished before letting go: that runs WM_CAPTURECHANGED
                    // at once, which drops the drag.
                    let (x, _) = self.dip_from_lparam(lparam);
                    self.drag_to(x, true);
                    self.dragging = None;
                    unsafe {
                        let _ = ReleaseCapture();
                    }
                    return Some(LRESULT(0));
                }
                self.press = None;
                if std::mem::take(&mut self.pressed_in) {
                    let redraw = self.with_active(|p, ctx| p.on_press_end(true, ctx));
                    unsafe {
                        let _ = ReleaseCapture();
                    }
                    if redraw {
                        self.redraw();
                    }
                    return Some(LRESULT(0));
                }
                let (x, y) = self.island_px(lparam);
                self.on_click(x, y);
                Some(LRESULT(0))
            }
            WM_TIMER if wparam.0 == TIMER_TICK => {
                if self.size == SizeClass::Expanded {
                    self.redraw();
                }
                Some(LRESULT(0))
            }
            // The tray icon's menu, also when that icon is hidden (#22).
            WM_RBUTTONUP => {
                self.show_app_menu();
                Some(LRESULT(0))
            }
            WM_APP_TRAY => {
                let mouse = (lparam.0 as u32) & 0xFFFF;
                if mouse == WM_RBUTTONUP || mouse == WM_LBUTTONUP {
                    self.show_app_menu();
                }
                Some(LRESULT(0))
            }
            WM_DISPLAYCHANGE | WM_DPICHANGED => {
                self.picker = None;
                self.refresh_monitor();
                self.on_foreground();
                taskbar::on_displays_changed();
                Some(LRESULT(0))
            }
            m if m == self.taskbar_created && m != 0 => {
                self.tray.readd();
                popup::osd::watch();
                Some(LRESULT(0))
            }
            _ => None,
        }
    }
}

impl Drop for App {
    fn drop(&mut self) {
        taskbar::shutdown();
        tools::convert::end();
        foreground::stop();
        popup::osd::stop();
        if let Some(h) = self.brightness.take() {
            sources::unregister_brightness(h);
        }
        if !self.mutex.is_invalid() {
            unsafe {
                let _ = CloseHandle(self.mutex);
            }
        }
    }
}

/// The composing keyboard's string of this kind (what it is putting
/// together, or what it gives).
fn ime_string(hwnd: HWND, kind: IME_COMPOSITION_STRING) -> String {
    unsafe {
        let ctx = ImmGetContext(hwnd);
        if ctx.is_invalid() {
            return String::new();
        }
        let bytes = ImmGetCompositionStringW(ctx, kind, None, 0);
        let mut buf = vec![0u16; (bytes.max(0) as usize).div_ceil(2)];
        if !buf.is_empty() {
            ImmGetCompositionStringW(ctx, kind, Some(buf.as_mut_ptr().cast()), bytes as u32);
        }
        let _ = ImmReleaseContext(hwnd, ctx);
        String::from_utf16_lossy(&buf)
    }
}

/// How to get from what is typed (`shown`) to `want`: how many characters
/// to take back, then what to type. Only the part that differs is redone.
fn ime_steps(shown: &str, want: &str) -> (usize, String) {
    let same = shown.chars().zip(want.chars()).take_while(|(a, b)| a == b).count();
    (shown.chars().count() - same, want.chars().skip(same).collect())
}

/// The character a `WM_CHAR` completes: some (emoji) come as two.
fn joined(half: &mut Option<u16>, unit: u16) -> Option<char> {
    let first = half.take();
    if (0xD800..0xDC00).contains(&unit) {
        *half = Some(unit);
        return None;
    }
    char::decode_utf16(first.into_iter().chain([unit])).last()?.ok()
}

fn choose_monitor(cfg: &Config) -> Option<MonitorInfo> {
    let list = monitors::enumerate();
    let cursor = monitors::cursor_monitor().map(|m| m.id);
    monitors::pick_monitor(cfg.general.follow, cfg.general.fixed_monitor.as_deref(), cursor.as_deref(), &list).cloned()
}

/// Opens config.toml in the default editor, creating an empty one if missing.
fn open_settings_file() {
    let path = config::config_path();
    if !path.exists() {
        let _ = std::fs::write(&path, "# PixelPerch settings. Empty = all defaults. See README for every option.\n");
    }
    unsafe {
        ShellExecuteW(None, w!("open"), &HSTRING::from(path.as_os_str()), None, None, SW_SHOWNORMAL);
    }
}

/// `WM_SETTINGCHANGE` says "ImmersiveColorSet" when Windows' colours change.
fn colours_changed(lparam: LPARAM) -> bool {
    if lparam.0 == 0 {
        return false;
    }
    unsafe { windows::core::PCWSTR(lparam.0 as *const u16).to_string().is_ok_and(|s| s == "ImmersiveColorSet") }
}

/// Loads config at startup; on error returns defaults plus the error.
pub fn load_startup_config() -> (Config, Option<config::ConfigError>) {
    match config::parse(&read_config_text()) {
        Ok(c) => (c, None),
        Err(e) => (Config::default(), Some(e)),
    }
}

/// The clip and mouse messages both use pixels from the window's top-left.
fn island_region(target: RectI, window: RectI) -> RectI {
    RectI { left: target.left - window.left, top: target.top - window.top, right: target.right - window.left, bottom: target.bottom - window.top }
}

/// How long the notch, opened from elsewhere, waits for the pointer.
const DOCK_HOLD_MS: u64 = 5_000;

/// Whether popups, expanding the island, Quick Controls and volume-key capture
/// are allowed: blocked while paused or in fullscreen suppression (`Hidden` or
/// clock-only `FullscreenClock`).
fn allows_island_action(paused: bool, presence: Presence) -> bool {
    !paused && !presence.blocks_island()
}

/// Whether the search key has to bring the island over a fullscreen app first.
/// Not over a game that holds the screen: that would minimise it (#37).
fn calls_over_fullscreen(paused: bool, presence: Presence, game_holds_screen: bool) -> bool {
    !paused && presence.blocks_island() && !game_holds_screen
}

/// Whether the cursor poll runs: while the island shows, and while a
/// fullscreen app hides it on one screen, so it can follow the cursor to another.
fn polls(shown: bool, paused: bool, presence: Presence, follow: bool, monitors: usize) -> bool {
    shown || (!paused && presence == Presence::Hidden && follow && monitors > 1)
}

/// Whether an island opened from the dock is still waiting for the pointer.
fn held_open(until: Option<u64>, now: u64) -> bool {
    until.is_some_and(|t| now < t)
}

/// The tab to open with `active` last used, and whether the calendar stands
/// in for Music: it does while nothing plays, until music is back.
fn first_tab(active: usize, music: Option<usize>, calendar: Option<usize>, playing: bool, stood_in: bool) -> (usize, bool) {
    match (music, calendar) {
        (Some(m), Some(c)) if active == m && !playing => (c, true),
        (Some(m), Some(c)) if active == c && playing && stood_in => (m, false),
        _ => (active, stood_in),
    }
}

/// What a click on the dock's battery opens.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum ControlsAction {
    /// The notch, on its Quick Controls tab.
    Notch,
    /// Windows' quick settings (Win+A).
    WindowsQuickSettings,
}

/// `notch_can`: the notch has its Quick Controls tab and can open now.
fn controls_action(notch_can: bool) -> ControlsAction {
    if notch_can { ControlsAction::Notch } else { ControlsAction::WindowsQuickSettings }
}

/// The music's colour the island takes (`[music] tint`): closed only, so
/// the open island's text stays easy to read whatever the colour.
/// Whether the island is solid: asked for, and closed (open, it stays glass).
fn solid_closed(on: bool, size: SizeClass) -> bool {
    on && size != SizeClass::Expanded
}

/// `theme` with its tint as one solid colour.
fn solid_of(theme: crate::config::Theme) -> crate::config::Theme {
    let crate::config::Rgba(r, g, b, _) = theme.tint;
    crate::config::Theme { backdrop: crate::config::Backdrop::Solid, tint: crate::config::Rgba(r, g, b, 0xFF), ..theme }
}

/// The thin line's glow: the music's colour, only when the island is asked
/// to take it (Settings, Music); otherwise it keeps its own colour (#7).
fn slim_glow(music: Option<crate::config::Rgba>, on: bool) -> Option<crate::config::Rgba> {
    music.filter(|_| on).map(|c| crate::config::Rgba(c.0, c.1, c.2, 0xCC))
}

fn music_colour(live: Option<crate::config::Rgba>, on: bool, size: SizeClass) -> Option<crate::config::Rgba> {
    live.filter(|_| on && size != SizeClass::Expanded)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The whole app for real, opened, its tabs turned quickly, and closed:
    /// what each step does to the memory. Nothing of the installed app's is
    /// touched: the dock, the keys and the popups are off, and the data goes
    /// beside the test. Run:
    /// cargo test --release live_memory_of_the_tabs -- --ignored --nocapture
    #[test]
    #[ignore = "opens an island for a minute"]
    fn live_memory_of_the_tabs() {
        use crate::render::device::tests::memory;
        use windows::Win32::UI::WindowsAndMessaging::{DispatchMessageW, MSG, PM_REMOVE, PeekMessageW, SendMessageW};
        let wait = |ms: u64| {
            let end = std::time::Instant::now() + std::time::Duration::from_millis(ms);
            while std::time::Instant::now() < end {
                let mut m = MSG::default();
                while unsafe { PeekMessageW(&mut m, None, 0, 0, PM_REMOVE) }.as_bool() {
                    unsafe { DispatchMessageW(&m) };
                }
                std::thread::sleep(std::time::Duration::from_millis(2));
            }
        };
        let mut cfg = Config::default();
        cfg.taskbar.enabled = false;
        cfg.preview.enabled = false;
        cfg.general.updates = false;
        cfg.general.show_tray_icon = false;
        cfg.popups = crate::config::PopupsCfg {
            volume: false, mic: false, caps_lock: false, brightness: false, bluetooth: false, bluetooth_gone: false, notifications: false, wifi: false, duration_ms: 1500,
        };
        println!("at first: {}", memory());
        let _queue = crate::ui_thread().unwrap();
        let hwnd = overlay::create().unwrap();
        let (tx, rx) = EventSender::new(hwnd);
        overlay::attach(hwnd, Box::new(App::new(cfg, tx, rx, HANDLE::default()).unwrap()));
        let app = || unsafe { &mut *(windows::Win32::UI::WindowsAndMessaging::GetWindowLongPtrW(hwnd, windows::Win32::UI::WindowsAndMessaging::GWLP_USERDATA) as *mut App) };
        wait(3000);
        println!("started: {}", memory());
        let keep = || app().held_until = Some(u64::MAX);
        app().expand();
        keep();
        wait(1500);
        println!("opened: {}", memory());
        let n = app().panels.len();
        for i in 0..n {
            let id = app().panels[i].id();
            if app().size != SizeClass::Expanded {
                app().expand();
            }
            app().select_tab(id);
            let mut most = (0.0f32, 0);
            for at in 0..75 {
                wait(20);
                let mb = memory().split(' ').nth(1).and_then(|v| v.parse().ok()).unwrap_or(0.0);
                if mb > most.0 {
                    most = (mb, at * 20);
                }
            }
            println!("{id:?}: {} (most {} MB after {} ms)", memory(), most.0, most.1);
        }
        let flush = || unsafe {
            let c = app().dev.d3d.GetImmediateContext().unwrap();
            c.ClearState();
            c.Flush();
            app().dev.rest();
        };
        let open = || {
            if app().size != SizeClass::Expanded {
                app().expand();
            }
        };
        flush();
        println!("flushed: {}", memory());
        for id in [PanelId::Notes, PanelId::Music, PanelId::Search, PanelId::Ai, PanelId::Calendar, PanelId::Widgets, PanelId::Wallpapers, PanelId::Tools, PanelId::Shelf, PanelId::TaskMgr, PanelId::ScreenTime, PanelId::Clipboard, PanelId::Notifications, PanelId::Controls] {
            for _ in 0..40 {
                open();
                app().select_tab(PanelId::Todo);
                wait(50);
                open();
                app().select_tab(id);
                wait(50);
            }
            wait(500);
            flush();
            println!("to {id:?} and back 40 times: {}", memory());
        }
        let turn = |by: i16| unsafe { SendMessageW(hwnd, WM_MOUSEHWHEEL, Some(WPARAM((by as u16 as usize) << 16)), Some(LPARAM(0))) };
        for round in 1..=4 {
            for k in 0..60 {
                // The pointer isn't there, so it closes now and then.
                if app().size != SizeClass::Expanded {
                    app().expand();
                }
                turn(if (k / (n - 1)) % 2 == 0 { -120 } else { 120 });
                wait(60);
            }
            println!("turned {} times: {} (open {})", round * 60, memory(), app().size == SizeClass::Expanded);
            flush();
            println!("   flushed: {}", memory());
        }
        app().held_until = None;
        app().collapse();
        wait(1000);
        println!("closed: {}", memory());
        wait(17_000);
        println!("rested: {}", memory());
        unsafe { windows::Win32::UI::WindowsAndMessaging::DestroyWindow(hwnd).unwrap() };
    }

    #[test]
    fn only_the_closed_island_catches_clicks_inside_the_larger_window() {
        let frame = RectI { left: -1240, top: 50, right: -680, bottom: 318 };
        let pill = RectI { left: -1060, top: 58, right: -860, bottom: 92 };
        let region = island_region(pill, frame);
        assert_eq!(region, RectI { left: 180, top: 8, right: 380, bottom: 42 });
        assert!(region.contains(180, 8) && region.contains(379, 41));
        assert!(!region.contains(179, 8) && !region.contains(380, 8));
        assert!(!region.contains(180, 7) && !region.contains(180, 42));
    }

    #[test]
    fn fullscreen_clock_suppresses_popups_expansion_controls_and_volume_keys() {
        assert!(allows_island_action(false, Presence::Normal));
        assert!(allows_island_action(false, Presence::Slim));
        assert!(!allows_island_action(false, Presence::Hidden));
        assert!(!allows_island_action(false, Presence::FullscreenClock));
        assert!(!allows_island_action(true, Presence::Normal));
        assert_eq!(controls_action(allows_island_action(false, Presence::FullscreenClock)), ControlsAction::WindowsQuickSettings);
    }

    #[test]
    fn the_search_key_works_over_a_fullscreen_video_but_not_over_a_game_holding_the_screen() {
        assert!(calls_over_fullscreen(false, Presence::Hidden, false));
        assert!(calls_over_fullscreen(false, Presence::FullscreenClock, false));
        assert!(!calls_over_fullscreen(false, Presence::Hidden, true));
        assert!(!calls_over_fullscreen(true, Presence::Hidden, false));
        // Nothing hides it: it opens as always.
        assert!(!calls_over_fullscreen(false, Presence::Slim, false));
    }

    #[test]
    fn a_fullscreen_hidden_island_still_follows_the_cursor() {
        // Shown: always polls; paused: never; hidden on one of two screens: polls to follow.
        assert!(polls(true, false, Presence::Normal, false, 1));
        assert!(polls(false, false, Presence::Hidden, true, 2));
        assert!(!polls(false, true, Presence::Hidden, true, 2));
        assert!(!polls(false, true, Presence::Normal, true, 2));
        assert!(!polls(false, false, Presence::Hidden, false, 2));
        assert!(!polls(false, false, Presence::Hidden, true, 1));
    }

    #[test]
    fn a_composition_is_retyped_only_where_it_changed() {
        // Telex: "vie" then "viee" shows "viê", then "vieet" gives "viêt".
        assert_eq!(ime_steps("", "vie"), (0, "vie".into()));
        assert_eq!(ime_steps("vie", "viê"), (1, "ê".into()));
        assert_eq!(ime_steps("viê", "viêt"), (0, "t".into()));
        assert_eq!(ime_steps("viêt", "việt"), (2, "ệt".into()));
        assert_eq!(ime_steps("việt", ""), (4, String::new()));
        assert_eq!(ime_steps("abc", "abc"), (0, String::new()));
    }

    #[test]
    fn the_unread_badge_is_a_small_pill_centred_on_its_line() {
        // #73: smaller than the old 11 pt dot's line, round for one digit.
        let one = strip_badge_rect(10.0, 17.0, 5.0);
        assert_eq!((one.w, one.h), (STRIP_BADGE_H, STRIP_BADGE_H));
        assert!((one.y + one.h / 2.0 - 17.0).abs() < 0.01);
        let two = strip_badge_rect(10.0, 17.0, 11.0);
        assert!(two.w > two.h, "\"9+\" is a pill");
        assert_eq!(two.x, 10.0);
    }

    #[test]
    fn the_island_comes_to_the_front_when_it_opens_or_shows_a_popup() {
        // A top dock that slid out (or Windows' taskbar) may be in front of
        // it by now; Store review: it opened behind a taskbar on top.
        assert!(comes_to_front(SizeClass::Expanded, false));
        assert!(comes_to_front(SizeClass::Popup, false));
        assert!(comes_to_front(SizeClass::Level, false));
        assert!(!comes_to_front(SizeClass::Collapsed, false), "closed, it stays put");
        assert!(!comes_to_front(SizeClass::Idle, false));
        assert!(!comes_to_front(SizeClass::Expanded, true), "never over a game holding the screen (#37)");
    }

    #[test]
    fn the_middle_of_the_music_island_shows_the_title_the_clock_or_nothing() {
        // #57: with the title off, the clock may fill the empty middle.
        assert_eq!(live_middle(SizeClass::Music, true), LiveMiddle::Title);
        assert_eq!(live_middle(SizeClass::Music, false), LiveMiddle::Title);
        assert_eq!(live_middle(SizeClass::Collapsed, true), LiveMiddle::Clock);
        assert_eq!(live_middle(SizeClass::Collapsed, false), LiveMiddle::Empty);
    }

    #[test]
    fn the_clock_fits_between_the_cover_and_the_bars_of_the_closed_island() {
        let full = RectF { x: 0.0, y: 0.0, w: crate::config::IslandCfg::default().collapsed_w, h: 34.0 };
        let mid = live_title_area(full);
        let (k, _) = idle_fit(mid.w, 40.0, 30.0, 0.0);
        assert!(k >= IDLE_MIN_SCALE, "the time stays readable");
    }

    #[test]
    fn the_song_title_goes_between_the_cover_and_the_bars() {
        let full = RectF { x: 12.0, y: 0.0, w: 326.0, h: 34.0 };
        let t = live_title_area(full);
        assert!(t.x >= full.x + LIVE_PAD + LIVE_ART, "after the cover");
        assert!(t.x + t.w <= full.x + full.w - LIVE_PAD - LIVE_BARS_W, "before the bars");
        assert!(t.w > 200.0, "room for a title");
    }

    #[test]
    fn closed_music_subtitle_prefers_lyric_and_falls_back_to_artist() {
        let mut live = crate::panels::Live {
            art: None,
            color: crate::config::Rgba(0xFF, 0xFF, 0xFF, 0xFF),
            playing: true,
            title: "Song".into(),
            artist: "Artist".into(),
            lyric: Some("Current lyric line".into()),
            next_lyric_ms: Some(2_400),
        };
        assert_eq!(live_subtitle(&live), "Current lyric line");
        live.lyric = Some(String::new());
        assert_eq!(live_subtitle(&live), "Artist");
        live.lyric = None;
        assert_eq!(live_subtitle(&live), "Artist");
    }

    #[test]
    fn closed_lyric_timer_only_arms_while_closed_visible_and_playing() {
        let live = crate::panels::Live {
            art: None,
            color: crate::config::Rgba(0xFF, 0xFF, 0xFF, 0xFF),
            playing: true,
            title: "Song".into(),
            artist: "Artist".into(),
            lyric: Some("Line".into()),
            next_lyric_ms: Some(1_800),
        };
        assert_eq!(closed_lyric_delay(SizeClass::Music, false, Presence::Normal, Some(&live)), Some(1_800));
        assert_eq!(closed_lyric_delay(SizeClass::Expanded, false, Presence::Normal, Some(&live)), None);
        assert_eq!(closed_lyric_delay(SizeClass::Collapsed, false, Presence::Normal, Some(&live)), None);
        assert_eq!(closed_lyric_delay(SizeClass::Slim, false, Presence::Slim, Some(&live)), None);
        assert_eq!(closed_lyric_delay(SizeClass::Music, true, Presence::Normal, Some(&live)), None);
        assert_eq!(closed_lyric_delay(SizeClass::Music, false, Presence::Hidden, Some(&live)), None);
        let paused = crate::panels::Live { playing: false, ..live };
        assert_eq!(closed_lyric_delay(SizeClass::Music, false, Presence::Normal, Some(&paused)), None);
    }

    #[test]
    fn a_long_clock_shrinks_to_fit_then_lets_the_day_go() {
        // Fits: as it is.
        assert_eq!(idle_fit(150.0, 50.0, 40.0, 14.0), (1.0, true));
        // A little too long (Spanish "06:43 p. m." and "sab. 12 dic.", #47): smaller.
        let (k, day) = idle_fit(150.0, 70.0, 62.0, 14.0);
        assert!(day && k < 1.0 && k >= IDLE_MIN_SCALE);
        assert!((70.0 + IDLE_GAP + 62.0 + 14.0) * k <= 150.0 - 2.0 * IDLE_PAD + 0.01);
        // Far too long: the day goes, the time and dot stay whole.
        assert_eq!(idle_fit(150.0, 70.0, 140.0, 14.0), (1.0, false));
        // Scaled clock (#62) uses scaled gap and padding, and still drops a very long day.
        assert_eq!(idle_fit_scaled(222.0, 75.0, 60.0, 0.0, IDLE_GAP * 1.5, IDLE_PAD * 1.5), (1.0, true));
        assert_eq!(idle_fit_scaled(222.0, 90.0, 180.0, 14.0, IDLE_GAP * 1.5, IDLE_PAD * 1.5), (1.0, false));
        // Only the time is wanted: no room is kept for a day.
        assert_eq!(idle_fit(150.0, 70.0, 0.0, 14.0), (1.0, false));
    }
    use crate::config::Rgba;

    #[test]
    fn the_tray_icon_can_be_hidden_with_or_without_the_dock() {
        let mut cfg = Config::default();
        cfg.general.show_tray_icon = false;
        // A right-click on the island has its menu (#22).
        assert!(!tray_visible(&cfg));
        cfg.general.show_tray_icon = true;
        assert!(tray_visible(&cfg));
    }

    #[test]
    fn the_thin_line_takes_the_music_colour_only_when_asked() {
        let song = Rgba(0xE0, 0xE0, 0xE0, 0xFF);
        assert_eq!(slim_glow(Some(song), true), Some(Rgba(0xE0, 0xE0, 0xE0, 0xCC)));
        assert_eq!(slim_glow(Some(song), false), None, "off: the line keeps the island's own colour");
        assert_eq!(slim_glow(None, true), None, "nothing playing");
    }

    fn notice(aumid: &str) -> PopupKind {
        PopupKind::Notification { app: "App".into(), title: "Hi".into(), body: String::new(), aumid: aumid.into() }
    }

    #[test]
    fn a_notification_showing_opens_the_island_on_its_tab() {
        let ids = [PanelId::Music, PanelId::Notifications];
        assert_eq!(tab_on_open(Some(&notice("a.b")), &ids, 0), 1);
        assert_eq!(tab_on_open(Some(&PopupKind::Error("x".into())), &ids, 0), 0, "other popups keep the tab");
        assert_eq!(tab_on_open(None, &ids, 0), 0);
        assert_eq!(tab_on_open(Some(&notice("a.b")), &[PanelId::Music], 0), 0, "no tab to show it in");
    }

    #[test]
    fn a_click_on_a_notification_opens_the_app_it_came_from() {
        assert_eq!(app_of_popup(Some(&notice("com.squirrel.Discord.Discord"))), Some(("com.squirrel.Discord.Discord", "App")));
        assert_eq!(app_of_popup(Some(&notice(""))), None, "nothing known to open");
        assert_eq!(app_of_popup(Some(&PopupKind::Error("x".into()))), None);
        assert_eq!(app_of_popup(None), None);
    }

    #[test]
    fn windows_quick_settings_on_the_battery_takes_the_controls_tab_off_the_island() {
        use crate::config::BatteryOpens;
        let mut cfg = Config::default();
        assert!(panel_ids(&cfg).contains(&PanelId::Controls));
        cfg.taskbar.battery = BatteryOpens::Windows;
        // With the dock off, the battery button isn't there: the tab stays.
        assert!(panel_ids(&cfg).contains(&PanelId::Controls));
        cfg.taskbar.enabled = true;
        let ids = panel_ids(&cfg);
        assert!(!ids.contains(&PanelId::Controls));
        assert_eq!(ids.len(), panel_ids(&Config::default()).len() - 1);
    }

    #[test]
    fn a_solid_closed_island_hides_what_is_behind_but_the_open_one_stays_glass() {
        use crate::config::{Backdrop, Rgba, Theme};
        for size in [SizeClass::Slim, SizeClass::Idle, SizeClass::Collapsed] {
            assert!(solid_closed(true, size));
            assert!(!solid_closed(false, size));
        }
        assert!(!solid_closed(true, SizeClass::Expanded));
        let glass = Theme { tint: Rgba(0x20, 0x30, 0x40, 0x80), ..Theme::default() };
        let s = solid_of(glass.clone());
        assert_eq!((s.backdrop, s.tint), (Backdrop::Solid, Rgba(0x20, 0x30, 0x40, 0xFF)));
        assert_eq!(s.text, glass.text);
    }

    #[test]
    fn the_music_colour_is_on_the_closed_island_only() {
        let c = Some(Rgba(250, 250, 250, 255));
        for size in [SizeClass::Slim, SizeClass::Idle, SizeClass::Collapsed, SizeClass::Level, SizeClass::Popup] {
            assert_eq!(music_colour(c, true, size), c, "{size:?}");
        }
        assert_eq!(music_colour(c, true, SizeClass::Expanded), None, "open, the text must stay easy to read");
        assert_eq!(music_colour(c, false, SizeClass::Collapsed), None, "not chosen");
        assert_eq!(music_colour(None, true, SizeClass::Collapsed), None);
    }

    #[test]
    fn notch_opened_from_the_dock_waits_for_the_pointer() {
        assert!(held_open(Some(6_000), 1_000));
        assert!(!held_open(Some(6_000), 6_000));
        assert!(!held_open(None, 1_000));
    }

    #[test]
    fn the_calendar_stands_in_for_silent_music_only() {
        let (m, c) = (Some(0), Some(1));
        assert_eq!(first_tab(0, m, c, false, false), (1, true));
        assert_eq!(first_tab(1, m, c, true, true), (0, false));
        // Picked by hand, it stays; other tabs always do.
        assert_eq!(first_tab(1, m, c, true, false), (1, false));
        assert_eq!(first_tab(4, m, c, false, false), (4, false));
        assert_eq!(first_tab(0, m, None, false, false), (0, false));
    }

    #[test]
    fn battery_opens_the_notch_tab_or_windows_quick_settings() {
        assert_eq!(controls_action(true), ControlsAction::Notch);
        assert_eq!(controls_action(false), ControlsAction::WindowsQuickSettings);
    }

    #[test]
    fn characters_that_come_in_two_are_put_together() {
        let mut half = None;
        assert_eq!(joined(&mut half, u16::from(b'a')), Some('a'));
        assert_eq!(joined(&mut half, 0xD83D), None);
        assert_eq!(joined(&mut half, 0xDC4D), Some('👍'));
        assert_eq!(joined(&mut half, 0xD83D), None);
        assert_eq!(joined(&mut half, u16::from(b'b')), Some('b'));
        assert_eq!(joined(&mut half, 0xDC4D), None);
    }

    #[test]
    fn slim_line_redraws_when_the_music_colour_changes() {
        let (a, b) = (Some(Rgba(1, 2, 3, 255)), Some(Rgba(9, 9, 9, 255)));
        assert!(needs_redraw(SizeClass::Slim, true, a, b));
        assert!(needs_redraw(SizeClass::Slim, true, None, a));
        assert!(!needs_redraw(SizeClass::Slim, true, a, a));
        assert!(needs_redraw(SizeClass::Collapsed, true, a, a));
        assert!(!needs_redraw(SizeClass::Expanded, false, a, b));
    }

    #[test]
    #[ignore = "a picture for the README"]
    fn picture_closed() {
        let theme = crate::config::Theme::default();
        crate::ui::painter::shot::clear("closed", 160, 30, |p| draw_idle(p, RectF { x: 0.0, y: 0.0, w: 160.0, h: 30.0 }, &theme, ClockDate::Day, None, None, 1.0));
    }
}