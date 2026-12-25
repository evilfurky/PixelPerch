//! The task manager panel: machine totals with sparklines, the top apps,
//! and End task (polite close first, force only when offered).

use std::collections::{HashMap, VecDeque};

use windows::Win32::Graphics::Direct2D::ID2D1Bitmap1;
use windows::Win32::System::SystemInformation::GetTickCount64;

use super::calc::{AppRow, ProcId};
use super::endtask::{self, EndEvent, EndState, FORCE_AFTER_MS, end_step};
use super::sampler::{Sampler, SystemSample};
use crate::config::{Rgba, SortBy};
use crate::events::AppEvent;
use crate::layout::RectF;
use crate::panels::{Ctx, Panel, PanelId};
use crate::render::image::exe_icon;
use crate::ui::field::Field;
use crate::ui::hit::{Action, HitRegion};
use crate::ui::painter::{Align, Painter, TextStyle};
use crate::i18n::tr;

#[derive(Clone, Debug, PartialEq)]
pub enum TaskAction {
    SortBy(SortBy),
    End(String),
    ConfirmEnd,
    ForceEnd,
    Cancel,
    OpenTaskManager,
    /// The search box was clicked.
    Find,
}

pub const MIB: u64 = 1024 * 1024;
const HISTORY: usize = 60;
const TILE_H: f32 = 58.0;
const GAP: f32 = 6.0;
const LIST_HEAD_H: f32 = 18.0;
const ROW_H: f32 = 21.0;
const ICON: f32 = 16.0;
/// Rates below this scale as if they were this (keeps idle sparklines flat).
const RATE_FLOOR: f32 = 256.0 * 1024.0;

const C_MEM: Rgba = Rgba(0xB3, 0x8C, 0xFF, 0xFF);
const C_GPU: Rgba = Rgba(0x5C, 0xE0, 0x8A, 0xFF);
const C_NPU: Rgba = Rgba(0x4D, 0xD0, 0xC3, 0xFF);
const C_DISK: Rgba = Rgba(0xFF, 0xB8, 0x4D, 0xFF);
const C_NET: Rgba = Rgba(0x4D, 0xA6, 0xFF, 0xFF);
const C_HOT: Rgba = Rgba(0xFF, 0xB8, 0x4D, 0xFF);
const C_DANGER: Rgba = Rgba(0xFF, 0x45, 0x3A, 0xFF);
const TILE_VALUE: f32 = 12.0;
const GLYPH_CLOSE: char = '\u{E711}';
const GLYPH_OPEN: char = '\u{E8A7}';
const GLYPH_APP: char = '\u{ECAA}';
const GLYPH_FIND: char = '\u{E721}';
/// The search box in the list's head (DIP).
const FIND_W: f32 = 170.0;

pub fn fmt_mem(bytes: u64) -> String {
    if bytes < 1024 * MIB {
        format!("{} MB", bytes / MIB)
    } else {
        format!("{:.1} GB", bytes as f64 / (1024 * MIB) as f64)
    }
}

pub fn fmt_rate(bps: u64) -> String {
    if bps < MIB {
        format!("{} KB/s", bps / 1024)
    } else if bps < 1024 * MIB {
        format!("{:.1} MB/s", bps as f64 / MIB as f64)
    } else {
        format!("{:.1} GB/s", bps as f64 / (1024 * MIB) as f64)
    }
}

/// The last 60 readings of one metric, for a sparkline.
#[derive(Default)]
pub struct History(VecDeque<f32>);

impl History {
    /// Adds a reading. The first one fills the whole history, so the graph
    /// spans its tile from the moment the panel opens.
    pub fn push(&mut self, v: f32) {
        if self.0.is_empty() {
            self.0.extend(std::iter::repeat_n(v, HISTORY - 1));
        }
        if self.0.len() == HISTORY {
            self.0.pop_front();
        }
        self.0.push_back(v);
    }

    /// Points in 0..=1, scaled to the larger of the peak and `floor`.
    pub fn points(&self, floor: f32) -> Vec<f32> {
        let peak = self.0.iter().copied().fold(floor, f32::max);
        self.0.iter().map(|v| v / peak).collect()
    }
}

