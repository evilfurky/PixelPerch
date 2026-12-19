//! The names of all files and folders on this PC's drives, read from the
//! drives themselves. Windows' own index leaves out every folder it was told
//! to (and those starting with a dot, AppData, other drives), so files there
//! could never be found.
//!
//! Names and dates only, never what is in a file. The list is kept in
//! `data\files.idx` and is in memory only while Search is open.

use std::ffi::c_void;
use std::path::Path;
use std::sync::atomic::{AtomicU32, AtomicUsize, Ordering};
use std::sync::{Condvar, Mutex};

use windows::Win32::Storage::FileSystem::{
    FIND_FIRST_EX_LARGE_FETCH, FindClose, FindExInfoBasic, FindExSearchNameMatch, FindFirstFileExW, FindNextFileW, GetDriveTypeW, GetLogicalDrives,
    WIN32_FIND_DATAW,
};
use windows::Win32::System::Threading::{GetCurrentThread, SetThreadPriority, THREAD_PRIORITY_BELOW_NORMAL};
use windows::core::HSTRING;

/// `DRIVE_FIXED`: built in, or an external disk.
const FIXED: u32 = 3;
const FOLDER: u32 = 0x10;
/// A link to somewhere else (a junction or symbolic link): followed, its
/// files would be there twice, or for ever. OneDrive's folders aren't such.
const LINK_TAG: u32 = 0x2000_0000;
const REPARSE: u32 = 0x400;
const NO_PARENT: u32 = u32::MAX;
/// Between two names; no file can have it in its name.
const END: u8 = 0;
/// 100 ns ticks in a minute.
const MINUTE: u64 = 600_000_000;
/// Threads that read the drives, and that look through the names.
const READERS: usize = 8;
const LOOKERS: usize = 4;

/// Folders whose insides are made by programs, by the thousand: they are
/// found themselves, what is in them isn't.
const CLOSED: [&str; 8] = ["node_modules", "$recycle.bin", "system volume information", ".git", "__pycache__", "site-packages", "winsxs", "$windows.~bt"];
/// Folders whose files come after the person's own.
const NOISY: [&str; 4] = ["appdata", "programdata", "program files", "program files (x86)"];

fn is_one_of(list: &[&str], name: &str) -> bool {
    list.iter().any(|s| name.eq_ignore_ascii_case(s))
}

fn is_noisy(name: &str) -> bool {
    name.starts_with('.') || is_one_of(&NOISY, name)
}

/// Whether a path is in a folder programs keep for themselves.
pub fn noisy(path: &str) -> bool {
    path.split('\\').any(is_noisy)
}

/// A letter as it is compared: small, and without its accents, so "odev"
/// finds "Ödev" and "ISIK" finds "ışık".
fn plain(c: char) -> char {
    match c {
        'à'..='å' | 'ā' | 'ă' | 'ą' | '\u{1EA0}'..='\u{1EB7}' => 'a',
        'ç' | 'ć' | 'ĉ' | 'ċ' | 'č' => 'c',
        'ď' | 'đ' => 'd',
        'è'..='ë' | 'ē' | 'ĕ' | 'ė' | 'ę' | 'ě' | '\u{1EB8}'..='\u{1EC7}' => 'e',
        'ĝ' | 'ğ' | 'ġ' | 'ģ' => 'g',
        'ĥ' | 'ħ' => 'h',
        'ì'..='ï' | 'ĩ' | 'ī' | 'ĭ' | 'į' | 'ı' | '\u{1EC8}'..='\u{1ECB}' => 'i',
        'ĵ' => 'j',
        'ķ' => 'k',
        'ĺ' | 'ļ' | 'ľ' | 'ł' => 'l',
        'ñ' | 'ń' | 'ņ' | 'ň' => 'n',
        'ò'..='ö' | 'ø' | 'ō' | 'ŏ' | 'ő' | 'ơ' | '\u{1ECC}'..='\u{1EE3}' => 'o',
        'ŕ' | 'ŗ' | 'ř' => 'r',
        'ś' | 'ŝ' | 'ş' | 'š' | 'ș' => 's',
        'ţ' | 'ť' | 'ŧ' | 'ț' => 't',
        'ù'..='ü' | 'ũ' | 'ū' | 'ŭ' | 'ů' | 'ű' | 'ų' | 'ư' | '\u{1EE4}'..='\u{1EF1}' => 'u',
        'ŵ' => 'w',
        'ý' | 'ÿ' | 'ŷ' | '\u{1EF2}'..='\u{1EF9}' => 'y',
        'ź' | 'ż' | 'ž' => 'z',
        _ => c,
    }
}

