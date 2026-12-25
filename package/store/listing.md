# What to fill in at the Microsoft Store

In Partner Center, on PixelPerch's page, click **Start submission**. The page
names are the ones there. Copy the texts as they are.

## Pricing and availability

Leave everything as it is. **Base price**: 1.99 USD, paid once.

## Properties

- **Category**: Personalization. No subcategory is needed.
- **Second category**: Productivity
- **Personal information**: Yes
- **Privacy policy**: https://github.com/Rover1218/PixelPerch/blob/main/PRIVACY.md
- **Website**: https://github.com/Rover1218/PixelPerch
- **Support contact**: https://github.com/Rover1218/PixelPerch/issues
- **Product declarations**: untick "Windows can include this product's data in
  automatic backups to OneDrive". The clipboard history belongs on the PC only.
  Leave the others as they are.

## Age ratings

It is an app, not a game. Answer truthfully; these are the facts:

- no violence, sex, drugs, gambling or bad language
- no chat or sharing between users, no purchases
- it doesn't find out or share where the user is: the weather is for a place
  they type. Windows only asks about location because it counts the list of
  Wi-Fi networks as that
- it shows pictures from the internet (wallpapers) and opens websites in the
  user's browser, but isn't a browser

## Packages

Upload `dist\PixelPerch-Store-<version>.msix`. Device family: only Windows 10/11
Desktop (Microsoft's name for it). `MinVersion` in `AppxManifest.xml` says from
which Windows on: since 1.4.0 that is Windows 10, version 2004 (build 19041), the
oldest one the app runs on. Up to 1.3.0 it was Windows 11.

The package is x64 only. Windows 11 on ARM can run it by emulation; the program
made for ARM is on GitHub.

## Store listing: English (United States)

### Description

```text
PixelPerch puts a small pill at the top of your screen. Point at it, and it opens into an island with the things you use all day. Move away, and it is small again.

WHAT IS IN THE ISLAND
• Music: whatever plays on your PC, with a seek bar, volume and, if you like, synced lyrics, on the closed island too
• Search: apps, settings, Windows' own tools and files, with Alt+Space
• Calendar and reminders: write "call mum 6pm" and the island tells you then
• Clipboard history: paste, pin, search or drag out what you copied
• Quick Controls: volume, brightness, Wi-Fi, Bluetooth and more
• File shelf: drop files on the island, go to another folder, and drag them out again
• Tools: screenshots, and pictures, sound, video and documents into other formats
• Widgets: weather, your drives and a timer
• Wallpapers: pick one, or get a new one every day
• Notes, screen time, notifications, a small task manager, and links to AI assistants

Every tab can be switched off. Volume, brightness, Caps Lock and new notifications show in the island for a moment.

A DOCK, IF YOU WANT ONE
PixelPerch also has a glass dock that you can use in place of the Windows taskbar. It is off until you switch it on in Settings, Taskbar. While it is on, the Windows taskbar is hidden; switch the dock off and it is back.

PREVIEW FILES
Select a file in File Explorer and press Space to look at it.

PRIVATE
No account, no ads, no tracking. Your clipboard, notes and screen time stay on your PC, and their text is encrypted for your Windows account. Notifications are only shown, never saved; switch the tab off and they aren't read. The code is open for everyone to read.

GOOD TO KNOW
• For Windows 11, and Windows 10 version 2004 or later
• Windows 10 draws no blur, so the glass is a see-through tint there
• Converting documents needs Microsoft Office or LibreOffice on the PC; pictures, sound and video need nothing
• Weather, wallpapers and lyrics need the internet
• PixelPerch isn't made by or connected with Microsoft
```

### Short description

```text
A small pill at the top of your screen that opens into music, search, reminders, clipboard history, quick controls and more. With an optional glass dock. No account, no ads, no tracking.
```

### What's new in this version

The newest version's text; at most 1,500 characters.

```text
New
• Now for Windows 10 too (version 2004 or later)
• Lyrics on the closed island, line by line
• Switch between players when several apps have music or video
• Open the island with a click or a key, or by pointing at it as before
• A bigger closed clock, with the weekday, the date or only the time
• Keep the island on your other screen, or its clock over fullscreen apps
• Search finds Windows tools such as Device Manager, opens a pasted path and brings open apps forward
• A dock button for each browser profile, and docks that show only their own screen's apps
• A hidden dock slides out when an app needs you
• Mute one app in Quick Controls
• Press Space on a folder to see what is in it
• Export and restore your settings, notes, tasks and reminders
• A tile for the NPU in Task Manager
• Gliding lists, and Hebrew

Fixed
• No window stays on top after Show desktop or Win+D
• An app opened from the dock stays in front of a fullscreen game
• Programs run as administrator show on the dock and open again
• Minimised windows come back from their preview
• Spotify from its website is offered in the Music tab
• Notification popups show the message
• Brightness works on a second monitor
• Calendars are tried again sooner, and the weather asks which place you mean
• PixelPerch starts again by itself after a graphics driver restart

Smaller and lighter: it gives memory back soon after the island closes.
```

### Product features (one per box)

```text
Music controls with seek bar and optional lyrics
Search for apps, settings and files
Calendar with reminders in plain words
Clipboard history with pins and search
Quick Controls for sound, brightness, Wi-Fi and Bluetooth
File shelf to carry files between folders
Screenshots and file conversion
Weather, drives and timer
Screen time that stays on your PC
Optional glass dock
File preview with the Space key
```

### Screenshots (Desktop)

All eight from `dist\store-pictures`, in order. Captions:

1. `Music in the island, and the optional dock below`
2. `Search, and what you opened last`
3. `Quick Controls`
4. `Calendar and reminders`
5. `Clipboard history`
6. `Weather, drives and a timer`
7. `Screenshots and converting files`
8. `Screen time`

Logos and trailers: leave them empty. The Store takes the logo from the package.

### Search terms (one per box)

```text
island
notch
dock
taskbar
clipboard history
music widget
quick search
```

### Copyright

```text
© 2026 Rover1218. MIT licence.
```

## Submission options

### Notes for certification

```text
No account or sign-in is needed.

Starting: after launch there is a small pill at the top centre of the screen, and an icon in the notification area. Point at the pill to open the island. Right-click the icon for Settings and Quit.

Notifications: the Notifications tab shows the ones Windows holds. Windows may ask for access. If it is refused, everything else still works. Switching the tab off in Settings, Tabs, ends the reading.

Dock: OFF by default. To test it, open Settings, Taskbar, and switch it on. The Windows taskbar is hidden while the dock is on. To get it back, switch the dock off there, or right-click the icon in the notification area, or quit or uninstall the app. A small helper process of the app also brings the taskbar back if the app ends unexpectedly. No Windows files are changed.

Quick Controls: each tile changes the Windows switch of the same name, only when the user clicks it, and the same way back with the next click. The first time the Wi-Fi list is opened, Windows may ask for access to location, because it counts the names of nearby networks as that. The app only shows the list; it never works out, saves or sends a location from it. The weather is for a place the user types. If access is refused, everything else still works.

Starting with Windows: uses the startupTask in the manifest. It can be switched off in the app's Settings, General, and in Windows Settings, Apps, Startup.

Files: everything is kept in the package's own local folder and goes away with the app. Updates come only from the Store.

Keyboard: Alt+Space opens search, Ctrl+Print Screen takes a screenshot; both can be changed or switched off in Settings. Space on a selected file in File Explorer shows a preview.
```

### Restricted capabilities: runFullTrust

```text
PixelPerch is a Win32 desktop app written in Rust and packaged as MSIX, so it needs full trust to run at all. It uses it to draw an always-on-top window at the top of the screen, for global hotkeys, the clipboard history, starting the user's apps from search, volume and brightness, converting files the user picks, and the optional dock with live window previews. It never asks for administrator rights.
```

## Afterwards

Click **Submit for certification**. Microsoft answers by mail, as a rule within a
few days. If they object to the dock, the island can go in without
it. If they object to a tile in Quick Controls, that one can open Windows'
Settings instead.
