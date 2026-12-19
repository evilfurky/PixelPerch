//! The Search tab: a field, and what it finds below.

use std::collections::{HashMap, HashSet};

use windows::Win32::Graphics::Direct2D::ID2D1Bitmap1;
use windows::Win32::System::Com::{COINIT_APARTMENTTHREADED, COINIT_DISABLE_OLE1DDE, CoInitializeEx, CoUninitialize};
use windows::Win32::UI::Input::KeyboardAndMouse::{VIRTUAL_KEY, VK_DOWN, VK_LEFT, VK_NEXT, VK_PRIOR, VK_RIGHT, VK_UP};
use windows::Win32::UI::WindowsAndMessaging::{ASFW_ANY, AllowSetForegroundWindow};

use super::index::Files;
use super::recent::Recent;
use super::shell::{Shell, show_in_folder};
use super::{AppItem, Found, News, Target, rank};
use crate::clipboard::watch::{Payload, write};
use crate::config::{Rgba, data_dir};
use crate::controls::system;
use crate::events::AppEvent;
use crate::i18n::tr;
use crate::layout::RectF;
use crate::log;
use crate::net::url_encode;
use crate::panels::{Ctx, Panel, PanelId};
use crate::render::image::upload_pbgra;
use crate::taskbar::{pins, tasks, winwatch};
use crate::ui::field::Field;
use crate::ui::hit::{Action, HitRegion};
use crate::ui::painter::{Align, Painter, TextStyle};

const FIELD_H: f32 = 34.0;
const FIELD_GAP: f32 = 8.0;
const ROW_H: f32 = 30.0;
/// What was opened before, in two columns.
const RECENT_HEAD: f32 = 22.0;
/// The shortest a recent row gets; rows grow from it to fill the list.
const RECENT_ROW: f32 = 26.0;
const COLUMNS: usize = 2;
const COLUMN_GAP: f32 = 12.0;
const FORGET_W: f32 = 24.0;
const ICON: f32 = 18.0;
/// Icons are kept at this size (px) and drawn smaller.
const ICON_PX: i32 = 32;
const MOST_ICONS: usize = 300;
/// Asked for before the list is drawn.
const FIRST_ICONS: usize = 10;
const DETAIL_W: f32 = 190.0;
const SHOW_W: f32 = 26.0;
const WEB: &str = "https://www.google.com/search?q=";

const GLYPH_SEARCH: char = '\u{E721}';
const GLYPH_APP: char = '\u{ECAA}';
const GLYPH_SETTINGS: char = '\u{E713}';
const GLYPH_FILE: char = '\u{E8A5}';
const GLYPH_WEB: char = '\u{E774}';
const GLYPH_FORGET: char = '\u{E711}';
const GLYPH_FOLDER: char = '\u{E838}';
const GLYPH_SUM: char = '\u{E8EF}';

#[derive(Clone, Debug, PartialEq)]
pub enum SearchAction {
    /// Type here.
    Focus,
    Open(usize),
    /// Open the folder a file is in.
    Show(usize),
    /// Take one, or all, off what was opened before.
    Forget(usize),
    ForgetAll,
}

#[derive(Default)]
pub struct SearchPanel {
    field: Field,
    apps: Vec<AppItem>,
    /// The files for what is typed (or was, until new ones come).
    files: Vec<String>,
    /// No list of files yet, and Windows' search can't be asked.
    no_files: bool,
    asked: u64,
    found: Vec<Found>,
    /// What was opened before; it stands in `found` while nothing is typed.
    recent: Recent,
    selected: usize,
    /// The web row was gone to on purpose: Enter may send the words there.
    web_meant: bool,
    /// The selected result couldn't be opened.
    failed: bool,
    /// How far the list is scrolled (DIP), the room it has, and the row that
    /// was selected when it was last drawn.
    scroll: f32,
    room: f32,
    seen: usize,
    rows: usize,
    icons: HashMap<String, ID2D1Bitmap1>,
    icons_asked: HashSet<String>,
    shell: Option<Shell>,
    index: Option<Files>,
}

fn faint(c: Rgba, a: u8) -> Rgba {
    Rgba(c.0, c.1, c.2, a)
}

/// How many recent rows fit in `room`, and how tall each is so that
/// they fill it with no gap under the last one.
fn recent_fit(room: f32) -> (usize, f32) {
    let rows = ((room / RECENT_ROW).floor() as usize).max(1);
    (rows, room.max(RECENT_ROW) / rows as f32)
}

