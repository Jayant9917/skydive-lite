use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

use serde::Deserialize;
use windows::Win32::Foundation::POINT;
use windows::Win32::UI::WindowsAndMessaging::{
    GetAncestor, GetCursorPos, GetForegroundWindow, WindowFromPoint, GA_ROOT,
};

use crate::ai::cursor::{
    eval_bezier_ease, trigger_click_ripple, update_cursor_pos, CursorVisualMode,
};
use crate::ai::input::{
    is_foreground_elevated, norm_to_screen_pixel, send_key_combo, send_mouse_abs,
    send_mouse_button, send_scroll, send_unicode_text,
};
use crate::ai::llm::{ToolDefinition, ToolFunctionDef};
use crate::ai::observe::{
    dhash_distance, foreground_monitor_rect, foreground_window_title, is_sensitive_title,
    query_bounded_uia, quick_screen_dhash, CaptureSurface, ScreenObservation, UiaTarget,
};
use crate::ai::skills::{execute_navigate_in_browser, execute_open_app_via_start};
use crate::ai::widget::{WidgetAnchor, WidgetKind, WidgetSpec};

#[derive(Debug, Clone)]
pub enum ToolEvent {
    UpsertWidget(WidgetSpec),
    UpdateWidget {
        id: String,
        text: Option<String>,
        font_size: Option<f32>,
        anchor: Option<WidgetAnchor>,
        close: bool,
    },
    ClearWidgets,
    SetClickThrough(bool),
    RequestConfirm(String),
}

#[derive(Debug, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum GuiAction {
    OpenAppViaStart {
        app: String,
    },
    NavigateInBrowser {
        url: String,
    },
    ClickElement {
        id: Option<usize>,
        #[serde(default)]
        double: bool,
        #[serde(default)]
        target_label: Option<String>,
        #[serde(default)]
        is_text_input: bool,
    },
    Move { x: f32, y: f32 },
    Click {
        x: f32,
        y: f32,
        #[serde(default)]
        coordinate_space: CoordinateSpace,
        #[serde(default)]
        button: Option<String>,
        #[serde(default)]
        double: bool,
        #[serde(default)]
        target_label: Option<String>,
        #[serde(default)]
        is_text_input: bool,
    },
    Scroll {
        delta: i32,
        #[serde(default)]
        x: Option<f32>,
        #[serde(default)]
        y: Option<f32>,
    },
    TypeText {
        text: String,
        #[serde(default)]
        press_enter: bool,
    },
    PressKeys { keys: Vec<String> },
    Wait { ms: u64 },
}

#[derive(Debug, Default, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CoordinateSpace {
    #[default]
    Normalized,
    ImagePixels,
}

#[derive(Debug, Deserialize)]
struct RunActionsArgs {
    steps: Vec<GuiAction>,
}

#[derive(Debug, Deserialize)]
struct ShowWidgetArgs {
    #[serde(default = "default_reply_id")]
    id: String,
    #[serde(default = "default_title")]
    title: String,
    text: String,
    #[serde(default)]
    anchor: Option<serde_json::Value>,
    #[serde(default)]
    font_size: Option<f32>,
    #[serde(default)]
    persist: bool,
}

#[derive(Debug, Deserialize)]
struct UpdateWidgetArgs {
    #[serde(default = "default_reply_id")]
    id: String,
    #[serde(default)]
    text: Option<String>,
    #[serde(default)]
    font_size: Option<f32>,
    #[serde(default)]
    anchor: Option<serde_json::Value>,
    #[serde(default)]
    close: bool,
}

fn default_reply_id() -> String {
    "reply".to_string()
}

fn default_title() -> String {
    "Neo".to_string()
}

