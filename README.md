# RustTM

A fast Windows task manager written entirely in Rust (egui), inspired by HyperTask.
No telemetry. The only network use is the Dynamic Island's lyrics (lrclib.net) and weather (open-meteo.com; IP location via ipapi.co / ipwho.is only when no city is set). The installer works offline.

## Build

Double-click **`build.bat`**. It builds everything and opens the `dist` folder:

- **`dist\RustTM-Setup.exe`** — the one-file installer to keep or send to friends.
- `target\release\rusttm.exe` — the app on its own (runs from anywhere, no install needed).

Requirements: Rust 1.95+ and Visual Studio with the "Desktop development with C++" workload and the Windows 11 SDK
(the SDK's `makeappx.exe` / `signtool.exe` build the Windows 11 right-click menu package; without them build.bat
still makes the installer, just without that package). Developers can still use `cargo run --release`.

## Install (you and your friends)

Run **RustTM-Setup.exe** and press **Install**. No administrator rights are needed: RustTM is installed for the
current user to `%LOCALAPPDATA%\Programs\RustTM`. **Options…** lets you choose:

| Option | Default |
|---|---|
| Start RustTM when Windows starts — minimized to the taskbar, never steals the focus (`rusttm.exe --minimized`) | on |
| Dynamic Island & background helper (tray icon) | on |
| Desktop shortcut | on |
| Start menu shortcut (so you can search and pin RustTM) | always |
| RustTM in the desktop right-click menu (classic entry, under “Show more options”) | on |
| RustTM in the **Windows 11** right-click menu (first level, with its logo) — asks for admin once, see below | on |
| Explorer “What's locking this?” on files and folders | on |
| Replace Task Manager (Ctrl+Shift+Esc, taskbar → Task Manager) — needs admin | off |

Running Setup again updates RustTM in place (it closes RustTM and the Dynamic Island first and keeps your
choices). Uninstall from **Settings → Apps → Installed apps → RustTM** (or `rusttm.exe --uninstall`): it removes
the app, shortcuts, menu entries, start-with-Windows, the Task Manager replacement and the certificate, and
optionally your settings.

**“Windows protected your PC”**: Setup isn't signed with a paid code-signing certificate, so Microsoft SmartScreen
warns the first time someone runs it after downloading it. Click **More info → Run anyway**. (Only a commercial
certificate with download reputation makes that go away.) Some antivirus tools are also wary of new unsigned
programs; that's expected for a home-made app.

### The Windows 11 right-click menu

Windows 11's first-level menu only shows extensions of *packaged* apps. RustTM ships a tiny “sparse” package,
`RustTM.ContextMenu` (just a manifest and logos), whose code stays in RustTM's folder: `rusttm_shellext.dll`
(an `IExplorerCommand` COM server, loaded by Windows in a separate dllhost.exe, never inside Explorer) starts
`rusttm.exe`. Desktop / folder background → **RustTM** › Open RustTM, Performance, Mini monitor, Dynamic Island;
a file or folder → **What's locking this? (RustTM)**.

Windows only loads signed packages from a publisher it trusts. build.bat creates a code-signing certificate
`CN=RustTM` once (kept in `target\signing\RustTM.pfx` — that's the private key: keep it, never share or commit it)
and signs the package with it. Setup adds the public certificate to the PC's **Trusted People** store (that's the
one admin prompt), then registers the package for the user. Uninstalling removes both. You can also
register / unregister it in RustTM → Tools → Windows integration.

## Features

**Processes** — By type (Apps / Background / Windows, grouped by name), List and Tree views.
Columns: Name, PID, Status, CPU, Memory, Disk, GPU, GPU memory, with heat shading (pale yellow → red) and totals in the header.
Search by name, window title or PID. Click headers to sort.
Actions (toolbar, right-click, Delete key): End task, End group, End process tree (with confirmation), Suspend / Resume,
Efficiency mode (EcoQoS), Set priority, Open file location, Copy path, Search online, Properties, Start Gaming Mode.
Critical system processes and RustTM itself are protected.

**Performance** — CPU (total + every logical core), Memory, each disk, each network adapter, GPU (load, VRAM,
and on NVIDIA: temperature, power, clock, fan). 60-second charts with hardware details beside them.

**Services** — Name, PID, Description, Status, Startup type, Group. Start / Stop / Restart / Open Services / Search online.

**Startup apps** — Registry Run keys + Startup folders. Enable / disable exactly like Task Manager does (reversible).

