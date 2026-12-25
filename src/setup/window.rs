//! The setup's window: one small page for installing, one for removing.

use crate::i18n::{tr, trf};
use std::path::PathBuf;
use std::sync::mpsc::{Receiver, Sender, channel};

use windows::Foundation::Numerics::Vector2;
use windows::UI::Composition::Desktop::DesktopWindowTarget;
use windows::UI::Composition::{CompositionDrawingSurface, CompositionStretch, SpriteVisual};
use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, POINT, RECT, WPARAM};
use windows::Win32::Graphics::Gdi::{GetMonitorInfoW, MONITOR_DEFAULTTOPRIMARY, MONITORINFO, MonitorFromPoint};
use windows::Win32::System::Com::{CLSCTX_INPROC_SERVER, CoCreateInstance, CoTaskMemFree};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::System::WinRT::Composition::ICompositorDesktopInterop;
use windows::Win32::UI::HiDpi::{AdjustWindowRectExForDpi, GetDpiForWindow};
use windows::Win32::UI::Input::KeyboardAndMouse::{VIRTUAL_KEY, VK_ESCAPE, VK_RETURN};
use windows::Win32::UI::Shell::{FOS_FORCEFILESYSTEM, FOS_PICKFOLDERS, FileOpenDialog, IFileOpenDialog, SIGDN_FILESYSPATH};
use windows::Win32::UI::WindowsAndMessaging::{
    CW_USEDEFAULT, CreateWindowExW, DefWindowProcW, DestroyWindow, DispatchMessageW, GWLP_USERDATA, GetClientRect, GetMessageW, GetWindowLongPtrW, IDC_ARROW, LoadCursorW, LoadIconW,
    MB_ICONERROR, MB_OK, MSG, MessageBoxW, PostMessageW, PostQuitMessage, RegisterClassExW, SW_SHOWNORMAL, SWP_NOACTIVATE, SWP_NOZORDER, SetWindowLongPtrW, SetWindowPos, ShowWindow,
    TranslateMessage, WINDOW_STYLE, WM_APP, WM_CLOSE, WM_DESTROY, WM_DPICHANGED, WM_KEYDOWN, WM_LBUTTONDOWN, WM_NCDESTROY, WM_SIZE, WNDCLASSEXW, WS_CAPTION, WS_EX_NOREDIRECTIONBITMAP,
    WS_MINIMIZEBOX, WS_OVERLAPPED, WS_SYSMENU,
};
use windows::core::{HSTRING, Interface, PCWSTR, Result, w};

use super::identity::Outcome;
use super::install;
use crate::config::{Rgba, Theme};
use crate::layout::RectF;
use crate::log;
use crate::render::device::RenderDevice;
use crate::settings::widgets::{self, switch};
use crate::settings::window::{aurora, glass, raise};
use crate::ui::painter::{Align, Painter, TextCache, TextStyle, draw_on};
use crate::winver;

const CLASS: PCWSTR = w!("PixelPerchSetup");
const W: f32 = 520.0;
const H: f32 = 372.0;
const PAD: f32 = 28.0;
const LINE: f32 = 18.0;
const STYLE: WINDOW_STYLE = WINDOW_STYLE(WS_OVERLAPPED.0 | WS_CAPTION.0 | WS_SYSMENU.0 | WS_MINIMIZEBOX.0);
/// The work in the background is done.
const WM_DONE: u32 = WM_APP + 1;
/// Close the window (once nothing of it is running any more).
const WM_LEAVE: u32 = WM_APP + 2;
const WHITE: Rgba = Rgba(0xFF, 0xFF, 0xFF, 0xFF);
const INK: Rgba = Rgba(0x10, 0x10, 0x12, 0xFF);

fn faint(a: u8) -> Rgba {
    Rgba(0xFF, 0xFF, 0xFF, a)
}

#[derive(Clone, Debug, PartialEq)]
pub enum Page {
    Install { dir: PathBuf, notifications: bool },
    Remove { dir: PathBuf, data: bool },
    /// What is being done.
    Busy(&'static str),
    /// Title and what to know; the app runs, or is gone.
    Done(String, String),
    Trouble(String),
}

impl Page {
    pub fn install() -> Page {
        if winver::build() < winver::OLDEST {
            return Page::Trouble(tr("PixelPerch needs Windows 11, or Windows 10 version 2004 or later.").into());
        }
        Page::Install { dir: install::default_dir(), notifications: true }
    }

