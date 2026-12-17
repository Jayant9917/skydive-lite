use std::mem::size_of;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

use windows::Win32::UI::Input::KeyboardAndMouse::{
    SendInput, INPUT, INPUT_0, INPUT_KEYBOARD, KEYBDINPUT, KEYEVENTF_KEYUP, VIRTUAL_KEY, VK_F11,
    VK_F5, VK_LWIN, VK_MEDIA_NEXT_TRACK, VK_MEDIA_PLAY_PAUSE, VK_MEDIA_PREV_TRACK,
    VK_VOLUME_DOWN, VK_VOLUME_MUTE, VK_VOLUME_UP,
};
use windows::Win32::UI::WindowsAndMessaging::{
    GetForegroundWindow, ShowWindow, SW_MAXIMIZE, SW_MINIMIZE, SW_RESTORE,
};

use crate::ai::input::{is_foreground_elevated, send_key_combo, send_scroll, send_unicode_text};
use crate::ai::observe::{foreground_window_title, is_sensitive_title};
use crate::system::ai_config::ProviderPreset;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ReflexIntent {
    MaximizeWindow,
    MinimizeWindow,
    RestoreWindow,
    ToggleFullscreen,
    NewTab,
    CloseTab,
    ReopenTab,
    NextTab,
    PrevTab,
    RefreshPage,
    BrowserBack,
    CloseWindow,
    SwitchWindow,
    ScrollDown,
    ScrollUp,
    MediaPlayPause,
    MediaNext,
    MediaPrev,
    VolumeMute,
    VolumeUp,
    VolumeDown,
    IncreaseTextSize,
    DecreaseTextSize,
    SwitchSpeechLanguage {
        speech_lang: &'static str,
        reply_lang: &'static str,
    },
    SwitchProvider(ProviderPreset),
    OpenAppViaStart(String),
}

