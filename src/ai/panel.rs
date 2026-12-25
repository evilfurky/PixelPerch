//! A tile for every assistant the user keeps (#27), with drag-to-reorder.

use std::collections::HashMap;
use std::time::Instant;

use super::{Face, Tile, reordered, tiles};
use crate::config::{Rgba, Theme};
use crate::controls::system;
use crate::events::AppEvent;
use crate::layout::RectF;
use crate::panels::{Ctx, Panel, PanelId};
use crate::ui::brand::Brands;
use crate::ui::hit::{Action, HitRegion};
use crate::ui::painter::{Align, Painter, TextStyle};

const COLUMNS: usize = 7;
const GAP: f32 = 6.0;
const RADIUS: f32 = 16.0;
const TILE_ALPHA: u8 = 0x12;
const LOGO: f32 = 30.0;
const LABEL_H: f32 = 16.0;
/// Between a logo and its name.
const SPACE: f32 = 10.0;

/// A website's tile and an app's until its icon is read.
const GLYPH_SITE: char = '\u{E774}';
const GLYPH_APP: char = '\u{E71D}';

/// Pointer travel (DIP) before a press turns into a reorder drag.
const DRAG_START_DIP: f32 = 6.0;
const SLOT_INSET: f32 = 2.0;
const OVERFLOW_DIP: f32 = 6.0;
const LIFT_GROW: f32 = 2.5;

/// Critically damped spring rates (1/s): framerate-independent.
const OMEGA_SLOT: f32 = 22.0;
const OMEGA_FOLLOW: f32 = 55.0;
const OMEGA_DROP: f32 = 24.0;
const OMEGA_LIFT: f32 = 26.0;
const MAX_DT: f32 = 0.05;
const REST_POS: f32 = 0.15;
const REST_VEL: f32 = 3.0;
const REST_LIFT: f32 = 0.005;
const REST_LIFT_VEL: f32 = 0.05;
const FRAME_MS: u32 = 16;

#[derive(Clone, Copy, Debug, Default)]
struct Spring {
    pos: f32,
    vel: f32,
}

impl Spring {
    fn at(pos: f32) -> Self {
        Self { pos, vel: 0.0 }
    }

    fn snap(&mut self, target: f32) {
        self.pos = target;
        self.vel = 0.0;
    }

    fn step(&mut self, target: f32, omega: f32, dt: f32, rest_dist: f32, rest_vel: f32) -> bool {
        let dt = dt.clamp(0.0, MAX_DT);
        let decay = (-omega * dt).exp();
        let from = self.pos - target;
        let carry = (self.vel + omega * from) * dt;
        self.pos = target + (from + carry) * decay;
        self.vel = (self.vel - omega * carry) * decay;
        let moving = (self.pos - target).abs() > rest_dist || self.vel.abs() > rest_vel;
        if !moving {
            self.snap(target);
        }
        moving
    }
}

#[derive(Clone, Copy, Debug)]
struct Motion {
    x: Spring,
    y: Spring,
    lift: Spring,
}

impl Motion {
    fn at(x: f32, y: f32) -> Self {
        Self { x: Spring::at(x), y: Spring::at(y), lift: Spring::at(0.0) }
    }
}

struct Drag {
    key: String,
    index: usize,
    before: Vec<String>,
    origin: (f32, f32),
    grab: (f32, f32),
    pointer: (f32, f32),
    active: bool,
}

pub struct AiPanel {
    brands: Brands,
    tiles: Vec<Tile>,
    area: Option<RectF>,
    drag: Option<Drag>,
    floating: Option<String>,
    motion: HashMap<String, Motion>,
    last_step: Option<Instant>,
    animating: bool,
}

impl Default for AiPanel {
    fn default() -> Self {
        Self {
            brands: Brands::default(),
            tiles: tiles(&Default::default()),
            area: None,
            drag: None,
            floating: None,
            motion: HashMap::new(),
            last_step: None,
            animating: false,
        }
    }
}

