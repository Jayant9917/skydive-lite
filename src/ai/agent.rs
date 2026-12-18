use std::collections::VecDeque;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, Mutex, OnceLock};

use windows::Win32::Foundation::{HWND, LPARAM, POINT, WPARAM};
use windows::Win32::UI::WindowsAndMessaging::PostMessageW;

use crate::ai::cursor::set_cursor_active;
use crate::ai::input::ScopedTakeoverGuard;
use crate::ai::llm::{ChatMessage, ChatRequest, LlmClient, MessageContent};
use crate::ai::observe::{capture_observation, dhash_distance, CaptureSurface};
use crate::ai::skills::{execute_window_or_input_reflex, parse_local_reflex, ReflexIntent};
use crate::ai::tools::{execute_tool_call, tool_definitions, ToolEvent};
use crate::ai::widget::{WidgetAnchor, WidgetKind, WidgetSpec};
use crate::notch::eye_state::AiNotchState;
use crate::system::ai_config::{AiConfig, LlmTarget, ProviderPreset};

const MAX_HISTORY_TURNS: usize = 6;

#[derive(Debug, Clone)]
pub enum AgentUiEvent {
    NotchState(AiNotchState, String),
    CaptureExcluded(bool),
    Tool(ToolEvent),
    SwitchSpeechLanguage {
        speech_lang: &'static str,
        reply_lang: &'static str,
    },
    SwitchProvider(ProviderPreset),
    AdjustReplyFont(f32),
    Finished,
}

#[derive(Clone)]
pub struct AgentCoordinator {
    abort: Arc<AtomicBool>,
    running: Arc<AtomicBool>,
    keep_cursor: Arc<AtomicBool>,
    pending_steer: Arc<Mutex<Option<String>>>,
    history: Arc<Mutex<VecDeque<(String, String)>>>,
    confirm_pair: Arc<(Mutex<Option<bool>>, Condvar)>,
    events: Arc<Mutex<VecDeque<(Option<super::trace::Trace>, AgentUiEvent)>>>,
}

impl AgentCoordinator {
    pub fn new() -> Self {
        Self {
            abort: Arc::new(AtomicBool::new(false)),
            running: Arc::new(AtomicBool::new(false)),
            keep_cursor: Arc::new(AtomicBool::new(false)),
            pending_steer: Arc::new(Mutex::new(None)),
            history: Arc::new(Mutex::new(VecDeque::with_capacity(MAX_HISTORY_TURNS))),
            confirm_pair: Arc::new((Mutex::new(None), Condvar::new())),
            events: Arc::new(Mutex::new(VecDeque::new())),
        }
    }

    pub fn set_keep_cursor_visible(&self, keep: bool) {
        self.keep_cursor.store(keep, Ordering::SeqCst);
    }

    pub fn keep_cursor_visible(&self) -> Arc<AtomicBool> {
        self.keep_cursor.clone()
    }

    pub fn is_running(&self) -> bool {
        self.running.load(Ordering::SeqCst)
    }

    pub fn is_aborted(&self) -> bool {
        self.abort.load(Ordering::SeqCst)
    }

    pub fn clear_history(&self) {
        if let Ok(mut g) = self.history.lock() {
            g.clear();
        }
        if let Ok(mut g) = self.pending_steer.lock() {
            *g = None;
        }
    }

    pub fn push_history(&self, user_cmd: &str, outcome: &str) {
        let trimmed_out = outcome.trim();
        if trimmed_out.is_empty()
            || trimmed_out.starts_with("Error:")
            || trimmed_out.starts_with("aborted")
            || trimmed_out.starts_with("blocked:")
        {
            return;
        }
        if let Ok(mut g) = self.history.lock() {
            if g.len() >= MAX_HISTORY_TURNS {
                g.pop_front();
            }
            let u: String = user_cmd.chars().take(180).collect();
            let a: String = trimmed_out.chars().take(220).collect();
            g.push_back((u, a));
        }
    }

    pub fn history_snapshot(&self) -> Vec<(String, String)> {
        self.history
            .lock()
            .map(|g| g.iter().cloned().collect())
            .unwrap_or_default()
    }

    pub fn request_stop(&self) {
        self.abort.store(true, Ordering::SeqCst);
        self.clear_history();
        let (lock, cvar) = &*self.confirm_pair;
        if let Ok(mut g) = lock.lock() {
            *g = Some(false);
            cvar.notify_all();
        }
    }

    pub fn submit_confirm(&self, allowed: bool) {
        let (lock, cvar) = &*self.confirm_pair;
        if let Ok(mut g) = lock.lock() {
            *g = Some(allowed);
            cvar.notify_all();
        }
    }