    pub fn remove(dir: PathBuf) -> Page {
        Page::Remove { dir, data: false }
    }

    /// The main button, if there is one.
    fn button(&self) -> Option<&'static str> {
        match self {
            Page::Install { .. } => Some(tr("Install")),
            Page::Remove { .. } => Some(tr("Remove")),
            Page::Busy(_) => None,
            Page::Done(..) | Page::Trouble(_) => Some(tr("Close")),
        }
    }
}

fn installed_page(done: std::result::Result<Option<Outcome>, String>) -> Page {
    let how = tr("Rest the pointer on the island at the top of the screen to open it. It starts with Windows; that and everything else is in its Settings.");
    let later = |why: &str| format!("{how}\n\n{}", trf("Notifications aren't set up: {}. You can do it later in the Notifications tab.", &[&why]));
    let running = || tr("PixelPerch is running").to_string();
    match done {
        Ok(None | Some(Outcome::Done)) => Page::Done(running(), how.into()),
        Ok(Some(Outcome::Declined)) => Page::Done(running(), later(tr("permission wasn't given"))),
        Ok(Some(Outcome::Failed(e))) => Page::Done(running(), later(e.trim().trim_end_matches('.'))),
        Err(e) => Page::Trouble(e),
    }
}

fn removed_page(done: std::result::Result<(), String>, data: bool) -> Page {
    match done {
        Ok(()) if data => Page::Done(tr("PixelPerch is removed").into(), tr("Its settings and history are gone too.").into()),
        Ok(()) => Page::Done(tr("PixelPerch is removed").into(), tr("Its settings are kept for the next time.").into()),
        Err(e) => Page::Trouble(e),
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
enum Hit {
    Main,
    Folder,
    Switch,
}

struct Win {
    hwnd: HWND,
    dev: RenderDevice,
    _target: DesktopWindowTarget,
    content: SpriteVisual,
    surface: CompositionDrawingSurface,
    text: TextCache,
    page: Page,
    hits: Vec<(RectF, Hit)>,
    scale: f32,
    done: (Sender<Page>, Receiver<Page>),
}

/// Shows the window until it is closed.
pub fn show(page: Page) -> std::result::Result<(), String> {
    run(page).map_err(|e| {
        let text = HSTRING::from(format!("{}\n{}", tr("The window couldn't be opened."), e.message()));
        unsafe { MessageBoxW(None, &text, w!("PixelPerch"), MB_OK | MB_ICONERROR) };
        e.to_string()
    })
}

fn run(page: Page) -> Result<()> {
    let _queue = crate::ui_thread()?;
    let hwnd = create(page)?;
    raise(hwnd);
    let mut msg = MSG::default();
    unsafe {
        while GetMessageW(&mut msg, None, 0, 0).as_bool() {
            let _ = TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }
    }
    Ok(())
}

fn create(page: Page) -> Result<HWND> {
    unsafe {
        let instance = GetModuleHandleW(None)?;
        let icon = LoadIconW(Some(instance.into()), PCWSTR(1 as _)).unwrap_or_default();
        let wc = WNDCLASSEXW {
            cbSize: size_of::<WNDCLASSEXW>() as u32,
            lpfnWndProc: Some(wndproc),
            hInstance: instance.into(),
            hCursor: LoadCursorW(None, IDC_ARROW)?,
            hIcon: icon,
            hIconSm: icon,
            lpszClassName: CLASS,
            ..Default::default()
        };
        RegisterClassExW(&wc);
        let title = HSTRING::from(if matches!(page, Page::Remove { .. }) { tr("Remove PixelPerch") } else { tr("PixelPerch Setup") });
        let hwnd = CreateWindowExW(WS_EX_NOREDIRECTIONBITMAP, CLASS, &title, STYLE, CW_USEDEFAULT, CW_USEDEFAULT, W as i32, H as i32, None, None, Some(instance.into()), None)?;
        let dpi = GetDpiForWindow(hwnd);
        centre(hwnd, dpi);
        glass(hwnd);
        let win = Win::new(hwnd, page, dpi as f32 / 96.0)?;
        SetWindowLongPtrW(hwnd, GWLP_USERDATA, Box::into_raw(Box::new(win)) as isize);
        let _ = ShowWindow(hwnd, SW_SHOWNORMAL);
        if let Some(w) = state(hwnd) {
            w.layout();
        }
        Ok(hwnd)
    }
}

/// In the middle of the main screen, with room for the page.
fn centre(hwnd: HWND, dpi: u32) {
    unsafe {
        let k = dpi as f32 / 96.0;
        let mut r = RECT { left: 0, top: 0, right: (W * k) as i32, bottom: (H * k) as i32 };
        let _ = AdjustWindowRectExForDpi(&mut r, STYLE, false, WS_EX_NOREDIRECTIONBITMAP, dpi);
        let (w, h) = (r.right - r.left, r.bottom - r.top);
        let mut info = MONITORINFO { cbSize: size_of::<MONITORINFO>() as u32, ..Default::default() };
        let _ = GetMonitorInfoW(MonitorFromPoint(POINT::default(), MONITOR_DEFAULTTOPRIMARY), &mut info);
        let a = info.rcWork;
        let _ = SetWindowPos(hwnd, None, (a.left + a.right - w) / 2, (a.top + a.bottom - h) / 2, w, h, SWP_NOZORDER | SWP_NOACTIVATE);
    }
}

fn state(hwnd: HWND) -> Option<&'static mut Win> {
    let p = unsafe { GetWindowLongPtrW(hwnd, GWLP_USERDATA) } as *mut Win;
    // SAFETY: set from Box::into_raw in `create`, cleared in WM_NCDESTROY; only
    // this window's procedure (one UI thread) touches it.
    unsafe { p.as_mut() }
}

extern "system" fn wndproc(hwnd: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    let usual = || unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) };
    match msg {
        WM_NCDESTROY => {
            let p = unsafe { SetWindowLongPtrW(hwnd, GWLP_USERDATA, 0) } as *mut Win;
            if !p.is_null() {
                drop(unsafe { Box::from_raw(p) });
            }
            usual()
        }
        WM_DESTROY => {
            unsafe { PostQuitMessage(0) };
            LRESULT(0)
        }
        WM_LEAVE => {
            let _ = unsafe { DestroyWindow(hwnd) };
            LRESULT(0)
        }
        // Shows a dialog: nothing of the window may be held meanwhile.
        WM_LBUTTONDOWN if state(hwnd).and_then(|w| w.hit_at(lparam)) == Some(Hit::Folder) => {
            let picked = pick_folder(hwnd);
            if let (Some(w), Ok(dir)) = (state(hwnd), picked) {
                w.set_folder(install::folder_in(&dir));
            }
            LRESULT(0)
        }
        _ => state(hwnd).and_then(|w| w.handle(msg, wparam, lparam)).unwrap_or_else(usual),
    }
}