/// Tile number `i` of `n`: up to seven a row, fewer share the width.
fn tile(i: usize, n: usize, area: RectF) -> RectF {
    let cols = n.clamp(1, COLUMNS);
    let rows = n.div_ceil(cols).max(1);
    let w = (area.w - GAP * (cols - 1) as f32) / cols as f32;
    let h = (area.h - GAP * (rows - 1) as f32) / rows as f32;
    RectF { x: area.x + (i % cols) as f32 * (w + GAP), y: area.y + (i / cols) as f32 * (h + GAP), w, h }
}

fn drag_top_left(pointer: (f32, f32), grab: (f32, f32), size: (f32, f32), area: RectF) -> (f32, f32) {
    let min_x = area.x - OVERFLOW_DIP;
    let max_x = (area.x + area.w - size.0 + OVERFLOW_DIP).max(min_x);
    let min_y = area.y - OVERFLOW_DIP;
    let max_y = (area.y + area.h - size.1 + OVERFLOW_DIP).max(min_y);
    ((pointer.0 - grab.0).clamp(min_x, max_x), (pointer.1 - grab.1).clamp(min_y, max_y))
}

fn target_slot(cx: f32, cy: f32, current: usize, count: usize, area: RectF) -> usize {
    if count <= 1 {
        return 0;
    }
    if let Some(idx) = (0..count).find(|&idx| tile(idx, count, area).inset(SLOT_INSET).contains(cx, cy)) {
        return idx;
    }
    let last = tile(count - 1, count, area);
    if cy >= last.y && cx >= last.x + last.w {
        return count - 1;
    }
    if !area.contains(cx, cy) {
        return (0..count)
            .min_by(|&a, &b| {
                let dist = |idx| {
                    let rect = tile(idx, count, area);
                    (rect.x + rect.w / 2.0 - cx).powi(2) + (rect.y + rect.h / 2.0 - cy).powi(2)
                };
                dist(a).total_cmp(&dist(b))
            })
            .unwrap_or(current);
    }
    current
}

fn same_area(a: RectF, b: RectF) -> bool {
    (a.x - b.x).abs() < 0.5 && (a.y - b.y).abs() < 0.5 && (a.w - b.w).abs() < 0.5 && (a.h - b.h).abs() < 0.5
}

impl AiPanel {
    fn open_tile(&self, index: usize, ctx: &mut Ctx) {
        if let Some(item) = self.tiles.get(index) {
            if super::is_site(&item.target) {
                system::open(&item.target);
            } else if super::opens(&item.target) && !crate::taskbar::pins::invoke_item(&item.target) {
                crate::log::debug("ai: the app did not start");
            }
            ctx.tx.send(AppEvent::CloseIsland);
        }
    }

    fn reset_motion(&mut self) {
        self.floating = None;
        self.motion.clear();
        self.last_step = None;
        self.animating = false;
    }

    fn restore_order(&mut self, before: &[String]) {
        self.tiles.sort_by_key(|item| before.iter().position(|key| key == &item.key).unwrap_or(usize::MAX));
    }

    fn cancel_drag(&mut self) {
        if let Some(drag) = self.drag.take()
            && drag.active
        {
            self.restore_order(&drag.before);
        }
    }

    fn update_drag_order(&mut self, area: RectF) {
        let count = self.tiles.len();
        let Some(drag) = self.drag.as_mut().filter(|drag| drag.active) else { return };
        let sample = tile(0, count, area);
        let (tx, ty) = drag_top_left(drag.pointer, drag.grab, (sample.w, sample.h), area);
        let next = target_slot(tx + sample.w / 2.0, ty + sample.h / 2.0, drag.index, count, area);
        if next != drag.index && drag.index < count && next < count {
            let moved = self.tiles.remove(drag.index);
            self.tiles.insert(next, moved);
            drag.index = next;
        }
    }

