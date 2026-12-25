//! Windows shows an app's notifications only to apps with a *package
//! identity*. A tiny signed package (package\pixelperch.msix, in this exe)
//! gives pixelperch.exe one while it stays in its own folder. Windows takes
//! the package once its certificate is trusted on this PC: the one thing
//! that asks for an administrator.
//!
//! Which package a program belongs to stands in its manifest. Windows ends
//! every program of a package when that is taken away, so the setup must not
//! belong to it: as built, the manifest names a package that doesn't exist,
//! and only the copy that is installed gets the real name.

use crate::i18n::trf;
use std::path::Path;

use windows::ApplicationModel::Package;
use windows::Foundation::Uri;
use windows::Management::Deployment::{AddPackageOptions, PackageManager};
use windows::Win32::Foundation::{CloseHandle, ERROR_CANCELLED};
use windows::Win32::Security::Cryptography::{
    CERT_CONTEXT, CERT_FIND_EXISTING, CERT_FIND_SUBJECT_STR_W, CERT_OPEN_STORE_FLAGS, CERT_STORE_ADD_REPLACE_EXISTING, CERT_STORE_OPEN_EXISTING_FLAG, CERT_STORE_PROV_SYSTEM_W,
    CERT_STORE_READONLY_FLAG, CERT_SYSTEM_STORE_LOCAL_MACHINE, CertAddEncodedCertificateToStore, CertCloseStore, CertOpenStore, CertCreateCertificateContext, CertDeleteCertificateFromStore,
    CertDuplicateCertificateContext, CertFindCertificateInStore, CertFreeCertificateContext, HCERTSTORE, PKCS_7_ASN_ENCODING, X509_ASN_ENCODING,
};
use windows::Win32::System::Threading::{GetExitCodeProcess, INFINITE, WaitForSingleObject};
use windows::Win32::UI::Shell::{SEE_MASK_NOCLOSEPROCESS, SHELLEXECUTEINFOW, ShellExecuteExW};
use windows::core::{Error, HRESULT, HSTRING, PCWSTR, Result, w};

use crate::log;

/// A package and the certificate it is signed with.
struct Signed {
    package: &'static [u8],
    certificate: &'static [u8],
}

/// The one for this PC. Windows 10 and ARM have a certificate of their own,
/// so that nobody on Windows 11 is asked for an administrator again.
fn ours() -> &'static Signed {
    #[cfg(target_arch = "aarch64")]
    return &Signed { package: include_bytes!("../../package/pixelperch-arm64.msix"), certificate: include_bytes!("../../package/pixelperch-others.cer") };
    #[cfg(not(target_arch = "aarch64"))]
    if crate::winver::is_11() {
        &Signed { package: include_bytes!("../../package/pixelperch.msix"), certificate: include_bytes!("../../package/pixelperch.cer") }
    } else {
        &Signed { package: include_bytes!("../../package/pixelperch-win10.msix"), certificate: include_bytes!("../../package/pixelperch-others.cer") }
    }
}

/// As in package\content\AppxManifest.xml, the same for all.
const NAME: &str = "PixelPerch.Personal";
const PUBLISHER: &str = "CN=PixelPerch Dev";
const VERSION: (u16, u16, u16, u16) = (1, 0, 2, 0);
/// Part of the certificate's subject.
const SUBJECT: PCWSTR = w!("PixelPerch Dev");

/// In front of the name in the manifest, and the two ends it can have.
const NAMED: &[u8] = b"packageName=\"PixelPerch.";
const APP: &[u8; 8] = b"Personal";
const SETUP: &[u8; 8] = b"SetupApp";

/// `program` as one of the package (`app`), or as a setup.
pub fn belonging(program: &[u8], app: bool) -> std::result::Result<Vec<u8>, String> {
    let name = NAMED.len()..NAMED.len() + APP.len();
    let is_name = |w: &[u8]| w.starts_with(NAMED) && w.ends_with(b"\"") && (w[name.clone()] == *APP || w[name.clone()] == *SETUP);
    let places: Vec<usize> = program.windows(name.end + 1).enumerate().filter(|(_, w)| is_name(w)).map(|(i, _)| i + name.start).collect();
    let &[at] = &places[..] else { return Err(trf("This file isn't whole ({} names)", &[&places.len()])) };
    let mut out = program.to_vec();
    out[at..at + APP.len()].copy_from_slice(if app { APP } else { SETUP });
    Ok(out)
}

#[derive(Clone, Debug, PartialEq)]
pub enum Outcome {
    Done,
    /// The administrator's question was answered with No.
    Declined,
    Failed(String),
}

struct Store(HCERTSTORE);