/// A notch of the wheel: two rows.
const WHEEL_STEP: f32 = ROW_H * 2.0;

/// The scroll (DIP) that shows row `selected` whole among `room`, moving the
/// list no further than it must.
fn scroll_to_show(scroll: f32, selected: usize, room: f32) -> f32 {
    let (top, bottom) = (selected as f32 * ROW_H, (selected + 1) as f32 * ROW_H);
    if top < scroll {
        top
    } else if bottom > scroll + room {
        bottom - room
    } else {
        scroll
    }
}

/// The rows that show whole at `scroll`, as first and last.
fn whole_rows(scroll: f32, room: f32) -> (usize, usize) {
    let first = (scroll / ROW_H - 0.001).ceil().max(0.0) as usize;
    let end = ((scroll + room) / ROW_H + 0.001).floor() as usize;
    (first, end.saturating_sub(1).max(first))
}

/// Where an arrow or page key moves the selection.
fn moved(selected: usize, key: VIRTUAL_KEY, rows: usize, count: usize) -> Option<usize> {
    let last = count.checked_sub(1)?;
    Some(match key {
        VK_DOWN => (selected + 1).min(last),
        VK_UP => selected.saturating_sub(1),
        VK_NEXT => (selected + rows.max(1)).min(last),
        VK_PRIOR => selected.saturating_sub(rows.max(1)),
        _ => return None,
    })
}

/// The same among columns of `rows`, with the keys for left and right.
fn moved_across(selected: usize, key: VIRTUAL_KEY, rows: usize, count: usize) -> Option<usize> {
    match key {
        VK_RIGHT => Some(if selected + rows < count { selected + rows } else { selected }),
        VK_LEFT => Some(if selected >= rows { selected - rows } else { selected }),
        _ => moved(selected, key, rows, count),
    }
}

/// Whose icon a result shows; settings and the web have a glyph.
fn icon_of(t: &Target) -> Option<String> {
    match t {
        Target::App(id) => Some(format!("shell:AppsFolder\\{id}")),
        Target::File(path) => Some(path.clone()),
        Target::Page(_) | Target::Web(_) | Target::Answer(_) => None,
    }
}

fn glyph_of(t: &Target) -> char {
    match t {
        Target::App(_) => GLYPH_APP,
        Target::Page(_) => GLYPH_SETTINGS,
        Target::File(_) => GLYPH_FILE,
        Target::Web(_) => GLYPH_WEB,
        Target::Answer(_) => GLYPH_SUM,
    }
}

fn exe_file_name(path: &str) -> Option<&str> {
    let name = path.rsplit(['\\', '/']).next()?;
    (!name.is_empty()).then_some(name)
}

fn is_generic_host_exe(name: &str) -> bool {
    matches!(
        name.to_ascii_lowercase().as_str(),
        "applicationframehost.exe"
            | "explorer.exe"
            | "rundll32.exe"
            | "cmd.exe"
            | "powershell.exe"
            | "pwsh.exe"
            | "conhost.exe"
            | "wt.exe"
            | "python.exe"
            | "pythonw.exe"
            | "java.exe"
            | "javaw.exe"
            | "msedgewebview2.exe"
    )
}

/// The front-most running window matching an app's keys (tasks are in Z order).
/// Falls back to exe matching when AUMIDs differ (common for desktop and
/// Electron apps whose Start-menu id differs from their runtime AUMID), while
/// keeping installed web apps matched strictly by their own AUMID.
fn find_running_window(windows: &[tasks::TaskWindow], keys: &tasks::PinKeys, app_name: &str) -> Option<isize> {
    if let Some(w) = windows.iter().find(|w| tasks::matches_pin(w, keys)) {
        return Some(w.hwnd);
    }
    if keys.aumid.as_deref().is_some_and(tasks::is_web_app) {
        return None;
    }
    if let Some(exe) = keys.exe.as_deref().filter(|s| !s.is_empty()) {
        let by_exe = tasks::PinKeys { aumid: None, exe: Some(exe.to_string()) };
        if let Some(w) = windows.iter().find(|w| tasks::matches_pin(w, &by_exe)) {
            return Some(w.hwnd);
        }
        if let Some(fname) = exe_file_name(exe).filter(|f| !is_generic_host_exe(f))
            && let Some(w) = windows.iter().find(|w| {
                !w.aumid.as_deref().is_some_and(tasks::is_web_app)
                    && exe_file_name(&w.exe).is_some_and(|wf| wf.eq_ignore_ascii_case(fname))
            })
        {
            return Some(w.hwnd);
        }
    }
    let trimmed = app_name.trim();
    if trimmed.chars().count() >= 2 {
        let low = trimmed.to_lowercase();
        if let Some(w) = windows.iter().find(|w| {
            !w.aumid.as_deref().is_some_and(tasks::is_web_app)
                && !w.title.is_empty()
                && w.title.to_lowercase() == low
        }) {
            return Some(w.hwnd);
        }
    }
    None
}

