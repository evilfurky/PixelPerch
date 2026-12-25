//! One dock window (one per monitor): a glass dock in the middle of its
//! side, drawn from a `BarScene`, and hit-tested for clicks. As a notch it
//! hangs flush from the edge with curved shoulders at both ends (the window
//! includes them; the buttons sit in the body between); as an island it is
//! a rounded pill floating off the edge.
//!
//! The dock is only as long as its contents. When that length changes it
//! springs to the new one the way the island does: growing moves the window
//! first and grows the glass from where it was; shrinking shrinks the glass
//! inside the window, which follows once the animation ends
//! (`finish_shrink`).

use std::sync::Once;

use std::f32::consts::FRAC_PI_2;

use windows::Foundation::Numerics::Vector2;
use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, WPARAM};
use windows::Win32::Graphics::Direct2D::ID2D1Bitmap1;
use windows::Win32::Graphics::Dwm::{DWMWA_USE_HOSTBACKDROPBRUSH, DwmSetWindowAttribute};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::WindowsAndMessaging::{
    CS_DBLCLKS, CreateWindowExW, DefWindowProcW, DestroyWindow, GWL_EXSTYLE, GetWindowLongW, HWND_TOPMOST, SET_WINDOW_POS_FLAGS, SWP_NOZORDER, IDC_ARROW, LoadCursorW, MA_NOACTIVATE,
    RegisterClassExW, SWP_HIDEWINDOW, SWP_NOACTIVATE, SWP_NOMOVE, SWP_NOSIZE, SWP_SHOWWINDOW, SetWindowPos, WM_MOUSEACTIVATE, WNDCLASSEXW, WS_EX_NOACTIVATE,
    WS_EX_NOREDIRECTIONBITMAP, WS_EX_TOOLWINDOW, WS_EX_TOPMOST, WS_POPUP,
};
use windows::core::{BOOL, PCWSTR, Result, w};

use super::geometry::{self, Side};
use super::hide::{self, Hiding, Place};
use super::drop;
use super::layout::{BUTTON_W, Contents, DOCK_PAD, DockParts, TRAY_W, layout_dock, stretch};
use super::lens::{GROWTH, Lens};
use crate::config::{BarShape, Rgba, StartLogo, StatusItem, TaskbarCfg, Theme, VerticalAlign, resolved_status_order};
use crate::controls::panel::{battery_color, battery_glyph};
use crate::layout::{RectF, RectI};
use crate::log;
use windows::Win32::Graphics::Gdi::{CreateRectRgn, SetWindowRgn};
use crate::monitors::MonitorInfo;
use crate::render::device::RenderDevice;
use crate::render::island::IslandVisual;
use crate::render::shoulder::Edge;
use crate::ui::painter::{Align, Painter, TextCache, TextStyle, draw_on};

pub const CLASS: PCWSTR = w!("PixelPerchBar");

/// The dock's corner radius (DIP).
const DOCK_RADIUS: f32 = 14.0;
/// A notch dock's curved shoulders where it meets the screen edge (DIP).
const SHOULDER: f32 = 10.0;

/// How much of a tucked dock's window stays on the screen's edge (px).
const STRIP_PX: i32 = 2;

/// `dip` moved to the nearest whole number of pixels at `scale`: two glass
/// pieces that meet there share no half-covered row (a dark seam).
fn whole_px_dip(dip: f32, scale: f32) -> f32 {
    (dip * scale).round() / scale
}
/// The magnifier on the search button (DIP).
const SEARCH_ICON: f32 = 19.0;
/// The Windows logo on the Start button (DIP).
const LOGO: f32 = 16.0;
const LOGO_GAP: f32 = 1.5;
/// The square behind an icon (DIP): its size, the least room left on each
/// side across the dock, and the least gap to the next one.
const HIGHLIGHT: f32 = 28.0;
const HIGHLIGHT_EDGE: f32 = 4.0;
const HIGHLIGHT_APART: f32 = 4.0;
const HIGHLIGHT_RADIUS: f32 = 7.0;
/// The battery's and clock's highlight: this far inside their cell (DIP).
const WIDE_INSET: f32 = 3.0;
const HOVER_ALPHA: u8 = 0x1A;
/// The glass's lit rim, on the side facing the middle of the screen.
const RIM: Rgba = Rgba(0xFF, 0xFF, 0xFF, 0x1A);
const LINE_H: f32 = 16.0;
const TEXT_SIZE: f32 = 12.0;
/// The network's speed, always showing: two short lines.
const SPEED_TEXT: f32 = 11.0;
/// The widest the speed gets, "↓ 99.9M", at SPEED_TEXT.
const SPEED_TEXT_MAX: f32 = 40.0;
/// Between the network icon and its speed.
const SPEED_GAP: f32 = 5.0;
const BATTERY_ICON: f32 = 16.0;
/// Between the battery's icon and its percentage.
const BATTERY_GAP: f32 = 3.0;
/// App icons (DIP).
pub const ICON: f32 = 20.0;
/// Space between a larger icon and the edge of its highlight, together.
const ICON_ROOM: f32 = 6.0;
/// A tray icon (Windows' small icon size) and the "^" arrow.
pub const TRAY_ICON: f32 = 16.0;
const CHEVRON: f32 = 12.0;
/// The running pill (DIP): thickness, and its length for a running app and
/// for the one in front.
const PILL_THICK: f32 = 3.0;
const PILL_RUNNING: f32 = 6.0;
const PILL_ACTIVE: f32 = 16.0;
/// Behind the app in front, and behind one asking for attention.
const ACTIVE_ALPHA: u8 = 0x1E;
const FLASH_ALPHA: u8 = 0x60;
/// An unread badge (DIP): its height, its text, and how far it hangs over
/// the icon's corner.
const BADGE_H: f32 = 13.0;
const BADGE_TEXT: f32 = 9.0;
const BADGE_OVER: f32 = 5.0;
const BADGE_COLOR: Rgba = Rgba(0xE5, 0x39, 0x4B, 0xFF);
/// An icon grown less than this is drawn as it is.
const ZOOM_MIN: f32 = 1.02;
/// Segoe Fluent Icons: "more" and a plain app, for one without an icon.
const GLYPH_MIC: char = '\u{E720}';
const GLYPH_MIC_OFF: char = '\u{EC54}';
const MIC_ICON: f32 = 15.0;
const GLYPH_WIFI: char = '\u{E701}';
const GLYPH_WIFI_1: char = '\u{E871}';
const GLYPH_WIFI_2: char = '\u{E872}';
const GLYPH_WIFI_3: char = '\u{E873}';
const GLYPH_WIRED: char = '\u{E839}';
/// The speaker with no, one, two and three waves.
const GLYPH_SOUND: [char; 4] = ['\u{E992}', '\u{E993}', '\u{E994}', '\u{E995}'];
const GLYPH_SOUND_MUTED: char = '\u{E74F}';
/// Quick settings: sliders.
const GLYPH_QUICK: char = '\u{E9E9}';
const MUTED: Rgba = Rgba(0xFF, 0x6B, 0x6B, 0xFF);
const GLYPH_MORE: char = '\u{E712}';
const GLYPH_SEARCH: char = '\u{E721}';
const GLYPH_APP: char = '\u{ECAA}';

/// What a point on the dock is.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum BarHit {
    Start,
    Search,
    Task(usize),
    More,
    Tray(usize),
    Chevron,
    Mic,
    /// The keyboard language.
    Lang,
    /// The network; a click shows its speed.
    Net,
    /// The speaker; a click opens the volume, the wheel turns it.
    Sound,
    /// Quick settings, on a PC without a battery.
    Quick,
    Battery,
    Clock,
    /// The strip that shows the desktop.
    Desktop,
}

/// The microphone, as its button shows it.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Mic {
    pub muted: bool,
    /// An app is listening.
    pub in_use: bool,
}

/// The network, as its button shows it.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Net {
    /// Wi-Fi, with its signal bars (0..=4) when Windows knows them.
    Wifi(Option<u8>),
    Wired,
    Offline,
}

/// The speaker, as its button shows it: only what its glyph can tell
/// apart, so the dock redraws when that changes and not on every step.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Sound {
    pub muted: bool,
    /// 0 (silent) to 3.
    pub waves: u8,
}

impl Sound {
    pub fn of(level: f32, muted: bool) -> Sound {
        let waves = match level {
            l if l < 0.01 => 0,
            l if l < 0.34 => 1,
            l if l < 0.67 => 2,
            _ => 3,
        };
        Sound { muted, waves }
    }

    fn glyph(self) -> char {
        if self.muted { GLYPH_SOUND_MUTED } else { GLYPH_SOUND[usize::from(self.waves.min(3))] }
    }
}

/// Everything a dock shows, built by the host for each draw.
pub struct BarScene {
    /// (time, date), when the dock has a clock.
    pub clock: Option<(String, String)>,
    pub accent: Rgba,
    pub hover: Option<BarHit>,
    /// With the button for Windows' search.
    pub search: bool,
    /// `None` on a PC without one, or when its button is off.
    pub mic: Option<Mic>,
    /// The keyboard language, with more than one to switch between.
    pub lang: Option<super::lang::LangLabel>,
    /// The Start button's colours.
    pub start_logo: StartLogo,
    /// With the Start button (#40).
    pub start: bool,
    /// (percent, charging); `None` on a PC without a battery.
    pub battery: Option<(u8, bool)>,
    /// `None` when its button is off.
    pub net: Option<Net>,
    /// The speed each way (bytes a second), when it always shows.
    pub net_rates: Option<(f64, f64)>,
    /// `None` without a speaker, or when its button is off.
    pub sound: Option<Sound>,
    /// The quick settings button, in the battery's place on a PC.
    pub quick: bool,
    /// Every app, pinned ones first. Those that don't fit go under "more".
    pub tasks: Vec<TaskCell>,
    /// The tray icons kept on the dock (a missing picture leaves a gap).
    pub tray: Vec<Option<ID2D1Bitmap1>>,
    /// The "^" button when icons are kept off the dock: whether its
    /// flyout is open.
    pub chevron: Option<bool>,
    /// With the "Show desktop" strip at the end.
    pub desktop: bool,
    /// Its short line; without it the strip shows only under the pointer.
    pub desktop_line: bool,
}