/// A notch of the wheel: two rows.
const WHEEL_STEP: f32 = ROW_H * 2.0;

/// The first row to draw and how far into it the list is scrolled, for a
/// scroll of `scroll` DIP (kept between 0 and the end, which is returned too).
pub fn rows_from(scroll: f32, total: usize, visible: usize) -> (usize, f32, f32) {
    let end = (total.saturating_sub(visible)) as f32 * ROW_H;
    let scroll = scroll.clamp(0.0, end);
    let first = (scroll / ROW_H) as usize;
    (first, scroll - first as f32 * ROW_H, scroll)
}

pub fn rows_that_fit(height: f32, cap: usize) -> usize {
    ((height / ROW_H).floor().max(0.0) as usize).min(cap)
}

fn now_ms() -> u64 {
    unsafe { GetTickCount64() }
}

#[derive(Default)]
struct Histories {
    cpu: History,
    mem: History,
    gpu: History,
    npu: History,
    disk: History,
    net: History,
}

impl Histories {
    /// One step on every graph, for a timed reading only.
    fn record(&mut self, s: &SystemSample) {
        if !s.reading {
            return;
        }
        self.cpu.push(s.cpu);
        let mem = if s.mem_total > 0 { s.mem_used as f32 * 100.0 / s.mem_total as f32 } else { 0.0 };
        self.mem.push(mem);
        self.gpu.push(s.gpu.unwrap_or(0.0));
        self.npu.push(s.npu.unwrap_or(0.0));
        self.disk.push(s.disk_bps as f32);
        self.net.push(s.net_bps as f32);
    }
}

pub struct TaskPanel {
    sampler: Option<Sampler>,
    sample: Option<SystemSample>,
    hist: Histories,
    sort: Option<SortBy>,
    icons: HashMap<String, Option<ID2D1Bitmap1>>,
    end: EndState,
    end_procs: Vec<ProcId>,
    /// How far the list is scrolled (DIP): the wheel scrolls it when it is
    /// longer than the island.
    scroll: f32,
    /// Typed to find an app among all of them, not only the top ones (#22).
    find: Field,
}

impl TaskPanel {
    pub fn new() -> TaskPanel {
        TaskPanel {
            sampler: None,
            sample: None,
            hist: Histories::default(),
            sort: None,
            icons: HashMap::new(),
            end: EndState::Idle,
            end_procs: Vec::new(),
            scroll: 0.0,
            find: Field::default(),
        }
    }

    fn take_sample(&mut self, s: &SystemSample, ctx: &Ctx) {
        self.hist.record(s);
        for path in s.apps.iter().filter_map(|r| r.exe_path.as_ref()) {
            if !self.icons.contains_key(path) {
                self.icons.insert(path.clone(), exe_icon(ctx.dev, path).ok());
            }
        }
        self.sample = Some(s.clone());
        self.advance_end();
    }

    /// Moves End task along once per sample: finished, or time to offer force.
    fn advance_end(&mut self) {
        let ev = match &self.end {
            EndState::Closing { .. } | EndState::OfferForce { .. } if !endtask::any_alive(&self.end_procs) => {
                EndEvent::AllExited
            }
            _ => EndEvent::Tick,
        };
        self.end = end_step(&self.end, ev, now_ms());
    }

    fn row(&self, key: &str) -> Option<&AppRow> {
        self.sample.as_ref()?.apps.iter().find(|r| r.key == key)
    }

    fn act(&mut self, a: &TaskAction) {
        let now = now_ms();
        match a {
            TaskAction::SortBy(s) => {
                self.sort = Some(*s);
                if let Some(smp) = &self.sampler {
                    smp.set_sort(*s);
                }
            }
            TaskAction::End(key) => {
                self.end_procs = self.row(key).map(|r| r.procs.clone()).unwrap_or_default();
                self.end = end_step(&self.end, EndEvent::Request(key.clone()), now);
            }
            TaskAction::ConfirmEnd => {
                self.end = end_step(&self.end, EndEvent::Confirm, now);
                if endtask::polite_close(&self.end_procs) == 0 {
                    // No window to ask: offer Force end straight away.
                    self.end = end_step(&self.end, EndEvent::Tick, now + FORCE_AFTER_MS);
                }
            }
            TaskAction::ForceEnd => {
                endtask::force_end(&self.end_procs);
                self.end = end_step(&self.end, EndEvent::Force, now);
            }
            TaskAction::Cancel => self.end = end_step(&self.end, EndEvent::Cancel, now),
            TaskAction::OpenTaskManager => endtask::open_task_manager(),
            TaskAction::Find => {}
        }
    }