fn app_keys(id: &str) -> tasks::PinKeys {
    let mut keys = pins::keys_for(&format!("shell:AppsFolder\\{id}"));
    if keys.exe.is_none() {
        keys.exe = pins::program_of_app(id);
    }
    keys
}

fn launch_in_background(work: impl FnOnce() + Send + 'static) -> bool {
    match std::thread::Builder::new().name("search-launch".into()).spawn(move || {
        let com = unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED | COINIT_DISABLE_OLE1DDE) }.is_ok();
        work();
        if com {
            unsafe {
                CoUninitialize();
            }
        }
    }) {
        Ok(_) => true,
        Err(e) => {
            log::debug(&format!("search launch thread failed: {e}"));
            false
        }
    }
}

/// Brings an already-running window of `id` to the front, else launches it,
/// all on a worker thread so pressing Enter never blocks the UI thread.
fn open_app(id: &str, name: &str) -> bool {
    if !pins::valid_app_id(id) {
        return false;
    }
    let id = id.to_string();
    let app_name = name.to_string();
    launch_in_background(move || {
        let keys = app_keys(&id);
        let running = winwatch::enum_tasks();
        if let Some(hwnd) = find_running_window(&running, &keys, &app_name) {
            winwatch::activate(hwnd);
        } else if !pins::launch_app(&id) {
            log::debug(&format!("search app launch failed: {id}"));
        }
    })
}

/// False when it couldn't be opened.
fn open(t: &Target, name: &str) -> bool {
    unsafe {
        // What opens may come to the front.
        let _ = AllowSetForegroundWindow(ASFW_ANY);
    }
    match t {
        Target::App(id) => return open_app(id, name),
        Target::File(path) => return pins::launch(path),
        Target::Page(address) => system::open(address),
        Target::Web(words) => system::open(&format!("{WEB}{}", url_encode(words))),
        // Copied by `run`, which has the window the clipboard needs.
        Target::Answer(_) => return false,
    }
    true
}

/// False when the clipboard couldn't be had.
fn copy_answer(answer: &str, hwnd: windows::Win32::Foundation::HWND) -> bool {
    match write(hwnd, Payload::Text(answer)) {
        Ok(()) => true,
        Err(e) => {
            log::debug(&format!("copying the answer failed: {e}"));
            false
        }
    }
}

impl SearchPanel {
    pub fn new() -> Self {
        Self::default()
    }

    fn look(&mut self) {
        self.asked += 1;
        if let Some(i) = &self.index {
            i.ask(self.asked, &self.field.text);
        }
        // Until the new files are there, the old ones that still fit stay.
        let text = self.field.text.clone();
        self.files.retain(|p| super::score(super::split_path(p).0, &text).is_some());
        self.selected = 0;
        self.web_meant = false;
        self.refresh();
    }

    fn refresh(&mut self) {
        self.failed = false;
        // The same result stays selected when better ones come in above it.
        let was = self.found.get(self.selected).filter(|_| self.selected > 0).cloned();
        self.found = if self.shows_recent() { self.recent.list().to_vec() } else { rank(&self.apps, &self.files, &self.field.text) };
        self.selected = was.and_then(|w| self.found.iter().position(|f| *f == w)).unwrap_or(0);
        // Draw brings the selected one into view.
        self.seen = usize::MAX;
        self.want_icons(0, FIRST_ICONS);
    }

    /// Nothing is typed.
    fn shows_recent(&self) -> bool {
        self.field.text.trim().is_empty()
    }

    /// Only for rows on view: most of a long list is never looked at.
    fn want_icons(&mut self, first: usize, many: usize) {
        let Some(shell) = &self.shell else { return };
        if self.icons.len() > MOST_ICONS {
            self.icons.clear();
            self.icons_asked.clear();
        }
        for of in self.found.iter().skip(first).take(many).filter_map(|f| icon_of(&f.target)) {
            if self.icons_asked.insert(of.clone()) {
                shell.icon(&of, ICON_PX);
            }
        }
    }

