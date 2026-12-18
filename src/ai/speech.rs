use std::collections::{HashMap, VecDeque};
use std::ffi::c_void;
use std::mem::size_of;
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use windows::core::{IUnknown, Interface, PCWSTR, PWSTR};
use windows::Win32::Foundation::{HWND, LPARAM, WPARAM};
use windows::Win32::Media::Audio::{
    waveInAddBuffer, waveInClose, waveInOpen, waveInPrepareHeader, waveInReset, waveInStart,
    waveInStop, waveInUnprepareHeader, CALLBACK_NULL, HWAVEIN, WAVEFORMATEX, WAVEHDR,
    WAVE_MAPPER, WHDR_DONE,
};
use windows::Win32::Media::Speech::{
    ISpRecoResult, ISpRecognizer, ISpStream, SpInprocRecognizer, SpStream, SPEI_END_SR_STREAM,
    SPEI_RECOGNITION, SPEI_RESERVED1, SPEI_RESERVED2, SPET_LPARAM_IS_OBJECT, SPEVENT,
    SPFM_OPEN_READONLY, SPLO_STATIC, SPRS_ACTIVE,
};
use windows::Win32::System::Com::{
    CoCreateInstance, CoInitializeEx, CoTaskMemFree, CLSCTX_ALL, COINIT_MULTITHREADED,
};
use windows::Win32::UI::WindowsAndMessaging::PostMessageW;

use crate::ai::llm::LlmClient;
use crate::system::ai_config::{AiConfig, OPENROUTER_CHAT_URL};

const SAMPLE_RATE: u32 = 16_000;
const CHUNK_SAMPLES: usize = 800; // 50ms chunks at 16 kHz
const PREROLL_MAX_SAMPLES: usize = 12_800; // 0.8s at 16 kHz
const MIN_VAD_RMS_THRESHOLD: f32 = 0.018;
const WHISPER_EN_PROMPT: &str =
    "Agent name: Neo. English Windows desktop commands for Brave browser, Chrome, YouTube Music, Explorer, Visual Studio Code (VS Code).";
const WHISPER_MULTI_PROMPT: &str =
    "Agent name: Neo. Mixed-language desktop voice command; apps: Brave browser, Chrome, YouTube Music, Explorer, VS Code.";

#[derive(Debug, Clone)]
pub enum SpeechUiEvent {
    ListeningStarted,
    Level(f32),
    ListeningEnded,
    Transcript(String, super::trace::Trace),
    Error(String),
}

pub struct PreRollRingBuffer {
    buf: VecDeque<i16>,
    cap: usize,
}

impl PreRollRingBuffer {
    pub fn new(cap: usize) -> Self {
        Self {
            buf: VecDeque::with_capacity(cap),
            cap,
        }
    }

    pub fn push_slice(&mut self, samples: &[i16]) {
        for &s in samples {
            if self.buf.len() >= self.cap {
                self.buf.pop_front();
            }
            self.buf.push_back(s);
        }
    }

    pub fn drain_all(&mut self) -> Vec<i16> {
        self.buf.drain(..).collect()
    }
}

pub fn adaptive_vad_threshold(noise_floor_rms: f32) -> f32 {
    (noise_floor_rms.min(0.025) * 2.4).clamp(MIN_VAD_RMS_THRESHOLD, 0.065)
}

pub fn compute_rms_norm(samples: &[i16]) -> f32 {
    if samples.is_empty() {
        return 0.0;
    }
    let sum_sq: f64 = samples.iter().map(|&s| (s as f64) * (s as f64)).sum();
    let rms = (sum_sq / samples.len() as f64).sqrt();
    (rms / 6500.0).clamp(0.0, 1.0) as f32
}

pub fn encode_pcm16_to_wav(samples: &[i16], sample_rate: u32) -> Vec<u8> {
    let data_bytes = (samples.len() * 2) as u32;
    let riff_size = 36 + data_bytes;
    let byte_rate = sample_rate * 2;
    let mut out = Vec::with_capacity(44 + data_bytes as usize);
    out.extend_from_slice(b"RIFF");
    out.extend_from_slice(&riff_size.to_le_bytes());
    out.extend_from_slice(b"WAVE");
    out.extend_from_slice(b"fmt ");
    out.extend_from_slice(&16u32.to_le_bytes());
    out.extend_from_slice(&1u16.to_le_bytes()); // PCM
    out.extend_from_slice(&1u16.to_le_bytes()); // Mono
    out.extend_from_slice(&sample_rate.to_le_bytes());
    out.extend_from_slice(&byte_rate.to_le_bytes());
    out.extend_from_slice(&2u16.to_le_bytes()); // BlockAlign
    out.extend_from_slice(&16u16.to_le_bytes()); // BitsPerSample
    out.extend_from_slice(b"data");
    out.extend_from_slice(&data_bytes.to_le_bytes());
    for &s in samples {
        out.extend_from_slice(&s.to_le_bytes());
    }
    out
}

