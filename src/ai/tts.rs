use std::{
    fs,
    io::Write,
    os::windows::process::CommandExt,
    path::PathBuf,
    process::{Child, Command, Stdio},
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc, Mutex,
    },
    thread,
    time::{Duration, Instant},
};

use windows::{
    core::{HSTRING, PCWSTR},
    Win32::Media::Audio::{PlaySoundW, SND_ASYNC, SND_FILENAME, SND_NODEFAULT},
};

static PIPER: Mutex<Option<Child>> = Mutex::new(None);
static PLAYING: AtomicBool = AtomicBool::new(false);
const POLL: Duration = Duration::from_millis(20);

const PIPER_WORKER: &str = r#"
import json
import os
import sys
import wave
from piper_tts import PiperVoice

voice = PiperVoice.load(sys.argv[1])
for line in sys.stdin.buffer:
    text, path = json.loads(line)
    pending = path + ".part"
    with wave.open(pending, "wb") as output:
        voice.synthesize_wav(text, output)
    os.replace(pending, path)
"#;

pub fn prewarm() {
    let _ = thread::Builder::new()
        .name("neo-tts-warmup".into())
        .spawn(|| {
            if let Ok(mut worker) = PIPER.try_lock() {
                if worker.is_none() {
                    match start_piper() {
                        Ok(child) => *worker = Some(child),
                        Err(err) => eprintln!("[Neo][TTS] {err}"),
                    }
                }
            }
        });
}

pub fn is_playing() -> bool {
    PLAYING.load(Ordering::Acquire)
}

#[derive(Default)]
pub struct SpeechOutput {
    cancelled: Option<Arc<AtomicBool>>,
}

impl SpeechOutput {
    pub fn speak(&mut self, text: &str, trace: Option<super::trace::Trace>) {
        self.stop();
        let text = text.trim().replace('\0', "");
        if text.is_empty() {
            return;
        }
        let cancelled = Arc::new(AtomicBool::new(false));
        self.cancelled = Some(cancelled.clone());
        if let Err(err) = thread::Builder::new()
            .name("neo-tts".into())
            .spawn(move || {
                let Ok(mut worker) = PIPER.lock() else {
                    return;
                };
                for (i, segment) in text
                    .split_inclusive(['.', '!', '?', '\n'])
                    .filter(|s| s.chars().any(char::is_alphanumeric))
                    .enumerate()
                {
                    if cancelled.load(Ordering::Acquire) {
                        break;
                    }
                    let segment = segment.trim();
                    if segment.is_empty() {
                        continue;
                    }
                    if let Err(err) = synthesize_and_play(
                        &mut worker,
                        segment,
                        &cancelled,
                        if i == 0 { trace } else { None },
                    ) {
                        eprintln!("[Neo][TTS] {err}");
                        break;
                    }
                }
            })
        {
            eprintln!("[Neo][TTS] Could not start worker: {err}");
        }
    }

    pub fn stop(&mut self) {
        if let Some(cancelled) = self.cancelled.take() {
            cancelled.store(true, Ordering::Release);
        }
    }
}

impl Drop for SpeechOutput {
    fn drop(&mut self) {
        self.stop();
    }
}

fn piper_paths() -> (PathBuf, PathBuf, PathBuf) {
    let home = std::env::var_os("NEO_PIPER_DIR")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from(r"C:\Piper"));
    let model = std::env::var_os("NEO_PIPER_MODEL")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("en_US-ljspeech-high.onnx"));
    let model = home.join(model);
    let python = home.join(r".venv\Scripts\python.exe");
    (home, model, python)
}

pub fn piper_files_present() -> bool {
    let (_, model, python) = piper_paths();
    python.is_file() && model.is_file() && model.with_extension("onnx.json").is_file()
}

fn start_piper() -> Result<Child, String> {
    let (home, model, python) = piper_paths();
    if !python.is_file() || !model.is_file() {
        return Err(format!(
            "Piper Python or voice model missing in {}",
            home.display()
        ));
    }

    Command::new(python)
        .current_dir(&home)
        .args(["-c", PIPER_WORKER])
        .arg(model)
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .creation_flags(0x08000000) // CREATE_NO_WINDOW
        .spawn()
        .map_err(|e| format!("Could not launch Piper: {e}"))
}

fn stop_worker(worker: &mut Option<Child>) {
    if let Some(mut child) = worker.take() {
        let _ = child.kill();
        let _ = child.wait();
    }
}

