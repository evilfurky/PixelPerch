//! Media sessions from Windows' media controls (GSMTC): every app that shows
//! up in the Windows volume flyout — browser tabs, Spotify, media players.
//!
//! All WinRT work happens on threadpool/MTA threads; the UI thread only gets
//! `AppEvent::Media` snapshots and calls `act` for buttons (non-blocking).

use std::sync::{Arc, Mutex, Weak};

use windows::Foundation::TypedEventHandler;
use windows::Media::Control::{
    GlobalSystemMediaTransportControlsSession as Session,
    GlobalSystemMediaTransportControlsSessionManager as Manager,
    GlobalSystemMediaTransportControlsSessionPlaybackStatus as Status,
};
use windows::Storage::Streams::DataReader;
use windows::Win32::System::Com::{COINIT_MULTITHREADED, CoInitializeEx};
use windows::Win32::System::SystemInformation::{GetSystemTimeAsFileTime, GetTickCount64};
use windows::core::Result;

use super::timeline::{ART_RETRIES, SessionState, art_retry_due, choose_art, held, pick_session, prefer};
use super::{MediaSnapshot, MusicAction};
use crate::events::{AppEvent, EventSender};
use crate::log;

/// The player the island follows (`music.player`, #27); "" = the usual rule.
static PLAYER: Mutex<String> = Mutex::new(String::new());
/// Every player that had a session since PixelPerch started, for Settings.
static SEEN: Mutex<Vec<String>> = Mutex::new(Vec::new());
/// The running service, so a new choice shows at once.
static LIVE: Mutex<Option<Weak<Shared>>> = Mutex::new(None);

/// Follows `player` from now on ("" = the one playing).
pub fn set_player(player: &str) {
    let changed = PLAYER.lock().is_ok_and(|mut p| {
        let changed = *p != player;
        *p = player.to_string();
        changed
    });
    let live = LIVE.lock().ok().and_then(|l| l.clone());
    if let (true, Some(weak)) = (changed, live) {
        let spawned = std::thread::Builder::new().name("music-pick".into()).spawn(move || {
            unsafe {
                let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
            }
            refresh(&weak);
        });
        if let Err(e) = spawned {
            log::debug(&format!("music: {e}"));
        }
    }
}

/// The players seen with music since PixelPerch started, oldest first.
pub fn players_seen() -> Vec<String> {
    SEEN.lock().map(|s| s.clone()).unwrap_or_default()
}

/// Largest thumbnail we read (bytes); art is small, this guards odd sources.
const MAX_ART_BYTES: u32 = 4 * 1024 * 1024;
const TICKS_PER_MS: i64 = 10_000;

struct Tracked {
    session: Session,
    id: String,
    playing: bool,
    last_active_ms: u64,
    tokens: [i64; 3],
}

#[derive(Default)]
struct State {
    manager: Option<Manager>,
    sessions: Vec<Tracked>,
    /// The track the picture is for.
    art_key: Option<(String, String)>,
    art: Option<Arc<Vec<u8>>>,
    /// The last track's picture: a browser gives it a little longer.
    art_before: Option<Arc<Vec<u8>>>,
    /// Late-art lookups made for this track, and whether one is on its way.
    art_tries: u8,
    art_pending: bool,
    last_sent: Option<Option<MediaSnapshot>>,
    /// The player switched to by hand, and when (#261).
    hand: Option<(Session, u64)>,
}

/// Wait between looks for art that arrives after the title.
const ART_RETRY_MS: u64 = 700;

/// The session buttons act on, kept apart so the UI never waits on `State`.
#[derive(Default)]
struct Shown {
    session: Option<Session>,
    start_ticks: i64,
    duration_ms: u64,
}

struct Shared {
    tx: EventSender,
    state: Mutex<State>,
    shown: Mutex<Shown>,
}

pub struct MusicService {
    shared: Arc<Shared>,
}

fn now_ms() -> u64 {
    unsafe { GetTickCount64() }
}

