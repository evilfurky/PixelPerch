# PixelPerch: notes for coding agents and contributors

A Dynamic-Island-style notch and a taskbar replacement ("the dock") for
Windows 11. One Rust program of about 3 MB, no framework, no web view. The
[README](README.md) says what it does for people; this file says how it works
and what to watch out for. Keep it true: when you change something described
here, change it here too.

## Commands

```powershell
cargo test --quiet                      # all tests; about half a minute
cargo build --release                   # 1 to 4 minutes (LTO)
powershell -ExecutionPolicy Bypass -File scripts\install.ps1    # build, then install to .\app and start
python scripts\pictures.py              # draws docs\pictures again (needs Pillow)
python scripts\film.py                  # the README's film, link.png and dist\film.mp4 (needs ffmpeg too)
powershell -ExecutionPolicy Bypass -File scripts\release.ps1 -Version 1.2.3 -Notes "..." -Publish
powershell -ExecutionPolicy Bypass -File scripts\store.ps1      # the Microsoft Store's package, into dist
```

- Rust 2024, `windows` crate 0.101, MSVC toolchain. `.cargo/config.toml` links
  the C runtime statically, so no redistributable is needed.
- `#[ignore]`d tests touch the real PC (they read windows, start Office or
  LibreOffice, play with the tray). Read one before running it. Those called
  `picture_...` only draw pictures and are safe.
- On the owner's PC, Rust is in `E:\Rust` and everything the build writes
  belongs on `E:`, never on `C:`. `install.ps1` and `release.ps1` set this up.
  For cargo by hand, set:
  `RUSTUP_HOME=E:\Rust\rustup`, `CARGO_HOME=E:\Rust\cargo`,
  `TEMP` and `TMP` = `<repo>\.tmp`, and put `E:\Rust\cargo\bin` on `PATH`.
- `app\`, `.tmp\`, `dist\` and `target\` are not in git. `app\` is the owner's
  own installed copy, **with their settings and history in `app\data`**.

## How it is put together

**One UI thread, one `App`** (`src/app.rs`). It owns the config, graphics,
panels and tray icon, and reacts to window messages. Everything slow runs on a
thread from `net::spawn` (COM ready, multithreaded) and answers with an
`AppEvent` through `EventSender` (`src/events.rs`). Never block the UI thread.

**Drawing.** The glass, sizes and springs are Windows.UI.Composition visuals
(`src/render/island.rs`), animated by Windows itself: the app does no work per
frame. Content is drawn with Direct2D and DirectWrite through `Painter`
(`src/ui/painter.rs`), in DIPs, only when something changed. While drawing,
panels push `HitRegion`s; clicks are matched against those.

**Panels.** Each tab implements `Panel` (`src/panels/mod.rs`): `draw`,
`on_open`, `on_close`, `on_action`, `on_event`, and more with defaults
(`on_press` and `on_press_move` for selecting text, `on_hover` for what the
wheel is over, `holds_open` while it has the keyboard). A tab costs nothing
while closed: what it needs starts in `on_open` and stops in `on_close`. Two
work from the start: reminders are waited for (only while there are any), and
screen time is counted. Both end when their tab is switched off (`Drop`).

To add a tab: a variant in `PanelId` (names, title, glyph), a line in
`make_panel` (`app.rs`), its `Action` variant (`ui/hit.rs`), its place in
`PANELS` (`config/mod.rs`), a `picture_` test, and the README. People who have a
`panels` list of their own don't get a new tab from `PANELS`: add it to
`LATER_PANELS` and raise `PANELS_VERSION`, and it is added to their list once.
Settings lists every tab by itself. Those in `OFF_AT_FIRST` (Wallpapers) are
there only once somebody switches them on.

What a tab keeps goes through `kept.rs`: a JSON file written whole or not at
all, and put aside as `.bad` when it can't be read. Text is typed into a
`Field` (one line) or a `TextBox` (several, with selection and undo).

**Config.** `data\config.toml` next to the exe. Every key is optional, unknown
keys are reported, and edits take effect at once (`config/watch.rs`). The
Settings window only changes single keys in the text (`settings/edit.rs`), so
comments and order stay.

| Folder | What is in it |
|---|---|
| `app.rs`, `layout.rs`, `presence.rs`, `monitors.rs` | the island: sizes, when it hides, goes slim or opens, which screen |
| `window/` | the overlay window, tray icon, hotkeys, keyboard hooks, watching other windows |
| `render/`, `ui/` | compositor visuals, devices, pictures; painter, tabs, text field, logos |
| `music/`, `search/`, `ai/`, `calendar/` (with reminders), `todo/`, `notes/`, `widgets/`, `wallpaper/`, `tools/`, `shelf/`, `taskmgr/`, `screentime/`, `clipboard/`, `notifications/`, `controls/` | one per tab |
| `popups/` | volume, brightness, Caps Lock and so on, and keeping Windows' own popups away |
| `preview/` | Space on a file in Explorer |
| `taskbar/` | the dock |
| `settings/` | the Settings window |
| `setup/`, `update/` | installing, package identity, removing; updates |
| `focus.rs`, `kept.rs`, `net.rs`, `log.rs`, `support.rs`, `autostart.rs` | holding notifications back, small files in `data\`, web requests, debug output (never to disk), "this PC doesn't have that", starting with Windows |

Every file starts with a `//!` comment saying what it is for. Read that first.