pub fn contains_wake_word(transcript: &str, wake_words: &[String]) -> bool {
    let lower = transcript.to_ascii_lowercase();
    let tokens: Vec<&str> = lower
        .split(|c: char| !c.is_alphanumeric())
        .filter(|s| !s.is_empty())
        .collect();
    if tokens
        .iter()
        .any(|&t| matches!(t, "neo" | "nio" | "neao" | "neil" | "niyo"))
    {
        return true;
    }
    if transcript.contains("नियो") || transcript.contains("नीओ") {
        return true;
    }
    let normalized = format!(" {} ", tokens.join(" "));
    wake_words.iter().any(|w| {
        let w_norm: Vec<String> = w
            .to_ascii_lowercase()
            .split(|c: char| !c.is_alphanumeric())
            .filter(|s| !s.is_empty())
            .map(str::to_string)
            .collect();
        !w_norm.is_empty() && normalized.contains(&format!(" {} ", w_norm.join(" ")))
    })
}

pub fn is_sleep_command(transcript: &str) -> bool {
    let lower = transcript.to_ascii_lowercase();
    ["bye neo", "sleep neo", "go to sleep neo", "exit neo"]
        .iter()
        .any(|k| lower.contains(k))
}

pub fn is_whisper_noise_hallucination(text: &str, speech_language: &str) -> bool {
    let trimmed = text
        .trim()
        .trim_matches(|c: char| !c.is_alphanumeric())
        .to_ascii_lowercase();
    if trimmed.is_empty() {
        return true;
    }
    if matches!(
        trimmed.as_str(),
        "thanks for watching" | "thank you for watching" | "subscribe" | "you"
    ) {
        return true;
    }
    // Discard phantom CJK/Hangul hallucination bursts when locked to English speech.
    if speech_language.eq_ignore_ascii_case("en") {
        let has_phantom_cjk_hangul = text.chars().any(|c| {
            let u = c as u32;
            (0xAC00..=0xD7AF).contains(&u) // Hangul syllables
                || (0x4E00..=0x9FFF).contains(&u) // CJK unified
                || (0x3040..=0x30FF).contains(&u) // Hiragana/Katakana
        });
        if has_phantom_cjk_hangul {
            return true;
        }
    }
    false
}

#[derive(Clone)]
pub struct VoiceController {
    session_active: Arc<AtomicBool>,
    live_cfg: Arc<Mutex<AiConfig>>,
    events: Arc<Mutex<VecDeque<SpeechUiEvent>>>,
}

impl VoiceController {
    pub fn new() -> Self {
        Self {
            session_active: Arc::new(AtomicBool::new(false)),
            live_cfg: Arc::new(Mutex::new(AiConfig::default())),
            events: Arc::new(Mutex::new(VecDeque::new())),
        }
    }

    pub fn update_config(&self, cfg: AiConfig) {
        if let Ok(mut g) = self.live_cfg.lock() {
            *g = cfg;
        }
    }

    pub fn is_session_active(&self) -> bool {
        self.session_active.load(Ordering::SeqCst)
    }

    pub fn stop_all(&self) {
        self.session_active.store(false, Ordering::SeqCst);
    }

    pub fn drain_events(&self) -> Vec<SpeechUiEvent> {
        if let Ok(mut g) = self.events.lock() {
            g.drain(..).collect()
        } else {
            Vec::new()
        }
    }

    fn emit(&self, owner: HWND, msg: u32, ev: SpeechUiEvent) {
        if let Ok(mut g) = self.events.lock() {
            g.push_back(ev);
        }
        unsafe {
            let _ = PostMessageW(owner, msg, WPARAM(0), LPARAM(0));
        }
    }

