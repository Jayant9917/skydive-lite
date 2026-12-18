# Mac Style and Neo implementation log

This file records changes implemented in this checkout. Future work is tracked in the [phased implementation plan](../../jay/phases/implementation-plan.md), [optimization roadmap](../../jay/optimization-roadmap.md), [Control Panel proposal](../../jay/2.%20control-panel.md), and [model routing plan](../../jay/3.%20neo-model-routing.md).

## Run the current build

From the workspace root in PowerShell:

```powershell
Set-Location .\skydive-lite
cargo run --locked -- --notch-only
```

The nested folder contains `Cargo.toml`. Use **Neo → Key** or the Control Panel to configure a provider, then click **Ask Neo** or press **Ctrl+Space**. Ask a short question to test chat and spoken playback. Use the notch’s **Stop** button or Ctrl+Space while it speaks. Spoken Stop during playback must be enabled before testing it with headphones.

## 1. Notch-only startup

**Problem.** The full desktop build showed a busy cursor, ignored clicks, and left the Mac-style dock visible. The Windows taskbar was recovered after the stuck process was stopped. The reporter confirmed that the notch works without the hourglass in notch-only mode.

- [src/main.rs](../src/main.rs) recognizes `--notch-only` and passes it into `run`.
- That mode skips creating and linking the dock and skips the dock-specific process exit guard. The notch, Windows message loop, tray, and Neo still start. The normal command without the flag still launches the full desktop app.
- This provides a way to test Neo without activating dock replacement. The underlying full-mode freeze remains unverified.

## 2. VS Code command recognition and launch

**Problem.** Whisper transcribed “Open VS Code” as “Open Virtual Studio Code.” Start search opened Edge and Neo treated the foreground window change as success.

- [src/ai/skills.rs](../src/ai/skills.rs) maps `vscode`, `vs code`, `v s code`, and `virtual studio code` to `visual studio code`. The local launch parser also strips the observed “in my local PC” suffix.
- The launch executor checks cancellation before opening anything. For Visual Studio Code, it looks for `Code.exe` in standard per-user and machine-wide install locations and launches the executable directly. It reports a missing executable or launch error without passing the query through Windows Start search. Portable and custom locations are still outside this lookup.
- [src/ai/speech.rs](../src/ai/speech.rs) gives Whisper the full Visual Studio Code name in its English transcription hint. It also includes Brave and YouTube Music in the English and multilingual prompts. These hints can improve recognition but cannot guarantee a correct transcript.

## 3. UI Automation target resolution

**Problem.** Neo correctly heard a Chrome profile request but sent `click_element` with only `target_label`. The action required a numeric ID and rejected the entire batch as invalid.

- [src/ai/tools.rs](../src/ai/tools.rs) accepts a numeric ID from the current UI Automation list, or an exact, unique label when no ID is supplied. Label matching trims whitespace and ignores ASCII case. Missing or duplicate matches produce an explicit error. The tool uses the matched element’s actual name when evaluating click safeguards.
- The tool schema explains both targeting forms. [src/ai/agent.rs](../src/ai/agent.rs) tells the model to use the already-open app and get a fresh observation after launch or navigation before selecting a control.
- A live “Your Chrome” click remains unverified. It depends on whether Chrome exposes that card in the observed UI Automation list. The change does not implement an ordinal profile picker or saved profile aliases.

## 4. Browser choice and media targeting

- A live Phase 1 trace showed Whisper returning “Open Braid” for “Open Brave.” The app-launch parser maps that exact app alias to Brave. The executor resolves and starts `brave.exe` from standard install locations. The local per-user install was found on this PC, and the alias regression test passed.

**Problem.** Neo moved from Brave to Chrome for YouTube Music because its prompt explicitly instructed it to open Chrome for YouTube requests. Later logs showed guessed media URLs and repeated unresolved button labels.

- [src/ai/agent.rs](../src/ai/agent.rs) uses the explicitly named browser or the foreground browser in its instructions. If neither applies, the model is told to ask. YouTube Music and YouTube use different base URLs.
- The agent is instructed to search for the requested song, inspect results, and avoid inventing media IDs. When a UIA label fails, it should try a current numbered target or a clearly visible screenshot target, or ask for clarification. These are model instructions rather than enforced browser or media routing.
- Artist and track names can still be misheard. Live music selection and playback have not been verified.
- The Bairan test reached the correct YouTube Music results in Brave, but only browser-frame controls appeared in the accessibility list. The agent now excludes common frame controls from the count used to decide whether to attach a screenshot. Its trace reports total targets, content targets, and screenshot attachment. The model prompt directs Neo to use visible screenshots instead of asking users for internal UI Automation IDs. A compatible vision model is still needed for screenshot-based selection.