/// Converts a WinRT DateTime (100 ns since 1601, same as FILETIME) to tick ms.
fn datetime_to_tick_ms(universal: i64) -> u64 {
    let ft = unsafe { GetSystemTimeAsFileTime() };
    let now_ft = ((ft.dwHighDateTime as i64) << 32) | ft.dwLowDateTime as i64;
    let now = now_ms();
    if universal <= 0 || universal > now_ft {
        return now;
    }
    now.saturating_sub(((now_ft - universal) / TICKS_PER_MS) as u64)
}

impl MusicService {
    pub fn start(tx: EventSender) -> Self {
        let shared = Arc::new(Shared { tx, state: Mutex::new(State::default()), shown: Mutex::new(Shown::default()) });
        let weak = Arc::downgrade(&shared);
        if let Ok(mut live) = LIVE.lock() {
            *live = Some(weak.clone());
        }
        let spawned = std::thread::Builder::new().name("music".into()).spawn(move || {
            unsafe {
                let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
            }
            if let Err(e) = init(&weak) {
                log::debug(&format!("media sessions unavailable: {e}"));
            }
        });
        if let Err(e) = spawned {
            log::debug(&format!("music thread failed: {e}"));
        }
        MusicService { shared }
    }

    /// Sends a button press to the shown session. Never blocks the caller.
    pub fn act(&self, a: MusicAction) {
        if a == MusicAction::Switch {
            return self.switch();
        }
        let Ok(shown) = self.shared.shown.lock() else { return };
        let Some(s) = &shown.session else { return };
        let r = match a {
            MusicAction::PlayPause => s.TryTogglePlayPauseAsync().map(drop),
            MusicAction::Next => s.TrySkipNextAsync().map(drop),
            MusicAction::Prev => s.TrySkipPreviousAsync().map(drop),
            MusicAction::Seek(f) => {
                let ms = (f.clamp(0.0, 1.0) as f64 * shown.duration_ms as f64) as i64;
                s.TryChangePlaybackPositionAsync(shown.start_ticks + ms * TICKS_PER_MS).map(drop)
            }
            MusicAction::Switch => return,
        };
        if let Err(e) = r {
            log::debug(&format!("media action failed: {e}"));
        }
    }
}

impl MusicService {
    /// Shows the next open player; on its own thread, as it reads them all.
    fn switch(&self) {
        let Some(shown) = self.shared.shown.lock().ok().and_then(|s| s.session.clone()) else { return };
        let weak = Arc::downgrade(&self.shared);
        let spawned = std::thread::Builder::new().name("music-switch".into()).spawn(move || {
            unsafe {
                let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
            }
            let Some(shared) = weak.upgrade() else { return };
            if let Ok(mut st) = shared.state.lock() {
                let at = st.sessions.iter().position(|t| t.session == shown).map_or(0, |i| i + 1);
                let next = st.sessions.get(at).or(st.sessions.first()).map(|t| t.session.clone());
                st.hand = next.map(|s| (s, now_ms()));
            }
            refresh(&weak);
        });
        if let Err(e) = spawned {
            log::debug(&format!("music switch: {e}"));
        }
    }
}

impl Drop for MusicService {
    fn drop(&mut self) {
        if let Ok(mut st) = self.shared.state.lock() {
            for t in st.sessions.drain(..) {
                unsubscribe(&t);
            }
            if let Some(m) = st.manager.take() {
                drop(m);
            }
        }
    }
}

fn init(weak: &Weak<Shared>) -> Result<()> {
    let manager = Manager::RequestAsync()?.join()?;
    let w = weak.clone();
    manager.SessionsChanged(&TypedEventHandler::new(move |_, _| {
        refresh(&w);
        Ok(())
    }))?;
    let w = weak.clone();
    manager.CurrentSessionChanged(&TypedEventHandler::new(move |_, _| {
        refresh(&w);
        Ok(())
    }))?;
    if let Some(shared) = weak.upgrade() {
        if let Ok(mut st) = shared.state.lock() {
            st.manager = Some(manager);
        }
    }
    refresh(weak);
    Ok(())
}