fn pick_folder(owner: HWND) -> Result<PathBuf> {
    unsafe {
        let dialog: IFileOpenDialog = CoCreateInstance(&FileOpenDialog, None, CLSCTX_INPROC_SERVER)?;
        dialog.SetOptions(dialog.GetOptions()? | FOS_PICKFOLDERS | FOS_FORCEFILESYSTEM)?;
        dialog.SetTitle(&HSTRING::from(tr("Where PixelPerch goes")))?;
        // Fails too when it is closed without a choice.
        dialog.Show(Some(owner))?;
        let p = dialog.GetResult()?.GetDisplayName(SIGDN_FILESYSPATH)?;
        let path = PathBuf::from(p.to_string().unwrap_or_default());
        CoTaskMemFree(Some(p.0 as *const _));
        Ok(path)
    }
}

impl Win {
    fn new(hwnd: HWND, page: Page, scale: f32) -> Result<Win> {
        let dev = RenderDevice::new()?;
        let c = &dev.compositor;
        let interop: ICompositorDesktopInterop = c.cast()?;
        let target = unsafe { interop.CreateDesktopWindowTarget(hwnd, false)? };
        let content = c.CreateSpriteVisual()?;
        target.SetRoot(&content)?;
        let surface = dev.create_surface(1.0, 1.0)?;
        Ok(Win { hwnd, _target: target, content, surface, dev, text: TextCache::default(), page, hits: Vec::new(), scale, done: channel() })
    }

