use std::mem::size_of;
use std::time::Instant;

use windows::core::{w, Result};
use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, POINT, RECT, SYSTEMTIME, WPARAM};
use windows::Win32::Graphics::Gdi::{
    GetMonitorInfoW, MonitorFromPoint, MONITORINFO, MONITOR_DEFAULTTOPRIMARY,
};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::System::Power::{GetSystemPowerStatus, SYSTEM_POWER_STATUS};
use windows::Win32::System::SystemInformation::GetLocalTime;
use windows::Win32::UI::HiDpi::GetDpiForWindow;
use windows::Win32::UI::Input::KeyboardAndMouse::{
    RegisterHotKey, UnregisterHotKey, MOD_CONTROL, MOD_NOREPEAT, VK_SPACE,
};
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, DestroyWindow, GetCursorPos, GetWindowLongPtrW, KillTimer,
    LoadCursorW, PostMessageW, PostQuitMessage, RegisterClassExW, SetCursor, SetTimer,
    SetWindowLongPtrW, SetWindowPos, SetWindowDisplayAffinity, ShowWindow, GWLP_USERDATA,
    HTCLIENT, HWND_TOPMOST, IDC_ARROW, MA_NOACTIVATE, SWP_NOACTIVATE, SWP_NOMOVE, SWP_NOSIZE,
    SWP_SHOWWINDOW, SW_HIDE, SW_SHOWNOACTIVATE, WDA_EXCLUDEFROMCAPTURE, WDA_NONE, WM_APP,
    WM_CLOSE, WM_COMMAND, WM_DESTROY, WM_DISPLAYCHANGE, WM_DPICHANGED, WM_ENDSESSION, WM_HOTKEY,
    WM_LBUTTONUP, WM_MOUSEACTIVATE, WM_NCCREATE, WM_RBUTTONUP, WM_SETCURSOR, WM_SETTINGCHANGE,
    WM_TIMER, WNDCLASSEXW, WS_EX_LAYERED, WS_EX_NOACTIVATE, WS_EX_TOOLWINDOW, WS_EX_TOPMOST,
    WS_POPUP, WS_VISIBLE,
};

use crate::ai::agent::{is_local_stop_command, AgentCoordinator, AgentUiEvent};
use crate::ai::tts::SpeechOutput;
use crate::ai::speech::{
    contains_wake_word, is_sleep_command, SpeechUiEvent, VoiceController,
};
use crate::ai::tools::ToolEvent;
use crate::ai::widget::{
    register_owner_hwnd, take_submitted_api_key, take_submitted_prompt, WidgetAnchor, WidgetKind,
    WidgetManager, WidgetSpec, WM_AI_CONFIRM_DECISION, WM_AI_SAVE_KEY, WM_AI_STOP_REQUESTED,
    WM_AI_SUBMIT_PROMPT,
};
use crate::dock::taskbar::restore_taskbar;
use crate::control_panel::{self, Request as PanelRequest, Snapshot as PanelSnapshot, WM_CONTROL_PANEL_REQUEST};
use crate::dock::window::{
    query_dock_state, WM_DOCK_RESTORE_TASKBAR, WM_DOCK_TOGGLE_AUTOHIDE, WM_DOCK_TOGGLE_GENIE,
    WM_DOCK_TOGGLE_REPLACE, WM_DOCK_TOGGLE_VISIBLE,
};
use crate::notch::eye_state::{AiNotchState, EyeState, NOTCH_HEIGHT_DIP, NOTCH_WIDTH_DIP};
use crate::notch::media::{MediaCommand, MediaController, MediaSnapshot};
use crate::notch::renderer::NotchRenderer;
use crate::notch::timer::TimerState;
use crate::notch::ui::{
    build_buttons, hit_test_buttons, ExpandedPanelState, PanelViewData, UiAction,
};
use crate::system::ai_config::{AiConfig, ProviderPreset, SecretKey};
use crate::system::autostart;
use crate::system::context::ContextDetector;
use crate::system::tray::{
    TrayIcon, TrayMenuState, CMD_CONTROL_PANEL, CMD_QUIT, CMD_RESTORE_TASKBAR, CMD_TOGGLE_AUTOSTART,
    CMD_TOGGLE_DOCK, CMD_TOGGLE_DOCK_AUTOHIDE, CMD_TOGGLE_GENIE, CMD_TOGGLE_NOTCH,
    CMD_TOGGLE_REPLACE_TASKBAR, WM_TRAYICON,
};
use crate::system::volume::{VolumeMonitor, VolumeOverlay};

const FRAME_TIMER_ID: usize = 1;
const FRAME_INTERVAL_MS: u32 = 16; // ~60 fps
const HOTKEY_AI_TRIGGER: i32 = 1;
const WM_AI_AGENT_EVENT: u32 = WM_APP + 24;
const WM_AI_SPEECH_EVENT: u32 = WM_APP + 25;

fn register_neo_hotkey(hwnd: HWND) -> bool {
    match unsafe { RegisterHotKey(hwnd, HOTKEY_AI_TRIGGER, MOD_CONTROL | MOD_NOREPEAT, VK_SPACE.0 as u32) } {
        Ok(()) => {
            eprintln!("[Neo] Ready. Ctrl+Space registered (or use Notch -> Neo -> Ask Neo).");
            true
        }
        Err(err) => {
            eprintln!("[Neo] Warning: could not register Ctrl+Space: {}. Use Notch -> Neo -> Ask Neo.", err.code());
            false
        }
    }
}