pub fn tool_definitions() -> Vec<ToolDefinition> {
    vec![
        ToolDefinition {
            kind: "function".to_string(),
            function: ToolFunctionDef {
                name: "run_actions".to_string(),
                description: "Execute human-like GUI steps. Prefer open_app_via_start, navigate_in_browser, and click_element(id) from UIA elements over raw pixel guessing.".to_string(),
                parameters: serde_json::json!({
                    "type": "object",
                    "properties": {
                        "steps": {
                            "type": "array",
                            "items": {
                                "type": "object",
                                "properties": {
                                    "type": {
                                        "type": "string",
                                        "enum": ["open_app_via_start", "navigate_in_browser", "click_element", "move", "click", "scroll", "type_text", "press_keys", "wait"]
                                    },
                                    "app": { "type": "string" },
                                    "url": { "type": "string" },
                                    "id": { "type": "integer", "description": "For click_element, use the ID from the current UI Automation list." },
                                    "x": { "type": "number", "description": "Horizontal position in the declared coordinate space (normalized 0–1000 by default)." },
                                    "y": { "type": "number", "description": "Vertical position in the declared coordinate space (normalized 0–1000 by default)." },
                                    "coordinate_space": { "type": "string", "enum": ["normalized", "image_pixels"], "description": "For click only: image_pixels means pixels of the exact attached screenshot; normalized uses 0–1000." },
                                    "button": { "type": "string", "enum": ["left", "right"] },
                                    "double": { "type": "boolean" },
                                    "target_label": { "type": "string", "description": "For click_element without an ID, use an exact, unique name from the current UI Automation list." },
                                    "is_text_input": { "type": "boolean" },
                                    "delta": { "type": "integer" },
                                    "text": { "type": "string" },
                                    "press_enter": { "type": "boolean" },
                                    "keys": { "type": "array", "items": { "type": "string" } },
                                    "ms": { "type": "integer" }
                                },
                                "required": ["type"]
                            }
                        }
                    },
                    "required": ["steps"]
                }),
            },
        },
        ToolDefinition {
            kind: "function".to_string(),
            function: ToolFunctionDef {
                name: "show_text_widget".to_string(),
                description: "Show or replace a floating glass text box on screen (supports multiple cards by id, dynamic font_size, and anchor positioning).".to_string(),
                parameters: serde_json::json!({
                    "type": "object",
                    "properties": {
                        "id": { "type": "string" },
                        "title": { "type": "string" },
                        "text": { "type": "string" },
                        "anchor": { "type": ["string", "object"] },
                        "font_size": { "type": "number" },
                        "persist": { "type": "boolean" }
                    },
                    "required": ["text"]
                }),
            },
        },
        ToolDefinition {
            kind: "function".to_string(),
            function: ToolFunctionDef {
                name: "update_text_widget".to_string(),
                description: "Update an existing floating widget's text, font_size (e.g. increase/decrease text size), anchor, or close it.".to_string(),
                parameters: serde_json::json!({
                    "type": "object",
                    "properties": {
                        "id": { "type": "string" },
                        "text": { "type": "string" },
                        "font_size": { "type": "number" },
                        "anchor": { "type": ["string", "object"] },
                        "close": { "type": "boolean" }
                    },
                    "required": ["id"]
                }),
            },
        },
        ToolDefinition {
            kind: "function".to_string(),
            function: ToolFunctionDef {
                name: "clear_widgets".to_string(),
                description: "Close all floating text widgets on screen.".to_string(),
                parameters: serde_json::json!({ "type": "object", "properties": {} }),
            },
        },
    ]
}

pub fn is_risky_key_combo(keys: &[String]) -> bool {
    let lower: Vec<String> = keys.iter().map(|s| s.trim().to_ascii_lowercase()).collect();
    let has = |k: &str| lower.iter().any(|x| x == k);
    (has("win") && has("r"))
        || (has("alt") && has("f4"))
        || (has("shift") && has("delete"))
        || (has("ctrl") && has("alt") && has("delete"))
}

pub fn is_destructive_label(label: &str) -> bool {
    let lower = label.to_ascii_lowercase();
    [
        "delete",
        "remove",
        "uninstall",
        "erase",
        "purchase",
        "buy now",
        "checkout",
        "pay ",
        "send money",
        "transfer",
        "shutdown",
        "restart",
    ]
    .iter()
    .any(|kw| lower.contains(kw))
}

fn parse_anchor(val: Option<&serde_json::Value>) -> WidgetAnchor {
    match val {
        Some(serde_json::Value::String(s)) => match s.to_ascii_lowercase().as_str() {
            "notch" => WidgetAnchor::Notch,
            "top_right" => WidgetAnchor::TopRight,
            "bottom_right" => WidgetAnchor::BottomRight,
            _ => WidgetAnchor::Auto,
        },
        Some(serde_json::Value::Object(map)) => {
            let x = map.get("x").and_then(|v| v.as_i64()).unwrap_or(80) as i32;
            let y = map.get("y").and_then(|v| v.as_i64()).unwrap_or(80) as i32;
            WidgetAnchor::ScreenPos(x, y)
        }
        _ => WidgetAnchor::Auto,
    }
}