    /// The search changed: the sampler looks again.
    fn search(&mut self) {
        self.scroll = 0.0;
        if let Some(s) = &self.sampler {
            s.find(&self.find.text);
        }
    }
}

struct Tile<'a> {
    label: &'a str,
    value: String,
    points: Vec<f32>,
    color: Rgba,
}

fn faint(c: Rgba, a: u8) -> Rgba {
    Rgba(c.0, c.1, c.2, a)
}

/// The text size for a value `w` wide at `TILE_VALUE`, to fit into `room`.
fn value_size(w: f32, room: f32) -> f32 {
    if w <= room { TILE_VALUE } else { TILE_VALUE * room / w }
}

fn draw_tile(p: &mut Painter, r: RectF, t: &Tile) {
    let theme = p.theme.clone();
    p.round_rect(r, 10.0, faint(theme.text, 0x12));
    let line = RectF { x: r.x + 9.0, y: r.y + 4.0, w: r.w - 18.0, h: 16.0 };
    let label = TextStyle { size: 10.0, weight: 600, color: theme.subtext, ..TextStyle::default() };
    p.text(t.label, line, &label);
    let value = TextStyle { size: TILE_VALUE, weight: 600, color: theme.text, align: Align::Right, ..TextStyle::default() };
    let room = line.w - p.text_width(t.label, &label) - 5.0;
    let size = value_size(p.text_width(&t.value, &value), room);
    p.text(&t.value, line, &TextStyle { size, ..value });
    let spark = RectF { x: r.x + 7.0, y: r.y + 24.0, w: r.w - 14.0, h: r.h - 29.0 };
    p.area_chart(&t.points, HISTORY, spark, t.color);
}