    /// Starts (or keeps running) a continuous 16 kHz PCM stream with local VAD + 0.8s pre-roll.
    /// Zero API calls happen while silent; spoken utterances are transcribed via Groq Whisper Turbo.
    pub fn ensure_continuous_session(&self, owner_hwnd: HWND, notify_msg: u32, cfg: AiConfig) {
        self.update_config(cfg);
        if self.session_active.swap(true, Ordering::SeqCst) {
            return;
        }
        let vc = self.clone();
        let owner_raw = owner_hwnd.0 as isize;
        std::thread::spawn(move || {
            let owner = HWND(owner_raw as *mut std::ffi::c_void);
            run_continuous_audio_loop(&vc, owner, notify_msg);
            vc.session_active.store(false, Ordering::SeqCst);
        });
    }
}

fn run_continuous_audio_loop(vc: &VoiceController, owner: HWND, notify_msg: u32) {
    unsafe {
        let wfx = WAVEFORMATEX {
            wFormatTag: 1, // WAVE_FORMAT_PCM
            nChannels: 1,
            nSamplesPerSec: SAMPLE_RATE,
            nAvgBytesPerSec: SAMPLE_RATE * 2,
            nBlockAlign: 2,
            wBitsPerSample: 16,
            cbSize: 0,
        };
        let mut hwi = HWAVEIN::default();
        if waveInOpen(Some(&mut hwi), WAVE_MAPPER, &wfx, 0, 0, CALLBACK_NULL) != 0
            || hwi.is_invalid()
        {
            eprintln!("[Neo][Mic] ERROR: waveInOpen(WAVE_MAPPER) failed; microphone unavailable.");
            vc.emit(
                owner,
                notify_msg,
                SpeechUiEvent::Error("Microphone unavailable; use typed prompt.".into()),
            );
            return;
        }

        let mut bufs = [
            vec![0i16; CHUNK_SAMPLES],
            vec![0i16; CHUNK_SAMPLES],
            vec![0i16; CHUNK_SAMPLES],
        ];
        let mut hdrs = [WAVEHDR::default(), WAVEHDR::default(), WAVEHDR::default()];
        for i in 0..3 {
            hdrs[i].lpData = windows::core::PSTR(bufs[i].as_mut_ptr() as *mut u8);
            hdrs[i].dwBufferLength = (CHUNK_SAMPLES * 2) as u32;
            let _ = waveInPrepareHeader(hwi, &mut hdrs[i], size_of::<WAVEHDR>() as u32);
            let _ = waveInAddBuffer(hwi, &mut hdrs[i], size_of::<WAVEHDR>() as u32);
        }

        if waveInStart(hwi) != 0 {
            eprintln!("[Neo][Mic] ERROR: waveInStart failed.");
            let _ = waveInClose(hwi);
            vc.emit(
                owner,
                notify_msg,
                SpeechUiEvent::Error("Could not start microphone capture.".into()),
            );
            return;
        }
        eprintln!("[Neo][Mic] Capture started (16kHz mono PCM, adaptive VAD min={MIN_VAD_RMS_THRESHOLD:.3})");

        let client = LlmClient::new().ok();
        let mut preroll = PreRollRingBuffer::new(PREROLL_MAX_SAMPLES);
        let mut captured = Vec::<i16>::with_capacity(SAMPLE_RATE as usize * 5);
        let mut consecutive_voiced = 0u32;
        let mut voiced_chunks = 0u32;
        let mut warmup_chunks = 4u32;
        let mut speech_started = false;
        let mut playback_utterance = false;
        let voice_barge_in_override = std::env::var_os("NEO_VOICE_BARGE_IN").map(|v| v == "1");
        let mut speech_started_at = Instant::now();
        let mut last_voice_at = Instant::now();
        let mut last_level_at = Instant::now();
        let mut last_heartbeat_at = Instant::now();
        let mut heartbeat_peak_rms: f32 = 0.0;
        let mut noise_floor_rms: f32 = 0.010;
        let mut groq_model_cooldowns: HashMap<String, Instant> = HashMap::new();
        let mut or_audio_cooldown_until: Option<Instant> = None;
        let mut cached_or_audio_models: Option<Vec<String>> = None;
        let silence_override = std::env::var("NEO_VAD_SILENCE_MS")
            .ok()
            .and_then(|value| value.parse::<u64>().ok())
            .map(|value| value.clamp(350, 2000));
        let whisper_override = std::env::var("NEO_WHISPER_MODEL")
            .ok()
            .filter(|value| matches!(value.as_str(), "whisper-large-v3" | "whisper-large-v3-turbo"));
        eprintln!(
            "[Neo][Mic] Overrides | silence_ms={silence_override:?} whisper_model={whisper_override:?}"
        );

        while vc.session_active.load(Ordering::SeqCst) {
            let cfg_check = vc
                .live_cfg
                .lock()
                .map(|c| c.clone())
                .unwrap_or_default();

            let mut any_done = false;
            for i in 0..3 {
                if (hdrs[i].dwFlags & WHDR_DONE) != 0 {
                    any_done = true;
                    let playing = super::tts::is_playing();
                    if playing && !voice_barge_in_override.unwrap_or(cfg_check.voice_barge_in) {
                        if speech_started {
                            vc.emit(owner, notify_msg, SpeechUiEvent::ListeningEnded);
                        }
                        speech_started = false;
                        consecutive_voiced = 0;
                        voiced_chunks = 0;
                        captured.clear();
                        preroll.drain_all();
                        hdrs[i].dwFlags &= !WHDR_DONE;
                        hdrs[i].dwBytesRecorded = 0;
                        let _ = waveInAddBuffer(hwi, &mut hdrs[i], size_of::<WAVEHDR>() as u32);
                        continue;
                    }
                    playback_utterance |= playing;
                    let sample_count = (hdrs[i].dwBytesRecorded as usize / 2).min(CHUNK_SAMPLES);
                    let chunk = &bufs[i][..sample_count];
                    let rms = compute_rms_norm(chunk);
                    heartbeat_peak_rms = heartbeat_peak_rms.max(rms);

                    if warmup_chunks > 0 {
                        warmup_chunks -= 1;
                        noise_floor_rms = (noise_floor_rms * 0.7 + rms * 0.3).min(0.025);
                        if warmup_chunks == 0 {
                            eprintln!(
                                "[Neo][Mic] Armed | noise_floor={noise_floor_rms:.4} threshold={:.4}",
                                adaptive_vad_threshold(noise_floor_rms)
                            );
                        }
                        hdrs[i].dwFlags &= !WHDR_DONE;
                        hdrs[i].dwBytesRecorded = 0;
                        let _ = waveInAddBuffer(hwi, &mut hdrs[i], size_of::<WAVEHDR>() as u32);
                        continue;
                    }

                    let vad_threshold = adaptive_vad_threshold(noise_floor_rms);
                    if !speech_started && last_heartbeat_at.elapsed() >= Duration::from_secs(3) {
                        eprintln!(
                            "[Neo][Mic] Listening standby | peak_rms={heartbeat_peak_rms:.4} noise_floor={noise_floor_rms:.4} threshold={vad_threshold:.4}"
                        );
                        heartbeat_peak_rms = 0.0;
                        last_heartbeat_at = Instant::now();
                    }

                    if rms > vad_threshold {
                        consecutive_voiced += 1;
                        voiced_chunks += 1;
                        last_voice_at = Instant::now();
                    } else {
                        consecutive_voiced = 0;
                        if !speech_started {
                            voiced_chunks = 0;
                            if rms < MIN_VAD_RMS_THRESHOLD {
                                noise_floor_rms = (noise_floor_rms * 0.96 + rms * 0.04).min(0.025);
                            }
                        }
                    }

                    if !speech_started {
                        preroll.push_slice(chunk);
                        // Require >= 100ms sustained voice above adaptive noise floor before triggering.
                        if consecutive_voiced >= 2 {
                            speech_started = true;
                            speech_started_at = Instant::now();
                            captured.clear();
                            captured.extend(preroll.drain_all());
                            eprintln!(
                                "[Neo][Mic] Speech onset (rms={rms:.4} > threshold={vad_threshold:.4})"
                            );
                            vc.emit(owner, notify_msg, SpeechUiEvent::ListeningStarted);
                            vc.emit(owner, notify_msg, SpeechUiEvent::Level(rms));
                        }
                    } else {
                        captured.extend_from_slice(chunk);
                        if last_level_at.elapsed() >= Duration::from_millis(50) {
                            last_level_at = Instant::now();
                            vc.emit(owner, notify_msg, SpeechUiEvent::Level(rms));
                        }

                        let silence_ms = if playback_utterance {
                            350
                        } else {
                            silence_override.unwrap_or(cfg_check.vad_silence_ms.clamp(350, 2000))
                        };
                        let done_silence = last_voice_at.elapsed() >= Duration::from_millis(silence_ms);
                        let hit_max_len = speech_started_at.elapsed() >= Duration::from_secs(12);
                        if done_silence || hit_max_len {
                            speech_started = false;
                            consecutive_voiced = 0;
                            let enough_speech =
                                voiced_chunks >= 3 && captured.len() >= (SAMPLE_RATE as usize / 4);
                            let total_voiced = voiced_chunks;
                            voiced_chunks = 0;
                            let stop_only = std::mem::take(&mut playback_utterance);
                            vc.emit(owner, notify_msg, SpeechUiEvent::ListeningEnded);

                            if enough_speech {
                                let trace = super::trace::Trace::new(speech_started_at);
                                trace.log("speech_endpoint", format_args!("samples={} voiced_chunks={total_voiced} silence_ms={}", captured.len(), last_voice_at.elapsed().as_millis()));
                                let _trace = trace.enter("transcription_finished");
                                let dur_s = captured.len() as f32 / SAMPLE_RATE as f32;
                                let pcm_upload = std::mem::take(&mut captured);
                                let wav = encode_pcm16_to_wav(&pcm_upload, SAMPLE_RATE);
                                eprintln!(
                                    "[Neo][STT] Captured {dur_s:.2}s ({} bytes WAV, {total_voiced} voiced chunks)",
                                    wav.len()
                                );
                                match transcribe_with_fallback(
                                    client.as_ref(),
                                    &cfg_check,
                                    whisper_override.as_deref(),
                                    &wav,
                                    &mut groq_model_cooldowns,
                                    &mut or_audio_cooldown_until,
                                    &mut cached_or_audio_models,
                                ) {
                                    Ok((engine, text)) => {
                                        trace.log("transcription_result", format_args!("ok=true engine={engine:?}"));
                                        if stop_only && !super::agent::is_local_stop_command(&text) {
                                            eprintln!("[Neo][STT] Ignored non-stop speech captured during playback.");
                                        } else if is_whisper_noise_hallucination(
                                            &text,
                                            &cfg_check.speech_language,
                                        ) {
                                            eprintln!(
                                                "[Neo][STT] ({engine}) Discarded hallucination/empty: \"{text}\""
                                            );
                                        } else {
                                            eprintln!("[Neo][STT] ({engine}) Transcript: \"{text}\"");
                                            vc.emit(
                                                owner,
                                                notify_msg,
                                                SpeechUiEvent::Transcript(text, trace),
                                            );
                                        }
                                    }
                                    Err(err) => {
                                        trace.log("transcription_result", format_args!("ok=false"));
                                        eprintln!("[Neo][STT] Transcription failed: {err}");
                                        vc.emit(
                                            owner,
                                            notify_msg,
                                            SpeechUiEvent::Error(err),
                                        );
                                    }
                                }
                                // Flush stale buffered audio recorded during STT call.
                                preroll.drain_all();
                            } else {
                                eprintln!(
                                    "[Neo][Mic] Ignored short/quiet burst (voiced_chunks={total_voiced}, samples={})",
                                    captured.len()
                                );
                                captured.clear();
                            }
                        }
                    }

                    if !speech_started && consecutive_voiced == 0 {
                        playback_utterance = false;
                    }
                    hdrs[i].dwFlags &= !WHDR_DONE;
                    hdrs[i].dwBytesRecorded = 0;
                    let _ = waveInAddBuffer(hwi, &mut hdrs[i], size_of::<WAVEHDR>() as u32);
                }
            }
            if !any_done {
                std::thread::sleep(Duration::from_millis(15));
            }
        }

        let _ = waveInStop(hwi);
        let _ = waveInReset(hwi);
        for i in 0..3 {
            let _ = waveInUnprepareHeader(hwi, &mut hdrs[i], size_of::<WAVEHDR>() as u32);
        }
        let _ = waveInClose(hwi);
        eprintln!("[Neo][Mic] Capture stopped cleanly.");
    }
}

