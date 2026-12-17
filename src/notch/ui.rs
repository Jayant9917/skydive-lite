use std::time::{Duration, Instant};

use crate::notch::eye_state::{
    AiNotchState, NOTCH_BOTTOM_RADIUS_DIP, NOTCH_HEIGHT_DIP, NOTCH_WIDTH_DIP,
};
use crate::notch::media::MediaSnapshot;
use crate::notch::timer::TimerMode;
use crate::system::volume::VolumeOverlay;

// Reduced >22% in width and height (~39% smaller drawer area) vs 440x198.
pub const EXPANDED_WIDTH_DIP: f32 = 344.0;
pub const EXPANDED_HEIGHT_DIP: f32 = 152.0;
pub const EXPANDED_BOTTOM_RADIUS_DIP: f32 = 20.0;

const HOVER_CLOSE_GRACE: Duration = Duration::from_millis(300);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NotchTab {
    Media,
    Timer,
    Ai,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ButtonIcon {
    None,
    Prev,
    Play,
    Pause,
    Next,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum UiAction {
    SelectTab(NotchTab),
    MediaPrev,
    MediaPlayPause,
    MediaNext,
    TimerSetMode(TimerMode),
    TimerToggleRun,
    TimerReset,
    AiAsk,
    AiToggleProvider,
    AiSetKey,
    AiStop,
}

#[derive(Debug, Clone)]
pub struct UiButton {
    pub rect: (f32, f32, f32, f32),
    pub label: String,
    pub icon: ButtonIcon,
    pub action: UiAction,
    pub active: bool,
    pub accent: bool,
    pub borderless: bool,
    pub radius: f32,
}

/// Manages collapse/expand animation, active tab, and hit-test layout in DIPs.
pub struct ExpandedPanelState {
    pub expanded: bool,
    pub expand_t: f32,
    pub active_tab: NotchTab,
    hover_leave_since: Option<Instant>,
    last_step_at: Instant,
}

impl ExpandedPanelState {
    pub fn new(now: Instant) -> Self {
        Self {
            expanded: false,
            expand_t: 0.0,
            active_tab: NotchTab::Media,
            hover_leave_since: None,
            last_step_at: now,
        }
    }

    pub fn update_hover(&mut self, now: Instant, pointer_inside: bool) -> bool {
        let dt = now
            .saturating_duration_since(self.last_step_at)
            .as_secs_f32()
            .clamp(0.001, 0.1);
        self.last_step_at = now;

        if pointer_inside {
            self.hover_leave_since = None;
            self.expanded = true;
        } else if self.expanded {
            let leave_start = *self.hover_leave_since.get_or_insert(now);
            if now.saturating_duration_since(leave_start) >= HOVER_CLOSE_GRACE {
                self.expanded = false;
                self.hover_leave_since = None;
            }
        }

        let target = if self.expanded { 1.0 } else { 0.0 };
        let rate = 1.0 - (-16.0 * dt).exp();
        let next = self.expand_t + (target - self.expand_t) * rate;
        let snapped = if (target - next).abs() < 0.002 {
            target
        } else {
            next
        };

        let changed = (snapped - self.expand_t).abs() > 0.0005;
        self.expand_t = snapped;
        changed
    }

    pub fn current_dimensions(&self) -> (f32, f32, f32) {
        let t = smoothstep(self.expand_t);
        let w = lerp(NOTCH_WIDTH_DIP, EXPANDED_WIDTH_DIP, t);
        let h = lerp(NOTCH_HEIGHT_DIP, EXPANDED_HEIGHT_DIP, t);
        let r = lerp(NOTCH_BOTTOM_RADIUS_DIP, EXPANDED_BOTTOM_RADIUS_DIP, t);
        (w, h, r)
    }
}

pub struct PanelViewData<'a> {
    pub tab: NotchTab,
    pub clock_text: &'a str,
    pub battery_text: &'a str,
    pub media: &'a MediaSnapshot,
    pub timer_mode: TimerMode,
    pub timer_text: &'a str,
    pub timer_running: bool,
    pub timer_active: bool,
    pub timer_progress: f32,
    pub volume_overlay: Option<VolumeOverlay>,
    pub ai_state: AiNotchState,
    pub ai_status: &'a str,
    pub ai_provider_label: &'a str,
}

pub fn build_buttons(data: &PanelViewData<'_>) -> Vec<UiButton> {
    let mut buttons = Vec::with_capacity(8);

    // 3 centered tabs between 12h clock (left) and battery (right).
    let tab_specs: [(NotchTab, &str, f32); 3] = [
        (NotchTab::Media, "Media", 48.0),
        (NotchTab::Timer, "Timer", 48.0),
        (NotchTab::Ai, "Neo", 40.0),
    ];
    let total_w = 48.0 + 6.0 + 48.0 + 6.0 + 40.0;
    let mut tab_x = (EXPANDED_WIDTH_DIP - total_w) * 0.5;
    for (tab, label, w) in tab_specs {
        buttons.push(UiButton {
            rect: (tab_x, 8.0, tab_x + w, 28.0),
            label: label.to_string(),
            icon: ButtonIcon::None,
            action: UiAction::SelectTab(tab),
            active: data.tab == tab,
            accent: false,
            borderless: true,
            radius: 10.0,
        });
        tab_x += w + 6.0;
    }

    match data.tab {
        NotchTab::Media => {
            // Centered transport controls: Prev (38), Play/Pause (52), Next (38), 10px gaps.
            let total_ctrl_w = 38.0 + 10.0 + 52.0 + 10.0 + 38.0;
            let start_x = (EXPANDED_WIDTH_DIP - total_ctrl_w) * 0.5;
            buttons.push(UiButton {
                rect: (start_x, 108.0, start_x + 38.0, 138.0),
                label: String::new(),
                icon: ButtonIcon::Prev,
                action: UiAction::MediaPrev,
                active: false,
                accent: false,
                borderless: true,
                radius: 15.0,
            });
            buttons.push(UiButton {
                rect: (start_x + 48.0, 108.0, start_x + 100.0, 138.0),
                label: String::new(),
                icon: if data.media.playing {
                    ButtonIcon::Pause
                } else {
                    ButtonIcon::Play
                },
                action: UiAction::MediaPlayPause,
                active: false,
                accent: true,
                borderless: false,
                radius: 15.0,
            });
            buttons.push(UiButton {
                rect: (start_x + 110.0, 108.0, start_x + 148.0, 138.0),
                label: String::new(),
                icon: ButtonIcon::Next,
                action: UiAction::MediaNext,
                active: false,
                accent: false,
                borderless: true,
                radius: 15.0,
            });
        }
        NotchTab::Timer => {
            let modes = [TimerMode::Pomodoro, TimerMode::Focus, TimerMode::Break];
            let mode_w = 56.0;
            let mode_gap = 8.0;
            let modes_total = mode_w * 3.0 + mode_gap * 2.0;
            let mut mx = (EXPANDED_WIDTH_DIP - modes_total) * 0.5;
            for mode in modes {
                buttons.push(UiButton {
                    rect: (mx, 40.0, mx + mode_w, 60.0),
                    label: mode.label().into(),
                    icon: ButtonIcon::None,
                    action: UiAction::TimerSetMode(mode),
                    active: data.timer_mode == mode,
                    accent: false,
                    borderless: true,
                    radius: 9.0,
                });
                mx += mode_w + mode_gap;
            }

            let ctrl_total = 78.0 + 10.0 + 68.0;
            let cx = (EXPANDED_WIDTH_DIP - ctrl_total) * 0.5;
            buttons.push(UiButton {
                rect: (cx, 114.0, cx + 78.0, 140.0),
                label: if data.timer_running {
                    "Pause".into()
                } else {
                    "Start".into()
                },
                icon: ButtonIcon::None,
                action: UiAction::TimerToggleRun,
                active: false,
                accent: true,
                borderless: false,
                radius: 13.0,
            });
            buttons.push(UiButton {
                rect: (cx + 88.0, 114.0, cx + 156.0, 140.0),
                label: if data.timer_active {
                    "Stop".into()
                } else {
                    "Reset".into()
                },
                icon: ButtonIcon::None,
                action: UiAction::TimerReset,
                active: false,
                accent: false,
                borderless: true,
                radius: 13.0,
            });
        }
        NotchTab::Ai => {
            let ask_w = 74.0;
            let prov_w = 84.0;
            let key_w = 56.0;
            let stop_w = 54.0;
            let gap = 6.0;
            let total = ask_w + prov_w + key_w + stop_w + gap * 3.0;
            let mut ax = (EXPANDED_WIDTH_DIP - total) * 0.5;
            buttons.push(UiButton {
                rect: (ax, 112.0, ax + ask_w, 140.0),
                label: "Ask Neo".into(),
                icon: ButtonIcon::None,
                action: UiAction::AiAsk,
                active: false,
                accent: true,
                borderless: false,
                radius: 14.0,
            });
            ax += ask_w + gap;
            buttons.push(UiButton {
                rect: (ax, 112.0, ax + prov_w, 140.0),
                label: data.ai_provider_label.into(),
                icon: ButtonIcon::None,
                action: UiAction::AiToggleProvider,
                active: false,
                accent: false,
                borderless: true,
                radius: 14.0,
            });
            ax += prov_w + gap;
            buttons.push(UiButton {
                rect: (ax, 112.0, ax + key_w, 140.0),
                label: "Key".into(),
                icon: ButtonIcon::None,
                action: UiAction::AiSetKey,
                active: false,
                accent: false,
                borderless: true,
                radius: 14.0,
            });
            ax += key_w + gap;
            buttons.push(UiButton {
                rect: (ax, 112.0, ax + stop_w, 140.0),
                label: "Stop".into(),
                icon: ButtonIcon::None,
                action: UiAction::AiStop,
                active: !matches!(data.ai_state, AiNotchState::Idle),
                accent: false,
                borderless: true,
                radius: 14.0,
            });
        }
    }

    buttons
}

pub fn hit_test_buttons(buttons: &[UiButton], x_dip: f32, y_dip: f32) -> Option<UiAction> {
    buttons.iter().find_map(|btn| {
        let (l, t, r, b) = btn.rect;
        if x_dip >= l && x_dip <= r && y_dip >= t && y_dip <= b {
            Some(btn.action)
        } else {
            None
        }
    })
}

pub fn truncate(text: &str, max_chars: usize) -> String {
    let mut chars = text.chars();
    let collected: String = chars.by_ref().take(max_chars).collect();
    if chars.next().is_some() {
        format!("{collected}…")
    } else {
        collected
    }
}

fn lerp(a: f32, b: f32, t: f32) -> f32 {
    a + (b - a) * t
}

fn smoothstep(t: f32) -> f32 {
    let c = t.clamp(0.0, 1.0);
    c * c * (3.0 - 2.0 * c)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn expands_on_hover_and_collapses_after_grace_delay() {
        let t0 = Instant::now();
        let mut panel = ExpandedPanelState::new(t0);

        panel.update_hover(t0 + Duration::from_millis(16), true);
        assert!(panel.expanded);

        panel.update_hover(t0 + Duration::from_millis(100), false);
        assert!(panel.expanded);

        panel.update_hover(t0 + Duration::from_millis(400), false);
        assert!(!panel.expanded);
    }

    #[test]
    fn hit_tests_header_tabs_and_centered_media_controls() {
        let data = PanelViewData {
            tab: NotchTab::Media,
            clock_text: "1:15 PM",
            battery_text: "95%",
            media: &MediaSnapshot::default(),
            timer_mode: TimerMode::Pomodoro,
            timer_text: "25:00",
            timer_running: false,
            timer_active: false,
            timer_progress: 0.0,
            volume_overlay: None,
            ai_state: AiNotchState::Idle,
            ai_status: "Ready",
            ai_provider_label: "Groq",
        };
        let buttons = build_buttons(&data);
        assert_eq!(
            hit_test_buttons(&buttons, 120.0, 18.0),
            Some(UiAction::SelectTab(NotchTab::Media))
        );
        assert_eq!(
            hit_test_buttons(&buttons, 175.0, 18.0),
            Some(UiAction::SelectTab(NotchTab::Timer))
        );
        assert_eq!(
            hit_test_buttons(&buttons, 172.0, 122.0),
            Some(UiAction::MediaPlayPause)
        );
    }
}