impl BarScene {
    /// The clock is independent of the system tray. Remove controls before
    /// layout so they leave neither empty slots nor invisible click targets.
    pub(super) fn with_tray(mut self, show: bool) -> Self {
        if !show {
            self.tray.clear();
            self.chevron = None;
            self.mic = None;
            self.lang = None;
            self.battery = None;
            self.net = None;
            self.net_rates = None;
            self.sound = None;
            self.quick = false;
            self.desktop = false;
            self.desktop_line = false;
        }
        self
    }
}

/// One app's button.
pub struct TaskCell {
    pub icon: Option<ID2D1Bitmap1>,
    /// A larger one, for when it grows under the pointer.
    pub large: Option<ID2D1Bitmap1>,
    /// Unread notifications, as its badge says it.
    pub badge: Option<String>,
    pub running: bool,
    /// One of its windows is in front.
    pub active: bool,
    /// One of its windows asks for attention.
    pub flashing: bool,
}

/// Whether a dock is to come above other topmost windows: its strip always,
/// the whole dock only after it has moved.
fn comes_forward(place: Place, moved: bool) -> bool {
    match place {
        Place::Tucked => true,
        Place::Out => moved,
        Place::Gone => false,
    }
}

pub struct Bar {
    pub hwnd: HWND,
    pub monitor: MonitorInfo,
    pub visual: IslandVisual,
    /// Every part, in window DIPs.
    pub parts: DockParts,
    pub hits: Vec<(RectF, BarHit)>,
    /// The icons' growth under the pointer.
    pub lens: Lens,
    /// What was last drawn, to draw again as the icons grow.
    scene: Option<BarScene>,
    /// The part the highlight is on, to keep it there as the parts move.
    hovered: Option<BarHit>,
    /// Its window has moved since it last came in front (see `raise`).
    moved: bool,
    /// The strip the dock has along its edge (physical px).
    pub area: RectI,
    /// The strip Windows holds for this dock as an app bar, if any.
    pub appbar: Option<RectI>,
    /// Where the window is (physical px); longer than `dock` while it shrinks.
    pub rect: RectI,
    /// Where the window was when its parts were laid out: `hits` count from
    /// there, also while the dock is tucked and the window only a strip.
    laid: RectI,
    /// Where the dock is (physical px); `None` until the first draw.
    dock: Option<RectI>,
    /// The same while it isn't swollen under the pointer.
    rest: Option<RectI>,
    /// A shrink is animating; the window follows when it ends.
    shrinking: bool,
    /// Where the window takes the pointer, when not all of it (see `clip`).
    clipped: Option<RectI>,
    /// Whether it makes way for windows (see `hide`).
    pub hiding: Hiding,
    /// Sliding into its edge; the window becomes a strip when it ends.
    tucking: bool,
    /// The pointer is pushing against its edge; `TIMER_EDGE` runs.
    pub edge_touched: bool,
    pub side: Side,
    /// Thickness and gap from the screen edge (DIP).
    thick: f32,
    /// How large the app icons are, as far as the thickness allows.
    icons: f32,
    gap: f32,
    /// The edge a notch dock hangs from; `None` for an island.
    hang: Option<Edge>,
    /// Along the screen's whole edge rather than fitted to its contents.
    pub full: bool,
    /// Down a side: icons start at the top rather than being centred.
    top: bool,
    status_order: [StatusItem; 8],
}

fn register_class() {
    static ONCE: Once = Once::new();
    ONCE.call_once(|| unsafe {
        let Ok(instance) = GetModuleHandleW(None) else { return };
        let wc = WNDCLASSEXW {
            cbSize: size_of::<WNDCLASSEXW>() as u32,
            style: CS_DBLCLKS,
            lpfnWndProc: Some(wndproc),
            hInstance: instance.into(),
            hCursor: LoadCursorW(None, IDC_ARROW).unwrap_or_default(),
            lpszClassName: CLASS,
            ..Default::default()
        };
        RegisterClassExW(&wc);
    });
}

fn create_window(r: RectI) -> Result<HWND> {
    register_class();
    unsafe {
        let instance = GetModuleHandleW(None)?;
        let hwnd = CreateWindowExW(
            WS_EX_TOOLWINDOW | WS_EX_TOPMOST | WS_EX_NOACTIVATE | WS_EX_NOREDIRECTIONBITMAP,
            CLASS,
            w!("PixelPerch taskbar"),
            WS_POPUP,
            r.left,
            r.top,
            r.width(),
            r.height(),
            None,
            None,
            Some(instance.into()),
            None,
        )?;
        // Opt in to the compositor's blurred host backdrop (the glass).
        let on = BOOL(1);
        let _ = DwmSetWindowAttribute(
            hwnd,
            DWMWA_USE_HOSTBACKDROPBRUSH,
            (&on as *const BOOL).cast(),
            size_of::<BOOL>() as u32,
        );
        Ok(hwnd)
    }
}

unsafe extern "system" fn wndproc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    if msg == WM_MOUSEACTIVATE {
        return LRESULT(MA_NOACTIVATE as isize);
    }
    if let Some(r) = super::route(hwnd, msg, wp, lp) {
        return r;
    }
    unsafe { DefWindowProcW(hwnd, msg, wp, lp) }
}

fn size_of_rect(r: RectI) -> Vector2 {
    Vector2 { x: r.width() as f32, y: r.height() as f32 }
}

/// Where `inner` starts inside `outer` (physical px).
fn offset_in(inner: RectI, outer: RectI) -> Vector2 {
    Vector2 { x: (inner.left - outer.left) as f32, y: (inner.top - outer.top) as f32 }
}

fn contains(outer: RectI, inner: RectI) -> bool {
    inner.left >= outer.left && inner.top >= outer.top && inner.right <= outer.right && inner.bottom <= outer.bottom
}

const ZERO: Vector2 = Vector2 { x: 0.0, y: 0.0 };

/// How much taller than its set size the dock always is (DIP): as tall as
/// it grows under the pointer, whose room and corners look better, so it
/// no longer shrinks back once the pointer leaves.
fn rest_swell() -> f32 {
    Lens::full(0.0).swell()
}

/// How much more the dock grows under the pointer (DIP), fully in.
const BUMP: f32 = 4.0;

/// The dock's bump for `lens`, in step with its effect.
fn bump(lens: &Lens) -> f32 {
    BUMP * lens.swell() / Lens::full(0.0).swell()
}

/// Whether the dock, gone down to `dock`, stays in its `window`: moving a
/// window and the glass's new place inside it reach the screen a frame
/// apart, and the dock jumped.
fn settles_in(window: RectI, dock: RectI, place: Place) -> bool {
    place == Place::Out && contains(window, dock)
}

/// The gap to the screen's edge and the corners' radius (DIP). Full width,
/// the dock lies flat on the edge with square corners, like Windows' own
/// taskbar (#37).
fn flat(full: bool, gap: f32) -> (f32, f32) {
    if full { (0.0, 0.0) } else { (gap, DOCK_RADIUS) }
}

/// `dock` in the window's own coordinates, for the window's region: the
/// pointer beside the dock goes to what is under it.
fn region_in(dock: RectI, window: RectI) -> RectI {
    RectI { left: dock.left - window.left, top: dock.top - window.top, right: dock.right - window.left, bottom: dock.bottom - window.top }
}

impl Bar {
    /// A dock on `side` of `mon`. It shows on its first draw.
    pub fn new(dev: &RenderDevice, mon: &MonitorInfo, cfg: &TaskbarCfg, side: Side) -> Result<Bar> {
        let (thick, gap) = (cfg.height_dip(), cfg.gap_dip());
        let notch = cfg.shape == BarShape::Notch;
        let hang = notch.then(|| edge_of(side));
        let full = cfg.width == crate::config::BarWidth::Full;
        let top = cfg.vertical_align == VerticalAlign::Top;
        let (edge, _) = flat(full, gap);
        let area = geometry::reserve_rect(mon.rect, mon.scale, thick + rest_swell(), edge, side);
        let first = geometry::dock_rect(area, mon.scale, thick, edge, thick, side, top);
        let hwnd = create_window(first)?;
        let visual = match IslandVisual::new(dev, hwnd) {
            Ok(v) => v,
            Err(e) => {
                unsafe {
                    let _ = DestroyWindow(hwnd);
                }
                return Err(e);
            }
        };
        let mut visual = visual;
        visual.set_pace(cfg.speed.pace());
        // From here, Drop destroys the window.
        let mut bar = Bar {
            hwnd,
            monitor: mon.clone(),
            visual,
            parts: DockParts::default(),
            hits: Vec::new(),
            hovered: None, moved: false,
            lens: Lens::default(),
            scene: None,
            area,
            appbar: None,
            rect: first,
            laid: first,
            dock: None,
            rest: None,
            shrinking: false,
            clipped: None,
            hiding: Hiding::default(),
            tucking: false,
            edge_touched: false,
            side,
            thick,
            icons: icon_scale(cfg.icon_scale(), thick),
            gap,
            hang,
            full,
            top,
            status_order: resolved_status_order(&cfg.status_order),
        };
        bar.place(dev)?;
        drop::accept(hwnd);
        Ok(bar)
    }

    /// Takes the dock's strip on its monitor's edge (again after a monitor
    /// change) and puts a drawn dock back in the middle of it.
    pub fn place(&mut self, dev: &RenderDevice) -> Result<()> {
        let s = self.monitor.scale;
        self.area = geometry::reserve_rect(self.monitor.rect, s, self.thick + rest_swell(), self.edge_gap(), self.side);
        // One surface big enough for any size the dock can take.
        let more = (Lens::full(0.0).swell() * s).ceil();
        let (mw, mh) = if self.side.is_vertical() { (more, 0.0) } else { (0.0, more) };
        self.visual.resize_content(dev, self.area.width() as f32 + mw, self.area.height() as f32 + mh)?;
        if self.dock.is_some() {
            self.lens = Lens::default();
            let dock = self.dock_for(self.parts.len, rest_swell());
            self.rest = Some(dock);
            self.jump_to(dock)?;
        }
        Ok(())
    }

    /// Where a dock with contents `len` long goes, swollen by `swell` (DIP).
    fn dock_for(&self, len: f32, swell: f32) -> RectI {
        geometry::dock_rect(self.area, self.monitor.scale, self.thick + swell, self.edge_gap(), self.dock_len(len), self.side, self.top)
    }

    /// Between the dock and the screen's edge (DIP): none while full width.
    fn edge_gap(&self) -> f32 {
        flat(self.full, self.gap).0
    }

    fn radius_dip(&self) -> f32 {
        flat(self.full, self.gap).1
    }

    fn radius_px(&self) -> f32 {
        self.radius_dip() * self.monitor.scale
    }

