use std::time::{Duration, Instant};

use crate::system::context::{ContextSnapshot, WorkMode};

/// Logical dimensions of the collapsed P0 notch in DIPs (96 DPI).
pub const NOTCH_WIDTH_DIP: f32 = 200.0;
pub const NOTCH_HEIGHT_DIP: f32 = 34.0;
pub const NOTCH_BOTTOM_RADIUS_DIP: f32 = 15.0;

#[derive(Debug, Clone, Copy, PartialEq)]
#[allow(dead_code)]
pub enum AiNotchState {
    Idle,
    Armed,
    Listening { level: f32 },
    Thinking,
    Acting,
    WaitingConfirm,
    Speaking,
}

impl Default for AiNotchState {
    fn default() -> Self {
        Self::Idle
    }
}

const IDLE_THRESHOLD: Duration = Duration::from_secs(3);
const SLEEPY_IDLE_MS: u32 = 25_000;
const MOVE_EPSILON_PX: i32 = 2;
const FAST_FLICK_SPEED_PX_PER_SEC: f32 = 2_600.0;
const SURPRISED_DURATION: Duration = Duration::from_millis(420);

/// Idle gestures played when the pointer has been still for at least 3 seconds.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum IdleGesture {
    Blink,
    WinkLeft,
    WinkRight,
    Squint,
    GlanceLeft,
    GlanceRight,
}

impl IdleGesture {
    fn duration(self) -> Duration {
        match self {
            IdleGesture::Blink => Duration::from_millis(220),
            IdleGesture::WinkLeft | IdleGesture::WinkRight => Duration::from_millis(320),
            IdleGesture::Squint => Duration::from_millis(950),
            IdleGesture::GlanceLeft | IdleGesture::GlanceRight => Duration::from_millis(1200),
        }
    }
}

/// Snapshot passed to the renderer each time a redraw is required.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct EyePose {
    /// Normalized horizontal gaze offset in [-1.0, 1.0].
    pub look_x: f32,
    /// Normalized vertical gaze offset in [-1.0, 1.0].
    pub look_y: f32,
    /// Left eyelid openness in [0.05, 1.18] (1.0 = normal, >1.0 = wide/surprised).
    pub left_open: f32,
    /// Right eyelid openness in [0.05, 1.18].
    pub right_open: f32,
    /// Vertical pupil squash when focused or squinting [0.0, 1.0].
    pub squint_amount: f32,
    /// Pupil size multiplier (smaller when surprised, slightly larger when attentive).
    pub pupil_scale: f32,
    /// Happy crescent smile blend in [0.0, 1.0] (1.0 = curved `^ ^` eyes).
    pub happy_amount: f32,
}

impl Default for EyePose {
    fn default() -> Self {
        Self {
            look_x: 0.0,
            look_y: 0.0,
            left_open: 1.0,
            right_open: 1.0,
            squint_amount: 0.0,
            pupil_scale: 1.0,
            happy_amount: 0.0,
        }
    }
}

struct ActiveGesture {
    kind: IdleGesture,
    started_at: Instant,
}

/// Tracks pointer position, local work context, smooth gaze, and eye expressions.
pub struct EyeState {
    last_cursor: Option<(i32, i32)>,
    last_move_at: Instant,
    last_tick_at: Instant,
    surprised_until: Option<Instant>,
    target_look_x: f32,
    target_look_y: f32,
    current_look_x: f32,
    current_look_y: f32,
    left_open: f32,
    right_open: f32,
    squint_amount: f32,
    pupil_scale: f32,
    happy_amount: f32,
    active_gesture: Option<ActiveGesture>,
    next_gesture_at: Instant,
    rng_state: u64,
    last_rendered_pose: Option<EyePose>,
    phase_secs: f32,
}

impl EyeState {
    pub fn new(now: Instant) -> Self {
        Self {
            last_cursor: None,
            last_move_at: now,
            last_tick_at: now,
            surprised_until: None,
            target_look_x: 0.0,
            target_look_y: 0.0,
            current_look_x: 0.0,
            current_look_y: 0.0,
            left_open: 1.0,
            right_open: 1.0,
            squint_amount: 0.0,
            pupil_scale: 1.0,
            happy_amount: 0.0,
            active_gesture: None,
            next_gesture_at: now + IDLE_THRESHOLD + Duration::from_millis(600),
            rng_state: 0x9E37_79B9_7F4A_7C15,
            last_rendered_pose: None,
            phase_secs: 0.0,
        }
    }

    /// Forces the next `step` call to report `needs_redraw = true` (e.g. on DPI/resize).
    pub fn invalidate(&mut self) {
        self.last_rendered_pose = None;
    }

