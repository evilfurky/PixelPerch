//! The icons apps have added, kept by Windows' own rules.

use super::parse::{NIF_ICON, NIF_MESSAGE, NIF_STATE, NIF_TIP, NIM_ADD, NIM_DELETE, NIM_MODIFY, NIM_SETFOCUS, NIM_SETVERSION, NIS_HIDDEN, TrayMsg};
pub use super::parse::TrayId;

/// One icon in the notification area. `I` is its picture.
#[derive(Clone, Debug, PartialEq)]
pub struct TrayIcon<I> {
    pub id: TrayId,
    pub hwnd: u32,
    pub uid: u32,
    /// The message the app wants its clicks as.
    pub callback: u32,
    pub icon: Option<I>,
    pub tip: String,
    pub hidden: bool,
    pub version: u32,
    /// The app's program (its window's process).
    pub exe: String,
}

/// Every icon, in the order they were added.
#[derive(Debug)]
pub struct TrayStore<I> {
    icons: Vec<TrayIcon<I>>,
    /// Those taken from Windows' taskbar that their apps haven't added yet.
    adopted: Vec<TrayId>,
}

impl<I> Default for TrayStore<I> {
    fn default() -> Self {
        TrayStore { icons: Vec::new(), adopted: Vec::new() }
    }
}

impl<I: Clone> TrayStore<I> {
    /// Applies one message: (whether Windows would accept it, whether what
    /// the bar shows changed).
    pub fn apply(&mut self, m: &TrayMsg, icon: Option<I>, exe: &str) -> (bool, bool) {
        let id = m.id();
        let at = self.icons.iter().position(|t| t.id == id);
        match (m.op, at) {
            (NIM_ADD, None) => {
                self.icons.push(updated(blank(m, exe), m, icon));
                (true, true)
            }
            (NIM_ADD, Some(i)) if self.adopted.contains(&id) => {
                self.adopted.retain(|a| *a != id);
                // Its version was a guess; the app says it next, if it has one.
                self.icons[i] = TrayIcon { version: 0, ..updated(self.icons[i].clone(), m, icon) };
                (true, true)
            }
            (NIM_MODIFY, Some(i)) => {
                self.icons[i] = updated(self.icons[i].clone(), m, icon);
                (true, true)
            }
            (NIM_DELETE, Some(i)) => {
                self.icons.remove(i);
                self.adopted.retain(|a| *a != id);
                (true, true)
            }
            (NIM_SETFOCUS, _) => (true, false),
            (NIM_SETVERSION, Some(i)) => {
                self.icons[i] = TrayIcon { version: m.version, ..self.icons[i].clone() };
                (true, false)
            }
            _ => (false, false),
        }
    }

    pub fn icons(&self) -> &[TrayIcon<I>] {
        &self.icons
    }

    /// Adds an icon Windows' taskbar already held, unless its app has sent
    /// it meanwhile; whether it was added.
    pub fn adopt(&mut self, icon: TrayIcon<I>) -> bool {
        if self.icons.iter().any(|t| t.id == icon.id) {
            return false;
        }
        self.adopted.push(icon.id);
        self.icons.push(icon);
        true
    }

    /// Takes an icon from a change to it, when Windows' taskbar knows the icon
    /// and we don't: it was added while that taskbar was in front of ours, and
    /// its app only sends changes from then on. Whether it was taken. One with
    /// a GUID is left: Windows can't be asked about it by window later.
    pub fn take_missed(&mut self, m: &TrayMsg, icon: Option<I>, exe: &str) -> bool {
        m.op == NIM_MODIFY && m.guid.is_none() && self.adopt(updated(blank(m, exe), m, icon))
    }

    /// Adopted icons whose app hasn't said where their clicks go.
    pub fn silent(&self) -> Vec<TrayId> {
        self.icons.iter().filter(|t| t.callback == 0 && self.adopted.contains(&t.id)).map(|t| t.id).collect()
    }

    /// The icons taken from Windows' taskbar that their apps haven't added
    /// since: (id, window, uid).
    pub fn adopted(&self) -> Vec<(TrayId, u32, u32)> {
        self.icons.iter().filter(|t| self.adopted.contains(&t.id)).map(|t| (t.id, t.hwnd, t.uid)).collect()
    }