    /// The notch's shoulder width at each end (DIP); 0 for an island, and
    /// for a dock lying flat across the whole edge.
    fn shoulder(&self) -> f32 {
        if self.hang.is_some() && !self.full { whole_px_dip(SHOULDER, self.monitor.scale) } else { 0.0 }
    }

    fn shoulder_px(&self) -> f32 {
        (self.shoulder() * self.monitor.scale).round()
    }

    /// The dock's length (DIP) for contents `len` long: plus the shoulders.
    fn dock_len(&self, len: f32) -> f32 {
        len + 2.0 * self.shoulder()
    }

    /// Where the body (the buttons' strip) starts inside the dock (DIP).
    fn body_start(&self) -> (f32, f32) {
        if self.side.is_vertical() { (0.0, self.shoulder()) } else { (self.shoulder(), 0.0) }
    }

    /// Moves the window to the dock's place `r`: a strip along the screen's
    /// edge while the dock is tucked away, and unseen while it is gone.
    fn set_window(&mut self, r: RectI) -> Result<()> {
        let place = self.hiding.place();
        let r = if place == Place::Tucked { hide::strip_rect(r, self.monitor.rect, STRIP_PX, self.side) } else { r };
        self.rect = r;
        let show = if place == Place::Gone { SWP_HIDEWINDOW } else { SWP_SHOWWINDOW };
        // It keeps its place among the topmost windows: Windows may just be
        // bringing the windows back (Win+D), and one it puts behind a dock
        // that has come in front of another topmost window would stay on top
        // of everything (#194). `raise` follows once they have settled.
        let order = if self.is_topmost() { SWP_NOZORDER } else { SET_WINDOW_POS_FLAGS(0) };
        unsafe { SetWindowPos(self.hwnd, Some(HWND_TOPMOST), r.left, r.top, r.width(), r.height(), SWP_NOACTIVATE | show | order)? };
        self.moved = true;
        self.clip(None);
        Ok(())
    }

    /// Lets the window take the pointer on `dock` only (or on all of it).
    fn clip(&mut self, dock: Option<RectI>) {
        if self.clipped == dock {
            return;
        }
        self.clipped = dock;
        unsafe {
            // The window owns the region from here on.
            let region = dock.map(|d| region_in(d, self.rect)).map(|r| CreateRectRgn(r.left, r.top, r.right, r.bottom));
            if SetWindowRgn(self.hwnd, region, true) == 0 {
                log::debug("taskbar region failed");
            }
        }
    }

    /// Puts the glass on `dock` at once, the window staying where it is when
    /// it has room (see `settles_in`).
    fn settle(&mut self, dock: RectI) -> Result<()> {
        if !settles_in(self.rect, dock, self.hiding.place()) {
            return self.jump_to(dock);
        }
        self.dock = Some(dock);
        self.shrinking = false;
        let (r, sh) = (self.radius_px(), self.shoulder_px());
        self.visual.set_shape(size_of_rect(dock), offset_in(dock, self.rect), r, self.hang, sh, false)?;
        self.clip(Some(dock));
        Ok(())
    }

    fn is_topmost(&self) -> bool {
        unsafe { GetWindowLongW(self.hwnd, GWL_EXSTYLE) as u32 & WS_EX_TOPMOST.0 != 0 }
    }

    /// Above other topmost windows again: a dock that has moved, and a tucked
    /// one's strip, as a window over it would take the pointer that calls the
    /// dock. Only once the windows have settled (see `set_window`).
    pub fn raise(&mut self) {
        let moved = std::mem::take(&mut self.moved);
        // Never over a game that holds the screen: it would minimise (#37).
        if comes_forward(self.hiding.place(), moved) && !crate::monitors::game_holds_screen() {
            unsafe {
                let _ = SetWindowPos(self.hwnd, Some(HWND_TOPMOST), 0, 0, 0, 0, SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE);
            }
        }
    }

    /// Back above our tray window, which has just come in front: while the
    /// desktop shows, Windows remembers the order the windows had (#194).
    pub fn raise_again(&mut self) {
        self.moved = true;
        self.raise();
    }

    /// Where the dock is when out and the pointer elsewhere (physical px);
    /// `None` until drawn.
    pub fn dock(&self) -> Option<RectI> {
        self.rest
    }

    pub(super) fn keep_open_strip(&self) -> RectI {
        hide::keep_open_strip(self.dock.unwrap_or(self.rect), self.monitor.rect, STRIP_PX, self.side)
    }

    /// Where the pointer calls a tucked dock.
    pub fn strip(&self) -> RectI {
        hide::strip_rect(self.dock.unwrap_or(self.rect), self.monitor.rect, STRIP_PX, self.side)
    }

    /// From its place to just past its edge (px).
    fn way_out(&self) -> Vector2 {
        let t = ((self.thick + self.edge_gap()) * self.monitor.scale).ceil();
        match self.side {
            Side::Left => Vector2 { x: -t, y: 0.0 },
            Side::Right => Vector2 { x: t, y: 0.0 },
            Side::Top => Vector2 { x: 0.0, y: -t },
            Side::Bottom => Vector2 { x: 0.0, y: t },
        }
    }

    /// Back to its full window, the dock itself still past the edge. Draw
    /// it, then `slide_in`.
    pub fn open_up(&mut self) -> Result<()> {
        self.tucking = false;
        self.dock.map_or(Ok(()), |d| self.jump_to(d))
    }

    pub fn slide_in(&self) -> Result<()> {
        self.visual.slide(ZERO, 1.0, false)
    }

    /// Off to where `hiding` says, coming from `was`.
    pub fn put_away(&mut self, was: Place) -> Result<()> {
        self.lens = Lens::default();
        if let Some(rest) = self.rest.filter(|r| self.dock.is_some_and(|d| d != *r)) {
            self.jump_to(rest)?;
        }
        let slides = was == Place::Out && self.hiding.place() == Place::Tucked;
        self.tucking = slides;
        self.visual.slide(self.way_out(), 0.0, slides)?;
        match self.dock {
            Some(d) if !slides => self.set_window(d),
            _ => Ok(()),
        }
    }

    /// Puts the window and the glass on `dock` at once.
    fn jump_to(&mut self, dock: RectI) -> Result<()> {
        self.dock = Some(dock);
        self.shrinking = false;
        self.set_window(dock)?;
        let (r, sh) = (self.radius_px(), self.shoulder_px());
        self.visual.set_shape(size_of_rect(dock), ZERO, r, self.hang, sh, false)
    }

    /// Springs the dock to `dock` (see the module notes).
    fn spring_to(&mut self, dock: RectI) -> Result<()> {
        let Some(old) = self.dock else { return self.jump_to(dock) };
        if old == dock {
            return Ok(());
        }
        self.dock = Some(dock);
        let (r, hang, sh) = (self.radius_px(), self.hang, self.shoulder_px());
        if contains(self.rect, dock) {
            self.shrinking = true;
            // Growing back inside a window kept larger: all of it again.
            self.clip(None);
            return self.visual.set_shape(size_of_rect(dock), offset_in(dock, self.rect), r, hang, sh, true);
        }
        // Growing: the glass starts where it was, inside the new window.
        self.shrinking = false;
        self.visual.set_shape(size_of_rect(old), offset_in(old, dock), r, hang, sh, false)?;
        self.set_window(dock)?;
        self.visual.set_shape(size_of_rect(dock), ZERO, r, hang, sh, true)
    }

    /// After a shrink's animation: the window follows the dock. Returns
    /// whether it moved (and so needs a redraw).
    pub fn finish_shrink(&mut self) -> Result<bool> {
        if std::mem::take(&mut self.tucking) {
            self.shrinking = false;
            return self.dock.map_or(Ok(false), |d| self.jump_to(d).map(|_| false));
        }
        if !std::mem::take(&mut self.shrinking) {
            return Ok(false);
        }
        let Some(dock) = self.dock else { return Ok(false) };
        self.settle(dock)?;
        Ok(true)
    }

    /// Only the speed changed: paints it again without laying the dock out
    /// or touching the hover highlight. The speed's width is fixed, so
    /// nothing moves; a full draw each second made the button flicker.
    pub fn set_net_rates(&mut self, dev: &RenderDevice, text: &TextCache, theme: &Theme, rates: (f64, f64)) {
        let Some(scene) = &mut self.scene else { return };
        if scene.net_rates.is_none() { return; }
        scene.net_rates = Some(rates);
        self.repaint(dev, text, theme);
    }

    pub fn set_status_order(&mut self, order: &[StatusItem]) {
        self.status_order = resolved_status_order(order);
    }

    pub fn draw(&mut self, dev: &RenderDevice, text: &TextCache, theme: &Theme, scene: BarScene) {
        let hover = scene.hover;
        self.scene = Some(scene);
        self.lay_out();
        self.repaint(dev, text, theme);
        self.show_hover(hover, theme);
    }

    /// The next frame of the effect under the pointer.
    pub fn draw_lens(&mut self, dev: &RenderDevice, text: &TextCache, theme: &Theme) {
        self.lay_out();
        self.repaint(dev, text, theme);
        // The icons moved as they grew: the highlight goes with its own,
        // never staying on the spot it was first put (a fast pointer).
        self.show_hover(self.hovered, theme);
    }

    /// Puts the dock and its parts where the scene and the lens want them.
    fn lay_out(&mut self) {
        let Some(scene) = &self.scene else { return };
        let s = self.monitor.scale;
        let vertical = self.side.is_vertical();
        let span = if vertical { self.area.height() } else { self.area.width() } as f32 / s - 2.0 * self.shoulder();
        let contents = Contents {
            no_start: !scene.start,
            tasks: scene.tasks.len(),
            tray: scene.tray.len(),
            chevron: scene.chevron.is_some(),
            search: scene.search,
            mic: scene.mic.is_some(),
            lang: scene.lang.is_some(),
            net: scene.net.is_some(),
            net_speed: scene.net_rates.is_some(),
            sound: scene.sound.is_some(),
            quick: scene.quick,
            battery: scene.battery.is_some(),
            clock: scene.clock.is_some(),
            desktop: scene.desktop,
            status_order: self.status_order,
        };
        let swell = rest_swell() + bump(&self.lens);
        let parts = layout_dock(self.thick + swell, span, vertical, contents, BUTTON_W * self.icons);
        let parts = if self.full { stretch(&parts, span, vertical, self.top) } else { parts };
        let dock = self.dock_for(parts.len, swell);
        let rest = self.dock_for(parts.len, rest_swell());
        self.rest = Some(rest);
        let swollen = !self.lens.at_rest() || self.dock.is_some_and(|d| across(d, vertical) != across(rest, vertical));
        let res = if swollen { self.swell_to(dock, parts.len) } else { self.spring_to(dock) };
        if let Err(e) = res {
            log::debug(&format!("taskbar resize failed: {e}"));
        }
        // Into window coordinates: the window can be larger than the dock.
        let at = offset_in(dock, self.rect);
        self.laid = self.rect;
        let (dx, dy) = self.body_start();
        self.parts = parts.moved(at.x / s + dx, at.y / s + dy);
        self.hits = hits_of(&self.parts);
    }