## 5. Groq compatibility after tool calls

**Problem.** Groq returned HTTP 400 with `messages[5].content must be a string` after a tool turn.

- [src/ai/agent.rs](../src/ai/agent.rs) now includes string content in assistant tool-call history, including an empty string when the response had only tool calls. This retains the tool calls and their results while satisfying the observed provider requirement.
- The agent also exposes its cancellation flag to the notch so a cancelled task’s reply event does not start new speech.

## 6. Piper text-to-speech

- [src/ai/tts.rs](../src/ai/tts.rs) implements local speech output and is registered in [src/ai/mod.rs](../src/ai/mod.rs). [src/notch/window.rs](../src/notch/window.rs) sends reply-widget text to the speech worker while retaining the visible reply. It does not speak confirmation or setup widgets through that hook.
- The default setup uses `C:\Piper\.venv\Scripts\python.exe` and the `en_US-ljspeech-high.onnx` voice. The installed model was measured at about 114 MB. Set `NEO_PIPER_DIR` or `NEO_PIPER_MODEL` to override the directory or model.
- Speech runs off the UI thread. The first implementation launched Piper for every reply. The current version starts a background Piper process when Neo is armed and keeps the voice loaded across replies. Rust sends newline-delimited JSON to its stdin. The process writes a staging WAV and publishes it when synthesis is complete.
- Playback uses Windows `PlaySoundW`. The worker checks RIFF/WAVE data and derives the playback duration from the audio payload. Temporary WAV files are removed when the reply finishes or is cancelled. Synthesis has a timeout and input is capped at 2,000 characters.
- Starting a new task, cancelling it, clicking Stop, or putting Neo to sleep cancels pending speech. Playback polls for cancellation, and cancelling synthesis terminates the Piper worker so a later request can start a fresh one.
- The terminal reports `[Neo][TTS] Playback started after … ms`. A Kafka reply took 8,352 ms to begin with whole-reply synthesis. Neo now generates and plays sentence-sized segments in order, and the timing is per segment. The new live latency has yet to be measured.
- Sentence playback skips punctuation-only segments, which could produce empty WAV output.

## 7. Speak Stop during playback

**Problem.** The first TTS version discarded microphone frames while Neo was speaking, so a spoken stop command could only reach Neo after playback ended.

- Speaker playback triggered repeated Groq transcriptions. [src/ai/speech.rs](../src/ai/speech.rs) now drops microphone frames during playback by default. With headphones, set `NEO_VOICE_BARGE_IN=1` to enable experimental spoken interruption. In that mode, playback-overlapping utterances use a shorter 350 ms endpoint silence, and only recognized stop commands reach the agent.
- [src/ai/agent.rs](../src/ai/agent.rs) normalizes punctuation and recognized wake prefixes for stop detection. Phrases such as “Stop.” and “Neo, stop!” match, while longer sentences containing the word “stop” are still ordinary speech.
- [src/notch/window.rs](../src/notch/window.rs) cancels speech on the stop event. **Ctrl+Space** also cuts playback while Neo is speaking. The hotkey and button cancel without transcription. Full conversational interruption and acoustic echo cancellation remain future work.

## 8. Phase 1 timing and usage traces

- [src/ai/trace.rs](../src/ai/trace.rs) assigns an ID to each accepted audio segment or typed prompt and carries it through the speech worker, agent worker, reply-widget event, and first audio start. For voice, elapsed time is relative to detected speech onset. Typed input starts its clock at dispatch.
- [src/ai/speech.rs](../src/ai/speech.rs) records the endpoint, sample count, voiced chunk count, trailing silence, transcription duration, selected engine, and transcription outcome. [src/ai/agent.rs](../src/ai/agent.rs) records local routing, local action or tool duration, and total agent time.
- [src/ai/llm.rs](../src/ai/llm.rs) logs individual HTTP attempts, including retries and model discovery, and reads optional input, output, and total tokens from chat-style responses. `None` means the provider did not report the field. STT and agent scopes log their own HTTP attempt counts, so a local command can show transcription traffic and zero agent HTTP attempts. Local SAPI5 has no HTTP attempt.
- [src/notch/window.rs](../src/notch/window.rs) logs reply-widget submission, which is a UI handoff rather than a measured paint timestamp. [src/ai/tts.rs](../src/ai/tts.rs) logs the first successful Windows playback start under the same ID. An instruction that steers an existing task is logged as queued under its own ID. The running task keeps its original ID.
- The new trace lines contain metadata rather than prompts, transcripts, audio, or credentials. Older debug lines still contain dialogue and action details. Share filtered trace lines when debugging.