    fn step_motion(&mut self, area: RectF, dt: f32, animate: bool) {
        let count = self.tiles.len();
        let dragging_key = self.drag.as_ref().filter(|drag| drag.active).map(|drag| drag.key.as_str());
        if count == 0 || (dragging_key.is_none() && self.motion.is_empty()) {
            self.reset_motion();
            return;
        }
        let sample = tile(0, count, area);
        let drag_target = self.drag.as_ref().filter(|drag| drag.active).map(|drag| {
            drag_top_left(drag.pointer, drag.grab, (sample.w, sample.h), area)
        });
        let mut any_moving = dragging_key.is_some();

        for (idx, item) in self.tiles.iter().enumerate() {
            let slot = tile(idx, count, area);
            let is_dragged = dragging_key == Some(item.key.as_str());
            let (tx, ty, target_lift, omega) = if is_dragged {
                let (dx, dy) = drag_target.unwrap_or((slot.x, slot.y));
                (dx, dy, 1.0, OMEGA_FOLLOW)
            } else if self.floating.as_deref() == Some(item.key.as_str()) {
                (slot.x, slot.y, 0.0, OMEGA_DROP)
            } else {
                (slot.x, slot.y, 0.0, OMEGA_SLOT)
            };
            let state = self.motion.entry(item.key.clone()).or_insert_with(|| Motion::at(slot.x, slot.y));
            if !animate {
                state.x.snap(tx);
                state.y.snap(ty);
                state.lift.snap(target_lift);
            } else {
                any_moving |= state.x.step(tx, omega, dt, REST_POS, REST_VEL);
                any_moving |= state.y.step(ty, omega, dt, REST_POS, REST_VEL);
                any_moving |= state.lift.step(target_lift, OMEGA_LIFT, dt, REST_LIFT, REST_LIFT_VEL);
            }
        }

        self.motion.retain(|key, _| self.tiles.iter().any(|item| &item.key == key));
        self.animating = animate && any_moving;
        if !any_moving {
            self.reset_motion();
        }
    }

    fn draw_tile(&mut self, p: &mut Painter, theme: &Theme, item: &Tile, base: RectF, lift: f32) {
        let lift = lift.clamp(0.0, 1.0);
        let (rect, radius) = if lift > 0.01 {
            let grow = LIFT_GROW * lift;
            (RectF { x: base.x - grow, y: base.y - grow, w: base.w + 2.0 * grow, h: base.h + 2.0 * grow }, RADIUS + lift)
        } else {
            (base, RADIUS)
        };
        if lift > 0.01 {
            let ambient = RectF { x: rect.x - 1.5 * lift, y: rect.y + 5.0 * lift, w: rect.w + 3.0 * lift, h: rect.h + 2.0 * lift };
            p.round_rect(ambient, radius + 1.0, Rgba(0, 0, 0, (24.0 * lift).round() as u8));
            p.round_rect(RectF { y: rect.y + 2.5 * lift, ..rect }, radius, Rgba(0, 0, 0, (42.0 * lift).round() as u8));
            p.round_rect(rect, radius, Rgba(theme.tint.0, theme.tint.1, theme.tint.2, (220.0 * lift).round() as u8));
            let alpha = (TILE_ALPHA as f32 + 22.0 * lift).round() as u8;
            p.round_rect(rect, radius, Rgba(theme.text.0, theme.text.1, theme.text.2, alpha));
            p.sheen(rect, radius, theme.text, (24.0 * lift).round() as u8);
            p.round_rect_stroke(rect, radius, 1.0, Rgba(theme.accent.0, theme.accent.1, theme.accent.2, (130.0 * lift).round() as u8));
        } else {
            p.round_rect(rect, radius, Rgba(theme.text.0, theme.text.1, theme.text.2, TILE_ALPHA));
        }

        let logo_size = LOGO + 2.0 * lift;
        let y = rect.y + (rect.h - logo_size - SPACE - LABEL_H) / 2.0;
        let logo = RectF { x: rect.x + (rect.w - logo_size) / 2.0, y, w: logo_size, h: logo_size };
        match &item.face {
            Face::Brand(brand) => self.brands.draw(p, *brand, logo),
            Face::App(source) => match crate::ui::app_icons::get(source) {
                Some(bmp) => p.scaled_image(&bmp, logo),
                None => p.icon(GLYPH_APP, logo, 22.0 + lift, theme.subtext),
            },
            Face::Site => p.icon(GLYPH_SITE, logo, 22.0 + lift, theme.text),
        }
        let name = TextStyle { size: 11.0, weight: 600, color: theme.text, align: Align::Center, ..TextStyle::default() };
        p.text(&item.name, RectF { y: y + logo_size + SPACE, h: LABEL_H, ..rect }, &name);
    }
}

