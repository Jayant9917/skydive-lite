# Mac Style — Neo AI Voice Assistant (`feat/neo-ai-assistant`)

> [!NOTE]
> This README documents the standalone **`feat/neo-ai-assistant`** branch, which builds on the [Mac Style](README.md) desktop companion (Notch + Dock + Genie Effect) and is maintained separately from `main`.

Pure-Rust voice-activated Windows desktop assistant built directly on native Windows APIs (`windows` crate: Win32, Direct2D, DirectWrite, WinHTTP, UI Automation, WinMM audio, SAPI5 speech, and DPAPI) with zero WebView or external runtime dependencies.

## What Neo Adds on This Branch

- **Continuous Voice Activation (`Ctrl+Space` or Notch → `Neo` → `Ask Neo`)**:
  - 16 kHz mono PCM microphone capture via `waveInOpen` with a `0.8s` pre-roll ring buffer and adaptive RMS VAD (`min = 0.018`).
  - Wake phrases (`"Neo"`, `"Hey Neo"`, `"Listen Neo"`, `"Ok Neo"`) plus a `30s` direct-listen follow-up window after activation or each completed command, and `"Bye Neo"` / `"Sleep Neo"` to pause voice capture.
- **3-Tier Speech-to-Text (STT) Fallback**:
  1. **Groq Whisper**: Primary `whisper-large-v3-turbo` with automatic per-model fallback to `whisper-large-v3` on HTTP `429` and parsed retry cooldowns.
  2. **OpenRouter Free Audio Models**: Queries `/api/v1/models` for `openrouter/free` or `:free` models advertising `"audio"` in `architecture.input_modalities` and submits WAV via `input_audio` (auto-cools down if credits are required).
  3. **Windows Offline SAPI5 Dictation**: Uses `SpInprocRecognizer` + `ISpStream::BindToFile` (`LoadDictation`) directly on the captured WAV locally with zero cloud calls.
- **Dual-Provider LLM Brain (Groq + OpenRouter)**:
  - Instant provider toggle (`Groq` ↔ `OpenRouter`) right in the expanded Notch `Neo` tab, or by voice (`"use openrouter"`, `"use groq"`).
  - Automatic failover between Groq and OpenRouter when a provider hits rate limits or unavailable models; OpenRouter discovery strictly filters to `:free` / `openrouter/free` models.
  - Text-first UI Automation targeting (`click_element(id)`, `navigate_in_browser`) to minimize vision token usage, attaching compressed JPEG screenshots only when fewer than 4 UIA controls are exposed.
- **Hybrid System-1 Reflexes + System-2 Multi-Step Automation**:
  - **System-1 (0 LLM API calls)**: Start Menu app launch (`open <app>` / `launch <app>`), window controls (`maximize`, `minimize`, `restore`, `fullscreen`, `close window`, `switch window`), browser navigation (`new tab`, `close tab`, `reopen tab`, `next/prev tab`, `refresh`, `back`), scrolling, media/volume, language mode switching (`"multilingual mode"` / `"english only"`), and widget text sizing.
  - **System-2 Agent Loop**: Multi-turn UIA + screenshot observation loop (`max_turns = 8`) executing `run_actions`, `open_app_via_start`, `navigate_in_browser`, `show_text_widget`, `update_text_widget`, and `clear_widgets`, with mid-task voice steering (`"Neo ..."`).
- **Visual Presence & Safety Controls**:
  - **Notch AI States**: `Idle`, `Armed` (standby cyan dot), `Listening` (animated cyan waveform bars), `Thinking`, `Acting`, `WaitingConfirm`, and `Speaking`.
  - **AI Virtual Cursor**: Click-through Direct2D overlay cursor animating smoothly across actions while Neo is active.
  - **Auto-Fading Black/White Widgets**: Floating Direct2D reply cards (`#050505` background, crisp white text) holding for `2.5s` and smoothly fading out unless pinned (`REPLY_HOLD_MS = 2500`, `REPLY_FADE_MS = 380`).
  - **Safety Guards**: Automatic pause on password/UAC/bank titles, hardware mouse movement (`takeover_px = 16`) and `Esc` abort hooks, confirmation prompts for risky shortcuts/destructive actions, and `WDA_EXCLUDEFROMCAPTURE` masking of Mac Style overlays during observation.

## Architecture Flow