    /// Puts the dock on `dock` at once, in a window with room for all it
    /// may still swell; back to its own size once it has gone down.
    fn swell_to(&mut self, dock: RectI, len: f32) -> Result<()> {
        if self.lens.at_rest() {
            return self.settle(dock);
        }
        let window = self.dock_for(len, rest_swell() + BUMP);
        self.dock = Some(dock);
        self.shrinking = false;
        if self.rect != window {
            self.set_window(window)?;
        } else {
            self.clip(None);
        }
        let (r, sh) = (self.radius_px(), self.shoulder_px());
        self.visual.set_shape(size_of_rect(dock), offset_in(dock, window), r, self.hang, sh, false)
    }

    /// Paints the last scene again, where everything already is.
    pub fn repaint(&self, dev: &RenderDevice, text: &TextCache, theme: &Theme) {
        let (Some(scene), Some(dock)) = (&self.scene, self.dock) else { return };
        let s = self.monitor.scale;
        let at = offset_in(dock, self.rect);
        let (dx, dy) = self.body_start();
        let body = RectF {
            x: at.x / s + dx,
            y: at.y / s + dy,
            w: dock.width() as f32 / s - 2.0 * dx,
            h: dock.height() as f32 / s - 2.0 * dy,
        };
        let look = Look { theme, side: self.side, lens: self.lens, hair: 1.0 / s, icons: self.icons, radius: self.radius_dip() };
        let res = draw_on(self.visual.content_surface(), &dev.dwrite, text, theme, s, |p| paint(p, &self.parts, body, scene, &look));
        if let Err(e) = res {
            log::debug(&format!("taskbar draw failed: {e}"));
        }
    }

    /// Glides the glass highlight to the part under the pointer (or fades it).
    pub fn show_hover(&mut self, part: Option<BarHit>, theme: &Theme) {
        self.hovered = part;
        let s = self.monitor.scale;
        let vertical = self.side.is_vertical();
        // It glides straight to the size its icon is growing to.
        let full = self.lens.on.then(|| self.thick + rest_swell() + BUMP);
        let cell = part.and_then(|hv| self.hits.iter().find(|(_, h)| *h == hv)).map(|(r, hit)| {
            let cell = match full {
                Some(t) if vertical => RectF { x: 0.0, w: t, ..*r },
                Some(t) => RectF { y: 0.0, h: t, ..*r },
                None => *r,
            };
            let app = matches!(hit, BarHit::Start | BarHit::Search | BarHit::Task(_));
            let grows = app && full.is_some();
            let r = match hit {
                BarHit::Tray(_) | BarHit::Chevron | BarHit::Mic | BarHit::Sound | BarHit::Quick
                | BarHit::Battery | BarHit::Clock | BarHit::Lang | BarHit::Net => tray_highlight(cell, self.side),
                BarHit::Desktop => wide_highlight(without_the_end(cell, self.side), self.side, self.thick - 2.0 * WIDE_INSET),
                _ => {
                    highlight_rect(cell, self.side, if grows { 1.0 + GROWTH } else { 1.0 } * if app { self.icons } else { 1.0 })
                }
            };
            RectF { x: r.x * s, y: r.y * s, w: r.w * s, h: r.h * s }
        });
        let c = Rgba(theme.text.0, theme.text.1, theme.text.2, HOVER_ALPHA);
        if let Err(e) = self.visual.set_highlight(cell, HIGHLIGHT_RADIUS * s, c) {
            log::debug(&format!("taskbar hover failed: {e}"));
        }
    }

    /// What is under a client point (physical px).
    pub fn hit(&self, x_px: i32, y_px: i32) -> Option<BarHit> {
        let s = self.monitor.scale;
        hit_at(&self.hits, x_px as f32 / s, y_px as f32 / s)
    }

    /// Where a part is on screen (physical px).
    pub fn part_on_screen(&self, part: BarHit) -> Option<RectI> {
        let (r, _) = self.hits.iter().find(|(_, h)| *h == part)?;
        Some(cell_on_screen(self.laid, *r, self.monitor.scale))
    }

    /// How many apps have a button; the rest are under "more".
    pub fn shown_tasks(&self) -> usize {
        self.parts.tasks.len()
    }
}

/// The "^" arrow: pointing into the screen, back toward the dock while
/// its flyout is open.
pub fn chevron_glyph(side: Side, open: bool) -> char {
    const UP: char = '\u{E96D}';
    const DOWN: char = '\u{E96E}';
    const LEFT: char = '\u{E96F}';
    const RIGHT: char = '\u{E970}';
    let (into, back) = match side {
        Side::Bottom => (UP, DOWN),
        Side::Top => (DOWN, UP),
        Side::Left => (RIGHT, LEFT),
        Side::Right => (LEFT, RIGHT),
    };
    if open { back } else { into }
}

/// How thick `r` is, across a dock's length (px).
fn across(r: RectI, vertical: bool) -> i32 {
    if vertical { r.width() } else { r.height() }
}

/// A `size` square in the middle of `cell`.
pub fn centred(cell: RectF, size: f32) -> RectF {
    RectF { x: cell.x + (cell.w - size) / 2.0, y: cell.y + (cell.h - size) / 2.0, w: size, h: size }
}

/// The notch edge for a dock on `side`.
fn edge_of(side: Side) -> Edge {
    match side {
        Side::Bottom => Edge::Bottom,
        Side::Top => Edge::Top,
        Side::Left => Edge::Left,
        Side::Right => Edge::Right,
    }
}

/// A cell (window DIPs) on screen (physical px), from the window's corner.
fn cell_on_screen(window: RectI, cell: RectF, scale: f32) -> RectI {
    let px = |v: f32| (v * scale).round() as i32;
    RectI {
        left: window.left + px(cell.x),
        top: window.top + px(cell.y),
        right: window.left + px(cell.x + cell.w),
        bottom: window.top + px(cell.y + cell.h),
    }
}

impl Drop for Bar {
    fn drop(&mut self) {
        if self.appbar.take().is_some() {
            super::appbar::remove(self.hwnd);
        }
        drop::refuse(self.hwnd);
        unsafe {
            let _ = DestroyWindow(self.hwnd);
        }
    }
}

/// The "Show desktop" strip with the dock's end after it: the pointer pushed
/// into the corner is on it (#108).
fn to_the_end(strip: RectF) -> RectF {
    if strip.w > strip.h { RectF { h: strip.h + DOCK_PAD, ..strip } } else { RectF { w: strip.w + DOCK_PAD, ..strip } }
}

/// The strip alone again, for its light: the line stands in its middle.
fn without_the_end(hit: RectF, side: Side) -> RectF {
    if side.is_vertical() { RectF { h: hit.h - DOCK_PAD, ..hit } } else { RectF { w: hit.w - DOCK_PAD, ..hit } }
}

/// Every clickable part, in DIPs.
pub(super) fn hits_of(p: &DockParts) -> Vec<(RectF, BarHit)> {
    let mut v: Vec<(RectF, BarHit)> = has_room(p.start).then_some((p.start, BarHit::Start)).into_iter().collect();
    v.extend(p.search.map(|r| (r, BarHit::Search)));
    v.extend(p.tasks.iter().enumerate().map(|(i, r)| (*r, BarHit::Task(i))));
    v.extend(p.more.map(|r| (r, BarHit::More)));
    v.extend(p.chevron.map(|r| (r, BarHit::Chevron)));
    v.extend(p.tray.iter().enumerate().map(|(i, r)| (*r, BarHit::Tray(i))));
    v.extend(p.mic.map(|r| (r, BarHit::Mic)));
    v.extend(p.net.map(|r| (r, BarHit::Net)));
    v.extend(p.sound.map(|r| (r, BarHit::Sound)));
    v.extend(p.quick.map(|r| (r, BarHit::Quick)));
    v.extend(p.lang.map(|r| (r, BarHit::Lang)));
    v.extend(p.battery.map(|r| (r, BarHit::Battery)));
    v.extend(p.clock.map(|r| (r, BarHit::Clock)));
    v.extend(p.desktop.map(|r| (to_the_end(r), BarHit::Desktop)));
    v
}

/// Whether a part takes any room (Start can be switched off).
fn has_room(r: RectF) -> bool {
    r.w > 0.0 && r.h > 0.0
}

pub(super) fn hit_at(hits: &[(RectF, BarHit)], x: f32, y: f32) -> Option<BarHit> {
    hits.iter().find(|(r, _)| x >= r.x && x < r.x + r.w && y >= r.y && y < r.y + r.h).map(|(_, h)| *h)
}

/// The lit rim's line, `inset` inside the glass: round one corner, along the
/// side facing the middle of the screen, and round the other.
fn rim_path(body: RectF, radius: f32, inset: f32, side: Side) -> Vec<Vector2> {
    const ARC_STEPS: usize = 16;
    let len = if side.is_vertical() { body.h } else { body.w };
    let r = radius - inset;
    // One corner: from deep inside up to the lit side.
    let corner = |i: usize| {
        let t = FRAC_PI_2 * i as f32 / ARC_STEPS as f32;
        (radius - r * t.sin(), radius - r * t.cos())
    };
    let start = (0..=ARC_STEPS).map(corner);
    let end = (0..=ARC_STEPS).rev().map(corner).map(|(d, a)| (d, len - a));
    start.chain(end).map(|(d, a)| rim_point(body, d, a, side)).collect()
}

/// The point `depth` below the lit side and `along` it.
fn rim_point(body: RectF, depth: f32, along: f32, side: Side) -> Vector2 {
    match side {
        Side::Left => Vector2 { x: body.x + body.w - depth, y: body.y + along },
        Side::Right => Vector2 { x: body.x + depth, y: body.y + along },
        Side::Top => Vector2 { x: body.x + along, y: body.y + body.h - depth },
        Side::Bottom => Vector2 { x: body.x + along, y: body.y + depth },
    }
}

