//! The Music tab while nothing plays: a record at rest, what played last,
//! and where to start something.

use std::path::PathBuf;

use crate::i18n::{tr, trf};
use windows::Foundation::Numerics::Vector2;
use windows::Win32::Graphics::Direct2D::ID2D1Bitmap1;

use crate::config::Rgba;
use crate::layout::RectF;
use crate::music::panel::app_name;
use crate::render::device::RenderDevice;
use crate::taskbar::icons::{opens, shell_icon};
use crate::taskbar::pins;
use crate::ui::brand::{Brand, Brands};
use crate::ui::hit::{Action, HitRegion};
use crate::ui::painter::{Painter, TextStyle};

const DISC_R: f32 = 73.0;
const LABEL_R: f32 = 27.0;
const HOLE_R: f32 = 3.5;
/// Grooves, as parts of the record's radius.
const GROOVES: [f32; 6] = [0.46, 0.55, 0.64, 0.73, 0.83, 0.93];
const VINYL: Rgba = Rgba(0x10, 0x10, 0x13, 0xF2);
/// From the record's middle to the arm beside it.
const ARM_X: f32 = DISC_R + 17.0;
const TEXT_GAP: f32 = 22.0;

const PILL_H: f32 = 32.0;
const PILL_PAD: f32 = 11.0;
const PILL_ICON: f32 = 16.0;
const PILL_GAP: f32 = 8.0;
const PILL_ALPHA: u8 = 0x1C;
const PILLS: usize = 3;
const ICON_PX: i32 = 32;
const GLYPH_APP: char = '\u{E8D6}';

/// Music apps, by the names Windows gives them.
const APPS: [(&str, &str); 4] = [
    ("Spotify", r"shell:AppsFolder\SpotifyAB.SpotifyMusic_zpdnekdrzrea0!Spotify"),
    ("Spotify", r"shell:AppsFolder\Spotify"),
    ("Apple Music", r"shell:AppsFolder\AppleInc.AppleMusicWin_nzyj5cx40ttqa!App"),
    ("Media Player", r"shell:AppsFolder\Microsoft.ZuneMusic_8wekyb3d8bbwe!Microsoft.ZuneMusic"),
];
const YOUTUBE_MUSIC: &str = "https://music.youtube.com/";
const YOUTUBE: &str = "https://www.youtube.com/";
const SITES: [(&str, &str); 2] = [("YouTube Music", YOUTUBE_MUSIC), ("YouTube", YOUTUBE)];
const APPS_FOLDER: &str = "shell:AppsFolder\\";

/// Somewhere to start something.
pub struct Place {
    name: Option<String>,
    pub target: String,
    icon: Option<ID2D1Bitmap1>,
}

/// What the followed player's button opens: its Applications folder entry,
/// or a pinned shortcut for the same program. A player named only by its exe
/// (ytm-rs.exe) has no entry there; its pin does.
fn player_target(player: &str, pinned: &[String], there: impl Fn(&str) -> bool) -> Option<String> {
    if player.is_empty() {
        return None;
    }
    let app = format!("{APPS_FOLDER}{player}");
    if there(&app) {
        return Some(app);
    }
    if there(player) {
        return Some(player.to_string());
    }
    pinned.iter().find(|e| same_program(e, player) && there(e)).cloned()
}

/// Whether a pin opens the program `player` names, by app id or exe name.
fn same_program(entry: &str, player: &str) -> bool {
    let k = pins::keys_for(entry);
    let name = |p: &str| std::path::Path::new(p).file_name().map(|n| n.to_string_lossy().to_lowercase());
    k.aumid.as_deref().is_some_and(|a| a.eq_ignore_ascii_case(player))
        || match (k.exe.as_deref().and_then(name), name(player)) {
            (Some(a), Some(b)) => a == b,
            _ => false,
        }
}

/// What to offer: the player the island follows (or one music app that is on
/// this PC), then websites, which work on every PC.
fn choose(there: impl Fn(&str) -> bool, player: &str, pinned: &[String]) -> Vec<(String, String)> {
    let followed = player_target(player, pinned, &there).map(|t| (app_name(player), t));
    let app = followed.or_else(|| APPS.into_iter().find(|(_, t)| there(t)).map(|(n, t)| (n.to_string(), t.to_string())));
    app.into_iter().chain(SITES.iter().map(|(n, t)| (n.to_string(), t.to_string()))).take(PILLS).collect()
}

/// Spotify from its website, as it names itself to Windows.
const SPOTIFY: &str = "Spotify.exe";
/// Start menu entries looked through before giving up.
const SHORTCUTS: usize = 2000;

