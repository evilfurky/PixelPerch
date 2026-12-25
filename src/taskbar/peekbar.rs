//! When the previews (see `peek`) open and close, and clicks on them.

use windows::Win32::Foundation::{LPARAM, LRESULT, POINT};
use windows::Win32::UI::Input::KeyboardAndMouse::{TME_LEAVE, TRACKMOUSEEVENT, TrackMouseEvent};
use windows::Win32::UI::WindowsAndMessaging::{GetCursorPos, KillTimer, SetTimer, WM_LBUTTONDOWN, WM_MBUTTONDOWN, WM_LBUTTONUP, WM_MBUTTONUP, WM_MOUSEMOVE};

use super::bar::BarHit;
use super::geometry::Side;
use super::peek::{self, Peek, PeekHit, PeekOf};
use super::{Host, WM_MOUSELEAVE, point, winwatch};
use crate::layout::RectI;
use crate::log;

/// Looks whether the pointer has left the previews and their button.
pub(super) const TIMER_PEEK: usize = 6;
const PEEK_MS: u32 = 120;
/// Waits on a button crossed on the way to the previews.
pub(super) const TIMER_AIM: usize = 10;
/// How long the pointer must stay on it for its previews to show.
const AIM_MS: u32 = 300;
/// Looks in a row that must find it elsewhere: long enough to cross the gap
/// between the dock and the previews.
const AWAY_LOOKS: u32 = 3;

/// Whether the pointer, moving `from` → `to` (screen px), is heading for
/// previews at `target` beside a dock on `side`: it is inside the triangle
/// from where it was to their near edge. Crossing another button on the
/// way there then doesn't swap them.
pub(super) fn aims_at(from: (i32, i32), to: (i32, i32), target: RectI, side: Side) -> bool {
    if from == to {
        return false;
    }
    let (b, c) = match side {
        Side::Bottom => ((target.left, target.bottom), (target.right, target.bottom)),
        Side::Top => ((target.left, target.top), (target.right, target.top)),
        Side::Left => ((target.left, target.top), (target.left, target.bottom)),
        Side::Right => ((target.right, target.top), (target.right, target.bottom)),
    };
    in_triangle(to, from, b, c)
}

/// `p` inside or on the triangle `a`, `b`, `c`.
fn in_triangle(p: (i32, i32), a: (i32, i32), b: (i32, i32), c: (i32, i32)) -> bool {
    let turn = |o: (i32, i32), u: (i32, i32)| i64::from(u.0 - o.0) * i64::from(p.1 - o.1) - i64::from(u.1 - o.1) * i64::from(p.0 - o.0);
    let (d1, d2, d3) = (turn(a, b), turn(b, c), turn(c, a));
    let left = d1 < 0 || d2 < 0 || d3 < 0;
    let right = d1 > 0 || d2 > 0 || d3 > 0;
    !(left && right)
}

fn pointer_in(r: RectI) -> bool {
    let mut p = POINT::default();
    unsafe { GetCursorPos(&mut p) }.is_ok() && r.contains(p.x, p.y)
}

/// A press dragged from a picture onto the X must not close it.
fn click_action(pressed: Option<(PeekHit, bool)>, hit: Option<PeekHit>, middle: bool) -> Option<(usize, bool)> {
    let hit = hit?;
    if pressed != Some((hit, middle)) { return None; }
    match hit {
        PeekHit::Open(i) => Some((i, middle)),
        PeekHit::Close(i) => Some((i, true)),
    }
}

impl Host {
    /// Opens the previews of app `g` beside its button on dock `i`. Whether
    /// it did: an app without windows, or with too many, has none.
    pub(super) fn show_peek(&mut self, i: usize, g: usize) -> bool {
        let Some(group) = self.bar_groups(i).get(g).cloned() else { return false };
        let (key, windows) = (group.key, group.windows);
        let Some(anchor) = self.bars[i].part_on_screen(BarHit::Task(g)) else { return false };
        if self.peek.as_ref().is_some_and(|p| p.key == key && p.bar == i && p.windows == windows) {
            return true;
        }
        self.open_peek(i, key, windows, anchor)
    }

    fn open_peek(&mut self, i: usize, key: String, windows: Vec<isize>, anchor: RectI) -> bool {
        let mon = self.bars[i].monitor.clone();
        let vertical = self.side.is_vertical();
        let room = if vertical { mon.rect.height() } else { mon.rect.width() } as f32 / mon.scale;
        if !peek::fits(windows.len(), vertical, room) {
            self.close_peek();
            return false;
        }
        self.tip.hide();
        let of = PeekOf { key: &key, bar: i, anchor, monitor: &mon, side: self.side, windows };
        match Peek::open(&self.dev, &self.theme, of) {
            Ok(p) => {
                self.draw_peek(&p);
                p.show();
                self.peek = Some(p);
                unsafe {
                    SetTimer(Some(self.bars[i].hwnd), TIMER_PEEK, PEEK_MS, None);
                }
                true
            }
            Err(e) => {
                log::debug(&format!("taskbar previews failed: {e}"));
                false
            }
        }
    }