/// How the dock is drawn; `hair` is one physical pixel (DIP).
struct Look<'a> {
    theme: &'a Theme,
    side: Side,
    lens: Lens,
    hair: f32,
    /// The icon size chosen (see `icon_scale`).
    icons: f32,
    /// Its corners (DIP): square while it lies flat.
    radius: f32,
}

impl Look<'_> {
    /// How much an icon in `cell` has grown: its size, and the pointer.
    fn zoom(&self, cell: RectF) -> f32 {
        let (centre, len) = if self.side.is_vertical() { (cell.y + cell.h / 2.0, cell.h) } else { (cell.x + cell.w / 2.0, cell.w) };
        self.icons * self.lens.scale(centre, len)
    }
}

fn paint(p: &mut Painter, parts: &DockParts, body: RectF, scene: &BarScene, look: &Look) {
    let (theme, side, hair) = (look.theme, look.side, look.hair);
    // The glass catches the light on the side facing the middle of the
    // screen; the light follows the corners round and dies away there.
    let (lit, dark) = (rim_point(body, 0.0, 0.0, side), rim_point(body, look.radius, 0.0, side));
    p.fading_stroke(&rim_path(body, look.radius, hair / 2.0, side), hair, RIM, lit, dark);
    if has_room(parts.start) {
        windows_logo(p, parts.start, logo_colours(scene.start_logo, scene.accent), look.zoom(parts.start));
    }
    if let Some(cell) = parts.search {
        p.icon(GLYPH_SEARCH, cell, SEARCH_ICON * look.zoom(cell), theme.text);
    }
    for (cell, t) in parts.tasks.iter().zip(&scene.tasks) {
        task(p, *cell, t, scene.accent, look);
    }
    if let Some(more) = parts.more {
        p.icon(GLYPH_MORE, more, ICON * 0.75 * look.icons, theme.text);
    }
    let faint = Rgba(theme.subtext.0, theme.subtext.1, theme.subtext.2, 0x50);
    let d = parts.divider;
    let line = if side.is_vertical() {
        RectF { x: d.x + d.w * 0.3, y: d.y + d.h / 2.0, w: d.w * 0.4, h: 1.0 }
    } else {
        RectF { x: d.x + d.w / 2.0, y: d.y + d.h * 0.3, w: 1.0, h: d.h * 0.4 }
    };
    if d.w > 0.0 && d.h > 0.0 {
        p.round_rect(line, 0.5, faint);
    }
    if let (Some(cell), Some(open)) = (parts.chevron, scene.chevron) {
        p.icon(chevron_glyph(side, open), cell, CHEVRON, theme.text);
    }
    for (cell, bmp) in parts.tray.iter().zip(&scene.tray) {
        if let Some(bmp) = bmp {
            p.crisp_image(bmp, centred(*cell, TRAY_ICON));
        }
    }
    if let (Some(cell), Some(m)) = (parts.mic, scene.mic) {
        let (glyph, color) = mic_look(m, scene.accent, theme);
        p.icon(glyph, cell, MIC_ICON, color);
    }
    if let (Some(cell), Some(l)) = (parts.lang, &scene.lang) {
        language(p, cell, theme, l, side.is_vertical());
    }
    if let Some(cell) = parts.net {
        let icon = scene.net.map(|n| net_look(n, theme));
        match (icon, scene.net_rates) {
            (_, Some(rates)) => net_speed(p, cell, icon, rates, theme, side.is_vertical()),
            (Some((glyph, color)), None) => p.icon(glyph, cell, MIC_ICON, color),
            (None, None) => {}
        }
    }
    if let (Some(cell), Some(s)) = (parts.sound, scene.sound) {
        p.icon(s.glyph(), cell, MIC_ICON, theme.text);
    }
    if let Some(cell) = parts.quick.filter(|_| scene.quick) {
        p.icon(GLYPH_QUICK, cell, MIC_ICON, theme.text);
    }
    if let (Some(cell), Some(level)) = (parts.battery, scene.battery) {
        battery(p, cell, level, theme, side.is_vertical());
    }
    if let (Some(cell), Some(now)) = (parts.clock, &scene.clock) {
        clock(p, cell, theme, now);
    }
    if let Some(cell) = parts.desktop.filter(|_| scene.desktop_line) {
        p.round_rect(desktop_mark(cell, side), 1.0, faint);
    }
}

/// The "Show desktop" strip's short line across the dock, like the divider.
fn desktop_mark(cell: RectF, side: Side) -> RectF {
    const W: f32 = 2.0;
    if side.is_vertical() {
        RectF { x: cell.x + cell.w * 0.35, y: cell.y + (cell.h - W) / 2.0, w: cell.w * 0.3, h: W }
    } else {
        RectF { x: cell.x + (cell.w - W) / 2.0, y: cell.y + cell.h * 0.35, w: W, h: cell.h * 0.3 }
    }
}

/// One app's button: its background when in front or flashing, its icon
/// (or a plain app glyph), and the running pill.
fn task(p: &mut Painter, cell: RectF, t: &TaskCell, accent: Rgba, look: &Look) {
    let (theme, side) = (look.theme, look.side);
    let back = if t.flashing {
        Some(Rgba(accent.0, accent.1, accent.2, FLASH_ALPHA))
    } else if t.active {
        Some(Rgba(theme.text.0, theme.text.1, theme.text.2, ACTIVE_ALPHA))
    } else {
        None
    };
    let zoom = look.zoom(cell);
    if let Some(c) = back {
        p.round_rect(highlight_rect(cell, side, zoom), HIGHLIGHT_RADIUS * zoom, c);
    }
    let icon = centred(cell, ICON * zoom);
    match (&t.icon, &t.large) {
        (_, Some(large)) if zoom >= ZOOM_MIN => p.scaled_image(large, icon),
        (Some(bmp), _) => p.crisp_image(bmp, icon),
        (None, _) => p.icon(GLYPH_APP, icon, ICON * 0.8 * zoom, theme.subtext),
    }
    if let Some(n) = &t.badge {
        let st = TextStyle { size: BADGE_TEXT, weight: 700, color: Rgba(0xFF, 0xFF, 0xFF, 0xFF), align: Align::Center, ..TextStyle::default() };
        let r = badge_rect(icon, p.text_width(n, &st));
        p.round_rect(r, BADGE_H / 2.0, BADGE_COLOR);
        p.text(n, r, &st);
    }
    if t.running {
        let c = if t.active { accent } else { theme.subtext };
        let pill = pill_rect(cell, side, t.active, zoom);
        p.round_rect(pill, PILL_THICK / 2.0, c);
    }
}

/// A badge with text `w` wide, on the top right corner of `icon`.
fn badge_rect(icon: RectF, w: f32) -> RectF {
    let w = (w + 6.0).max(BADGE_H);
    RectF { x: icon.x + icon.w + BADGE_OVER - w, y: icon.y - BADGE_OVER, w, h: BADGE_H }
}

/// The square behind an icon (hovered, or its app in front): centred on it,
/// with room for the running pill beside it. It grows with its icon.
fn highlight_rect(cell: RectF, side: Side, zoom: f32) -> RectF {
    let (across, along) = if side.is_vertical() { (cell.w, cell.h) } else { (cell.h, cell.w) };
    let size = HIGHLIGHT.min(along - HIGHLIGHT_APART) * zoom;
    centred(cell, size.min(across - 2.0 * HIGHLIGHT_EDGE))
}

/// The highlight of a part that is longer than its neighbours: nearly the
/// cell's whole length, but only `thick` across, however much the dock swells.
fn wide_highlight(cell: RectF, side: Side, thick: f32) -> RectF {
    if side.is_vertical() {
        RectF { x: cell.x + (cell.w - thick) / 2.0, y: cell.y + WIDE_INSET, w: thick, h: cell.h - 2.0 * WIDE_INSET }
    } else {
        RectF { x: cell.x + WIDE_INSET, y: cell.y + (cell.h - thick) / 2.0, w: cell.w - 2.0 * WIDE_INSET, h: thick }
    }
}

/// A tray button follows the full dock height, with equal margins above
/// and below. Preserve its width and the gaps between neighbouring buttons.
fn tray_highlight(cell: RectF, side: Side) -> RectF {
    let (along, across) = if side.is_vertical() { (cell.h, cell.w) } else { (cell.w, cell.h) };
    let size = (across - 2.0 * HIGHLIGHT_EDGE).max(2.0 * LINE_H + 2.0).min(across);
    if along > TRAY_W {
        return wide_highlight(cell, side, size);
    }
    let width = along - HIGHLIGHT_APART;
    let (w, h) = if side.is_vertical() { (size, width) } else { (width, size) };
    RectF { x: cell.x + (cell.w - w) / 2.0, y: cell.y + (cell.h - h) / 2.0, w, h }
}

/// The battery's icon and the start of its percentage, centred together.
fn battery_spots(cell: RectF, text_w: f32) -> (RectF, f32) {
    let x = cell.x + (cell.w - BATTERY_ICON - BATTERY_GAP - text_w) / 2.0;
    (RectF { x, w: BATTERY_ICON, ..cell }, x + BATTERY_ICON + BATTERY_GAP)
}

/// The network icon (if it shows) and the start of its speed, centred
/// together.
fn speed_spots(cell: RectF, icon: bool, text_w: f32) -> (RectF, f32) {
    let icon_w = if icon { MIC_ICON + SPEED_GAP } else { 0.0 };
    let x = cell.x + (cell.w - icon_w - text_w) / 2.0;
    (RectF { x, w: MIC_ICON, ..cell }, x + icon_w)
}

/// The icon size chosen, made smaller where the dock is too thin for it:
/// the grown icon keeps a little space inside its highlight.
fn icon_scale(chosen: f32, thick: f32) -> f32 {
    let room = (thick - 2.0 * HIGHLIGHT_EDGE - ICON_ROOM) / ICON;
    chosen.min(room).max(1.0)
}