/// The Start menu shortcut named like a player that is known only by its
/// program ("Spotify.exe": "Spotify.lnk"). What it opens is checked later.
fn shortcut_in(folders: Vec<PathBuf>, player: &str) -> Option<String> {
    let stem = player.rsplit(['\\', '/']).next()?;
    let wanted = stem.get(..stem.len().checked_sub(4)?).filter(|_| stem.to_ascii_lowercase().ends_with(".exe"))?;
    let mut left = SHORTCUTS;
    let mut folders = folders;
    while let Some(dir) = folders.pop() {
        for entry in std::fs::read_dir(dir).into_iter().flatten().flatten() {
            left = left.checked_sub(1)?;
            let path = entry.path();
            if entry.file_type().is_ok_and(|t| t.is_dir()) {
                folders.push(path);
            } else if path.extension().is_some_and(|x| x.eq_ignore_ascii_case("lnk")) && path.file_stem().is_some_and(|s| s.eq_ignore_ascii_case(wanted)) {
                return Some(path.to_string_lossy().into_owned());
            }
        }
    }
    None
}

fn start_menu(player: &str) -> Option<String> {
    let folder = |var: &str| Some(PathBuf::from(std::env::var_os(var)?).join(r"Microsoft\Windows\Start Menu\Programs"));
    shortcut_in(["ProgramData", "APPDATA"].into_iter().filter_map(folder).collect(), player)
}

pub fn places(dev: &RenderDevice, player: &str, pinned: &[String], icons_only: bool) -> Vec<Place> {
    let mut known = pinned.to_vec();
    let mut player = player;
    // Neither the Applications folder nor the pins know every player: Spotify
    // from its website is only in the Start menu (#261).
    if player.is_empty() && !APPS.iter().any(|(n, t)| *n == "Spotify" && opens(t)) {
        if let Some(link) = start_menu(SPOTIFY) {
            known.push(link);
            player = SPOTIFY;
        }
    } else if !player.is_empty() && player_target(player, &known, opens).is_none() {
        known.extend(start_menu(player));
    }
    choose(opens, player, &known)
        .into_iter()
        .map(|(name, target)| Place {
            icon: if logo(&target).is_some() { None } else { shell_icon(dev, &target, ICON_PX).ok() },
            name: (!icons_only).then_some(name),
            target,
        })
        .collect()
}

/// A website's logo; apps bring their own icon.
fn logo(target: &str) -> Option<Brand> {
    match target {
        YOUTUBE_MUSIC => Some(Brand::YouTubeMusic),
        YOUTUBE => Some(Brand::YouTube),
        _ => None,
    }
}

/// What played last, until the app is closed.
#[derive(Clone)]
pub struct Last {
    pub title: String,
    pub artist: String,
    pub art: Option<ID2D1Bitmap1>,
}

fn second_line(last: Option<&Last>) -> String {
    match last {
        Some(l) if !l.title.is_empty() && !l.artist.is_empty() => trf("Last: {} · {}", &[&l.title, &l.artist]),
        Some(l) if !l.title.is_empty() => trf("Last: {}", &[&l.title]),
        _ => tr("Whatever you start shows up here").into(),
    }
}

fn at(cx: f32, cy: f32, r: f32, turn: f32) -> Vector2 {
    let a = turn * std::f32::consts::TAU;
    Vector2 { x: cx + r * a.cos(), y: cy + r * a.sin() }
}

fn arc(cx: f32, cy: f32, r: f32, from: f32, to: f32) -> Vec<Vector2> {
    const STEPS: usize = 72;
    (0..=STEPS).map(|i| at(cx, cy, r, from + (to - from) * i as f32 / STEPS as f32)).collect()
}

/// A record, its label the last track's picture.
fn draw_record(p: &mut Painter, cx: f32, cy: f32, art: Option<&ID2D1Bitmap1>) {
    let theme = p.theme.clone();
    let light = |a: u8| Rgba(theme.text.0, theme.text.1, theme.text.2, a);
    p.circle(cx, cy, DISC_R, VINYL);
    // Light falling across it, from two sides.
    for (from, to, a) in [(0.60, 0.70, 0x10), (0.62, 0.68, 0x10), (0.10, 0.20, 0x0C), (0.12, 0.18, 0x0C)] {
        let mut wedge = arc(cx, cy, DISC_R - 1.0, from, to);
        wedge.push(Vector2 { x: cx, y: cy });
        p.fill_polygon(&wedge, light(a));
    }
    for g in GROOVES {
        p.stroke(&arc(cx, cy, DISC_R * g, 0.0, 1.0), 1.0, light(0x12));
    }
    p.stroke(&arc(cx, cy, DISC_R - 0.5, 0.0, 1.0), 1.0, light(0x2A));
    let label = RectF { x: cx - LABEL_R, y: cy - LABEL_R, w: 2.0 * LABEL_R, h: 2.0 * LABEL_R };
    match art {
        Some(bmp) => p.image(bmp, label, LABEL_R),
        None => {
            p.circle(cx, cy, LABEL_R, theme.accent);
            p.stroke(&arc(cx, cy, LABEL_R * 0.66, 0.0, 1.0), 1.0, Rgba(0, 0, 0, 0x38));
        }
    }
    p.circle(cx, cy, HOLE_R, VINYL);
}