```mermaid
flowchart LR
    Mic["WinMM 16kHz PCM + 0.8s Pre-Roll"] --> VAD["Adaptive RMS VAD"]
    VAD --> STT["STT Fallback: Groq Whisper -> OpenRouter Audio -> Windows SAPI5"]
    STT --> Wake["Wake / Direct Window Filter (Ctrl+Space or 'Neo')"]
    Wake --> S1["System-1 Local Reflexes (0 API calls)"]
    Wake --> S2["System-2 Agent Loop (UIA + Optional JPEG -> Groq / OpenRouter :free)"]
    S1 --> Out["Win32 SendInput / Start Menu / Media"]
    S2 --> Out
    S2 --> UI["Notch State + AI Virtual Cursor + Auto-Fading Black/White Widget"]
```

## Quick Start & API Key Setup

### Prerequisites (Windows 10 / 11 64-bit)

- **Visual Studio Build Tools** (`Desktop development with C++` workload and Windows 10/11 SDK)
- **Rust** (`rustup` / `cargo`)

### Run with Live Console Diagnostics (`cmd` / PowerShell)

Running in debug mode prints live `[Neo]` diagnostics directly to your terminal (`[Neo][Mic]`, `[Neo][STT]`, `[Neo][User]`, `[Neo][Agent]`, `[Neo][Reply]`):

```powershell
cargo test
cargo run
```

For a standalone release executable (windowed subsystem, no console window):

```powershell
cargo build --release
.\target\release\mac-style.exe
```

### Configuring API Keys

Keys are encrypted per-user with Windows DPAPI and stored in `%LOCALAPPDATA%\MacStyle\ai_config.json`:

1. Hover the Notch → click the **Neo** tab → click **Key** (or press `Ctrl+Space` before any key is saved).
2. Paste your **Groq** key (`gsk_...`) and/or **OpenRouter** key (`sk-or-...`) and press `Enter` (`Ctrl+V` paste is supported). Keys are routed to separate DPAPI slots by prefix so you can store both and switch freely.
3. Alternatively, set environment variables `GROQ_API_KEY` and/or `OPENROUTER_API_KEY` before launching.

## Controls & Voice Commands

| Trigger | Action |
| --- | --- |
| `Ctrl+Space` (or Notch → **Neo** → **Ask Neo**) | Activates Neo (`Armed`), opens virtual cursor, and begins continuous listening (`30s` direct window) |
| `"Neo ..."` / `"Hey Neo ..."` / `"Listen Neo ..."` | Wakes Neo anytime while active, or steers an in-progress task |
| `"Stop"` / `"Cancel"` / `Esc` / physical mouse movement | Aborts the current task immediately while keeping listening ready |
| `"Bye Neo"` / `"Sleep Neo"` / **Neo** → **Stop** button | Stops active tasks, clears session history, hides the AI cursor, and pauses voice capture |
| **Neo** tab → **Groq** / **OpenRouter** button | Toggles primary LLM provider (with automatic failover if `auto_failover` is enabled) |

## Project Structure (Branch Additions)

```text
src/
├── main.rs            Entry point, DPI/COM setup, message loop, taskbar exit guard
├── ai/
│   ├── agent.rs       System-1/System-2 orchestration, session-only history, Groq/OpenRouter failover
│   ├── cursor.rs      Click-through Direct2D virtual cursor overlay & Bezier motion
│   ├── input.rs       VIRTUALDESK SendInput mouse/keyboard & hardware takeover hook
│   ├── llm.rs         Pooled WinHTTP TLS client, tool-calling parser, input_audio & :free model discovery
│   ├── observe.rs     DXGI/GDI screen capture, dhash stall check, UI Automation element indexer
│   ├── skills.rs      Zero-API System-1 desktop/browser/Start-Menu reflexes
│   ├── speech.rs      WinMM 16 kHz VAD + 3-tier STT (Groq Whisper, OpenRouter Audio, offline SAPI5)
│   ├── tools.rs       Tool schemas & execution (click_element, navigate_in_browser, run_actions, widgets)
│   └── widget.rs      Solid-black Direct2D auto-fading reply cards & DPAPI key setup widget
├── notch/             Notch eyes, Media/Timer tabs + Neo AI tab (Ask Neo, Provider, Key, Stop)
├── dock/              Bottom Mac-style Dock (taskbar replacement, icon cache, flyouts)
├── genie/             D3D11 + DirectComposition Genie minimize/restore animations
└── system/
    ├── ai_config.rs   DPAPI-encrypted Groq/OpenRouter config (%LOCALAPPDATA%\MacStyle\ai_config.json)
    └── ...            Tray menu, fullscreen detector, WASAPI volume, WMI brightness, autostart
```

## Contributing & License

- See [README.md](README.md) for the base Notch + Dock + Genie Effect overview.
- See [CONTRIBUTING.md](CONTRIBUTING.md) and [LICENSE](LICENSE) (MIT License).