#[derive(Debug, Clone, Copy)]
pub(crate) struct MonitorMetrics {
    pub(crate) rc: RECT,
    pub(crate) dpi: u32,
}

#[derive(Debug, Clone, Copy)]
struct Placement {
    origin: POINT,
    width: i32,
    height: i32,
    dpi: u32,
    screen_size: (f32, f32),
}

struct AppWindow {
    hwnd: HWND,
    started_at: Instant,
    state: EyeState,
    context: ContextDetector,
    panel: ExpandedPanelState,
    media: MediaController,
    volume: VolumeMonitor,
    timer: TimerState,
    renderer: NotchRenderer,
    tray: Option<TrayIcon>,
    dock_hwnd: Option<HWND>,
    monitor: MonitorMetrics,
    placement: Placement,
    user_visible: bool,
    hidden_for_fullscreen: bool,
    currently_shown: bool,
    ui_dirty: bool,
    last_media: MediaSnapshot,
    last_clock: String,
    last_battery: String,
    last_hover_dip: Option<(f32, f32)>,
    last_volume_overlay: Option<VolumeOverlay>,
    ai_config: AiConfig,
    ai_state: AiNotchState,
    ai_status: String,
    widgets: WidgetManager,
    agent: AgentCoordinator,
    voice: VoiceController,
    speech_output: SpeechOutput,
    hotkey_registered: bool,
    direct_listen_until: Option<std::time::Instant>,
}

impl AppWindow {
    fn control_panel_snapshot(&self) -> PanelSnapshot {
        PanelSnapshot {
            settings: (&self.ai_config).into(),
            groq_key: !self.ai_config.resolve_groq_key().is_empty(),
            openrouter_key: !self.ai_config.resolve_openrouter_key().is_empty(),
            dock_running: self.dock_hwnd.is_some(),
            voice_active: self.voice.is_session_active(),
            agent_running: self.agent.is_running(),
            hotkey_registered: self.hotkey_registered,
        }
    }

    fn apply_panel_config(&mut self, config: AiConfig) -> std::result::Result<(), String> {
        config.save()?;
        if !config.tts_enabled {
            self.speech_output.stop();
        }
        self.ai_config = config;
        self.voice.update_config(self.ai_config.clone());
        self.ui_dirty = true;
        Ok(())
    }

    fn handle_panel_request(&mut self, request: PanelRequest) -> std::result::Result<PanelSnapshot, String> {
        match request {
            PanelRequest::Read => {}
            PanelRequest::Apply(settings) => {
                let next = settings.apply(&self.ai_config)?;
                self.apply_panel_config(next)?;
            }
            PanelRequest::SaveKey(key) => {
                if !key.expose().starts_with("gsk_") && !key.expose().starts_with("sk-or-") {
                    return Err("Enter a Groq (gsk_) or OpenRouter (sk-or-) key.".into());
                }
                let mut next = self.ai_config.clone();
                next.set_api_key(&key)?;
                self.apply_panel_config(next)?;
            }
            PanelRequest::Test(provider, sender) => {
                control_panel::test_provider(&self.ai_config, provider, sender);
            }
        }
        Ok(self.control_panel_snapshot())
    }
    fn refresh_monitor(&mut self) {
        self.monitor = query_primary_monitor(self.hwnd);
        self.recompute_placement();
    }

    fn recompute_placement(&mut self) {
        let (w_dip, h_dip, _) = self.panel.current_dimensions();
        let next = compute_placement_for_dip(self.monitor, w_dip, h_dip);
        let size_changed = next.width != self.placement.width
            || next.height != self.placement.height
            || next.origin.x != self.placement.origin.x
            || next.origin.y != self.placement.origin.y;
        self.placement = next;

        if size_changed {
            self.ui_dirty = true;
            self.state.invalidate();
            unsafe {
                let mut flags = SWP_NOACTIVATE;
                if self.currently_shown {
                    flags |= SWP_SHOWWINDOW;
                }
                let _ = SetWindowPos(
                    self.hwnd,
                    HWND_TOPMOST,
                    self.placement.origin.x,
                    self.placement.origin.y,
                    self.placement.width,
                    self.placement.height,
                    flags,
                );
            }
        }
    }

    fn sync_visibility(&mut self) {
        let should_show = self.user_visible && !self.hidden_for_fullscreen;
        if should_show == self.currently_shown {
            return;
        }
        self.currently_shown = should_show;
        unsafe {
            if should_show {
                let _ = ShowWindow(self.hwnd, SW_SHOWNOACTIVATE);
                let _ = SetWindowPos(
                    self.hwnd,
                    HWND_TOPMOST,
                    0,
                    0,
                    0,
                    0,
                    SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE,
                );
                self.ui_dirty = true;
                self.state.invalidate();
            } else {
                let _ = ShowWindow(self.hwnd, SW_HIDE);
            }
        }
    }