pub fn parse_groq_cooldown_secs(err: &str) -> u64 {
    let lower = err.to_ascii_lowercase();
    let Some(idx) = lower.find("try again in ") else {
        return 60;
    };
    let rest = &lower[idx + "try again in ".len()..];
    let mut total_secs: f64 = 0.0;
    let mut num_buf = String::new();
    for ch in rest.chars() {
        if ch.is_ascii_digit() || ch == '.' {
            num_buf.push(ch);
        } else if !num_buf.is_empty() {
            let val = num_buf.parse::<f64>().unwrap_or(0.0);
            num_buf.clear();
            match ch {
                'h' => total_secs += val * 3600.0,
                'm' => total_secs += val * 60.0,
                's' => total_secs += val,
                _ => break,
            }
        } else {
            break;
        }
    }
    if total_secs <= 0.0 {
        60
    } else {
        (total_secs.ceil() as u64).clamp(15, 1800)
    }
}

fn transcribe_with_fallback(
    client: Option<&LlmClient>,
    cfg: &AiConfig,
    whisper_override: Option<&str>,
    wav: &[u8],
    groq_model_cooldowns: &mut HashMap<String, Instant>,
    or_audio_cooldown_until: &mut Option<Instant>,
    cached_or_audio_models: &mut Option<Vec<String>>,
) -> Result<(&'static str, String), String> {
    let mut errors: Vec<String> = Vec::new();
    let lang_opt = if cfg.speech_language.eq_ignore_ascii_case("auto") {
        None
    } else {
        Some(cfg.speech_language.as_str())
    };
    let prompt_hint = if lang_opt == Some("en") {
        WHISPER_EN_PROMPT
    } else {
        WHISPER_MULTI_PROMPT
    };

    // Tier 1: Groq Whisper (per-model cooldown so turbo hitting 429 doesn't disable whisper-large-v3).
    let groq_key = cfg.resolve_groq_key();
    if let (Some(c), false) = (client, groq_key.is_empty()) {
        let primary = whisper_override.unwrap_or(&cfg.whisper_model);
        let mut groq_models = vec![primary];
        if primary != "whisper-large-v3" {
            groq_models.push("whisper-large-v3");
        } else if whisper_override.is_some() {
            groq_models.push("whisper-large-v3-turbo");
        }
        let now = Instant::now();
        for model in groq_models {
            let ready = groq_model_cooldowns
                .get(model)
                .map(|until| now >= *until)
                .unwrap_or(true);
            if !ready {
                continue;
            }
            eprintln!("[Neo][STT] Trying Groq {model}...");
            match c.transcribe_wav(
                &cfg.audio_endpoint,
                &groq_key,
                model,
                prompt_hint,
                lang_opt,
                wav,
            ) {
                Ok(text) => return Ok(("Groq Whisper", text)),
                Err(e) => {
                    eprintln!("[Neo][STT] Groq {model} error: {e}");
                    let is_limit = e.contains("429") || e.to_ascii_lowercase().contains("rate limit");
                    errors.push(format!("Groq({model}): {e}"));
                    if !is_limit {
                        break;
                    }
                    let secs = parse_groq_cooldown_secs(&e);
                    groq_model_cooldowns.insert(model.to_owned(), Instant::now() + Duration::from_secs(secs));
                }
            }
        }
    }

    // Tier 2: OpenRouter free audio-capable models via `input_audio`.
    let or_key = cfg.resolve_openrouter_key();
    let or_ready = or_audio_cooldown_until
        .map(|until| Instant::now() >= until)
        .unwrap_or(true);
    if let (Some(c), false, true) = (client, or_key.is_empty(), or_ready) {
        let models = match cached_or_audio_models {
            Some(list) => list.clone(),
            None => match c.list_free_audio_models(OPENROUTER_CHAT_URL, &or_key) {
                Ok(list) => {
                    eprintln!("[Neo][STT] OpenRouter free audio models: {list:?}");
                    *cached_or_audio_models = Some(list.clone());
                    list
                }
                Err(e) => {
                    eprintln!("[Neo][STT] OpenRouter model list error: {e}");
                    *cached_or_audio_models = Some(Vec::new());
                    Vec::new()
                }
            },
        };
        let audio_prompt = "Transcribe the spoken voice command verbatim. Output ONLY the words spoken.";
        let mut hit_402 = false;
        let mut tried_any = false;
        for model in models.into_iter().take(2) {
            tried_any = true;
            eprintln!("[Neo][STT] Trying OpenRouter audio model {model}...");
            match c.transcribe_wav_via_chat(OPENROUTER_CHAT_URL, &or_key, &model, audio_prompt, wav) {
                Ok(text) => return Ok(("OpenRouter Audio", text)),
                Err(e) => {
                    eprintln!("[Neo][STT] OpenRouter audio {model} error: {e}");
                    if e.contains("402") {
                        hit_402 = true;
                        break;
                    }
                    errors.push(format!("OpenRouter({model}): {e}"));
                }
            }
        }
        if hit_402 {
            *or_audio_cooldown_until = Some(Instant::now() + Duration::from_secs(1800));
        } else if !tried_any || !errors.is_empty() {
            *or_audio_cooldown_until = Some(Instant::now() + Duration::from_secs(180));
        }
    }

    // Tier 3: Windows built-in offline SAPI5 dictation on the already-captured WAV.
    eprintln!("[Neo][STT] Trying Windows offline SAPI5 on captured WAV...");
    match transcribe_wav_via_sapi5(wav) {
        Ok(text) if !text.trim().is_empty() => Ok(("Windows SAPI5", text)),
        Ok(_) => {
            eprintln!("[Neo][STT] Windows SAPI5 returned empty (unclear speech or no desktop speech pack).");
            Err(errors.pop().unwrap_or_else(|| "Could not recognize speech.".into()))
        }
        Err(e) => {
            eprintln!("[Neo][STT] Windows SAPI5 error: {e}");
            Err(errors.pop().unwrap_or(e))
        }
    }
}