fn synthesize_and_play(
    worker: &mut Option<Child>,
    text: &str,
    cancelled: &AtomicBool,
    trace: Option<super::trace::Trace>,
) -> Result<(), String> {
    let started_at = Instant::now();
    if worker.is_none() {
        *worker = Some(start_piper()?);
    }
    let wav =
        TempWav(std::env::temp_dir().join(format!("mac-style-neo-tts-{}.wav", std::process::id())));
    fs::remove_file(&wav.0)
        .or_else(|err| {
            if err.kind() == std::io::ErrorKind::NotFound {
                Ok(())
            } else {
                Err(err)
            }
        })
        .map_err(|err| format!("Could not clear stale Piper audio: {err}"))?;
    let mut request = serde_json::to_vec(&(text.chars().take(2_000).collect::<String>(), &wav.0))
        .map_err(|err| format!("Could not encode Piper request: {err}"))?;
    request.push(b'\n');
    let child = worker.as_mut().expect("Piper worker started");
    let sent = child
        .stdin
        .as_mut()
        .expect("Piper stdin is piped")
        .write_all(&request);
    if let Err(err) = sent {
        stop_worker(worker);
        return Err(format!("Could not send text to Piper: {err}"));
    }
    let deadline = Instant::now() + Duration::from_secs(60);
    loop {
        if cancelled.load(Ordering::Acquire) || Instant::now() >= deadline {
            stop_worker(worker);
            return if cancelled.load(Ordering::Acquire) {
                Ok(())
            } else {
                Err("Piper synthesis timed out.".into())
            };
        }
        if wav.0.is_file() {
            break;
        }
        match child.try_wait() {
            Ok(Some(status)) => {
                *worker = None;
                return Err(format!("Piper exited with {status}."));
            }
            Ok(None) => thread::sleep(POLL),
            Err(err) => {
                stop_worker(worker);
                return Err(format!("Could not wait for Piper: {err}"));
            }
        }
    }
    let bytes = fs::read(&wav.0).map_err(|e| format!("Could not read Piper audio: {e}"))?;
    let duration = wav_duration(&bytes).ok_or("Invalid Piper WAV output.")?;
    if cancelled.load(Ordering::Acquire) {
        return Ok(());
    }
    PLAYING.store(true, Ordering::Release);
    let path = HSTRING::from(wav.0.as_os_str());
    let started = unsafe { PlaySoundW(&path, None, SND_FILENAME | SND_ASYNC | SND_NODEFAULT) };
    if started.as_bool() {
        if let Some(trace) = trace {
            trace.log(
                "first_audio_started",
                format_args!("synthesis_ms={}", started_at.elapsed().as_millis()),
            );
        }
        eprintln!(
            "[Neo][TTS] Playback started after {} ms",
            started_at.elapsed().as_millis()
        );
        let until = Instant::now() + duration + Duration::from_millis(150);
        while !cancelled.load(Ordering::Acquire) && Instant::now() < until {
            thread::sleep(POLL);
        }
        unsafe {
            let _ = PlaySoundW(PCWSTR::null(), None, SND_ASYNC);
        }
    }
    PLAYING.store(false, Ordering::Release);
    if started.as_bool() {
        Ok(())
    } else {
        Err("Windows could not play Piper audio.".into())
    }
}

struct TempWav(PathBuf);

impl Drop for TempWav {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.0);
        let _ = fs::remove_file(self.0.with_extension("wav.part"));
    }
}

fn wav_duration(bytes: &[u8]) -> Option<Duration> {
    if bytes.get(..4)? != b"RIFF" || bytes.get(8..12)? != b"WAVE" {
        return None;
    }
    let mut chunks = bytes.get(12..)?;
    let mut byte_rate = 0;
    while let Some(header) = chunks.get(..8) {
        let size = u32::from_le_bytes(header[4..8].try_into().ok()?) as usize;
        let data = chunks.get(8..)?.get(..size)?;
        match &header[..4] {
            b"fmt " => byte_rate = u32::from_le_bytes(data.get(8..12)?.try_into().ok()?),
            b"data" if byte_rate != 0 && size != 0 => {
                return Some(Duration::from_secs_f64(size as f64 / f64::from(byte_rate)));
            }
            _ => {}
        }
        chunks = chunks.get(8 + size + size % 2..)?;
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_pcm_duration_and_rejects_truncated_audio() {
        let bytes = crate::ai::speech::encode_pcm16_to_wav(&[0; 800], 16_000);
        assert_eq!(wav_duration(&bytes), Some(Duration::from_millis(50)));
        assert_eq!(wav_duration(&bytes[..bytes.len() - 1]), None);
    }
}