impl TaskPanel {
    fn tiles(&self, s: &SystemSample, accent: Rgba) -> Vec<Tile<'static>> {
        let h = &self.hist;
        let gpu = match (s.gpu, s.gpu_temp_c) {
            (Some(g), Some(t)) => format!("{g:.0}% {t}°"),
            (Some(g), None) => format!("{g:.0}%"),
            (None, _) => "—".into(),
        };
        let mem_pct = if s.mem_total > 0 { s.mem_used * 100 / s.mem_total } else { 0 };
        let mut tiles = vec![
            Tile { label: tr("CPU"), value: format!("{:.0}%", s.cpu), points: h.cpu.points(100.0), color: accent },
            Tile { label: tr("RAM"), value: format!("{mem_pct}%"), points: h.mem.points(100.0), color: C_MEM },
            Tile { label: tr("GPU"), value: gpu, points: h.gpu.points(100.0), color: C_GPU },
        ];
        if s.npu.is_some() {
            tiles.push(Tile { label: tr("NPU"), value: format!("{:.0}%", s.npu.unwrap_or(0.0)), points: h.npu.points(100.0), color: C_NPU });
        }
        tiles.push(Tile { label: tr("DISK"), value: fmt_rate(s.disk_bps), points: h.disk.points(RATE_FLOOR), color: C_DISK });
        tiles.push(Tile { label: tr("NET"), value: fmt_rate(s.net_bps), points: h.net.points(RATE_FLOOR), color: C_NET });
        tiles
    }

    fn draw_list_head(&self, p: &mut Painter, r: RectF, hits: &mut Vec<HitRegion>) {
        let theme = p.theme.clone();
        let find = RectF { w: FIND_W, ..r };
        let shade = if self.find.active() { 0x2A } else { 0x14 };
        p.round_rect(find, r.h / 2.0, faint(theme.text, shade));
        p.icon(GLYPH_FIND, RectF { x: find.x + 4.0, w: 14.0, ..find }, 9.0, theme.subtext);
        self.find.draw(p, RectF { x: find.x + 20.0, w: find.w - 26.0, ..find }, tr("Find an app"), 11.0);
        hits.push(HitRegion { rect: find, action: Action::Task(TaskAction::Find), drag: false });
        let open = RectF { x: r.x + r.w - 24.0, y: r.y, w: 24.0, h: r.h };
        p.icon(GLYPH_OPEN, open, 12.0, theme.subtext);
        hits.push(HitRegion { rect: open, action: Action::Task(TaskAction::OpenTaskManager), drag: false });
        let sort = self.sort.unwrap_or_default();
        let mut x = open.x - 6.0;
        for (label, by, least) in [(tr("Memory"), SortBy::Memory, 56.0), (tr("CPU"), SortBy::Cpu, 40.0)] {
            let pill_st = TextStyle { size: 10.5, weight: 600, ..TextStyle::default() };
            let w = (p.text_width(label, &pill_st).ceil() + 16.0).max(least);
            x -= w;
            let pill = RectF { x, y: r.y, w, h: r.h };
            let on = sort == by;
            if on {
                p.round_rect(pill, r.h / 2.0, faint(theme.accent, 0x33));
            }
            let c = if on { theme.accent } else { theme.subtext };
            let st = TextStyle { size: 10.5, weight: 600, color: c, align: Align::Center, ..TextStyle::default() };
            p.text(label, pill, &st);
            hits.push(HitRegion { rect: pill, action: Action::Task(TaskAction::SortBy(by)), drag: false });
            x -= 4.0;
        }
    }

    fn draw_row(&self, p: &mut Painter, r: RectF, row: &AppRow, hits: &mut Vec<HitRegion>) {
        let theme = p.theme.clone();
        let ending = endtask::target(&self.end) == Some(row.key.as_str());
        if ending {
            p.round_rect(r, 7.0, faint(C_DANGER, 0x26));
        }
        let icon = RectF { x: r.x + 4.0, y: r.y + (r.h - ICON) / 2.0, w: ICON, h: ICON };
        match row.exe_path.as_ref().and_then(|p| self.icons.get(p)).and_then(Option::as_ref) {
            Some(bmp) => p.image(bmp, icon, 3.0),
            None => p.icon(GLYPH_APP, icon, 12.0, theme.subtext),
        }
        let right = r.x + r.w;
        let name = RectF { x: r.x + 28.0, y: r.y, w: r.w - 28.0 - 150.0, h: r.h };
        let st = TextStyle { size: 12.5, color: theme.text, ..TextStyle::default() };
        p.text(&row.display, name, &st);
        if ending {
            self.draw_end_controls(p, RectF { x: right - 146.0, w: 146.0, ..r }, hits);
            return;
        }
        let cpu_c = if row.cpu >= 50.0 { C_HOT } else { theme.text };
        let num = TextStyle { size: 12.0, color: cpu_c, align: Align::Right, ..TextStyle::default() };
        p.text(&format!("{:.1}%", row.cpu), RectF { x: right - 150.0, w: 46.0, ..r }, &num);
        let mem = TextStyle { color: theme.subtext, ..num };
        p.text(&fmt_mem(row.mem), RectF { x: right - 102.0, w: 62.0, ..r }, &mem);
        let end = RectF { x: right - 34.0, y: r.y + 1.0, w: 30.0, h: r.h - 2.0 };
        if row.admin {
            let st = TextStyle { size: 9.5, weight: 600, color: theme.subtext, align: Align::Center, ..TextStyle::default() };
            p.text(tr("admin"), end, &st);
        } else if !row.protected {
            p.round_rect(end, 7.0, faint(theme.text, 0x10));
            p.icon(GLYPH_CLOSE, end, 9.0, theme.subtext);
            hits.push(HitRegion { rect: end, action: Action::Task(TaskAction::End(row.key.clone())), drag: false });
        }
    }

    /// Confirm / Closing… / Force end, and Cancel, right-aligned in `r`.
    fn draw_end_controls(&self, p: &mut Painter, r: RectF, hits: &mut Vec<HitRegion>) {
        let theme = p.theme.clone();
        // Each pill fits its words, and is never narrower than in English.
        let pill_st = TextStyle { size: 11.0, weight: 600, ..TextStyle::default() };
        let fit = |p: &Painter, label: &str, least: f32| (p.text_width(label, &pill_st).ceil() + 20.0).max(least);
        let cancel_w = fit(p, tr("Cancel"), 54.0);
        let cancel = RectF { x: r.x + r.w - cancel_w, y: r.y + 1.0, w: cancel_w, h: r.h - 2.0 };
        let pill = |p: &mut Painter, rect: RectF, label: &str, bg: Rgba, fg: Rgba| {
            p.round_rect(rect, rect.h / 2.0, bg);
            let st = TextStyle { size: 11.0, weight: 600, color: fg, align: Align::Center, ..TextStyle::default() };
            p.text(label, rect, &st);
        };
        pill(p, cancel, tr("Cancel"), faint(theme.text, 0x1A), theme.text);
        hits.push(HitRegion { rect: cancel, action: Action::Task(TaskAction::Cancel), drag: false });
        let main = |w: f32| RectF { x: cancel.x - 6.0 - w, w, ..cancel };
        match &self.end {
            EndState::Confirm { .. } => {
                let b = main(fit(p, tr("End"), 48.0));
                pill(p, b, tr("End"), C_DANGER, Rgba(0xFF, 0xFF, 0xFF, 0xFF));
                hits.push(HitRegion { rect: b, action: Action::Task(TaskAction::ConfirmEnd), drag: false });
            }
            EndState::OfferForce { .. } => {
                let b = main(fit(p, tr("Force end"), 78.0));
                pill(p, b, tr("Force end"), C_DANGER, Rgba(0xFF, 0xFF, 0xFF, 0xFF));
                hits.push(HitRegion { rect: b, action: Action::Task(TaskAction::ForceEnd), drag: false });
            }
            _ => {
                let st = TextStyle { size: 11.0, color: theme.subtext, align: Align::Right, ..TextStyle::default() };
                p.text(tr("Closing…"), main(78.0), &st);
            }
        }
    }
}

