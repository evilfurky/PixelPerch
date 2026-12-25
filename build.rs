// Embeds res/app.rc (Windows manifest: per-monitor DPI v2, long paths; the
// app icon).
fn main() {
    pack_languages();
    println!("cargo:rerun-if-changed=res/app.rc");
    println!("cargo:rerun-if-changed=res/app.manifest");
    println!("cargo:rerun-if-changed=res/pixelperch.ico");
    // Its DLLs come from System32 only: the setup runs in the downloads
    // folder, where anyone's DLL may lie, and asks for an administrator.
    println!("cargo:rustc-link-arg-bins=/DEPENDENTLOADFLAG:0x800");
    let store = std::env::var_os("CARGO_FEATURE_STORE").is_some();
    let arm = std::env::var("CARGO_CFG_TARGET_ARCH").is_ok_and(|a| a == "aarch64");
    let rc = if store || arm { other_resources(store, arm) } else { "res/app.rc".into() };
    embed_resource::compile(rc, embed_resource::NONE)
        .manifest_required()
        .expect("failed to compile res/app.rc");
}

/// The resources with another manifest. The Store's package gives the app its
/// identity, so its manifest names no other package; ARM's names its processor.
fn other_resources(store: bool, arm: bool) -> std::path::PathBuf {
    let out = std::path::PathBuf::from(std::env::var_os("OUT_DIR").expect("OUT_DIR"));
    let here = std::env::current_dir().expect("the project's folder");
    let manifest = std::fs::read_to_string("res/app.manifest").expect("app.manifest");
    let kept: Vec<&str> = manifest.lines().filter(|l| !(store && l.trim_start().starts_with("<msix "))).collect();
    assert_eq!(kept.len() + usize::from(store), manifest.lines().count(), "one <msix> line");
    let (x64, arm64) = ("processorArchitecture=\"amd64\"", "processorArchitecture=\"arm64\"");
    let text = kept.join("\n");
    assert_eq!(text.matches(x64).count(), 1, "one processor");
    let text = if arm { text.replace(x64, arm64) } else { text };
    std::fs::write(out.join("other.manifest"), text).expect("other.manifest");
    let path = |p: std::path::PathBuf| p.display().to_string().replace('\\', "/");
    let rc = format!("1 24 \"{}\"\n1 ICON \"{}\"\n", path(out.join("other.manifest")), path(here.join("res/pixelperch.ico")));
    std::fs::write(out.join("other.rc"), rc).expect("other.rc");
    out.join("other.rc")
}

/// Packs the translations with Windows' own compression; src/i18n/pack.rs
/// unpacks them.
fn pack_languages() {
    let out = std::path::PathBuf::from(std::env::var_os("OUT_DIR").expect("OUT_DIR"));
    println!("cargo:rerun-if-changed=src/i18n/lang");
    for file in std::fs::read_dir("src/i18n/lang").expect("the languages") {
        let file = file.expect("a language").path();
        println!("cargo:rerun-if-changed={}", file.display());
        let text = std::fs::read(&file).expect("a language");
        let name = file.with_extension("packed");
        std::fs::write(out.join(name.file_name().expect("its name")), pack(&text)).expect("a packed language");
    }
}

#[link(name = "cabinet", kind = "raw-dylib")]
unsafe extern "system" {
    fn CreateCompressor(algorithm: u32, allocation: *const std::ffi::c_void, handle: *mut isize) -> i32;
    fn Compress(handle: isize, data: *const u8, size: usize, out: *mut u8, room: usize, written: *mut usize) -> i32;
    fn CloseCompressor(handle: isize) -> i32;
}

fn pack(data: &[u8]) -> Vec<u8> {
    const LZMS: u32 = 5;
    let (mut handle, mut size) = (0isize, 0usize);
    let mut out = vec![0u8; data.len() + 4096];
    unsafe {
        assert!(CreateCompressor(LZMS, std::ptr::null(), &mut handle) != 0, "Windows' compression");
        assert!(Compress(handle, data.as_ptr(), data.len(), out.as_mut_ptr(), out.len(), &mut size) != 0, "packing a language");
        CloseCompressor(handle);
    }
    out.truncate(size);
    out
}