## The dock

`src/taskbar/`. A thread-local `Host` on the UI thread owns a `Bar` per screen.

- **Speed** (`[taskbar] speed`): `IslandVisual::set_pace` scales its springs
  and fades; the bars get it from the config, popups from the thread-local
  `taskbar::pace()`, the zoom from `Lens::step(pace)`.

- **Hiding Windows' taskbar** (`explorer.rs`): it is set to auto-hide and its
  windows are hidden. What it was before goes into `data\taskbar-hidden.txt`
  *first*, so every way out can restore it: quitting, the next start, and the
  watchdog (`--watchdog <pid>`, a second copy of the exe that waits for the
  first to end). Never change this order. Explorer shows its bar again whenever
  it likes, so a hook (`Keeper`) hides it at once; it must end before `restore`.
- **Calling a tucked dock** (`tuck.rs`, `hide.rs`): its window is then a strip of
  2 px, at the bottom along the whole edge. The time runs from the first touch,
  never from the last move.
- **Space for maximised windows** (`workarea.rs`): set without announcing it.
  Explorer puts its own value back whenever it hears of a change, and the two
  would argue for ever.
- **Right-clicking the dock** (`buttons.rs`, `dock_lines`) also offers
  Settings, Pause notch, Restart and Quit, so the tray icon can be hidden
  (`general.show_tray_icon`, on by default; its menu stays while shown). It
  is visible whenever the dock is off, whatever the switch says: then it is
  the only way to Settings and Quit.
- **Jump Lists** (`jumplist.rs`): read on demand when an app is right-clicked,
  capped in file size (2 MB) and time (120 ms). Recent and Frequent items come
  from `IApplicationDocumentLists` where Windows provides them; tasks, custom
  categories and pinned items come from `.customDestinations-ms` and
  `.automaticDestinations-ms`. Items launch through their shell link, PIDL or
  activation manager, never raw command lines, and any missing or malformed file
  is skipped so the rest of the menu stays usable. Tall menus drop lines from
  the longest non-Tasks list first (Tasks last) to fit the screen
  (`flyout::fit_jump_sections`).
- **Tray icons** (`tray/`): our own `Shell_TrayWnd` window gets them first and
  passes everything on to Windows' taskbar. Icons of programs run as
  administrator never reach us, nor do those added while Windows' taskbar is in
  front of ours (at sign-in, when everything starts at once); `held.rs` adopts
  them. An adopted icon doesn't say where its clicks go, so until its app has
  answered `ask_silent` it is "silent": a click opens its program instead.