impl Store {
    /// The certificates whose packages this PC takes.
    fn open(write: bool) -> Result<Store> {
        let how = CERT_SYSTEM_STORE_LOCAL_MACHINE | CERT_STORE_OPEN_EXISTING_FLAG.0 | if write { 0 } else { CERT_STORE_READONLY_FLAG.0 };
        let name = w!("TrustedPeople");
        unsafe { CertOpenStore(CERT_STORE_PROV_SYSTEM_W, Default::default(), None, CERT_OPEN_STORE_FLAGS(how), Some(name.as_ptr().cast())) }.map(Store)
    }

    fn has_ours(&self) -> bool {
        unsafe {
            let ours = CertCreateCertificateContext(X509_ASN_ENCODING, ours().certificate);
            if ours.is_null() {
                return false;
            }
            let found = CertFindCertificateInStore(self.0, X509_ASN_ENCODING | PKCS_7_ASN_ENCODING, 0, CERT_FIND_EXISTING, Some(ours.cast_const().cast()), None);
            let _ = CertFreeCertificateContext(Some(ours));
            let there = !found.is_null();
            if there {
                let _ = CertFreeCertificateContext(Some(found));
            }
            there
        }
    }

    /// Takes every certificate of PixelPerch's out (earlier ones too).
    fn clear(&self) -> Result<()> {
        unsafe {
            let mut last: Option<*const CERT_CONTEXT> = None;
            loop {
                let found = CertFindCertificateInStore(self.0, X509_ASN_ENCODING | PKCS_7_ASN_ENCODING, 0, CERT_FIND_SUBJECT_STR_W, Some(SUBJECT.as_ptr().cast()), last);
                if found.is_null() {
                    return Ok(());
                }
                // Deleting frees what it is given; the search goes on from `found`.
                CertDeleteCertificateFromStore(CertDuplicateCertificateContext(Some(found)))?;
                last = Some(found);
            }
        }
    }
}

impl Drop for Store {
    fn drop(&mut self) {
        let _ = unsafe { CertCloseStore(Some(self.0), 0) };
    }
}

pub fn trusted() -> bool {
    Store::open(false).is_ok_and(|s| s.has_ours())
}

/// As an administrator (`--trust`, `--untrust`): only this very certificate,
/// so nothing else can be slipped in.
pub fn trust(on: bool) -> Result<()> {
    let s = Store::open(true)?;
    s.clear()?;
    if on { unsafe { CertAddEncodedCertificateToStore(Some(s.0), X509_ASN_ENCODING, ours().certificate, CERT_STORE_ADD_REPLACE_EXISTING, None) } } else { Ok(()) }
}

/// Runs this exe with `arg` as an administrator, and waits for it.
fn as_admin(arg: &str) -> Outcome {
    let Ok(exe) = std::env::current_exe() else { return Outcome::Failed("no path".into()) };
    let (file, args) = (HSTRING::from(exe.as_path()), HSTRING::from(arg));
    let mut info = SHELLEXECUTEINFOW {
        cbSize: size_of::<SHELLEXECUTEINFOW>() as u32,
        fMask: SEE_MASK_NOCLOSEPROCESS,
        lpVerb: w!("runas"),
        lpFile: PCWSTR(file.as_ptr()),
        lpParameters: PCWSTR(args.as_ptr()),
        ..Default::default()
    };
    unsafe {
        if let Err(e) = ShellExecuteExW(&mut info) {
            return if e.code() == ERROR_CANCELLED.to_hresult() { Outcome::Declined } else { Outcome::Failed(e.message().to_string()) };
        }
        WaitForSingleObject(info.hProcess, INFINITE);
        let mut code = 1;
        let _ = GetExitCodeProcess(info.hProcess, &mut code);
        let _ = CloseHandle(info.hProcess);
        if code == 0 { Outcome::Done } else { Outcome::Failed(crate::i18n::tr("Windows didn't take the certificate").into()) }
    }
}

fn registered() -> Vec<Package> {
    let all = PackageManager::new().and_then(|m| m.FindPackagesByUserSecurityIdNamePublisher(&HSTRING::new(), &NAME.into(), &PUBLISHER.into()));
    all.map(|v| v.into_iter().collect()).unwrap_or_default()
}

/// This package, for the exe in `dir`.
fn is_current(p: &Package, dir: &Path) -> bool {
    let version = p.Id().and_then(|i| i.Version()).map(|v| (v.Major, v.Minor, v.Build, v.Revision));
    let at = p.EffectiveExternalPath().map(|s| s.to_string_lossy());
    version.is_ok_and(|v| v == VERSION) && at.is_ok_and(|a| same_folder(&a, &dir.to_string_lossy()))
}