fn subscribe(session: &Session, weak: &Weak<Shared>) -> [i64; 3] {
    let mk = || {
        let w = weak.clone();
        move || refresh(&w)
    };
    let a = mk();
    let b = mk();
    let c = mk();
    [
        session.MediaPropertiesChanged(&TypedEventHandler::new(move |_, _| {
            a();
            Ok(())
        })),
        session.PlaybackInfoChanged(&TypedEventHandler::new(move |_, _| {
            b();
            Ok(())
        })),
        session.TimelinePropertiesChanged(&TypedEventHandler::new(move |_, _| {
            c();
            Ok(())
        })),
    ]
    .map(|r| r.unwrap_or(0))
}

fn unsubscribe(t: &Tracked) {
    let [a, b, c] = t.tokens;
    let _ = t.session.RemoveMediaPropertiesChanged(a);
    let _ = t.session.RemovePlaybackInfoChanged(b);
    let _ = t.session.RemoveTimelinePropertiesChanged(c);
}

fn is_playing(s: &Session) -> bool {
    s.GetPlaybackInfo().and_then(|p| p.PlaybackStatus()).map(|st| st == Status::Playing).unwrap_or(false)
}

/// Re-reads all sessions, picks one, and sends a snapshot if anything changed.
fn refresh(weak: &Weak<Shared>) {
    let Some(shared) = weak.upgrade() else { return };
    let Ok(mut st) = shared.state.lock() else { return };
    let Some(manager) = st.manager.clone() else { return };
    let now = now_ms();

    // Sync the tracked list with the manager's sessions.
    let list: Vec<Session> = manager.GetSessions().map(|v| v.into_iter().collect()).unwrap_or_default();
    let mut kept = Vec::with_capacity(list.len());
    let mut old = std::mem::take(&mut st.sessions);
    for s in list {
        let t = match old.iter().position(|t| t.session == s) {
            Some(i) => old.swap_remove(i),
            None => Tracked {
                id: s.SourceAppUserModelId().map(|h| h.to_string_lossy()).unwrap_or_default(),
                tokens: subscribe(&s, weak),
                session: s,
                playing: false,
                last_active_ms: now,
            },
        };
        kept.push(t);
    }
    for gone in &old {
        unsubscribe(gone);
    }
    for t in &mut kept {
        let playing = is_playing(&t.session);
        if playing && !t.playing {
            t.last_active_ms = now;
        }
        t.playing = playing;
    }
    st.sessions = kept;
    if let Ok(mut seen) = SEEN.lock() {
        for t in &st.sessions {
            if !t.id.is_empty() && !seen.iter().any(|s| s.eq_ignore_ascii_case(&t.id)) {
                seen.push(t.id.clone());
            }
        }
    }

    let current = manager.GetCurrentSession().ok().and_then(|s| st.sessions.iter().position(|t| t.session == s));
    let current_id = current.map(|i| st.sessions[i].id.clone());
    let states: Vec<SessionState> = st
        .sessions
        .iter()
        .map(|t| SessionState { id: t.id.clone(), playing: t.playing, last_active_ms: t.last_active_ms })
        .collect();
    // Prefer exactly Windows' current session object when ids repeat (browser tabs).
    let player = PLAYER.lock().map(|p| p.clone()).unwrap_or_default();
    let hand = st.hand.as_ref().and_then(|(s, since)| held(&states, st.sessions.iter().position(|t| t.session == *s), *since));
    if hand.is_none() {
        st.hand = None;
    }
    let pick = hand.or_else(|| prefer(&states, &player)).or_else(|| {
        pick_session(&states, current_id.as_deref()).map(|i| if !states[i].playing && current.is_some() { current.unwrap_or(i) } else { i })
    });

    let built = pick.and_then(|i| snapshot(&mut st, i));
    if let Ok(mut shown) = shared.shown.lock() {
        *shown = match (&built, pick) {
            (Some((s, start_ticks)), Some(i)) => Shown {
                session: Some(st.sessions[i].session.clone()),
                start_ticks: *start_ticks,
                duration_ms: s.duration_ms,
            },
            _ => Shown::default(),
        };
    }
    let snap = built.map(|(s, _)| s);
    let retry = snap.is_some() && wants_art_retry(&mut st);
    let changed = st.last_sent.as_ref() != Some(&snap);
    if changed {
        st.last_sent = Some(snap.clone());
    }
    drop(st);
    if changed {
        shared.tx.send(AppEvent::Media(snap));
    }
    if retry {
        let w = weak.clone();
        let spawned = std::thread::Builder::new().name("music-art".into()).spawn(move || {
            std::thread::sleep(std::time::Duration::from_millis(ART_RETRY_MS));
            unsafe {
                let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
            }
            if let Some(shared) = w.upgrade()
                && let Ok(mut st) = shared.state.lock()
            {
                st.art_pending = false;
            }
            refresh(&w);
        });
        if let Err(e) = spawned {
            log::debug(&format!("art retry thread failed: {e}"));
            if let Ok(mut st) = shared.state.lock() {
                st.art_pending = false;
            }
        }
    }
}

