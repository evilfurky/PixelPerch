//! Takes the "always on top" mark off windows that Windows put it on by
//! mistake (#194, #197).
//!
//! Show desktop (Win+D) minimises every window, and brings each back behind
//! the one it was behind before. Windows moves its own taskbar meanwhile, and
//! ours follow: pressed again soon after, a window can come back among the
//! topmost ones, and then it is one of them for good, and so is the next one
//! put behind it. Only windows that were ordinary before and went away with
//! the desktop are touched: what people put on top themselves stays there.

use std::collections::HashSet;

use windows::Win32::Foundation::HWND;
use windows::Win32::UI::WindowsAndMessaging::{
    GWL_EXSTYLE, GetWindowLongW, HWND_NOTOPMOST, SWP_ASYNCWINDOWPOS, SWP_NOACTIVATE, SWP_NOMOVE, SWP_NOSIZE, SetWindowPos, WS_EX_TOPMOST,
};

/// How long after the desktop has gone a window may still get the mark.
const AFTER_MS: u64 = 2000;

/// A window as it is now.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Now {
    pub hwnd: isize,
    pub topmost: bool,
    pub minimised: bool,
}

#[derive(Default)]
pub struct OnTop {
    /// The windows last seen without the mark.
    ordinary: HashSet<isize>,
    /// Those of them that went away for the desktop.
    away: HashSet<isize>,
    at_desktop: bool,
    /// When the desktop was last left (ms).
    left_at: Option<u64>,
}

impl OnTop {
    /// Looks at the windows, and says which have the mark by mistake.
    pub fn look(&mut self, now_ms: u64, desktop: bool, windows: &[Now]) -> Vec<isize> {
        if self.at_desktop && !desktop {
            self.left_at = Some(now_ms);
        }
        self.at_desktop = desktop;
        let just_left = self.left_at.is_some_and(|t| now_ms.saturating_sub(t) <= AFTER_MS);
        if !desktop && !just_left {
            self.away.clear();
            self.ordinary = windows.iter().filter(|w| !w.topmost).map(|w| w.hwnd).collect();
            return Vec::new();
        }
        self.ordinary.extend(windows.iter().filter(|w| !w.topmost).map(|w| w.hwnd));
        if desktop {
            self.away.extend(windows.iter().filter(|w| w.minimised && self.ordinary.contains(&w.hwnd)).map(|w| w.hwnd));
            // They are put right once they are back.
            return Vec::new();
        }
        windows.iter().filter(|w| w.topmost && self.away.contains(&w.hwnd)).map(|w| w.hwnd).collect()
    }
}

pub fn is_topmost(h: isize) -> bool {
    unsafe { GetWindowLongW(HWND(h as *mut _), GWL_EXSTYLE) as u32 & WS_EX_TOPMOST.0 != 0 }
}

/// Makes `marked` (the frontmost first) ordinary windows again. The one in
/// front stays in front, and the others keep their order behind it.
pub fn clear(marked: &[isize], front: Option<isize>) {
    let flags = SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE | SWP_ASYNCWINDOWPOS;
    let place = |h: isize, after: HWND| {
        // A program run as administrator doesn't let us.
        if let Err(e) = unsafe { SetWindowPos(HWND(h as *mut _), Some(after), 0, 0, 0, 0, flags) } {
            crate::log::debug(&format!("taskbar: a window stays on top: {e}"));
        }
    };
    if let Some(f) = front.filter(|f| marked.contains(f)) {
        place(f, HWND_NOTOPMOST);
    }
    let behind = front.filter(|&f| marked.contains(&f) || !is_topmost(f));
    for &h in marked.iter().rev().filter(|h| Some(**h) != front) {
        place(h, behind.map_or(HWND_NOTOPMOST, |f| HWND(f as *mut _)));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn win(hwnd: isize, topmost: bool, minimised: bool) -> Now {
        Now { hwnd, topmost, minimised }
    }

    /// Two ordinary windows, then the desktop with both away.
    fn at_the_desktop() -> OnTop {
        let mut t = OnTop::default();
        assert!(t.look(0, false, &[win(1, false, false), win(2, false, false)]).is_empty());
        assert!(t.look(5000, true, &[win(1, false, true), win(2, false, true)]).is_empty());
        t
    }

    #[test]
    fn a_window_that_comes_back_from_the_desktop_on_top_is_put_right() {
        let mut t = at_the_desktop();
        assert_eq!(t.look(5450, false, &[win(1, true, false), win(2, false, false)]), [1]);
        // The next one caught it from the first, a moment later.
        assert_eq!(t.look(5500, false, &[win(1, false, false), win(2, true, false)]), [2]);
    }

    #[test]
    fn a_long_stay_at_the_desktop_changes_nothing() {
        let mut t = at_the_desktop();
        assert!(t.look(600_000, true, &[win(1, false, true), win(2, false, true)]).is_empty());
        assert_eq!(t.look(900_000, false, &[win(1, true, false), win(2, false, false)]), [1]);
    }

    #[test]
    fn what_people_put_on_top_themselves_stays() {
        // On top before the desktop was shown.
        let mut t = OnTop::default();
        t.look(0, false, &[win(1, true, false), win(2, false, false)]);
        t.look(5000, true, &[win(1, true, true), win(2, false, true)]);
        assert!(t.look(5400, false, &[win(1, true, false), win(2, false, false)]).is_empty());
        // Put on top later, or with the desktop only clicked.
        assert!(t.look(9000, false, &[win(1, true, false), win(2, true, false)]).is_empty());
        let mut t = OnTop::default();
        t.look(0, false, &[win(1, false, false)]);
        t.look(5000, true, &[win(1, false, false)]);
        assert!(t.look(5400, false, &[win(1, true, false)]).is_empty());
    }

    /// On windows of its own, 1 px small.
    /// cargo test live_marked_windows -- --ignored --nocapture
    #[test]
    #[ignore = "opens small windows for a moment"]
    fn live_marked_windows_become_ordinary_in_the_same_order() {
        use windows::Win32::UI::WindowsAndMessaging::{CreateWindowExW, DestroyWindow, GW_HWNDNEXT, GetWindow, HWND_TOPMOST, WS_EX_NOACTIVATE, WS_EX_TOOLWINDOW, WS_POPUP};
        use windows::core::w;
        let make = || unsafe { CreateWindowExW(WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE, w!("Static"), w!(""), WS_POPUP, 0, 0, 1, 1, None, None, None, None).unwrap() };
        let all = [make(), make(), make()];
        let ids = all.map(|h| h.0 as isize);
        unsafe {
            for h in all.iter().rev() {
                SetWindowPos(*h, Some(HWND_TOPMOST), 0, 0, 0, 0, SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE).unwrap();
            }
        }
        assert!(ids.iter().all(|h| is_topmost(*h)));
        clear(&ids, Some(ids[0]));
        let ordinary = ids.iter().all(|h| !is_topmost(*h));
        let below = |a: HWND, b: HWND| {
            let mut h = a;
            while let Ok(n) = unsafe { GetWindow(h, GW_HWNDNEXT) } {
                if n == b {
                    return true;
                }
                h = n;
            }
            false
        };
        let ordered = below(all[0], all[1]) && below(all[1], all[2]);
        for h in all {
            unsafe { DestroyWindow(h).unwrap() };
        }
        assert!(ordinary && ordered, "ordinary {ordinary}, in order {ordered}");
    }
}