pub fn resolve_uia_target(targets: &[UiaTarget], id: usize) -> Option<&UiaTarget> {
    targets.iter().find(|t| t.id == id)
}

fn normalize_click(
    x: f32,
    y: f32,
    space: &CoordinateSpace,
    width: u32,
    height: u32,
) -> Option<(f32, f32)> {
    let (x, y) = match space {
        CoordinateSpace::Normalized => (x, y),
        CoordinateSpace::ImagePixels if width > 0 && height > 0 => {
            (x / width as f32 * 1000.0, y / height as f32 * 1000.0)
        }
        CoordinateSpace::ImagePixels => return None,
    };
    (x.is_finite() && y.is_finite() && (0.0..1000.0).contains(&x)
        && (0.0..1000.0).contains(&y)).then_some((x, y))
}

fn same_target<'a>(original: &UiaTarget, current: &'a [UiaTarget]) -> Option<&'a UiaTarget> {
    let mut matches = current.iter().filter(|target| {
        target.role == original.role
            && target.name == original.name
            && (target.norm_x - original.norm_x).abs() <= 25.0
            && (target.norm_y - original.norm_y).abs() <= 25.0
    });
    let first = matches.next()?;
    matches.next().is_none().then_some(first)
}

fn observation_is_current(obs: &ScreenObservation) -> bool {
    !obs.foreground_hwnd.is_invalid()
        && unsafe { GetForegroundWindow() } == obs.foreground_hwnd
        && foreground_monitor_rect() == obs.monitor_rect
        && foreground_window_title() == obs.foreground_title
        && !is_sensitive_title(&obs.foreground_title)
        && !is_foreground_elevated()
}

pub fn execute_tool_call<F, C>(
    name: &str,
    args_json: &str,
    observation: &mut Option<&ScreenObservation>,
    screenshot_attached: bool,
    default_font_size: f32,
    confirm_destructive: bool,
    surface: &mut CaptureSurface,
    abort: &Arc<AtomicBool>,
    emit: &mut F,
    await_confirm: &mut C,
) -> String
where
    F: FnMut(ToolEvent),
    C: FnMut(String) -> bool,
{
    match name {
        "show_text_widget" => {
            let Ok(args) = serde_json::from_str::<ShowWidgetArgs>(args_json) else {
                return "error: invalid show_text_widget arguments".into();
            };
            emit(ToolEvent::UpsertWidget(WidgetSpec {
                id: args.id.clone(),
                title: args.title,
                text: args.text,
                kind: WidgetKind::Reply,
                anchor: parse_anchor(args.anchor.as_ref()),
                font_size: args.font_size.unwrap_or(default_font_size),
                pinned: args.persist,
            }));
            format!("Displayed text widget '{}'.", args.id)
        }
        "update_text_widget" => {
            let Ok(args) = serde_json::from_str::<UpdateWidgetArgs>(args_json) else {
                return "error: invalid update_text_widget arguments".into();
            };
            let anchor = args.anchor.as_ref().map(|v| parse_anchor(Some(v)));
            emit(ToolEvent::UpdateWidget {
                id: args.id.clone(),
                text: args.text,
                font_size: args.font_size,
                anchor,
                close: args.close,
            });
            format!("Updated widget '{}'.", args.id)
        }
        "clear_widgets" => {
            emit(ToolEvent::ClearWidgets);
            "Cleared all floating widgets.".into()
        }
        "run_actions" => {
            if observation.is_none() {
                return "error: desktop actions require a fresh screen observation".into();
            }
            let Ok(args) = serde_json::from_str::<RunActionsArgs>(args_json) else {
                return "error: invalid run_actions arguments".into();
            };
            run_gui_batch(
                &args.steps,
                observation,
                screenshot_attached,
                confirm_destructive,
                surface,
                abort,
                emit,
                await_confirm,
            )
        }
        other => format!("error: unknown tool '{other}'"),
    }
}