fn transcribe_wav_via_sapi5(wav: &[u8]) -> Result<String, String> {
    struct TempFileGuard(std::path::PathBuf);
    impl Drop for TempFileGuard {
        fn drop(&mut self) {
            let _ = std::fs::remove_file(&self.0);
        }
    }
    let tmp_path = std::env::temp_dir().join(format!("mac_style_neo_{}.wav", std::process::id()));
    std::fs::write(&tmp_path, wav).map_err(|e| format!("temp wav write: {e}"))?;
    let _guard = TempFileGuard(tmp_path.clone());
    sapi5_transcribe_file(&tmp_path)
}

fn sapi5_transcribe_file(path: &Path) -> Result<String, String> {
    unsafe {
        let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
        let recognizer: ISpRecognizer = CoCreateInstance(&SpInprocRecognizer, None, CLSCTX_ALL)
            .map_err(|e| format!("SpInprocRecognizer: {e}"))?;
        let stream: ISpStream =
            CoCreateInstance(&SpStream, None, CLSCTX_ALL).map_err(|e| format!("SpStream: {e}"))?;
        let wide: Vec<u16> = path
            .as_os_str()
            .to_string_lossy()
            .encode_utf16()
            .chain(Some(0))
            .collect();
        stream
            .BindToFile(PCWSTR(wide.as_ptr()), SPFM_OPEN_READONLY, None, None, 0)
            .map_err(|e| format!("BindToFile: {e}"))?;
        let unknown: IUnknown = stream.cast().map_err(|e| format!("stream cast: {e}"))?;
        recognizer
            .SetInput(&unknown, true)
            .map_err(|e| format!("SetInput: {e}"))?;
        let ctx = recognizer
            .CreateRecoContext()
            .map_err(|e| format!("CreateRecoContext: {e}"))?;
        let interest = (1u64 << (SPEI_END_SR_STREAM.0 as u32))
            | (1u64 << (SPEI_RECOGNITION.0 as u32))
            | (1u64 << (SPEI_RESERVED1.0 as u32))
            | (1u64 << (SPEI_RESERVED2.0 as u32));
        ctx.SetInterest(interest, interest)
            .map_err(|e| format!("SetInterest: {e}"))?;
        ctx.SetNotifyWin32Event()
            .map_err(|e| format!("SetNotifyWin32Event: {e}"))?;
        let grammar = ctx
            .CreateGrammar(0)
            .map_err(|e| format!("CreateGrammar: {e}"))?;
        grammar
            .LoadDictation(PCWSTR::null(), SPLO_STATIC)
            .map_err(|e| format!("LoadDictation (install Windows Speech pack): {e}"))?;
        grammar
            .SetDictationState(SPRS_ACTIVE)
            .map_err(|e| format!("SetDictationState: {e}"))?;

        let mut phrases: Vec<String> = Vec::new();
        let deadline = Instant::now() + Duration::from_secs(6);
        let mut ended = false;
        while !ended && Instant::now() < deadline {
            let _ = ctx.WaitForNotifyEvent(350);
            loop {
                let mut ev = SPEVENT::default();
                let mut fetched = 0u32;
                if ctx.GetEvents(1, &mut ev, &mut fetched).is_err() || fetched == 0 {
                    break;
                }
                let event_id = ev._bitfield & 0xFFFF;
                let param_type = (ev._bitfield >> 16) & 0xFFFF;
                if event_id == SPEI_END_SR_STREAM.0 {
                    ended = true;
                } else if event_id == SPEI_RECOGNITION.0
                    && param_type == SPET_LPARAM_IS_OBJECT.0
                    && ev.lParam.0 != 0
                {
                    let res = ISpRecoResult::from_raw(ev.lParam.0 as *mut c_void);
                    let mut pwstr = PWSTR::null();
                    if res.GetText(0, u32::MAX, true, &mut pwstr, None).is_ok() && !pwstr.is_null()
                    {
                        let len = (0..4096).take_while(|&i| *pwstr.0.add(i) != 0).count();
                        let s = String::from_utf16_lossy(std::slice::from_raw_parts(pwstr.0, len));
                        if !s.trim().is_empty() {
                            phrases.push(s.trim().to_string());
                        }
                        CoTaskMemFree(Some(pwstr.0 as *const c_void));
                    }
                }
            }
        }
        let _ = stream.Close();
        Ok(phrases.join(" "))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn wav_header_and_size_match_pcm_samples() {
        let samples = vec![0i16; 1600]; // 0.1s at 16kHz
        let wav = encode_pcm16_to_wav(&samples, 16_000);
        assert_eq!(&wav[0..4], b"RIFF");
        assert_eq!(&wav[8..12], b"WAVE");
        assert_eq!(wav.len(), 44 + 3200);
    }

    #[test]
    fn preroll_ring_buffer_caps_at_capacity() {
        let mut ring = PreRollRingBuffer::new(4);
        ring.push_slice(&[1, 2, 3]);
        ring.push_slice(&[4, 5, 6]);
        let drained = ring.drain_all();
        assert_eq!(drained, vec![3, 4, 5, 6]);
    }

    #[test]
    fn wake_word_matching_finds_neo_phrases_without_substring_false_positives() {
        let words = vec!["neo".into(), "hey neo".into(), "listen neo".into()];
        assert!(contains_wake_word("Hey Neo, Chrome kholo", &words));
        assert!(contains_wake_word("Listen Neo search jazz", &words));
        assert!(!contains_wake_word("neon lights look cool", &words));
        assert!(is_sleep_command("Bye Neo"));
    }

    #[test]
    fn english_mode_filters_phantom_cjk_hangul_noise() {
        assert!(is_whisper_noise_hallucination("감사합니다", "en"));
        assert!(is_whisper_noise_hallucination("谢谢", "en"));
        assert!(!is_whisper_noise_hallucination("Open Chrome", "en"));
        assert!(!is_whisper_noise_hallucination("Chrome kholo", "en"));
        assert!(!is_whisper_noise_hallucination("감사합니다", "auto"));
    }

    #[test]
    fn adaptive_vad_raises_threshold_without_locking_out_normal_speech() {
        assert_eq!(adaptive_vad_threshold(0.005), MIN_VAD_RMS_THRESHOLD);
        assert!((adaptive_vad_threshold(0.015) - 0.036).abs() < 0.002);
        assert!((adaptive_vad_threshold(0.20) - 0.060_f32).abs() < 0.001);
    }

    #[test]
    fn parses_groq_cooldown_durations() {
        assert_eq!(
            parse_groq_cooldown_secs("Please try again in 14m24s."),
            864
        );
        assert_eq!(parse_groq_cooldown_secs("Please try again in 6.1s."), 15);
        assert_eq!(parse_groq_cooldown_secs("unknown error"), 60);
    }

    #[test]
    fn sapi5_set_interest_accepts_reserved_flags() {
        let silent = vec![0i16; 8000];
        let wav = encode_pcm16_to_wav(&silent, 16_000);
        if let Err(err) = transcribe_wav_via_sapi5(&wav) {
            assert!(
                !err.contains("SetInterest") && !err.contains("0x80070057"),
                "SAPI5 SetInterest must not reject event mask: {err}"
            );
        }
    }
}
