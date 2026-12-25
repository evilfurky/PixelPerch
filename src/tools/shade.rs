//! What the screenshot picker shows: the picture of the screens stands
//! still, and the shade and the line around the bright part lie over it as
//! plain coloured pieces. A step of a drag only moves those: drawing every
//! screen again at each step is slow on large ones (#263).

use windows::Foundation::Numerics::{Vector2, Vector3};
use windows::UI::Color;
use windows::UI::Composition::Desktop::DesktopWindowTarget;
use windows::UI::Composition::{CompositionDrawingSurface, CompositionStretch, SpriteVisual, VisualCollection};
use windows::Win32::Foundation::HWND;
use windows::Win32::System::WinRT::Composition::ICompositorDesktopInterop;
use windows::core::{Interface, Result};

use super::capture::Shot;
use crate::config::{Rgba, Theme};
use crate::layout::RectF;
use crate::render::device::RenderDevice;
use crate::render::image::upload_pbgra;
use crate::ui::painter::{Align, Painter, TextCache, TextStyle, draw_on};

const HINT: &str = k!("Drag over an area, or click a window  ·  Enter takes everything  ·  Esc");
const SHADE: Rgba = Rgba(0, 0, 0, 0x73);
const PILL: Rgba = Rgba(0x1C, 0x1C, 0x1E, 0xE6);
const WHITE: Rgba = Rgba(0xFF, 0xFF, 0xFF, 0xFF);
/// Sizes in DIP.
const LINE: f32 = 1.5;
const PILL_H: f32 = 32.0;
const LABEL_H: f32 = 24.0;
/// The widest the size gets.
const LABEL_ROOM: f32 = 180.0;

/// What is bright, in px from the window's corner.
#[derive(Clone, Copy, PartialEq, Debug)]
pub struct Look {
    pub part: RectF,
    /// The screen the pointer is on, and its scale.
    pub screen: RectF,
    pub scale: f32,
    /// Nothing is dragged yet: says what can be done.
    pub hint: bool,
}

/// A small picture with text on it.
struct Tag {
    visual: SpriteVisual,
    surface: CompositionDrawingSurface,
}

impl Tag {
    fn new(dev: &RenderDevice, w: f32, h: f32) -> Result<Tag> {
        let visual = dev.compositor.CreateSpriteVisual()?;
        let surface = dev.create_surface(w, h)?;
        let brush = dev.compositor.CreateSurfaceBrushWithSurface(&surface)?;
        brush.SetStretch(CompositionStretch::None)?;
        brush.SetHorizontalAlignmentRatio(0.0)?;
        brush.SetVerticalAlignmentRatio(0.0)?;
        visual.SetBrush(&brush)?;
        visual.SetSize(Vector2 { x: w, y: h })?;
        Ok(Tag { visual, surface })
    }
}

pub struct Shade {
    _target: DesktopWindowTarget,
    over: VisualCollection,
    pieces: Vec<SpriteVisual>,
    full: RectF,
    size: Tag,
    /// The size as written, at which scale, and how wide that is.
    written: Option<((i32, i32), f32, f32)>,
    /// The hint, and the screen it was drawn for.
    hint: Option<(Tag, RectF)>,
}

fn place(v: &SpriteVisual, r: RectF) -> Result<()> {
    v.SetOffset(Vector3 { x: r.x, y: r.y, z: 0.0 })?;
    v.SetSize(Vector2 { x: r.w, y: r.h })
}

fn style(scale: f32) -> TextStyle {
    TextStyle { size: 13.0 * scale, weight: 600, color: WHITE, align: Align::Center, ..TextStyle::default() }
}

