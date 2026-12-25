//! A one-line text field in the island: what is typed, and the keyboard,
//! which it takes when clicked and hands back when done.

use windows::Win32::Foundation::HWND;
use windows::Win32::UI::WindowsAndMessaging::{GetForegroundWindow, SetForegroundWindow};

use super::edit::word_start;
use crate::layout::RectF;
use crate::ui::painter::{Painter, TextStyle};

pub const MAX_TEXT: usize = 64;
/// What Windows types for Ctrl+A.
const CTRL_A: char = '\u{1}';
/// And for Ctrl+Backspace.
const CTRL_BACKSPACE: char = '\u{7f}';
const CARET_H: f32 = 14.0;

/// The keyboard while something in the island is typed into.
#[derive(Default)]
pub struct Keyboard {
    active: bool,
    /// The window that had the keyboard before, and the island's own.
    prev: Option<isize>,
    own: isize,
}

impl Keyboard {
    pub fn active(&self) -> bool {
        self.active
    }

    /// Takes the keyboard for the island's window.
    pub fn focus(&mut self, hwnd: HWND) {
        if self.has_keyboard() {
            return;
        }
        self.active = true;
        self.own = hwnd.0 as isize;
        let prev = unsafe { GetForegroundWindow() };
        if prev != hwnd {
            self.prev = Some(prev.0 as isize);
        }
        unsafe {
            let _ = SetForegroundWindow(hwnd);
        }
    }

    /// Whether what is typed comes here: the user may have clicked into
    /// another window since.
    pub fn has_keyboard(&self) -> bool {
        self.active && unsafe { GetForegroundWindow() }.0 as isize == self.own
    }

    /// Done, with the keyboard about to go elsewhere by itself.
    pub fn let_go(&mut self) {
        self.active = false;
        self.prev = None;
    }

    /// Gives the keyboard back to the window that had it, unless the user
    /// has already moved on to another.
    pub fn release(&mut self) {
        let ours = self.has_keyboard();
        self.active = false;
        if let Some(h) = self.prev.take().filter(|_| ours) {
            unsafe {
                let _ = SetForegroundWindow(HWND(h as *mut _));
            }
        }
    }

}

pub struct Field {
    pub text: String,
    keys: Keyboard,
    /// Ctrl+A chose all of it: the next key replaces it (#39).
    selected: bool,
    /// The most characters it takes.
    most: usize,
}

impl Default for Field {
    fn default() -> Self {
        Field::with_room(MAX_TEXT)
    }
}

impl Field {
    /// A field for longer texts than usual.
    pub fn with_room(most: usize) -> Field {
        Field { text: String::new(), keys: Keyboard::default(), selected: false, most }
    }

    /// Being typed into, for a picture: without a window.
    #[cfg(test)]
    pub fn typed(text: &str) -> Field {
        Field { text: text.into(), keys: Keyboard { active: true, ..Keyboard::default() }, ..Field::default() }
    }

    pub fn active(&self) -> bool {
        self.keys.active()
    }

    pub fn focus(&mut self, hwnd: HWND) {
        self.keys.focus(hwnd);
    }

    pub fn has_keyboard(&self) -> bool {
        self.keys.has_keyboard()
    }

    pub fn let_go(&mut self) {
        self.keys.let_go();
    }

    pub fn release(&mut self) {
        self.keys.release();
    }

    pub fn type_char(&mut self, c: char) {
        if c == CTRL_A {
            self.selected = !self.text.is_empty();
            return;
        }
        let was = std::mem::take(&mut self.selected);
        self.text = match c {
            // Backspace or a typed key takes the chosen text away.
            '\u{8}' | CTRL_BACKSPACE if was => String::new(),
            c if was && !c.is_control() => edited("", c, self.most),
            c => edited(&self.text, c, self.most),
        };
    }

    /// Adds `text` at the end, or in place of what Ctrl+A chose, as one line:
    /// a line break in it never counts as Enter. False when nothing changed.
    pub fn paste(&mut self, text: &str) -> bool {
        let before = if self.all_selected() { "" } else { self.text.as_str() };
        let room = self.most.saturating_sub(before.chars().count());
        let line: String = text.trim().chars().map(|c| if c.is_control() { ' ' } else { c }).take(room).collect();
        if line.is_empty() {
            return false;
        }
        self.text = format!("{before}{line}");
        self.selected = false;
        true
    }

    /// Whether Ctrl+A chose all of the text.
    pub fn all_selected(&self) -> bool {
        self.selected && !self.text.is_empty()
    }

