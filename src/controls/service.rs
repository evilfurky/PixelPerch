//! Runs every control on its own thread (WMI, DDC/CI and radios can take
//! tens of milliseconds) and reports the state back as `AppEvent::Controls`.
//! It only exists while the Quick Controls tab is open.

use std::cell::Cell;
use std::mem::discriminant;
use std::sync::Arc;
use std::sync::mpsc::{Receiver, RecvTimeoutError, Sender, channel};
use std::time::{Duration, Instant};

use windows::Win32::System::Com::{COINIT_MULTITHREADED, CoInitializeEx};

use super::audio::{AppVolume, Audio, Output, set_default_output};
use super::display::{Display, Screen};
use super::radios::{Kind, Radios};
use super::access::{self, AccessItem, AccessState};
use super::bluetooth::{self, BtDevice};
use super::project::{self, ProjectMode};
use super::wifi::{LOCATION_OFF, NEEDS_PASSWORD, Wifi, WifiNet};
use super::{network, nightlight, radios, system};
use crate::i18n::{tr, trf};
use crate::events::{AppEvent, EventSender};
use crate::log;
use crate::support::Support;
use crate::taskmgr::sys::ProcReader;

#[derive(Clone, Debug, PartialEq)]
pub enum ControlAction {
    Volume(f32),
    /// One app's level: its program, 0..=1.
    AppVolume(String, f32),
    /// Mute or unmute one app's audio session by its program key.
    AppMute(String, bool),
    SpeakerMute(bool),
    OutputDevice(String),
    MicMute(bool),
    Brightness(f32),
    /// The brightness slider goes on to the next screen (#36).
    SwitchScreen,
    Wifi(bool),
    Bluetooth(bool),
    Airplane(bool),
    NightLight(bool),
    Focus(bool),
    Hotspot(bool),
    Nearby(bool),
    EnergySaver(bool),
    LiveCaptions(bool),
    /// Open a Windows page or flyout.
    Open(&'static str),
    /// Press a shortcut (Win+K cast, Win+P project).
    Keys(&'static [u16]),
    /// The Wi-Fi or Bluetooth list opened (it's kept fresh) or closed.
    Detail(Option<DetailKind>),
    Rescan,
    WifiConnect(WifiNet),
    WifiDisconnect,
    /// Connect (true) or disconnect a paired headphone/speaker by address.
    BtConnect(String, bool),
    Access(AccessItem, bool),
    Project(ProjectMode),
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum DetailKind {
    Wifi,
    Bluetooth,
    Accessibility,
    Project,
    Cast,
}

/// Everything the tab shows. `None` means the PC doesn't have that control.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct ControlsState {
    pub volume: Option<(f32, bool)>,
    pub outputs: Vec<Output>,
    /// The apps playing sound, each with its own level.
    pub apps: Vec<AppVolume>,
    pub mic_muted: Option<bool>,
    /// The chosen screen's brightness.
    pub brightness: Option<f32>,
    /// The screen the brightness slider changes, and how many can change.
    pub screen: Option<Screen>,
    pub screens: usize,
    pub wifi: Option<bool>,
    pub wifi_name: Option<String>,
    pub bluetooth: Option<bool>,
    /// The connected device's name and battery, while Bluetooth is on (#36).
    pub bt_connected: Option<(String, Option<u8>)>,
    pub airplane: Option<bool>,
    pub energy_saver: Option<bool>,
    pub live_captions: bool,
    pub night_light: Option<bool>,
    pub focus: Option<bool>,
    pub hotspot: Option<bool>,
    pub nearby: Option<bool>,
    /// (percent, charging); None on a PC without a battery.
    pub battery: Option<(u8, bool)>,
    /// The open list's rows (empty while no list is open).
    pub networks: Vec<WifiNet>,
    pub bt_devices: Vec<BtDevice>,
    pub access: AccessState,
    pub project: Option<ProjectMode>,
    pub cast_targets: Vec<String>,
    /// The open list has been read at least once.
    pub list_ready: bool,
    /// Windows has been asked for the page's list for long and not answered
    /// yet (its own Bluetooth page may be stuck too).
    pub list_slow: bool,
    /// How many of the panel's actions this already shows.
    pub answered: u64,
    /// Set when the last action could not be done.
    pub error: Option<String>,
}

/// Drops all but the newest value of each slider and switch, so a fast drag
/// applies only the latest position, and fast clicks only the last one.
pub fn coalesce(actions: Vec<ControlAction>) -> Vec<ControlAction> {
    use ControlAction as A;
    let mut out: Vec<A> = Vec::new();
    for a in actions {
        let same = |b: &A| discriminant(&a) == discriminant(b);
        let switch = matches!(
            a,
            A::SpeakerMute(_) | A::MicMute(_) | A::Wifi(_) | A::Bluetooth(_) | A::Airplane(_) | A::NightLight(_) | A::Focus(_)
                | A::Hotspot(_) | A::Nearby(_) | A::EnergySaver(_) | A::LiveCaptions(_)
        );
        if let A::AppVolume(key, _) = &a {
            out.retain(|b| !matches!(b, A::AppVolume(k, _) if k == key));
        } else if let A::AppMute(key, _) = &a {
            out.retain(|b| !matches!(b, A::AppMute(k, _) if k == key));
        } else if matches!(a, A::Volume(_) | A::Brightness(_)) {
            out.retain(|b| !same(b));
        } else if switch && out.last().is_some_and(same) {
            // Only neighbours: Wi-Fi before airplane mode isn't Wi-Fi after it.
            out.pop();
        }
        out.push(a);
    }
    out
}

/// While the tab is open, state is re-read this often so changes made
/// elsewhere (the keyboard, Windows quick settings) show up.
const REFRESH_MS: u64 = 2000;
/// How often, and how far apart, a Wi-Fi list that fails is asked again.
const WIFI_TRIES: u32 = 6;
const WIFI_RETRY_MS: u64 = 1000;
/// While Windows is still busy with a list.
const WAITING_MS: u64 = 250;
/// Windows usually has a list at once.
const LIST_MS: u64 = 100;
/// After this long without a list, the page says so (ms).
const SLOW_MS: u64 = 6000;
/// How long Windows may take to switch something, and how often to look.
const SWITCH_MS: u64 = 3000;
const LOOK_MS: u64 = 100;
/// An open Wi-Fi list rescans this often (a scan takes a few seconds).
const RESCAN_SECS: u64 = 10;

pub struct Service {
    cmd: Sender<ControlAction>,
    sent: Cell<u64>,
}

impl Service {
    pub fn start(tx: EventSender) -> Service {
        let (cmd, rx) = channel();
        let spawned = std::thread::Builder::new().name("controls".into()).spawn(move || {
            unsafe {
                let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
            }
            run(&tx, &rx);
        });
        if let Err(e) = spawned {
            log::debug(&format!("controls thread failed to start: {e}"));
        }
        Service { cmd, sent: Cell::new(0) }
    }

    pub fn act(&self, a: ControlAction) {
        if self.cmd.send(a).is_ok() {
            self.sent.set(self.sent.get() + 1);
        }
    }

    /// `s` is from before the last click: a newer one is on its way.
    pub fn is_old(&self, s: &ControlsState) -> bool {
        s.answered < self.sent.get()
    }
}

struct Devices {
    audio: Option<Audio>,
    display: Display,
    radios: Radios,
    procs: ProcReader,
    brightness: Option<f32>,
    detail: Option<DetailKind>,
    wifi: Option<Arc<Wifi>>,
    /// The list Windows was asked for.
    asked: Option<(DetailKind, Receiver<List>)>,
    /// When it was asked.
    asked_at: Option<Instant>,
    last_scan: Option<Instant>,
    networks: Vec<WifiNet>,
    bt: Vec<BtDevice>,
    access: AccessState,
    project: Option<ProjectMode>,
    cast: Vec<String>,
    list_ready: bool,
    list_slow: bool,
    /// Why the open page's list couldn't be read (e.g. location is off).
    list_error: Option<String>,
    /// The connected device's battery as last found (its address, the
    /// battery), filled in by a thread of its own, and when it was asked.
    bt_battery: Arc<std::sync::Mutex<Option<(String, Option<u8>)>>>,
    bt_asked: Option<(String, Instant)>,
    /// A battery search is on its way: no second one on top of it.
    bt_busy: Arc<std::sync::atomic::AtomicBool>,
    /// Pages whose list Windows has given once: opened again, it shows at
    /// once while Windows is asked again (after Bluetooth is turned on that
    /// takes up to half a minute).
    known: Vec<DetailKind>,
}

/// A battery search's answer: a search that found nothing keeps the last
/// good reading of the same device, rather than making it blink away.
fn battery_after(last: Option<(String, Option<u8>)>, address: String, found: Option<u8>) -> Option<(String, Option<u8>)> {
    let kept = last.filter(|(a, _)| *a == address).and_then(|(_, p)| p);
    Some((address, found.or(kept)))
}

/// How often a connected device's battery is asked again.
const BT_BATTERY_SECS: u64 = 60;

impl Devices {
    /// The connected Bluetooth device and its battery when known. The
    /// battery is asked on another thread when the device changes, and
    /// again each minute.
    fn connected_device(&mut self) -> Option<(String, Option<u8>)> {
        let (address, name) = bluetooth::connected()?;
        let stale = self.bt_asked.as_ref().is_none_or(|(a, at)| *a != address || at.elapsed().as_secs() >= BT_BATTERY_SECS);
        if stale && !self.bt_busy.swap(true, std::sync::atomic::Ordering::AcqRel) {
            self.bt_asked = Some((address.clone(), Instant::now()));
            let (slot, busy, asked) = (self.bt_battery.clone(), self.bt_busy.clone(), address.clone());
            crate::net::spawn("controls-battery", move || {
                let pct = bluetooth::battery_of(&asked);
                if let Ok(mut s) = slot.lock() {
                    *s = battery_after(s.take(), asked, pct);
                }
                busy.store(false, std::sync::atomic::Ordering::Release);
            });
        }
        let battery = self.bt_battery.lock().ok().and_then(|s| s.as_ref().filter(|(a, _)| *a == address).and_then(|(_, p)| *p));
        Some((name, battery))
    }

    fn wifi(&mut self) -> Option<&Arc<Wifi>> {
        if self.wifi.is_none() {
            self.wifi = Wifi::open().map(Arc::new);
        }
        self.wifi.as_ref()
    }

    /// Re-reads the open page; `force` rescans Wi-Fi now.
    fn refresh_list(&mut self, force: bool) {
        match self.detail {
            Some(DetailKind::Accessibility) => self.access = access::read(&mut self.procs),
            Some(DetailKind::Project) => self.project = project::current(),
            Some(kind) => {
                if let Some(list) = self.ask(kind, force) {
                    self.take(list);
                    self.list_ready = true;
                }
                return;
            }
            None => return,
        }
        self.list_ready = true;
    }

    /// Asks Windows for a page's list on a thread of its own: that can take
    /// long, and for Wi-Fi Windows may first ask the user for permission. The
    /// switches don't wait for it. None: not there yet.
    fn ask(&mut self, kind: DetailKind, force: bool) -> Option<List> {
        if self.asked.as_ref().is_none_or(|(k, _)| *k != kind) {
            let job = self.reader(kind, force)?;
            let (tx, rx) = channel();
            log::debug(&format!("{kind:?} list asked"));
            crate::net::spawn("controls-list", move || {
                let at = Instant::now();
                let list = job();
                // A count only: the names are the user's.
                log::debug(&format!("{kind:?} list took {} ms, {} found", at.elapsed().as_millis(), list.len()));
                let _ = tx.send(list);
            });
            self.asked = Some((kind, rx));
            self.asked_at = Some(Instant::now());
        }
        let got = self.asked.as_ref()?.1.recv_timeout(Duration::from_millis(LIST_MS));
        if matches!(got, Err(RecvTimeoutError::Timeout)) {
            // Still waiting: an answer that comes late is still taken.
            self.list_slow = self.asked_at.is_some_and(|t| t.elapsed() >= Duration::from_millis(SLOW_MS));
            return None;
        }
        self.asked = None;
        self.list_slow = false;
        got.ok()
    }

    fn reader(&mut self, kind: DetailKind, force: bool) -> Option<Box<dyn FnOnce() -> List + Send>> {
        match kind {
            DetailKind::Wifi => {
                let Some(w) = self.wifi().cloned() else { return Some(Box::new(|| List::Wifi(Ok(Vec::new())))) };
                let scan = force || self.last_scan.is_none_or(|t| t.elapsed().as_secs() >= RESCAN_SECS);
                if scan {
                    self.last_scan = Some(Instant::now());
                }
                Some(Box::new(move || {
                    if scan {
                        w.scan();
                    }
                    List::Wifi(read_again(|| w.networks(), WIFI_TRIES, Duration::from_millis(WIFI_RETRY_MS)))
                }))
            }
            DetailKind::Bluetooth => Some(Box::new(|| {
                #[cfg(test)]
                std::thread::sleep(Duration::from_millis(tests::SLOW_LIST_MS.load(std::sync::atomic::Ordering::Relaxed)));
                List::Bluetooth(bluetooth::devices())
            })),
            DetailKind::Cast => Some(Box::new(|| List::Cast(network::cast_targets()))),
            DetailKind::Accessibility | DetailKind::Project => None,
        }
    }

    fn take(&mut self, list: List) {
        let kind = list.kind();
        if !self.known.contains(&kind) {
            self.known.push(kind);
        }
        match list {
            List::Wifi(got) => {
                self.list_error = got.as_ref().err().cloned();
                self.networks = got.unwrap_or_default();
            }
            List::Bluetooth(l) => self.bt = l,
            List::Cast(l) => self.cast = l,
        }
    }
}

/// What a page shows, as Windows gave it.
enum List {
    Wifi(Result<Vec<WifiNet>, String>),
    Bluetooth(Vec<BtDevice>),
    Cast(Vec<String>),
}

impl List {
    fn kind(&self) -> DetailKind {
        match self {
            List::Wifi(_) => DetailKind::Wifi,
            List::Bluetooth(_) => DetailKind::Bluetooth,
            List::Cast(_) => DetailKind::Cast,
        }
    }

    fn len(&self) -> usize {
        match self {
            List::Wifi(l) => l.as_ref().map_or(0, Vec::len),
            List::Bluetooth(l) => l.len(),
            List::Cast(l) => l.len(),
        }
    }
}

/// Runs until the panel drops its `Service` (the channel disconnects).
fn run(tx: &EventSender, rx: &Receiver<ControlAction>) {
    let mut d = Devices {
        audio: Audio::new().ok(),
        display: Display::new(),
        radios: Radios::new(),
        procs: ProcReader::default(),
        brightness: None,
        detail: None,
        wifi: None,
        asked: None,
        asked_at: None,
        last_scan: None,
        networks: Vec::new(),
        bt: Vec::new(),
        access: AccessState::default(),
        project: None,
        cast: Vec::new(),
        list_ready: false,
        list_slow: false,
        list_error: None,
        bt_battery: Arc::new(std::sync::Mutex::new(None)),
        bt_asked: None,
        bt_busy: Arc::new(std::sync::atomic::AtomicBool::new(false)),
        known: Vec::new(),
    };
    d.brightness = d.display.brightness();
    let mut answered = 0;
    let mut last = read(&mut d, answered, None);
    tx.send(AppEvent::Controls(last.clone()));
    loop {
        let wait = if d.asked.is_some() { WAITING_MS } else { REFRESH_MS };
        let first = match rx.recv_timeout(Duration::from_millis(wait)) {
            Ok(a) => a,
            Err(RecvTimeoutError::Disconnected) => return,
            Err(RecvTimeoutError::Timeout) => {
                d.display.follow_monitors();
                d.brightness = d.display.brightness().or_else(|| d.display.look_again()).or(d.brightness);
                d.refresh_list(false);
                let now = read(&mut d, answered, None);
                if now != last {
                    tx.send(AppEvent::Controls(now.clone()));
                    last = now;
                }
                continue;
            }
        };
        let mut batch = vec![first];
        batch.extend(rx.try_iter());
        answered += batch.len() as u64;
        let mut error = None;
        for a in coalesce(batch) {
            if let Err(e) = apply(&mut d, &a) {
                log::debug(&format!("control {a:?} failed: {e}"));
                error = Some(e);
            }
        }
        last = read(&mut d, answered, error);
        tx.send(AppEvent::Controls(last.clone()));
    }
}

fn apply(d: &mut Devices, a: &ControlAction) -> Result<(), String> {
    let audio = || d.audio.as_ref().ok_or_else(|| k!("No sound device").to_string());
    let win = |r: windows::core::Result<()>| r.map_err(|e| e.message().to_string());
    match a {
        ControlAction::Volume(v) => win(audio()?.set_volume(*v)),
        ControlAction::AppVolume(key, v) => win(audio()?.set_app_volume(key, *v)),
        ControlAction::AppMute(key, on) => win(audio()?.set_app_mute(key, *on)),
        ControlAction::SpeakerMute(m) => win(audio()?.set_speaker_mute(*m)),
        ControlAction::MicMute(m) => win(audio()?.set_mic_mute(*m)),
        ControlAction::OutputDevice(id) => match set_default_output(id) {
            Support::Available(()) => Ok(()),
            Support::Unsupported(m) => Err(m),
        },
        ControlAction::SwitchScreen => {
            d.display.switch_screen();
            d.brightness = d.display.brightness();
            Ok(())
        }
        ControlAction::Brightness(v) => {
            // Handles go stale over sleep: look again once before giving up.
            if d.display.set_brightness(*v) || (d.display.look_again().is_some() && d.display.set_brightness(*v)) {
                d.brightness = Some(*v);
                Ok(())
            } else {
                Err(k!("Brightness can't be changed on this screen").into())
            }
        }
        ControlAction::Wifi(on) => set_radio(&d.radios, Kind::Wifi, *on),
        ControlAction::Bluetooth(on) => set_radio(&d.radios, Kind::Bluetooth, *on),
        ControlAction::Airplane(on) => {
            win(radios::set_airplane(*on))?;
            until(k!("Airplane mode"), *on, radios::airplane)
        }
        ControlAction::NightLight(on) => nightlight::set(*on),
        ControlAction::Focus(on) => crate::focus::set(*on),
        ControlAction::Hotspot(on) => network::set_hotspot(*on),
        ControlAction::Nearby(on) => system::set_nearby(*on),
        ControlAction::EnergySaver(on) => set_energy_saver(*on),
        ControlAction::LiveCaptions(on) => {
            system::set_live_captions(*on, &mut d.procs);
            Ok(())
        }
        ControlAction::Open(target) => {
            system::open(target);
            Ok(())
        }
        ControlAction::Keys(keys) => {
            system::send_keys(keys);
            Ok(())
        }
        ControlAction::Detail(kind) => {
            d.detail = *kind;
            // A list still on its way is waited for, not asked for again.
            d.list_error = None;
            d.list_ready = kind.is_some_and(|k| d.known.contains(&k));
            d.list_slow = false;
            d.last_scan = None;
            d.refresh_list(true);
            Ok(())
        }
        ControlAction::Rescan => {
            // One already on its way is the rescan.
            d.refresh_list(true);
            Ok(())
        }
        ControlAction::WifiConnect(net) => {
            let r = d.wifi().ok_or_else(|| k!("No Wi-Fi adapter").to_string())?.connect(net);
            if matches!(&r, Err(e) if e == NEEDS_PASSWORD) {
                system::open("ms-availablenetworks:");
            }
            d.refresh_list(false);
            r
        }
        ControlAction::WifiDisconnect => {
            if let Some(w) = d.wifi() {
                w.disconnect();
            }
            d.refresh_list(false);
            Ok(())
        }
        ControlAction::BtConnect(address, on) => {
            let r = bluetooth::set_connected(address, *on);
            d.refresh_list(false);
            r
        }
        ControlAction::Access(item, on) => {
            let r = access::set(*item, *on, &mut d.procs);
            // Apps take a moment to start or close.
            std::thread::sleep(Duration::from_millis(400));
            d.refresh_list(false);
            r
        }
        ControlAction::Project(m) => {
            let r = project::set(*m);
            d.refresh_list(false);
            r
        }
    }
}

fn set_energy_saver(on: bool) -> Result<(), String> {
    system::set_energy_saver(on)?;
    until(k!("Energy saver"), on, system::energy_saver)
}

fn set_radio(r: &Radios, k: Kind, on: bool) -> Result<(), String> {
    let at = Instant::now();
    r.set(k, on).map_err(|e| e.message().to_string())?;
    log::debug(&format!("{k:?} {on}: Windows took it after {} ms", at.elapsed().as_millis()));
    let (name, state): (_, fn((Option<bool>, Option<bool>)) -> Option<bool>) = match k {
        Kind::Wifi => (k!("Wi-Fi"), |s| s.0),
        Kind::Bluetooth => (k!("Bluetooth"), |s| s.1),
    };
    let done = until(name, on, || state(r.states()));
    log::debug(&format!("{k:?} {on}: {done:?} after {} ms", at.elapsed().as_millis()));
    done
}

/// Windows says yes first and switches a moment later. Asked too early, it
/// still names the old state, and the switch would jump back.
fn until(name: &str, on: bool, state: impl Fn() -> Option<bool>) -> Result<(), String> {
    let end = Instant::now() + Duration::from_millis(SWITCH_MS);
    while state() != Some(on) {
        if Instant::now() >= end {
            return Err(if on { trf("Windows didn't turn {} on", &[&tr(name)]) } else { trf("Windows kept {} on", &[&tr(name)]) });
        }
        std::thread::sleep(Duration::from_millis(LOOK_MS));
    }
    Ok(())
}

fn read(d: &mut Devices, answered: u64, error: Option<String>) -> ControlsState {
    let (wifi, bluetooth) = d.radios.states();
    ControlsState {
        volume: d.audio.as_ref().and_then(|a| a.volume()),
        outputs: d.audio.as_ref().map(|a| a.list_outputs()).unwrap_or_default(),
        apps: d.audio.as_ref().map(|a| a.apps()).unwrap_or_default(),
        mic_muted: d.audio.as_ref().and_then(|a| a.mic_muted()),
        brightness: d.brightness,
        screen: d.display.chosen(),
        screens: d.display.screens().len(),
        wifi,
        wifi_name: wifi.filter(|on| *on).and_then(|_| network::wifi_name()),
        bluetooth,
        bt_connected: bluetooth.filter(|on| *on).and_then(|_| d.connected_device()),
        airplane: radios::airplane(),
        energy_saver: system::energy_saver(),
        live_captions: system::live_captions(&mut d.procs),
        night_light: nightlight::read(),
        focus: crate::focus::read(),
        hotspot: network::hotspot(),
        nearby: system::nearby(),
        battery: system::battery(),
        networks: d.networks.clone(),
        bt_devices: d.bt.clone(),
        access: d.access.clone(),
        project: d.project,
        cast_targets: d.cast.clone(),
        list_ready: d.list_ready,
        list_slow: d.list_slow,
        answered,
        error: error.or_else(|| list_error_shown(d.list_error.clone(), wifi)),
    }
}

/// Reads with `read` until it works, at most `tries` times `wait` apart:
/// just after Wi-Fi is turned on Windows can't list networks for a moment.
/// Location being off is no such moment.
fn read_again<T>(mut read: impl FnMut() -> Result<T, String>, tries: u32, wait: Duration) -> Result<T, String> {
    let mut got = read();
    for _ in 1..tries {
        match &got {
            Err(e) if e != LOCATION_OFF => std::thread::sleep(wait),
            _ => break,
        }
        got = read();
    }
    got
}

/// The Wi-Fi list's error, unless Wi-Fi is off: then Windows can't list
/// networks, and the page already says the radio is off.
fn list_error_shown(err: Option<String>, wifi: Option<bool>) -> Option<String> {
    err.filter(|_| wifi != Some(false))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_battery_search_that_finds_nothing_keeps_the_last_reading() {
        let buds = Some(("aa".to_string(), Some(80)));
        assert_eq!(battery_after(buds.clone(), "aa".into(), None), Some(("aa".into(), Some(80))));
        assert_eq!(battery_after(buds.clone(), "aa".into(), Some(75)), Some(("aa".into(), Some(75))));
        // Another device starts afresh.
        assert_eq!(battery_after(buds, "bb".into(), None), Some(("bb".into(), None)));
    }

    #[test]
    fn a_wifi_list_that_fails_at_first_is_asked_again() {
        let mut calls = 0;
        let got = read_again(|| { calls += 1; if calls < 3 { Err("not yet".to_string()) } else { Ok(7) } }, 5, Duration::ZERO);
        assert_eq!((got, calls), (Ok(7), 3));
    }

    #[test]
    fn a_wifi_list_gives_up_after_its_tries_or_at_once_when_location_is_off() {
        let mut calls = 0;
        let got: Result<u8, String> = read_again(|| { calls += 1; Err("no".to_string()) }, 4, Duration::ZERO);
        assert_eq!((got, calls), (Err("no".to_string()), 4));
        let mut calls = 0;
        let got: Result<u8, String> = read_again(|| { calls += 1; Err(LOCATION_OFF.to_string()) }, 4, Duration::ZERO);
        assert_eq!((got, calls), (Err(LOCATION_OFF.to_string()), 1));
    }

    #[test]
    fn no_list_error_shows_while_wifi_is_off() {
        let e = Some("Windows couldn't list Wi-Fi networks".to_string());
        assert_eq!(list_error_shown(e.clone(), Some(false)), None);
        assert_eq!(list_error_shown(e.clone(), Some(true)), e);
        assert_eq!(list_error_shown(e.clone(), None), e);
    }

    /// The Bluetooth page as the island opens it, all of the service
    /// running. Counts only.
    #[test]
    #[ignore = "reads this PC's devices and switches"]
    fn live_the_bluetooth_page_fills() {
        let (tx, rx) = EventSender::new(windows::Win32::Foundation::HWND::default());
        let s = Service::start(tx);
        let t = Instant::now();
        s.act(ControlAction::Detail(Some(DetailKind::Bluetooth)));
        while t.elapsed() < Duration::from_secs(12) {
            if let Ok(AppEvent::Controls(c)) = rx.recv_timeout(Duration::from_millis(500)) {
                println!("{} ms: ready {}, slow {}, devices {}", t.elapsed().as_millis(), c.list_ready, c.list_slow, c.bt_devices.len());
                if c.list_ready {
                    break;
                }
            }
        }
    }

    /// How long Windows pretends to take for the Bluetooth list.
    pub static SLOW_LIST_MS: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

    /// Back and into the page again: the list it had shows at once, while
    /// Windows is asked again (that can take 30 s after Bluetooth is turned
    /// on). Counts only.
    #[test]
    #[ignore = "reads this PC's devices and switches"]
    fn live_the_bluetooth_page_opened_again_shows_its_list_at_once() {
        SLOW_LIST_MS.store(1500, std::sync::atomic::Ordering::Relaxed);
        let (tx, rx) = EventSender::new(windows::Win32::Foundation::HWND::default());
        let s = Service::start(tx);
        let next = || loop {
            if let Ok(AppEvent::Controls(c)) = rx.recv_timeout(Duration::from_secs(5)) {
                return c;
            }
        };
        let _ = next();
        s.act(ControlAction::Detail(Some(DetailKind::Bluetooth)));
        let first = loop {
            let c = next();
            if c.list_ready {
                break c.bt_devices.len();
            }
        };
        s.act(ControlAction::Detail(None));
        let _ = next();
        s.act(ControlAction::Detail(Some(DetailKind::Bluetooth)));
        let again = next();
        println!("first: {first}, opened again: ready {}, devices {}", again.list_ready, again.bt_devices.len());
        assert!(again.list_ready && again.bt_devices.len() == first);
    }

    #[test]
    fn a_fast_drag_applies_only_the_last_value() {
        let got = coalesce(vec![
            ControlAction::Volume(0.1),
            ControlAction::MicMute(true),
            ControlAction::Volume(0.4),
            ControlAction::Brightness(0.2),
            ControlAction::Brightness(0.9),
        ]);
        assert_eq!(got, [ControlAction::MicMute(true), ControlAction::Volume(0.4), ControlAction::Brightness(0.9)]);
    }

    #[test]
    fn fast_clicks_apply_only_the_last_one_but_every_shortcut_is_pressed() {
        use ControlAction as A;
        let got = coalesce(vec![A::Wifi(true), A::Airplane(true), A::Wifi(true), A::Wifi(false), A::Wifi(true)]);
        assert_eq!(got, [A::Wifi(true), A::Airplane(true), A::Wifi(true)]);
        // Narrator's shortcut turns it over, whatever it was.
        let twice = vec![A::Access(AccessItem::Narrator, true), A::Access(AccessItem::Narrator, false)];
        assert_eq!(coalesce(twice.clone()), twice);
    }

    #[test]
    fn a_state_from_before_the_last_click_is_old() {
        let (cmd, _rx) = channel();
        let s = Service { cmd, sent: Cell::new(0) };
        let state = |answered| ControlsState { answered, ..Default::default() };
        assert!(!s.is_old(&state(0)));
        s.act(ControlAction::NightLight(true));
        s.act(ControlAction::NightLight(false));
        assert!(s.is_old(&state(1)));
        assert!(!s.is_old(&state(2)));
    }

    #[test]
    fn a_switch_is_waited_for() {
        let asked = Cell::new(0);
        let slow = || {
            asked.set(asked.get() + 1);
            Some(asked.get() < 3)
        };
        assert_eq!(until("Bluetooth", false, slow), Ok(()));
        assert_eq!(asked.get(), 3);
    }

    #[test]
    fn only_the_newest_level_of_each_app_goes_out() {
        let a = |k: &str, v: f32| ControlAction::AppVolume(k.into(), v);
        assert_eq!(coalesce(vec![a("x", 0.1), a("y", 0.2), a("x", 0.3)]), vec![a("y", 0.2), a("x", 0.3)]);
    }

    #[test]
    fn app_mute_coalesces_per_app_without_dropping_other_apps() {
        let m = |k: &str, on: bool| ControlAction::AppMute(k.into(), on);
        assert_eq!(
            coalesce(vec![m("app_a", true), m("app_b", true), m("app_a", false)]),
            vec![m("app_b", true), m("app_a", false)]
        );
    }
}