    fn tick(&mut self) {
        let now = Instant::now();
        let ctx = self.context.poll(now);

        if ctx.fullscreen_covering_monitor != self.hidden_for_fullscreen {
            self.hidden_for_fullscreen = ctx.fullscreen_covering_monitor;
            self.sync_visibility();
        }

        if self.timer.tick(now) {
            self.ui_dirty = true;
        }

        if !self.currently_shown {
            return;
        }

        let mut cursor = POINT::default();
        unsafe {
            let _ = GetCursorPos(&mut cursor);
        }

        let notch_rect = (
            self.placement.origin.x,
            self.placement.origin.y,
            self.placement.origin.x + self.placement.width,
            self.placement.origin.y + self.placement.height,
        );

        let pointer_inside = cursor.x >= notch_rect.0
            && cursor.x <= notch_rect.2
            && cursor.y >= notch_rect.1
            && cursor.y <= notch_rect.3;

        let expand_changed = self.panel.update_hover(now, pointer_inside);
        if expand_changed {
            self.recompute_placement();
            self.ui_dirty = true;
        }

        let scale = (self.placement.dpi as f32 / 96.0).max(1.0);
        let hover_dip = if self.panel.expand_t > 0.45 && pointer_inside {
            Some((
                (cursor.x - self.placement.origin.x) as f32 / scale,
                (cursor.y - self.placement.origin.y) as f32 / scale,
            ))
        } else {
            None
        };

        let volume_overlay = self.volume.poll(now);
        if volume_overlay != self.last_volume_overlay {
            self.last_volume_overlay = volume_overlay;
            self.ui_dirty = true;
            if volume_overlay.is_none() && !self.timer.active {
                self.state.invalidate();
            }
        }

        let (pose, eyes_changed) = if self.timer.active || volume_overlay.is_some() {
            (Default::default(), false)
        } else {
            self.state.step(
                now,
                (cursor.x, cursor.y),
                notch_rect,
                self.placement.screen_size,
                ctx,
            )
        };

        let media_snap = if self.panel.expand_t > 0.30 {
            self.media.snapshot()
        } else {
            self.last_media.clone()
        };
        if media_snap != self.last_media {
            self.last_media = media_snap;
            self.ui_dirty = true;
        }

        let clock_now = query_local_clock_12h();
        if clock_now != self.last_clock {
            self.last_clock = clock_now;
            if self.panel.expand_t > 0.30 {
                self.ui_dirty = true;
            }
        }

        let battery_now = query_battery_status();
        if battery_now != self.last_battery {
            self.last_battery = battery_now;
            if self.panel.expand_t > 0.30 {
                self.ui_dirty = true;
            }
        }

        if hover_dip != self.last_hover_dip {
            self.last_hover_dip = hover_dip;
            if self.panel.expand_t > 0.45 {
                self.ui_dirty = true;
            }
        }

        let media_bars_animating = self.panel.expand_t > 0.45
            && self.panel.active_tab == crate::notch::ui::NotchTab::Media
            && self.last_media.playing;
        let ai_animating = matches!(
            self.ai_state,
            AiNotchState::Listening { .. } | AiNotchState::Thinking | AiNotchState::WaitingConfirm
        );

        if !(self.ui_dirty || eyes_changed || expand_changed || media_bars_animating || ai_animating) {
            return;
        }
        self.ui_dirty = false;

        let (_, _, bottom_radius_dip) = self.panel.current_dimensions();
        let timer_text = self.timer.formatted_remaining();
        let view_data = PanelViewData {
            tab: self.panel.active_tab,
            clock_text: &self.last_clock,
            battery_text: &self.last_battery,
            media: &self.last_media,
            timer_mode: self.timer.mode,
            timer_text: &timer_text,
            timer_running: self.timer.running,
            timer_active: self.timer.active,
            timer_progress: self.timer.progress(),
            volume_overlay,
            ai_state: self.ai_state,
            ai_status: &self.ai_status,
            ai_provider_label: self.ai_config.provider.label(),
        };

        let anim_secs = now.saturating_duration_since(self.started_at).as_secs_f32();
        let _ = self.renderer.render_and_present(
            self.hwnd,
            self.placement.origin,
            self.placement.width,
            self.placement.height,
            self.placement.dpi,
            bottom_radius_dip,
            self.panel.expand_t,
            pose,
            hover_dip,
            anim_secs,
            &view_data,
        );
    }

    fn handle_left_click(&mut self, lparam: LPARAM) {
        if !self.panel.expanded {
            self.panel.expanded = true;
            self.ui_dirty = true;
            return;
        }

        let x_px = (lparam.0 & 0xFFFF) as i16 as f32;
        let y_px = ((lparam.0 >> 16) & 0xFFFF) as i16 as f32;
        let scale = (self.placement.dpi as f32 / 96.0).max(1.0);
        let x_dip = x_px / scale;
        let y_dip = y_px / scale;

        let timer_text = self.timer.formatted_remaining();
        let action = {
            let view_data = PanelViewData {
                tab: self.panel.active_tab,
                clock_text: &self.last_clock,
                battery_text: &self.last_battery,
                media: &self.last_media,
                timer_mode: self.timer.mode,
                timer_text: &timer_text,
                timer_running: self.timer.running,
                timer_active: self.timer.active,
                timer_progress: self.timer.progress(),
                volume_overlay: self.last_volume_overlay,
                ai_state: self.ai_state,
                ai_status: &self.ai_status,
                ai_provider_label: self.ai_config.provider.label(),
            };
            let buttons = build_buttons(&view_data);
            hit_test_buttons(&buttons, x_dip, y_dip)
        };

        if let Some(action) = action {
            self.execute_action(action);
            self.ui_dirty = true;
            self.tick();
        }
    }