    /// Advances gaze tracking and context-aware expressions; returns `(pose, needs_redraw)`.
    pub fn step(
        &mut self,
        now: Instant,
        cursor: (i32, i32),
        notch_rect: (i32, i32, i32, i32),
        screen_size: (f32, f32),
        ctx: ContextSnapshot,
    ) -> (EyePose, bool) {
        let dt = now
            .saturating_duration_since(self.last_tick_at)
            .as_secs_f32()
            .clamp(0.001, 0.1);
        self.last_tick_at = now;
        self.phase_secs = (self.phase_secs + dt) % 3600.0;

        let notch_center = (
            (notch_rect.0 + notch_rect.2) as f32 * 0.5,
            (notch_rect.1 + notch_rect.3) as f32 * 0.5,
        );

        let hovering_notch = cursor.0 >= notch_rect.0 - 12
            && cursor.0 <= notch_rect.2 + 12
            && cursor.1 >= notch_rect.1
            && cursor.1 <= notch_rect.3 + 12;

        let (moved, speed_px_per_sec) = match self.last_cursor {
            None => {
                self.last_cursor = Some(cursor);
                (true, 0.0)
            }
            Some((prev_x, prev_y)) => {
                let dx = cursor.0 - prev_x;
                let dy = cursor.1 - prev_y;
                if dx.abs() >= MOVE_EPSILON_PX || dy.abs() >= MOVE_EPSILON_PX {
                    self.last_cursor = Some(cursor);
                    let dist = ((dx * dx + dy * dy) as f32).sqrt();
                    (true, dist / dt)
                } else {
                    (false, 0.0)
                }
            }
        };

        if moved {
            self.last_move_at = now;
            self.active_gesture = None;
            if speed_px_per_sec >= FAST_FLICK_SPEED_PX_PER_SEC && !hovering_notch {
                self.surprised_until = Some(now + SURPRISED_DURATION);
            }
            let (tx, ty) = compute_gaze_target(cursor, notch_center, screen_size);
            self.target_look_x = tx;
            self.target_look_y = ty;
        }

        let is_surprised = self
            .surprised_until
            .map(|until| now < until)
            .unwrap_or(false);
        if !is_surprised {
            self.surprised_until = None;
        }

        let mouse_idle = now.saturating_duration_since(self.last_move_at) >= IDLE_THRESHOLD;
        let typing_focused = !moved && mouse_idle && ctx.recent_input;
        let deeply_sleepy =
            !moved && !hovering_notch && ctx.input_idle_ms >= SLEEPY_IDLE_MS;

        // Baseline expression shaped by the active work context.
        let (mut base_open, mut base_squint, mut base_pupil_scale): (f32, f32, f32) =
            match ctx.work_mode {
            WorkMode::Coding => (0.86, 0.22, 0.96),
            WorkMode::Browsing => (1.05, 0.0, 1.05),
            WorkMode::Media => (0.94, 0.08, 1.04),
            WorkMode::Design => (1.02, 0.0, 1.06),
            WorkMode::Normal => (1.0, 0.0, 1.0),
        };

        if hovering_notch {
            // Happy smile arcs when cursor rests over/near the notch.
            self.target_look_x = 0.0;
            self.target_look_y = 0.0;
            self.active_gesture = None;
        } else if is_surprised {
            base_open = 1.16;
            base_squint = 0.0;
            base_pupil_scale = 0.80;
        } else if deeply_sleepy {
            self.target_look_x = 0.0;
            self.target_look_y = 0.20;
            self.active_gesture = None;
            let breath = (self.phase_secs * 1.4).sin() * 0.04;
            base_open = 0.24 + breath;
            base_squint = 0.4;
        } else if typing_focused {
            // User is typing / reading without moving mouse: subtle focused scan!
            self.active_gesture = None;
            let scan = match ctx.work_mode {
                WorkMode::Coding => (self.phase_secs * 1.9).sin() * 0.28,
                WorkMode::Browsing => (self.phase_secs * 1.3).sin() * 0.22,
                _ => 0.0,
            };
            self.target_look_x = scan;
            self.target_look_y = 0.26;
            base_open = (base_open * 0.90).min(0.84);
            base_squint = base_squint.max(0.28);
        } else if mouse_idle {
            // Pointer still and not typing: look straight out and trigger idle gestures.
            self.target_look_x = 0.0;
            self.target_look_y = 0.0;
            if self.active_gesture.is_none() && now >= self.next_gesture_at {
                let gesture = self.pick_idle_gesture();
                self.active_gesture = Some(ActiveGesture {
                    kind: gesture,
                    started_at: now,
                });
            }
        }

        let (gesture_look_x, gesture_look_y, g_left, g_right, g_squint) =
            self.evaluate_gesture(now);

        let goal_x = gesture_look_x.unwrap_or(self.target_look_x);
        let goal_y = gesture_look_y.unwrap_or(self.target_look_y);
        let goal_left = (base_open * g_left).clamp(0.05, 1.18);
        let goal_right = (base_open * g_right).clamp(0.05, 1.18);
        let goal_squint = base_squint.max(g_squint);
        let goal_happy = if hovering_notch { 1.0 } else { 0.0 };

        let follow_rate = 1.0 - (-22.0 * dt).exp();
        self.current_look_x = snap_approach(self.current_look_x, goal_x, follow_rate, 0.002);
        self.current_look_y = snap_approach(self.current_look_y, goal_y, follow_rate, 0.002);
        self.left_open = snap_approach(self.left_open, goal_left, follow_rate, 0.004);
        self.right_open = snap_approach(self.right_open, goal_right, follow_rate, 0.004);
        self.squint_amount = snap_approach(self.squint_amount, goal_squint, follow_rate, 0.004);
        self.pupil_scale = snap_approach(self.pupil_scale, base_pupil_scale, follow_rate, 0.004);
        self.happy_amount = snap_approach(self.happy_amount, goal_happy, follow_rate, 0.005);

        let pose = EyePose {
            look_x: self.current_look_x,
            look_y: self.current_look_y,
            left_open: self.left_open,
            right_open: self.right_open,
            squint_amount: self.squint_amount,
            pupil_scale: self.pupil_scale,
            happy_amount: self.happy_amount,
        };

        let needs_redraw = match self.last_rendered_pose {
            Some(prev) => !poses_close(prev, pose),
            None => true,
        };
        if needs_redraw {
            self.last_rendered_pose = Some(pose);
        }

        (pose, needs_redraw)
    }

