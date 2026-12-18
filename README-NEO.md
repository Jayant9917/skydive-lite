# Mac Style — Neo AI Voice Assistant

Neo is the voice assistant on the `feat/neo-ai-assistant` branch of [Mac Style](README.md). It combines native Windows microphone capture, a local command parser, Groq/OpenRouter chat, observed desktop actions and offline Piper speech in the existing Rust executable.

## Quick start

Install Rust with the Windows MSVC toolchain and Visual Studio C++ Build Tools and Windows SDK as described in the [project README](README.md). Open PowerShell in `skydive-lite`, where `Cargo.toml` is located.

```powershell
cargo test --locked
cargo run --locked -- --notch-only --control-panel
```

1. In the Control Panel, open **AI Configuration**.
2. Enter a Groq key (`gsk_...`) or OpenRouter key (`sk-or-...`) and click **Save key**. Both providers can be configured.
3. Select your primary provider and enable automatic failover if desired. Click **Apply settings**. Use the provider's test button to check credentials and model-list access.
4. Press **Ctrl+Space** or select **Neo → Ask Neo** in the notch and speak. Start with “Open Calculator” or “What is Redis? Answer in one sentence.”
5. Use **Quit** from the notification-area menu before launching another instance.

`--notch-only` starts Neo and the notch without the dock. `--control-panel` opens the settings window on launch. You can also open it later from the Mac Style tray menu. For a release executable, use:

```powershell
cargo build --release --locked
.\target\release\mac-style.exe --notch-only --control-panel
```

Debug mode prints terminal diagnostics. The release build uses the Windows GUI subsystem.

## Architecture

```mermaid
flowchart TD
    Mic["Windows default mic · WinMM 16 kHz PCM"] --> VAD["Adaptive VAD + pre-roll"]
    VAD --> STT["Groq Whisper → OpenRouter audio → Windows SAPI5"]
    STT --> Filter["Transcript and wake / direct-listen filter"]
    Filter --> Local["Local skills"]
    Filter --> Agent["Chat or observed desktop agent"]
    Agent --> Providers["Groq / OpenRouter chat and vision"]
    Providers --> Agent
    Agent --> Observe["UI Automation / GDI screen observation"]
    Observe --> Agent
    Agent --> Tools["Validated GUI actions"]
    Local --> UI["Notch status and reply widget"]
    Tools --> Agent
    Agent --> UI
    UI --> TTS["Piper worker · local synthesis and playback"]
    Settings["Native Control Panel"] --> Core["Rust settings and DPAPI"]
    Core --> STT
    Core --> Agent
    Core --> TTS
```

### Speech input and transcription (STT)

- WinMM captures 16 kHz mono PCM in 50 ms chunks, with an 800 ms pre-roll buffer. Adaptive RMS voice activity detection (VAD) uses a minimum threshold of 0.018. It identifies sustained speech and waits for a configurable silence interval (default 650 ms) before ending the utterance.
- Groq Whisper is the primary cloud transcription route. The default model is `whisper-large-v3-turbo`. Per-model fallback and cooldown logic can use `whisper-large-v3` when appropriate. Both models are selectable in the Control Panel.
- Eligible OpenRouter audio models provide a separate cloud fallback. Neo discovers models advertising audio input and eligible free model IDs, and can fall back to Windows SAPI5 dictation when cloud paths fail or are unavailable.
- Once armed, Neo accepts direct commands for an initial 30-second window and extends it as commands are handled. Outside that window, use a wake phrase such as “Neo” or “Hey Neo.” Speech is transcribed before the wake filter runs, so microphone audio captured while armed may reach a transcription provider even if a command is later ignored.
- Speech capture and transcription currently share a worker. The microphone pipeline can wait during a transcription request. Recognition of app names, accents and song titles may require confirmation or another attempt.

### Chat, local skills and desktop automation

Neo uses one active desktop task at a time.

| Task | Execution |
|---|---|
| Recognized local command | The Rust command parser and Windows APIs execute the action without a chat-model request after transcription. |
| General conversation | The selected provider's configured text model generates a reply. |
| Observed desktop action | UI Automation supplies numbered controls. When usable content controls are sparse, Neo attaches a screenshot from the observed monitor and uses a vision model. |
| Missing or rate-limited model | Neo tries eligible models and configured backup provider when automatic failover permits. Vision-dependent requests require a usable vision route. |

The local path includes app launch, window and browser shortcuts, media/volume controls and provider/language switching. Known Brave and Visual Studio Code aliases resolve to their executables in standard installation locations when available. Other app launches use the Start menu path.