    #[allow(dead_code)]
    pub fn steer_mid_task(&self, new_instruction: String) {
        if let Ok(mut g) = self.pending_steer.lock() {
            *g = Some(new_instruction);
        }
    }

    pub fn drain_events(&self) -> Vec<(Option<super::trace::Trace>, AgentUiEvent)> {
        if let Ok(mut g) = self.events.lock() {
            g.drain(..).collect()
        } else {
            Vec::new()
        }
    }

    pub fn session_active_cursor_sync(&self, keep_cursor: bool) {
        if keep_cursor {
            let mut pt = POINT::default();
            unsafe {
                let _ = windows::Win32::UI::WindowsAndMessaging::GetCursorPos(&mut pt);
            }
            set_cursor_active(true, pt.x, pt.y);
        } else {
            set_cursor_active(false, 0, 0);
        }
    }

    pub fn run_command(
        &self,
        owner_hwnd: HWND,
        notify_msg: u32,
        cfg: AiConfig,
        raw_prompt: String,
        trace: super::trace::Trace,
    ) {
        let prompt = strip_wake_prefix(&raw_prompt);
        if is_local_stop_command(&prompt) {
            self.request_stop();
            self.push_event(
                owner_hwnd,
                notify_msg,
                AgentUiEvent::NotchState(AiNotchState::Idle, "Stopped".into()),
            );
            self.push_event(owner_hwnd, notify_msg, AgentUiEvent::Finished);
            return;
        }
        if is_local_clear_command(&prompt) {
            self.push_event(
                owner_hwnd,
                notify_msg,
                AgentUiEvent::Tool(ToolEvent::ClearWidgets),
            );
            self.push_event(owner_hwnd, notify_msg, AgentUiEvent::Finished);
            return;
        }

        if self.running.swap(true, Ordering::SeqCst) {
            trace.log("steering_queued", format_args!(""));
            self.steer_mid_task(prompt);
            return;
        }
        if let Ok(mut g) = self.pending_steer.lock() {
            *g = None;
        }
        self.abort.store(false, Ordering::SeqCst);

        let coord = self.clone();
        let owner_raw = owner_hwnd.0 as isize;

        let keep_cursor_after = self.keep_cursor_visible();
        std::thread::spawn(move || {
            let _trace = trace.enter("agent_finished");
            trace.log("agent_started", format_args!(""));
            let owner = HWND(owner_raw as *mut std::ffi::c_void);
            coord.execute_loop(owner, notify_msg, cfg, prompt);
            coord.running.store(false, Ordering::SeqCst);
            if !keep_cursor_after.load(Ordering::SeqCst) {
                set_cursor_active(false, 0, 0);
            }
            coord.push_event(owner, notify_msg, AgentUiEvent::CaptureExcluded(false));
            coord.push_event(
                owner,
                notify_msg,
                AgentUiEvent::NotchState(AiNotchState::Idle, "Ready (Ctrl+Space)".into()),
            );
            coord.push_event(owner, notify_msg, AgentUiEvent::Finished);
        });
    }

    fn push_event(&self, owner: HWND, msg: u32, ev: AgentUiEvent) {
        if let Ok(mut g) = self.events.lock() {
            g.push_back((super::trace::current(), ev));
        }
        unsafe {
            let _ = PostMessageW(owner, msg, WPARAM(0), LPARAM(0));
        }
    }