    fn evaluate_gesture(&mut self, now: Instant) -> (Option<f32>, Option<f32>, f32, f32, f32) {
        let Some(active) = &self.active_gesture else {
            return (None, None, 1.0, 1.0, 0.0);
        };

        let elapsed = now.saturating_duration_since(active.started_at);
        let total = active.kind.duration();
        if elapsed >= total {
            self.active_gesture = None;
            let pause_ms = 1400 + (self.next_u32() % 2200) as u64;
            self.next_gesture_at = now + Duration::from_millis(pause_ms);
            return (None, None, 1.0, 1.0, 0.0);
        }

        let t = (elapsed.as_secs_f32() / total.as_secs_f32()).clamp(0.0, 1.0);
        match active.kind {
            IdleGesture::Blink => {
                let closed = triangle_pulse(t);
                let open = 1.0 - 0.94 * closed;
                (None, None, open, open, 0.0)
            }
            IdleGesture::WinkLeft => {
                let closed = triangle_pulse(t);
                let left = 1.0 - 0.94 * closed;
                (None, None, left, 1.0, 0.0)
            }
            IdleGesture::WinkRight => {
                let closed = triangle_pulse(t);
                let right = 1.0 - 0.94 * closed;
                (None, None, 1.0, right, 0.0)
            }
            IdleGesture::Squint => {
                let hold = plateau_pulse(t, 0.25, 0.75);
                let open = 1.0 - 0.42 * hold;
                (None, None, open, open, hold)
            }
            IdleGesture::GlanceLeft => {
                let hold = plateau_pulse(t, 0.2, 0.8);
                (Some(-0.85 * hold), Some(0.05 * hold), 1.0, 1.0, 0.0)
            }
            IdleGesture::GlanceRight => {
                let hold = plateau_pulse(t, 0.2, 0.8);
                (Some(0.85 * hold), Some(0.05 * hold), 1.0, 1.0, 0.0)
            }
        }
    }

    fn pick_idle_gesture(&mut self) -> IdleGesture {
        match self.next_u32() % 10 {
            0..=3 => IdleGesture::Blink,
            4 => IdleGesture::WinkLeft,
            5 => IdleGesture::WinkRight,
            6..=7 => IdleGesture::Squint,
            8 => IdleGesture::GlanceLeft,
            _ => IdleGesture::GlanceRight,
        }
    }

    fn next_u32(&mut self) -> u32 {
        let mut x = self.rng_state;
        x ^= x << 13;
        x ^= x >> 7;
        x ^= x << 17;
        self.rng_state = x;
        (x >> 32) as u32
    }
}