- **Space previews** (`preview/handler.rs`): pictures and text are drawn by
  us; any other file goes to the preview handler Windows has for its kind
  (the one Explorer's Alt+P pane uses), nothing named. Out of process only
  (`CLSCTX_LOCAL_SERVER`, never loaded into ours), driven from a thread of its
  own so a hung handler can't stop the island, and unloaded when the preview
  closes. `cargo test live_preview_handlers -- --ignored --nocapture` opens a
  file of each kind from Downloads, Documents… (`PREVIEW_ONLY=pdf`,
  `PREVIEW_WAIT=15` for slow ones) and saves what was drawn in `.tmp/handlers`.
- **Apps that leave the taskbar and come back** (`tray/host.rs`): an app that
  goes to the tray calls `ITaskbarList::DeleteTab`, and later `AddTab`. Windows
  finds the taskbar for that through the `TaskbandHWND` property of the first
  `Shell_TrayWnd`, which is ours. Without Explorer's own value on it, `AddTab`
  fails, the window keeps its `ITaskList_Deleted` mark, and the app is missing
  from the dock until it is restarted. `AddTab` sends no message either, so the
  dock looks again half a second after a window has changed.
- **Re-entrancy**: menus and COM calls pump messages while `Host` is borrowed.
  Messages that come then are queued (`Deferred`). Keep to that pattern, or it
  panics, and a panic ends the app (`panic = "abort"`).
- **Pins** are imported from Windows once, then kept in the config.
- **Grouping** (`matches_pin`): when a pin and a window both name an app id, the
  id alone decides, as on Windows; else the program does. A browser's profiles
  each name their own, so each gets a button, with the icon, name and command
  its window gives Windows (`relaunch.rs`).
- `[taskbar] preview = true` draws the dock over Windows' taskbar without
  hiding it. Use that to look at changes.
- **Icons on hover**: some apps ship another drawing for large sizes
  (DBeaver). The zoom takes the largest size with the dock icon's outline,
  else that icon made larger (`icons::zoom_pixels`); `audit_icon_sizes_match`
  checks every pin and window.

The island and dock must survive "minimise all" and "show desktop": while that
happens, the desktop briefly looks like a fullscreen window, so both look again
once the windows have settled (`window/foreground.rs`, `TIMER_SETTLE` in
`app.rs`, `taskbar/tuck.rs`).

The search key also works while a fullscreen app hides the island:
`over_fullscreen` in `app.rs` makes `compute_presence` ignore that app until the
island closes. Not while a game holds the screen (#37).

## Setup, identity, updates

There is **one exe with several jobs** (`src/setup/mod.rs`):

| Started as | Does |
|---|---|
| a name containing "setup", no arguments | the install window |
| `--install-to <dir>` | installs silently, without setting up notifications |
| `--update <dir>` | takes the place of the app in `<dir>` and starts it |
| `--uninstall` | copies itself to the temp folder and continues there as `--uninstall-from <dir>` |
| `--trust`, `--untrust` | as administrator: the certificate, nothing else |
| `--settings`, `--watchdog <pid>` | opens Settings; see "The dock" |
| anything else | the app |

Installing is per user: no administrator, an entry in `HKCU\...\Uninstall`, a
Start menu shortcut, and the Run entry the app itself writes at its start.

**Package identity** (`setup/identity.rs`). Reading notifications needs one. A
small signed package (`package\pixelperch.msix`) with an "external location"
gives it to the exe in its folder.

- Windows ends every process of a package when the package is removed. So the
  setup must not belong to it: as built, the manifest names a package that
  doesn't exist (`PixelPerch.SetupApp`), and installing writes the same bytes
  with `PixelPerch.Personal`. Both names have the same length on purpose.
- The certificate's key was destroyed after signing (`make-package.ps1`), so
  trusting it can't be abused. A new package therefore means a new certificate
  and one more administrator question for everybody. Avoid changing
  `package\content`.
- The setup runs in the downloads folder and asks for an administrator, so it
  loads DLLs only from System32 (`build.rs`, `setup::run`). Keep that.

**Updates** (`src/update/`). 20 seconds after the start and then every ten
minutes, the app reads `update.json` from the newest GitHub release. It holds
the version, size, SHA-256 and an ECDSA P-256 signature over all three, checked
with `res\update-key.txt`. A newer version is fetched, checked, and offered; it
is installed only on a click.

- `signed_text` in `update/offer.rs` and the text in `scripts\sign-update.ps1`
  must stay the same.
- To try updates without GitHub, build with `PIXELPERCH_FEED` set to an address
  such as `http://127.0.0.1:8765/` and serve the two files there. `release.ps1`
  clears that variable.

## Making a release

1. Everything committed, tests green, on the branch that is pushed.
2. The update key is in `..\PixelPerch-Keys\update-key.txt`, next to the
   repository, never inside it. **Never print, commit or upload it.** If it is
   lost, installed copies can't be updated any more. Don't run `make-keys.ps1`
   on a PC without it: that would make a different key.
3. `scripts\release.ps1 -Version X.Y.Z -Notes "..." -Publish` (with `-Gh <path>`
   if the GitHub CLI isn't on `PATH`). It sets the version in `Cargo.toml`,
   tests, builds, signs, commits, tags, pushes, and creates the release with
   both files. Without `-Publish` it only fills `dist\`.
4. If it stops after the tag was pushed, create the release by hand with the
   files in `dist\`:
   `gh release create vX.Y.Z dist\PixelPerch-Setup.exe dist\update.json --latest`.
5. A release must always have both files, under exactly these names.

## The Microsoft Store's copy

Live since 2026-12-08: https://apps.microsoft.com/detail/9P2959VB9726. A new
version is a GitHub release and one upload there (Partner Center, **Start
update**, Packages), which only the owner can do.

`cargo --features store`, built and packed by `scripts\store.ps1` into
`dist\PixelPerch-Store-<version>.msix`. It is unsigned: the Store signs it. What
to fill in there is in `package\store\listing.md`; its pictures come from
`python scripts\pictures.py store`. `src/store.rs` is the only new module;
everywhere else, look for `STORE`. What is different, and why:

- **No setup, no updater, no certificate.** Windows installs, updates and
  removes it, and the package itself gives the identity. `build.rs` leaves the
  `<msix>` line out of the manifest.
- **Files** are in the package's local folder, as its own folder is read-only.
  Text is sealed for the Windows account (`kept.rs`): Store policy 10.5.4 asks
  for encryption. Copies from password managers are left out at first.
- **Starting with Windows** is the manifest's `startupTask`, not a Run entry.
- **Registry values are written by Windows' reg.exe** (`controls/registry.rs`).
  What a packaged app writes itself goes to a private registry that Windows
  never reads. A process from outside the package doesn't have that, but our own
  exe always belongs to the package, however it is started.
- **Quick Controls switch directly, as in the normal copy.** The owner decided
  so, knowing that policy 10.2.8 asks for official ways and that night light,
  nearby sharing, energy saver, airplane mode and mono audio have none. If
  Microsoft objects, let that tile open its page in Windows' Settings.
- **It is told before it is removed or updated**: `WM_ENDSESSION` with
  `ENDSESSION_CLOSEAPP`. Then it quits and gives Windows' taskbar back
  (`is_being_closed`). The watchdog can't: Windows ends it too. After an update
  Windows opens the app again (`come_back_after_updates`).

It has its own target folder, so it can't end up in a release. Run the tests in
both variants. When `PRIVACY.md` stops being true, change it: the Store links to
it.

## Decisions already made

- **Light above all.** No background polling beyond the cursor check of the
  closed island and, while screen time is on, one look every five seconds at
  which window is in front, with one in six also at what runs; no web view, few
  dependencies. `scripts\measure.ps1` measures; results go into
  `docs\footprint.md`.
- **All data next to the exe**, in `data\`, with limits on its size. Private
  clipboard text is sealed with DPAPI.
- **Nothing goes online unasked** except the look for updates, which has a
  switch. New services need a row in the README's "What goes online".
- **No features that drive other apps' windows.** A tab with mute and end
  buttons for calls was built and taken out again: it broke with every update
  of the apps. Snap zones and a colour picker were declined too.
- **The shelf never copies, moves or deletes files itself.** It keeps paths. What
  it is given is never taken as a move; dragged out, the target copies, or
  moves when the user has chosen that.
- **Screen time** knows apps by name and minutes only: no titles, no addresses.
  Background time counts only apps that were in front in the kept days (most of
  what runs is no app), never Windows' own, and only while someone is there.
- **Updates are never silent** and always signed.
- **Files are never overwritten** by the converter, and originals only read.
  Office is used in its own hidden process with macros off; an Office the user
  works in is left alone.
- **It has to work on every PC**: other drives, screens, scales, languages, no
  battery, no microphone, no Office. Missing things are greyed out or left out
  (`support.rs`).
- Don't take code or layouts from other notch apps; several have licences that
  forbid it.
- **Also declined:** progress bars on dock icons (#13), an app drawer, our own
  Start or Search, one switch to hide all Windows banners (#24), and anything
  built on undocumented Windows parts that break with updates.
- **New popups start off** (Wi-Fi, a Bluetooth device going away): sleep and
  wake would otherwise show them every time.
- **Contributors' PRs are run locally and tried by the owner before merging.**
  A Calculator tab (#77) and Tidy desktop (#52) stay open until users ask:
  the tab row is full enough, and Windows and Search already cover sums.
- **Declined in December 2026:** hover previews on the real desktop (Aero Peek,
  #75), more dock shortcuts and a default tab (#105: they make it messy), a
  Fences-style organiser (#106), Windows 10 (#111), and starting before
  Windows' own startup list (#109: it needs administrator rights). Files in
  `package\` that sign or pack never come from a pull request.
  Also: a password for Notes (#125), a widget ecosystem (#126), dots for apps
  with several windows (#129), a Task View button (#132), moving the island or
  CPU and memory on it (#133), app folders (#134), Windows' own right-click menu
  (#138) and lyrics from NetEase (#141).

## Style

- Comments and texts are short, plain English that says *why*. Test names are
  sentences about behaviour (`a_running_program_can_be_replaced`).
- Work out positions and decisions in pure functions and test those; keep the
  Win32 part thin.
- Errors are handled or logged with `log::debug`; user-facing ones are one
  short sentence without codes.
- Commits: `feat:`, `fix:`, `docs:`, `test:`, `chore:`, `refactor:`, `build:`.
- Some files have CRLF line endings, some LF. Keep what the file has.

## Looking at the result

`painter::shot` draws without a window. `shot::take` and `shot::clear` write
raw BGRA pictures into the folder named in `NP_SHOTS`; `shot::tab` draws a whole
tab, `shot::landscape` and `shot::app_icon` stand in for real pictures. This is
the safest way to check a change, and the README's pictures are made like this.
Never put real content of anybody's PC into pictures, tests or logs.

Draw a changed tab at the usual width and at the narrowest one (`NP_WIDTH=520`,
`layout::OPEN_WIDTH_MIN`), and with long values. A hanging island's contents are
narrower than `expanded_w`: its shoulders take 12 on each side.

When trying things in the running app on somebody's PC:

- Check first that no fullscreen game or call is going on.
- Put back the pointer, the clipboard and `config.toml`. Don't print the
  clipboard, window titles or network names.
- Don't switch the microphone, Wi-Fi, Bluetooth or display mode. Don't close or
  move windows that aren't ours.
- Don't turn the dock on or off for the user, and ask before restarting
  Explorer.

## Pitfalls that cost time before

- Setting a composition property plainly is ignored while a spring still runs on
  it (nearly a second), even after `StopAnimation`. Put things in place with
  `at_once2`/`at_once3` (`render/island.rs`), and set the plain value too: a
  spring started right after starts from the plain value, not the key frame.
  The ignored `live_highlight_*` and `live_shape_*` tests there show a small
  window and read its pixels.
- Bash heredocs here drop a backslash before `,`, `;` and `u` in some scripts:
  write code with backslashes through the editor, not `cat <<EOF` or `python -c`.
- A popup pushed while the island is open, hidden or paused is dropped. One that
  must be seen says so in `PopupKind::can_wait` and is shown afterwards.
- A character outside the basic plane (an emoji) comes as two `WM_CHAR`s;
  `app.rs` joins them.
- Explorer moves dragged files itself and then reports that nothing was done. It
  moves to another drive only when the preferred drop effect says so
  (`clipboard/dragout.rs`).
- Names in a program's version resource may come with a wrong length; they end at
  the first zero (`first_string` in `taskmgr/sys.rs`).
- `WM_CLOSE` to the app's windows is not "quit". `WM_APP_QUIT` is.
- A running exe can be renamed but not deleted. Updating relies on that;
  `pixelperch.old` is removed at the next start.
- The text painter centres vertically in its rectangle. Give text only the
  height of the lines it needs.
- Text on a composition surface must sit at whole pixels, or it shakes from one
  redraw to the next (`place` in `painter.rs`).
- Windows' "Transparency effects" may be off. Then there is no blur, and a
  denser tint is used (`render::glass_tint`).
- `SHGetFileInfo`-style icon bitmaps may have plain instead of premultiplied
  alpha; `render/image.rs` fixes that.
- In PowerShell 5.1, `$null` for a string parameter of a P/Invoke becomes "".
  Use `[NullString]::Value`.
- `Remove-Item -DeleteKey` works only with a literal `Cert:\` path, not through
  the pipeline.
- **Windows answers late in Quick Controls.** It says yes to a radio before it
  has switched it, needs seconds for the Bluetooth list right after, and lets the
  first Wi-Fi list wait until the user answered its question about location. So
  lists are read on threads of their own, a switch is waited for (`until`), and
  the panel skips states from before its last click (`is_old`).

## Finding files and Focus

`search/names.rs` reads the names on all fixed drives itself (over a million in
2 to 8 seconds), because Windows' index leaves out many folders. It reads again
each time Search opens, keeps the list in `data\files.idx`, and lets go of the
memory 30 seconds after Search closes. While it reads, Windows' index
(`search/index.rs`) helps out. Left out: `CLOSED` and `is_closed`.

`focus.rs` switches Windows' Do not disturb through an undocumented COM object.
Windows loses the second of two fast switches, after saying yes to it: `set`
waits and looks again. Out of process, so never on the UI thread.

## Calendars by link

`calendar/ics.rs` reads iCalendar files. Repeats are worked out in
`calendar/repeat.rs`, and time zones come from Windows' own ICU
(`calendar/zone.rs`), Outlook's Windows names too. The `rrule` and `chrono-tz`
crates did this until 1.2.10 and made the program 40% bigger; they are now in
`[dev-dependencies]` only, where the tests compare our answers with theirs.
Don't bring them back into the program. Rules with BYWEEKNO or BYHOUR, or more
often than daily, are not worked out: such an event is shown once.
A title is kept to 200 characters (`TITLE_MOST`) and drawn on up to about four
lines (`Row::fit` in `calendar/panel.rs`). `calendar/feeds.rs`
keeps the links sealed with DPAPI in `data\calendars.json`, fetches every 30
minutes on its own thread and holds the events in memory only. The secret link
is never logged or shown. Settings' page is `settings/calendars.rs`.

## Where it stands

The owner's list of features is complete as of 1.1.3. They asked for no further
suggestions: fix what is reported, and build something new only when asked.
Since then, work follows GitHub issues: each fix is its own commit naming the
issue, the issue is closed with "coming in the next update", and releases
gather several days of fixes.

Latest release: 1.3.0 (2026-12-16), the most stable one so far, and about 2.9 MB
instead of 5.2. New in it, and where it is:

- **Opacity** (`[island] opacity`, 20 to 100): `Theme::with_opacity`. One the
  user chose skips the minimum `render::glass_tint` keeps when there is no blur.
- **Windows accent colour** (`[general] windows_accent`): for themes without an
  accent of their own; it follows when Windows' changes.
- **Hidden closed island** (`[island] idle = "hidden"`).
- **Drive cards** (`widgets/drives.rs`) open the drive in File Explorer.
- **Smooth wheel and a thin scrollbar** in the island's lists.
- **Tray icons on every screen** (`[taskbar] tray = "all"`), Jump Lists, and
  previews through Windows' own handlers: see "The dock" above.
- The island follows the pointer to another screen while a fullscreen app hides
  it, and screens whose brightness can't be set are remembered, not asked again
  at every start.

Updates come about once a week. Open issues and pull requests are looked at
every 7 days. A pull request does one thing and names its issue (`Fixes #123`).

The setup and the portable copy on GitHub stay free. The Microsoft Store's copy
is changing to a one-time 1.99 USD: the same app with the same features, so
never build anything for only one of them.

The wiki is a git repository of its own (`PixelPerch.wiki.git`, branch
`master`); when the README or a decision changes, so does it.

## Not proven yet

- An update of the Store's copy through the Store.
- Two screens with different scales have only been tested as logic.
- Converting while the user's own Office is open, and icons of administrator
  programs that identify themselves only by GUID.
- Windows on ARM: the x64 build should run emulated; nobody has tried.
