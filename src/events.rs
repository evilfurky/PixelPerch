//! Cross-thread events delivered to the UI thread.
//!
//! Background threads and WinRT callbacks call `EventSender::send`. The event
//! goes into a channel and the overlay window gets `WM_APP_EVENT`, so the UI
//! thread drains the channel inside its normal message loop (no polling).

use std::sync::mpsc::{Receiver, Sender, channel};

use windows::Win32::Foundation::{HWND, LPARAM, WPARAM};
use windows::Win32::UI::WindowsAndMessaging::{PostMessageW, WM_APP};

/// Posted to the overlay window when events are waiting in the channel.
pub const WM_APP_EVENT: u32 = WM_APP + 1;
/// Posted by a second instance to ask the running one to show itself.
pub const WM_APP_SHOW: u32 = WM_APP + 2;
/// Tray icon callback message.
pub const WM_APP_TRAY: u32 = WM_APP + 3;
/// Posted when a compositor shrink animation finishes.
pub const WM_APP_ANIM_DONE: u32 = WM_APP + 4;
/// Posted by the WinEvent hook when the foreground window changes or moves.
pub const WM_APP_FOREGROUND: u32 = WM_APP + 5;
/// A window was cloaked or uncloaked (its handle in wParam), for the taskbar.
pub const WM_APP_TASKS: u32 = WM_APP + 7;

/// Win and a digit (app number from 0 in wParam; 1 in lParam: a new window).
pub const WM_APP_NUMBER: u32 = WM_APP + 8;

/// For the file preview: a `preview::Signal` in wParam.
pub const WM_APP_PREVIEW: u32 = WM_APP + 9;

/// From the screenshot picker: a `tools::picker::Signal` in wParam.
pub const WM_APP_PICKER: u32 = WM_APP + 10;

/// End the app (once nothing of it is running any more).
pub const WM_APP_QUIT: u32 = WM_APP + 11;
/// Windows' news for a dock registered as an app bar.
pub const WM_APP_APPBAR: u32 = WM_APP + 12;
/// Windows' own taskbar pins changed (#30).
pub const WM_APP_PINS: u32 = WM_APP + 13;
/// The network connection changed, for the dock's network button.
pub const WM_APP_NET: u32 = WM_APP + 14;
/// The display's next frame, while something glides (`ui::glide::Frames`).
pub const WM_APP_FRAME: u32 = WM_APP + 15;
/// Drawing failed because the graphics device is gone (#189).
pub const WM_APP_GPU_LOST: u32 = WM_APP + 16;

#[derive(Debug)]
pub enum AppEvent {
    ConfigChanged,
    /// A bar along a screen edge took, moved or gave back its space.
    WorkArea,
    ShowRequested,
    /// config.toml failed to parse; the last good config stays active.
    ConfigError(crate::config::ConfigError),
    /// Master volume changed (0..=1).
    Volume { level: f32, muted: bool, popup: bool },
    MicMuted(bool),
    CapsLock(bool),
    Brightness(u8),
    BluetoothConnected { name: String, battery: Option<u8> },
    /// A Bluetooth device that was connected went away (#74).
    BluetoothDisconnected { name: String },
    /// The Wi-Fi network `name` was joined, or left (#74).
    WifiChanged { name: String, connected: bool },
    /// The default audio device changed; re-bind volume watchers.
    AudioDeviceChanged,
    /// The media session to show changed (None: nothing is playing anywhere).
    Media(Option<crate::music::MediaSnapshot>),
    /// Lyrics for (title, artist); empty when none were found.
    Lyrics { key: (String, String), lines: Vec<crate::music::lyrics::LyricLine> },
    /// The weather at `place` (as the user typed it), or why there is none.
    Weather { place: String, answer: Result<crate::widgets::weather::Report, crate::widgets::weather::Trouble> },
    /// What the places called `asked` are called in full, to choose from.
    Places { asked: String, names: Vec<String> },
    /// The wait for this run of the timer is over.
    TimerEnded(u64),
    /// A reminder's time has come.
    ReminderDue,
    /// The followed calendars were fetched again.
    CalendarsChanged,
    /// A calendar event starts soon (local minutes).
    EventSoon { what: String, at: i64 },
    Wallpaper(crate::wallpaper::News),
    /// The colours taken from the desktop's picture are others now.
    WallpaperColours,
    /// Time to see whether there is a new picture of the day.
    DailyWallpaper,
    /// A task manager sample (only while the task manager panel is open).
    TaskSample(crate::taskmgr::sampler::SystemSample),
    /// The Windows clipboard changed (read it on the UI thread).
    ClipboardChanged,
    /// Focus was switched here (with how that went), or somewhere else.
    Focus(Option<Result<(), String>>),
    /// Every notification Windows currently holds.
    Notifications(Vec<crate::notifications::store::NotifItem>),
    /// Whether Windows allowed reading notifications.
    NotificationAccess(bool),
    /// An app's picture, read for its notifications.
    AppIcon { aumid: String, size: (u32, u32), pixels: Vec<u8> },
    /// Quick Controls state (only while that tab is open).
    Controls(crate::controls::service::ControlsState),
    /// A command picked from the dock's own menu (as from the tray icon's).
    Run(crate::window::tray::TrayCommand),
    /// The dock's battery was clicked: open the notch's Quick Controls.
    OpenControls,
    /// Found by the Search tab's background threads.
    Search(crate::search::News),
    /// A file was loaded for the preview.
    Preview(crate::preview::News),
    /// For the Tools tab.
    Tool(crate::tools::News),
    Shelf(crate::shelf::News),
    /// Take a screenshot once the island is out of the way: of the whole
    /// screen, or of what is picked.
    Screenshot { whole: bool },
    /// The open tab is done (something was opened from it).
    CloseIsland,
    /// What looking for an update has found.
    Update(crate::update::Status),
    /// Notifications were set up from their tab, or not.
    Identity(crate::setup::identity::Outcome),
    /// An app added, changed or removed a tray icon.
    TrayChanged,
}

/// Cloneable, thread-safe handle for sending events to the UI thread.
#[derive(Clone)]
pub struct EventSender {
    tx: Sender<AppEvent>,
    /// Raw HWND value; HWND itself isn't `Send`.
    hwnd: isize,
}

impl EventSender {
    pub fn new(hwnd: HWND) -> (EventSender, Receiver<AppEvent>) {
        let (tx, rx) = channel();
        (EventSender { tx, hwnd: hwnd.0 as isize }, rx)
    }

    pub fn hwnd(&self) -> HWND {
        HWND(self.hwnd as *mut _)
    }

    pub fn send(&self, e: AppEvent) {
        if self.tx.send(e).is_ok() {
            // If posting fails the window is gone and the app is shutting down.
            unsafe {
                let _ = PostMessageW(Some(self.hwnd()), WM_APP_EVENT, WPARAM(0), LPARAM(0));
            }
        }
    }
}