impl Panel for TaskPanel {
    fn id(&self) -> PanelId {
        PanelId::TaskMgr
    }

    fn on_open(&mut self, ctx: &mut Ctx) {
        let cfg = &ctx.cfg.taskmgr;
        let sort = *self.sort.get_or_insert(cfg.sort);
        if self.sampler.is_none() {
            self.sampler = Some(Sampler::start(ctx.tx.clone(), cfg.rows.max(1), sort));
        }
    }

    fn on_close(&mut self, _ctx: &mut Ctx) {
        self.find.release();
        self.find.text.clear();
        if let Some(s) = self.sampler.take() {
            s.stop();
        }
        if !matches!(self.end, EndState::Closing { .. }) {
            self.end = EndState::Idle;
        }
    }

    fn draw(&mut self, p: &mut Painter, area: RectF, hits: &mut Vec<HitRegion>) {
        let theme = p.theme.clone();
        let Some(s) = self.sample.clone() else {
            let st = TextStyle { size: 13.0, color: theme.subtext, align: Align::Center, ..TextStyle::default() };
            p.text(tr("Measuring…"), area, &st);
            return;
        };
        let tiles = self.tiles(&s, theme.accent);
        let tw = (area.w - GAP * (tiles.len() - 1) as f32) / tiles.len() as f32;
        for (i, t) in tiles.iter().enumerate() {
            let r = RectF { x: area.x + i as f32 * (tw + GAP), y: area.y, w: tw, h: TILE_H };
            draw_tile(p, r, t);
        }
        let head = RectF { x: area.x, y: area.y + TILE_H + GAP, w: area.w, h: LIST_HEAD_H };
        self.draw_list_head(p, head, hits);
        let top = head.y + LIST_HEAD_H + 2.0;
        if s.apps.is_empty() && !self.find.text.trim().is_empty() {
            let st = TextStyle { size: 12.0, color: theme.subtext, align: Align::Center, ..TextStyle::default() };
            p.text(tr("No app matches"), RectF { y: top, h: ROW_H * 2.0, ..area }, &st);
        }
        let n = rows_that_fit(area.y + area.h - top, s.apps.len());
        let list = RectF { x: area.x - 4.0, y: top, w: area.w + 8.0, h: n as f32 * ROW_H };
        let (first, into, scroll) = rows_from(self.scroll, s.apps.len(), n);
        self.scroll = scroll;
        crate::ui::scroll::report(list, scroll, s.apps.len() as f32 * ROW_H, false, WHEEL_STEP);
        // A row that is half scrolled out is drawn and clicked only where it shows.
        p.push_clip(list);
        for (i, row) in s.apps.iter().skip(first).take(n + 1).enumerate() {
            let r = RectF { y: top + i as f32 * ROW_H - into, h: ROW_H, ..list };
            let before = hits.len();
            self.draw_row(p, r, row, hits);
            for h in &mut hits[before..] {
                let (top, bottom) = (h.rect.y.max(list.y), (h.rect.y + h.rect.h).min(list.y + list.h));
                h.rect = RectF { y: top, h: (bottom - top).max(0.0), ..h.rect };
            }
        }
        p.pop_clip();
    }