/// The running pill: centred along the cell, midway between the screen-edge
/// side and the highlight; longer for the app in front.
fn pill_rect(cell: RectF, side: Side, active: bool, zoom: f32) -> RectF {
    let len = if active { PILL_ACTIVE } else { PILL_RUNNING };
    let across = if side.is_vertical() { cell.w } else { cell.h };
    let inset = ((across - highlight_rect(cell, side, zoom).w) / 2.0 - PILL_THICK) / 2.0;
    if side.is_vertical() {
        let x = if side == Side::Left { cell.x + inset } else { cell.x + cell.w - inset - PILL_THICK };
        RectF { x, y: cell.y + (cell.h - len) / 2.0, w: PILL_THICK, h: len }
    } else {
        let y = if side == Side::Top { cell.y + inset } else { cell.y + cell.h - inset - PILL_THICK };
        RectF { x: cell.x + (cell.w - len) / 2.0, y, w: len, h: PILL_THICK }
    }
}

/// The Start squares' colours: top left, top right, bottom left, bottom right.
fn logo_colours(logo: StartLogo, accent: Rgba) -> [Rgba; 4] {
    match logo {
        StartLogo::Accent => [accent; 4],
        // Windows' blue, light at the top left and deepest at the bottom right.
        StartLogo::Windows => [Rgba(0x4C, 0xC2, 0xFF, 0xFF), Rgba(0x2B, 0xA4, 0xF5, 0xFF), Rgba(0x1A, 0x92, 0xEC, 0xFF), Rgba(0x00, 0x78, 0xD4, 0xFF)],
    }
}

/// Four squares, centred in the Start cell.
fn windows_logo(p: &mut Painter, cell: RectF, colours: [Rgba; 4], zoom: f32) {
    let size = LOGO * zoom;
    let sq = (size - LOGO_GAP) / 2.0;
    let x0 = cell.x + (cell.w - size) / 2.0;
    let y0 = cell.y + (cell.h - size) / 2.0;
    for ((dx, dy), c) in [(0.0, 0.0), (1.0, 0.0), (0.0, 1.0), (1.0, 1.0)].into_iter().zip(colours) {
        let r = RectF { x: x0 + dx * (sq + LOGO_GAP), y: y0 + dy * (sq + LOGO_GAP), w: sq, h: sq };
        p.round_rect(r, 1.5, c);
    }
}

/// Wi-Fi by its bars, a cable when wired, a faint Wi-Fi when offline.
fn net_look(n: Net, theme: &Theme) -> (char, Rgba) {
    match n {
        Net::Wifi(Some(0 | 1)) => (GLYPH_WIFI_1, theme.text),
        Net::Wifi(Some(2)) => (GLYPH_WIFI_2, theme.text),
        Net::Wifi(Some(3)) => (GLYPH_WIFI_3, theme.text),
        Net::Wifi(_) => (GLYPH_WIFI, theme.text),
        Net::Wired => (GLYPH_WIRED, theme.text),
        Net::Offline => (GLYPH_WIFI, theme.subtext),
    }
}

/// Red while muted, the accent while an app listens.
fn mic_look(m: Mic, accent: Rgba, theme: &Theme) -> (char, Rgba) {
    match m {
        Mic { muted: true, .. } => (GLYPH_MIC_OFF, MUTED),
        Mic { in_use: true, .. } => (GLYPH_MIC, accent),
        _ => (GLYPH_MIC, theme.text),
    }
}

/// The battery icon (green while charging) and its percentage: side by side,
/// or the icon over the percentage on a narrow dock.
fn battery(p: &mut Painter, cell: RectF, (pct, charging): (u8, bool), theme: &Theme, narrow: bool) {
    let (glyph, color) = (battery_glyph(pct, charging), battery_color(charging, theme));
    let label = format!("{pct}%");
    let mid = cell.y + cell.h / 2.0;
    if narrow {
        let st = TextStyle { size: TEXT_SIZE, color: theme.text, align: Align::Center, ..TextStyle::default() };
        p.icon(glyph, RectF { y: mid - LINE_H, h: LINE_H, ..cell }, BATTERY_ICON, color);
        p.text(&label, RectF { y: mid, h: LINE_H, ..cell }, &st);
    } else {
        let st = TextStyle { size: TEXT_SIZE, color: theme.text, align: Align::Left, ..TextStyle::default() };
        let (icon, x) = battery_spots(cell, p.text_width(&label, &st));
        p.icon(glyph, icon, BATTERY_ICON, color);
        p.text(&label, RectF { x, y: mid - LINE_H / 2.0, w: cell.x + cell.w - x, h: LINE_H }, &st);
    }
}

/// Time over date, centred in its cell.
/// The language over its region, like the clock; just the language down a side.
fn language(p: &mut Painter, cell: RectF, theme: &Theme, l: &super::lang::LangLabel, vertical: bool) {
    let st = TextStyle { size: TEXT_SIZE, color: theme.text, align: Align::Center, ..TextStyle::default() };
    let mid = cell.y + cell.h / 2.0;
    if vertical || l.region.is_empty() {
        p.text(&l.lang, RectF { y: mid - LINE_H / 2.0, h: LINE_H, ..cell }, &st);
        return;
    }
    let sub = TextStyle { color: theme.subtext, ..st.clone() };
    p.text(&l.lang, RectF { y: mid - LINE_H, h: LINE_H, ..cell }, &st);
    p.text(&l.region, RectF { y: mid, h: LINE_H, ..cell }, &sub);
}

/// The network's speed down and up, beside its icon (under it down a side),
/// or alone when the icon is off.
fn net_speed(p: &mut Painter, cell: RectF, icon: Option<(char, Rgba)>, rates: (f64, f64), theme: &Theme, vertical: bool) {
    let (down, up) = super::net::speed_lines(rates);
    let (spot, rest, align) = if vertical {
        let top = if icon.is_some() { TRAY_W } else { 0.0 };
        (RectF { h: TRAY_W, ..cell }, RectF { y: cell.y + top, h: cell.h - top, ..cell }, Align::Center)
    } else {
        // Icon and lines centred together, the arrows lined up.
        let st = TextStyle { size: SPEED_TEXT, ..TextStyle::default() };
        let text_w = p.text_width(&down, &st).max(p.text_width(&up, &st)).ceil();
        let (spot, x) = speed_spots(cell, icon.is_some(), text_w);
        (spot, RectF { x, w: text_w + 1.0, ..cell }, Align::Left)
    };
    if let Some((glyph, color)) = icon {
        p.icon(glyph, spot, MIC_ICON, color);
    }
    let st = TextStyle { size: SPEED_TEXT, color: theme.text, align, ..TextStyle::default() };
    let (mid, line) = (rest.y + rest.h / 2.0, SPEED_TEXT + 3.0);
    p.text(&down, RectF { y: mid - line, h: line, ..rest }, &st);
    p.text(&up, RectF { y: mid, h: line, ..rest }, &TextStyle { color: theme.subtext, ..st.clone() });
}

fn clock(p: &mut Painter, cell: RectF, theme: &Theme, (time, date): &(String, String)) {
    let st = TextStyle { size: TEXT_SIZE, color: theme.text, align: Align::Center, ..TextStyle::default() };
    let sub = TextStyle { color: theme.subtext, ..st.clone() };
    let mid = cell.y + cell.h / 2.0;
    p.text(time, RectF { y: mid - LINE_H, h: LINE_H, ..cell }, &st);
    p.text(date, RectF { y: mid, h: LINE_H, ..cell }, &sub);
}

#[cfg(test)]
mod tests {
    #[test]
    fn a_dock_comes_in_front_after_it_moved_and_its_strip_always() {
        assert!(comes_forward(Place::Out, true) && !comes_forward(Place::Out, false));
        assert!(comes_forward(Place::Tucked, true) && comes_forward(Place::Tucked, false));
        // Nothing is shown over a fullscreen app.
        assert!(!comes_forward(Place::Gone, true));
    }

    /// Why the dock keeps its place in front when it moves (#194): a window
    /// put behind the first of two topmost ones becomes topmost itself.
    /// cargo test live_a_window_put_between -- --ignored --nocapture
    #[test]
    #[ignore]
    fn live_a_window_put_between_topmost_ones_stays_on_top() {
        use windows::Win32::UI::WindowsAndMessaging::{GWL_EXSTYLE, GetWindowLongW, WINDOW_EX_STYLE, WS_EX_NOACTIVATE};
        let make = |ex: WINDOW_EX_STYLE| unsafe { CreateWindowExW(ex | WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE, w!("Static"), w!(""), WS_POPUP, 0, 0, 1, 1, None, None, None, None).unwrap() };
        let topmost = |h: HWND| unsafe { GetWindowLongW(h, GWL_EXSTYLE) } as u32 & WS_EX_TOPMOST.0 != 0;
        let keep = SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE;
        let (dock, other, app) = (make(WS_EX_TOPMOST), make(WS_EX_TOPMOST), make(WINDOW_EX_STYLE(0)));
        unsafe {
            let first = |h: HWND| SetWindowPos(h, Some(HWND_TOPMOST), 0, 0, 0, 0, keep).unwrap();
            first(dock);
            first(other);
            println!("at first topmost: {}", topmost(app));
            // The dock jumps in front just before the window is put behind it.
            first(dock);
            SetWindowPos(app, Some(dock), 0, 0, 0, 0, keep).unwrap();
            println!("behind the dock, with another below: topmost {}", topmost(app));
            for h in [dock, other, app] {
                DestroyWindow(h).unwrap();
            }
        }
    }

    use super::*;

    const MIC_TEST_ACCENT: Rgba = Rgba(1, 2, 3, 0xFF);

    #[test]
    fn the_network_button_shows_its_signal() {
        let t = Theme::default();
        assert_eq!(net_look(Net::Wifi(Some(4)), &t).0, GLYPH_WIFI);
        assert_eq!(net_look(Net::Wifi(None), &t).0, GLYPH_WIFI);
        assert_eq!(net_look(Net::Wifi(Some(1)), &t).0, GLYPH_WIFI_1);
        assert_eq!(net_look(Net::Wifi(Some(3)), &t).0, GLYPH_WIFI_3);
        assert_eq!(net_look(Net::Wired, &t), (GLYPH_WIRED, t.text));
        assert_eq!(net_look(Net::Offline, &t), (GLYPH_WIFI, t.subtext));
    }

    #[test]
    fn a_full_width_dock_lies_flat_on_the_edge_with_square_corners() {
        assert_eq!(flat(true, 8.0), (0.0, 0.0), "like Windows' own taskbar (#37)");
        assert_eq!(flat(false, 8.0), (8.0, DOCK_RADIUS));
    }