    fn execute_loop(&self, owner: HWND, notify_msg: u32, cfg: AiConfig, prompt: String) {
        eprintln!("[Neo][Agent] Prompt: \"{prompt}\"");
        // System 1: Instant zero-LLM-API local reflexes (window, tab, media, widget, Start-Menu launch).
        if let Some(reflex) = parse_local_reflex(&prompt) {
            super::trace::log("local_route", format_args!(""));
            eprintln!("[Neo][Agent] System-1 reflex matched: {reflex:?}");
            match reflex {
                ReflexIntent::SwitchSpeechLanguage {
                    speech_lang,
                    reply_lang,
                } => {
                    self.push_event(
                        owner,
                        notify_msg,
                        AgentUiEvent::SwitchSpeechLanguage {
                            speech_lang,
                            reply_lang,
                        },
                    );
                    self.push_reply(
                        owner,
                        notify_msg,
                        &cfg,
                        format!("Voice language switched to {reply_lang}."),
                    );
                    return;
                }
                ReflexIntent::SwitchProvider(preset) => {
                    self.push_event(owner, notify_msg, AgentUiEvent::SwitchProvider(preset));
                    self.push_reply(
                        owner,
                        notify_msg,
                        &cfg,
                        format!("Switched LLM provider to {}.", preset.label()),
                    );
                    return;
                }
                ReflexIntent::IncreaseTextSize => {
                    self.push_event(owner, notify_msg, AgentUiEvent::AdjustReplyFont(3.0));
                    return;
                }
                ReflexIntent::DecreaseTextSize => {
                    self.push_event(owner, notify_msg, AgentUiEvent::AdjustReplyFont(-3.0));
                    return;
                }
                other => {
                    let is_start = matches!(other, ReflexIntent::OpenAppViaStart(_));
                    if is_start {
                        self.push_event(
                            owner,
                            notify_msg,
                            AgentUiEvent::NotchState(AiNotchState::Acting, "Opening...".into()),
                        );
                    }
                    let started = std::time::Instant::now();
                    if let Some(outcome) = execute_window_or_input_reflex(&other, &self.abort) {
                        super::trace::log("local_action", format_args!("duration_ms={}", started.elapsed().as_millis()));
                        eprintln!("[Neo][Agent] Reflex result: {outcome}");
                        self.push_history(&prompt, &outcome);
                        self.push_reply(owner, notify_msg, &cfg, outcome);
                        return;
                    }
                }
            }
        }

        if !cfg.has_any_key() {
            self.push_event(
                owner,
                notify_msg,
                AgentUiEvent::Tool(ToolEvent::UpsertWidget(WidgetSpec {
                    id: "setup".into(),
                    title: "Neo Setup — API Key".into(),
                    text: "Paste a Groq (gsk_...) or OpenRouter (sk-or-...) key below (DPAPI encrypted)."
                        .into(),
                    kind: WidgetKind::SetupKey,
                    anchor: WidgetAnchor::Notch,
                    font_size: 13.0,
                    pinned: true,
                })),
            );
            return;
        }

        let Ok(client) = LlmClient::new() else {
            self.reply_error(owner, notify_msg, &cfg, "Failed to initialize HTTP client.");
            return;
        };

        let gui_mode = needs_gui_loop(&prompt);
        let tools = tool_definitions();
        let mut system_prompt = build_system_prompt(gui_mode, &cfg.reply_language);
        let hist = self.history_snapshot();
        if !hist.is_empty() {
            system_prompt.push_str("\n\nRecent tasks in this session (use for follow-up context):");
            for (prev_u, prev_a) in hist {
                system_prompt.push_str(&format!("\n- User: \"{prev_u}\" -> Neo: \"{prev_a}\""));
            }
        }
        let mut messages = vec![ChatMessage::system(system_prompt)];

        if !gui_mode {
            self.push_event(
                owner,
                notify_msg,
                AgentUiEvent::NotchState(AiNotchState::Thinking, "Thinking...".into()),
            );
            messages.push(ChatMessage::user_text(prompt.clone()));
            match chat_smart(&client, &cfg, &messages, Some(&tools), false) {
                Ok(reply) => {
                    if reply.tool_calls.is_empty() {
                        self.push_history(&prompt, &reply.text);
                        self.push_reply(owner, notify_msg, &cfg, reply.text);
                    } else {
                        let mut dummy_surface = CaptureSurface::default();
                        let mut no_observation = None;
                        for call in &reply.tool_calls {
                            eprintln!(
                                "[Neo][Agent] Tool call: {}({})",
                                call.function.name, call.function.arguments
                            );
                            let started = std::time::Instant::now();
                            let res = execute_tool_call(
                                &call.function.name,
                                &call.function.arguments,
                                &mut no_observation,
                                false,
                                cfg.default_font_size,
                                cfg.confirm_destructive,
                                &mut dummy_surface,
                                &self.abort,
                                &mut |ev| self.push_event(owner, notify_msg, AgentUiEvent::Tool(ev)),
                                &mut |_| false,
                            );
                            super::trace::log("tool_finished", format_args!("tool={:?} duration_ms={}", call.function.name, started.elapsed().as_millis()));
                            eprintln!("[Neo][Agent] Tool result: {res}");
                            self.push_history(&prompt, &res);
                        }
                    }
                }
                Err(e) => {
                    eprintln!("[Neo][Agent] LLM error: {e}");
                    self.reply_error(owner, notify_msg, &cfg, &e);
                }
            }
            return;
        }

        // GUI automation mode: enable dynamic capture exclusion + scoped physical takeover guard.
        self.push_event(owner, notify_msg, AgentUiEvent::CaptureExcluded(true));
        let _takeover_guard = ScopedTakeoverGuard::start(self.abort.clone(), cfg.takeover_px);
        let mut surface = CaptureSurface::default();
        let mut prev_dhash: Option<u64> = None;
        let mut stalled_turns = 0u32;

        let mut initial_pt = POINT::default();
        unsafe {
            let _ = windows::Win32::UI::WindowsAndMessaging::GetCursorPos(&mut initial_pt);
        }
        set_cursor_active(true, initial_pt.x, initial_pt.y);

        messages.push(ChatMessage::user_text(prompt.clone()));

        for turn in 0..cfg.max_turns {
            if self.abort.load(Ordering::SeqCst) {
                self.clear_history();
                self.push_reply(owner, notify_msg, &cfg, "Task stopped.".into());
                return;
            }

            if let Ok(mut g) = self.pending_steer.lock() {
                if let Some(steer) = g.take() {
                    messages.push(ChatMessage::user_text(format!(
                        "User interrupted with new instruction: {steer}"
                    )));
                }
            }

            let obs = match capture_observation(&mut surface, cfg.max_jpeg_width, cfg.jpeg_quality) {
                Ok(o) => o,
                Err(e) => {
                    self.reply_error(owner, notify_msg, &cfg, &format!("Capture failed: {e}"));
                    return;
                }
            };

            if obs.sensitive_blocked {
                self.push_reply(
                    owner,
                    notify_msg,
                    &cfg,
                    "Paused: password or security screen is active.".into(),
                );
                return;
            }

            if let Some(prev) = prev_dhash {
                if turn > 0 && dhash_distance(prev, obs.dhash) <= 4 {
                    stalled_turns += 1;
                    if stalled_turns >= 2 {
                        self.push_reply(
                            owner,
                            notify_msg,
                            &cfg,
                            "Screen stopped changing after two attempts, so I paused here.".into(),
                        );
                        return;
                    }
                } else {
                    stalled_turns = 0;
                }
            }
            prev_dhash = Some(obs.dhash);

            let actionable_targets = obs.targets.iter()
                .filter(|target| is_content_target(&target.name))
                .count();
            let running = if obs.running_apps.is_empty() {
                "none".to_string()
            } else {
                obs.running_apps.join(", ")
            };
            let ctx_text = format!(
                "Turn {}/{}\nForeground: \"{}\"\nOpen Apps: [{}]\nUIA Elements (prefer click_element(id)):\n{}",
                turn + 1,
                cfg.max_turns,
                obs.foreground_title,
                running,
                if obs.uia_summary.is_empty() {
                    "(none)"
                } else {
                    &obs.uia_summary
                }
            );
            let use_vision = actionable_targets < 4 && !obs.jpeg_data_uri.is_empty();
            super::trace::log("observation", format_args!(
                "uia_targets={} content_targets={actionable_targets} screenshot_attached={use_vision}",
                obs.targets.len()
            ));
            if use_vision {
                messages.push(ChatMessage::user_multimodal(
                    format!("{ctx_text}\nScreenshot dimensions: {} x {} pixels. For click, specify coordinate_space=image_pixels if giving coordinates measured on this image, or normalized (0–1000 across each axis) if using fractions. After an action that changes the screen, wait for a new observation. A tool result that says input sent is not proof the intended action succeeded.", obs.image_width, obs.image_height),
                    obs.jpeg_data_uri.clone(),
                ));
            } else {
                messages.push(ChatMessage::user_text(ctx_text));
            }
            prune_older_screenshots(&mut messages);

            self.push_event(
                owner,
                notify_msg,
                AgentUiEvent::NotchState(AiNotchState::Thinking, "Thinking...".into()),
            );

            let reply = match chat_smart(&client, &cfg, &messages, Some(&tools), use_vision) {
                Ok(r) => r,
                Err(e) => {
                    eprintln!("[Neo][Agent] LLM error: {e}");
                    self.reply_error(owner, notify_msg, &cfg, &e);
                    return;
                }
            };

            if reply.tool_calls.is_empty() {
                if !reply.text.trim().is_empty() {
                    eprintln!("[Neo][Agent] Response: \"{}\"", reply.text);
                    self.push_history(&prompt, &reply.text);
                    self.push_reply(owner, notify_msg, &cfg, reply.text);
                }
                return;
            }

            messages.push(ChatMessage {
                role: "assistant".into(),
                content: Some(MessageContent::Text(reply.text.clone())),
                tool_calls: Some(reply.tool_calls.clone()),
                tool_call_id: None,
            });

            self.push_event(
                owner,
                notify_msg,
                AgentUiEvent::NotchState(AiNotchState::Acting, "Acting...".into()),
            );

            let mut finished_with_reply = false;
            let mut observation = Some(&obs);
            let has_actions = reply.tool_calls.iter().any(|call| call.function.name == "run_actions");
            for call in &reply.tool_calls {
                if call.function.name == "show_text_widget" {
                    if has_actions {
                        messages.push(ChatMessage::tool_result(
                            &call.id,
                            "Reply deferred until a fresh observation can verify the action. Inspect the result before claiming success.",
                        ));
                        continue;
                    }
                    finished_with_reply = true;
                }
                eprintln!(
                    "[Neo][Agent] Tool call (turn {}): {}({})",
                    turn + 1,
                    call.function.name,
                    call.function.arguments
                );
                let started = std::time::Instant::now();
                let result = execute_tool_call(
                    &call.function.name,
                    &call.function.arguments,
                    &mut observation,
                    use_vision,
                    cfg.default_font_size,
                    cfg.confirm_destructive,
                    &mut surface,
                    &self.abort,
                    &mut |ev| self.push_event(owner, notify_msg, AgentUiEvent::Tool(ev)),
                    &mut |reason| self.wait_for_user_confirm(owner, notify_msg, reason),
                );
                super::trace::log("tool_finished", format_args!("tool={:?} duration_ms={}", call.function.name, started.elapsed().as_millis()));
                eprintln!("[Neo][Agent] Tool result: {result}");
                messages.push(ChatMessage::tool_result(&call.id, result));
            }

            if finished_with_reply && reply.tool_calls.len() == 1 {
                self.push_history(&prompt, "Completed GUI task.");
                return;
            }
        }

        self.push_reply(
            owner,
            notify_msg,
            &cfg,
            "Reached maximum GUI steps for this task.".into(),
        );
    }