/// `s` as names are compared (see `plain`).
pub fn fold(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    fold_into(s, &mut out);
    out
}

fn fold_into(s: &str, out: &mut String) {
    out.clear();
    // "e" and an accent of its own after it is the same letter.
    out.extend(s.chars().flat_map(char::to_lowercase).filter(|c| !('\u{300}'..='\u{36F}').contains(c)).map(plain));
}

/// The words looked for, or nothing when too little was typed. "*.pdf" asks
/// for what ".pdf" does.
fn asked(query: &str) -> Vec<String> {
    let words: Vec<String> = query.split_whitespace().map(|w| fold(&w.replace(['*', '"'], ""))).filter(|w| !w.is_empty()).take(16).collect();
    if words.iter().any(|w| w.chars().count() > 1) { words } else { Vec::new() }
}

#[derive(Clone, Copy, Debug, Default, PartialEq)]
struct Dir {
    parent: u32,
    /// Where its name is in `names`.
    name: u32,
    name_len: u32,
    /// Where its files' names start and end in `names`, and their dates.
    from: u32,
    to: u32,
    times: u32,
    modified: u32,
}
const DIR_BYTES: usize = 28;

#[derive(Default)]
pub struct Names {
    /// A folder always comes after the one it is in.
    dirs: Vec<Dir>,
    names: Vec<u8>,
    /// When each file was last changed, in minutes since 1601.
    times: Vec<u32>,
}

/// What one folder held.
struct Listed {
    id: u32,
    files: Vec<u8>,
    times: Vec<u32>,
    dirs: Vec<(u32, String, u32)>,
}

struct Todo {
    open: Mutex<Vec<(u32, String)>>,
    more: Condvar,
    /// Folders found and not read yet.
    left: AtomicUsize,
    next_id: AtomicU32,
}

/// The fixed drives there are, as "C:".
fn drives() -> Vec<String> {
    let there = unsafe { GetLogicalDrives() };
    (0..26u8)
        .filter(|i| there & (1 << i) != 0)
        .map(|i| format!("{}:", char::from(b'A' + i)))
        .filter(|d| unsafe { GetDriveTypeW(&HSTRING::from(format!("{d}\\"))) } == FIXED)
        .collect()
}

/// Whether what is in a folder inside `dir` is left out. `siblings` are the
/// other folders beside it.
fn is_closed(dir: &str, name: &str, siblings: &[(u32, String, u32)]) -> bool {
    let beside = |s: &str| siblings.iter().any(|(_, n, _)| n.eq_ignore_ascii_case(s));
    is_one_of(&CLOSED, name)
        // Windows itself.
        || (dir.len() == 2 && name.eq_ignore_ascii_case("windows"))
        || (name.eq_ignore_ascii_case("temp") && dir.to_ascii_lowercase().ends_with("\\appdata\\local"))
        // What Unity makes again by itself.
        || (name.eq_ignore_ascii_case("library") && beside("Assets") && beside("ProjectSettings"))
}

fn read_dir(dir: &str, id: u32) -> Listed {
    let mut out = Listed { id, files: Vec::new(), times: Vec::new(), dirs: Vec::new() };
    let mut cache = false;
    let mut d = WIN32_FIND_DATAW::default();
    let pattern = HSTRING::from(format!("\\\\?\\{dir}\\*"));
    unsafe {
        let Ok(h) = FindFirstFileExW(&pattern, FindExInfoBasic, (&raw mut d).cast::<c_void>(), FindExSearchNameMatch, None, FIND_FIRST_EX_LARGE_FETCH) else {
            // Not ours to read.
            return out;
        };
        loop {
            let n = d.cFileName.iter().position(|c| *c == 0).unwrap_or(d.cFileName.len());
            let name = String::from_utf16_lossy(&d.cFileName[..n]);
            let ticks = u64::from(d.ftLastWriteTime.dwHighDateTime) << 32 | u64::from(d.ftLastWriteTime.dwLowDateTime);
            let minutes = (ticks / MINUTE).min(u64::from(u32::MAX)) as u32;
            if d.dwFileAttributes & FOLDER == 0 {
                cache |= name == "CACHEDIR.TAG";
                out.files.extend_from_slice(name.as_bytes());
                out.files.push(END);
                out.times.push(minutes);
            } else if name != "." && name != ".." && !(d.dwFileAttributes & REPARSE != 0 && d.dwReserved0 & LINK_TAG != 0) {
                out.dirs.push((0, name, minutes));
            }
            if FindNextFileW(h, &mut d).is_err() {
                break;
            }
        }
        let _ = FindClose(h);
    }
    if cache {
        // It says itself that it can be thrown away (Rust's "target").
        out.dirs.clear();
    }
    out
}