### Collect the baseline

Run `cargo run --locked -- --notch-only` and use one provider and browser across runs. Try **“Open Calculator,” “What is Redis? Answer in one sentence,”** and a multi-step task such as **“Open YouTube Music in Brave and search for Escape by Karan Aujla.”** Repeat each workload several times. Group `[Neo][Trace id=…]` lines by ID and compare trailing silence, STT duration, HTTP attempts, token usage, tool duration, time to widget submission, and time to first audio. Record whether each task succeeded. Live baseline values are pending.

### Compare speech recognition settings

The live logs showed both wrong words (“Open Bréu,” “Open Rale”) and recordings split into separate “Open” and “browser” transcripts. Test the full Whisper model and a longer end-of-speech pause independently using process-only settings:

```powershell
$env:NEO_WHISPER_MODEL = "whisper-large-v3"
$env:NEO_VAD_SILENCE_MS = "900"
cargo run --locked -- --notch-only
```

The model override accepts `whisper-large-v3` and `whisper-large-v3-turbo`. The normal settings apply if the overrides are absent. The silence value is clamped to 350–2000 ms and does not change the shorter playback-interruption endpoint. Compare recognition and trace timings before changing defaults. The unit suite passed with these overrides implemented. Live recognition has not been measured.

## 9. Phase 2 — screen targeting and action verification

**Problem.** In the Brave and YouTube Music tests, the agent could hear “click Play” and see a screenshot but still clicked the wrong place. Numeric UI Automation IDs could become stale when a page changed, and a tool result saying “clicked” did not establish that playback started.

- [src/ai/observe.rs](../src/ai/observe.rs) records the observed foreground window handle, monitor rectangle, and actual JPEG dimensions. It checks that focus has not changed during capture. UI Automation traversal now searches up to 12 levels and 60 accepted controls with a 180 ms deadline, giving nested browser controls more opportunity to appear. Capture and quick verification use the same full-resolution screen hash calculation.
- [src/ai/agent.rs](../src/ai/agent.rs) supplies the actual image dimensions to vision models and removes older images after adding the latest observation. Text-only turns cannot reuse a previous screenshot. Vision-dependent actions still require a vision-capable provider. Failed vision requests cannot silently become text-only coordinate guesses.
- [src/ai/tools.rs](../src/ai/tools.rs) supports `coordinate_space: "image_pixels"` for clicks measured on the attached image, and retains `"normalized"` as the default. It converts image pixels to the existing normalized coordinate system, rejects invalid coordinates, and checks the foreground window and monitor. Screenshot clicks require a current attached image and a sufficiently similar screen hash. UIA clicks resolve a current ID or exact unique label, then recheck the control's role, name, and approximate location before and after cursor movement. Sensitive or ambiguous targets are rejected. The final click point must hit the observed foreground window.
- A launch or navigation ends a batch before further dependent actions. A click or other desktop-changing input invalidates the observation for subsequent targeting. Further clicks require a new observation, including across tool calls in one model response. A reply widget requested in the same model turn as desktop actions is deferred until the next observation.
- [src/ai/input.rs](../src/ai/input.rs) checks that Windows accepted the mouse input, including partial down/up events. The executor waits briefly for the screen to settle, compares the foreground title/window and screen hashes, and reports whether any visible change was detected. This is evidence of a change, and the next observation is required to determine whether the requested action actually succeeded. A small visual change or a delayed action can remain unverified.

**Live test:** Run notch-only mode, bring Brave to the foreground on the Bairan search results, and say “Click the Play button next to Bairan.” Check the observation trace, tool arguments (including coordinate space), and `click_result` trace with actual screen pixels and `screen_changed`. Verify playback visually or through media controls. Repeat with Chrome profile selection and a stale screen (switch windows before the model returns). A vision-capable provider is required when the page controls are absent from UIA. Live browser execution is pending.

## 10. Control Panel — first implementation

Open **Control Panel** from the Mac Style notification-area menu, or launch with:

```powershell
cargo run --locked -- --notch-only --control-panel
```

The initial host is a dedicated native Win32 window in [src/control_panel/mod.rs](../src/control_panel/mod.rs). This follows the existing contributor guidance and does not add a WebView or a separate server. A packaged React/TypeScript host is still an architectural option in the Control Panel plan. The native window uses the existing process message loop, and closing it leaves the notch and Neo running.