    fn wait_for_user_confirm(&self, owner: HWND, notify_msg: u32, reason: String) -> bool {
        let (lock, cvar) = &*self.confirm_pair;
        if let Ok(mut g) = lock.lock() {
            *g = None;
        }
        self.push_event(
            owner,
            notify_msg,
            AgentUiEvent::NotchState(AiNotchState::WaitingConfirm, "Confirm action".into()),
        );
        self.push_event(
            owner,
            notify_msg,
            AgentUiEvent::Tool(ToolEvent::RequestConfirm(reason)),
        );

        let Ok(mut guard) = lock.lock() else {
            return false;
        };
        while guard.is_none() && !self.abort.load(Ordering::SeqCst) {
            if let Ok((next, _)) =
                cvar.wait_timeout(guard, std::time::Duration::from_millis(250))
            {
                guard = next;
            } else {
                return false;
            }
        }
        let allowed = guard.unwrap_or(false) && !self.abort.load(Ordering::SeqCst);
        self.push_event(
            owner,
            notify_msg,
            AgentUiEvent::NotchState(AiNotchState::Acting, "Acting...".into()),
        );
        allowed
    }

    fn push_reply(&self, owner: HWND, msg: u32, cfg: &AiConfig, text: String) {
        eprintln!("[Neo][Reply] {text}");
        self.push_event(
            owner,
            msg,
            AgentUiEvent::NotchState(AiNotchState::Speaking, "Speaking".into()),
        );
        self.push_event(
            owner,
            msg,
            AgentUiEvent::Tool(ToolEvent::UpsertWidget(WidgetSpec {
                id: "reply".into(),
                title: "Neo".into(),
                text,
                kind: WidgetKind::Reply,
                anchor: WidgetAnchor::Auto,
                font_size: cfg.default_font_size,
                pinned: false,
            })),
        );
    }