    fn execute_action(&mut self, action: UiAction) {
        match action {
            UiAction::SelectTab(tab) => self.panel.active_tab = tab,
            UiAction::MediaPrev => self.media.send(MediaCommand::Previous),
            UiAction::MediaPlayPause => self.media.send(MediaCommand::TogglePlayPause),
            UiAction::MediaNext => self.media.send(MediaCommand::Next),
            UiAction::TimerSetMode(mode) => {
                self.timer.set_mode(mode);
                self.state.invalidate();
            }
            UiAction::TimerToggleRun => self.timer.toggle_run(Instant::now()),
            UiAction::TimerReset => {
                self.timer.reset();
                self.state.invalidate();
            }
            UiAction::AiAsk => self.open_ai_prompt(),
            UiAction::AiToggleProvider => {
                let next = match self.ai_config.provider {
                    ProviderPreset::Groq => ProviderPreset::OpenRouter,
                    ProviderPreset::OpenRouter | ProviderPreset::Custom => ProviderPreset::Groq,
                };
                self.ai_config.apply_provider_preset(next);
                let _ = self.ai_config.save();
                self.voice.update_config(self.ai_config.clone());
                self.ai_status = format!("Provider: {}", next.label());
                self.ui_dirty = true;
            }
            UiAction::AiSetKey => self.open_api_key_setup(),
            UiAction::AiStop => {
                self.speech_output.stop();
                self.voice.stop_all();
                self.direct_listen_until = None;
                self.agent.set_keep_cursor_visible(false);
                self.agent.request_stop();
                self.agent.session_active_cursor_sync(false);
                self.ai_state = AiNotchState::Idle;
                self.ai_status = "Stopped".to_string();
                self.ui_dirty = true;
            }
        }
    }

    fn open_api_key_setup(&mut self) {
        self.widgets.upsert(WidgetSpec {
            id: "setup".to_string(),
            title: "Neo Setup — API Key".to_string(),
            text: "Paste your Groq (gsk_...) or OpenRouter (sk-or-...) key below (DPAPI encrypted)."
                .to_string(),
            kind: WidgetKind::SetupKey,
            anchor: WidgetAnchor::Notch,
            font_size: 13.0,
            pinned: true,
        });
    }

    fn open_ai_prompt(&mut self) {
        if !self.hotkey_registered {
            self.hotkey_registered = register_neo_hotkey(self.hwnd);
        }
        if !self.ai_config.has_any_key() {
            eprintln!("[Neo] No API key configured; opening key setup widget.");
            self.open_api_key_setup();
            return;
        }
        if !self.voice.is_session_active() {
            self.agent.clear_history();
        }
        self.direct_listen_until = Some(Instant::now() + std::time::Duration::from_secs(30));
        self.ai_state = AiNotchState::Armed;
        if self.ai_config.tts_enabled {
            crate::ai::tts::prewarm();
        }
        self.ai_status = "Armed — speak now...".to_string();
        self.ui_dirty = true;
        self.agent.set_keep_cursor_visible(true);
        self.agent.session_active_cursor_sync(true);
        eprintln!(
            "[Neo] Session activated | provider={} speech={} reply={} groq_key={} openrouter_key={}",
            self.ai_config.provider.label(),
            self.ai_config.speech_language,
            self.ai_config.reply_language,
            !self.ai_config.resolve_groq_key().is_empty(),
            !self.ai_config.resolve_openrouter_key().is_empty(),
        );
        self.voice.ensure_continuous_session(
            self.hwnd,
            WM_AI_SPEECH_EVENT,
            self.ai_config.clone(),
        );
    }