    fn draw_peek(&self, p: &Peek) {
        let active = self.tasks.active();
        let titles: Vec<(String, bool)> =
            p.windows.iter().map(|h| (self.tasks.window(*h).map(|w| w.title.clone()).unwrap_or_default(), Some(*h) == active)).collect();
        p.draw(&self.dev, &self.text, &self.theme, &titles);
    }

    pub(super) fn close_peek(&mut self) {
        let Some(p) = self.peek.take() else { return };
        // The dock stayed as it was for them (see `on_bar_left`).
        let left = self.bars.get(p.bar).is_some_and(|b| !pointer_in(b.rect));
        if left && self.hover.is_none() {
            self.move_lens(p.bar, None);
            self.bars[p.bar].show_hover(None, &self.theme);
        }
    }

    /// The pointer left dock `i`. On its way to the button's previews, the
    /// dock stays swollen and the button lit: going back and forth between
    /// them would otherwise make it shrink and grow every time. The hover is
    /// forgotten all the same, so coming back to the button tracks it again.
    pub(super) fn on_bar_left(&mut self, i: usize) {
        if self.peek.as_ref().is_some_and(|p| p.bar == i) {
            self.hover = None;
            self.tip.hide();
            return;
        }
        self.move_lens(i, None);
        self.set_hover(i, None);
    }

    /// Keeps open previews in step with the app's windows.
    pub(super) fn refresh_peek(&mut self) {
        let Some(p) = &self.peek else { return };
        let now = self.bar_groups(p.bar).into_iter().find(|g| g.key == p.key).map(|g| g.windows).unwrap_or_default();
        if now == p.windows {
            self.draw_peek(p);
        } else if now.is_empty() {
            self.close_peek();
        } else {
            let (i, key, anchor) = (p.bar, p.key.clone(), p.anchor);
            self.open_peek(i, key, now, anchor);
        }
    }

    /// With previews up, another app's button shows its own at once,
    /// unless the pointer is only crossing it on its way to the previews.
    pub(super) fn peek_follows(&mut self, i: usize, part: Option<BarHit>) {
        let mut p = POINT::default();
        let now = unsafe { GetCursorPos(&mut p) }.is_ok().then_some((p.x, p.y));
        let from = std::mem::replace(&mut self.aim, now);
        self.aim_wait = None;
        let Some(shown) = &self.peek else { return };
        let Some(BarHit::Task(g)) = part else { return };
        if let (Some(f), Some(t)) = (from, now)
            && aims_at(f, t, shown.rect, self.side)
        {
            self.aim_wait = Some((i, g));
            unsafe {
                SetTimer(Some(self.bars[i].hwnd), TIMER_AIM, AIM_MS, None);
            }
            return;
        }
        if !self.show_peek(i, g) {
            self.close_peek();
        }
    }

    /// The pointer stayed on a button it crossed: its previews show now,
    /// unless it went on into the previews.
    pub(super) fn on_aim_timer(&mut self, i: usize) {
        unsafe {
            let _ = KillTimer(Some(self.bars[i].hwnd), TIMER_AIM);
        }
        let Some((b, g)) = self.aim_wait.take() else { return };
        let still = self.hover == Some((self.bars[b].hwnd.0 as isize, BarHit::Task(g)));
        if still && self.peek.as_ref().is_some_and(|p| !pointer_in(p.rect)) && !self.show_peek(b, g) {
            self.close_peek();
        }
    }

    pub(super) fn on_peek_timer(&mut self, i: usize) {
        if let Some(p) = &mut self.peek {
            p.away = if pointer_in(p.rect) || pointer_in(p.anchor) { 0 } else { p.away + 1 };
            if p.away < AWAY_LOOKS {
                return;
            }
        }
        unsafe {
            let _ = KillTimer(Some(self.bars[i].hwnd), TIMER_PEEK);
        }
        self.close_peek();
    }