#[allow(clippy::too_many_arguments)]
fn dispatch_click<F, C>(
    x: f32,
    y: f32,
    right: bool,
    double: bool,
    label: Option<&str>,
    is_text_input: bool,
    uia_target: Option<&UiaTarget>,
    obs: &ScreenObservation,
    surface: &mut CaptureSurface,
    confirm_destructive: bool,
    abort: &Arc<AtomicBool>,
    emit: &mut F,
    await_confirm: &mut C,
) -> Result<&'static str, String>
where
    F: FnMut(ToolEvent),
    C: FnMut(String) -> bool,
{
    if confirm_destructive {
        if let Some(lbl) = label {
            if is_destructive_label(lbl) {
                emit(ToolEvent::SetClickThrough(false));
                let ok = await_confirm(format!("Allow Neo to click \"{lbl}\"?"));
                if !ok || abort.load(Ordering::SeqCst) {
                    return Err("cancelled: user declined destructive click.".into());
                }
                emit(ToolEvent::SetClickThrough(true));
            }
        }
    }
    if !observation_is_current(obs) {
        return Err("error: foreground changed; refresh observation before clicking".into());
    }
    let (px, py) = norm_to_screen_pixel(x, y, obs.monitor_rect);
    let px = px.clamp(obs.monitor_rect.left, obs.monitor_rect.right - 1);
    let py = py.clamp(obs.monitor_rect.top, obs.monitor_rect.bottom - 1);
    let mode = if is_text_input {
        CursorVisualMode::TextBeam
    } else {
        CursorVisualMode::Pointer
    };
    glide_cursor_to(px, py, mode, abort);
    if abort.load(Ordering::SeqCst) {
        return Err("aborted before click.".into());
    }
    if !observation_is_current(obs) {
        return Err("error: foreground changed while moving cursor; observe again".into());
    }
    let (_, current_targets, password) = query_bounded_uia(obs.monitor_rect);
    if password {
        return Err("error: password input focused before clicking".into());
    }
    if let Some(target) = uia_target {
        let still_at_point = same_target(target, &current_targets).is_some_and(|current| {
            (current.norm_x - x).abs() <= 5.0 && (current.norm_y - y).abs() <= 5.0
        });
        if !still_at_point {
            return Err("error: UIA target changed while moving cursor; observe again".into());
        }
    }
    let before = quick_screen_dhash(surface);
    if uia_target.is_none() && !matches!(before, Some(hash) if dhash_distance(hash, obs.dhash) <= 4) {
        return Err("error: screenshot changed before clicking; observe again".into());
    }
    if abort.load(Ordering::SeqCst) || !observation_is_current(obs) {
        return Err("aborted or foreground changed before click".into());
    }
    let hit = unsafe { WindowFromPoint(POINT { x: px, y: py }) };
    if hit.is_invalid() || unsafe { GetAncestor(hit, GA_ROOT) } != obs.foreground_hwnd {
        return Err("error: click point is outside the observed foreground window or covered; observe again".into());
    }
    trigger_click_ripple(px, py);
    if !send_mouse_button(px, py, right, double) {
        return Err("error: Windows did not accept the entire mouse click; action unverified".into());
    }
    wait_for_settle(650, surface, abort);
    let after = quick_screen_dhash(surface);
    let changed = unsafe { GetForegroundWindow() } != obs.foreground_hwnd
        || foreground_window_title() != obs.foreground_title
        || matches!((before, after), (Some(a), Some(b)) if dhash_distance(a, b) > 2);
    super::trace::log("click_result", format_args!("screen_x={px} screen_y={py} screen_changed={changed}"));
    Ok(if changed {
        "input sent; screen changed; inspect next observation to verify requested outcome"
    } else {
        "input sent; no visible change detected; requested outcome unverified"
    })
}