    fn run(&mut self, i: usize, show: bool, ctx: &Ctx) {
        let Some(f) = self.found.get(i).cloned() else { return };
        let opened = match &f.target {
            Target::File(path) if show => {
                show_in_folder(path);
                true
            }
            Target::Answer(answer) => copy_answer(answer, ctx.hwnd),
            t => open(t, &f.name),
        };
        self.selected = i;
        self.failed = !opened;
        if opened {
            self.recent.add(&f);
            // The keyboard goes to what opens, not back to the window before.
            self.field.let_go();
            ctx.tx.send(AppEvent::CloseIsland);
        }
    }

    /// Enter: the selected result. The web row only when it was gone to: it
    /// may be there alone because the files haven't come yet, and a file's
    /// name is nobody else's business.
    fn enter(&mut self, show: bool, ctx: &Ctx) {
        if self.waits_for_word() {
            self.web_meant = true;
        } else {
            self.run(self.selected, show, ctx);
        }
    }

    /// The web row is selected only for want of others.
    fn waits_for_word(&self) -> bool {
        !self.web_meant && self.found.get(self.selected).is_some_and(|f| matches!(f.target, Target::Web(_)))
    }

    fn draw_row(&self, p: &mut Painter, r: RectF, i: usize, hits: &mut Vec<HitRegion>) {
        let theme = p.theme.clone();
        let f = &self.found[i];
        let here = i == self.selected && !self.waits_for_word();
        if here {
            p.round_rect(r, 9.0, faint(theme.text, 0x1C));
        }
        let x = self.draw_icon(p, r, f);
        hits.push(HitRegion { rect: r, action: Action::Search(SearchAction::Open(i)), drag: false });
        let mut right = r.x + r.w - 10.0;
        if here && matches!(f.target, Target::File(_)) {
            let b = RectF { x: right - SHOW_W + 4.0, y: r.y, w: SHOW_W, h: r.h };
            p.icon(GLYPH_FOLDER, b, 13.0, theme.text);
            hits.push(HitRegion { rect: b, action: Action::Search(SearchAction::Show(i)), drag: false });
            right = b.x - 4.0;
        }
        let name_st = TextStyle { size: 13.0, weight: if here { 600 } else { 400 }, color: theme.text, ..TextStyle::default() };
        let name_w = if f.detail.is_empty() { right - x } else { (right - x - DETAIL_W).max(120.0).max((p.text_width(f.shown_name(), &name_st) + 2.0).min(right - x - 60.0)) };
        p.text(f.shown_name(), RectF { x, y: r.y, w: name_w, h: r.h }, &name_st);
        let dx = x + name_w + 10.0;
        let detail = if here && self.failed { tr("Couldn't be opened") } else { f.shown_detail() };
        if !detail.is_empty() && right > dx {
            let st = TextStyle { size: 11.5, color: theme.subtext, align: Align::Right, ..TextStyle::default() };
            p.text(detail, RectF { x: dx, y: r.y, w: right - dx, h: r.h }, &st);
        }
    }

    fn draw_recent(&self, p: &mut Painter, list: RectF, hits: &mut Vec<HitRegion>) {
        let theme = p.theme.clone();
        let head = RectF { x: list.x + 9.0, w: list.w - 18.0, h: RECENT_HEAD, ..list };
        let st = TextStyle { size: 11.5, weight: 600, color: theme.subtext, ..TextStyle::default() };
        p.text(tr("Recent"), head, &st);
        p.text(tr("Clear"), head, &TextStyle { align: Align::Right, ..st });
        let clear_w = p.text_width(tr("Clear"), &st).ceil() + 18.0;
        let clear = RectF { x: head.x + head.w - clear_w + 9.0, w: clear_w, ..head };
        hits.push(HitRegion { rect: clear, action: Action::Search(SearchAction::ForgetAll), drag: false });
        let w = (list.w - COLUMN_GAP * (COLUMNS - 1) as f32) / COLUMNS as f32;
        let (_, row_h) = recent_fit(list.h - RECENT_HEAD);
        for i in 0..self.found.len().min(self.rows * COLUMNS) {
            let (column, row) = (i / self.rows, i % self.rows);
            let r = RectF { x: list.x + column as f32 * (w + COLUMN_GAP), y: list.y + RECENT_HEAD + row as f32 * row_h, w, h: row_h };
            self.draw_recent_row(p, r, i, hits);
        }
    }