    #[test]
    fn the_speaker_shows_the_level_in_waves_and_a_cross_when_muted() {
        let at = |level, muted| Sound::of(level, muted).glyph();
        assert_eq!(at(0.5, true), GLYPH_SOUND_MUTED);
        assert_eq!(at(0.0, false), GLYPH_SOUND[0]);
        assert_eq!(at(0.2, false), GLYPH_SOUND[1]);
        assert_eq!(at(0.5, false), GLYPH_SOUND[2]);
        assert_eq!(at(1.0, false), GLYPH_SOUND[3]);
        // A level the glyph can't show doesn't count as a change.
        assert_eq!(Sound::of(0.50, false), Sound::of(0.52, false));
        assert_ne!(Sound::of(0.50, false), Sound::of(0.50, true));
    }

    #[test]
    fn tray_highlights_follow_the_dock_height_on_each_edge() {
        for side in [Side::Bottom, Side::Top, Side::Left, Side::Right] {
            for (across, expected) in [(30.0, 30.0), (40.0, 34.0), (48.0, 40.0), (76.0, 68.0)] {
                for along in [26.0, TRAY_W, 48.0, 74.0] {
                    let (w, h) = if side.is_vertical() { (across, along) } else { (along, across) };
                    let cell = RectF { x: 31.5, y: 12.0, w, h };
                    let hl = tray_highlight(cell, side);
                    let (len, thickness) = if side.is_vertical() { (hl.h, hl.w) } else { (hl.w, hl.h) };
                    assert_eq!(thickness, expected);
                    assert_eq!(len, along - if along > TRAY_W { 6.0 } else { 4.0 });
                    assert_eq!(hl.x + hl.w / 2.0, cell.x + w / 2.0);
                    assert_eq!(hl.y + hl.h / 2.0, cell.y + h / 2.0);
                }
            }
        }
    }

    #[test]
    fn the_start_logo_takes_the_accent_or_windows_blue() {
        assert_eq!(logo_colours(StartLogo::Accent, MIC_TEST_ACCENT), [MIC_TEST_ACCENT; 4]);
        let blue = logo_colours(StartLogo::Windows, MIC_TEST_ACCENT);
        // Light at the top left, darkest at the bottom right, all blue.
        assert!(blue[0].2 >= blue[1].2 && blue[1].2 >= blue[3].2);
        assert!(blue[0].1 > blue[3].1);
        assert!(blue.iter().all(|c| c.2 > c.0 && c.3 == 0xFF));
    }

    #[test]
    fn the_rim_runs_round_both_corners_without_a_gap() {
        let body = RectF { x: 2.0, y: 10.0, w: 40.0, h: 200.0 };
        for side in [Side::Left, Side::Right, Side::Top, Side::Bottom] {
            let pts = rim_path(body, 14.0, 0.5, side);
            // Depth below the lit side, and distance along it.
            let at = |v: &Vector2| match side {
                Side::Left => (42.0 - v.x, v.y - 10.0, 200.0),
                Side::Right => (v.x - 2.0, v.y - 10.0, 200.0),
                Side::Top => (210.0 - v.y, v.x - 2.0, 40.0),
                Side::Bottom => (v.y - 10.0, v.x - 2.0, 40.0),
            };
            let (first, last) = (at(&pts[0]), at(&pts[pts.len() - 1]));
            let near = |a: f32, b: f32| (a - b).abs() < 1e-3;
            assert!(near(first.0, 14.0) && near(first.1, 0.5), "{side:?} {first:?}");
            assert!(near(last.0, 14.0) && near(last.1, last.2 - 0.5), "{side:?} {last:?}");
            assert!(pts.iter().map(at).any(|(d, a, _)| near(d, 0.5) && near(a, 14.0)), "{side:?}");
            // Every point stays inside the glass's rounded corners.
            for (d, a, len) in pts.iter().map(at) {
                let into = a.min(len - a);
                if d < 14.0 && into < 14.0 {
                    let r = ((14.0 - d).powi(2) + (14.0 - into).powi(2)).sqrt();
                    assert!((r - 13.5).abs() < 1e-3, "{side:?} {r}");
                }
            }
        }
    }

    #[test]
    fn shoulders_meet_the_body_on_a_whole_pixel_at_every_scale() {
        for scale in [1.0, 1.25, 1.5, 1.75, 2.0, 2.25] {
            let px = whole_px_dip(SHOULDER, scale) * scale;
            assert!((px - px.round()).abs() < 1e-3, "{scale}: {px}");
            assert!((px - SHOULDER * scale).abs() <= 0.51, "{scale}: {px}");
        }
    }

    #[test]
    fn the_chevron_points_into_the_screen_and_back_when_open() {
        let (up, down, left, right) = ('\u{E96D}', '\u{E96E}', '\u{E96F}', '\u{E970}');
        assert_eq!(chevron_glyph(Side::Bottom, false), up);
        assert_eq!(chevron_glyph(Side::Bottom, true), down);
        assert_eq!(chevron_glyph(Side::Top, false), down);
        assert_eq!(chevron_glyph(Side::Left, false), right);
        assert_eq!(chevron_glyph(Side::Left, true), left);
        assert_eq!(chevron_glyph(Side::Right, false), left);
    }

    #[test]
    fn a_secondary_dock_without_a_tray_keeps_only_the_clock_after_apps() {
        let make = || BarScene {
            clock: Some(("16:00".into(), "17/12/2026".into())),
            accent: Theme::default().accent, hover: None, search: true, start: true, start_logo: StartLogo::Accent,
            mic: Some(Mic { muted: false, in_use: false }),
            lang: Some(super::super::lang::LangLabel { lang: "ZHO".into(), region: "CN".into() }),
            battery: Some((80, true)), net: Some(Net::Wired), net_rates: Some((1.0, 2.0)),
            sound: Some(Sound::of(0.5, false)), quick: true, tray: vec![None], chevron: Some(false),
            desktop: true, desktop_line: true,
            tasks: vec![TaskCell { icon: None, large: None, running: true, active: false, flashing: false, badge: None }],
        };
        let main = make().with_tray(true);
        let second = make().with_tray(false);
        assert!(main.mic.is_some() && main.quick && main.desktop && main.tray.len() == 1);
        assert_eq!(second.clock, main.clock);
        assert!(second.start && second.search && second.tasks.len() == 1);
        assert!(second.tray.is_empty() && second.chevron.is_none());
        assert!(second.mic.is_none() && second.lang.is_none() && second.battery.is_none());
        assert!(second.net.is_none() && second.net_rates.is_none() && second.sound.is_none());
        assert!(!second.quick && !second.desktop && !second.desktop_line);
    }

    #[test]
    fn hits_find_the_part_under_the_pointer() {
        let parts = layout_dock(48.0, 1536.0, false, Contents { battery: true, clock: true, ..Contents::default() }, BUTTON_W);
        let hits = hits_of(&parts);
        assert_eq!(hit_at(&hits, parts.start.x + 1.0, 24.0), Some(BarHit::Start));
        assert_eq!(hit_at(&hits, parts.battery.unwrap().x + 1.0, 24.0), Some(BarHit::Battery));
        assert_eq!(parts.mic, None);
        let theme = Theme::default();
        let look = |muted, in_use| mic_look(Mic { muted, in_use }, MIC_TEST_ACCENT, &theme);
        assert_eq!((look(true, true), look(false, true)), ((GLYPH_MIC_OFF, MUTED), (GLYPH_MIC, MIC_TEST_ACCENT)));
        assert_eq!(look(false, false), (GLYPH_MIC, theme.text));
        assert_eq!(hit_at(&hits, parts.clock.unwrap().x + 1.0, 24.0), Some(BarHit::Clock));
        assert_eq!(hit_at(&hits, parts.divider.x + 1.0, 24.0), None);
        assert_eq!(hit_at(&hits, 1.0, 24.0), None);
        let parts = layout_dock(48.0, 1536.0, false, Contents { desktop: true, ..Contents::default() }, BUTTON_W);
        assert_eq!(hit_at(&hits_of(&parts), parts.desktop.unwrap().x + 1.0, 24.0), Some(BarHit::Desktop));
        assert_eq!(hit_at(&hits_of(&parts), parts.len - 0.5, 24.0), Some(BarHit::Desktop), "to the very end");
    }

    #[test]
    fn a_grown_icon_stays_inside_its_highlight_and_both_inside_the_dock() {
        for thick in [32.0, 36.0, 48.0, 72.0] {
            let cell = RectF { x: 0.0, y: 100.0, w: thick + Lens::full(0.0).swell(), h: 36.0 };
            let hl = highlight_rect(cell, Side::Left, 1.0 + GROWTH);
            let icon = centred(cell, ICON * (1.0 + GROWTH));
            assert!(hl.x >= cell.x + HIGHLIGHT_EDGE && hl.x + hl.w <= cell.x + cell.w - HIGHLIGHT_EDGE, "{thick}");
            assert!(icon.x >= hl.x + 3.0 && icon.y >= hl.y + 3.0, "{thick}");
        }
    }

    #[test]
    fn the_highlight_is_a_square_around_the_icon_clear_of_the_pill() {
        // Every thickness Settings offers, on every side.
        for thick in [32.0, 40.0, 48.0, 72.0] {
            for side in [Side::Left, Side::Right, Side::Top, Side::Bottom] {
                let cell = if side.is_vertical() { RectF { x: 0.0, y: 100.0, w: thick, h: 36.0 } } else { RectF { x: 100.0, y: 0.0, w: 36.0, h: thick } };
                let (hl, icon) = (highlight_rect(cell, side, 1.0), centred(cell, ICON));
                let mid = |r: RectF| (r.x + r.w / 2.0, r.y + r.h / 2.0);
                assert_eq!((hl.w, mid(hl)), (hl.h, mid(icon)), "{thick} {side:?}");
                assert!(hl.w >= ICON + 4.0);
                let pill = pill_rect(cell, side, true, 1.0);
                let apart = pill.x + pill.w <= hl.x || hl.x + hl.w <= pill.x || pill.y + pill.h <= hl.y || hl.y + hl.h <= pill.y;
                assert!(apart, "{thick} {side:?}: {pill:?} {hl:?}");
                assert!(pill.x >= cell.x && pill.y >= cell.y && pill.x + pill.w <= cell.x + cell.w && pill.y + pill.h <= cell.y + cell.h);
            }
        }
        // Narrow tray cells keep a gap between neighbours.
        assert_eq!(highlight_rect(RectF { x: 0.0, y: 0.0, w: 40.0, h: 30.0 }, Side::Left, 1.0).w, 26.0);
    }