#[allow(clippy::too_many_arguments)]
fn run_gui_batch<F, C>(
    steps: &[GuiAction],
    observation: &mut Option<&ScreenObservation>,
    screenshot_attached: bool,
    confirm_destructive: bool,
    surface: &mut CaptureSurface,
    abort: &Arc<AtomicBool>,
    emit: &mut F,
    await_confirm: &mut C,
) -> String
where
    F: FnMut(ToolEvent),
    C: FnMut(String) -> bool,
{
    if is_foreground_elevated() {
        return "blocked: foreground window is elevated (Admin/UAC); cannot send input without admin rights.".into();
    }
    let Some(initial_observation) = *observation else {
        return "error: desktop actions require a fresh observation".into();
    };
    if !observation_is_current(initial_observation) {
        *observation = None;
        return "error: foreground changed; observe again before executing actions".into();
    }
    let mon_rect = initial_observation.monitor_rect;

    emit(ToolEvent::SetClickThrough(true));
    let mut trace = Vec::new();

    for (index, step) in steps.iter().enumerate() {
        if abort.load(Ordering::SeqCst) {
            emit(ToolEvent::SetClickThrough(false));
            trace.push("aborted".into());
            return trace.join("; ");
        }

        match step {
            GuiAction::OpenAppViaStart { app } => {
                *observation = None;
                trace.push(execute_open_app_via_start(app, abort));
                if index + 1 < steps.len() {
                    trace.push("remaining steps deferred: observe the launched app first".into());
                    break;
                }
            }
            GuiAction::NavigateInBrowser { url } => {
                *observation = None;
                trace.push(execute_navigate_in_browser(url, abort));
                if index + 1 < steps.len() {
                    trace.push("remaining steps deferred: observe the new page first".into());
                    break;
                }
            }
            GuiAction::ClickElement {
                id,
                double,
                target_label,
                is_text_input,
            } => {
                let Some(obs) = observation.take() else {
                    emit(ToolEvent::SetClickThrough(false));
                    trace.push("error: target needs a fresh observation after the preceding action".into());
                    return trace.join("; ");
                };
                if !observation_is_current(obs) {
                    emit(ToolEvent::SetClickThrough(false));
                    trace.push("error: foreground changed; observe again".into());
                    return trace.join("; ");
                }
                let targets = &obs.targets;
                let target = if let Some(id) = id {
                    resolve_uia_target(targets, *id).filter(|target| {
                        target_label.as_deref().is_none_or(|label| label.trim().eq_ignore_ascii_case(target.name.trim()))
                    })
                } else {
                    target_label.as_deref().and_then(|label| {
                        let label = label.trim();
                        let mut matches = targets.iter().filter(|target| {
                            !label.is_empty() && target.name.trim().eq_ignore_ascii_case(label)
                        });
                        let first = matches.next()?;
                        matches.next().is_none().then_some(first)
                    })
                };
                let Some(t) = target else {
                    emit(ToolEvent::SetClickThrough(false));
                    trace.push("error: click_element needs a current UIA ID or an exact, unique UIA label".into());
                    return trace.join("; ");
                };
                let (_, current, password) = query_bounded_uia(obs.monitor_rect);
                let Some(t) = (!password).then(|| same_target(t, &current)).flatten() else {
                    emit(ToolEvent::SetClickThrough(false));
                    trace.push("error: UIA target moved, disappeared, became ambiguous, or is sensitive; observe again".into());
                    return trace.join("; ");
                };
                let effective_label = Some(t.name.as_str());
                let effective_input = *is_text_input || t.role == "Edit";
                match dispatch_click(
                    t.norm_x,
                    t.norm_y,
                    false,
                    *double,
                    effective_label,
                    effective_input,
                    Some(t),
                    obs,
                    surface,
                    confirm_destructive,
                    abort,
                    emit,
                    await_confirm,
                ) {
                    Ok(outcome) => trace.push(format!("target {} {:?}: {outcome}", t.role, t.name)),
                    Err(err) => {
                    emit(ToolEvent::SetClickThrough(false));
                    trace.push(err);
                    return trace.join("; ");
                    }
                }
            }
            GuiAction::Move { x, y } => {
                *observation = None;
                let (px, py) = norm_to_screen_pixel(*x, *y, mon_rect);
                glide_cursor_to(px, py, CursorVisualMode::Pointer, abort);
                trace.push(format!("moved to ({x:.0},{y:.0})"));
            }
            GuiAction::Click {
                x,
                y,
                coordinate_space,
                button,
                double,
                target_label,
                is_text_input,
            } => {
                let Some(obs) = observation.take() else {
                    emit(ToolEvent::SetClickThrough(false));
                    trace.push("error: screenshot click needs a fresh observation".into());
                    return trace.join("; ");
                };
                let Some((x, y)) = normalize_click(*x, *y, coordinate_space, obs.image_width, obs.image_height) else {
                    emit(ToolEvent::SetClickThrough(false));
                    trace.push("error: click coordinates outside the declared image space".into());
                    return trace.join("; ");
                };
                if !screenshot_attached || !observation_is_current(obs)
                    || !matches!(quick_screen_dhash(surface), Some(hash) if dhash_distance(hash, obs.dhash) <= 4)
                    || query_bounded_uia(obs.monitor_rect).2
                {
                    emit(ToolEvent::SetClickThrough(false));
                    trace.push("error: screenshot unavailable, stale, or sensitive; observe again".into());
                    return trace.join("; ");
                }
                let right = button
                    .as_deref()
                    .map(|b| b.eq_ignore_ascii_case("right"))
                    .unwrap_or(false);
                match dispatch_click(
                    x,
                    y,
                    right,
                    *double,
                    target_label.as_deref(),
                    *is_text_input,
                    None,
                    obs,
                    surface,
                    confirm_destructive,
                    abort,
                    emit,
                    await_confirm,
                ) {
                    Ok(outcome) => trace.push(format!("target ({x:.0},{y:.0}): {outcome}")),
                    Err(err) => {
                    emit(ToolEvent::SetClickThrough(false));
                    trace.push(err);
                    return trace.join("; ");
                    }
                }
            }
            GuiAction::Scroll { delta, x, y } => {
                *observation = None;
                if let (Some(nx), Some(ny)) = (x, y) {
                    let (px, py) = norm_to_screen_pixel(*nx, *ny, mon_rect);
                    glide_cursor_to(px, py, CursorVisualMode::Pointer, abort);
                }
                send_scroll(*delta);
                trace.push(format!("scrolled {delta}"));
            }
            GuiAction::TypeText { text, press_enter } => {
                *observation = None;
                if unsafe { GetForegroundWindow() } != initial_observation.foreground_hwnd
                    || query_bounded_uia(foreground_monitor_rect()).2
                    || is_sensitive_title(&foreground_window_title())
                {
                    emit(ToolEvent::SetClickThrough(false));
                    trace.push("error: typing target changed or is sensitive; observe again".into());
                    return trace.join("; ");
                }
                if is_foreground_elevated() {
                    emit(ToolEvent::SetClickThrough(false));
                    return "blocked: elevated window focused before typing.".into();
                }
                send_unicode_text(text, *press_enter);
                trace.push(format!("typed \"{}\"", text.chars().take(24).collect::<String>()));
            }
            GuiAction::PressKeys { keys } => {
                *observation = None;
                if unsafe { GetForegroundWindow() } != initial_observation.foreground_hwnd
                    || is_sensitive_title(&foreground_window_title())
                    || query_bounded_uia(foreground_monitor_rect()).2
                {
                    emit(ToolEvent::SetClickThrough(false));
                    trace.push("error: keyboard target changed or is sensitive; observe again".into());
                    return trace.join("; ");
                }
                if confirm_destructive && is_risky_key_combo(keys) {
                    emit(ToolEvent::SetClickThrough(false));
                    let joined = keys.join("+");
                    let ok = await_confirm(format!("Allow Neo to press {joined}?"));
                    if !ok || abort.load(Ordering::SeqCst) {
                        return format!("cancelled: user declined {joined}.");
                    }
                    emit(ToolEvent::SetClickThrough(true));
                }
                send_key_combo(keys);
                trace.push(format!("pressed {}", keys.join("+")));
            }
            GuiAction::Wait { ms } => {
                *observation = None;
                wait_for_settle((*ms).clamp(100, 4000), surface, abort);
                trace.push("waited".into());
            }
        }
    }

    emit(ToolEvent::SetClickThrough(false));
    let fg = foreground_window_title();
    trace.push(format!("foreground=\"{fg}\""));
    trace.join("; ")
}