    fn draw_recent_row(&self, p: &mut Painter, r: RectF, i: usize, hits: &mut Vec<HitRegion>) {
        let theme = p.theme.clone();
        let f = &self.found[i];
        let here = i == self.selected && !self.waits_for_word();
        if here {
            p.round_rect(r, 9.0, faint(theme.text, 0x1C));
        }
        let x = self.draw_icon(p, r, f);
        let forget = RectF { x: r.x + r.w - FORGET_W - 4.0, w: FORGET_W, ..r };
        p.icon(GLYPH_FORGET, forget, 9.0, theme.subtext);
        let st = TextStyle { size: 13.0, color: theme.text, ..TextStyle::default() };
        let name = if here && self.failed { tr("Couldn't be opened") } else { f.shown_name() };
        p.text(name, RectF { x, w: forget.x - x - 4.0, ..r }, &st);
        hits.push(HitRegion { rect: r, action: Action::Search(SearchAction::Open(i)), drag: false });
        hits.push(HitRegion { rect: forget, action: Action::Search(SearchAction::Forget(i)), drag: false });
    }

    /// Draws a row's icon; where its name starts.
    fn draw_icon(&self, p: &mut Painter, r: RectF, f: &Found) -> f32 {
        let icon = RectF { x: r.x + 9.0, y: r.y + (r.h - ICON) / 2.0, w: ICON, h: ICON };
        let color = p.theme.subtext;
        match icon_of(&f.target).and_then(|of| self.icons.get(&of)) {
            Some(bmp) => p.scaled_image(bmp, icon),
            None => p.icon(glyph_of(&f.target), icon, 14.0, color),
        }
        icon.x + ICON + 10.0
    }

    fn draw_hint(&self, p: &mut Painter, r: RectF) {
        let theme = p.theme.clone();
        let st = TextStyle { size: 12.5, color: theme.subtext, align: Align::Center, ..TextStyle::default() };
        let y = r.y + r.h / 2.0 - 22.0;
        p.text(tr("Apps, Windows settings and your files, by name"), RectF { y, h: 20.0, ..r }, &st);
        let keys = if self.no_files { tr("Windows' search isn't running, so files are left out") } else { tr("Enter opens  ·  Ctrl+Enter shows the folder  ·  Esc closes") };
        p.text(keys, RectF { y: y + 22.0, h: 20.0, ..r }, &TextStyle { size: 11.5, ..st });
    }
}

impl Panel for SearchPanel {
    fn id(&self) -> PanelId {
        PanelId::Search
    }

    fn on_open(&mut self, ctx: &mut Ctx) {
        let shell = self.shell.get_or_insert_with(|| Shell::start(ctx.tx.clone()));
        // Apps may have been installed since; the old list serves meanwhile.
        shell.apps();
        self.index.get_or_insert_with(|| Files::start(ctx.tx.clone())).opened();
        if !self.recent.is_loaded() {
            self.recent = Recent::load(data_dir().join("search.json"));
        }
        self.refresh();
    }

    fn on_close(&mut self, _ctx: &mut Ctx) {
        self.field.release();
        self.field.text.clear();
        self.files.clear();
        self.found.clear();
        self.selected = 0;
        self.scroll = 0.0;
        self.seen = 0;
        if let Some(i) = &self.index {
            i.closed();
        }
        // Answers still on their way are for a search that is over.
        self.asked += 1;
    }

    fn draw(&mut self, p: &mut Painter, area: RectF, hits: &mut Vec<HitRegion>) {
        let theme = p.theme.clone();
        let bar = RectF { h: FIELD_H, ..area };
        p.round_rect(bar, FIELD_H / 2.0, faint(theme.text, if self.field.active() { 0x20 } else { 0x14 }));
        p.icon(GLYPH_SEARCH, RectF { x: bar.x + 8.0, w: 28.0, ..bar }, 14.0, theme.subtext);
        self.field.draw(p, RectF { x: bar.x + 40.0, w: bar.w - 56.0, ..bar }, tr("Search"), 14.0);
        hits.push(HitRegion { rect: bar, action: Action::Search(SearchAction::Focus), drag: false });
        let list = RectF { y: area.y + FIELD_H + FIELD_GAP, h: area.h - FIELD_H - FIELD_GAP, ..area };
        if self.shows_recent() && !self.found.is_empty() {
            self.rows = recent_fit(list.h - RECENT_HEAD).0;
            self.draw_recent(p, list, hits);
            return;
        }
        self.rows = ((list.h / ROW_H).floor() as usize).max(1);
        if self.found.is_empty() {
            self.draw_hint(p, list);
            return;
        }
        let content = self.found.len() as f32 * ROW_H;
        self.room = list.h;
        if self.seen != self.selected {
            self.scroll = scroll_to_show(self.scroll, self.selected, list.h);
            self.seen = self.selected;
        }
        self.scroll = self.scroll.clamp(0.0, (content - list.h).max(0.0));
        crate::ui::scroll::report(list, self.scroll, content, false, WHEEL_STEP);
        let first = (self.scroll / ROW_H) as usize;
        let into = self.scroll - first as f32 * ROW_H;
        self.want_icons(first, self.rows + 2);
        // A row half scrolled out is drawn and clicked only where it shows.
        p.push_clip(list);
        for (k, i) in (first..self.found.len()).take(self.rows + 2).enumerate() {
            let at = RectF { y: list.y + k as f32 * ROW_H - into, h: ROW_H, ..list };
            let before = hits.len();
            self.draw_row(p, at, i, hits);
            for h in &mut hits[before..] {
                let (top, bottom) = (h.rect.y.max(list.y), (h.rect.y + h.rect.h).min(list.y + list.h));
                h.rect = RectF { y: top, h: (bottom - top).max(0.0), ..h.rect };
            }
        }
        p.pop_clip();
    }