**Gaming Mode** — Pick a running game (or let it auto-start when a game from your list is focused):
- game → High priority
- background apps from your list → efficiency mode, optional list to suspend completely
- High performance power plan
- always-on-top overlay with CPU / RAM / GPU / VRAM / GPU temperature
Everything is restored when you stop it, when the game closes, or when RustTM exits.

**Other** — Window never freezes (data is collected on a background thread), status bar shows collection time and warns
if data is more than 3 s old, single instance, System / Light / Dark / Black themes with the Windows accent color,
adjustable update speed, start with Windows, restart as administrator.

Settings: `%APPDATA%\RustTM\settings.toml`

## v0.2 additions

- Apps detected like Task Manager (no hidden/overlay windows); each app is one row with an arrow that expands its process tree
- Real program icons and names, smooth gliding charts, stable sorting (no row jumping), F6 pause, Ctrl+F search, quick filters, affinity
- RGB rainbow flow for heavy processes and for CPU / Memory / GPU / Disk at 95%+
- 7-day usage history with top apps (Performance → Usage history), stored in `%APPDATA%\RustTM\history`
- Services: sortable, filters, startup type, details · Startup apps: publishers, icons, logon tasks
- Overload alert when CPU ≥ 90% / memory ≥ 95% for 10 s
- Gaming Mode: auto-detect (popular games / fullscreen), Ctrl+Shift+G hotkey, configurable click-through overlay, Ultimate/High performance plan, crash-safe restore
- 15 modern themes (gradients, glass, Windows 11 Mica, Pure Black), accent, roundness, transparency, UI scale, compact layout
- Settings → Task Manager replacement: opens RustTM from Ctrl+Shift+Esc, taskbar and Ctrl+Alt+Del (installs a copy to Program Files; fully reversible)

## v0.3 additions

- **Background companion** (`rusttm.exe --background`, tray icon): Dynamic Island (top-centre: Spotify song, album art, synced lyrics, weather, time, CPU/GPU, Open RustTM / Open Claude) and a draggable mini monitor. Drawn on the CPU into layered windows: zero GPU, small RAM. Closing the main window frees its memory.
- **Tools page**: file/folder unlocker (what's locking this + close/end/retry as admin), temp folder sizes + safe cleanup, Windows integration (desktop right-click entry, classic menu switch, Explorer "What's locking this?", Start menu shortcut + jump list).
- Lighter main window (OpenGL renderer, no emoji font, lazy history), no idle repainting, Windows 11 fonts / icons / sliders, tooltips on every option.
- Exe has the RustTM logo + version info (build.rs).

## v0.4 additions

- One-file installer (`RustTM-Setup.exe`), start minimized with Windows, uninstall from Settings → Apps
- RustTM in the Windows 11 right-click menu (sparse package + `IExplorerCommand`), desktop shortcut
- The taskbar button / Alt+Tab always use RustTM's icon (from the exe's icon resource, at the exact sizes Windows wants)

## Code layout

```
src/
  main.rs           entry point, single instance, window
  setup.rs          --setup / --setup-admin / --uninstall (used by the installer), --minimized
  collector.rs      background sampling thread → immutable snapshots
  model.rs          snapshot data types
  gaming.rs         Gaming Mode logic (apply + restore)
  settings.rs       settings.toml
  sys/              Windows-specific code
    proc_ops.rs     end / suspend / priority / efficiency mode
    services.rs     service list + control
    startup.rs      startup entries
    nvidia.rs       NVML sensors (optional)
    power.rs        power plan switching
    instance.rs     single instance
    winutil.rs      windows, elevation, shell helpers
  ui/               egui pages (processes, performance, services, startup, gaming, settings)
installer/          RustTM-Setup.exe (egui, embeds rusttm.exe + the menu package)
shellext/           rusttm_shellext.dll — Windows 11 right-click menu (IExplorerCommand)
packaging/          AppxManifest.xml, rusttm-pack (package layout), build-package.ps1 (makeappx + signtool)
build_icon.rs       the RustTM logo / icon, shared by all build scripts
```

## Dependencies

eframe/egui (GUI), sysinfo (process/CPU/memory/disk/network/GPU data), windows (official Microsoft Win32 bindings),
nvml-wrapper (NVIDIA sensors), winreg (registry), serde + toml (settings). Exact versions are pinned in `Cargo.lock`.
Check them anytime with `cargo install cargo-audit && cargo audit`.

## License

MIT