    fn handle(&mut self, msg: u32, wparam: WPARAM, lparam: LPARAM) -> Option<LRESULT> {
        match msg {
            WM_SIZE => self.layout(),
            WM_DPICHANGED => {
                self.scale = (wparam.0 & 0xFFFF) as f32 / 96.0;
                let r = unsafe { &*(lparam.0 as *const RECT) };
                unsafe {
                    let _ = SetWindowPos(self.hwnd, None, r.left, r.top, r.right - r.left, r.bottom - r.top, SWP_NOZORDER | SWP_NOACTIVATE);
                }
                self.layout();
            }
            WM_LBUTTONDOWN => match self.hit_at(lparam) {
                Some(Hit::Main) => self.go(),
                Some(Hit::Switch) => self.flip(),
                _ => {}
            },
            WM_KEYDOWN => match VIRTUAL_KEY(wparam.0 as u16) {
                VK_RETURN => self.go(),
                VK_ESCAPE => self.close(),
                _ => return None,
            },
            WM_DONE => {
                if let Ok(page) = self.done.1.try_recv() {
                    self.page = page;
                    self.redraw();
                    raise(self.hwnd);
                }
            }
            WM_CLOSE => self.close(),
            _ => return None,
        }
        Some(LRESULT(0))
    }

    /// Not in the middle of the work.
    fn close(&self) {
        if !matches!(self.page, Page::Busy(_)) {
            // Posted: destroying the window frees what is running here.
            unsafe {
                let _ = PostMessageW(Some(self.hwnd), WM_LEAVE, WPARAM(0), LPARAM(0));
            }
        }
    }

    fn hit_at(&self, lparam: LPARAM) -> Option<Hit> {
        let x = (lparam.0 & 0xFFFF) as i16 as f32 / self.scale;
        let y = ((lparam.0 >> 16) & 0xFFFF) as i16 as f32 / self.scale;
        self.hits.iter().rev().find(|(r, _)| r.contains(x, y)).map(|(_, h)| *h)
    }

    fn set_folder(&mut self, to: PathBuf) {
        if let Page::Install { dir, .. } = &mut self.page {
            *dir = to;
            self.redraw();
        }
    }

    fn flip(&mut self) {
        match &mut self.page {
            Page::Install { notifications: on, .. } | Page::Remove { data: on, .. } => *on = !*on,
            _ => return,
        }
        self.redraw();
    }

    /// The main button.
    fn go(&mut self) {
        match self.page.clone() {
            Page::Install { dir, notifications } => {
                let busy = if notifications { tr("Installing. Windows asks for your permission for notifications…") } else { tr("Installing…") };
                self.work(busy, move || installed_page(install::install(&dir, notifications)));
            }
            Page::Remove { dir, data } => self.work(tr("Removing. Windows may ask for your permission…"), move || removed_page(install::uninstall(&dir, data), data)),
            Page::Busy(_) => {}
            Page::Done(..) | Page::Trouble(_) => self.close(),
        }
    }

    fn work(&mut self, busy: &'static str, job: impl FnOnce() -> Page + Send + 'static) {
        self.page = Page::Busy(busy);
        self.redraw();
        let (done, to) = (self.done.0.clone(), self.hwnd.0 as isize);
        crate::net::spawn("setup", move || {
            let _ = done.send(job());
            unsafe {
                let _ = PostMessageW(Some(HWND(to as *mut _)), WM_DONE, WPARAM(0), LPARAM(0));
            }
        });
    }

    fn layout(&mut self) {
        let mut r = RECT::default();
        unsafe {
            let _ = GetClientRect(self.hwnd, &mut r);
        }
        if let Err(e) = self.resize(r.right.max(1) as f32, r.bottom.max(1) as f32) {
            log::debug(&format!("setup resize failed: {e}"));
        }
        self.redraw();
    }