/// The arm, put aside: the record isn't playing.
fn draw_arm(p: &mut Painter, x: f32, cy: f32) {
    let theme = p.theme.clone();
    let metal = Rgba(theme.text.0, theme.text.1, theme.text.2, 0xB0);
    let (top, bottom) = (cy - DISC_R + 12.0, cy + DISC_R - 34.0);
    p.circle(x, top, 8.0, Rgba(metal.0, metal.1, metal.2, 0x30));
    p.stroke(&[Vector2 { x, y: top }, Vector2 { x, y: bottom }, Vector2 { x: x - 5.0, y: bottom + 14.0 }], 2.5, metal);
    p.circle(x, top, 3.5, metal);
    p.stroke(&[Vector2 { x: x - 5.0, y: bottom + 14.0 }, Vector2 { x: x - 8.5, y: bottom + 24.0 }], 6.0, metal);
}

fn draw_pills(p: &mut Painter, r: RectF, places: &[Place], brands: &mut Brands, hits: &mut Vec<HitRegion>) {
    let theme = p.theme.clone();
    let st = TextStyle { size: 12.5, weight: 600, color: theme.text, ..TextStyle::default() };
    let mut x = r.x;
    for (i, place) in places.iter().enumerate() {
        let label = place.name.as_deref().map(|n| (n, p.text_width(n, &st).ceil() + 1.0));
        let pill = RectF { x, y: r.y, w: PILL_PAD * 2.0 + PILL_ICON + label.map_or(0.0, |(_, w)| w + 7.0), h: PILL_H };
        if pill.x + pill.w > r.x + r.w {
            break;
        }
        p.round_rect(pill, PILL_H / 2.0, Rgba(theme.text.0, theme.text.1, theme.text.2, PILL_ALPHA));
        let icon = RectF { x: x + PILL_PAD, y: r.y + (PILL_H - PILL_ICON) / 2.0, w: PILL_ICON, h: PILL_ICON };
        match (&place.icon, logo(&place.target)) {
            (Some(bmp), _) => p.scaled_image(bmp, icon),
            (None, Some(b)) => brands.draw(p, b, icon),
            (None, None) => p.icon(GLYPH_APP, icon, 13.0, theme.subtext),
        }
        if let Some((name, w)) = label {
            p.text(name, RectF { x: icon.x + PILL_ICON + 7.0, w, ..pill }, &st);
        }
        hits.push(HitRegion { rect: pill, action: Action::Listen(i), drag: false });
        x += pill.w + PILL_GAP;
    }
}