    fn process_speech_events(&mut self) {
        for ev in self.voice.drain_events() {
            match ev {
                SpeechUiEvent::ListeningStarted => {
                    if !self.agent.is_running() {
                        self.ai_state = AiNotchState::Listening { level: 0.22 };
                        self.ai_status = "Listening...".to_string();
                        self.ui_dirty = true;
                    }
                }
                SpeechUiEvent::Level(level) => {
                    if !self.agent.is_running() {
                        self.ai_state = AiNotchState::Listening { level };
                        self.ui_dirty = true;
                    }
                }
                SpeechUiEvent::ListeningEnded => {
                    if !self.agent.is_running() {
                        self.ai_state = if self.voice.is_session_active() {
                            AiNotchState::Armed
                        } else {
                            AiNotchState::Idle
                        };
                        self.ui_dirty = true;
                    }
                }
                SpeechUiEvent::Transcript(text, trace) => {
                    if is_sleep_command(&text) {
                        self.speech_output.stop();
                        self.voice.stop_all();
                        self.direct_listen_until = None;
                        self.agent.set_keep_cursor_visible(false);
                        self.agent.request_stop();
                        self.agent.clear_history();
                        self.agent.session_active_cursor_sync(false);
                        self.ai_state = AiNotchState::Idle;
                        self.ai_status = "Neo paused (Ctrl+Space to resume)".to_string();
                        self.widgets.close("prompt");
                        self.ui_dirty = true;
                        continue;
                    }
                    if is_local_stop_command(&text) {
                        self.speech_output.stop();
                        self.agent.request_stop();
                        self.ai_state = AiNotchState::Armed;
                        self.ai_status = "Task stopped (still listening for 'Neo')".to_string();
                        self.ui_dirty = true;
                        continue;
                    }

                    let has_wake = contains_wake_word(&text, &self.ai_config.wake_words);
                    if self.agent.is_running() {
                        if has_wake {
                            eprintln!("[Neo][User] (Mid-task steer) \"{text}\"");
                            self.ai_status = format!("Steering: {text}");
                            self.agent.steer_mid_task(text);
                            self.ui_dirty = true;
                        } else {
                            eprintln!("[Neo][Speech] Heard while busy (say 'Neo ...' to steer): \"{text}\"");
                        }
                        continue;
                    }

                    let in_direct_window = self
                        .direct_listen_until
                        .map(|t| Instant::now() < t)
                        .unwrap_or(false);
                    if has_wake || in_direct_window {
                        eprintln!(
                            "[Neo][User] \"{text}\" (wake={has_wake}, direct={in_direct_window})"
                        );
                        self.direct_listen_until =
                            Some(Instant::now() + std::time::Duration::from_secs(30));
                        self.ai_status = format!("Heard: {text}");
                        self.dispatch_text_prompt(text, trace);
                    } else {
                        eprintln!(
                            "[Neo][Speech] Ignored (direct window expired — start with 'Neo ...' or press Ctrl+Space): \"{text}\""
                        );
                    }
                }
                SpeechUiEvent::Error(msg) => {
                    if !self.agent.is_running() {
                        self.ai_state = if self.voice.is_session_active() {
                            AiNotchState::Armed
                        } else {
                            AiNotchState::Idle
                        };
                    }
                    self.ai_status = msg;
                    self.ui_dirty = true;
                }
            }
        }
    }

    fn dispatch_text_prompt(&mut self, prompt: String, trace: crate::ai::trace::Trace) {
        if !self.ai_config.has_any_key() {
            self.open_api_key_setup();
            return;
        }
        self.widgets.close("prompt");
        self.speech_output.stop();
        trace.log("prompt_dispatched", format_args!(""));
        self.agent.run_command(
            self.hwnd,
            WM_AI_AGENT_EVENT,
            self.ai_config.clone(),
            prompt,
            trace,
        );
    }

    fn process_agent_events(&mut self) {
        for (trace, ev) in self.agent.drain_events() {
            match ev {
                AgentUiEvent::NotchState(st, label) => {
                    if st == AiNotchState::Idle && self.voice.is_session_active() {
                        self.ai_state = AiNotchState::Armed;
                        self.ai_status = "Listening for 'Neo'...".to_string();
                    } else {
                        self.ai_state = st;
                        self.ai_status = label;
                    }
                    self.ui_dirty = true;
                }
                AgentUiEvent::CaptureExcluded(excluded) => {
                    let affinity = if excluded {
                        WDA_EXCLUDEFROMCAPTURE
                    } else {
                        WDA_NONE
                    };
                    unsafe {
                        let _ = SetWindowDisplayAffinity(self.hwnd, affinity);
                        if let Some(dock) = self.dock_hwnd {
                            let _ = SetWindowDisplayAffinity(dock, affinity);
                        }
                    }
                    self.widgets.set_capture_excluded(excluded);
                }
                AgentUiEvent::Tool(te) => match te {
                    ToolEvent::UpsertWidget(spec) => {
                        if matches!(spec.kind, WidgetKind::Reply) {
                            if let Some(trace) = trace {
                                trace.log("reply_widget_submitted", format_args!(""));
                            }
                            if self.ai_config.tts_enabled && !self.agent.is_aborted() {
                                self.speech_output.speak(&spec.text, trace);
                            }
                        }
                        self.widgets.upsert(spec);
                    }
                    ToolEvent::UpdateWidget {
                        id,
                        text,
                        font_size,
                        anchor,
                        close,
                    } => {
                        let _ = self.widgets.update_existing(&id, text, font_size, anchor, close);
                    }
                    ToolEvent::ClearWidgets => self.widgets.clear_all(),
                    ToolEvent::SetClickThrough(on) => self.widgets.set_click_through(on),
                    ToolEvent::RequestConfirm(reason) => {
                        self.widgets.upsert(WidgetSpec {
                            id: "confirm".to_string(),
                            title: "Neo — Confirm Action".to_string(),
                            text: reason,
                            kind: WidgetKind::ConfirmGate,
                            anchor: WidgetAnchor::Notch,
                            font_size: 13.5,
                            pinned: true,
                        });
                    }
                },
                AgentUiEvent::SwitchSpeechLanguage {
                    speech_lang,
                    reply_lang,
                } => {
                    self.ai_config.speech_language = speech_lang.to_string();
                    self.ai_config.reply_language = reply_lang.to_string();
                    let _ = self.ai_config.save();
                    self.voice.update_config(self.ai_config.clone());
                    self.ai_status = format!("Language: {reply_lang}");
                    self.ui_dirty = true;
                }
                AgentUiEvent::SwitchProvider(preset) => {
                    self.ai_config.apply_provider_preset(preset);
                    let _ = self.ai_config.save();
                    self.voice.update_config(self.ai_config.clone());
                    self.ai_status = format!("Provider: {}", preset.label());
                    self.ui_dirty = true;
                }
                AgentUiEvent::AdjustReplyFont(delta) => {
                    self.ai_config.default_font_size =
                        (self.ai_config.default_font_size + delta).clamp(11.0, 28.0);
                    let _ = self.ai_config.save();
                    if !self.widgets.update_existing(
                        "reply",
                        None,
                        Some(self.ai_config.default_font_size),
                        None,
                        false,
                    ) {
                        self.widgets.upsert(WidgetSpec {
                            id: "reply".to_string(),
                            title: "Neo".to_string(),
                            text: format!("Text size set to {:.0}px.", self.ai_config.default_font_size),
                            kind: WidgetKind::Reply,
                            anchor: WidgetAnchor::Auto,
                            font_size: self.ai_config.default_font_size,
                            pinned: false,
                        });
                    }
                }
                AgentUiEvent::Finished => {
                    if self.voice.is_session_active() {
                        self.direct_listen_until =
                            Some(Instant::now() + std::time::Duration::from_secs(30));
                        self.ai_state = AiNotchState::Armed;
                        self.ai_status = "Listening for 'Neo'...".to_string();
                    }
                    self.ui_dirty = true;
                }
            }
        }
    }

