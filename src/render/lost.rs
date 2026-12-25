//! The graphics device can go away while the app runs: the driver restarts
//! after a hang, is updated, or the GPU is unplugged. Everything made with it
//! is dead then, and every drawing fails (#189). The island's window is told,
//! and the app starts again once there is a working device.

use std::sync::atomic::{AtomicIsize, Ordering};
use std::time::Duration;

use windows::Win32::Foundation::{D2DERR_RECREATE_TARGET, HWND, LPARAM, WPARAM};
use windows::Win32::Graphics::Dxgi::{DXGI_ERROR_DEVICE_HUNG, DXGI_ERROR_DEVICE_REMOVED, DXGI_ERROR_DEVICE_RESET, DXGI_ERROR_DRIVER_INTERNAL_ERROR};
use windows::Win32::UI::WindowsAndMessaging::PostMessageW;
use windows::core::HRESULT;

use crate::events::WM_APP_GPU_LOST;

/// The island's window; 0 while there is none.
static TARGET: AtomicIsize = AtomicIsize::new(0);
/// A start is never followed by another within this time, so a device that
/// keeps failing can't make the app start over and over.
const MIN_RUN: Duration = Duration::from_secs(60);

/// Tells `hwnd` from now on.
pub fn tell(hwnd: HWND) {
    TARGET.store(hwnd.0 as isize, Ordering::Relaxed);
}

/// Drawing failed with `code`.
pub fn on_error(code: HRESULT) {
    let target = TARGET.load(Ordering::Relaxed);
    if target != 0 && is_loss(code) {
        let _ = unsafe { PostMessageW(Some(HWND(target as *mut _)), WM_APP_GPU_LOST, WPARAM(0), LPARAM(0)) };
    }
}

/// Whether an error means the device is gone, not that one drawing failed.
fn is_loss(code: HRESULT) -> bool {
    [DXGI_ERROR_DEVICE_REMOVED, DXGI_ERROR_DEVICE_RESET, DXGI_ERROR_DEVICE_HUNG, DXGI_ERROR_DRIVER_INTERNAL_ERROR, D2DERR_RECREATE_TARGET].contains(&code)
}

/// Whether to start again now: there is a device that works (`works`), and
/// this run is old enough.
pub fn may_restart(ran: Duration, works: bool) -> bool {
    works && ran >= MIN_RUN
}

#[cfg(test)]
mod tests {
    use super::*;
    use windows::Win32::Foundation::{E_FAIL, E_INVALIDARG};

    #[test]
    fn only_a_lost_device_counts_as_lost() {
        assert!(is_loss(HRESULT(0x887A0005_u32 as i32)), "removed");
        assert!(is_loss(HRESULT(0x887A0007_u32 as i32)), "reset");
        assert!(is_loss(HRESULT(0x8899000C_u32 as i32)), "Direct2D asks for a new target");
        assert!(!is_loss(E_FAIL));
        assert!(!is_loss(E_INVALIDARG));
    }

    #[test]
    fn it_waits_for_a_device_and_never_starts_over_and_over() {
        assert!(may_restart(Duration::from_secs(3600), true));
        assert!(!may_restart(Duration::from_secs(3600), false), "the driver isn't back yet");
        assert!(!may_restart(Duration::from_secs(5), true), "it only just started");
    }
}
