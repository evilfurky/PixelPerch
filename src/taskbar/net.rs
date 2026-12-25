//! The dock's network button: what the connection is, and how fast data
//! moves through it (shown on a click).

use std::sync::Once;
use std::sync::atomic::{AtomicIsize, Ordering};

use windows::Networking::Connectivity::{NetworkConnectivityLevel, NetworkInformation, NetworkStatusChangedEventHandler};
use windows::Win32::Foundation::{HWND, LPARAM, WPARAM};
use windows::Win32::UI::WindowsAndMessaging::PostMessageW;

use std::time::Instant;

use windows::Win32::UI::WindowsAndMessaging::{KillTimer, SetTimer};

use super::bar::{BarHit, Net};
use super::hide::Place;
use super::{Host, NET_MS, TIMER_NET, TIMER_NET_LIVE};
use crate::events::WM_APP_NET;
use crate::i18n::tr;
use crate::log;
use crate::taskmgr::sys::net_octets_each_way;

/// The speed popup of a dock's network button: bytes each way at the last
/// reading, and when.
pub struct Speed {
    bar: usize,
    last: (u64, u64),
    at: Instant,
}

/// The connection Windows uses for the internet, as the button shows it.
pub fn link() -> Net {
    let Ok(p) = NetworkInformation::GetInternetConnectionProfile() else { return Net::Offline };
    if p.GetNetworkConnectivityLevel().is_ok_and(|l| l == NetworkConnectivityLevel::None) {
        return Net::Offline;
    }
    if p.IsWlanConnectionProfile().unwrap_or(false) {
        Net::Wifi(p.GetSignalBars().ok().and_then(|b| b.Value().ok()))
    } else {
        Net::Wired
    }
}

/// The dock window told when the connection changes; 0 for none.
static TARGET: AtomicIsize = AtomicIsize::new(0);
static WATCH: Once = Once::new();

/// Sends `WM_APP_NET` to `hwnd` (0: to nobody) when the connection changes.
pub fn watch(hwnd: isize) {
    TARGET.store(hwnd, Ordering::Relaxed);
    if hwnd == 0 {
        return;
    }
    WATCH.call_once(|| {
        let handler = NetworkStatusChangedEventHandler::new(|_| {
            let target = TARGET.load(Ordering::Relaxed);
            if target != 0 {
                let _ = unsafe { PostMessageW(Some(HWND(target as *mut _)), WM_APP_NET, WPARAM(0), LPARAM(0)) };
            }
            Ok(())
        });
        // Kept for the app's life, like the dock.
        if let Err(e) = NetworkInformation::NetworkStatusChanged(&handler) {
            log::debug(&format!("taskbar: can't watch the network: {e}"));
        }
    });
}

/// Bytes per second from two readings of a counter `secs` apart.
pub fn per_second(before: u64, now: u64, secs: f64) -> f64 {
    if secs <= 0.0 || now < before { 0.0 } else { (now - before) as f64 / secs }
}

/// A speed in bits, cut short for the dock: "850K", "12.4M", "200M".
pub fn short_rate(bytes_per_sec: f64) -> String {
    let kbps = bytes_per_sec * 8.0 / 1000.0;
    let (n, unit) = match kbps {
        k if k < 1000.0 => return format!("{k:.0}K"),
        k if k < 1_000_000.0 => (k / 1000.0, 'M'),
        k => (k / 1_000_000.0, 'G'),
    };
    if n < 100.0 { format!("{n:.1}{unit}") } else { format!("{n:.0}{unit}") }
}

/// The dock's two lines: down, then up.
pub fn speed_lines((down, up): (f64, f64)) -> (String, String) {
    (format!("\u{2193} {}", short_rate(down)), format!("\u{2191} {}", short_rate(up)))
}

/// The speed that always shows on the dock: the counters at the last
/// reading, when, and the speed then.
pub struct Live {
    last: (u64, u64),
    at: Instant,
    pub rates: (f64, f64),
}

/// A speed in bits, as Windows shows network speeds: "12.4 Mbps".
pub fn rate(bytes_per_sec: f64) -> String {
    let kbps = bytes_per_sec * 8.0 / 1000.0;
    if kbps < 1000.0 {
        format!("{kbps:.0} Kbps")
    } else if kbps < 1_000_000.0 {
        format!("{:.1} Mbps", kbps / 1000.0)
    } else {
        format!("{:.1} Gbps", kbps / 1_000_000.0)
    }
}

impl Host {
    /// The connection may have changed: the button follows.
    pub(super) fn on_net_changed(&mut self) {
        let now = link();
        if now != self.net {
            self.net = now;
            self.redraw_all();
        }
    }