    fn toggle_user_visibility(&mut self) {
        self.user_visible = !self.user_visible;
        self.sync_visibility();
        if self.currently_shown {
            self.tick();
        }
    }
}

pub fn create_and_show_notch() -> Result<HWND> {
    unsafe {
        let hinstance = GetModuleHandleW(None)?;
        let class_name = w!("MacStyleNotchWindow");

        let wc = WNDCLASSEXW {
            cbSize: size_of::<WNDCLASSEXW>() as u32,
            lpfnWndProc: Some(wnd_proc),
            hInstance: hinstance.into(),
            hCursor: LoadCursorW(None, IDC_ARROW).unwrap_or_default(),
            lpszClassName: class_name,
            ..Default::default()
        };
        RegisterClassExW(&wc);

        let initial_mon = query_primary_monitor(HWND::default());
        let initial = compute_placement_for_dip(initial_mon, NOTCH_WIDTH_DIP, NOTCH_HEIGHT_DIP);
        let hwnd = CreateWindowExW(
            WS_EX_LAYERED | WS_EX_TOPMOST | WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE,
            class_name,
            w!("Mac Style Notch"),
            WS_POPUP | WS_VISIBLE,
            initial.origin.x,
            initial.origin.y,
            initial.width,
            initial.height,
            None,
            None,
            hinstance,
            None,
        )?;

        let now = Instant::now();
        let monitor = query_primary_monitor(hwnd);
        let placement = compute_placement_for_dip(monitor, NOTCH_WIDTH_DIP, NOTCH_HEIGHT_DIP);

        let ai_config = AiConfig::load_or_default();
        register_owner_hwnd(hwnd);
        let hotkey_registered = register_neo_hotkey(hwnd);

        let mut app = Box::new(AppWindow {
            hwnd,
            started_at: now,
            state: EyeState::new(now),
            context: ContextDetector::new(hwnd, now),
            panel: ExpandedPanelState::new(now),
            media: MediaController::start(),
            volume: VolumeMonitor::new(now),
            timer: TimerState::new(),
            renderer: NotchRenderer::new()?,
            tray: TrayIcon::new(hwnd).ok(),
            dock_hwnd: None,
            monitor,
            placement,
            user_visible: true,
            hidden_for_fullscreen: false,
            currently_shown: true,
            ui_dirty: true,
            last_media: MediaSnapshot::default(),
            last_clock: query_local_clock_12h(),
            last_battery: query_battery_status(),
            last_hover_dip: None,
            last_volume_overlay: None,
            ai_config,
            ai_state: AiNotchState::Idle,
            ai_status: "Ready (Ctrl+Space)".to_string(),
            widgets: WidgetManager::new(hwnd),
            agent: AgentCoordinator::new(),
            voice: VoiceController::new(),
            speech_output: SpeechOutput::default(),
            hotkey_registered,
            direct_listen_until: None,
        });

        app.tick();

        let app_ptr = Box::into_raw(app);
        SetWindowLongPtrW(hwnd, GWLP_USERDATA, app_ptr as isize);
        let _ = SetTimer(hwnd, FRAME_TIMER_ID, FRAME_INTERVAL_MS, None);

        Ok(hwnd)
    }
}

pub fn set_dock_hwnd(notch_hwnd: HWND, dock_hwnd: HWND) {
    unsafe {
        let ptr = GetWindowLongPtrW(notch_hwnd, GWLP_USERDATA) as *mut AppWindow;
        if !ptr.is_null() {
            (*ptr).dock_hwnd = Some(dock_hwnd);
        }
    }
}

pub(crate) fn query_primary_monitor(hwnd: HWND) -> MonitorMetrics {
    unsafe {
        let monitor = MonitorFromPoint(POINT { x: 0, y: 0 }, MONITOR_DEFAULTTOPRIMARY);
        let mut info = MONITORINFO {
            cbSize: size_of::<MONITORINFO>() as u32,
            ..Default::default()
        };
        let _ = GetMonitorInfoW(monitor, &mut info);

        let dpi = if !hwnd.is_invalid() {
            let d = GetDpiForWindow(hwnd);
            if d > 0 { d } else { 96 }
        } else {
            96
        };

        MonitorMetrics {
            rc: info.rcMonitor,
            dpi,
        }
    }
}