/// Counts a late-art lookup for the shown track, one at a time.
fn wants_art_retry(st: &mut State) -> bool {
    let due = !st.art_pending && art_retry_due(st.art_tries);
    if due {
        st.art_tries += 1;
        st.art_pending = true;
    }
    due
}

/// Apple Music for Windows puts "Artist — Album" in the artist and leaves
/// the album empty, which hides the song from the lyrics search. Only spaced
/// em or en dashes split it, so a name like "AC-DC" stays whole.
const APPLE_MUSIC_ID: &str = "applemusic";
const APPLE_SEPARATORS: [&str; 2] = [" \u{2014} ", " \u{2013} "];

/// The artist and album, told apart when the app ran them together.
fn artist_and_album(app_id: &str, artist: &str, album: &str) -> (String, String) {
    let whole = (artist.to_string(), album.to_string());
    if !album.is_empty() || !app_id.to_ascii_lowercase().contains(APPLE_MUSIC_ID) {
        return whole;
    }
    APPLE_SEPARATORS
        .iter()
        .find_map(|sep| artist.split_once(sep))
        .map(|(a, b)| (a.trim().to_string(), b.trim().to_string()))
        .filter(|(a, _)| !a.is_empty())
        .unwrap_or(whole)
}

/// Extracts (position_ms, duration_ms, start_ticks) from GSMTC timeline ticks,
/// falling back to MinSeekTime/MaxSeekTime when a player leaves EndTime at 0.
fn parse_timeline(start: i64, end: i64, min_seek: i64, max_seek: i64, pos: i64) -> (u64, u64, i64) {
    let (origin, finish) = if end > start {
        (start, end)
    } else if max_seek > min_seek {
        (min_seek, max_seek)
    } else if max_seek > 0 {
        (0, max_seek)
    } else {
        (start, end)
    };
    let pos_ms = ((pos - origin).max(0) / TICKS_PER_MS) as u64;
    let dur_ms = ((finish - origin).max(0) / TICKS_PER_MS) as u64;
    (pos_ms, dur_ms, origin)
}