fn compute_gaze_target(
    cursor: (i32, i32),
    notch_center: (f32, f32),
    screen_size: (f32, f32),
) -> (f32, f32) {
    let half_w = (screen_size.0 * 0.45).max(1.0);
    let max_h = (screen_size.1 * 0.75).max(1.0);
    let dx = (cursor.0 as f32 - notch_center.0) / half_w;
    let dy = (cursor.1 as f32 - notch_center.1) / max_h;

    let len = (dx * dx + dy * dy).sqrt();
    if len > 1.0 {
        (dx / len, dy / len)
    } else {
        (dx.clamp(-1.0, 1.0), dy.clamp(-1.0, 1.0))
    }
}

fn snap_approach(current: f32, target: f32, alpha: f32, epsilon: f32) -> f32 {
    let next = current + (target - current) * alpha;
    if (target - next).abs() < epsilon {
        target
    } else {
        next
    }
}

fn triangle_pulse(t: f32) -> f32 {
    if t < 0.5 {
        t * 2.0
    } else {
        (1.0 - t) * 2.0
    }
}

fn plateau_pulse(t: f32, rise_end: f32, fall_start: f32) -> f32 {
    if t < rise_end {
        t / rise_end.max(0.001)
    } else if t <= fall_start {
        1.0
    } else {
        ((1.0 - t) / (1.0 - fall_start).max(0.001)).clamp(0.0, 1.0)
    }
}

fn poses_close(a: EyePose, b: EyePose) -> bool {
    (a.look_x - b.look_x).abs() < 0.001
        && (a.look_y - b.look_y).abs() < 0.001
        && (a.left_open - b.left_open).abs() < 0.002
        && (a.right_open - b.right_open).abs() < 0.002
        && (a.squint_amount - b.squint_amount).abs() < 0.002
        && (a.pupil_scale - b.pupil_scale).abs() < 0.002
        && (a.happy_amount - b.happy_amount).abs() < 0.01
}

#[cfg(test)]
mod tests {
    use super::*;

    const TEST_RECT: (i32, i32, i32, i32) = (842, 0, 1078, 44);

    #[test]
    fn follows_pointer_and_returns_straight_after_idle_threshold() {
        let t0 = Instant::now();
        let mut state = EyeState::new(t0);
        let ctx = ContextSnapshot::default();

        let (pose1, redraw1) =
            state.step(t0 + Duration::from_millis(16), (1800, 900), TEST_RECT, (1920.0, 1080.0), ctx);
        assert!(redraw1);
        assert!(pose1.look_x > 0.0);
        assert!(pose1.look_y > 0.0);

        let mut t = t0 + Duration::from_millis(32);
        let mut last = pose1;
        for _ in 0..220 {
            let (pose, _) =
                state.step(t, (1800, 900), TEST_RECT, (1920.0, 1080.0), ctx);
            last = pose;
            t += Duration::from_millis(16);
        }
        assert!(last.look_x.abs() < 0.05);
        assert!(last.look_y.abs() < 0.05);
    }

    #[test]
    fn enters_happy_mode_when_hovering_notch() {
        let t0 = Instant::now();
        let mut state = EyeState::new(t0);
        let ctx = ContextSnapshot::default();
        let mut t = t0 + Duration::from_millis(16);
        let mut last = EyePose::default();
        for _ in 0..20 {
            let (pose, _) = state.step(t, (960, 20), TEST_RECT, (1920.0, 1080.0), ctx);
            last = pose;
            t += Duration::from_millis(16);
        }
        assert!(last.happy_amount > 0.8);
    }

    #[test]
    fn enters_focused_mode_while_typing_in_coding_app() {
        let t0 = Instant::now();
        let mut state = EyeState::new(t0);
        let ctx = ContextSnapshot {
            work_mode: WorkMode::Coding,
            input_idle_ms: 200,
            recent_input: true,
            ..ContextSnapshot::default()
        };
        let mut t = t0 + Duration::from_millis(16);
        let mut last = EyePose::default();
        for _ in 0..230 {
            let (pose, _) = state.step(t, (500, 500), TEST_RECT, (1920.0, 1080.0), ctx);
            last = pose;
            t += Duration::from_millis(16);
        }
        assert!(last.left_open < 0.85);
        assert!(last.squint_amount > 0.2);
    }

    #[test]
    fn skips_redundant_redraws_when_resting_still() {
        let t0 = Instant::now();
        let mut state = EyeState::new(t0);
        let ctx = ContextSnapshot::default();
        let mut t = t0 + Duration::from_millis(16);

        let mut redraws_while_resting = 0;
        for step in 0..25 {
            let (_, redraw) = state.step(t, (960, 400), TEST_RECT, (1920.0, 1080.0), ctx);
            if step > 15 && redraw {
                redraws_while_resting += 1;
            }
            t += Duration::from_millis(16);
        }
        assert_eq!(redraws_while_resting, 0);
    }
}
