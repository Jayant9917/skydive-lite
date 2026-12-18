# Mac Style — Notch, Dock & Neo

Mac Style is a native Windows desktop companion written in Rust. It combines an interactive top notch, an optional app dock and GPU-accelerated window animations, and the Neo voice assistant.

- **Notch** — pointer-following eyes, hover expansion, media controls, focus timer, volume indicator, clock, and battery status.
- **Dock** — app launcher with pinning, hover magnification, desktop and packaged app icons, Windows system shortcuts and optional taskbar replacement.
- **Genie Effect** — GPU-accelerated window minimize and restore animations.
- **Neo** — voice commands, local app actions, model-assisted desktop automation, reply widgets, and optional offline Piper speech.
- **Control Panel** — a dedicated native settings window for managing Neo, providers, voice settings, startup preferences and session diagnostics.

![Mac Style Notch and Dock](assets/img.png)

The Neo development branch includes the features described here. See [README-NEO.md](README-NEO.md) for the voice pipeline, API keys, Piper installation, controls, diagnostics and current limitations.

## Build and run (Windows 10 / 11, 64-bit)

Install:

- [Rust](https://rust-lang.org/tools/install/) using the Windows MSVC toolchain.
- [Visual Studio Build Tools](https://visualstudio.microsoft.com/downloads/#build-tools-for-visual-studio) with the **Desktop development with C++** workload, MSVC x64/x86 tools and a Windows SDK.

Open PowerShell in the directory containing `Cargo.toml`. In the enclosing workspace, that is the `skydive-lite` folder.

```powershell
cargo --version
cargo test --locked
cargo run --locked -- --notch-only --control-panel
```

This starts the notch and the Control Panel while keeping the normal Windows taskbar available. To run the desktop companion with its configured startup preferences:

```powershell
cargo run --locked
```

| Startup option | Behaviour |
|---|---|
| `--notch-only` | Starts the notch and Neo without initializing the dock. |
| `--control-panel` | Opens the settings window when the application starts. |
| **Start with notch and Neo only** in Overview | Persists notch-only mode for future launches. |

For an optimized standalone executable:

```powershell
cargo build --release --locked
.\target\release\mac-style.exe --notch-only --control-panel
```

The native desktop features use Windows APIs and require no cloud key. Neo currently needs a configured Groq or OpenRouter key to activate. Optional spoken replies use a separate local Piper installation. The upstream [Mac Style releases](https://github.com/Raj-nandan/mac-style/releases) may represent older versions of the project. Build this branch to use its current Neo and Control Panel features.

## Control Panel

Right-click the Mac Style icon in the Windows notification area and select **Control Panel**.

| Section | Available settings |
|---|---|
| Overview | Desktop mode, Neo activity, provider and Piper status, Ctrl+Space registration, session HTTP/token counts, and notch-only startup preference. |
| AI Configuration | Groq/OpenRouter selection, text and vision model IDs, automatic failover, protected API key entry, and connection testing. |
| Voice & Neo | Whisper model, speech language, VAD end silence, maximum agent turns, Piper reply toggle, experimental spoken Stop, and destructive-action confirmation. |

Click **Apply settings** to save the form. Use **Save key** separately for provider credentials. Supported settings apply to the running core; startup mode applies at the next launch. Active agent tasks continue with their original configuration. Closing the Control Panel leaves Neo and the notch running.

The panel uses native Win32 controls with a DPI-scaled layout and keyboard navigation. It shares the same Rust core and configuration file as the notch. No separate web server or WebView is required.

## Desktop controls

- **Hover the notch** to expand it and choose Media, Timer or Neo.
- **Volume changes** show a brief volume or mute indicator in the collapsed notch.
- **Dock hover and click** provide magnification, app launching and switching, Start, Task View, Downloads, Recycle Bin, hidden tray icons, Wi-Fi/Bluetooth controls, volume and brightness controls, battery and clock.
- **Dock drag and right-click** support pinning, reordering, closing apps, and recycle-bin actions.
- **Genie Minimize Effect** can be enabled or disabled from the tray menu.
- **Tray left-click** toggles notch visibility.
- **Tray right-click** opens the Control Panel, dock and taskbar preferences, autostart, restoration actions, and Quit.
- **Ctrl+Space** arms Neo when its global hotkey is registered. While Neo is playing a spoken reply, the hotkey cancels playback. The notch's **Ask Neo** and **Stop** controls remain available.

Mac Style allows one instance per Windows session. Use **Quit** in the tray before restarting or switching builds. If the full dock mode becomes unresponsive, run with `--notch-only` to isolate the dock from Neo. The taskbar guard supports restoration during normal shutdown and recovery from a saved work-area marker on a later launch.

## Project structure

```text
src/
├── main.rs          Single-instance guard, DPI/COM setup, startup options, message loop
├── ai/              Speech recognition, agent, local skills, screen targeting, TTS, traces
├── control_panel/   Native settings window and validated settings changes
├── notch/           Notch window, renderer, Media, Timer and Neo tabs
├── dock/            Dock window, layout, app discovery, icons, taskbar recovery
├── genie/           Window capture, mesh animation, D3D11/DirectComposition overlay
└── system/          Provider config, DPAPI, tray, context, volume, brightness, autostart
```

The main crate uses Rust, the `windows` crate, Serde and Serde JSON with native Win32, Direct2D, DirectWrite, GDI and DirectX APIs. Local state is stored under `%LOCALAPPDATA%\MacStyle`, including encrypted provider configuration and dock pins.

## Development

Use `cargo check --locked`, `cargo test --locked` and `cargo build --release --locked` before submitting changes. The current Neo work and verification notes are recorded in the [implementation log](jay%20implemented/implementation-log.md).

Contributions are welcome. See [CONTRIBUTING.md](CONTRIBUTING.md) for guidelines and [LICENSE](LICENSE) for the MIT License.