pub fn parse_local_reflex(raw: &str) -> Option<ReflexIntent> {
    let norm = raw
        .trim()
        .trim_matches(|c: char| !c.is_alphanumeric() && !c.is_whitespace())
        .to_ascii_lowercase();
    if norm.is_empty() {
        return None;
    }

    // Compound or multi-step intents go cleanly to System 2.
    let compound_markers = [
        " and ",
        " then ",
        "youtube",
        "search ",
        "google ",
        "play ",
        "click ",
        "write ",
        "type ",
        "summarize",
        "explain",
        "what is",
        "who is",
        "how to",
    ];
    let exact_media_ok = matches!(
        norm.as_str(),
        "play" | "play video" | "play music" | "pause" | "resume" | "next song" | "previous song"
    );
    if !exact_media_ok && compound_markers.iter().any(|m| norm.contains(m)) {
        return None;
    }

    match norm.as_str() {
        "maximize" | "maximize window" | "maximize tab" | "maximize this" => {
            return Some(ReflexIntent::MaximizeWindow);
        }
        "minimize" | "minimize window" | "minimize this" => {
            return Some(ReflexIntent::MinimizeWindow);
        }
        "restore" | "restore window" | "unmaximize" => return Some(ReflexIntent::RestoreWindow),
        "fullscreen" | "full screen" | "exit fullscreen" => {
            return Some(ReflexIntent::ToggleFullscreen);
        }
        "new tab" | "open new tab" => return Some(ReflexIntent::NewTab),
        "close tab" | "close this tab" => return Some(ReflexIntent::CloseTab),
        "reopen tab" | "reopen closed tab" => return Some(ReflexIntent::ReopenTab),
        "next tab" => return Some(ReflexIntent::NextTab),
        "previous tab" | "prev tab" => return Some(ReflexIntent::PrevTab),
        "refresh" | "refresh page" | "reload" | "reload page" => {
            return Some(ReflexIntent::RefreshPage);
        }
        "go back" | "back" => return Some(ReflexIntent::BrowserBack),
        "close window" | "close this window" => return Some(ReflexIntent::CloseWindow),
        "switch window" | "next window" => return Some(ReflexIntent::SwitchWindow),
        "scroll down" => return Some(ReflexIntent::ScrollDown),
        "scroll up" => return Some(ReflexIntent::ScrollUp),
        "play" | "play video" | "play music" | "pause" | "resume" | "play pause" => {
            return Some(ReflexIntent::MediaPlayPause);
        }
        "next track" | "next song" | "skip" | "skip song" => {
            return Some(ReflexIntent::MediaNext);
        }
        "previous track" | "previous song" | "prev song" => return Some(ReflexIntent::MediaPrev),
        "mute" | "unmute" | "mute volume" => return Some(ReflexIntent::VolumeMute),
        "volume up" | "increase volume" => return Some(ReflexIntent::VolumeUp),
        "volume down" | "decrease volume" => return Some(ReflexIntent::VolumeDown),
        "increase text size" | "increase font size" | "bigger text" | "larger text" => {
            return Some(ReflexIntent::IncreaseTextSize);
        }
        "decrease text size" | "decrease font size" | "smaller text" | "reduce text size" => {
            return Some(ReflexIntent::DecreaseTextSize);
        }
        "multilingual mode" | "auto language" | "hindi mode" | "switch to hindi" | "speak hindi" => {
            return Some(ReflexIntent::SwitchSpeechLanguage {
                speech_lang: "auto",
                reply_lang: "user's language",
            });
        }
        "english only" | "english mode" | "switch to english" | "speak english" => {
            return Some(ReflexIntent::SwitchSpeechLanguage {
                speech_lang: "en",
                reply_lang: "English",
            });
        }
        "switch to openrouter" | "use openrouter" | "openrouter mode" => {
            return Some(ReflexIntent::SwitchProvider(ProviderPreset::OpenRouter));
        }
        "switch to groq" | "use groq" | "groq mode" => {
            return Some(ReflexIntent::SwitchProvider(ProviderPreset::Groq));
        }
        _ => {}
    }

    for prefix in ["open ", "launch ", "start "] {
        if let Some(rest) = norm.strip_prefix(prefix) {
            let app = rest.trim();
            let app = app.strip_suffix(" in my local pc").unwrap_or(app);
            let app = match app {
                "vscode" | "vs code" | "v s code" | "virtual studio code" => "visual studio code",
                "braid" | "brave browser" => "brave",
                _ => app,
            };
            if !app.is_empty() && app.split_whitespace().count() <= 3 {
                return Some(ReflexIntent::OpenAppViaStart(app.to_string()));
            }
        }
    }

    None
}

fn send_single_vk(vk: VIRTUAL_KEY) {
    let inputs = [
        INPUT {
            r#type: INPUT_KEYBOARD,
            Anonymous: INPUT_0 {
                ki: KEYBDINPUT {
                    wVk: vk,
                    ..Default::default()
                },
            },
        },
        INPUT {
            r#type: INPUT_KEYBOARD,
            Anonymous: INPUT_0 {
                ki: KEYBDINPUT {
                    wVk: vk,
                    dwFlags: KEYEVENTF_KEYUP,
                    ..Default::default()
                },
            },
        },
    ];
    unsafe {
        let _ = SendInput(&inputs, size_of::<INPUT>() as i32);
    }
}