fn glide_cursor_to(
    target_x: i32,
    target_y: i32,
    mode: CursorVisualMode,
    abort: &Arc<AtomicBool>,
) {
    let mut pt = POINT::default();
    unsafe {
        let _ = GetCursorPos(&mut pt);
    }
    let from = (pt.x, pt.y);
    let to = (target_x, target_y);
    let steps = 12;
    for i in 1..=steps {
        if abort.load(Ordering::SeqCst) {
            return;
        }
        let t = i as f32 / steps as f32;
        let (cx, cy) = eval_bezier_ease(from, to, t);
        update_cursor_pos(cx, cy, mode);
        send_mouse_abs(cx, cy, 0);
        std::thread::sleep(Duration::from_millis(14));
    }
}

fn wait_for_settle(max_ms: u64, surface: &mut CaptureSurface, abort: &Arc<AtomicBool>) {
    let start = Instant::now();
    let deadline = start + Duration::from_millis(max_ms);
    let mut prev_hash = quick_screen_dhash(surface);
    let mut stable_ticks = 0u32;

    while Instant::now() < deadline {
        if abort.load(Ordering::SeqCst) {
            return;
        }
        std::thread::sleep(Duration::from_millis(120));
        if Instant::now().saturating_duration_since(start) < Duration::from_millis(240) {
            continue;
        }
        let curr = quick_screen_dhash(surface);
        if let (Some(a), Some(b)) = (prev_hash, curr) {
            if dhash_distance(a, b) <= 2 {
                stable_ticks += 1;
                if stable_ticks >= 2 {
                    break;
                }
            } else {
                stable_ticks = 0;
            }
        }
        prev_hash = curr;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn converts_click_coordinates_and_rejects_out_of_bounds() {
        assert_eq!(
            normalize_click(600.0, 300.0, &CoordinateSpace::ImagePixels, 1200, 600),
            Some((500.0, 500.0))
        );
        assert_eq!(
            normalize_click(500.0, 500.0, &CoordinateSpace::Normalized, 1200, 600),
            Some((500.0, 500.0))
        );
        assert!(normalize_click(1200.0, 0.0, &CoordinateSpace::ImagePixels, 1200, 600).is_none());
        assert!(normalize_click(1001.0, 0.0, &CoordinateSpace::Normalized, 1200, 600).is_none());
        assert!(normalize_click(f32::NAN, 10.0, &CoordinateSpace::Normalized, 1200, 600).is_none());
        assert!(normalize_click(1.0, 1.0, &CoordinateSpace::ImagePixels, 0, 0).is_none());
    }

    #[test]
    fn revalidates_target_identity_and_location_without_reusing_ids() {
        let original = UiaTarget {
            id: 1, role: "Button".into(), name: "Play".into(), norm_x: 700.0, norm_y: 300.0,
        };
        let mut relocated = original.clone();
        relocated.id = 5;
        relocated.norm_x += 10.0;
        let mut far = original.clone();
        far.norm_x = 100.0;
        let mut wrong = original.clone();
        wrong.name = "Save".into();
        let targets = [wrong, far, relocated.clone()];
        assert_eq!(same_target(&original, &targets).map(|target| target.id), Some(5));
        assert!(same_target(&original, &targets[..2]).is_none());
        assert!(same_target(&original, &[relocated.clone(), relocated]).is_none());
    }

    #[test]
    fn guards_risky_shortcuts_and_destructive_labels() {
        assert!(is_risky_key_combo(&["Win".into(), "r".into()]));
        assert!(is_risky_key_combo(&["Alt".into(), "F4".into()]));
        assert!(!is_risky_key_combo(&["Ctrl".into(), "L".into()]));

        assert!(is_destructive_label("Delete File"));
        assert!(is_destructive_label("Buy Now"));
        assert!(!is_destructive_label("Play Lo-Fi Beats"));
    }

    #[test]
    fn resolves_uia_target_by_id() {
        let targets = vec![
            UiaTarget {
                id: 1,
                role: "Button".into(),
                name: "Close".into(),
                norm_x: 980.0,
                norm_y: 20.0,
            },
            UiaTarget {
                id: 7,
                role: "Edit".into(),
                name: "Search".into(),
                norm_x: 420.0,
                norm_y: 120.0,
            },
        ];
        let hit = resolve_uia_target(&targets, 7).expect("target 7");
        assert_eq!(hit.name, "Search");
        assert_eq!(hit.norm_x, 420.0);
        assert!(resolve_uia_target(&targets, 99).is_none());
    }
}