fn read_some(todo: &Todo) -> Vec<Listed> {
    unsafe {
        let _ = SetThreadPriority(GetCurrentThread(), THREAD_PRIORITY_BELOW_NORMAL);
    }
    let mut done = Vec::new();
    loop {
        let next = {
            let Ok(mut open) = todo.open.lock() else { return done };
            loop {
                if let Some(d) = open.pop() {
                    break Some(d);
                }
                if todo.left.load(Ordering::Acquire) == 0 {
                    break None;
                }
                let Ok(woken) = todo.more.wait(open) else { return done };
                open = woken;
            }
        };
        let Some((id, dir)) = next else { return done };
        let mut listed = read_dir(&dir, id);
        let first = todo.next_id.fetch_add(listed.dirs.len() as u32, Ordering::Relaxed);
        for (k, d) in listed.dirs.iter_mut().enumerate() {
            d.0 = first + k as u32;
        }
        let inside: Vec<(u32, String)> =
            listed.dirs.iter().filter(|(_, n, _)| !is_closed(&dir, n, &listed.dirs)).map(|(id, n, _)| (*id, format!("{dir}\\{n}"))).collect();
        done.push(listed);
        todo.left.fetch_add(inside.len(), Ordering::AcqRel);
        if let Ok(mut open) = todo.open.lock() {
            open.extend(inside);
            // Under the lock, so nobody misses the end.
            todo.left.fetch_sub(1, Ordering::AcqRel);
        }
        todo.more.notify_all();
    }
}

impl Names {
    /// Reads all drives; takes seconds to a minute.
    pub fn read_drives() -> Names {
        Self::read(&drives())
    }

    fn read(roots: &[String]) -> Names {
        let todo = Todo {
            open: Mutex::new(roots.iter().enumerate().map(|(i, r)| (i as u32, r.clone())).collect()),
            more: Condvar::new(),
            left: AtomicUsize::new(roots.len()),
            next_id: AtomicU32::new(roots.len() as u32),
        };
        let readers = std::thread::available_parallelism().map_or(2, |n| (n.get() / 2).clamp(1, READERS));
        let mut lists: Vec<Vec<Listed>> = std::thread::scope(|s| {
            let all: Vec<_> = (0..readers).map(|_| s.spawn(|| read_some(&todo))).collect();
            all.into_iter().filter_map(|t| t.join().ok()).collect()
        });
        let mut out = Names { dirs: vec![Dir::default(); todo.next_id.load(Ordering::Acquire) as usize], ..Names::default() };
        out.names.reserve_exact(lists.iter().flatten().map(|l| l.files.len() + l.dirs.iter().map(|d| d.1.len()).sum::<usize>()).sum());
        out.times.reserve_exact(lists.iter().flatten().map(|l| l.times.len()).sum());
        for (i, r) in roots.iter().enumerate() {
            out.name_dir(i, NO_PARENT, r, 0);
        }
        for l in lists.iter_mut().flat_map(std::mem::take) {
            for (id, name, modified) in &l.dirs {
                out.name_dir(*id as usize, l.id, name, *modified);
            }
            let d = &mut out.dirs[l.id as usize];
            d.from = out.names.len() as u32;
            d.to = d.from + l.files.len() as u32;
            d.times = out.times.len() as u32;
            out.names.extend_from_slice(&l.files);
            out.times.extend_from_slice(&l.times);
        }
        out
    }

    fn name_dir(&mut self, id: usize, parent: u32, name: &str, modified: u32) {
        let d = &mut self.dirs[id];
        (d.parent, d.name, d.name_len, d.modified) = (parent, self.names.len() as u32, name.len() as u32, modified);
        self.names.extend_from_slice(name.as_bytes());
    }