    /// Drops those of `ids` that are still only taken from Windows' taskbar,
    /// once it let go of them (Explorer removes its own icons, Bluetooth's
    /// say, without telling us); whether there were any.
    pub fn drop_adopted(&mut self, ids: &[TrayId]) -> bool {
        let gone = |t: &TrayIcon<I>| ids.contains(&t.id) && self.adopted.contains(&t.id);
        let before = self.icons.len();
        let kept: Vec<TrayIcon<I>> = self.icons.iter().filter(|t| !gone(t)).cloned().collect();
        self.icons = kept;
        self.adopted.retain(|a| !ids.contains(a));
        self.icons.len() != before
    }

    /// Drops the icons whose window isn't `alive`; whether there were any.
    pub fn remove_dead(&mut self, alive: impl Fn(u32) -> bool) -> bool {
        let dead: Vec<u32> = self.icons.iter().map(|t| t.hwnd).filter(|h| !alive(*h)).collect();
        dead.into_iter().fold(false, |any, h| self.remove_window(h) || any)
    }

    /// Drops the icons of a window that is gone; whether there were any.
    pub fn remove_window(&mut self, hwnd: u32) -> bool {
        let before = self.icons.len();
        self.icons.retain(|t| t.hwnd != hwnd);
        self.adopted.retain(|a| self.icons.iter().any(|t| t.id == *a));
        self.icons.len() != before
    }
}

/// The icon `m` is about, before any of its fields are known.
fn blank<I>(m: &TrayMsg, exe: &str) -> TrayIcon<I> {
    TrayIcon { id: m.id(), hwnd: m.hwnd, uid: m.uid, callback: 0, icon: None, tip: String::new(), hidden: false, version: 0, exe: exe.to_string() }
}

/// `t` with the fields `m` carries (each only under its flag).
fn updated<I>(t: TrayIcon<I>, m: &TrayMsg, icon: Option<I>) -> TrayIcon<I> {
    let has = |f: u32| m.flags & f != 0;
    TrayIcon {
        // A GUID icon may move to another window.
        hwnd: if m.guid.is_some() && m.hwnd != 0 { m.hwnd } else { t.hwnd },
        callback: if has(NIF_MESSAGE) { m.callback } else { t.callback },
        icon: if has(NIF_ICON) { icon } else { t.icon },
        tip: if has(NIF_TIP) { m.tip.clone() } else { t.tip },
        hidden: if has(NIF_STATE) && m.state_mask & NIS_HIDDEN != 0 { m.state & NIS_HIDDEN != 0 } else { t.hidden },
        ..t
    }
}

#[cfg(test)]
mod tests {
    use super::super::parse::{parse_tray, tests::nid};
    use super::*;

    #[test]
    fn store_add_modify_delete_follow_windows_rules() {
        let mut s: TrayStore<u8> = TrayStore::default();
        let add = parse_tray(&nid(0, 956, 2 | 4, 1, 1, 0, 3, "a", 0, 0, 0, None)).unwrap();
        assert_eq!(s.apply(&add, Some(3), "x.exe"), (true, true));
        assert_eq!(s.apply(&add, Some(3), "x.exe").0, false);
        let modify_missing = parse_tray(&nid(1, 956, 4, 9, 9, 0, 0, "b", 0, 0, 0, None)).unwrap();
        assert_eq!(s.apply(&modify_missing, None, "x.exe").0, false);
        let del = parse_tray(&nid(2, 956, 0, 1, 1, 0, 0, "", 0, 0, 0, None)).unwrap();
        assert_eq!(s.apply(&del, None, "x.exe"), (true, true));
        assert!(s.icons().is_empty());
    }

    #[test]
    fn fields_change_only_under_their_flags() {
        let mut s: TrayStore<u8> = TrayStore::default();
        let add = parse_tray(&nid(0, 956, 1 | 2 | 4, 1, 1, 0x401, 3, "first", 0, 0, 0, None)).unwrap();
        s.apply(&add, Some(3), "x.exe");
        let tip_only = parse_tray(&nid(1, 956, 4, 1, 1, 0x999, 8, "second", 0, 0, 0, None)).unwrap();
        assert_eq!(s.apply(&tip_only, Some(8), "y.exe"), (true, true));
        let t = &s.icons()[0];
        assert_eq!((t.tip.as_str(), t.callback, t.icon, t.exe.as_str()), ("second", 0x401, Some(3), "x.exe"));
    }