/// Launches known apps directly and uses Start search for other app names.
pub fn execute_open_app_via_start(app_name: &str, abort: &Arc<AtomicBool>) -> String {
    if abort.load(Ordering::SeqCst) {
        return "aborted.".into();
    }
    if is_foreground_elevated() {
        return "blocked: foreground window is elevated (Admin/UAC).".into();
    }
    let normalized = app_name.trim().to_ascii_lowercase();
    let direct_launch = match normalized.as_str() {
        "visual studio code" => Some(("Visual Studio Code", [
            ("LOCALAPPDATA", r"Programs\Microsoft VS Code\Code.exe"),
            ("ProgramFiles", r"Microsoft VS Code\Code.exe"),
            ("ProgramFiles(x86)", r"Microsoft VS Code\Code.exe"),
        ])),
        "brave" | "brave browser" => Some(("Brave", [
            ("LOCALAPPDATA", r"BraveSoftware\Brave-Browser\Application\brave.exe"),
            ("ProgramFiles", r"BraveSoftware\Brave-Browser\Application\brave.exe"),
            ("ProgramFiles(x86)", r"BraveSoftware\Brave-Browser\Application\brave.exe"),
        ])),
        _ => None,
    };
    if let Some((name, locations)) = direct_launch {
        for (variable, executable) in locations {
            if let Some(root) = std::env::var_os(variable) {
                let path = std::path::PathBuf::from(root).join(executable);
                if path.is_file() {
                    return match std::process::Command::new(path).spawn() {
                        Ok(_) => format!("Started {name}."),
                        Err(err) => format!("Could not start {name}: {err}"),
                    };
                }
            }
        }
        return format!("Could not find {name} in the standard install locations.");
    }
    let before_title = foreground_window_title();
    send_single_vk(VK_LWIN);
    std::thread::sleep(Duration::from_millis(320));
    if abort.load(Ordering::SeqCst) {
        return "aborted.".into();
    }
    send_unicode_text(app_name, false);
    std::thread::sleep(Duration::from_millis(260));
    if abort.load(Ordering::SeqCst) {
        return "aborted.".into();
    }
    send_unicode_text("", true);

    // Wait up to 1.8s until a new foreground window appears.
    let start = Instant::now();
    while start.elapsed() < Duration::from_millis(1800) {
        if abort.load(Ordering::SeqCst) {
            return "aborted.".into();
        }
        std::thread::sleep(Duration::from_millis(120));
        let now_title = foreground_window_title();
        if !now_title.is_empty()
            && now_title != before_title
            && !now_title.eq_ignore_ascii_case("Search")
            && !now_title.eq_ignore_ascii_case("Start")
        {
            std::thread::sleep(Duration::from_millis(180));
            return format!("Opened '{app_name}' via Start Menu (window: '{now_title}').");
        }
    }
    let final_title = foreground_window_title();
    format!("Launched '{app_name}' via Start Menu (foreground: '{final_title}').")
}

/// Focuses the browser address bar with Ctrl+L, types URL, and submits Enter.
pub fn execute_navigate_in_browser(url: &str, abort: &Arc<AtomicBool>) -> String {
    if is_foreground_elevated() {
        return "blocked: foreground window is elevated (Admin/UAC).".into();
    }
    let fg_title = foreground_window_title();
    if is_sensitive_title(&fg_title) {
        return "blocked: sensitive window active.".into();
    }
    send_key_combo(&["Ctrl".into(), "L".into()]);
    std::thread::sleep(Duration::from_millis(120));
    if abort.load(Ordering::SeqCst) {
        return "aborted.".into();
    }
    send_unicode_text(url, true);
    std::thread::sleep(Duration::from_millis(900));
    let new_title = foreground_window_title();
    format!("Navigated to '{url}' (window: '{new_title}').")
}