    fn reply_error(&self, owner: HWND, msg: u32, cfg: &AiConfig, err: &str) {
        self.push_reply(owner, msg, cfg, format!("Error: {err}"));
    }
}

pub fn strip_wake_prefix(raw: &str) -> String {
    let trimmed = raw.trim();
    let lower = trimmed.to_ascii_lowercase();
    for prefix in ["hey neo", "listen neo", "ok neo", "neo"] {
        if lower.starts_with(prefix) {
            let rest = &trimmed[prefix.len()..];
            return rest.trim_start_matches(|c: char| c == ',' || c == ':' || c.is_whitespace()).to_string();
        }
    }
    trimmed.to_string()
}

pub fn is_local_stop_command(text: &str) -> bool {
    let text = text.trim().trim_matches(|c: char| c.is_ascii_punctuation());
    let text = strip_wake_prefix(text);
    matches!(
        text.trim().to_ascii_lowercase().as_str(),
        "stop" | "cancel" | "stop neo" | "ruko" | "band karo"
    )
}

pub fn is_local_clear_command(text: &str) -> bool {
    matches!(
        text.trim().to_ascii_lowercase().as_str(),
        "clear widgets" | "close widgets" | "clear"
    )
}

pub fn needs_gui_loop(prompt: &str) -> bool {
    let lower = prompt.to_ascii_lowercase();
    let widget_only = ["text size", "font size", "bigger text", "smaller text", "explain", "what is", "who is", "translate"]
        .iter()
        .any(|k| lower.contains(k));
    if widget_only && !lower.contains("open ") && !lower.contains("click") && !lower.contains("youtube") && !lower.contains("chrome") {
        return false;
    }
    true
}