    /// Files and folders in the list.
    pub fn count(&self) -> usize {
        self.dirs.len() + self.times.len()
    }

    fn dir_name(&self, d: &Dir) -> &[u8] {
        &self.names[d.name as usize..(d.name + d.name_len) as usize]
    }

    fn path(&self, mut dir: u32, file: Option<&[u8]>) -> String {
        let mut parts: Vec<&[u8]> = file.into_iter().collect();
        while let Some(d) = self.dirs.get(dir as usize) {
            parts.push(self.dir_name(d));
            dir = d.parent;
        }
        parts.reverse();
        String::from_utf8_lossy(&parts.join(&b'\\')).into_owned()
    }

    /// The paths that answer `query`, the best first, `most` of them. Each
    /// word is in the name, or in a folder's on the way to it; one at least
    /// in the name itself.
    pub fn find(&self, query: &str, most: usize) -> Vec<String> {
        let words = asked(query);
        if words.is_empty() {
            return Vec::new();
        }
        // For each folder: the words in its path, and whether it is noisy.
        let mut seen: Vec<(u32, bool)> = Vec::with_capacity(self.dirs.len());
        let mut hits: Vec<Hit> = Vec::new();
        let mut buf = String::new();
        for (i, d) in self.dirs.iter().enumerate() {
            let (above, noisy) = seen.get(d.parent as usize).copied().unwrap_or((0, false));
            let name = self.dir_name(d);
            let own = words_in(name, &words, &mut buf);
            if let Some(tier) = tier(own, above, &words, &buf) {
                hits.push(Hit { tier: tier + if noisy { NOISE } else { 0 }, age: !d.modified, dir: i as u32, file: None });
            }
            seen.push((above | own, noisy || std::str::from_utf8(name).is_ok_and(is_noisy)));
        }
        let part = self.dirs.len().div_ceil(LOOKERS).max(1);
        let (seen, words) = (&seen, &words);
        std::thread::scope(|s| {
            let all: Vec<_> = (0..LOOKERS).map(|k| s.spawn(move || self.find_files(k * part, part, seen, words, most))).collect();
            hits.extend(all.into_iter().filter_map(|t| t.join().ok()).flatten());
        });
        hits.sort_unstable();
        hits.truncate(most);
        hits.iter().map(|h| self.path(h.dir, h.file.map(|(a, b)| &self.names[a as usize..b as usize]))).collect()
    }

    fn find_files(&self, from: usize, many: usize, seen: &[(u32, bool)], words: &[String], most: usize) -> Vec<Hit> {
        let mut hits = Vec::new();
        let mut buf = String::new();
        for (i, d) in self.dirs.iter().enumerate().skip(from).take(many) {
            let (above, noisy) = seen[i];
            let mut at = d.from;
            for (k, name) in self.names[d.from as usize..d.to as usize].split(|b| *b == END).enumerate() {
                let start = at;
                at += name.len() as u32 + 1;
                if name.is_empty() {
                    continue;
                }
                let own = words_in(name, words, &mut buf);
                if let Some(tier) = tier(own, above, words, &buf) {
                    let time = self.times.get(d.times as usize + k).copied().unwrap_or(0);
                    hits.push(Hit { tier: tier + if noisy { NOISE } else { 0 }, age: !time, dir: i as u32, file: Some((start, at - 1)) });
                }
            }
            // A short word is in nearly every name: only the best are kept.
            if hits.len() > 50_000 {
                hits.select_nth_unstable(most);
                hits.truncate(most);
            }
        }
        hits
    }

    pub fn to_bytes(&self) -> Vec<u8> {
        let mut out = Vec::with_capacity(MAGIC.len() + 12 + self.dirs.len() * DIR_BYTES + self.times.len() * 4 + self.names.len());
        out.extend_from_slice(MAGIC);
        for n in [self.dirs.len(), self.times.len(), self.names.len()] {
            out.extend_from_slice(&(n as u32).to_le_bytes());
        }
        for d in &self.dirs {
            for n in [d.parent, d.name, d.name_len, d.from, d.to, d.times, d.modified] {
                out.extend_from_slice(&n.to_le_bytes());
            }
        }
        for t in &self.times {
            out.extend_from_slice(&t.to_le_bytes());
        }
        out.extend_from_slice(&self.names);
        out
    }

