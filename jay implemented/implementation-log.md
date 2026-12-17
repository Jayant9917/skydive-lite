# Mac Style and Neo implementation log

This file records changes implemented in this checkout. Future work is tracked in the [phased implementation plan](../../jay/phases/implementation-plan.md), [optimization roadmap](../../jay/optimization-roadmap.md), [Control Panel proposal](../../jay/2.%20control-panel.md), and [model routing plan](../../jay/3.%20neo-model-routing.md).

## Run the current build

From the workspace root in PowerShell:

```powershell
Set-Location .\skydive-lite
cargo run --locked -- --notch-only
```

The nested folder contains `Cargo.toml`. Use **Neo → Key** to configure a provider, then click **Ask Neo** or press **Ctrl+Space**. Ask a short question to test chat and spoken playback. Use the notch’s **Stop** button or say **“Neo, stop”** while it speaks to test interruption.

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

## Pending work

The Control Panel, persistent conversation memory, usage dashboards and budgets, additional provider integrations, Windows TTS fallback, model-response streaming, and generalized priority interruption are still in the roadmap. This log covers the implementation and verification to date.