    fn on_action(&mut self, a: &Action, ctx: &mut Ctx) -> bool {
        match a {
            Action::Task(TaskAction::Find) => {
                self.find.focus(ctx.hwnd);
                true
            }
            Action::Task(t) => {
                self.act(t);
                true
            }
            _ => false,
        }
    }

    fn on_char(&mut self, c: char, _ctx: &mut Ctx) -> bool {
        if !self.find.active() {
            return false;
        }
        match c {
            // Esc empties the box, then lets go of it.
            '\u{1b}' if self.find.text.is_empty() => self.find.release(),
            '\u{1b}' => self.find.text.clear(),
            '\r' => {}
            c => self.find.type_char(c),
        }
        self.search();
        true
    }

    fn holds_open(&self) -> bool {
        self.find.has_keyboard()
    }

    fn smooth_wheel(&self) -> bool {
        true
    }

    fn set_scroll(&mut self, offset: f32) {
        self.scroll = offset;
    }

    fn on_wheel(&mut self, delta: i32) -> bool {
        // `draw` keeps it inside the list.
        self.scroll = (self.scroll - delta as f32 / 120.0 * WHEEL_STEP).max(0.0);
        true
    }

    fn on_event(&mut self, e: &AppEvent, ctx: &mut Ctx) -> bool {
        match e {
            AppEvent::TaskSample(s) if self.sampler.is_some() => {
                self.take_sample(s, ctx);
                true
            }
            _ => false,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn memory_reads_like_task_manager() {
        assert_eq!(fmt_mem(0), "0 MB");
        assert_eq!(fmt_mem(350 * MIB), "350 MB");
        assert_eq!(fmt_mem(1536 * MIB), "1.5 GB");
    }

    #[test]
    fn rates_pick_a_unit() {
        assert_eq!(fmt_rate(0), "0 KB/s");
        assert_eq!(fmt_rate(500 * 1024), "500 KB/s");
        assert_eq!(fmt_rate(12 * MIB + MIB / 2), "12.5 MB/s");
    }

    #[test]
    fn a_long_value_gets_smaller_instead_of_running_into_its_label() {
        assert_eq!(value_size(40.0, 50.0), TILE_VALUE);
        assert_eq!(value_size(60.0, 50.0), TILE_VALUE * 50.0 / 60.0);
        assert_eq!(value_size(0.0, 50.0), TILE_VALUE);
    }

    #[test]
    fn history_keeps_sixty_points() {
        let mut h = History::default();
        for i in 0..70 {
            h.push(i as f32);
        }
        let pts = h.points(100.0);
        assert_eq!(pts.len(), 60);
        assert_eq!(pts[0], 0.10);
        assert_eq!(pts[59], 0.69);
    }

    #[test]
    fn rows_sent_again_for_a_search_never_move_the_graphs() {
        let mut h = Histories::default();
        let reading = |cpu: f32| SystemSample { cpu, reading: true, ..SystemSample::default() };
        h.record(&reading(10.0));
        h.record(&reading(20.0));
        // Typing in the search box: the same totals with other rows (#39).
        for _ in 0..5 {
            h.record(&SystemSample { cpu: 20.0, reading: false, ..SystemSample::default() });
        }
        let pts = h.cpu.points(100.0);
        assert_eq!(pts[58], 0.10, "the graph didn't step on");
        assert_eq!(pts[59], 0.20);
    }

    #[test]
    fn first_reading_fills_the_whole_graph() {
        let mut h = History::default();
        h.push(42.0);
        let pts = h.points(100.0);
        assert_eq!(pts.len(), 60);
        assert!(pts.iter().all(|&p| p == 0.42));
    }

    #[test]
    fn rate_history_scales_to_its_peak_with_a_floor() {
        let mut h = History::default();
        h.push(0.0);
        h.push(10.0);
        assert_eq!(h.points(100.0)[58..], [0.0, 0.1], "peak below the floor uses the floor");
        h.push(400.0);
        assert_eq!(h.points(100.0)[57..], [0.0, 0.025, 1.0]);
    }

    #[test]
    fn the_list_scrolls_by_the_pixel_and_stops_at_the_ends() {
        // 12 rows, room for 5: at most 7 rows of scrolling.
        assert_eq!(rows_from(0.0, 12, 5), (0, 0.0, 0.0));
        assert_eq!(rows_from(ROW_H * 2.5, 12, 5), (2, ROW_H * 0.5, ROW_H * 2.5));
        assert_eq!(rows_from(-30.0, 12, 5), (0, 0.0, 0.0));
        assert_eq!(rows_from(ROW_H * 99.0, 12, 5), (7, 0.0, ROW_H * 7.0));
        // A list that fits doesn't move.
        assert_eq!(rows_from(ROW_H * 3.0, 4, 5), (0, 0.0, 0.0));
    }

    #[test]
    fn rows_fit_the_space_and_respect_the_cap() {
        assert_eq!(rows_that_fit(126.0, 8), 6);
        assert_eq!(rows_that_fit(126.0, 3), 3);
        assert_eq!(rows_that_fit(10.0, 8), 0);
    }

    #[test]
    #[ignore = "a picture for the README"]
    fn picture_tasks() {
        use crate::ui::painter::shot;
        let row = |i: u32, name: &str, cpu, mem: u64| AppRow {
            key: name.to_lowercase(),
            display: name.into(),
            exe_path: Some(name.into()),
            procs: vec![ProcId { pid: i, create_time: 0 }],
            cpu,
            mem: mem * MIB,
            protected: false,
            admin: false,
        };
        let apps = vec![row(1, "Browser", 6.2, 1240), row(2, "Photo editor", 3.8, 910), row(3, "Music", 0.9, 310), row(4, "Mail", 0.4, 220), row(5, "Notes", 0.1, 84)];
        let mut t = TaskPanel::new();
        for i in 0..60 {
            let w = |k: f32, base: f32, swing: f32| base + swing * ((i as f32 * k).sin() + (i as f32 * k * 2.3).sin());
            t.hist.cpu.push(w(0.31, 22.0, 8.0));
            t.hist.mem.push(w(0.05, 46.0, 1.5));
            t.hist.gpu.push(w(0.22, 18.0, 7.0));
            t.hist.disk.push(w(0.9, 3.0e6, 1.4e6));
            t.hist.net.push(w(0.6, 2.0e6, 0.9e6));
        }
        t.sample = Some(SystemSample { cpu: 23.0, mem_used: 7500 * MIB, mem_total: 16384 * MIB, gpu: Some(17.0), gpu_temp_c: Some(51), npu: None, disk_bps: 3 * MIB, net_bps: 2 * MIB, apps, reading: true });
        shot::tab(PanelId::TaskMgr, |p, area, hits| {
            for (name, glyph, c) in [
                ("Browser", '\u{E774}', Rgba(0x3B, 0x82, 0xF6, 0xFF)),
                ("Photo editor", '\u{E91B}', Rgba(0xA8, 0x55, 0xF7, 0xFF)),
                ("Music", '\u{E8D6}', Rgba(0xF9, 0x73, 0x55, 0xFF)),
                ("Mail", '\u{E715}', Rgba(0x0E, 0xA5, 0xA5, 0xFF)),
                ("Notes", '\u{E70B}', Rgba(0xEA, 0xB3, 0x08, 0xFF)),
            ] {
                t.icons.insert(name.into(), Some(shot::app_icon(p, 40, glyph, c)));
            }
            t.draw(p, area, hits);
        });
    }
}