    #[test]
    fn guid_icons_are_matched_by_guid_not_window() {
        let mut s: TrayStore<u8> = TrayStore::default();
        let add = parse_tray(&nid(0, 956, 4, 1, 1, 0, 0, "a", 0, 0, 0, Some(7))).unwrap();
        assert!(s.apply(&add, None, "x.exe").0);
        let modify = parse_tray(&nid(1, 956, 4, 2, 5, 0, 0, "b", 0, 0, 0, Some(7))).unwrap();
        assert!(s.apply(&modify, None, "x.exe").0);
        assert_eq!(s.icons().len(), 1);
        assert_eq!(s.icons()[0].tip, "b");
    }

    #[test]
    fn hidden_state_and_version_are_kept() {
        let mut s: TrayStore<u8> = TrayStore::default();
        s.apply(&parse_tray(&nid(0, 956, 0, 1, 1, 0, 0, "", 0, 0, 0, None)).unwrap(), None, "x.exe");
        let hide = parse_tray(&nid(1, 956, 8, 1, 1, 0, 0, "", 1, 1, 0, None)).unwrap();
        s.apply(&hide, None, "x.exe");
        assert!(s.icons()[0].hidden);
        let v4 = parse_tray(&nid(4, 956, 0, 1, 1, 0, 0, "", 0, 0, 4, None)).unwrap();
        assert!(s.apply(&v4, None, "x.exe").0);
        assert_eq!(s.icons()[0].version, 4);
        let unmasked = parse_tray(&nid(1, 956, 8, 1, 1, 0, 0, "", 0, 0, 0, None)).unwrap();
        s.apply(&unmasked, None, "x.exe");
        assert!(s.icons()[0].hidden, "a state change outside the mask leaves it hidden");
    }

    #[test]
    fn an_adopted_icon_follows_its_app_from_then_on() {
        let held = TrayIcon { id: TrayId::Window(1, 1), hwnd: 1, uid: 1, callback: 0xB00, icon: Some(1), tip: "old".into(), hidden: false, version: 3, exe: "x.exe".into() };
        let mut s: TrayStore<u8> = TrayStore::default();
        assert!(s.adopt(held.clone()));
        assert!(!s.adopt(held.clone()), "only once");
        // Its app may still add it: accepted, and brought up to date.
        let add = parse_tray(&nid(0, 956, 1 | 2 | 4, 1, 1, 0x401, 3, "new", 0, 0, 0, None)).unwrap();
        assert_eq!(s.apply(&add, Some(3), "x.exe"), (true, true));
        assert_eq!((s.icons().len(), s.icons()[0].callback, s.icons()[0].tip.as_str()), (1, 0x401, "new"));
        assert_eq!(s.icons()[0].version, 0, "an added icon starts with the plain messages");
        // Now it is an ordinary icon: a second add is refused.
        assert_eq!(s.apply(&add, Some(3), "x.exe"), (false, false));
    }

    #[test]
    fn an_icon_added_behind_our_back_is_taken_from_its_next_change() {
        let mut s: TrayStore<u8> = TrayStore::default();
        let change = parse_tray(&nid(1, 956, 2 | 4, 1, 1, 0, 3, "in a call", 0, 0, 0, None)).unwrap();
        assert_eq!(s.apply(&change, Some(3), ""), (false, false), "not known yet");
        assert!(s.take_missed(&change, Some(3), "x.exe"));
        assert!(!s.take_missed(&change, Some(3), "x.exe"), "only once");
        let t = &s.icons()[0];
        assert_eq!((t.icon, t.tip.as_str(), t.exe.as_str()), (Some(3), "in a call", "x.exe"));
        assert_eq!(s.silent(), vec![TrayId::Window(1, 1)], "its app is asked where clicks go");
        // The next change is followed like any other.
        let next = parse_tray(&nid(1, 956, 2, 1, 1, 0, 4, "", 0, 0, 0, None)).unwrap();
        assert_eq!(s.apply(&next, Some(4), ""), (true, true));
        assert_eq!(s.icons()[0].icon, Some(4));
        // Only changes say so, and not those of icons with a GUID.
        let del = parse_tray(&nid(2, 956, 0, 2, 1, 0, 0, "", 0, 0, 0, None)).unwrap();
        let guid = parse_tray(&nid(1, 956, 4, 2, 1, 0, 0, "a", 0, 0, 0, Some(7))).unwrap();
        assert!(!s.take_missed(&del, None, "x.exe") && !s.take_missed(&guid, None, "x.exe"));
    }