    fn resize(&mut self, w: f32, h: f32) -> Result<()> {
        self.surface = self.dev.create_surface(w, h)?;
        let brush = self.dev.compositor.CreateSurfaceBrushWithSurface(&self.surface)?;
        brush.SetStretch(CompositionStretch::None)?;
        brush.SetHorizontalAlignmentRatio(0.0)?;
        brush.SetVerticalAlignmentRatio(0.0)?;
        self.content.SetBrush(&brush)?;
        self.content.SetSize(Vector2 { x: w, y: h })
    }

    fn redraw(&mut self) {
        let mut hits = Vec::new();
        let blur = crate::render::transparency_enabled();
        let res = draw_on(&self.surface, &self.dev.dwrite, &self.text, &theme(), self.scale, |p| {
            if !blur {
                aurora(p, W, H);
            }
            draw(p, &self.page, &mut hits);
        });
        if let Err(e) = res {
            log::debug(&format!("setup draw failed: {e}"));
        }
        self.hits = hits;
    }
}

fn theme() -> Theme {
    let accent = Theme::default().accent;
    Theme { text: WHITE, subtext: faint(0x9E), accent: Rgba(accent.0, accent.1, accent.2, 0xFF), ..Theme::default() }
}

fn draw(p: &mut Painter, page: &Page, hits: &mut Vec<(RectF, Hit)>) {
    draw_head(p);
    let body = RectF { x: PAD, y: 100.0, w: W - 2.0 * PAD, h: H - 100.0 - 76.0 };
    match page {
        Page::Install { dir, notifications } => {
            draw_folder(p, RectF { h: 64.0, ..body }, &dir.to_string_lossy(), hits);
            let r = RectF { y: body.y + 72.0, h: 64.0, ..body };
            draw_switch(p, r, tr("Notifications in the island"), tr("Windows asks for your permission once"), *notifications, hits);
            note(p, tr("It starts with Windows, for this account only."));
        }
        Page::Remove { dir, data } => {
            draw_text(p, body, tr("Remove PixelPerch from this PC?"), &trf("It is in {}", &[&dir.display()]));
            let r = RectF { y: body.y + 84.0, h: 64.0, ..body };
            draw_switch(p, r, tr("Delete settings and history too"), tr("Clipboard history, screenshots and wallpapers"), *data, hits);
        }
        Page::Busy(what) => draw_text(p, body, tr("One moment"), what),
        Page::Done(title, text) => draw_text(p, body, title, text),
        Page::Trouble(text) => draw_text(p, body, tr("That didn't work"), text),
    }
    if let Some(label) = page.button() {
        let st = TextStyle { size: 13.5, weight: 700, color: INK, align: Align::Center, ..TextStyle::default() };
        // At least as wide as before; wider when its word needs it.
        let w = (p.text_width(label, &st).ceil() + 40.0).max(116.0);
        let b = RectF { x: W - PAD - w, y: H - 60.0, w, h: 36.0 };
        let accent = p.theme.accent;
        p.round_rect(b, 18.0, accent);
        p.text(label, b, &st);
        hits.push((b, Hit::Main));
    }
}

fn draw_head(p: &mut Painter) {
    let accent = p.theme.accent;
    // A tiny island as the logo.
    p.round_rect(RectF { x: PAD, y: 38.0, w: 46.0, h: 18.0 }, 9.0, Rgba(0, 0, 0, 0xFF));
    p.circle(PAD + 37.0, 47.0, 3.4, accent);
    let title = TextStyle { size: 22.0, weight: 700, color: WHITE, ..TextStyle::default() };
    p.text("PixelPerch", RectF { x: PAD + 60.0, y: 26.0, w: 240.0, h: 30.0 }, &title);
    let sub = TextStyle { size: 12.0, color: faint(0x96), ..TextStyle::default() };
    p.text(&trf("Version {}", &[&env!("CARGO_PKG_VERSION")]), RectF { x: PAD + 60.0, y: 55.0, w: 240.0, h: 18.0 }, &sub);
}