    /// The text (or `hint` while empty and unused) in `r`, with a caret.
    pub fn draw(&self, p: &mut Painter, r: RectF, hint: &str, size: f32) {
        let hinting = self.text.is_empty() && !self.active();
        let (text, color) = if hinting { (hint, p.theme.subtext) } else { (self.text.as_str(), p.theme.text) };
        let st = TextStyle { size, color, ..TextStyle::default() };
        let tw = p.text_width(text, &st).ceil();
        // Too long while typing: its end shows, where the typing is.
        let over = if self.active() { (tw + 3.0 - r.w).max(0.0) } else { 0.0 };
        if self.active() && self.all_selected() {
            // Chosen with Ctrl+A: marked behind, as Windows' fields do.
            let a = p.theme.accent;
            let mark = RectF { x: r.x - 2.0, y: r.y + (r.h - CARET_H - 4.0) / 2.0, w: (tw + 4.0).min(r.w + 2.0), h: CARET_H + 4.0 };
            p.round_rect(mark, 3.0, crate::config::Rgba(a.0, a.1, a.2, 0x70));
        }
        if over > 0.0 {
            p.push_clip(r);
            p.text(text, RectF { x: r.x - over, w: tw + 2.0, ..r }, &st);
            p.pop_clip();
        } else {
            p.text(text, r, &st);
        }
        if self.active() {
            // A drawn caret, centred in the box (a typed "|" sits low).
            let x = caret_x(r.x, r.w, tw);
            let caret = RectF { x, y: r.y + (r.h - CARET_H) / 2.0, w: 1.5, h: CARET_H };
            let c = p.theme.text;
            p.round_rect(caret, 0.75, c);
        }
    }
}

/// `text` after typing `c` (Backspace deletes, with Ctrl a whole word, Esc
/// clears; other control characters are ignored). At most `most` characters.
fn edited(text: &str, c: char, most: usize) -> String {
    match c {
        '\u{8}' => {
            let mut s = text.to_string();
            s.pop();
            s
        }
        CTRL_BACKSPACE => text[..word_start(text, text.len())].to_string(),
        '\u{1b}' => String::new(),
        c if c.is_control() || text.chars().count() >= most => text.to_string(),
        c => format!("{text}{c}"),
    }
}

/// Where the caret goes: just after the typed text, never past the field's end.
fn caret_x(field_x: f32, field_w: f32, text_w: f32) -> f32 {
    field_x + text_w.min(field_w - 2.0) + 1.0
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn caret_sits_after_the_text_and_never_past_the_field() {
        assert_eq!(caret_x(100.0, 80.0, 0.0), 101.0);
        assert_eq!(caret_x(100.0, 80.0, 30.0), 131.0);
        assert_eq!(caret_x(100.0, 80.0, 500.0), 179.0);
    }

    #[test]
    fn typing_edits_the_text() {
        assert_eq!(edited("ab", 'c', MAX_TEXT), "abc");
        assert_eq!(edited("abc", '\u{8}', MAX_TEXT), "ab");
        assert_eq!(edited("", '\u{8}', MAX_TEXT), "");
        assert_eq!(edited("abc", '\u{1b}', MAX_TEXT), "");
        assert_eq!(edited("ab", '\r', MAX_TEXT), "ab");
        assert_eq!(edited("ab", 'é', MAX_TEXT), "abé");
        let long = "x".repeat(MAX_TEXT);
        assert_eq!(edited(&long, 'y', MAX_TEXT), long);
    }

    #[test]
    fn what_is_pasted_is_one_line_at_the_end_or_in_place_of_the_chosen() {
        let mut f = Field::typed("a ");
        assert!(f.paste(" b\r\nc\r\n"));
        assert_eq!(f.text, "a b  c");
        f.type_char(CTRL_A);
        assert!(f.paste("new") && !f.all_selected());
        assert_eq!(f.text, "new");
        assert!(!f.paste("\r\n"), "nothing to add");
    }

    #[test]
    fn a_field_takes_no_more_than_it_has_room_for() {
        let mut f = Field::with_room(100);
        assert!(f.paste(&"x".repeat(500)));
        f.type_char('y');
        assert_eq!(f.text, "x".repeat(100));
        assert!(!f.paste("z"));
        let mut usual = Field::default();
        usual.paste(&"x".repeat(500));
        assert_eq!(usual.text.len(), MAX_TEXT);
    }

    #[test]
    fn ctrl_a_selects_everything_and_the_next_key_replaces_it() {
        let mut f = Field::typed("chrome");
        f.type_char(CTRL_A);
        assert!(f.all_selected() && f.text == "chrome");
        f.type_char('x');
        assert!(!f.all_selected());
        assert_eq!(f.text, "x");
        f.type_char(CTRL_A);
        f.type_char('\u{8}');
        assert_eq!(f.text, "", "Backspace clears what is selected");
        // Nothing to select in an empty field.
        f.type_char(CTRL_A);
        assert!(!f.all_selected());
    }

    #[test]
    fn ctrl_backspace_takes_the_last_word_away() {
        let after = |s: &str| {
            let mut f = Field::typed(s);
            f.type_char(CTRL_BACKSPACE);
            f.text
        };
        assert_eq!(after("open google chrome"), "open google ");
        assert_eq!(after("open google  "), "open ", "with the spaces after it");
        assert_eq!(after("chrome"), "");
        assert_eq!(after("été à Genève"), "été à ");
        assert_eq!(after(""), "");
        let mut f = Field::typed("two words");
        f.type_char(CTRL_A);
        f.type_char(CTRL_BACKSPACE);
        assert_eq!(f.text, "", "all of it when all is selected");
    }
}