pub fn prune_older_screenshots(messages: &mut [ChatMessage]) {
    let last_img_idx = messages.last()
        .filter(|message| matches!(message.content, Some(MessageContent::Parts(_))))
        .map(|_| messages.len() - 1);
    for (i, m) in messages.iter_mut().enumerate() {
        if Some(i) == last_img_idx {
            continue;
        }
        if let Some(MessageContent::Parts(_)) = &m.content {
            let txt = m.content.as_ref().map(|c| c.as_text()).unwrap_or_default();
            m.content = Some(MessageContent::Text(format!(
                "{txt}\n[previous screenshot omitted]"
            )));
        }
    }
}

static DISCOVERED_MODELS: OnceLock<Mutex<Option<(String, Vec<String>)>>> = OnceLock::new();

fn is_model_unavailable_err(err: &str) -> bool {
    let lower = err.to_ascii_lowercase();
    lower.contains("404")
        || lower.contains("model_not_found")
        || lower.contains("does not exist")
        || lower.contains("do not have access")
}

fn is_retryable_model_err(err: &str) -> bool {
    is_model_unavailable_err(err) || err.contains("429") || err.contains("400")
}

fn is_non_chat_model(id: &str) -> bool {
    let lower = id.to_ascii_lowercase();
    [
        "whisper",
        "tts",
        "orpheus",
        "guard",
        "safeguard",
        "embed",
        "moderation",
    ]
    .iter()
    .any(|kw| lower.contains(kw))
}

fn is_content_target(name: &str) -> bool {
    let name = name.trim().to_ascii_lowercase();
    !matches!(
        name.as_str(),
        "" | "minimize" | "maximize" | "restore" | "close" | "new tab"
            | "close tab" | "tab search" | "search tabs" | "back" | "forward"
            | "reload" | "refresh" | "address and search bar"
    ) && !name.starts_with("new tab (")
}

fn is_vision_model(id: &str) -> bool {
    let lower = id.to_ascii_lowercase();
    [
        "qwen3.8",
        "llama-4",
        "vision",
        "-vl",
        "muse",
        "pixtral",
        "gemma-3",
        "gemini",
        "gpt-4o",
    ]
    .iter()
    .any(|kw| lower.contains(kw))
}

pub fn rank_authorized_models_for_provider(
    provider: ProviderPreset,
    available: &[String],
) -> (Vec<String>, Vec<String>) {
    let chat_models: Vec<String> = available
        .iter()
        .filter(|id| !is_non_chat_model(id))
        .filter(|id| {
            if provider == ProviderPreset::OpenRouter {
                *id == "openrouter/free" || id.ends_with(":free")
            } else {
                true
            }
        })
        .cloned()
        .collect();

    let vision_prefs = [
        "openrouter/free",
        "qwen3.8",
        "llama-4",
        "muse",
        "vision",
        "-vl",
        "gemma-3",
        "gemini",
    ];
    let mut vision = Vec::new();
    for pref in vision_prefs {
        for m in &chat_models {
            if m.to_ascii_lowercase().contains(pref) && !vision.contains(m) {
                vision.push(m.clone());
            }
        }
    }
    for m in &chat_models {
        if is_vision_model(m) && !vision.contains(m) {
            vision.push(m.clone());
        }
    }

    let text_prefs = [
        "openrouter/free",
        "llama-3.3-70b",
        "gpt-oss-120b",
        "qwen/qwen3",
        "llama-3.1-8b",
        "llama3",
        "gemma",
        "mixtral",
    ];
    let mut text = Vec::new();
    for pref in text_prefs {
        for m in &chat_models {
            if m.to_ascii_lowercase().contains(pref) && !text.contains(m) {
                text.push(m.clone());
            }
        }
    }
    for m in &chat_models {
        if !text.contains(m) {
            text.push(m.clone());
        }
    }
    (vision, text)
}

fn fetch_cached_models(
    client: &LlmClient,
    endpoint: &str,
    key: &crate::system::ai_config::SecretKey,
    force_refresh: bool,
) -> Vec<String> {
    let cell = DISCOVERED_MODELS.get_or_init(|| Mutex::new(None));
    if !force_refresh {
        if let Ok(g) = cell.lock() {
            if let Some((ep, list)) = &*g {
                if ep == endpoint && !list.is_empty() {
                    return list.clone();
                }
            }
        }
    }
    if let Ok(list) = client.list_models(endpoint, key) {
        if let Ok(mut g) = cell.lock() {
            *g = Some((endpoint.to_string(), list.clone()));
        }
        return list;
    }
    Vec::new()
}