    /// What `to_bytes` made; `None` when anything in it can't be right.
    pub fn from_bytes(b: &[u8]) -> Option<Names> {
        let b = b.strip_prefix(MAGIC)?;
        let (head, b) = b.split_at_checked(12)?;
        let mut sizes = numbers(head).map(|n| n as usize);
        let (dirs, times, names) = (sizes.next()?, sizes.next()?, sizes.next()?);
        let (dir_bytes, b) = b.split_at_checked(dirs.checked_mul(DIR_BYTES)?)?;
        let (time_bytes, name_bytes) = b.split_at_checked(times.checked_mul(4)?)?;
        if name_bytes.len() != names {
            return None;
        }
        let mut out = Names { dirs: Vec::with_capacity(dirs), names: name_bytes.to_vec(), times: numbers(time_bytes).collect() };
        for (i, d) in dir_bytes.chunks_exact(DIR_BYTES).enumerate() {
            let mut n = numbers(d);
            let mut next = || n.next();
            let d = Dir { parent: next()?, name: next()?, name_len: next()?, from: next()?, to: next()?, times: next()?, modified: next()? };
            let fits = (d.name as usize).checked_add(d.name_len as usize)? <= names && d.from <= d.to && d.to as usize <= names;
            if !fits || !(d.parent == NO_PARENT || (d.parent as usize) < i) {
                return None;
            }
            out.dirs.push(d);
        }
        Some(out)
    }

    /// Reads `file`; nothing when there is none, or a damaged one: the
    /// drives are then read again anyway.
    pub fn load(file: &Path) -> Option<Names> {
        Names::from_bytes(&std::fs::read(file).ok()?)
    }
}

const MAGIC: &[u8] = b"PixelPerch names 1\n";

fn numbers(b: &[u8]) -> impl Iterator<Item = u32> {
    b.chunks_exact(4).map(|c| u32::from_le_bytes([c[0], c[1], c[2], c[3]]))
}

/// A match; the smallest is the best.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
struct Hit {
    tier: u8,
    /// Smaller for what was changed later.
    age: u32,
    dir: u32,
    file: Option<(u32, u32)>,
}

/// Files of programs come after the person's own that match nearly as well.
const NOISE: u8 = 3;

/// Which of `words` are in `name`, as bits; its folded form is left in `buf`.
fn words_in(name: &[u8], words: &[String], buf: &mut String) -> u32 {
    buf.clear();
    if name.is_ascii() {
        buf.extend(name.iter().map(|b| char::from(b.to_ascii_lowercase())));
    } else {
        fold_into(&String::from_utf8_lossy(name), buf);
    }
    words.iter().enumerate().filter(|(_, w)| buf.contains(w.as_str())).fold(0, |m, (i, _)| m | 1 << i)
}