pub fn execute_window_or_input_reflex(
    intent: &ReflexIntent,
    abort: &Arc<AtomicBool>,
) -> Option<String> {
    match intent {
        ReflexIntent::MaximizeWindow => {
            unsafe {
                let fg = GetForegroundWindow();
                if !fg.0.is_null() {
                    let _ = ShowWindow(fg, SW_MAXIMIZE);
                }
            }
            Some("Maximized window.".into())
        }
        ReflexIntent::MinimizeWindow => {
            unsafe {
                let fg = GetForegroundWindow();
                if !fg.0.is_null() {
                    let _ = ShowWindow(fg, SW_MINIMIZE);
                }
            }
            Some("Minimized window.".into())
        }
        ReflexIntent::RestoreWindow => {
            unsafe {
                let fg = GetForegroundWindow();
                if !fg.0.is_null() {
                    let _ = ShowWindow(fg, SW_RESTORE);
                }
            }
            Some("Restored window.".into())
        }
        ReflexIntent::ToggleFullscreen => {
            send_single_vk(VK_F11);
            Some("Toggled fullscreen.".into())
        }
        ReflexIntent::NewTab => {
            send_key_combo(&["Ctrl".into(), "T".into()]);
            Some("Opened a new tab.".into())
        }
        ReflexIntent::CloseTab => {
            send_key_combo(&["Ctrl".into(), "W".into()]);
            Some("Closed tab.".into())
        }
        ReflexIntent::ReopenTab => {
            send_key_combo(&["Ctrl".into(), "Shift".into(), "T".into()]);
            Some("Reopened closed tab.".into())
        }
        ReflexIntent::NextTab => {
            send_key_combo(&["Ctrl".into(), "Tab".into()]);
            Some("Switched to next tab.".into())
        }
        ReflexIntent::PrevTab => {
            send_key_combo(&["Ctrl".into(), "Shift".into(), "Tab".into()]);
            Some("Switched to previous tab.".into())
        }
        ReflexIntent::RefreshPage => {
            send_single_vk(VK_F5);
            Some("Refreshed page.".into())
        }
        ReflexIntent::BrowserBack => {
            send_key_combo(&["Alt".into(), "Left".into()]);
            Some("Went back.".into())
        }
        ReflexIntent::CloseWindow => {
            send_key_combo(&["Alt".into(), "F4".into()]);
            Some("Closed window.".into())
        }
        ReflexIntent::SwitchWindow => {
            send_key_combo(&["Alt".into(), "Tab".into()]);
            Some("Switched window.".into())
        }
        ReflexIntent::ScrollDown => {
            send_scroll(-4);
            Some("Scrolled down.".into())
        }
        ReflexIntent::ScrollUp => {
            send_scroll(4);
            Some("Scrolled up.".into())
        }
        ReflexIntent::MediaPlayPause => {
            send_single_vk(VK_MEDIA_PLAY_PAUSE);
            Some("Toggled playback.".into())
        }
        ReflexIntent::MediaNext => {
            send_single_vk(VK_MEDIA_NEXT_TRACK);
            Some("Skipped to next track.".into())
        }
        ReflexIntent::MediaPrev => {
            send_single_vk(VK_MEDIA_PREV_TRACK);
            Some("Went to previous track.".into())
        }
        ReflexIntent::VolumeMute => {
            send_single_vk(VK_VOLUME_MUTE);
            Some("Toggled mute.".into())
        }
        ReflexIntent::VolumeUp => {
            send_single_vk(VK_VOLUME_UP);
            send_single_vk(VK_VOLUME_UP);
            Some("Increased volume.".into())
        }
        ReflexIntent::VolumeDown => {
            send_single_vk(VK_VOLUME_DOWN);
            send_single_vk(VK_VOLUME_DOWN);
            Some("Decreased volume.".into())
        }
        ReflexIntent::OpenAppViaStart(app) => Some(execute_open_app_via_start(app, abort)),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn resolves_brave_transcripts_as_local_browser_launches() {
        for phrase in ["Open Brave", "Open Braid.", "Launch Brave browser"] {
            assert_eq!(
                parse_local_reflex(phrase),
                Some(ReflexIntent::OpenAppViaStart("brave".into()))
            );
        }
    }

    #[test]
    fn resolves_common_vs_code_transcripts() {
        for phrase in [
            "Open VS Code",
            "Open VSCode",
            "Open Virtual Studio Code.",
            "Open Virtual Studio Code in my local PC.",
        ] {
            assert_eq!(
                parse_local_reflex(phrase),
                Some(ReflexIntent::OpenAppViaStart("visual studio code".into()))
            );
        }
    }

    #[test]
    fn recognizes_single_step_reflexes_and_leaves_compound_tasks_for_llm() {
        assert_eq!(
            parse_local_reflex("Maximize window"),
            Some(ReflexIntent::MaximizeWindow)
        );
        assert_eq!(
            parse_local_reflex("Close tab!"),
            Some(ReflexIntent::CloseTab)
        );
        assert_eq!(
            parse_local_reflex("Open Chrome"),
            Some(ReflexIntent::OpenAppViaStart("chrome".into()))
        );
        assert_eq!(
            parse_local_reflex("Switch to OpenRouter"),
            Some(ReflexIntent::SwitchProvider(ProviderPreset::OpenRouter))
        );
        assert_eq!(
            parse_local_reflex("Increase text size"),
            Some(ReflexIntent::IncreaseTextSize)
        );
        assert_eq!(
            parse_local_reflex("Open Chrome and go to YouTube to play lo-fi beats"),
            None
        );
    }
}