    /// Starts or stops the speed that always shows, as the settings say.
    pub(super) fn arm_live_speed(&mut self) {
        let want = self.cfg.net_speed;
        let Some(b) = self.bars.first() else { return };
        unsafe {
            if want {
                // Again each time: a new first dock needs the timer too.
                SetTimer(Some(b.hwnd), TIMER_NET_LIVE, NET_MS, None);
            } else {
                let _ = KillTimer(Some(b.hwnd), TIMER_NET_LIVE);
            }
        }
        match (want, self.live.is_some()) {
            (true, false) => self.live = Some(Live { last: net_octets_each_way(), at: Instant::now(), rates: (0.0, 0.0) }),
            (false, true) => self.live = None,
            _ => {}
        }
    }

    /// Each second while the speed always shows: redraws when its text changes.
    pub(super) fn on_live_timer(&mut self) {
        let Some(l) = &mut self.live else { return };
        let now = net_octets_each_way();
        let secs = l.at.elapsed().as_secs_f64();
        let rates = (per_second(l.last.0, now.0, secs), per_second(l.last.1, now.1, secs));
        (l.last, l.at) = (now, Instant::now());
        let changed = speed_lines(rates) != speed_lines(l.rates);
        l.rates = rates;
        if changed {
            // Only the speed's text: no layout, no hover change.
            for i in 0..self.bars.len() {
                if self.bars[i].hiding.place() == Place::Out {
                    self.bars[i].set_net_rates(&self.dev, &self.text, &self.theme, rates);
                }
            }
        }
    }

    /// A click on the network button shows its speed, or hides it.
    pub(super) fn toggle_speed(&mut self, i: usize) {
        if self.speed.is_some() {
            return self.stop_speed();
        }
        self.net = link();
        self.speed = Some(Speed { bar: i, last: net_octets_each_way(), at: Instant::now() });
        unsafe {
            SetTimer(Some(self.bars[i].hwnd), TIMER_NET, NET_MS, None);
        }
        self.show_speed(None);
    }

    /// Each second: the speed since the last reading. It ends once the
    /// pointer leaves the button.
    pub(super) fn on_speed_timer(&mut self) {
        let Some(sp) = &mut self.speed else { return };
        let key = self.bars.get(sp.bar).map(|b| b.hwnd.0 as isize);
        if self.hover.is_none_or(|(h, part)| Some(h) != key || part != BarHit::Net) {
            return self.stop_speed();
        }
        let now = net_octets_each_way();
        let secs = sp.at.elapsed().as_secs_f64();
        let rates = (per_second(sp.last.0, now.0, secs), per_second(sp.last.1, now.1, secs));
        (sp.last, sp.at) = (now, Instant::now());
        self.show_speed(Some(rates));
    }

    pub(super) fn stop_speed(&mut self) {
        if let Some(sp) = self.speed.take()
            && let Some(b) = self.bars.get(sp.bar)
        {
            unsafe {
                let _ = KillTimer(Some(b.hwnd), TIMER_NET);
            }
        }
        self.tip.hide();
    }

    fn show_speed(&mut self, rates: Option<(f64, f64)>) {
        let Some(i) = self.speed.as_ref().map(|s| s.bar) else { return };
        let text = self.speed_tip(Some(rates.unwrap_or_default()));
        let Some(anchor) = self.bars[i].part_on_screen(BarHit::Net) else { return };
        let mon = self.bars[i].monitor.clone();
        self.tip.update(&self.dev, &self.text, &self.theme, &text, anchor, &mon, self.side);
    }

    /// The network's name, and its speed each way when given.
    pub(super) fn speed_tip(&self, rates: Option<(f64, f64)>) -> String {
        let name = match self.net {
            Net::Wifi(_) => crate::controls::network::wifi_name().unwrap_or_else(|| tr("Wi-Fi").into()),
            Net::Wired => tr("Wired").into(),
            Net::Offline => return tr("Not connected").into(),
        };
        match rates {
            Some((down, up)) => format!("{name}\n\u{2193} {}   \u{2191} {}", rate(down), rate(up)),
            None => name,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn speeds_read_in_bits_like_windows_shows_them() {
        assert_eq!(rate(0.0), "0 Kbps");
        assert_eq!(rate(1_250.0), "10 Kbps");
        assert_eq!(rate(1_550_000.0), "12.4 Mbps");
        assert_eq!(rate(250_000_000.0), "2.0 Gbps");
    }

    #[test]
    fn the_speed_on_the_dock_is_short() {
        assert_eq!(short_rate(0.0), "0K");
        assert_eq!(short_rate(1_250.0), "10K");
        assert_eq!(short_rate(1_550_000.0), "12.4M");
        assert_eq!(short_rate(25_000_000.0), "200M");
        assert_eq!(short_rate(250_000_000.0), "2.0G");
        assert_eq!(speed_lines((1_550_000.0, 1_250.0)), ("\u{2193} 12.4M".to_string(), "\u{2191} 10K".to_string()));
    }

    #[test]
    fn a_speed_is_what_moved_over_the_time_it_took() {
        assert_eq!(per_second(1_000, 3_000, 2.0), 1_000.0);
        // A counter that went back (an adapter reset) reads as nothing.
        assert_eq!(per_second(5_000, 1_000, 1.0), 0.0);
        assert_eq!(per_second(0, 100, 0.0), 0.0);
    }
}