/// How well a name answers, lower being better: `own` are the words in it,
/// `above` those in its folders' names.
fn tier(own: u32, above: u32, words: &[String], name: &str) -> Option<u8> {
    let all = (1u32 << words.len()) - 1;
    if own == 0 || (own | above) != all {
        return None;
    }
    if own != all {
        return Some(3);
    }
    let first = words[0].as_str();
    let stem = name.rsplit_once('.').map_or(name, |(s, _)| s);
    if words.len() == 1 && (name == first || stem == first) {
        Some(0)
    } else if name.starts_with(first) {
        Some(1)
    } else {
        Some(2)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A folder of made-up files, taken away at the end.
    struct Tree(std::path::PathBuf);

    impl Tree {
        fn new(name: &str, files: &[&str]) -> Tree {
            let root = std::env::temp_dir().join(format!("pixelperch-names-{name}-{}", std::process::id()));
            for f in files {
                let file = root.join(f);
                std::fs::create_dir_all(file.parent().unwrap()).unwrap();
                std::fs::write(file, "").unwrap();
            }
            Tree(root)
        }

        fn names(&self) -> Names {
            Names::read(&[self.0.to_string_lossy().into_owned()])
        }

        /// What is found, without the folder the tree is in.
        fn find(&self, n: &Names, query: &str) -> Vec<String> {
            let root = format!("{}\\", self.0.display());
            n.find(query, 20).iter().map(|p| p.strip_prefix(&root).unwrap_or(p).to_string()).collect()
        }
    }

    impl Drop for Tree {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn accents_and_capitals_make_no_difference() {
        assert_eq!(fold("ÖDEV Işık İstanbul"), "odev isik istanbul");
        assert_eq!(fold("cafe\u{301} Éditeur"), "cafe editeur");
        assert_eq!(fold("ক্যালেন্ডার"), "ক্যালেন্ডার");
    }

    #[test]
    fn files_are_found_anywhere_in_their_name_and_in_folders_windows_leaves_out() {
        let t = Tree::new("find", &[".config\\tool\\settings.json", "Projects\\Train\\level one.blend", "Okul\\Ödev 3.docx"]);
        let n = t.names();
        assert_eq!(t.find(&n, "settings"), [".config\\tool\\settings.json"]);
        assert_eq!(t.find(&n, "VEL"), ["Projects\\Train\\level one.blend"], "the middle of a word");
        assert_eq!(t.find(&n, "odev"), ["Okul\\Ödev 3.docx"]);
        assert_eq!(t.find(&n, "*.blend"), ["Projects\\Train\\level one.blend"]);
        assert_eq!(t.find(&n, "one level"), ["Projects\\Train\\level one.blend"], "in any order");
    }

    #[test]
    fn a_word_may_be_in_a_folders_name() {
        let t = Tree::new("folders", &["Train\\readme.md", "Plane\\readme.md"]);
        let n = t.names();
        assert_eq!(t.find(&n, "train readme"), ["Train\\readme.md"]);
        assert_eq!(t.find(&n, "plane"), ["Plane"], "the folder, not all that is in it");
        assert!(t.find(&n, "boat readme").is_empty());
    }

    #[test]
    fn the_closest_name_is_first_and_programs_files_are_last() {
        let t = Tree::new("order", &["AppData\\plan.txt", "a\\my plan.txt", "a\\planet.txt", "a\\plan.txt"]);
        let n = t.names();
        assert_eq!(t.find(&n, "plan"), ["a\\plan.txt", "a\\planet.txt", "a\\my plan.txt", "AppData\\plan.txt"]);
    }

    #[test]
    fn what_programs_make_by_the_thousand_is_left_out() {
        let t = Tree::new("closed", &["web\\node_modules\\x\\thing.js", "rust\\CACHEDIR.TAG", "rust\\debug\\thing.o", "game\\Assets\\thing.cs", "game\\ProjectSettings\\a", "game\\Library\\thing.bin", "Library\\thing.pdf"]);
        let n = t.names();
        let mut found = t.find(&n, "thing");
        found.sort();
        assert_eq!(found, ["Library\\thing.pdf", "game\\Assets\\thing.cs"]);
        assert_eq!(t.find(&n, "node_modules"), ["web\\node_modules"], "the folder itself is there");
    }

    #[test]
    fn one_letter_is_too_little() {
        assert!(asked("a").is_empty() && asked(" * ").is_empty() && asked("").is_empty());
        assert_eq!(asked("a \"plan\""), ["a", "plan"]);
    }

    #[test]
    fn the_list_is_the_same_after_it_was_kept() {
        let t = Tree::new("kept", &["a\\b\\plan.txt", "c.txt"]);
        let n = t.names();
        let bytes = n.to_bytes();
        let again = Names::from_bytes(&bytes).unwrap();
        assert_eq!((again.count(), t.find(&again, "plan")), (n.count(), t.find(&n, "plan")));
        // Damaged: not taken, and no panic.
        for cut in [0, 5, MAGIC.len() + 3, MAGIC.len() + 40, bytes.len() - 1] {
            assert!(Names::from_bytes(&bytes[..cut]).is_none(), "{cut}");
        }
        for i in 0..bytes.len() {
            let mut bad = bytes.clone();
            bad[i] ^= 0xFF;
            if let Some(n) = Names::from_bytes(&bad) {
                n.find("plan txt", 5);
            }
        }
    }

    /// Live check (run with --ignored): counts and times only.
    #[test]
    #[ignore]
    fn all_names_on_this_pc() {
        for _ in 0..2 {
            let t = std::time::Instant::now();
            let n = Names::read_drives();
            println!("{} files, {} folders, {} MB in {} ms", n.times.len(), n.dirs.len(), n.to_bytes().len() / 1_000_000, t.elapsed().as_millis());
            for q in ["re", "readme", "train level", ".blend"] {
                let t = std::time::Instant::now();
                println!("{q}: {} in {} ms", n.find(q, 60).len(), t.elapsed().as_millis());
            }
        }
    }
}