The observed agent runs a bounded multi-turn loop (default eight turns). It prefers the current browser unless a different browser is requested. It validates UI Automation targets against current element names, roles, and positions. Screenshot clicks use declared normalized coordinates or image-pixel coordinates with the screenshot's dimensions. Neo checks the foreground window, monitor, and observation freshness before clicking. It checks Windows input results and reports whether the screen changed. Screen change is a signal for further inspection, so the model still needs to verify the intended outcome.

Sensitive foreground windows and password fields, selected dangerous actions, and physical input takeover are checked on the applicable paths. Desktop automation is still under development. A failed click can require a new observation or a user clarification. Rate limits and available model capabilities depend on the account and provider.

## Piper text-to-speech (TTS)

Spoken replies use a locally installed Piper voice. The current implementation starts a background Python process, loads the voice once, and synthesizes sentence-sized segments for Windows playback. Replies remain visible as widgets. No TTS API key is required.

### Optional local setup

You need Python and the Piper runtime with a downloaded voice. The default development location is `C:\Piper`.

```powershell
New-Item -ItemType Directory -Path C:\Piper -Force
Set-Location C:\Piper
python -m venv .venv
.\.venv\Scripts\python.exe -m pip install piper-tts
.\.venv\Scripts\python.exe -m piper.download_voices en_US-ljspeech-high
.\.venv\Scripts\python.exe -m piper -m en_US-ljspeech-high -f test.wav -- "Hello, I am Neo."
Invoke-Item .\test.wav
```

The application expects these files by default:

```text
C:\Piper\.venv\Scripts\python.exe
C:\Piper\en_US-ljspeech-high.onnx
C:\Piper\en_US-ljspeech-high.onnx.json
```

Set `NEO_PIPER_DIR` to use another installation directory, and `NEO_PIPER_MODEL` to choose a different ONNX voice file (relative to the Piper directory or an absolute path). Return to the Rust project and enable **Speak replies with local Piper** under **Voice & Neo**.

Piper runs offline after installation. Speech is currently generated before each sentence is played, so long replies can have pauses between sentences. The first reply can wait for model warm-up. Windows TTS fallback, streamed model replies and voice download management remain planned features.

### Interrupting playback

- **Ctrl+Space** during playback cancels speech without waiting for transcription.
- **Neo → Stop** cancels speech and stops the voice session and agent.
- By default, microphone frames captured during playback are ignored to avoid sending Neo's own voice back to transcription.
- With headphones, enable **Listen for spoken Stop during playback** in the Control Panel or set `NEO_VOICE_BARGE_IN=1`. Experimental barge-in accepts recognized stop commands during playback. It still depends on speech detection and transcription and can be affected by microphone echo.

## Control Panel and settings

The native Win32 Control Panel has three pages:

| Page | Controls |
|---|---|
| Overview | Refresh runtime status, view traced HTTP attempts and reported tokens since launch, check Ctrl+Space registration, save notch-only startup mode. |
| AI Configuration | Choose the primary provider, edit model IDs, enable failover, add/replace masked API keys and test connectivity. The OpenRouter settings accept `openrouter/free` or IDs ending in `:free`. |
| Voice & Neo | Select Whisper and English/automatic speech recognition, configure 350–2000 ms end silence and 1–24 maximum agent turns, enable Piper and spoken Stop, and require confirmation for destructive actions. |

**Apply settings** validates and saves changes through the Rust core. **Save key** stores the input separately with Windows DPAPI. **Reload saved** restores the last saved values. Connection tests fetch the selected provider's model list in a worker and do not switch the active provider.

Settings are stored under `%LOCALAPPDATA%\MacStyle\ai_config.json`. Existing encrypted key slots are preserved when ordinary settings change. Keys are resolved from the saved DPAPI slots first, then from process environment variables `GROQ_API_KEY` and `OPENROUTER_API_KEY` if a saved key is unavailable. You can also add a key through **Neo → Key** in the notch. Closing the panel keeps the app running.

### Environment overrides

Set these in the PowerShell session before launching Neo to experiment without changing saved settings.

| Variable | Effect |
|---|---|
| `NEO_WHISPER_MODEL` | Use `whisper-large-v3` or `whisper-large-v3-turbo` for the first Groq STT attempt. |
| `NEO_VAD_SILENCE_MS` | Override end silence for ordinary speech, clamped to 350–2000 ms. |
| `NEO_VOICE_BARGE_IN` | Set to `1` for experimental spoken Stop during TTS, or `0` to disable it. |
| `NEO_PIPER_DIR` | Piper installation directory (default `C:\Piper`). |
| `NEO_PIPER_MODEL` | Voice model file (default `en_US-ljspeech-high.onnx`). |

Example for comparing transcription quality on a particular microphone:

```powershell
$env:NEO_WHISPER_MODEL = "whisper-large-v3"
$env:NEO_VAD_SILENCE_MS = "900"
cargo run --locked -- --notch-only --control-panel
```