fn try_target_chat(
    client: &LlmClient,
    target: &LlmTarget,
    messages: &[ChatMessage],
    tools: Option<&[crate::ai::llm::ToolDefinition]>,
    prefer_vision: bool,
) -> Result<crate::ai::llm::LlmReply, String> {
    let mut last_err = String::new();
    let discovered = fetch_cached_models(client, &target.endpoint, &target.api_key, false);
    let (ranked_vision, ranked_text) =
        rank_authorized_models_for_provider(target.provider, &discovered);

    if prefer_vision {
        let mut vision_candidates: Vec<String> = Vec::new();
        if discovered.is_empty() || discovered.iter().any(|m| m == &target.vision_model) {
            vision_candidates.push(target.vision_model.clone());
        }
        for m in ranked_vision {
            if !vision_candidates.contains(&m) {
                vision_candidates.push(m);
            }
        }

        for model in &vision_candidates {
            let req = ChatRequest {
                model,
                messages,
                tools,
                tool_choice: tools.map(|_| "auto"),
                temperature: 0.2,
                max_tokens: 640,
            };
            match client.chat_completion(&target.endpoint, &target.api_key, &req) {
                Ok(r) => return Ok(r),
                Err(e) if is_retryable_model_err(&e) => {
                    last_err = e;
                    continue;
                }
                Err(e) => return Err(e),
            }
        }
        return if last_err.is_empty() {
            Err(format!("No vision model is available on {} for this screen action.", target.provider.label()))
        } else {
            Err(format!("Screen action needs a vision model on {}: {last_err}", target.provider.label()))
        };
    }

    let fresh_list = if discovered.is_empty() {
        fetch_cached_models(client, &target.endpoint, &target.api_key, true)
    } else {
        discovered
    };
    let (_, fresh_text) = rank_authorized_models_for_provider(target.provider, &fresh_list);
    let mut text_candidates: Vec<String> = Vec::new();
    if fresh_list.is_empty() || fresh_list.iter().any(|m| m == &target.text_model) {
        text_candidates.push(target.text_model.clone());
    }
    for m in ranked_text.into_iter().chain(fresh_text) {
        if !text_candidates.contains(&m) {
            text_candidates.push(m);
        }
    }

    for model in &text_candidates {
        let req = ChatRequest {
            model,
            messages,
            tools,
            tool_choice: tools.map(|_| "auto"),
            temperature: 0.2,
            max_tokens: 640,
        };
        match client.chat_completion(&target.endpoint, &target.api_key, &req) {
            Ok(r) => return Ok(r),
            Err(e) if is_retryable_model_err(&e) => {
                last_err = e;
                continue;
            }
            Err(e) => return Err(e),
        }
    }

    if last_err.is_empty() {
        Err(format!("No authorized chat models on {}.", target.provider.label()))
    } else {
        Err(last_err)
    }
}

fn chat_smart(
    client: &LlmClient,
    cfg: &AiConfig,
    messages: &[ChatMessage],
    tools: Option<&[crate::ai::llm::ToolDefinition]>,
    prefer_vision: bool,
) -> Result<crate::ai::llm::LlmReply, String> {
    let primary = cfg
        .active_llm_target()
        .ok_or_else(|| "No API key configured for Groq or OpenRouter.".to_string())?;
    match try_target_chat(client, &primary, messages, tools, prefer_vision) {
        Ok(r) => Ok(r),
        Err(primary_err) => {
            if cfg.auto_failover {
                if let Some(backup) = cfg.backup_llm_target() {
                    if let Ok(r) = try_target_chat(client, &backup, messages, tools, prefer_vision) {
                        return Ok(r);
                    }
                }
            }
            Err(primary_err)
        }
    }
}