fn draw_text(p: &mut Painter, r: RectF, title: &str, text: &str) {
    let t = TextStyle { size: 16.0, weight: 700, color: WHITE, ..TextStyle::default() };
    p.text(title, RectF { h: 24.0, ..r }, &t);
    let st = TextStyle { size: 13.0, color: faint(0xC0), ellipsis: false, ..TextStyle::default() };
    // Text stands in the middle of its place: give it just as much as it needs.
    let mut y = r.y + 30.0;
    for part in text.lines() {
        let lines = (p.text_width(part, &st) * 1.04 / r.w).ceil().max(1.0);
        p.text(part, RectF { y, h: lines * LINE, ..r }, &st);
        y += lines * LINE;
    }
}

fn note(p: &mut Painter, text: &str) {
    let st = TextStyle { size: 12.0, color: faint(0x96), ..TextStyle::default() };
    p.text(text, RectF { x: PAD, y: H - 52.0, w: W - 2.0 * PAD - 130.0, h: 20.0 }, &st);
}

/// A card with a label and what stands under it, as in Settings.
fn card(p: &mut Painter, r: RectF, label: &str, text: &str, room: f32) {
    widgets::card(p, r);
    let st = TextStyle { size: 13.5, weight: 600, color: WHITE, ..TextStyle::default() };
    p.text(label, RectF { x: r.x + 18.0, y: r.y + 12.0, w: r.w - 36.0 - room, h: 20.0 }, &st);
    let st = TextStyle { size: 11.5, color: faint(0x96), ..TextStyle::default() };
    p.text(text, RectF { x: r.x + 18.0, y: r.y + 33.0, w: r.w - 36.0 - room, h: 18.0 }, &st);
}

fn draw_folder(p: &mut Painter, r: RectF, dir: &str, hits: &mut Vec<(RectF, Hit)>) {
    let st = TextStyle { size: 12.0, weight: 600, color: WHITE, align: Align::Center, ..TextStyle::default() };
    let w = (p.text_width(tr("Change"), &st).ceil() + 28.0).max(78.0);
    card(p, r, tr("Folder"), dir, w + 12.0);
    let b = RectF { x: r.x + r.w - 18.0 - w, y: r.y + 17.0, w, h: 30.0 };
    p.round_rect(b, 15.0, faint(0x1C));
    p.text(tr("Change"), b, &st);
    hits.push((b, Hit::Folder));
}

fn draw_switch(p: &mut Painter, r: RectF, label: &str, text: &str, on: bool, hits: &mut Vec<(RectF, Hit)>) {
    card(p, r, label, text, 60.0);
    switch(p, r.x + r.w - 18.0, r.y + r.h / 2.0, on);
    hits.push((r, Hit::Switch));
}

#[cfg(test)]
mod tests {
    use super::*;

    fn hits(name: &str, page: &Page) -> Vec<Hit> {
        let mut hits = Vec::new();
        crate::ui::painter::shot::take(name, W as u32, H as u32, |p| {
            aurora(p, W, H);
            draw(p, page, &mut hits);
        });
        assert!(hits.iter().all(|(r, _)| r.x >= 0.0 && r.x + r.w <= W && r.y + r.h <= H));
        hits.into_iter().map(|(_, h)| h).collect()
    }

    /// Run with NP_SHOTS set to look at them.
    #[test]
    fn each_page_offers_what_can_be_done() {
        let dir = PathBuf::from(r"C:\Users\You\AppData\Local\Programs\PixelPerch");
        assert_eq!(hits("setup-install", &Page::Install { dir: dir.clone(), notifications: true }), [Hit::Folder, Hit::Switch, Hit::Main]);
        assert_eq!(hits("setup-remove", &Page::remove(dir)), [Hit::Switch, Hit::Main]);
        assert_eq!(hits("setup-busy", &Page::Busy("Installing…")), []);
        assert_eq!(hits("setup-done", &installed_page(Ok(Some(Outcome::Declined)))), [Hit::Main]);
    }

    #[test]
    fn the_app_runs_even_without_notifications() {
        assert!(matches!(installed_page(Ok(Some(Outcome::Failed("no".into())))), Page::Done(_, t) if t.contains("no. You can do it later")));
        assert!(matches!(installed_page(Err("full".into())), Page::Trouble(t) if t == "full"));
    }
}