fn compute_placement_for_dip(mon: MonitorMetrics, w_dip: f32, h_dip: f32) -> Placement {
    let scale = (mon.dpi as f32 / 96.0).max(1.0);
    let width = (w_dip * scale).round() as i32;
    let height = (h_dip * scale).round() as i32;

    let monitor_w = (mon.rc.right - mon.rc.left).max(1);
    let monitor_h = (mon.rc.bottom - mon.rc.top).max(1);
    let x = mon.rc.left + (monitor_w - width) / 2;
    let y = mon.rc.top;

    Placement {
        origin: POINT { x, y },
        width,
        height,
        dpi: mon.dpi,
        screen_size: (monitor_w as f32, monitor_h as f32),
    }
}

fn format_clock_12h(hour_24: u16, minute: u16) -> String {
    let period = if hour_24 >= 12 { "PM" } else { "AM" };
    let hour_12 = match hour_24 % 12 {
        0 => 12,
        h => h,
    };
    format!("{hour_12}:{minute:02} {period}")
}

pub(crate) fn query_local_clock_12h() -> String {
    let st: SYSTEMTIME = unsafe { GetLocalTime() };
    format_clock_12h(st.wHour, st.wMinute)
}

pub(crate) fn query_local_date_short() -> String {
    let st: SYSTEMTIME = unsafe { GetLocalTime() };
    format!("{:02}/{:02}/{}", st.wMonth, st.wDay, st.wYear)
}

pub(crate) fn query_battery_info() -> (Option<u8>, bool, String) {
    let mut sps = SYSTEM_POWER_STATUS::default();
    let ok = unsafe { GetSystemPowerStatus(&mut sps).is_ok() };
    if !ok {
        return (None, false, "--".into());
    }
    let charging = sps.ACLineStatus == 1 || (sps.BatteryFlag & 8) != 0;
    if sps.BatteryLifePercent <= 100 {
        (Some(sps.BatteryLifePercent), charging, format!("{}%", sps.BatteryLifePercent))
    } else {
        (None, charging, "AC".into())
    }
}

pub(crate) fn query_battery_status() -> String {
    let (pct, charging, text) = query_battery_info();
    if let Some(p) = pct {
        if charging {
            format!("⚡{p}%")
        } else {
            format!("{p}%")
        }
    } else {
        text
    }
}

