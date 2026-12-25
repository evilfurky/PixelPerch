# Contributing to PixelPerch

Thanks for wanting to help! Bug reports, ideas, translations and code are all
welcome.

## Before you start

- **Found a bug?** [Open an issue](https://github.com/Rover1218/PixelPerch/issues/new/choose)
  with what you did, what happened, and your PixelPerch and Windows versions.
- **Have an idea or a question?** Start a
  [discussion](https://github.com/Rover1218/PixelPerch/discussions) first.
- **Want to change something big?** Open an issue or a discussion before you
  write the code, so we can agree on the idea first. PixelPerch tries to stay
  small and fast, and features that break whenever Windows updates are
  unlikely to be taken.
- **Found a security problem?** Don't open an issue; see [SECURITY.md](SECURITY.md).

## Building

You need Windows 11 or 10, [Rust](https://rustup.rs) and the Visual Studio C++ build
tools.

```powershell
git clone https://github.com/Rover1218/PixelPerch
cd PixelPerch
cargo test
cargo build --release
```

`target\release\pixelperch.exe` is the app. How the code is put together is in
[CLAUDE.md](CLAUDE.md), written for people as well as for coding agents.

## Making a change

- Keep each pull request to one fix or one feature.
- `cargo test` must pass. Add tests for what you change: work out positions
  and decisions in plain functions and test those.
- Keep the style of the code around you. Comments are short, plain English
  that says *why*.
- Some files have CRLF line endings and some LF. Keep what the file has, and
  don't reformat whole files.
- Commit messages start with `feat:`, `fix:`, `docs:`, `test:`, `chore:` or
  `refactor:`.
- Commit messages don't name AI tools as co-authors. If your tool adds a
  `Co-Authored-By` line for itself, remove it before you push.
- Never put anything from your own PC (names, files, Wi-Fi networks, window
  titles) into screenshots, tests or logs.

## Translations

The words PixelPerch shows are in `src\i18n\lang`, one file per language. Each
line is the English text, a Tab, and the translation. Whenever you add or change
English text in the code, add a line to every language file, then update the
list of texts:

```powershell
$env:NP_WRITE_KEYS = "1"; cargo test keys_txt
```

To fix a translation, change the text after the Tab. If you speak a language
PixelPerch doesn't have yet, open an issue and we'll work it out together.

## Code of conduct

Please be kind and patient with everyone here. See
[CODE_OF_CONDUCT.md](CODE_OF_CONDUCT.md).