impl Panel for AiPanel {
    fn id(&self) -> PanelId {
        PanelId::Ai
    }

    fn on_open(&mut self, ctx: &mut Ctx) {
        self.tiles = tiles(&ctx.cfg.ai);
        self.drag = None;
        self.reset_motion();
        if self.tiles.iter().any(|item| matches!(item.face, Face::App(_))) {
            crate::ui::app_icons::start(ctx.tx.clone());
        }
    }

    fn on_close(&mut self, _ctx: &mut Ctx) {
        self.cancel_drag();
        self.reset_motion();
    }

    fn tick_ms(&self) -> Option<u32> {
        self.animating.then_some(FRAME_MS)
    }

    fn holds_open(&self) -> bool {
        self.drag.as_ref().is_some_and(|drag| drag.active)
    }

    fn on_press(&mut self, x: f32, y: f32, _ctx: &mut Ctx) -> bool {
        if self.tiles.len() <= 1 || crate::ui::touch::from_finger() {
            return false;
        }
        let Some(area) = self.area else { return false };
        let count = self.tiles.len();
        let Some(index) = (0..count).find(|&idx| tile(idx, count, area).contains(x, y)) else { return false };
        let key = self.tiles[index].key.clone();
        let slot = tile(index, count, area);
        let (rx, ry) = self.motion.get(&key).map_or((slot.x, slot.y), |state| (state.x.pos, state.y.pos));
        let before = self.tiles.iter().map(|item| item.key.clone()).collect();
        self.drag = Some(Drag { key, index, before, origin: (x, y), grab: (x - rx, y - ry), pointer: (x, y), active: false });
        true
    }

    fn on_press_move(&mut self, x: f32, y: f32) {
        let Some(area) = self.area else { return };
        let Some(drag) = self.drag.as_mut() else { return };
        drag.pointer = (x, y);
        if !drag.active && (x - drag.origin.0).hypot(y - drag.origin.1) >= DRAG_START_DIP {
            drag.active = true;
            let key = drag.key.clone();
            let count = self.tiles.len();
            for (idx, item) in self.tiles.iter().enumerate() {
                let slot = tile(idx, count, area);
                self.motion.entry(item.key.clone()).or_insert_with(|| Motion::at(slot.x, slot.y));
            }
            self.floating = Some(key);
            self.last_step = Some(Instant::now());
            self.animating = crate::ui::hover::animations_on();
        }
        self.update_drag_order(area);
    }

    fn on_press_end(&mut self, let_go: bool, ctx: &mut Ctx) -> bool {
        let Some(drag) = self.drag.take() else { return false };
        if !drag.active {
            if let_go
                && let Some(area) = self.area
                && tile(drag.index, self.tiles.len(), area).contains(drag.pointer.0, drag.pointer.1)
            {
                self.open_tile(drag.index, ctx);
            }
            return false;
        }
        let animate = crate::ui::hover::animations_on();
        self.floating = Some(drag.key);
        if animate {
            self.last_step.get_or_insert_with(Instant::now);
        } else {
            self.last_step = None;
        }
        self.animating = animate;
        if !let_go {
            self.restore_order(&drag.before);
            return true;
        }
        let shown: Vec<String> = self.tiles.iter().map(|item| item.key.clone()).collect();
        if shown != drag.before {
            let order = reordered(&ctx.cfg.ai.order, &shown);
            let toml = crate::settings::edit::toml_array(&order);
            match crate::settings::edit::save_key("ai", "order", &toml) {
                Ok(_) => {
                    crate::settings::window::reread();
                    ctx.tx.send(AppEvent::ConfigChanged);
                }
                Err(err) => crate::log::debug(&err.to_string()),
            }
        }
        true
    }