    #[test]
    fn larger_icons_fit_in_the_dock_and_their_highlight() {
        assert_eq!(icon_scale(1.0, 48.0), 1.0);
        assert_eq!(icon_scale(1.3, 48.0), 1.3);
        // A thin dock has no room for them; never smaller than usual.
        assert_eq!(icon_scale(1.5, 32.0), 1.0);
        for thick in [32.0, 40.0, 48.0, 72.0] {
            for chosen in [1.0, 1.2, 1.5] {
                let k = icon_scale(chosen, thick);
                let cell = RectF { x: 100.0, y: 0.0, w: BUTTON_W * k, h: thick };
                let (hl, icon) = (highlight_rect(cell, Side::Bottom, k), centred(cell, ICON * k));
                assert!(hl.y >= HIGHLIGHT_EDGE && hl.y + hl.h <= thick - HIGHLIGHT_EDGE, "{thick} {chosen}");
                if k > 1.0 {
                    assert!(icon.x >= hl.x + 2.9 && icon.y >= hl.y + 2.9, "{thick} {chosen}: {hl:?} {icon:?}");
                }
            }
        }
    }

    #[test]
    fn the_speed_sits_in_the_middle_of_its_cell_with_even_sides() {
        use super::super::layout::{SPEED_LEN, TRAY_W};
        let cell = RectF { x: 200.0, y: 0.0, w: TRAY_W + SPEED_LEN, h: 48.0 };
        // "↓ 2K", "↓ 640K", "↓ 99.9M".
        for text_w in [22.0, 32.0, SPEED_TEXT_MAX] {
            let (icon, text) = speed_spots(cell, true, text_w);
            let (before, after) = (icon.x - cell.x, cell.x + cell.w - text - text_w);
            assert!((before - after).abs() < 0.01, "{text_w}: {before} {after}");
            assert!(before >= WIDE_INSET + 4.0, "{text_w}: room inside the highlight, {before}");
            assert_eq!(text - (icon.x + icon.w), SPEED_GAP);
        }
        // Without the icon the lines alone sit in the middle.
        use super::super::layout::SPEED_ALONE_LEN;
        let cell = RectF { w: SPEED_ALONE_LEN, ..cell };
        for text_w in [22.0, SPEED_TEXT_MAX] {
            let (_, text) = speed_spots(cell, false, text_w);
            let (before, after) = (text - cell.x, cell.x + cell.w - text - text_w);
            assert!((before - after).abs() < 0.01 && before >= WIDE_INSET + 3.0, "{text_w}: {before} {after}");
        }
    }

    #[test]
    fn the_battery_sits_in_the_middle_of_its_highlight() {
        for thick in [32.0, 36.0, 48.0, 72.0] {
            let swollen = thick + Lens::full(0.0).swell();
            let cell = RectF { x: 100.0, y: 0.0, w: super::super::layout::BATTERY_LEN, h: swollen };
            let hl = tray_highlight(cell, Side::Bottom);
            // As tall as the arrow's and the microphone's, at the same height.
            let next = tray_highlight(RectF { w: TRAY_W, ..cell }, Side::Bottom);
            assert_eq!((hl.y, hl.h), (next.y, next.h), "{thick}");
            // "7%", "78%", "100%".
            for text_w in [17.0, 24.0, 31.0] {
                let (icon, text) = battery_spots(cell, text_w);
                let (before, after) = (icon.x - hl.x, hl.x + hl.w - text - text_w);
                assert!((before - after).abs() < 0.01 && before >= 3.0, "{thick} {text_w}: {before} {after}");
            }
        }
        // A vertical tray keeps the same inset from the two sides.
        let cell = RectF { x: 0.0, y: 100.0, w: 46.0, h: 40.0 };
        assert_eq!(tray_highlight(cell, Side::Left), RectF { x: 4.0, y: 103.0, w: 38.0, h: 34.0 });
    }

    #[test]
    fn the_running_pill_faces_the_screen_edge_and_grows_when_active() {
        let v = RectF { x: 0.0, y: 100.0, w: 40.0, h: 36.0 };
        assert_eq!(pill_rect(v, Side::Left, true, 1.0), RectF { x: 1.5, y: 110.0, w: 3.0, h: 16.0 });
        assert_eq!(pill_rect(v, Side::Right, false, 1.0), RectF { x: 35.5, y: 115.0, w: 3.0, h: 6.0 });
        let h = RectF { x: 100.0, y: 0.0, w: 36.0, h: 40.0 };
        assert_eq!(pill_rect(h, Side::Bottom, false, 1.0), RectF { x: 115.0, y: 35.5, w: 6.0, h: 3.0 });
        assert_eq!(pill_rect(h, Side::Top, true, 1.0), RectF { x: 110.0, y: 1.5, w: 16.0, h: 3.0 });
    }

    #[test]
    fn a_cell_maps_to_screen_pixels_from_the_window_corner() {
        let win = RectI { left: 10, top: 447, right: 70, bottom: 633 };
        let cell = RectF { x: 0.0, y: 50.0, w: 48.0, h: 44.0 };
        assert_eq!(cell_on_screen(win, cell, 1.25), RectI { left: 10, top: 510, right: 70, bottom: 565 });
    }

    #[test]
    fn a_dock_gone_down_stays_in_its_window_while_out() {
        let window = RectI { left: 700, top: 1010, right: 1220, bottom: 1070 };
        let rest = RectI { left: 760, top: 1016, right: 1160, bottom: 1070 };
        assert!(settles_in(window, rest, Place::Out), "no window move: no jump");
        assert!(!settles_in(rest, window, Place::Out), "bigger: the window must grow");
        assert!(!settles_in(window, rest, Place::Tucked) && !settles_in(window, rest, Place::Gone));
        assert_eq!(region_in(rest, window), RectI { left: 60, top: 6, right: 460, bottom: 60 });
    }

    #[test]
    fn the_show_desktop_line_is_in_the_middle_of_its_light() {
        let middle = |r: RectF| (r.x + r.w / 2.0, r.y + r.h / 2.0);
        for (side, strip) in [(Side::Bottom, RectF { x: 500.0, y: 0.0, w: 22.0, h: 48.0 }), (Side::Left, RectF { x: 0.0, y: 500.0, w: 48.0, h: 22.0 })] {
            let light = wide_highlight(without_the_end(to_the_end(strip), side), side, 42.0);
            assert_eq!(middle(light), middle(desktop_mark(strip, side)), "{side:?}");
        }
    }

    #[test]
    fn growing_and_shrinking_tell_apart() {
        let big = RectI { left: 700, top: 1010, right: 1220, bottom: 1070 };
        let small = RectI { left: 760, top: 1010, right: 1160, bottom: 1070 };
        assert!(contains(big, small) && !contains(small, big) && contains(big, big));
        assert_eq!(offset_in(small, big), Vector2 { x: 60.0, y: 0.0 });
    }

    const THICK: f32 = 48.0;

    /// The dock with made-up apps, at the bottom of `h` DIP.
    fn picture(name: &str, h: f32, lens: impl Fn(f32) -> Lens) {
        use crate::ui::painter::shot;
        let app = |p: &mut Painter, glyph, c, (running, active), badge: Option<&str>| TaskCell {
            icon: Some(shot::app_icon(p, 40, glyph, c)),
            large: Some(shot::app_icon(p, 80, glyph, c)),
            badge: badge.map(Into::into),
            running,
            active,
            flashing: false,
        };
        let contents = Contents {
            search: true, tasks: 8, chevron: true, mic: true, lang: true, net: true,
            net_speed: true, battery: true, clock: true, desktop: true, ..Contents::default()
        };
        let w = layout_dock(THICK, 1200.0, false, contents, BUTTON_W).len.ceil();
        let lens = lens(w);
        let thick = THICK + lens.swell();
        let parts = layout_dock(thick, 1200.0, false, contents, BUTTON_W).moved(0.0, h - thick);
        shot::clear(name, w as u32, h as u32, |p| {
            let tasks = vec![
                app(p, '\u{E8B7}', Rgba(0xEA, 0xB3, 0x08, 0xFF), (true, false), None),
                app(p, '\u{E774}', Rgba(0x3B, 0x82, 0xF6, 0xFF), (true, true), None),
                app(p, '\u{E715}', Rgba(0x0E, 0xA5, 0xA5, 0xFF), (true, false), Some("3")),
                app(p, '\u{E8D6}', Rgba(0xF9, 0x73, 0x55, 0xFF), (true, false), None),
                app(p, '\u{E91B}', Rgba(0xA8, 0x55, 0xF7, 0xFF), (false, false), None),
                app(p, '\u{E70B}', Rgba(0x64, 0x74, 0x8B, 0xFF), (false, false), None),
                app(p, '\u{E756}', Rgba(0x22, 0x2A, 0x3A, 0xFF), (true, false), None),
                app(p, '\u{E7FC}', Rgba(0x22, 0xC5, 0x5E, 0xFF), (false, false), None),
            ];
            let theme = Theme::default();
            let scene = BarScene {
                clock: Some(super::super::clock::clock_text()),
                accent: theme.accent,
                hover: None,
                search: true,
                mic: Some(Mic { muted: false, in_use: false }),
                lang: Some(super::super::lang::LangLabel { lang: "ENG".into(), region: "IN".into() }),
                start_logo: StartLogo::Accent,
                start: true,
                battery: Some((84, false)),
                net: Some(Net::Wifi(Some(3))),
                net_rates: Some((250.0, 125.0)),
                sound: Some(Sound::of(0.5, false)),
                quick: false,
                tasks,
                tray: Vec::new(),
                chevron: Some(false),
                desktop: true,
                desktop_line: true,
            };
            let look = Look { theme: &theme, side: Side::Bottom, lens, hair: 0.5, icons: 1.0, radius: DOCK_RADIUS };
            paint(p, &parts, RectF { x: 0.0, y: h - thick, w, h: thick }, &scene, &look);
        });
    }

    #[test]
    #[ignore = "a picture for the README"]
    fn picture_dock() {
        picture("dock", THICK, |_| Lens::default());
    }

    /// The pointer going along the dock: from 0.08 to 0.68 of it.
    #[test]
    #[ignore = "for scripts/film.py"]
    fn film_dock() {
        const FRAMES: u32 = 44;
        for i in 0..FRAMES {
            let strength = (i.min(FRAMES - 1 - i) as f32 / 4.0).min(1.0);
            picture(&format!("film-dock-{i:03}"), THICK + 10.0, |w| Lens { at: w * (0.08 + 0.6 * i as f32 / (FRAMES - 1) as f32), strength, on: true });
        }
    }
}