unsafe extern "system" fn wnd_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    if msg == WM_NCCREATE {
        return DefWindowProcW(hwnd, msg, wparam, lparam);
    }

    let ptr = GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *mut AppWindow;
    if ptr.is_null() {
        return DefWindowProcW(hwnd, msg, wparam, lparam);
    }
    let app = &mut *ptr;

    match msg {
        WM_TIMER => {
            if wparam.0 == FRAME_TIMER_ID {
                app.tick();
            }
            LRESULT(0)
        }
        WM_MOUSEACTIVATE => LRESULT(MA_NOACTIVATE as isize),
        WM_SETCURSOR => {
            if (lparam.0 & 0xFFFF) as u32 == HTCLIENT {
                if let Ok(arrow) = LoadCursorW(None, IDC_ARROW) {
                    SetCursor(arrow);
                }
                return LRESULT(1);
            }
            DefWindowProcW(hwnd, msg, wparam, lparam)
        }
        WM_HOTKEY => {
            if wparam.0 as i32 == HOTKEY_AI_TRIGGER {
                if crate::ai::tts::is_playing() {
                    app.speech_output.stop();
                } else {
                    app.open_ai_prompt();
                }
                app.tick();
            }
            LRESULT(0)
        }
        WM_AI_SAVE_KEY => {
            if let Some(raw) = take_submitted_api_key() {
                let secret = SecretKey::new(raw);
                match app.ai_config.set_api_key(&secret) {
                    Ok(preset) if app.ai_config.save().is_ok() => {
                        app.voice.update_config(app.ai_config.clone());
                        app.ai_status = format!("Saved {} key (DPAPI)", preset.label());
                        app.open_ai_prompt();
                    }
                    _ => {
                        app.ai_status = "Failed to save API key".to_string();
                    }
                }
                app.ui_dirty = true;
                app.tick();
            }
            LRESULT(0)
        }
        WM_AI_SUBMIT_PROMPT => {
            if let Some(prompt) = take_submitted_prompt() {
                app.dispatch_text_prompt(prompt, crate::ai::trace::Trace::new(Instant::now()));
                app.tick();
            }
            LRESULT(0)
        }
        WM_AI_STOP_REQUESTED => {
            app.speech_output.stop();
            app.voice.stop_all();
            app.direct_listen_until = None;
            app.agent.set_keep_cursor_visible(false);
            app.agent.request_stop();
            app.agent.clear_history();
            app.agent.session_active_cursor_sync(false);
            app.ai_state = AiNotchState::Idle;
            app.ai_status = "Stopped".to_string();
            app.ui_dirty = true;
            app.tick();
            LRESULT(0)
        }
        WM_AI_CONFIRM_DECISION => {
            app.agent.submit_confirm(wparam.0 != 0);
            LRESULT(0)
        }
        WM_AI_AGENT_EVENT => {
            app.process_agent_events();
            app.tick();
            LRESULT(0)
        }
        WM_AI_SPEECH_EVENT => {
            app.process_speech_events();
            app.tick();
            LRESULT(0)
        }
        WM_LBUTTONUP => {
            app.handle_left_click(lparam);
            LRESULT(0)
        }
        WM_DISPLAYCHANGE | WM_DPICHANGED | WM_SETTINGCHANGE => {
            app.refresh_monitor();
            app.tick();
            LRESULT(0)
        }
        WM_TRAYICON => {
            let event = lparam.0 as u32;
            match event {
                WM_LBUTTONUP => {
                    app.toggle_user_visibility();
                }
                WM_RBUTTONUP => {
                    if let Some(tray) = &app.tray {
                        let dock_state = app.dock_hwnd.map(query_dock_state);
                        let state = TrayMenuState {
                            notch_visible: app.user_visible,
                            dock_visible: dock_state.map(|s| s.visible).unwrap_or(false),
                            replace_taskbar: dock_state.map(|s| s.replace_taskbar).unwrap_or(false),
                            dock_autohide: dock_state.map(|s| s.auto_hide).unwrap_or(false),
                            taskbar_hidden: dock_state.map(|s| s.taskbar_hidden).unwrap_or(false),
                            autostart_enabled: autostart::is_enabled(),
                            genie_enabled: dock_state.map(|s| s.genie_enabled).unwrap_or(true),
                        };
                        let _ = tray.show_context_menu(state);
                    }
                }
                _ => {}
            }
            LRESULT(0)
        }
        WM_CONTROL_PANEL_REQUEST => {
            if let Some(request) = control_panel::take_request() {
                control_panel::respond(app.handle_panel_request(request));
            }
            LRESULT(0)
        }
        WM_COMMAND => {
            let cmd = wparam.0 & 0xFFFF;
            match cmd {
                CMD_CONTROL_PANEL => {
                    if let Err(err) = control_panel::open(hwnd, app.control_panel_snapshot()) {
                        eprintln!("Control panel could not open: {err}");
                    }
                }
                CMD_TOGGLE_NOTCH => app.toggle_user_visibility(),
                CMD_TOGGLE_DOCK => {
                    if let Some(dock) = app.dock_hwnd {
                        let _ = PostMessageW(dock, WM_DOCK_TOGGLE_VISIBLE, WPARAM(0), LPARAM(0));
                    }
                }
                CMD_TOGGLE_REPLACE_TASKBAR => {
                    if let Some(dock) = app.dock_hwnd {
                        let _ = PostMessageW(dock, WM_DOCK_TOGGLE_REPLACE, WPARAM(0), LPARAM(0));
                    }
                }
                CMD_TOGGLE_DOCK_AUTOHIDE => {
                    if let Some(dock) = app.dock_hwnd {
                        let _ = PostMessageW(dock, WM_DOCK_TOGGLE_AUTOHIDE, WPARAM(0), LPARAM(0));
                    }
                }
                CMD_TOGGLE_GENIE => {
                    if let Some(dock) = app.dock_hwnd {
                        let _ = PostMessageW(dock, WM_DOCK_TOGGLE_GENIE, WPARAM(0), LPARAM(0));
                    }
                }
                CMD_RESTORE_TASKBAR => {
                    if let Some(dock) = app.dock_hwnd {
                        let _ = PostMessageW(dock, WM_DOCK_RESTORE_TASKBAR, WPARAM(0), LPARAM(0));
                    } else {
                        restore_taskbar();
                    }
                }
                CMD_TOGGLE_AUTOSTART => {
                    let next = !autostart::is_enabled();
                    let _ = autostart::set_enabled(next);
                }
                CMD_QUIT => {
                    if let Some(dock) = app.dock_hwnd.take() {
                        let _ = DestroyWindow(dock);
                    }
                    restore_taskbar();
                    let _ = DestroyWindow(hwnd);
                }
                _ => {}
            }
            LRESULT(0)
        }
        WM_CLOSE => {
            if let Some(dock) = app.dock_hwnd.take() {
                let _ = DestroyWindow(dock);
            }
            restore_taskbar();
            let _ = DestroyWindow(hwnd);
            LRESULT(0)
        }
        WM_ENDSESSION => {
            if wparam.0 != 0 {
                restore_taskbar();
            }
            LRESULT(0)
        }
        WM_DESTROY => {
            app.voice.stop_all();
            app.agent.request_stop();
            let _ = UnregisterHotKey(hwnd, HOTKEY_AI_TRIGGER);
            if let Some(dock) = app.dock_hwnd.take() {
                let _ = DestroyWindow(dock);
            }
            restore_taskbar();
            let _ = KillTimer(hwnd, FRAME_TIMER_ID);
            SetWindowLongPtrW(hwnd, GWLP_USERDATA, 0);
            drop(Box::from_raw(ptr));
            PostQuitMessage(0);
            LRESULT(0)
        }
        _ => DefWindowProcW(hwnd, msg, wparam, lparam),
    }
}

#[cfg(test)]
mod tests {
    use super::format_clock_12h;

    #[test]
    fn formats_12_hour_clock_with_am_pm() {
        assert_eq!(format_clock_12h(0, 5), "12:05 AM");
        assert_eq!(format_clock_12h(9, 30), "9:30 AM");
        assert_eq!(format_clock_12h(12, 0), "12:00 PM");
        assert_eq!(format_clock_12h(13, 36), "1:36 PM");
    }
}