    fn on_action(&mut self, a: &Action, ctx: &mut Ctx) -> bool {
        let Action::Search(a) = a else { return false };
        match a {
            SearchAction::Focus => self.field.focus(ctx.hwnd),
            SearchAction::Open(i) => self.run(*i, false, ctx),
            SearchAction::Show(i) => self.run(*i, true, ctx),
            SearchAction::Forget(i) => {
                if let Some(f) = self.found.get(*i) {
                    self.recent.forget(&f.target);
                    self.refresh();
                }
            }
            SearchAction::ForgetAll => {
                self.recent.clear();
                self.refresh();
            }
        }
        true
    }

    fn on_char(&mut self, c: char, ctx: &mut Ctx) -> bool {
        match c {
            '\r' => self.enter(false, ctx),
            // Ctrl+Enter.
            '\n' => self.enter(true, ctx),
            '\u{1b}' if self.field.text.is_empty() => ctx.tx.send(AppEvent::CloseIsland),
            _ => {
                let (before, chosen) = (self.field.text.clone(), self.field.all_selected());
                self.field.type_char(c);
                if self.field.text == before {
                    // Ctrl+A only marks the text: a redraw, no new search.
                    return self.field.all_selected() != chosen;
                }
                self.look();
            }
        }
        true
    }

    fn on_key(&mut self, key: VIRTUAL_KEY, _ctx: &mut Ctx) -> bool {
        let to = if self.shows_recent() { moved_across(self.selected, key, self.rows, self.found.len()) } else { moved(self.selected, key, self.rows, self.found.len()) };
        let Some(to) = to else { return false };
        self.selected = to;
        (self.web_meant, self.failed) = (true, false);
        true
    }

    fn smooth_wheel(&self) -> bool {
        true
    }

    /// The list glides, and the selection stays among the rows on view.
    fn set_scroll(&mut self, offset: f32) {
        self.scroll = offset;
        if self.found.is_empty() {
            return;
        }
        let (first, last) = whole_rows(offset, self.room);
        let to = self.selected.clamp(first, last.min(self.found.len() - 1));
        if to != self.selected {
            self.selected = to;
            (self.web_meant, self.failed) = (true, false);
        }
        self.seen = self.selected;
    }

    fn on_wheel(&mut self, delta: i32) -> bool {
        // Without animations the wheel moves the selection, a row a notch.
        let key = if delta > 0 { VK_UP } else { VK_DOWN };
        let to = moved(self.selected, key, self.rows, self.found.len());
        let changed = to.is_some_and(|t| t != self.selected);
        self.selected = to.unwrap_or(self.selected);
        if changed {
            (self.web_meant, self.failed) = (true, false);
        }
        changed
    }

    fn holds_open(&self) -> bool {
        self.field.has_keyboard()
    }