    /// Messages for the previews' window.
    pub(super) fn on_peek(&mut self, msg: u32, lp: LPARAM) -> Option<LRESULT> {
        let theme = self.theme.clone();
        let p = self.peek.as_mut()?;
        let (x, y) = point(lp);
        match msg {
            WM_MOUSEMOVE => {
                if !p.tracking {
                    let mut t = TRACKMOUSEEVENT { cbSize: size_of::<TRACKMOUSEEVENT>() as u32, dwFlags: TME_LEAVE, hwndTrack: p.hwnd, dwHoverTime: 0 };
                    p.tracking = unsafe { TrackMouseEvent(&mut t) }.is_ok();
                }
                let hit = p.hit(x, y);
                if hit != p.hover {
                    p.hover = hit;
                    p.show_hover(&theme);
                    self.draw_peek(self.peek.as_ref()?);
                }
            }
            WM_MOUSELEAVE => {
                p.tracking = false;
                p.hover = None;
                p.pressed = None;
                p.show_hover(&theme);
                self.draw_peek(self.peek.as_ref()?);
            }
            WM_LBUTTONDOWN | WM_MBUTTONDOWN => {
                p.pressed = p.hit(x, y).map(|hit| (hit, msg == WM_MBUTTONDOWN));
            }
            WM_LBUTTONUP | WM_MBUTTONUP => {
                let hit = p.hit(x, y);
                let middle = msg == WM_MBUTTONUP;
                if let Some((k, close)) = click_action(p.pressed.take(), hit, middle) {
                    let h = p.windows[k];
                    if close {
                        match winwatch::request_close(h) {
                            Ok(()) => {
                                if p.windows.len() == 1 { self.close_peek(); }
                            }
                            Err(e) => {
                                log::debug(&format!("taskbar close request failed: {e}"));
                                p.failed_close = Some(k);
                                self.draw_peek(self.peek.as_ref()?);
                            }
                        }
                        self.look_again();
                    } else {
                        // The previews go last: a minimised window may not come
                        // back once they are gone (#285).
                        winwatch::activate_from(p.hwnd, h);
                        self.close_peek();
                    }
                }
            }
            _ => return None,
        }
        Some(LRESULT(0))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_a_complete_click_on_the_same_card_can_close_it() {
        let x = PeekHit::Close(1);
        let image = PeekHit::Open(1);
        assert_eq!(click_action(Some((x, false)), Some(x), false), Some((1, true)));
        assert_eq!(click_action(Some((image, true)), Some(image), true), Some((1, true)));
        assert_eq!(click_action(Some((image, false)), Some(image), false), Some((1, false)));
        assert_eq!(click_action(Some((image, false)), Some(x), false), None);
        assert_eq!(click_action(Some((x, false)), Some(PeekHit::Close(0)), false), None);
        assert_eq!(click_action(None, Some(x), false), None);
    }

    #[test]
    #[ignore = "creates one hidden test window"]
    fn close_at_150_percent_reaches_only_the_test_window() {
        use windows::Win32::UI::WindowsAndMessaging::{
            CreateWindowExW, DestroyWindow, DispatchMessageW, IsWindow, MSG, PM_REMOVE,
            PeekMessageW, SC_CLOSE, WM_SYSCOMMAND, WS_EX_NOACTIVATE, WS_POPUP,
        };
        use windows::core::w;
        // Hidden, owned by this test thread. Never send input to the desktop.
        let (cards, _) = peek::cards(1, false);
        let hit = peek::hit(&cards, 309.0 / 1.5, 30.0 / 1.5);
        assert_eq!(click_action(hit.map(|h| (h, false)), hit, false), Some((0, true)));
        unsafe {
            let hwnd = CreateWindowExW(WS_EX_NOACTIVATE, w!("STATIC"), w!(""), WS_POPUP, 0, 0, 8, 8, None, None, None, None).unwrap();
            winwatch::request_close(hwnd.0 as isize).unwrap();
            let mut m = MSG::default();
            assert!(PeekMessageW(&mut m, Some(hwnd), WM_SYSCOMMAND, WM_SYSCOMMAND, PM_REMOVE).as_bool());
            assert_eq!(m.wParam.0, SC_CLOSE as usize);
            DispatchMessageW(&m);
            let open = IsWindow(Some(hwnd)).as_bool();
            if open { let _ = DestroyWindow(hwnd); }
            assert!(!open);
        }
    }

    /// Previews above a bottom dock: from x 400 to 800, their bottom at y 900.
    const ABOVE: RectI = RectI { left: 400, top: 600, right: 800, bottom: 900 };

    #[test]
    fn moving_up_and_across_towards_the_previews_is_aiming_at_them() {
        // From the button at (450, 1000), up and to the right.
        assert!(aims_at((450, 1000), (480, 980), ABOVE, Side::Bottom));
        // Straight along the dock to the next button is not.
        assert!(!aims_at((450, 1000), (500, 1000), ABOVE, Side::Bottom));
        // Down, away from them, is not.
        assert!(!aims_at((450, 1000), (460, 1010), ABOVE, Side::Bottom));
        // Not moving at all is not.
        assert!(!aims_at((450, 1000), (450, 1000), ABOVE, Side::Bottom));
    }

    #[test]
    fn on_a_side_dock_the_previews_are_aimed_at_sideways() {
        // Previews right of a left dock: their left edge at x 100.
        let right = RectI { left: 100, top: 300, right: 400, bottom: 700 };
        assert!(aims_at((30, 350), (50, 380), right, Side::Left));
        assert!(!aims_at((30, 350), (30, 400), right, Side::Left));
    }
}