fn build_system_prompt(gui_mode: bool, reply_language: &str) -> String {
    let lang_rule = if reply_language.eq_ignore_ascii_case("auto")
        || reply_language.contains("user's language")
    {
        "Always reply in the user's spoken language (never switch languages because of random titles inside browser tabs).".to_string()
    } else {
        format!(
            "Always reply strictly in {reply_language}, even if a webpage shows titles or text in another language."
        )
    };

    if gui_mode {
        format!(
            "You are Neo, a fast Windows desktop assistant acting step-by-step like a human.\n\
             Rules:\n\
             1. {lang_rule}\n\
             2. Always use open_app_via_start(app) to open applications through the Windows Start Menu visually.\n\
             3. Inside browsers, prefer navigate_in_browser(url) for URLs and click_element(id) from the numbered UIA list. Use target_label without an ID only for an exact, unique UIA name. If the requested app is already foreground, do not reopen it. After launching an app or navigating, end the batch and wait for a fresh observation before selecting a UIA target. Use click(x,y) only when a visible screenshot identifies the target reliably.\n\
             4. For website requests, use the browser the user explicitly names or the current foreground browser. If neither applies, ask which browser to use. Use https://music.youtube.com for YouTube Music and https://www.youtube.com for YouTube. For song or video searches, use the site's search field or search URL, then inspect the results before selecting a match. Never invent a media ID. If the requested page control is absent from UIA, use the provided screenshot if it shows that control clearly. Never ask the user for a UIA list or internal element ID. If you cannot verify the target, say what you could not locate or ask a plain-language question about the intended song or action.\n\
             5. When done, call show_text_widget(id='reply', text='...') with a short confirmation."
        )
    } else {
        format!(
            "You are Neo, a fast desktop assistant. {lang_rule} Keep replies concise. \
             Use update_text_widget or show_text_widget if asked to adjust text boxes."
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn browser_frame_controls_do_not_count_as_page_targets() {
        for name in ["Minimize", "Maximize", "Close", "New Tab", "New Tab (Ctrl+T)"] {
            assert!(!is_content_target(name), "{name}");
        }
        assert!(is_content_target("Play Bairan"));
    }

    #[test]
    fn recognizes_spoken_stop_without_matching_longer_sentences() {
        assert!(is_local_stop_command("Stop."));
        assert!(is_local_stop_command("Neo, stop!"));
        assert!(!is_local_stop_command("You can stop the server with this command."));
    }

    #[test]
    fn wake_prefix_stripping_handles_variants() {
        assert_eq!(strip_wake_prefix("Hey Neo, open Chrome"), "open Chrome");
        assert_eq!(strip_wake_prefix("Listen Neo: stop"), "stop");
        assert_eq!(strip_wake_prefix("neo Chrome kholo"), "Chrome kholo");
    }

    #[test]
    fn single_frame_pruning_keeps_only_latest_image() {
        let mut msgs = vec![
            ChatMessage::system("sys"),
            ChatMessage::user_multimodal("turn 1", "data:image/jpeg;base64,AAA"),
            ChatMessage::user_multimodal("turn 2", "data:image/jpeg;base64,BBB"),
        ];
        prune_older_screenshots(&mut msgs);
        assert!(matches!(msgs[1].content, Some(MessageContent::Text(_))));
        assert!(matches!(msgs[2].content, Some(MessageContent::Parts(_))));
        msgs.push(ChatMessage::user_text("turn 3 without screenshot"));
        prune_older_screenshots(&mut msgs);
        assert!(matches!(msgs[2].content, Some(MessageContent::Text(_))));
    }

    #[test]
    fn ranks_authorized_models_and_filters_openrouter_paid_models() {
        let available = vec![
            "whisper-large-v3-turbo".to_string(),
            "meta-llama/llama-guard-4-12b".to_string(),
            "llama-3.1-8b-instant".to_string(),
            "openai/gpt-oss-120b".to_string(),
        ];
        let (vision, text) = rank_authorized_models_for_provider(ProviderPreset::Groq, &available);
        assert!(vision.is_empty());
        assert_eq!(text[0], "openai/gpt-oss-120b");
        assert!(text.contains(&"llama-3.1-8b-instant".to_string()));
        assert!(!text.iter().any(|m| m.contains("whisper") || m.contains("guard")));

        let or_models = vec![
            "openai/gpt-4o".to_string(),
            "google/gemma-3-27b-it:free".to_string(),
            "openrouter/free".to_string(),
        ];
        let (or_vis, or_txt) =
            rank_authorized_models_for_provider(ProviderPreset::OpenRouter, &or_models);
        assert!(or_vis.contains(&"openrouter/free".to_string()));
        assert!(or_vis.contains(&"google/gemma-3-27b-it:free".to_string()));
        assert!(!or_vis.iter().any(|m| m == "openai/gpt-4o"));
        assert!(!or_txt.iter().any(|m| m == "openai/gpt-4o"));
    }

    #[test]
    fn coordinator_retains_session_history_and_clears_on_stop() {
        let coord = AgentCoordinator::new();
        for i in 0..8 {
            coord.push_history(&format!("cmd {i}"), &format!("done {i}"));
        }
        let snap = coord.history_snapshot();
        assert_eq!(snap.len(), MAX_HISTORY_TURNS);
        assert_eq!(snap[0].0, "cmd 2");
        assert_eq!(snap[MAX_HISTORY_TURNS - 1].0, "cmd 7");

        // Stopping Neo must clear session history so restarts have zero memory of prior tasks.
        coord.request_stop();
        assert!(coord.history_snapshot().is_empty());
    }
}