    fn on_event(&mut self, e: &AppEvent, ctx: &mut Ctx) -> bool {
        let AppEvent::Search(news) = e else { return false };
        match news {
            News::Apps(list) => {
                self.apps = list.clone();
                self.refresh();
            }
            News::Files { asked, paths } => {
                if *asked != self.asked {
                    return false;
                }
                self.no_files = paths.is_none();
                self.files = paths.clone().unwrap_or_default();
                self.refresh();
            }
            News::Icon { of, size, pixels } => match upload_pbgra(ctx.dev, size.0, size.1, pixels) {
                Ok(bmp) => {
                    self.icons.insert(of.clone(), bmp);
                }
                Err(e) => log::debug(&format!("search icon failed: {e}")),
            },
        }
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn recent_fits_five_rows_at_the_default_height_and_fills_the_list() {
        // The island's default open height (260) less the tabs, margins,
        // search field and the "Recent" line.
        let room = 260.0 - 40.0 - 6.0 - 16.0 - FIELD_H - FIELD_GAP - RECENT_HEAD;
        let (rows, h) = recent_fit(room);
        assert_eq!(rows, 5);
        assert!((rows as f32 * h - room).abs() < 0.01, "no gap under the last row");
        assert_eq!(recent_fit(10.0).0, 1, "always one row");
    }

    #[test]
    fn the_selected_row_is_always_on_view() {
        // Rows are 30 high and the list shows 90 (three rows).
        assert_eq!(scroll_to_show(0.0, 0, 90.0), 0.0);
        assert_eq!(scroll_to_show(0.0, 2, 90.0), 0.0);
        assert_eq!(scroll_to_show(0.0, 5, 90.0), 90.0);
        assert_eq!(scroll_to_show(120.0, 1, 90.0), 30.0);
        assert_eq!(scroll_to_show(30.0, 2, 90.0), 30.0);
        assert_eq!(whole_rows(0.0, 90.0), (0, 2));
        assert_eq!(whole_rows(45.0, 90.0), (2, 3));
    }

    #[test]
    fn keys_move_the_selection_and_stop_at_the_ends() {
        assert_eq!(moved(0, VK_DOWN, 5, 3), Some(1));
        assert_eq!(moved(2, VK_DOWN, 5, 3), Some(2));
        assert_eq!(moved(0, VK_UP, 5, 3), Some(0));
        assert_eq!(moved(1, VK_NEXT, 5, 12), Some(6));
        assert_eq!(moved(0, VK_DOWN, 5, 0), None);
        assert_eq!(moved(0, VIRTUAL_KEY(0x41), 5, 3), None);
    }

    #[test]
    fn left_and_right_go_to_the_other_column_if_there_is_a_row() {
        assert_eq!(moved_across(1, VK_RIGHT, 5, 10), Some(6));
        assert_eq!(moved_across(6, VK_LEFT, 5, 10), Some(1));
        assert_eq!(moved_across(3, VK_RIGHT, 5, 7), Some(3));
        assert_eq!(moved_across(1, VK_LEFT, 5, 7), Some(1));
        assert_eq!(moved_across(4, VK_DOWN, 5, 7), Some(5));
    }

    fn opened(names: &[&str]) -> SearchPanel {
        let mut s = SearchPanel::new();
        for n in names.iter().rev() {
            s.recent.add(&Found { name: n.to_string(), detail: String::new(), target: Target::File(format!("D:\\{n}")) });
        }
        s.refresh();
        s
    }

    #[test]
    fn what_was_opened_shows_until_something_is_typed() {
        let mut s = opened(&["b.txt", "a.txt"]);
        assert_eq!(s.found.iter().map(|f| f.name.as_str()).collect::<Vec<_>>(), ["b.txt", "a.txt"]);
        s.field.text = "bluetooth".into();
        s.look();
        assert!(s.found.iter().all(|f| f.name != "b.txt"));
        s.field.text.clear();
        s.look();
        assert_eq!(s.found.len(), 2);
    }

    /// Run with NP_SHOTS set to look at it.
    #[test]
    fn ten_fit_and_each_can_be_opened_or_taken_off() {
        let names = ["Holiday plan.docx", "A file with quite a long name that has to be cut somewhere.pdf", "Budget.xlsx", "Photos", "Song.mp3", "Notes.txt", "Invoice.pdf", "Report.docx", "Slides.pptx", "Plan.png"];
        let mut s = opened(&names);
        let mut hits = Vec::new();
        crate::ui::painter::shot::take("search-recent", 528, 198, |p| s.draw(p, RectF { x: 0.0, y: 0.0, w: 528.0, h: 198.0 }, &mut hits));
        let has = |a: SearchAction| hits.iter().any(|h| matches!(&h.action, Action::Search(b) if *b == a));
        assert!(has(SearchAction::Open(9)) && has(SearchAction::Forget(9)) && has(SearchAction::ForgetAll));
        assert!(hits.iter().all(|h| h.rect.y + h.rect.h <= 198.0));
    }

    #[test]
    fn the_web_row_is_only_meant_when_gone_to() {
        let mut s = SearchPanel::new();
        s.field.text = "my salary".into();
        s.look();
        assert!(s.found.len() == 1 && s.waits_for_word());
        s.web_meant = true;
        assert!(!s.waits_for_word());
        // Typing on takes it back; a file needs no second word.
        s.look();
        assert!(s.waits_for_word());
        s.files = vec!["D:\\my salary.xlsx".into()];
        s.refresh();
        assert!(!s.waits_for_word());
    }

    #[test]
    fn typing_finds_at_once_and_late_answers_are_dropped() {
        let mut s = SearchPanel::new();
        s.apps = vec![AppItem { name: "Notepad".into(), id: "n".into() }];
        s.field.text = "note".into();
        s.look();
        assert_eq!(s.found[0].name, "Notepad");
        s.files = vec!["D:\\notes.txt".into(), "D:\\other.txt".into()];
        s.look();
        assert_eq!(s.files, ["D:\\notes.txt"]);
        assert_eq!(s.asked, 2);
    }

    #[test]
    fn running_window_matches_by_aumid_or_exe_in_z_order() {
        let wins = vec![
            tasks::TaskWindow { hwnd: 10, title: "Top".into(), aumid: Some("App.One".into()), exe: r"C:\Apps\one.exe".into() },
            tasks::TaskWindow { hwnd: 20, title: "Older".into(), aumid: Some("App.One".into()), exe: r"C:\Apps\one.exe".into() },
            tasks::TaskWindow { hwnd: 30, title: "WeChat".into(), aumid: Some("WeChat.Runtime".into()), exe: r"C:\Program Files\Tencent\WeChat\WeChat.exe".into() },
            tasks::TaskWindow { hwnd: 40, title: "Edge".into(), aumid: Some("MSEdge".into()), exe: r"C:\Program Files\Edge\msedge.exe".into() },
            tasks::TaskWindow { hwnd: 50, title: "YouTube".into(), aumid: Some("MSEdge._crx_youtube".into()), exe: r"C:\Program Files\Edge\msedge.exe".into() },
            tasks::TaskWindow { hwnd: 60, title: "Host".into(), aumid: None, exe: r"C:\Windows\System32\python.exe".into() },
        ];
        let by_id = tasks::PinKeys { aumid: Some("app.one".into()), exe: None };
        assert_eq!(find_running_window(&wins, &by_id, ""), Some(10));
        let by_exe = tasks::PinKeys { aumid: Some("WeChat.Shortcut".into()), exe: Some(r"C:\Program Files\Tencent\WeChat\WeChat.exe".into()) };
        assert_eq!(find_running_window(&wins, &by_exe, ""), Some(30));
        let by_fname = tasks::PinKeys { aumid: Some("WeChat.Shortcut".into()), exe: Some(r"C:\Other\WeChat.exe".into()) };
        assert_eq!(find_running_window(&wins, &by_fname, ""), Some(30));
        let pwa = tasks::PinKeys { aumid: Some("MSEdge._crx_other".into()), exe: Some(r"C:\Program Files\Edge\msedge.exe".into()) };
        assert_eq!(find_running_window(&wins, &pwa, "Other"), None);
        let pwa_hit = tasks::PinKeys { aumid: Some("MSEdge._crx_youtube".into()), exe: Some(r"C:\Program Files\Edge\msedge.exe".into()) };
        assert_eq!(find_running_window(&wins, &pwa_hit, "YouTube"), Some(50));
        let generic = tasks::PinKeys { aumid: Some("Other.Python".into()), exe: Some(r"D:\Tools\python.exe".into()) };
        assert_eq!(find_running_window(&wins, &generic, "Tool"), None);
        let short_name = tasks::PinKeys { aumid: Some("Custom.App".into()), exe: None };
        assert_eq!(find_running_window(&wins, &short_name, "App"), None);
        let exact_title = tasks::PinKeys { aumid: Some("Custom.WeChat".into()), exe: None };
        assert_eq!(find_running_window(&wins, &exact_title, "WeChat"), Some(30));
    }

    #[test]
    #[ignore = "a picture for the README"]
    fn picture_search() {
        let mut s = opened(&["Holiday plan.docx", "Budget.xlsx", "Photos", "Evening.mp3", "Notes.txt", "Invoice.pdf", "Report.docx", "Slides.pptx"]);
        crate::ui::painter::shot::tab(PanelId::Search, |p, area, hits| s.draw(p, area, hits));
    }
}