impl Shade {
    /// `scale`: the largest of the screens'.
    pub fn new(dev: &RenderDevice, hwnd: HWND, shot: &Shot, scale: f32, text: &TextCache, theme: &Theme) -> Result<Shade> {
        let c = &dev.compositor;
        let interop: ICompositorDesktopInterop = c.cast()?;
        let target = unsafe { interop.CreateDesktopWindowTarget(hwnd, true)? };
        let root = c.CreateContainerVisual()?;
        target.SetRoot(&root)?;
        let over = root.Children()?;

        let full = RectF { x: 0.0, y: 0.0, w: shot.at.width() as f32, h: shot.at.height() as f32 };
        let screens = Tag::new(dev, full.w, full.h)?;
        let picture = upload_pbgra(dev, full.w as u32, full.h as u32, &shot.px)?;
        // Drawn in px: the screens may differ in scale.
        draw_on(&screens.surface, &dev.dwrite, text, theme, 1.0, |p| p.scaled_image(&picture, full))?;
        over.InsertAtTop(&screens.visual)?;

        let brush = |Rgba(r, g, b, a): Rgba| c.CreateColorBrushWithColor(Color { A: a, R: r, G: g, B: b });
        let (dark, line) = (brush(SHADE)?, brush(theme.accent)?);
        let mut pieces = Vec::with_capacity(8);
        for i in 0..8 {
            let v = c.CreateSpriteVisual()?;
            v.SetBrush(if i < 4 { &dark } else { &line })?;
            over.InsertAtTop(&v)?;
            pieces.push(v);
        }
        let size = Tag::new(dev, (LABEL_ROOM * scale).ceil(), (LABEL_H * scale).ceil())?;
        over.InsertAtTop(&size.visual)?;
        Ok(Shade { _target: target, over, pieces, full, size, written: None, hint: None })
    }

    pub fn show(&mut self, look: &Look, dev: &RenderDevice, text: &TextCache, theme: &Theme) -> Result<()> {
        let line = (LINE * look.scale).round().max(1.0);
        for (v, r) in self.pieces.iter().zip(pieces(self.full, look.part, line)) {
            place(v, r)?;
        }
        let w = self.write_size(look, dev, text, theme)?;
        let at = label_place(look.part, (w, LABEL_H * look.scale), 8.0 * look.scale, look.screen);
        // On whole pixels: the text stays sharp.
        self.size.visual.SetOffset(Vector3 { x: at.x.round(), y: at.y.round(), z: 0.0 })?;
        if look.hint && self.hint.as_ref().is_none_or(|(_, screen)| *screen != look.screen) {
            let tag = self.write_hint(look, dev, text, theme)?;
            if let Some((old, _)) = self.hint.replace((tag, look.screen)) {
                self.over.Remove(&old.visual)?;
            }
        }
        match &self.hint {
            Some((tag, _)) => tag.visual.SetIsVisible(look.hint),
            None => Ok(()),
        }
    }

    /// Writes the part's size, unless it stands there, and says how wide that is.
    fn write_size(&mut self, look: &Look, dev: &RenderDevice, text: &TextCache, theme: &Theme) -> Result<f32> {
        let (size, s) = ((look.part.w as i32, look.part.h as i32), look.scale);
        if let Some((_, _, w)) = self.written.filter(|w| (w.0, w.1) == (size, s)) {
            return Ok(w);
        }
        let mut w = 0.0;
        self.written = None;
        draw_on(&self.size.surface, &dev.dwrite, text, theme, 1.0, |p| {
            let (words, st) = (format!("{} × {}", size.0, size.1), style(s));
            w = (p.text_width(&words, &st) + 20.0 * s).min(LABEL_ROOM * s);
            pill(p, &words, RectF { x: 0.0, y: 0.0, w, h: LABEL_H * s }, &st);
        })?;
        self.written = Some((size, s, w));
        Ok(w)
    }

    fn write_hint(&self, look: &Look, dev: &RenderDevice, text: &TextCache, theme: &Theme) -> Result<Tag> {
        let (screen, s) = (look.screen, look.scale);
        let tag = Tag::new(dev, screen.w, (PILL_H * s).ceil())?;
        draw_on(&tag.surface, &dev.dwrite, text, theme, 1.0, |p| {
            let (words, st) = (crate::i18n::tr(HINT), style(s));
            let w = p.text_width(words, &st) + 36.0 * s;
            pill(p, words, RectF { x: (screen.w - w) / 2.0, y: 0.0, w, h: PILL_H * s }, &st);
        })?;
        tag.visual.SetOffset(Vector3 { x: screen.x, y: (screen.y + screen.h * 0.82).round(), z: 0.0 })?;
        self.over.InsertAtTop(&tag.visual)?;
        Ok(tag)
    }
}