pub fn draw(p: &mut Painter, area: RectF, last: Option<&Last>, places: &[Place], brands: &mut Brands, hits: &mut Vec<HitRegion>) {
    let theme = p.theme.clone();
    let (cx, cy) = ((area.x + 8.0 + DISC_R).round(), (area.y + area.h / 2.0).round());
    draw_record(p, cx, cy, last.and_then(|l| l.art.as_ref()));
    draw_arm(p, cx + ARM_X, cy);
    let x = cx + ARM_X + TEXT_GAP;
    let text = RectF { x, y: cy, w: area.x + area.w - x, h: 0.0 };
    let title = TextStyle { size: 20.0, weight: 700, color: theme.text, ..TextStyle::default() };
    p.text(tr("Nothing playing"), RectF { y: cy - 52.0, h: 28.0, ..text }, &title);
    let sub = TextStyle { size: 12.5, color: theme.subtext, ..TextStyle::default() };
    p.text(&second_line(last), RectF { y: cy - 23.0, h: 18.0, ..text }, &sub);
    draw_pills(p, RectF { y: cy + 13.0, h: PILL_H, ..text }, places, brands, hits);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn one_installed_app_then_websites() {
        let names = |there: fn(&str) -> bool, player: &str| choose(there, player, &[]).into_iter().map(|p| p.0).collect::<Vec<_>>();
        assert_eq!(names(|_| true, ""), ["Spotify", "YouTube Music", "YouTube"]);
        assert_eq!(names(|t| t.contains("Zune"), ""), ["Media Player", "YouTube Music", "YouTube"]);
        assert_eq!(names(|_| false, ""), ["YouTube Music", "YouTube"]);
    }

    #[test]
    fn the_followed_player_takes_the_app_slot() {
        let names = |there: fn(&str) -> bool, player: &str| choose(there, player, &[]).into_iter().map(|p| p.0).collect::<Vec<_>>();
        let zune = "Microsoft.ZuneMusic_8wekyb3d8bbwe!Microsoft.ZuneMusic";
        assert_eq!(names(|_| true, zune), ["Media Player", "YouTube Music", "YouTube"]);
        // One that Windows doesn't know is left out; the usual app takes its place.
        assert_eq!(names(|t| t.contains("Zune"), "Gone.App!X"), ["Media Player", "YouTube Music", "YouTube"]);
    }

    #[test]
    fn a_player_named_by_its_exe_is_found_through_its_pin() {
        let exe = r"C:\Apps\ytm-rs\ytm-rs.exe".to_string();
        let pin = [exe.clone()];
        // No Applications folder entry for it, but the pin opens it.
        let names: Vec<String> = choose(|t| t == exe, "ytm-rs.exe", &pin).into_iter().map(|p| p.0).collect();
        assert_eq!(names, ["Ytm-rs", "YouTube Music", "YouTube"]);
        // Without that pin, the usual app is offered instead.
        let first = choose(|t| t == exe, "ytm-rs.exe", &[]).into_iter().next().map(|p| p.0);
        assert_eq!(first.as_deref(), Some("YouTube Music"));
    }

    #[test]
    fn a_player_only_in_the_start_menu_is_found_by_its_name() {
        let d = std::env::temp_dir().join(format!("np-start-{}", std::process::id()));
        std::fs::create_dir_all(d.join("Music")).unwrap();
        std::fs::write(d.join("Uninstall Spotify.lnk"), "").unwrap();
        std::fs::write(d.join("Music").join("spotify.lnk"), "").unwrap();
        let find = |player: &str| shortcut_in(vec![d.clone()], player);
        let link = d.join("Music").join("spotify.lnk").to_string_lossy().into_owned();
        assert_eq!(find("Spotify.exe"), Some(link.clone()));
        assert_eq!(find(r"C:\Apps\Spotify.exe"), Some(link));
        // App ids and other programs have nothing there.
        assert_eq!(find("SpotifyAB.SpotifyMusic_zpdnekdrzrea0!Spotify"), None);
        assert_eq!((find("vlc.exe"), find("exe"), find("")), (None, None, None));
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn says_what_played_last() {
        let last = |title: &str, artist: &str| Last { title: title.into(), artist: artist.into(), art: None };
        assert_eq!(second_line(Some(&last("Song", "Band"))), "Last: Song · Band");
        assert_eq!(second_line(Some(&last("Video", ""))), "Last: Video");
        assert_eq!(second_line(None), "Whatever you start shows up here");
    }

    #[test]
    fn a_button_without_a_name_is_only_its_icon() {
        let places = vec![
            Place { name: Some("YouTube Music".into()), target: YOUTUBE_MUSIC.into(), icon: None },
            Place { name: None, target: YOUTUBE.into(), icon: None },
        ];
        let mut hits = Vec::new();
        crate::ui::painter::shot::take("music-pills", 528, PILL_H as u32, |p| {
            draw_pills(p, RectF { x: 0.0, y: 0.0, w: 528.0, h: PILL_H }, &places, &mut Brands::default(), &mut hits)
        });
        assert_eq!(hits[1].rect.w, PILL_PAD * 2.0 + PILL_ICON);
        assert!(hits[0].rect.w > hits[1].rect.w);
    }

    #[test]
    fn every_place_can_be_clicked() {
        let places: Vec<Place> = choose(|_| true, "", &[]).into_iter().map(|(name, target)| Place { name: Some(name), target, icon: None }).collect();
        let mut hits = Vec::new();
        crate::ui::painter::shot::take("music-empty", 528, 202, |p| draw(p, RectF { x: 0.0, y: 0.0, w: 528.0, h: 202.0 }, None, &places, &mut Brands::default(), &mut hits));
        assert_eq!(hits.iter().map(|h| h.action.clone()).collect::<Vec<_>>(), [Action::Listen(0), Action::Listen(1), Action::Listen(2)]);
    }
}