fn same_folder(a: &str, b: &str) -> bool {
    let plain = |s: &str| s.trim_end_matches('\\').to_lowercase();
    plain(a) == plain(b)
}

fn add(dir: &Path) -> Result<()> {
    for p in registered() {
        PackageManager::new()?.RemovePackageAsync(&p.Id()?.FullName()?)?.join()?;
    }
    let file = std::env::temp_dir().join(format!("PixelPerch-{}.msix", std::process::id()));
    std::fs::write(&file, ours().package).map_err(|e| Error::new(HRESULT(-1), e.to_string()))?;
    let uri = |p: &Path| Uri::CreateUri(&HSTRING::from(crate::tools::libre::address(p)));
    let done = (|| {
        let how = AddPackageOptions::new()?;
        how.SetExternalLocationUri(&uri(dir)?)?;
        let r = PackageManager::new()?.AddPackageByUriAsync(&uri(&file)?, &how)?.join()?;
        if r.IsRegistered()? { Ok(()) } else { Err(Error::new(r.ExtendedErrorCode()?, r.ErrorText()?.to_string_lossy())) }
    })();
    let _ = std::fs::remove_file(&file);
    done
}

/// Gives the exe in `dir` its identity; it counts from its next start on.
/// `ask`: an administrator may be asked for.
pub fn register(dir: &Path, ask: bool) -> Outcome {
    if crate::store::STORE || registered().iter().any(|p| is_current(p, dir)) {
        return Outcome::Done;
    }
    give(dir, ask)
}

/// For the running app at `exe`, which has no identity. Being registered
/// isn't enough then: the program may carry the setup's name (#253), or
/// Windows has lost track of the package, so it is registered again.
pub fn set_up(exe: &Path) -> Outcome {
    if crate::store::STORE {
        return Outcome::Done;
    }
    let dir = exe.parent().unwrap_or(exe);
    match super::install::become_app(exe) {
        Ok(true) => register(dir, true),
        Ok(false) => give(dir, true),
        Err(e) => Outcome::Failed(e),
    }
}

fn give(dir: &Path, ask: bool) -> Outcome {
    if !trusted() {
        match ask.then(|| as_admin(super::TRUST)) {
            Some(Outcome::Done) => {}
            Some(other) => return other,
            None => return Outcome::Declined,
        }
    }
    match add(dir) {
        Ok(()) => Outcome::Done,
        Err(e) => {
            log::debug(&format!("identity: {e}"));
            Outcome::Failed(e.message().to_string())
        }
    }
}

/// After an update: the package as the new version has it, if there is one.
pub fn refresh(dir: &Path) {
    if !registered().is_empty() {
        register(dir, false);
    }
}

/// Takes it all back. The certificate stays if the administrator says No.
pub fn unregister() {
    for p in registered() {
        let gone = p.Id().and_then(|i| i.FullName()).and_then(|n| PackageManager::new()?.RemovePackageAsync(&n)?.join());
        if let Err(e) = gone {
            log::debug(&format!("identity: {e}"));
        }
    }
    if trusted() {
        as_admin(super::UNTRUST);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_package_is_the_one_in_the_manifest() {
        let m = include_str!("../../package/content/AppxManifest.xml");
        let (a, b, c, d) = VERSION;
        assert!(m.contains(&format!("Name=\"{NAME}\" Publisher=\"{PUBLISHER}\" Version=\"{a}.{b}.{c}.{d}\"")));
        // The installed exe's manifest must name the same one.
        let exe = belonging(include_bytes!("../../res/app.manifest"), true).unwrap();
        assert!(String::from_utf8(exe).unwrap().contains(&format!("publisher=\"{PUBLISHER}\" packageName=\"{NAME}\"")));
        assert!(PUBLISHER.ends_with(&unsafe { SUBJECT.to_string() }.unwrap()));
    }

    #[test]
    fn a_program_changes_sides_and_back() {
        let setup = include_bytes!("../../res/app.manifest");
        let app = belonging(setup, true).unwrap();
        assert_ne!(app, setup);
        assert_eq!(belonging(&app, true).unwrap(), app);
        assert_eq!(belonging(&app, false).unwrap(), setup);
        assert!(belonging(b"something else", true).is_err());
        assert!(belonging(&[&app[..], &app[..]].concat(), true).is_err());
    }

    #[test]
    fn folders_are_the_same_whatever_their_case() {
        assert!(same_folder(r"C:\A\PixelPerch\", r"c:\a\pixelperch"));
        assert!(!same_folder(r"C:\A\PixelPerch", r"C:\A"));
    }
}