fn pill(p: &mut Painter, words: &str, r: RectF, st: &TextStyle) {
    p.round_rect(r, r.h / 2.0, PILL);
    p.text(words, r, st);
}

/// The shade around `part` (the first four) and the line around it.
fn pieces(full: RectF, part: RectF, line: f32) -> [RectF; 8] {
    let [top, bottom, left, right] = around(full, part);
    let edge = RectF { x: part.x - line, y: part.y - line, w: part.w + 2.0 * line, h: part.h + 2.0 * line };
    let [a, b, c, d] = around(edge, part);
    [top, bottom, left, right, a, b, c, d]
}

/// What of `out` lies above, below, left and right of `part`.
fn around(out: RectF, part: RectF) -> [RectF; 4] {
    let (right, bottom) = (out.x + out.w, out.y + out.h);
    let (x0, x1) = (part.x.clamp(out.x, right), (part.x + part.w).clamp(out.x, right));
    let (y0, y1) = (part.y.clamp(out.y, bottom), (part.y + part.h).clamp(out.y, bottom));
    [
        RectF { h: y0 - out.y, ..out },
        RectF { y: y1, h: bottom - y1, ..out },
        RectF { x: out.x, y: y0, w: x0 - out.x, h: y1 - y0 },
        RectF { x: x1, y: y0, w: right - x1, h: y1 - y0 },
    ]
}

/// Where the size goes: under the part's right end, or inside it when there
/// is no room below.
fn label_place(part: RectF, size: (f32, f32), gap: f32, screen: RectF) -> RectF {
    let below = part.y + part.h + gap;
    let y = if below + size.1 <= screen.y + screen.h { below } else { part.y + part.h - gap - size.1 };
    let x = (part.x + part.w - size.0).min(screen.x + screen.w - gap - size.0).max(screen.x + gap);
    RectF { x, y: y.max(screen.y), w: size.0, h: size.1 }
}

#[cfg(test)]
mod tests {
    use super::*;

    const fn r(x: f32, y: f32, w: f32, h: f32) -> RectF {
        RectF { x, y, w, h }
    }

    fn over(list: &[RectF], x: f32, y: f32) -> usize {
        list.iter().filter(|r| x >= r.x && x < r.x + r.w && y >= r.y && y < r.y + r.h).count()
    }

    #[test]
    fn all_but_the_part_is_dark_once() {
        let full = r(0.0, 0.0, 64.0, 40.0);
        // In the middle, in a corner, everything, and a window past the edges.
        for part in [r(10.0, 8.0, 20.0, 12.0), r(0.0, 0.0, 5.0, 5.0), full, r(-8.0, -8.0, 40.0, 60.0), r(50.0, 30.0, 40.0, 40.0)] {
            let p = pieces(full, part, 2.0);
            assert!(p.iter().all(|r| r.w >= 0.0 && r.h >= 0.0), "{p:?}");
            let edge = r(part.x - 2.0, part.y - 2.0, part.w + 4.0, part.h + 4.0);
            for (x, y) in (0..40).flat_map(|y| (0..64).map(move |x| (x as f32 + 0.5, y as f32 + 0.5))) {
                let bright = over(&[part], x, y);
                assert_eq!(over(&p[..4], x, y), 1 - bright, "shade at {x}, {y} around {part:?}");
                assert_eq!(over(&p[4..], x, y), over(&[edge], x, y) - bright, "line at {x}, {y} around {part:?}");
            }
        }
    }

    #[test]
    fn the_size_stays_on_the_screen() {
        let screen = RectF { x: 0.0, y: 0.0, w: 1920.0, h: 1080.0 };
        let l = label_place(RectF { x: 10.0, y: 10.0, w: 300.0, h: 200.0 }, (80.0, 24.0), 8.0, screen);
        assert_eq!((l.x, l.y), (230.0, 218.0));
        let l = label_place(screen, (80.0, 24.0), 8.0, screen);
        assert!(l.y + l.h <= 1080.0 && l.x + l.w <= 1920.0);
        let tiny = label_place(RectF { x: 0.0, y: 0.0, w: 5.0, h: 5.0 }, (80.0, 24.0), 8.0, screen);
        assert!(tiny.x >= 0.0);
    }
}
