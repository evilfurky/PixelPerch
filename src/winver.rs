//! Which Windows this is. PixelPerch is made for Windows 11; on Windows 10
//! what only 11 has (Mica, blur behind a window, its fonts) is left out.

use std::sync::OnceLock;

/// The first Windows 11.
const WINDOWS_11: u32 = 22000;
/// Windows 10, version 2004: the first that gives a program in a folder of
/// its own a package identity.
pub const OLDEST: u32 = 19041;

pub fn build() -> u32 {
    static BUILD: OnceLock<u32> = OnceLock::new();
    *BUILD.get_or_init(|| if as_10() { OLDEST } else { read() })
}

/// To see on Windows 11 what Windows 10 shows: only in tests.
pub fn as_10() -> bool {
    cfg!(test) && std::env::var_os("NP_AS_10").is_some()
}

fn read() -> u32 {
    use windows::Wdk::System::SystemServices::RtlGetVersion;
    use windows::Win32::System::SystemInformation::OSVERSIONINFOW;
    let mut v = OSVERSIONINFOW { dwOSVersionInfoSize: size_of::<OSVERSIONINFOW>() as u32, ..Default::default() };
    let _ = unsafe { RtlGetVersion(&mut v) };
    v.dwBuildNumber
}

pub fn is_11() -> bool {
    build() >= WINDOWS_11
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn windows_tells_its_build() {
        assert!(read() >= 10000);
    }
}
