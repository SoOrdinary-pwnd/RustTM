<p align="center">
  <img src="docs/logo.png" width="112" alt="RustTM logo">
</p>

<h1 align="center">RustTM</h1>

<p align="center">
  A fast, lightweight task manager for Windows 10 and 11, written entirely in Rust.<br>
  It can replace Windows Task Manager, and comes with a Dynamic Island, Gaming Mode and a one-click installer.
</p>

<p align="center">
  <a href="https://github.com/SoOrdinary-pwnd/RustTM/releases/latest"><b>⬇ Download the latest RustTM-Setup.exe</b></a>
</p>

<p align="center">No telemetry, no account, no ads.</p>

![Processes](docs/screenshots/processes.png)

| Performance | Settings and themes |
|---|---|
| ![Performance](docs/screenshots/performance.png) | ![Settings](docs/screenshots/settings.png) |

| Dynamic Island | Mini monitor |
|---|---|
| ![Dynamic Island](docs/screenshots/dynamic-island.png) | ![Mini monitor](docs/screenshots/mini-monitor.png) |

## Features

**Processes**
- Apps / Background / Windows groups, list and tree views; each app expands into its processes
- CPU, memory, disk, GPU and GPU memory per process, with heat shading and live totals
- End task, end process tree, suspend / resume, efficiency mode, priority, affinity, open file location
- Real program icons and names, stable sorting, search by name, window title or PID

**Performance**
- CPU (every core), memory, disks, network adapters and GPU (temperature, power, clocks and fan on NVIDIA)
- Smooth live charts and a 7-day usage history with the apps that used the most

**Services and startup apps**
- Start, stop and restart services; change startup types
- Enable / disable startup apps exactly like Task Manager (reversible)

**Gaming Mode**
- Raises the game's priority, puts background apps into efficiency mode (or suspends them), switches to a high-performance power plan
- Optional in-game overlay with CPU / GPU / RAM / VRAM / temperature
- Everything is restored when the game closes

**Search everything** (Ctrl+K)
- Pages, settings, tools, processes, services, startup apps and hardware; opens the exact place

**Dock** (off until you turn it on)
- A glass dock with your pinned and running apps in place of the Windows taskbar. Fits any screen, shows the battery on laptops.
- Every part can be removed or added: Start, search, background apps, quick controls, time, date, show desktop. Icon size, magnifying and auto-hide too. Right-click an app to pin, move or close it.
- Its own Start menu: pinned and recent apps, all apps, search, your Windows name and picture, and the power buttons. (The Windows key still opens Windows' Start menu.)
- The up arrow lists the apps running in the background, with the island's typo-tolerant search. Click one to open it, or end it.
- Drag any app, file, folder or web link onto the dock to keep it there, or press the plus to choose from all your apps. The dock only links to files: nothing is moved.
- Windows pour out of their icon when they open, and back into it when you minimise or close them (genie animation).
- The Windows taskbar always comes back when the dock is turned off, RustTM closes or even crashes: a tiny helper process watches over it.

**Dynamic Island**
- Now playing (Spotify and other media apps) with album art and synced lyrics, weather, clock and live CPU / GPU
- Your own app shortcuts (the **+** tile adds any app), and a power menu
- **Search** (Alt+Space): apps, open windows, Windows settings, files and sums; forgives typos and learns what you open
- **Tasks**: live CPU / GPU / RAM and every app, with an End button
- **Calendar** with reminders and notes; Windows notifies you when one is due
- **Clipboard** history with pins, **Tools** (screenshot, colour picker, timer, temp cleanup ...) and **Controls** (volume, output device, brightness, Wi-Fi, Bluetooth, microphone, dark mode, power plan)
- Follows RustTM's theme; drag it to any edge (vertical when docked to a side)
- Stays on top of borderless and fullscreen games; while you play, clicks pass straight through to the game
- A separate mini monitor ("Resources") can sit in any corner

**Tools**
- "What's locking this file?" with close / end / retry as administrator
- Temp folder sizes and safe cleanup

**Look and feel**
- 15 themes (gradients, glass, Windows 11 Mica, Pure Black), accent colour, roundness, transparency, UI scale
- Smooth colour transitions; "Reduce motion" option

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

RustTM installs for your user account (`%LOCALAPPDATA%\Programs\RustTM`). Running the installer again updates it and keeps your settings.

**"Windows protected your PC"?** The installer isn't signed with a paid code-signing certificate, so SmartScreen warns the first time it is run. Click **More info → Run anyway**.

**Administrator permission:** Windows asks once during setup, for the options that need it ("Always open with administrator permission" and "Replace Task Manager"). After that RustTM opens without a prompt.

## Uninstall

**Settings → Apps → Installed apps → RustTM → Uninstall** (or run the installer again and choose **Uninstall…**).
It removes the app, shortcuts, menu entries, startup entries, the administrator task, the Task Manager replacement and, if you choose, your settings.

## Privacy

RustTM collects nothing about you. The only internet requests come from the Dynamic Island:
- lyrics from [lrclib.net](https://lrclib.net)
- weather from [open-meteo.com](https://open-meteo.com)
- your approximate city from ipapi.co / ipwho.is, only if you haven't typed a city

Settings and usage history stay on your PC in `%APPDATA%\RustTM`.

The island's search never sends what you type anywhere, unless you pick "Search the web". It remembers what you opened (`search-history.json`) to rank it higher next time. Reminders are stored in `reminders.json`. Clipboard history is kept in memory only; text you pin is stored encrypted for your Windows account, and items password managers mark as private are never recorded.

## Notes

- **Games:** the island and mini monitor can't appear over games running in *exclusive* fullscreen (nothing outside the game can). Use borderless / windowed fullscreen, which most modern games use by default.
- **Always open as administrator** works through a Windows Task Scheduler task ("RustTM (Administrator)") that runs the copy in `C:\Program Files\RustTM`, which only administrators can change. The Dynamic Island always runs as a normal user.

## Build from source

Requirements: Windows 10/11, [Rust](https://rustup.rs) 1.95 or newer, and Visual Studio (or Build Tools) with **Desktop development with C++**.

Double-click **`build.bat`**. It produces:
- `dist\RustTM-Setup.exe`, the installer
- `target\release\rusttm.exe`, the app on its own (runs without installing)

Optional: with the **Windows 11 SDK** installed, build.bat also builds the Windows 11 first-level right-click menu entry. It signs it with a certificate it creates on your PC (`target\signing\`, never committed).

## Project layout

```
src/
  main.rs         entry point
  collector.rs    background sampling thread
  gaming.rs       Gaming Mode
  settings.rs     settings.toml
  setup.rs        install / uninstall steps used by the installer
  companion/      Dynamic Island, mini monitor and tray icon (CPU-drawn, no GPU use)
  sys/            Windows-specific code (processes, services, startup, elevation, ...)
  ui/             the app's pages
installer/        RustTM-Setup.exe
shellext/         Windows 11 right-click menu (IExplorerCommand)
packaging/        menu package manifest and signing script
scripts/          clean-uninstall (removes every trace of RustTM)
```

Built with [egui](https://github.com/emilk/egui), [sysinfo](https://github.com/GuillaumeGomez/sysinfo) and Microsoft's [windows](https://github.com/microsoft/windows-rs) crate. Check dependencies anytime with `cargo audit`.

## License

[MIT](LICENSE)
