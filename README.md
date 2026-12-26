<p align="center">
  <img src="docs/logo.png" width="112" alt="RustTM logo">
</p>

<h1 align="center">RustTM: Rust Task Manager for Windows</h1>

<p align="center">
  <b>A fast Task Manager replacement for Windows 10 and 11, with a glass dock, its own Start menu and a Dynamic Island.</b><br>
  Written entirely in Rust. One installer, no telemetry, no account, no ads.
</p>

<p align="center">
  <a href="https://github.com/SoOrdinary-pwnd/RustTM/releases/latest"><b>⬇ Download RustTM-Setup.exe</b></a>
  &nbsp;·&nbsp; <a href="https://soordinary-pwnd.github.io/RustTM/">Website</a>
  &nbsp;·&nbsp; <a href="#features">Features</a>
  &nbsp;·&nbsp; <a href="#install">Install</a>
  &nbsp;·&nbsp; <a href="#privacy">Privacy</a>
  &nbsp;·&nbsp; <a href="#build-from-source">Build</a>
</p>

![The dock and RustTM's Start menu](docs/screenshots/desktop.png)

<p align="center"><i>The dock and the Start menu are off until you turn them on. RustTM works on its own as a task manager.</i></p>

## A look around

![Processes](docs/screenshots/processes.png)

| Performance | Settings, 15 themes |
|---|---|
| ![Performance](docs/screenshots/performance.png) | ![Settings](docs/screenshots/settings.png) |

**The dock**, with a right-click menu open

![The dock](docs/screenshots/dock.png)

**Dynamic Island**: home, tasks, calendar and controls

<p align="center"><img src="docs/screenshots/dynamic-island.png" width="760" alt="Four tabs of the Dynamic Island"></p>

## Features

### Task manager

- **Processes** by app, as a list or as a tree, with CPU, memory, disk, GPU and graphics memory for each
- End task, end a whole tree, suspend and resume, efficiency mode, priority, affinity, open file location
- **Performance**: every CPU core, memory, disks, network and GPU (with temperature, power, clock and fan on NVIDIA), plus 7 days of usage history and the apps that used the most
- **Services** and **startup apps**: start, stop, change how they start, turn off what slows down sign-in (always reversible)
- **Search everything** with Ctrl+K: pages, settings, tools, processes, services, startup apps, hardware. It opens the exact place.
- Can open instead of Windows Task Manager (Ctrl+Shift+Esc), if you want

### Dock

*Off until you turn it on in Settings.*

- Your pinned and running apps on a glass dock in place of the taskbar, on any screen size, with your connection (Ethernet or Wi-Fi), the keyboard language and the battery on laptops
- **Window previews**: point at an app to see its open windows live, and click one to go to it or close it
- Turn the mouse wheel over the quick controls to change the volume
- Press **+** to choose from all your apps, or drag any app, file, folder or web link onto it. The dock only links to files; nothing is moved.
- Right-click an app for its open windows, to run it as administrator, its file location, and to pin, move or close it
- Windows pour out of their icon when they open and back into it when they close (genie animation)
- An up arrow lists the apps running in the background, with a search that forgives typos
- Every part can be removed or added: Start, search, background apps, quick controls, time, date, show desktop
- The Windows taskbar always comes back when the dock is turned off or RustTM closes, even after a crash: a tiny helper watches over it

### Start menu

- Pinned and recent apps, all apps, search, your Windows name and picture, and the power buttons
- **The Windows key opens it.** Win+D, Win+E and all the other combinations work as always, and it opens over full-screen games too. Both can be turned off.

### Dynamic Island

- Now playing with album art and synced lyrics, weather, clock, date, live CPU and GPU
- **Search** (Alt+Space): apps, open windows, Windows settings, files and sums. It forgives typos and learns what you open.
- **Tasks** with an End button, a **calendar** with reminders, **clipboard** history with pins
- **Tools** (screenshot, colour picker, timer, temp cleanup …) and **controls** (volume, volume of each app, output device, brightness, Wi-Fi, Bluetooth, microphone, dark mode, power plan)
- **Wi-Fi panel**: nearby networks with signal, band and security, join with a password, hidden networks, connection details, QR code for your phone, forget, auto-connect and a mobile hotspot switch
- Drag it to any edge; on the left or right side it turns into a slim vertical capsule
- Stays on top of borderless games, and clicks pass straight through to the game
- A separate **mini monitor** shows CPU, GPU, RAM, network speed and ping in any corner
- **FPS** in the island and the mini monitor while you play. Only for games, and nothing is loaded into them: Windows counts the frames itself.

### Gaming Mode

- Raises the game's priority, puts background apps into efficiency mode (or suspends them) and switches the power plan
- Optional overlay with FPS, ping, network speed, CPU, GPU, RAM, VRAM and temperature
- Everything is put back when the game closes

### Tools

- **What's locking this file?** Shows which apps use a file or folder, and closes them. Also in Explorer's right-click menu.
- Temp folder sizes and safe cleanup

### Look and feel

- 15 themes (gradients, glass, Windows 11 Mica, pure black), accent colour, corner roundness and transparency
- The dock, Start menu, island and menus follow the theme
- "Reduce motion" turns the animations off

## Install

1. Download **RustTM-Setup.exe** from [Releases](https://github.com/SoOrdinary-pwnd/RustTM/releases/latest).
2. Run it and press **Install**.

The installer lets you choose:

| Option | Default |
|---|---|
| Open RustTM when Windows starts (minimized, never steals focus) | on |
| Show the Dynamic Island when Windows starts | on |
| Always open with administrator permission | on |
| Desktop shortcut | on |
| RustTM in the desktop right-click menu | on |
| Explorer "What's locking this?" | on |
| Replace Task Manager (Ctrl+Shift+Esc and the taskbar) | off |

RustTM installs for your user account (`%LOCALAPPDATA%\Programs\RustTM`).

**"Windows protected your PC"?** The installer isn't signed with a paid code-signing certificate, so SmartScreen warns the first time it is run. Click **More info → Run anyway**.

**Administrator permission:** Windows asks once during setup, for the options that need it ("Always open with administrator permission" and "Replace Task Manager"). After that RustTM opens without a prompt.

## Updates

**Automatic updates are off, and only you can turn them on:** Settings → System → Updates → *Update RustTM automatically*.

- Turned on, RustTM looks at this repository's [latest release](https://github.com/SoOrdinary-pwnd/RustTM/releases/latest) once a day, downloads a newer `RustTM-Setup.exe` and installs it the next time you open RustTM. A download is only used when its size and SHA-256 match what GitHub lists for it.
- Turned off, RustTM never contacts GitHub by itself. **Check now** looks once.
- Or download the newest installer and run it. Your settings are kept.

## Uninstall

In RustTM: **Settings → System → Reset & delete → Delete everything…**. A window lists what goes away and asks you to confirm; tick the box there to keep your settings.

Or in Windows: **Settings → Apps → Installed apps → RustTM → Uninstall** (or run the installer again and choose **Uninstall…**).

It removes the app, shortcuts, menu entries, startup entries, the administrator and sign-in tasks, the Task Manager replacement and, if you choose, your settings.

## Privacy

RustTM collects nothing about you. These are its only internet requests, and all of them can be turned off:

| What | Where | When |
|---|---|---|
| Lyrics | [lrclib.net](https://lrclib.net) | A song plays and lyrics are on |
| Weather | [open-meteo.com](https://open-meteo.com) | Weather is on |
| Your approximate city | ipapi.co, ipwho.is | Weather is on and you haven't typed a city |
| Ping | 1.1.1.1 (Cloudflare) | The mini monitor or the gaming overlay is on screen and shows it |
| Updates | github.com | You turned automatic updates on, or press **Check now** |

Settings and usage history stay on your PC in `%APPDATA%\RustTM`.

The island's search never sends what you type anywhere, unless you pick "Search the web". It remembers what you opened (`search-history.json`) to rank it higher next time. Reminders are stored in `reminders.json`. Clipboard history is kept in memory only; text you pin is stored encrypted for your Windows account, and items password managers mark as private are never recorded.

The Wi-Fi panel only talks to Windows: network names and passwords stay on this PC, and RustTM never stores them. Windows lists nearby networks only to apps that may use the location, so it may ask you to allow that; RustTM never reads the location itself.

## Notes

- **Games:** the island and mini monitor can't appear over games running in *exclusive* fullscreen (nothing outside the game can). Use borderless / windowed fullscreen, which most modern games use by default.
- **Always open as administrator** works through a Windows Task Scheduler task ("RustTM (Administrator)") that runs the copy in `C:\Program Files\RustTM`, which only administrators can change. The Dynamic Island always runs as a normal user.

## Build from source

Requirements: Windows 10/11, [Rust](https://rustup.rs) 1.95 or newer, and Visual Studio (or Build Tools) with **Desktop development with C++**.

Double-click **`build.bat`**. It produces:
- `dist\RustTM-Setup.exe`, the installer
- `target\release\rusttm.exe`, the app on its own (runs without installing)

Optional: with the **Windows 11 SDK** installed, build.bat also builds the Windows 11 first-level right-click menu entry. It signs it with a certificate it creates on your PC (`target\signing\`, never committed).

### Tests

```
cargo test --bin rusttm
cargo test --bin rusttm selftest -- --ignored --test-threads=1 --nocapture
```

The second line does the real thing on your PC, with throwaway files and processes: file locations, locked files, process actions, power plans, startup entries, temp cleanup, graphics memory, and a download of the latest release to check the updater.

## Project layout

```
src/
  main.rs         entry point
  collector.rs    background sampling thread
  gaming.rs       Gaming Mode
  settings.rs     settings.toml
  setup.rs        install / uninstall steps used by the installer
  selftest.rs     tests that do the real thing on a PC
  companion/      dock, Start menu, Dynamic Island, mini monitor, menus and tray icon
  sys/            Windows-specific code (processes, services, startup, updates, Windows key, ...)
  ui/             the app's pages
installer/        RustTM-Setup.exe
shellext/         Windows 11 right-click menu (IExplorerCommand)
packaging/        menu package manifest and signing script
scripts/          clean-uninstall (removes every trace of RustTM)
```

Built with [egui](https://github.com/emilk/egui), [sysinfo](https://github.com/GuillaumeGomez/sysinfo) and Microsoft's [windows](https://github.com/microsoft/windows-rs) crate. Check dependencies anytime with `cargo audit`.

## License

[MIT](LICENSE)