    #[test]
    fn an_adopted_icon_is_silent_until_its_app_says_where_clicks_go() {
        let held = |uid, callback| TrayIcon { id: TrayId::Window(uid, 1), hwnd: uid, uid: 1, callback, icon: Some(1), tip: String::new(), hidden: false, version: 0, exe: "x.exe".into() };
        let mut s: TrayStore<u8> = TrayStore::default();
        s.adopt(held(1, 0));
        s.adopt(held(2, 0xB00));
        // An app may want no clicks at all: that one isn't silent.
        s.apply(&parse_tray(&nid(0, 956, 4, 3, 1, 0, 0, "c", 0, 0, 0, None)).unwrap(), None, "y.exe");
        assert_eq!(s.silent(), vec![TrayId::Window(1, 1)]);
        s.apply(&parse_tray(&nid(1, 956, 4, 1, 1, 0, 0, "tip", 0, 0, 0, None)).unwrap(), None, "x.exe");
        assert_eq!(s.silent().len(), 1, "a new tip alone doesn't help");
        s.apply(&parse_tray(&nid(0, 956, 1, 1, 1, 0x401, 0, "", 0, 0, 0, None)).unwrap(), None, "x.exe");
        assert!(s.silent().is_empty());
    }

    #[test]
    fn an_adopted_icon_windows_let_go_of_is_dropped_unless_its_app_added_it() {
        let held = |hwnd| TrayIcon { id: TrayId::Window(hwnd, 1), hwnd, uid: 1, callback: 0, icon: Some(1), tip: String::new(), hidden: false, version: 0, exe: "x.exe".into() };
        let mut s: TrayStore<u8> = TrayStore::default();
        s.adopt(held(1));
        s.adopt(held(2));
        // The app of the second adds it itself meanwhile: it's its own now.
        s.apply(&parse_tray(&nid(0, 956, 1, 2, 1, 0x401, 0, "", 0, 0, 0, None)).unwrap(), None, "x.exe");
        assert_eq!(s.adopted(), vec![(TrayId::Window(1, 1), 1, 1)]);
        // Windows let go of both: only the adopted one goes.
        assert!(s.drop_adopted(&[TrayId::Window(1, 1), TrayId::Window(2, 1)]));
        assert_eq!(s.icons().iter().map(|t| t.hwnd).collect::<Vec<_>>(), [2]);
        assert!(s.adopted().is_empty());
        assert!(!s.drop_adopted(&[TrayId::Window(1, 1)]), "nothing more to drop");
    }

    #[test]
    fn setfocus_is_accepted_without_change_and_windows_can_be_dropped() {
        let mut s: TrayStore<u8> = TrayStore::default();
        s.apply(&parse_tray(&nid(0, 956, 0, 1, 1, 0, 0, "", 0, 0, 0, None)).unwrap(), None, "x.exe");
        s.apply(&parse_tray(&nid(0, 956, 0, 2, 1, 0, 0, "", 0, 0, 0, None)).unwrap(), None, "y.exe");
        assert_eq!(s.apply(&parse_tray(&nid(3, 956, 0, 1, 1, 0, 0, "", 0, 0, 0, None)).unwrap(), None, "x.exe"), (true, false));
        assert!(s.remove_window(1));
        assert!(!s.remove_window(1));
        assert_eq!(s.icons().len(), 1);
    }

    #[test]
    fn icons_of_windows_that_are_gone_are_dropped() {
        let mut s: TrayStore<u8> = TrayStore::default();
        s.apply(&parse_tray(&nid(0, 956, 0, 1, 1, 0, 0, "", 0, 0, 0, None)).unwrap(), None, "x.exe");
        s.apply(&parse_tray(&nid(0, 956, 0, 2, 1, 0, 0, "", 0, 0, 0, None)).unwrap(), None, "y.exe");
        assert!(s.remove_dead(|h| h != 2));
        assert_eq!(s.icons().iter().map(|t| t.hwnd).collect::<Vec<_>>(), [1]);
        assert!(!s.remove_dead(|h| h != 2), "nothing more to drop");
    }
}