    fn draw(&mut self, p: &mut Painter, area: RectF, hits: &mut Vec<HitRegion>) {
        if self.area.is_some_and(|prev| !same_area(prev, area)) {
            self.motion.clear();
            self.floating = self.drag.as_ref().filter(|drag| drag.active).map(|drag| drag.key.clone());
        }
        self.area = Some(area);

        let animate = crate::ui::hover::animations_on();
        let now = Instant::now();
        let dt = self.last_step.map_or(0.0, |prev| now.duration_since(prev).as_secs_f32());
        self.step_motion(area, dt, animate);
        self.last_step = self.animating.then_some(now);

        let theme = p.theme.clone();
        let count = self.tiles.len();
        let is_dragging = self.drag.as_ref().is_some_and(|drag| drag.active);
        let floating_key = self.floating.clone();

        if let Some(drag) = self.drag.as_ref().filter(|drag| drag.active) {
            let lift = self.motion.get(&drag.key).map_or(1.0, |state| state.lift.pos).clamp(0.0, 1.0);
            if lift > 0.01 && drag.index < count {
                let slot = tile(drag.index, count, area);
                p.round_rect(slot, RADIUS, Rgba(theme.accent.0, theme.accent.1, theme.accent.2, (16.0 * lift).round() as u8));
                p.round_rect_stroke(slot, RADIUS, 1.25, Rgba(theme.accent.0, theme.accent.1, theme.accent.2, (96.0 * lift).round() as u8));
            }
        }

        let mut floating_draw: Option<(usize, RectF, f32)> = None;
        for idx in 0..count {
            let slot = tile(idx, count, area);
            let key = &self.tiles[idx].key;
            let (rect, lift) = match self.motion.get(key) {
                Some(state) => (RectF { x: state.x.pos, y: state.y.pos, w: slot.w, h: slot.h }, state.lift.pos),
                None => (slot, 0.0),
            };
            if floating_key.as_deref() == Some(key.as_str()) {
                floating_draw = Some((idx, rect, lift));
            } else {
                let item = self.tiles[idx].clone();
                self.draw_tile(p, &theme, &item, rect, lift);
            }
            if !is_dragging {
                hits.push(HitRegion { rect: slot, action: Action::Ai(idx), drag: false });
            }
        }

        if let Some((idx, rect, lift)) = floating_draw {
            let item = self.tiles[idx].clone();
            self.draw_tile(p, &theme, &item, rect, lift);
        }
    }

    fn on_action(&mut self, action: &Action, ctx: &mut Ctx) -> bool {
        if let Action::Ai(index) = action {
            self.open_tile(*index, ctx);
        }
        false
    }