These voice overrides are read when a capture session starts. Stop and re-arm Neo or restart the app to test a new session configuration. The longer silence can retain a command spoken with pauses, at the cost of additional endpoint latency.

## Voice controls

| Trigger | Action |
|---|---|
| Ctrl+Space or Neo → Ask Neo | Arm Neo, or open key setup if no provider key is configured. |
| “Neo …”, “Hey Neo …” | Invoke a command during an armed session or steer an active task. |
| “Stop”, “Cancel” | Cancel the active task when the transcript is recognized. |
| Ctrl+Space while speaking | Stop Piper playback immediately through the hotkey path. |
| “Neo, stop” during playback | Experimental spoken interruption when enabled. |
| “Bye Neo”, “Sleep Neo” or Neo → Stop | Stop the voice session and current work. |
| Physical mouse movement or Esc during observed automation | Request cancellation through the existing takeover hooks. |
| Neo → Groq / OpenRouter | Switch the chat provider. |

If Ctrl+Space does not register, the Overview page shows it as unavailable and the terminal reports the Windows error. Quit any existing Mac Style instance and retry. **Ask Neo** remains available and retries registration if it previously failed.

## Debugging and performance

Debug output includes correlated trace lines such as:

```text
[Neo][Trace id=1] stage=speech_endpoint elapsed_ms=...
[Neo][Trace id=1] stage=transcription_finished ... duration_ms=... http_attempts=...
[Neo][Trace id=1] stage=model_finished ... input_tokens=... output_tokens=... total_tokens=...
[Neo][Trace id=1] stage=observation ... content_targets=... screenshot_attached=...
[Neo][Trace id=1] stage=click_result ... screen_x=... screen_y=... screen_changed=...
[Neo][Trace id=1] stage=reply_widget_submitted ...
[Neo][Trace id=1] stage=first_audio_started ... synthesis_ms=...
```

Group the lines by request ID to follow speech, agent execution, HTTP attempts, widget submission and the first audio segment. Token fields are optional. `None` means the provider omitted that value. The trace counts HTTP attempts, including relevant retries and model discovery. Local commands can show zero agent HTTP calls even though transcription used the cloud.

The new trace metadata excludes raw audio, screenshots and keys. Older debug logs may contain transcripts, prompts and tool arguments. Share only the relevant redacted logs when reporting issues.

Try these baseline cases separately:

1. “Open Calculator” — local execution.
2. “What is Redis? Answer in one sentence” — normal chat and speech.
3. “Open YouTube Music in Brave” or a screen click — observed automation. Check screenshot availability, model selection, coordinate space and the resulting screen change.

If speech is never detected, check the Windows default microphone and input level. If STT is correct but the action fails, look at the agent and tool events. A vision request returning HTTP 429 indicates a provider limit; Neo needs a compatible available vision model when UI Automation cannot expose the target.

## Source files

```text
src/
├── main.rs                 Startup options, single-instance guard, Win32 loop
├── ai/
│   ├── agent.rs            Local/chat/GUI routing, task loop and provider failover
│   ├── cursor.rs           Virtual cursor overlay
│   ├── input.rs            Windows input, click result checks and takeover hooks
│   ├── llm.rs              WinHTTP, request/response parsing and token usage
│   ├── observe.rs          GDI screen capture, UI Automation and screen hashes
│   ├── skills.rs           Deterministic local commands and direct app launch
│   ├── speech.rs           WinMM, adaptive VAD and STT fallback
│   ├── tools.rs            Tool schema, target validation and action execution
│   ├── trace.rs            Correlated timing and session usage counters
│   ├── tts.rs              Persistent Piper process and interruptible playback
│   └── widget.rs           Reply, setup and confirmation widgets
├── control_panel/
│   ├── mod.rs              Native window, settings requests and provider tests
│   └── settings.rs         Settings projection and validation
├── notch/                  Native notch, Neo controls and event dispatch
├── dock/                   Optional dock and taskbar integration
├── genie/                  Window animations
└── system/
    └── ai_config.rs        Settings, provider targets and DPAPI protection
```

## Current status and roadmap

The current implementation has passed the Rust unit suite, debug compilation and a Control Panel startup/layout smoke test. The three Control Panel pages reported no overlapping controls or overflowing labels in that check. Recognition accuracy, browser action reliability, interactive settings and latency across real desktop workloads remain ongoing verification areas.

Future work includes broader provider support, task-level token/request budgets, concurrent capture and transcription, generalized priority interruption, Windows voice fallback, conversation memory, and additional Control Panel pages for automation, privacy and diagnostics. See the [implementation log](jay%20implemented/implementation-log.md) for the detailed changes and test history.

See [CONTRIBUTING.md](CONTRIBUTING.md) and [LICENSE](LICENSE) for development guidelines and licensing.