fn snapshot(st: &mut State, i: usize) -> Option<(MediaSnapshot, i64)> {
    let t = &st.sessions[i];
    let props = t.session.TryGetMediaPropertiesAsync().ok()?.join().ok()?;
    let title = props.Title().map(|h| h.to_string_lossy()).unwrap_or_default();
    let artist = props.Artist().map(|h| h.to_string_lossy()).unwrap_or_default();
    let album = props.AlbumTitle().map(|h| h.to_string_lossy()).unwrap_or_default();
    let (artist, album) = artist_and_album(&t.id, &artist, &album);
    let info = t.session.GetPlaybackInfo().ok();
    let raw_rate = info.as_ref().and_then(|p| p.PlaybackRate().ok()).and_then(|r| r.Value().ok()).unwrap_or(1.0);
    let rate = if raw_rate.is_finite() && raw_rate > 0.0 { raw_rate } else { 1.0 };
    // Only a clear no: a player that doesn't say keeps a bar to drag.
    let no_seek = info.as_ref().and_then(|p| p.Controls().ok()).and_then(|c| c.IsPlaybackPositionEnabled().ok()) == Some(false);
    let (position_ms, duration_ms, start_ticks, updated_at_ms) = match t.session.GetTimelineProperties() {
        Ok(tl) => {
            let start = tl.StartTime().map(|d| d.duration).unwrap_or(0);
            let end = tl.EndTime().map(|d| d.duration).unwrap_or(0);
            let min_seek = tl.MinSeekTime().map(|d| d.duration).unwrap_or(0);
            let max_seek = tl.MaxSeekTime().map(|d| d.duration).unwrap_or(0);
            let pos = tl.Position().map(|d| d.duration).unwrap_or(0);
            let upd = tl.LastUpdatedTime().map(|d| d.universal_time).unwrap_or(0);
            let (pos_ms, dur_ms, origin) = parse_timeline(start, end, min_seek, max_seek, pos);
            (pos_ms, dur_ms, origin, datetime_to_tick_ms(upd))
        }
        Err(_) => (0, 0, 0, now_ms()),
    };
    let playing = t.playing;
    let app_id = t.id.clone();

    let key = (title.clone(), artist.clone());
    if st.art_key.as_ref() != Some(&key) {
        st.art_before = st.art.take().or(st.art_before.take());
        st.art_key = Some(key);
        st.art_tries = 0;
    }
    // Apps often send the title first and the thumbnail a moment later, so
    // it is read again until the last late look.
    if st.art_tries <= ART_RETRIES {
        let settled = st.art_tries == ART_RETRIES && !st.art_pending;
        let read = read_thumbnail(&props).map(Arc::new);
        st.art = choose_art(read, st.art.take(), st.art_before.as_ref(), settled);
        if settled {
            st.art_tries += 1;
        }
    }
    Some((
        MediaSnapshot {
            app_id,
            title,
            artist,
            album,
            playing,
            position_ms,
            duration_ms,
            updated_at_ms,
            rate,
            art: st.art.clone(),
            no_seek,
            player: i,
            players: st.sessions.len(),
        },
        start_ticks,
    ))
}

fn read_thumbnail(props: &windows::Media::Control::GlobalSystemMediaTransportControlsSessionMediaProperties) -> Option<Vec<u8>> {
    let stream = props.Thumbnail().ok()?.OpenReadAsync().ok()?.join().ok()?;
    let size = stream.Size().ok()?;
    if size == 0 || size > MAX_ART_BYTES as u64 {
        return None;
    }
    let reader = DataReader::CreateDataReader(&stream.GetInputStreamAt(0).ok()?).ok()?;
    let n = reader.LoadAsync(size as u32).ok()?.join().ok()?;
    let mut buf = vec![0u8; n as usize];
    reader.ReadBytes(&mut buf).ok()?;
    Some(buf)
}

#[cfg(test)]
mod tests {
    use super::*;

    const APPLE: &str = "AppleInc.AppleMusicWin_nzyj5cx40ttqa!App";

    #[test]
    fn timeline_falls_back_to_seek_bounds_when_end_time_is_zero() {
        assert_eq!(parse_timeline(0, 0, 0, 180_000 * TICKS_PER_MS, 45_000 * TICKS_PER_MS), (45_000, 180_000, 0));
        assert_eq!(parse_timeline(10 * TICKS_PER_MS, 100 * TICKS_PER_MS, 0, 0, 40 * TICKS_PER_MS), (30, 90, 10 * TICKS_PER_MS));
        assert_eq!(parse_timeline(0, 0, 0, 0, 0), (0, 0, 0));
    }

    #[test]
    fn apple_music_artist_and_album_are_told_apart() {
        // Apple Music for Windows sends "Artist — Album" as the artist and
        // leaves the album empty.
        let got = artist_and_album(APPLE, "Queen \u{2014} A Night at the Opera", "");
        assert_eq!(got, ("Queen".to_string(), "A Night at the Opera".to_string()));
        let got = artist_and_album(APPLE, "Queen \u{2013} Jazz", "");
        assert_eq!(got, ("Queen".to_string(), "Jazz".to_string()));
    }

    #[test]
    fn other_artists_and_apps_are_left_as_they_are() {
        let keep = |id: &str, a: &str, b: &str| artist_and_album(id, a, b) == (a.to_string(), b.to_string());
        assert!(keep(APPLE, "AC-DC", ""));
        assert!(keep(APPLE, "Queen \u{2014} Live", "Live Killers"));
        assert!(keep("Spotify.exe", "Queen \u{2014} Jazz", ""));
    }
}