    fn on_event(&mut self, _event: &AppEvent, _ctx: &mut Ctx) -> bool {
        false
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const AREA: RectF = RectF { x: 0.0, y: 0.0, w: 528.0, h: 202.0 };

    #[test]
    fn every_assistant_has_a_tile_of_its_own_with_room_for_its_name() {
        let mut hits = Vec::new();
        crate::ui::painter::shot::take("ai", 528, 202, |p| {
            AiPanel::default().draw(p, AREA, &mut hits);
            let st = TextStyle { size: 11.0, weight: 600, ..TextStyle::default() };
            for link in &super::super::LINKS {
                assert!(p.text_width(link.name, &st) <= tile(0, super::super::LINKS.len(), AREA).w, "{}", link.name);
                assert!(link.url.starts_with("https://"));
            }
        });
        assert_eq!(hits.len(), super::super::LINKS.len());
        let last = hits.last().unwrap().rect;
        assert!(last.x + last.w <= AREA.w + 0.01 && last.y + last.h <= AREA.h + 0.01);
    }

    #[test]
    fn dragging_across_slots_reorders_tiles_and_keeps_gap_hysteresis() {
        let count = super::super::LINKS.len();
        let first = tile(0, count, AREA);
        let second = tile(1, count, AREA);
        let gap_x = first.x + first.w + GAP / 2.0;
        let mid_y = first.y + first.h / 2.0;
        assert_eq!(target_slot(gap_x, mid_y, 0, count, AREA), 0);
        assert_eq!(target_slot(second.x + second.w / 2.0, mid_y, 0, count, AREA), 1);

        let second_row = tile(COLUMNS + 2, count, AREA);
        assert_eq!(
            target_slot(second_row.x + second_row.w / 2.0, second_row.y + second_row.h / 2.0, 0, count, AREA),
            COLUMNS + 2
        );
        assert_eq!(target_slot(AREA.w + 40.0, AREA.h + 40.0, 0, count, AREA), count - 1);
        let last_partial = tile(14, 15, AREA);
        assert_eq!(target_slot(last_partial.x + last_partial.w + 50.0, last_partial.y + last_partial.h / 2.0, 0, 15, AREA), 14);
    }

    #[test]
    fn displaced_tiles_glide_smoothly_and_settle_to_rest() {
        let mut panel = AiPanel::default();
        panel.area = Some(AREA);
        let count = panel.tiles.len();
        let first = tile(0, count, AREA);
        let third = tile(2, count, AREA);
        let start = (first.x + first.w / 2.0, first.y + first.h / 2.0);
        let before: Vec<String> = panel.tiles.iter().map(|item| item.key.clone()).collect();

        panel.drag = Some(Drag {
            key: before[0].clone(),
            index: 0,
            before: before.clone(),
            origin: start,
            grab: (first.w / 2.0, first.h / 2.0),
            pointer: start,
            active: false,
        });

        panel.on_press_move(start.0 + 2.0, start.1 + 1.0);
        assert!(!panel.drag.as_ref().unwrap().active);
        assert_eq!(panel.tiles[0].key, before[0]);

        panel.on_press_move(third.x + third.w / 2.0, third.y + third.h / 2.0);
        assert!(panel.drag.as_ref().unwrap().active);
        assert_eq!(panel.tiles[2].key, before[0]);
        assert_eq!(panel.tiles[0].key, before[1]);

        panel.step_motion(AREA, 0.016, true);
        let shifted = panel.motion.get(&before[1]).expect("spring tracked");
        assert!(shifted.x.pos > first.x && shifted.x.pos < tile(1, count, AREA).x);
        let lifted = panel.motion.get(&before[0]).expect("dragged spring tracked");
        assert!(lifted.lift.pos > 0.0 && lifted.lift.pos < 1.0);
        assert!(panel.tick_ms().is_some());

        panel.drag = None;
        for _ in 0..80 {
            panel.step_motion(AREA, 0.016, true);
        }
        assert!(panel.tick_ms().is_none());
        assert!(panel.floating.is_none());
        assert!(panel.motion.is_empty());
    }

    #[test]
    fn cancelling_a_drag_restores_the_previous_order() {
        let mut panel = AiPanel::default();
        panel.area = Some(AREA);
        let count = panel.tiles.len();
        let first = tile(0, count, AREA);
        let second = tile(1, count, AREA);
        let before: Vec<String> = panel.tiles.iter().map(|item| item.key.clone()).collect();
        panel.drag = Some(Drag {
            key: before[0].clone(),
            index: 0,
            before: before.clone(),
            origin: (first.x + first.w / 2.0, first.y + first.h / 2.0),
            grab: (first.w / 2.0, first.h / 2.0),
            pointer: (first.x + first.w / 2.0, first.y + first.h / 2.0),
            active: false,
        });
        panel.on_press_move(second.x + second.w / 2.0, second.y + second.h / 2.0);
        assert_eq!(panel.tiles[1].key, before[0]);
        panel.cancel_drag();
        assert_eq!(panel.tiles.iter().map(|item| item.key.clone()).collect::<Vec<_>>(), before);
    }

    #[test]
    #[ignore = "a picture for the README"]
    fn picture_ai() {
        crate::ui::painter::shot::tab(PanelId::Ai, |p, area, hits| AiPanel::default().draw(p, area, hits));
    }
}