- **Overview:** reports notch/dock mode, voice session and agent status, primary provider, failover, and Piper file presence. Refresh status on demand without discarding edits. Session diagnostics update traced HTTP attempts and the sum of provider-reported token totals. The numbers reset when the app exits and omit requests outside a task trace or responses that do not report usage.
- **AI configuration:** select Groq or OpenRouter, edit text and vision model IDs, enable automatic failover, and enter a masked provider API key. The key is sent directly to Rust and encrypted using the existing DPAPI configuration. The panel displays key presence only. Connection tests run in a worker, fetch the chosen provider's model list, and report success or a sanitized failure without switching the active provider or executing desktop actions.
- **Voice & Neo:** select Whisper turbo or full, English or automatic recognition, VAD silence duration, and maximum agent turns. Enable or disable spoken Piper replies, experimental spoken Stop during playback, and destructive-action confirmations. The microphone remains the Windows default device.
- **Startup:** the Overview checkbox saves a notch-only startup preference for the next app launch. The explicit `--notch-only` flag still works.
- **Settings flow:** [src/control_panel/settings.rs](../src/control_panel/settings.rs) validates settings against the current configuration. The same-thread request handler in [src/notch/window.rs](../src/notch/window.rs) saves a configuration copy before applying it to the running core. Existing encrypted keys are preserved. Future agent commands use the updated config, and the voice worker receives updated settings through its existing config channel. Active agent tasks retain their original configuration. Existing environment overrides take precedence, and session-level overrides are read when voice capture starts.

**Verification:** All 70 tests passed and the debug build compiled successfully. A live notch-only startup logged `[MacStyle][ControlPanel] Opened settings window.` and stayed running. The tests cover validated application of settings, preserving stored keys, invalid values, and persistence compatibility. Visual layout, provider connections with your credentials, and saving settings through the interactive window need a Windows desktop check. Automation management, full usage history, privacy controls, additional providers, microphone selection, voice model management, Windows TTS fallback, and the remaining Control Panel sections are future phases.

### Ctrl+Space and duplicate instances

After the panel smoke test, its process was still running, which could reserve Neo's global hotkey for a second launch. The test process was stopped. Mac Style now uses a session-local named mutex to prevent simultaneous instances. The panel's dialog routing only handles keyboard messages belonging to its own window or child controls, so global hotkey messages continue to reach the notch. Hotkey registration suppresses key-repeat events, reports the actual Windows error, and retries when Ask Neo is clicked if registration previously failed. Overview shows the registration status. All 70 tests and the debug build passed; a physical Ctrl+Space press still needs a desktop check.

### Control Panel layout refresh

The settings window now uses a wider DPI-scaled layout, a dark navigation area with a selected-section style, a light content area, separate model-field columns, and a dedicated status and action footer. Text labels and controls have independent bounds, and switching sections hides the old controls before repainting the new page. The native buttons retain keyboard focus and activation behavior.

The debug startup checks each page's actual Windows child-control rectangles, including shared navigation and footer controls, and measures static text against its allocated bounds using the selected font. The latest notch-only smoke run reported zero overlaps and zero label overflows on Overview (17 controls), AI Configuration (30 controls), and Voice & Neo (26 controls). All 70 tests passed. The smoke-test process was closed afterward to release Ctrl+Space. Visual appearance on the user's desktop remains to be checked.

## Verification record

| Check | Observed result |
|---|---|
| `cargo check --locked` after adding notch-only mode | Passed. The user confirmed the notch was responsive in that mode. |
| VS Code transcript regression test | Passed for the known spellings and the observed “Virtual Studio Code” phrases. |
| Agent and UI Automation unit tests | Passed during the relevant changes. Live browser and profile-picker actions remain unverified. |
| Standalone Piper WAV and persistent process smoke tests | Generated a valid WAV, then generated two replies from the same Piper process. |
| WAV duration test | Passed for a valid PCM sample and rejected truncated audio. |
| Spoken Stop checks | The AI test suite passed after the capture change. A separate Stop regression test passed for punctuated and wake-prefixed commands. Live interruption has yet to be confirmed. |
| Phase 1 instrumentation | All 63 tests passed. The new usage parser test covers absent usage and partially reported usage on a tool reply. Live timing runs are pending. |
| Phase 2 screen targeting | All 67 tests passed. Regression tests cover image-to-normalized conversion, invalid coordinates, UIA ID changes, moved or ambiguous targets, and old screenshot removal. Live click and playback verification are pending. |

## Pending work

The remaining Control Panel sections, persistent conversation memory, detailed usage dashboards and budgets, additional provider integrations, Windows TTS fallback, model-response streaming, and generalized priority interruption are still in the roadmap. This log covers the implementation and verification to date.
