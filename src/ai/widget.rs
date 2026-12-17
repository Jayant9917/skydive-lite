use std::collections::HashMap;
use std::ffi::c_void;
use std::mem::size_of;
use std::ptr;
use std::sync::{Mutex, OnceLock};
use std::time::Instant;

use windows::core::{w, Result};
use windows::Win32::Foundation::{COLORREF, HWND, LPARAM, LRESULT, POINT, RECT, SIZE, WPARAM};
use windows::Win32::Graphics::Direct2D::Common::{
    D2D1_ALPHA_MODE_PREMULTIPLIED, D2D1_COLOR_F, D2D1_PIXEL_FORMAT, D2D_RECT_F,
};
use windows::Win32::Graphics::Direct2D::{
    D2D1CreateFactory, ID2D1DCRenderTarget, ID2D1Factory, ID2D1SolidColorBrush,
    D2D1_FACTORY_TYPE_SINGLE_THREADED, D2D1_FEATURE_LEVEL_DEFAULT, D2D1_RENDER_TARGET_PROPERTIES,
    D2D1_RENDER_TARGET_TYPE_DEFAULT, D2D1_RENDER_TARGET_USAGE_NONE, D2D1_ROUNDED_RECT,
};
use windows::Win32::Graphics::DirectWrite::{
    DWriteCreateFactory, IDWriteFactory, DWRITE_FACTORY_TYPE_SHARED, DWRITE_FONT_STRETCH_NORMAL,
    DWRITE_FONT_STYLE_NORMAL, DWRITE_FONT_WEIGHT_NORMAL, DWRITE_FONT_WEIGHT_SEMI_BOLD,
    DWRITE_PARAGRAPH_ALIGNMENT_CENTER, DWRITE_PARAGRAPH_ALIGNMENT_NEAR,
    DWRITE_READING_DIRECTION_LEFT_TO_RIGHT, DWRITE_READING_DIRECTION_RIGHT_TO_LEFT,
    DWRITE_TEXT_ALIGNMENT_CENTER, DWRITE_TEXT_ALIGNMENT_LEADING, DWRITE_WORD_WRAPPING_WRAP,
};
use windows::Win32::Graphics::Gdi::{
    CreateCompatibleDC, CreateDIBSection, DeleteDC, DeleteObject, GetDC, MonitorFromPoint,
    GetMonitorInfoW, ReleaseDC, SelectObject, BITMAPINFO, BITMAPINFOHEADER, BI_RGB,
    DIB_RGB_COLORS, HBITMAP, HDC, HGDIOBJ, MONITORINFO, MONITOR_DEFAULTTONEAREST,
};
use windows::Win32::System::DataExchange::{
    CloseClipboard, EmptyClipboard, OpenClipboard, SetClipboardData,
};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::System::Memory::{GlobalAlloc, GlobalLock, GlobalUnlock, GMEM_MOVEABLE};
use windows::Win32::UI::HiDpi::GetDpiForWindow;
use windows::Win32::UI::Input::KeyboardAndMouse::{
    GetKeyState, SetFocus, VK_BACK, VK_CONTROL, VK_ESCAPE, VK_RETURN, VK_V,
};
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, DestroyWindow, GetCursorPos, GetWindowLongPtrW, KillTimer,
    LoadCursorW, PostMessageW, RegisterClassExW, SetCursor, SetForegroundWindow, SetTimer,
    SetWindowDisplayAffinity, SetWindowLongPtrW, SetWindowPos, ShowWindow, UpdateLayeredWindow,
    GWLP_USERDATA, HTCLIENT, HWND_TOPMOST, IDC_ARROW, MA_ACTIVATE, MA_NOACTIVATE, SWP_NOACTIVATE,
    SWP_NOSIZE, SWP_SHOWWINDOW, SW_HIDE, SW_SHOWNOACTIVATE, ULW_ALPHA, WDA_EXCLUDEFROMCAPTURE,
    WDA_NONE, WM_APP, WM_CHAR, WM_CLOSE, WM_DESTROY, WM_KEYDOWN, WM_LBUTTONDOWN, WM_LBUTTONUP,
    WM_MOUSEACTIVATE, WM_MOUSEMOVE, WM_NCCREATE, WM_TIMER, WNDCLASSEXW, WS_EX_LAYERED,
    WS_EX_NOACTIVATE, WS_EX_TOOLWINDOW, WS_EX_TOPMOST, WS_EX_TRANSPARENT, WS_POPUP,
};

pub const WM_AI_SUBMIT_PROMPT: u32 = WM_APP + 20;
pub const WM_AI_SAVE_KEY: u32 = WM_APP + 21;
pub const WM_AI_CONFIRM_DECISION: u32 = WM_APP + 22;
pub const WM_AI_STOP_REQUESTED: u32 = WM_APP + 23;

const MAX_ACTIVE_WIDGETS: usize = 5;
const WIDGET_WIDTH_DIP: f32 = 340.0;
const WIDGET_MIN_HEIGHT_DIP: f32 = 88.0;
const WIDGET_MAX_HEIGHT_DIP: f32 = 420.0;
const WIDGET_RADIUS_DIP: f32 = 16.0;
const FADE_TIMER_ID: usize = 11;
const REPLY_HOLD_MS: u64 = 2500;
const REPLY_FADE_MS: u64 = 380;

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum WidgetAnchor {
    Auto,
    Notch,
    TopRight,
    BottomRight,
    ScreenPos(i32, i32),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[allow(dead_code)]
pub enum WidgetKind {
    Reply,
    Note,
    PromptInput,
    SetupKey,
    ConfirmGate,
}

#[derive(Debug, Clone)]
pub struct WidgetSpec {
    pub id: String,
    pub title: String,
    pub text: String,
    pub kind: WidgetKind,
    pub anchor: WidgetAnchor,
    pub font_size: f32,
    pub pinned: bool,
}

#[derive(Debug, Clone)]
struct ButtonHit {
    rect: (f32, f32, f32, f32),
    action: WidgetBtnAction,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[allow(dead_code)]
enum WidgetBtnAction {
    Close,
    Copy,
    Pin,
    Submit,
    ConfirmYes,
    ConfirmNo,
    Stop,
    FocusInput,
}

struct WidgetInstance {
    hwnd: HWND,
    spec: WidgetSpec,
    input_buffer: String,
    input_focused: bool,
    dragging: bool,
    drag_offset: (i32, i32),
    user_moved: bool,
    origin: POINT,
    width_px: i32,
    height_px: i32,
    dpi: u32,
    buttons: Vec<ButtonHit>,
    renderer: WidgetRenderer,
    shown_at: Instant,
    alpha: u8,
}

struct PendingPayload {
    prompt_text: Option<String>,
    api_key_text: Option<String>,
}

static PENDING_PAYLOAD: OnceLock<Mutex<PendingPayload>> = OnceLock::new();

fn payload_store() -> &'static Mutex<PendingPayload> {
    PENDING_PAYLOAD.get_or_init(|| {
        Mutex::new(PendingPayload {
            prompt_text: None,
            api_key_text: None,
        })
    })
}

pub fn take_submitted_prompt() -> Option<String> {
    payload_store().lock().ok().and_then(|mut p| p.prompt_text.take())
}

pub fn take_submitted_api_key() -> Option<String> {
    payload_store().lock().ok().and_then(|mut p| p.api_key_text.take())
}

pub struct WidgetManager {
    owner_hwnd: HWND,
    widgets: HashMap<String, Box<WidgetInstance>>,
    order: Vec<String>,
    class_registered: bool,
}

impl WidgetManager {
    pub fn new(owner_hwnd: HWND) -> Self {
        Self {
            owner_hwnd,
            widgets: HashMap::new(),
            order: Vec::new(),
            class_registered: false,
        }
    }

    pub fn upsert(&mut self, mut spec: WidgetSpec) {
        spec.font_size = spec.font_size.clamp(11.0, 28.0);
        if let Some(existing) = self.widgets.get_mut(&spec.id) {
            let kind_changed = existing.spec.kind != spec.kind;
            existing.spec.title = spec.title;
            existing.spec.text = spec.text;
            existing.spec.kind = spec.kind;
            existing.spec.font_size = spec.font_size;
            existing.spec.pinned = existing.spec.pinned || spec.pinned;
            existing.alpha = 255;
            existing.shown_at = Instant::now();
            if kind_changed {
                existing.input_buffer.clear();
            }
            if !existing.user_moved && spec.anchor != WidgetAnchor::Auto {
                existing.spec.anchor = spec.anchor;
                let rect = compute_widget_rect(
                    existing.spec.anchor,
                    existing.width_px,
                    existing.height_px,
                    &[],
                );
                existing.origin = POINT {
                    x: rect.left,
                    y: rect.top,
                };
            }
            Self::redraw_instance(existing);
            Self::sync_fade_timer(existing);
            unsafe {
                let _ = ShowWindow(existing.hwnd, SW_SHOWNOACTIVATE);
            }
            return;
        }

        while self.order.len() >= MAX_ACTIVE_WIDGETS {
            if let Some(oldest) = self.order.first().cloned() {
                if oldest == "confirm" || oldest == "setup" {
                    if self.order.len() > 1 {
                        let second = self.order.remove(1);
                        self.destroy_widget(&second);
                        continue;
                    }
                }
                self.order.remove(0);
                self.destroy_widget(&oldest);
            } else {
                break;
            }
        }

        if let Ok(mut inst) = self.create_instance(spec.clone()) {
            let occupied: Vec<RECT> = self
                .widgets
                .values()
                .map(|w| RECT {
                    left: w.origin.x,
                    top: w.origin.y,
                    right: w.origin.x + w.width_px,
                    bottom: w.origin.y + w.height_px,
                })
                .collect();
            let rect = compute_widget_rect(inst.spec.anchor, inst.width_px, inst.height_px, &occupied);
            inst.origin = POINT {
                x: rect.left,
                y: rect.top,
            };
            Self::redraw_instance(&mut inst);
            Self::sync_fade_timer(&inst);
            unsafe {
                let _ = SetWindowPos(
                    inst.hwnd,
                    HWND_TOPMOST,
                    inst.origin.x,
                    inst.origin.y,
                    inst.width_px,
                    inst.height_px,
                    SWP_NOACTIVATE | SWP_SHOWWINDOW,
                );
            }
            self.order.push(spec.id.clone());
            self.widgets.insert(spec.id, inst);
        }
    }

    pub fn update_existing(
        &mut self,
        id: &str,
        text: Option<String>,
        font_size: Option<f32>,
        anchor: Option<WidgetAnchor>,
        close: bool,
    ) -> bool {
        if close {
            return self.close(id);
        }
        let Some(inst) = self.widgets.get_mut(id) else {
            return false;
        };
        if let Some(t) = text {
            inst.spec.text = t;
        }
        if let Some(fs) = font_size {
            inst.spec.font_size = fs.clamp(11.0, 28.0);
        }
        if let Some(a) = anchor {
            inst.spec.anchor = a;
            inst.user_moved = false;
            let rect = compute_widget_rect(a, inst.width_px, inst.height_px, &[]);
            inst.origin = POINT {
                x: rect.left,
                y: rect.top,
            };
        }
        inst.alpha = 255;
        inst.shown_at = Instant::now();
        Self::redraw_instance(inst);
        Self::sync_fade_timer(inst);
        unsafe {
            let _ = ShowWindow(inst.hwnd, SW_SHOWNOACTIVATE);
        }
        true
    }

    pub fn close(&mut self, id: &str) -> bool {
        self.order.retain(|k| k != id);
        self.destroy_widget(id)
    }

    pub fn clear_all(&mut self) {
        let ids: Vec<String> = self.order.drain(..).collect();
        for id in ids {
            self.destroy_widget(&id);
        }
    }

    pub fn set_capture_excluded(&self, excluded: bool) {
        let affinity = if excluded {
            WDA_EXCLUDEFROMCAPTURE
        } else {
            WDA_NONE
        };
        for inst in self.widgets.values() {
            unsafe {
                let _ = SetWindowDisplayAffinity(inst.hwnd, affinity);
            }
        }
    }

    pub fn set_click_through(&self, passthrough: bool) {
        for inst in self.widgets.values() {
            unsafe {
                let ex = GetWindowLongPtrW(inst.hwnd, windows::Win32::UI::WindowsAndMessaging::GWL_EXSTYLE);
                let next = if passthrough {
                    ex | (WS_EX_TRANSPARENT.0 as isize)
                } else {
                    ex & !(WS_EX_TRANSPARENT.0 as isize)
                };
                SetWindowLongPtrW(
                    inst.hwnd,
                    windows::Win32::UI::WindowsAndMessaging::GWL_EXSTYLE,
                    next,
                );
            }
        }
    }

    fn destroy_widget(&mut self, id: &str) -> bool {
        if let Some(inst) = self.widgets.remove(id) {
            unsafe {
                let _ = DestroyWindow(inst.hwnd);
            }
            true
        } else {
            false
        }
    }

    fn ensure_class(&mut self) -> Result<()> {
        if self.class_registered {
            return Ok(());
        }
        unsafe {
            let hinstance = GetModuleHandleW(None)?;
            let wc = WNDCLASSEXW {
                cbSize: size_of::<WNDCLASSEXW>() as u32,
                lpfnWndProc: Some(widget_wnd_proc),
                hInstance: hinstance.into(),
                lpszClassName: w!("MacStyleAiWidgetWindow"),
                ..Default::default()
            };
            let _ = RegisterClassExW(&wc);
            self.class_registered = true;
            Ok(())
        }
    }

    fn create_instance(&mut self, spec: WidgetSpec) -> Result<Box<WidgetInstance>> {
        self.ensure_class()?;
        let renderer = WidgetRenderer::new()?;
        let hinstance = unsafe { GetModuleHandleW(None)? };
        let ex_style = WS_EX_LAYERED | WS_EX_TOPMOST | WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE;

        let hwnd = unsafe {
            CreateWindowExW(
                ex_style,
                w!("MacStyleAiWidgetWindow"),
                w!("Neo Widget"),
                WS_POPUP,
                0,
                0,
                340,
                140,
                self.owner_hwnd,
                None,
                hinstance,
                None,
            )?
        };
        let dpi = unsafe { GetDpiForWindow(hwnd).max(96) };
        let scale = dpi as f32 / 96.0;
        let width_px = (WIDGET_WIDTH_DIP * scale).round() as i32;
        let height_px = (140.0 * scale).round() as i32;

        let mut inst = Box::new(WidgetInstance {
            hwnd,
            spec,
            input_buffer: String::new(),
            input_focused: false,
            dragging: false,
            drag_offset: (0, 0),
            user_moved: false,
            origin: POINT { x: 40, y: 60 },
            width_px,
            height_px,
            dpi,
            buttons: Vec::new(),
            renderer,
            shown_at: Instant::now(),
            alpha: 255,
        });

        unsafe {
            let ptr = (&mut *inst as *mut WidgetInstance) as isize;
            SetWindowLongPtrW(hwnd, GWLP_USERDATA, ptr);
            SetWindowLongPtrW(hwnd, windows::Win32::UI::WindowsAndMessaging::GWLP_HWNDPARENT, 0);
        }
        // Store owner hwnd in a small helper on instance via owner lookup: pass via GWLP_USERDATA of owner?
        // Actually we store owner_hwnd directly via static/prop or field! Let's use SetWindowLongPtrW? No, add field.
        let _ = self.owner_hwnd;
        Ok(inst)
    }

    fn redraw_instance(inst: &mut WidgetInstance) {
        let scale = (inst.dpi as f32 / 96.0).max(1.0);
        let (h_dip, buttons) = inst.renderer.measure_and_layout(
            &inst.spec,
            &inst.input_buffer,
            inst.input_focused,
            WIDGET_WIDTH_DIP,
        );
        inst.buttons = buttons;
        inst.width_px = (WIDGET_WIDTH_DIP * scale).round() as i32;
        inst.height_px = (h_dip * scale).round() as i32;
        let _ = inst.renderer.render_and_present(
            inst.hwnd,
            inst.origin,
            inst.width_px,
            inst.height_px,
            inst.dpi,
            &inst.spec,
            &inst.input_buffer,
            inst.input_focused,
            &inst.buttons,
            inst.alpha,
        );
    }

    fn sync_fade_timer(inst: &WidgetInstance) {
        unsafe {
            if matches!(inst.spec.kind, WidgetKind::Reply | WidgetKind::Note) && !inst.spec.pinned {
                let _ = SetTimer(inst.hwnd, FADE_TIMER_ID, 25, None);
            } else {
                let _ = KillTimer(inst.hwnd, FADE_TIMER_ID);
            }
        }
    }
}

pub fn compute_reply_fade_alpha(elapsed_ms: u64) -> Option<u8> {
    if elapsed_ms <= REPLY_HOLD_MS {
        return Some(255);
    }
    let over = elapsed_ms - REPLY_HOLD_MS;
    if over >= REPLY_FADE_MS {
        return None;
    }
    let frac = 1.0 - (over as f32 / REPLY_FADE_MS as f32);
    Some((frac.clamp(0.0, 1.0) * 255.0).round() as u8)
}

impl Drop for WidgetManager {
    fn drop(&mut self) {
        self.clear_all();
    }
}

static OWNER_HWND_RAW: OnceLock<Mutex<isize>> = OnceLock::new();

pub fn register_owner_hwnd(hwnd: HWND) {
    if let Ok(mut guard) = OWNER_HWND_RAW.get_or_init(|| Mutex::new(0)).lock() {
        *guard = hwnd.0 as isize;
    }
}

fn post_to_owner(msg: u32, wparam: WPARAM, lparam: LPARAM) {
    if let Ok(guard) = OWNER_HWND_RAW.get_or_init(|| Mutex::new(0)).lock() {
        if *guard != 0 {
            let owner = HWND(*guard as *mut c_void);
            unsafe {
                let _ = PostMessageW(owner, msg, wparam, lparam);
            }
        }
    }
}

unsafe extern "system" fn widget_wnd_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    if msg == WM_NCCREATE {
        return DefWindowProcW(hwnd, msg, wparam, lparam);
    }
    let ptr = GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *mut WidgetInstance;
    if ptr.is_null() {
        return DefWindowProcW(hwnd, msg, wparam, lparam);
    }
    let inst = &mut *ptr;

    match msg {
        WM_TIMER => {
            if wparam.0 == FADE_TIMER_ID {
                if inst.spec.pinned
                    || inst.dragging
                    || !matches!(inst.spec.kind, WidgetKind::Reply | WidgetKind::Note)
                {
                    let _ = KillTimer(hwnd, FADE_TIMER_ID);
                    return LRESULT(0);
                }
                let mut pt = POINT::default();
                if GetCursorPos(&mut pt).is_ok()
                    && pt.x >= inst.origin.x
                    && pt.x <= inst.origin.x + inst.width_px
                    && pt.y >= inst.origin.y
                    && pt.y <= inst.origin.y + inst.height_px
                {
                    inst.shown_at = Instant::now();
                    if inst.alpha != 255 {
                        inst.alpha = 255;
                        let _ = inst.renderer.present_alpha_only(
                            hwnd,
                            inst.origin,
                            inst.width_px,
                            inst.height_px,
                            255,
                        );
                    }
                    return LRESULT(0);
                }
                let elapsed_ms = inst.shown_at.elapsed().as_millis() as u64;
                match compute_reply_fade_alpha(elapsed_ms) {
                    Some(a) if a != inst.alpha => {
                        inst.alpha = a;
                        let _ = inst.renderer.present_alpha_only(
                            hwnd,
                            inst.origin,
                            inst.width_px,
                            inst.height_px,
                            a,
                        );
                    }
                    Some(_) => {}
                    None => {
                        let _ = KillTimer(hwnd, FADE_TIMER_ID);
                        let _ = ShowWindow(hwnd, SW_HIDE);
                    }
                }
                return LRESULT(0);
            }
            DefWindowProcW(hwnd, msg, wparam, lparam)
        }
        WM_MOUSEACTIVATE => {
            if matches!(inst.spec.kind, WidgetKind::PromptInput | WidgetKind::SetupKey) {
                LRESULT(MA_ACTIVATE as isize)
            } else {
                LRESULT(MA_NOACTIVATE as isize)
            }
        }
        windows::Win32::UI::WindowsAndMessaging::WM_SETCURSOR => {
            if (lparam.0 & 0xFFFF) as u32 == HTCLIENT {
                if let Ok(arrow) = LoadCursorW(None, IDC_ARROW) {
                    SetCursor(arrow);
                }
                return LRESULT(1);
            }
            DefWindowProcW(hwnd, msg, wparam, lparam)
        }
        WM_LBUTTONDOWN => {
            let scale = (inst.dpi as f32 / 96.0).max(1.0);
            let x_dip = ((lparam.0 & 0xFFFF) as i16 as f32) / scale;
            let y_dip = (((lparam.0 >> 16) & 0xFFFF) as i16 as f32) / scale;

            if hit_test(&inst.buttons, x_dip, y_dip).is_none() && y_dip <= 34.0 {
                inst.dragging = true;
                let mut pt = POINT::default();
                let _ = GetCursorPos(&mut pt);
                inst.drag_offset = (pt.x - inst.origin.x, pt.y - inst.origin.y);
            }
            LRESULT(0)
        }
        WM_MOUSEMOVE => {
            if inst.dragging {
                let mut pt = POINT::default();
                if GetCursorPos(&mut pt).is_ok() {
                    inst.origin.x = pt.x - inst.drag_offset.0;
                    inst.origin.y = pt.y - inst.drag_offset.1;
                    inst.user_moved = true;
                    let _ = SetWindowPos(
                        hwnd,
                        HWND_TOPMOST,
                        inst.origin.x,
                        inst.origin.y,
                        0,
                        0,
                        SWP_NOACTIVATE | SWP_NOSIZE,
                    );
                }
            }
            LRESULT(0)
        }
        WM_LBUTTONUP => {
            if inst.dragging {
                inst.dragging = false;
                return LRESULT(0);
            }
            let scale = (inst.dpi as f32 / 96.0).max(1.0);
            let x_dip = ((lparam.0 & 0xFFFF) as i16 as f32) / scale;
            let y_dip = (((lparam.0 >> 16) & 0xFFFF) as i16 as f32) / scale;

            if let Some(action) = hit_test(&inst.buttons, x_dip, y_dip) {
                match action {
                    WidgetBtnAction::Close => {
                        let _ = ShowWindow(hwnd, SW_HIDE);
                    }
                    WidgetBtnAction::Copy => {
                        copy_to_clipboard(&inst.spec.text);
                    }
                    WidgetBtnAction::Pin => {
                        inst.spec.pinned = !inst.spec.pinned;
                        inst.alpha = 255;
                        inst.shown_at = Instant::now();
                        WidgetManager::redraw_instance(inst);
                        WidgetManager::sync_fade_timer(inst);
                    }
                    WidgetBtnAction::FocusInput => {
                        inst.input_focused = true;
                        let _ = SetForegroundWindow(hwnd);
                        let _ = SetFocus(hwnd);
                        WidgetManager::redraw_instance(inst);
                    }
                    WidgetBtnAction::Submit => {
                        submit_input(inst);
                    }
                    WidgetBtnAction::ConfirmYes => {
                        post_to_owner(WM_AI_CONFIRM_DECISION, WPARAM(1), LPARAM(0));
                        let _ = ShowWindow(hwnd, SW_HIDE);
                    }
                    WidgetBtnAction::ConfirmNo => {
                        post_to_owner(WM_AI_CONFIRM_DECISION, WPARAM(0), LPARAM(0));
                        let _ = ShowWindow(hwnd, SW_HIDE);
                    }
                    WidgetBtnAction::Stop => {
                        post_to_owner(WM_AI_STOP_REQUESTED, WPARAM(0), LPARAM(0));
                    }
                }
            }
            LRESULT(0)
        }
        WM_KEYDOWN => {
            let vk = wparam.0 as u16;
            if vk == VK_ESCAPE.0 {
                let _ = ShowWindow(hwnd, SW_HIDE);
                return LRESULT(0);
            }
            if !matches!(inst.spec.kind, WidgetKind::PromptInput | WidgetKind::SetupKey) {
                return DefWindowProcW(hwnd, msg, wparam, lparam);
            }
            if vk == VK_RETURN.0 {
                submit_input(inst);
                return LRESULT(0);
            }
            if vk == VK_BACK.0 {
                inst.input_buffer.pop();
                WidgetManager::redraw_instance(inst);
                return LRESULT(0);
            }
            let ctrl_down = (GetKeyState(VK_CONTROL.0 as i32) as u16 & 0x8000) != 0;
            if ctrl_down && vk == VK_V.0 {
                if let Some(pasted) = read_clipboard_text() {
                    inst.input_buffer.push_str(pasted.trim());
                    WidgetManager::redraw_instance(inst);
                }
                return LRESULT(0);
            }
            LRESULT(0)
        }
        WM_CHAR => {
            if !matches!(inst.spec.kind, WidgetKind::PromptInput | WidgetKind::SetupKey) {
                return DefWindowProcW(hwnd, msg, wparam, lparam);
            }
            if let Some(ch) = char::from_u32(wparam.0 as u32) {
                if !ch.is_control() {
                    inst.input_buffer.push(ch);
                    WidgetManager::redraw_instance(inst);
                }
            }
            LRESULT(0)
        }
        WM_CLOSE => {
            let _ = KillTimer(hwnd, FADE_TIMER_ID);
            let _ = ShowWindow(hwnd, SW_HIDE);
            LRESULT(0)
        }
        WM_DESTROY => {
            let _ = KillTimer(hwnd, FADE_TIMER_ID);
            LRESULT(0)
        }
        _ => DefWindowProcW(hwnd, msg, wparam, lparam),
    }
}

fn submit_input(inst: &mut WidgetInstance) {
    let text = inst.input_buffer.trim().to_string();
    if text.is_empty() {
        return;
    }
    match inst.spec.kind {
        WidgetKind::SetupKey => {
            if let Ok(mut guard) = payload_store().lock() {
                guard.api_key_text = Some(text);
            }
            inst.input_buffer.clear();
            unsafe {
                let _ = ShowWindow(inst.hwnd, SW_HIDE);
            }
            post_to_owner(WM_AI_SAVE_KEY, WPARAM(0), LPARAM(0));
        }
        WidgetKind::PromptInput => {
            if let Ok(mut guard) = payload_store().lock() {
                guard.prompt_text = Some(text);
            }
            inst.input_buffer.clear();
            WidgetManager::redraw_instance(inst);
            post_to_owner(WM_AI_SUBMIT_PROMPT, WPARAM(0), LPARAM(0));
        }
        _ => {}
    }
}

fn hit_test(buttons: &[ButtonHit], x: f32, y: f32) -> Option<WidgetBtnAction> {
    for b in buttons {
        if x >= b.rect.0 && x <= b.rect.2 && y >= b.rect.1 && y <= b.rect.3 {
            return Some(b.action);
        }
    }
    None
}

pub fn contains_rtl_script(text: &str) -> bool {
    text.chars().any(|c| {
        let u = c as u32;
        (0x0590..=0x05FF).contains(&u) // Hebrew
            || (0x0600..=0x06FF).contains(&u) // Arabic / Urdu / Persian
            || (0x0750..=0x077F).contains(&u)
            || (0x08A0..=0x08FF).contains(&u)
    })
}

pub fn compute_widget_rect(
    anchor: WidgetAnchor,
    width_px: i32,
    height_px: i32,
    occupied: &[RECT],
) -> RECT {
    let mut pt = POINT::default();
    unsafe {
        let _ = GetCursorPos(&mut pt);
    }
    let work = monitor_work_area_at(pt);
    let margin = 16;

    let (mut x, mut y) = match anchor {
        WidgetAnchor::Notch => {
            let cx = (work.left + work.right - width_px) / 2;
            (cx, work.top + 48)
        }
        WidgetAnchor::Auto | WidgetAnchor::TopRight => (work.right - width_px - margin, work.top + 48),
        WidgetAnchor::BottomRight => (work.right - width_px - margin, work.bottom - height_px - 76),
        WidgetAnchor::ScreenPos(px, py) => (px, py),
    };

    x = x.clamp(work.left + margin, (work.right - width_px - margin).max(work.left + margin));
    y = y.clamp(work.top + 42, (work.bottom - height_px - 72).max(work.top + 42));

    let mut candidate = RECT {
        left: x,
        top: y,
        right: x + width_px,
        bottom: y + height_px,
    };

    // Shift downward if overlapping an existing widget.
    for _ in 0..MAX_ACTIVE_WIDGETS {
        let overlaps = occupied.iter().any(|r| {
            candidate.left < r.right
                && candidate.right > r.left
                && candidate.top < r.bottom
                && candidate.bottom > r.top
        });
        if !overlaps {
            break;
        }
        let next_top = candidate.top + 132;
        if next_top + height_px <= work.bottom - 72 {
            candidate.top = next_top;
            candidate.bottom = next_top + height_px;
        } else {
            candidate.left = (candidate.left - width_px - 12).max(work.left + margin);
            candidate.right = candidate.left + width_px;
            break;
        }
    }

    candidate
}

fn monitor_work_area_at(pt: POINT) -> RECT {
    unsafe {
        let hmon = MonitorFromPoint(pt, MONITOR_DEFAULTTONEAREST);
        let mut mi = MONITORINFO {
            cbSize: size_of::<MONITORINFO>() as u32,
            ..Default::default()
        };
        if GetMonitorInfoW(hmon, &mut mi).as_bool() {
            mi.rcWork
        } else {
            RECT {
                left: 0,
                top: 0,
                right: 1920,
                bottom: 1040,
            }
        }
    }
}

fn copy_to_clipboard(text: &str) {
    let wide: Vec<u16> = text.encode_utf16().chain(Some(0)).collect();
    let bytes = wide.len() * 2;
    unsafe {
        if OpenClipboard(None).is_ok() {
            let _ = EmptyClipboard();
            if let Ok(hmem) = GlobalAlloc(GMEM_MOVEABLE, bytes) {
                let ptr = GlobalLock(hmem) as *mut u16;
                if !ptr.is_null() {
                    ptr::copy_nonoverlapping(wide.as_ptr(), ptr, wide.len());
                    let _ = GlobalUnlock(hmem);
                    let _ = SetClipboardData(13, windows::Win32::Foundation::HANDLE(hmem.0));
                }
            }
            let _ = CloseClipboard();
        }
    }
}

fn read_clipboard_text() -> Option<String> {
    use windows::Win32::System::DataExchange::{GetClipboardData, IsClipboardFormatAvailable};
    unsafe {
        if IsClipboardFormatAvailable(13).is_err() {
            return None;
        }
        if OpenClipboard(None).is_err() {
            return None;
        }
        let mut result = None;
        if let Ok(handle) = GetClipboardData(13) {
            let hglobal = windows::Win32::Foundation::HGLOBAL(handle.0);
            let ptr = GlobalLock(hglobal) as *const u16;
            if !ptr.is_null() {
                let mut len = 0usize;
                while *ptr.add(len) != 0 && len < 512 {
                    len += 1;
                }
                let slice = std::slice::from_raw_parts(ptr, len);
                result = Some(String::from_utf16_lossy(slice));
                let _ = GlobalUnlock(hglobal);
            }
        }
        let _ = CloseClipboard();
        result
    }
}

struct DibSurface {
    mem_dc: HDC,
    bitmap: HBITMAP,
    old_bitmap: HGDIOBJ,
    width: i32,
    height: i32,
}

impl DibSurface {
    fn new(width: i32, height: i32) -> Result<Self> {
        unsafe {
            let screen_dc = GetDC(None);
            let mem_dc = CreateCompatibleDC(screen_dc);
            let _ = ReleaseDC(None, screen_dc);
            let bmi = BITMAPINFO {
                bmiHeader: BITMAPINFOHEADER {
                    biSize: size_of::<BITMAPINFOHEADER>() as u32,
                    biWidth: width,
                    biHeight: -height,
                    biPlanes: 1,
                    biBitCount: 32,
                    biCompression: BI_RGB.0,
                    ..Default::default()
                },
                ..Default::default()
            };
            let mut bits: *mut c_void = ptr::null_mut();
            let bitmap = CreateDIBSection(mem_dc, &bmi, DIB_RGB_COLORS, &mut bits, None, 0)?;
            let old_bitmap = SelectObject(mem_dc, bitmap);
            Ok(Self {
                mem_dc,
                bitmap,
                old_bitmap,
                width,
                height,
            })
        }
    }
}

impl Drop for DibSurface {
    fn drop(&mut self) {
        unsafe {
            SelectObject(self.mem_dc, self.old_bitmap);
            let _ = DeleteObject(self.bitmap);
            let _ = DeleteDC(self.mem_dc);
        }
    }
}

struct WidgetRenderer {
    _factory: ID2D1Factory,
    dwrite: IDWriteFactory,
    rt: ID2D1DCRenderTarget,
    bg_brush: ID2D1SolidColorBrush,
    border_brush: ID2D1SolidColorBrush,
    surface_brush: ID2D1SolidColorBrush,
    accent_brush: ID2D1SolidColorBrush,
    warn_brush: ID2D1SolidColorBrush,
    text_brush: ID2D1SolidColorBrush,
    muted_brush: ID2D1SolidColorBrush,
    dark_text_brush: ID2D1SolidColorBrush,
    surface: Option<DibSurface>,
}

impl WidgetRenderer {
    fn new() -> Result<Self> {
        unsafe {
            let factory: ID2D1Factory =
                D2D1CreateFactory(D2D1_FACTORY_TYPE_SINGLE_THREADED, None)?;
            let dwrite: IDWriteFactory = DWriteCreateFactory(DWRITE_FACTORY_TYPE_SHARED)?;
            let props = D2D1_RENDER_TARGET_PROPERTIES {
                r#type: D2D1_RENDER_TARGET_TYPE_DEFAULT,
                pixelFormat: D2D1_PIXEL_FORMAT {
                    format: windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT_B8G8R8A8_UNORM,
                    alphaMode: D2D1_ALPHA_MODE_PREMULTIPLIED,
                },
                dpiX: 96.0,
                dpiY: 96.0,
                usage: D2D1_RENDER_TARGET_USAGE_NONE,
                minLevel: D2D1_FEATURE_LEVEL_DEFAULT,
            };
            let rt = factory.CreateDCRenderTarget(&props)?;
            let mk = |r: f32, g: f32, b: f32, a: f32| {
                rt.CreateSolidColorBrush(&D2D1_COLOR_F { r, g, b, a }, None)
            };
            Ok(Self {
                _factory: factory,
                dwrite,
                bg_brush: mk(0.02, 0.02, 0.02, 1.0)?,
                border_brush: mk(1.0, 1.0, 1.0, 0.16)?,
                surface_brush: mk(0.11, 0.11, 0.12, 1.0)?,
                accent_brush: mk(1.0, 1.0, 1.0, 1.0)?,
                warn_brush: mk(0.95, 0.65, 0.22, 1.0)?,
                text_brush: mk(1.0, 1.0, 1.0, 1.0)?,
                muted_brush: mk(0.66, 0.69, 0.74, 1.0)?,
                dark_text_brush: mk(0.03, 0.03, 0.04, 1.0)?,
                rt,
                surface: None,
            })
        }
    }

    fn measure_and_layout(
        &self,
        spec: &WidgetSpec,
        input_buffer: &str,
        _focused: bool,
        width_dip: f32,
    ) -> (f32, Vec<ButtonHit>) {
        let mut buttons = Vec::new();
        buttons.push(ButtonHit {
            rect: (width_dip - 30.0, 10.0, width_dip - 10.0, 30.0),
            action: WidgetBtnAction::Close,
        });
        if matches!(spec.kind, WidgetKind::Reply | WidgetKind::Note) {
            buttons.push(ButtonHit {
                rect: (width_dip - 56.0, 10.0, width_dip - 34.0, 30.0),
                action: WidgetBtnAction::Copy,
            });
            buttons.push(ButtonHit {
                rect: (width_dip - 82.0, 10.0, width_dip - 60.0, 30.0),
                action: WidgetBtnAction::Pin,
            });
        }

        let text_h = self.measure_body_height(&spec.text, spec.font_size, width_dip - 32.0);
        let mut total_h = 40.0 + text_h + 16.0;

        match spec.kind {
            WidgetKind::PromptInput | WidgetKind::SetupKey => {
                let input_y = total_h;
                buttons.push(ButtonHit {
                    rect: (14.0, input_y, width_dip - 82.0, input_y + 32.0),
                    action: WidgetBtnAction::FocusInput,
                });
                buttons.push(ButtonHit {
                    rect: (width_dip - 76.0, input_y, width_dip - 14.0, input_y + 32.0),
                    action: WidgetBtnAction::Submit,
                });
                let _ = input_buffer;
                total_h += 44.0;
            }
            WidgetKind::ConfirmGate => {
                let btn_y = total_h;
                buttons.push(ButtonHit {
                    rect: (14.0, btn_y, 160.0, btn_y + 32.0),
                    action: WidgetBtnAction::ConfirmYes,
                });
                buttons.push(ButtonHit {
                    rect: (width_dip - 160.0, btn_y, width_dip - 14.0, btn_y + 32.0),
                    action: WidgetBtnAction::ConfirmNo,
                });
                total_h += 44.0;
            }
            _ => {}
        }

        (
            total_h.clamp(WIDGET_MIN_HEIGHT_DIP, WIDGET_MAX_HEIGHT_DIP),
            buttons,
        )
    }

    fn measure_body_height(&self, text: &str, font_size: f32, max_w: f32) -> f32 {
        if text.is_empty() {
            return 22.0;
        }
        unsafe {
            let Ok(fmt) = self.dwrite.CreateTextFormat(
                w!("Segoe UI"),
                None,
                DWRITE_FONT_WEIGHT_NORMAL,
                DWRITE_FONT_STYLE_NORMAL,
                DWRITE_FONT_STRETCH_NORMAL,
                font_size,
                w!(""),
            ) else {
                return 40.0;
            };
            let _ = fmt.SetWordWrapping(DWRITE_WORD_WRAPPING_WRAP);
            let wide: Vec<u16> = text.encode_utf16().collect();
            let Ok(layout) = self.dwrite.CreateTextLayout(&wide, &fmt, max_w, 320.0) else {
                return 40.0;
            };
            let mut metrics = std::mem::zeroed();
            if layout.GetMetrics(&mut metrics).is_ok() {
                metrics.height.ceil().max(22.0)
            } else {
                40.0
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn render_and_present(
        &mut self,
        hwnd: HWND,
        origin: POINT,
        width: i32,
        height: i32,
        dpi: u32,
        spec: &WidgetSpec,
        input_buffer: &str,
        input_focused: bool,
        buttons: &[ButtonHit],
        alpha: u8,
    ) -> Result<()> {
        let needs_new = match &self.surface {
            Some(s) => s.width != width || s.height != height,
            None => true,
        };
        if needs_new {
            self.surface = Some(DibSurface::new(width, height)?);
        }
        let mem_dc = self.surface.as_ref().expect("surface").mem_dc;
        let scale = (dpi as f32 / 96.0).max(1.0);
        let w = width as f32;
        let h = height as f32;
        let r = WIDGET_RADIUS_DIP * scale;

        unsafe {
            let bind = RECT {
                left: 0,
                top: 0,
                right: width,
                bottom: height,
            };
            self.rt.BindDC(mem_dc, &bind)?;
            self.rt.BeginDraw();
            self.rt.Clear(Some(&D2D1_COLOR_F {
                r: 0.0,
                g: 0.0,
                b: 0.0,
                a: 0.0,
            }));

            let card = D2D1_ROUNDED_RECT {
                rect: D2D_RECT_F {
                    left: 1.0,
                    top: 1.0,
                    right: w - 1.0,
                    bottom: h - 1.0,
                },
                radiusX: r,
                radiusY: r,
            };
            self.rt.FillRoundedRectangle(&card, &self.bg_brush);
            self.rt.DrawRoundedRectangle(&card, &self.border_brush, 1.0 * scale, None);

            // Header
            self.draw_text(
                &spec.title,
                12.5 * scale,
                true,
                false,
                D2D_RECT_F {
                    left: 14.0 * scale,
                    top: 9.0 * scale,
                    right: (WIDGET_WIDTH_DIP - 88.0) * scale,
                    bottom: 30.0 * scale,
                },
                &self.accent_brush,
                false,
            );

            // Body
            let body_h = self.measure_body_height(&spec.text, spec.font_size, WIDGET_WIDTH_DIP - 32.0);
            let rtl = contains_rtl_script(&spec.text);
            self.draw_text(
                &spec.text,
                spec.font_size * scale,
                false,
                rtl,
                D2D_RECT_F {
                    left: 14.0 * scale,
                    top: 38.0 * scale,
                    right: (WIDGET_WIDTH_DIP - 14.0) * scale,
                    bottom: (38.0 + body_h + 6.0) * scale,
                },
                &self.text_brush,
                false,
            );

            // Buttons & input boxes
            for b in buttons {
                let rect = D2D_RECT_F {
                    left: b.rect.0 * scale,
                    top: b.rect.1 * scale,
                    right: b.rect.2 * scale,
                    bottom: b.rect.3 * scale,
                };
                match b.action {
                    WidgetBtnAction::Close => {
                        self.draw_text("×", 14.0 * scale, true, false, rect, &self.muted_brush, true);
                    }
                    WidgetBtnAction::Copy => {
                        self.draw_text("❐", 11.5 * scale, false, false, rect, &self.muted_brush, true);
                    }
                    WidgetBtnAction::Pin => {
                        let brush = if spec.pinned {
                            &self.accent_brush
                        } else {
                            &self.muted_brush
                        };
                        self.draw_text("•", 14.0 * scale, true, false, rect, brush, true);
                    }
                    WidgetBtnAction::FocusInput => {
                        let rr = D2D1_ROUNDED_RECT {
                            rect,
                            radiusX: 8.0 * scale,
                            radiusY: 8.0 * scale,
                        };
                        self.rt.FillRoundedRectangle(&rr, &self.surface_brush);
                        if input_focused {
                            self.rt.DrawRoundedRectangle(&rr, &self.accent_brush, 1.2 * scale, None);
                        }
                        let shown = if input_buffer.is_empty() {
                            if spec.kind == WidgetKind::SetupKey {
                                "Paste Groq or OpenRouter key (Ctrl+V)...".to_string()
                            } else {
                                "Ask Neo anything...".to_string()
                            }
                        } else if spec.kind == WidgetKind::SetupKey {
                            "•".repeat(input_buffer.chars().count().min(28))
                        } else {
                            input_buffer.to_string()
                        };
                        let brush = if input_buffer.is_empty() {
                            &self.muted_brush
                        } else {
                            &self.text_brush
                        };
                        let mut text_rect = rect;
                        text_rect.left += 8.0 * scale;
                        text_rect.right -= 6.0 * scale;
                        self.draw_text(&shown, 12.0 * scale, false, false, text_rect, brush, false);
                    }
                    WidgetBtnAction::Submit => {
                        let rr = D2D1_ROUNDED_RECT {
                            rect,
                            radiusX: 8.0 * scale,
                            radiusY: 8.0 * scale,
                        };
                        self.rt.FillRoundedRectangle(&rr, &self.accent_brush);
                        let lbl = if spec.kind == WidgetKind::SetupKey {
                            "Save"
                        } else {
                            "Send"
                        };
                        self.draw_text(lbl, 12.0 * scale, true, false, rect, &self.dark_text_brush, true);
                    }
                    WidgetBtnAction::ConfirmYes => {
                        let rr = D2D1_ROUNDED_RECT {
                            rect,
                            radiusX: 8.0 * scale,
                            radiusY: 8.0 * scale,
                        };
                        self.rt.FillRoundedRectangle(&rr, &self.warn_brush);
                        self.draw_text("Confirm", 12.5 * scale, true, false, rect, &self.dark_text_brush, true);
                    }
                    WidgetBtnAction::ConfirmNo => {
                        let rr = D2D1_ROUNDED_RECT {
                            rect,
                            radiusX: 8.0 * scale,
                            radiusY: 8.0 * scale,
                        };
                        self.rt.FillRoundedRectangle(&rr, &self.surface_brush);
                        self.draw_text("Cancel", 12.5 * scale, true, false, rect, &self.text_brush, true);
                    }
                    WidgetBtnAction::Stop => {
                        let rr = D2D1_ROUNDED_RECT {
                            rect,
                            radiusX: 8.0 * scale,
                            radiusY: 8.0 * scale,
                        };
                        self.rt.FillRoundedRectangle(&rr, &self.warn_brush);
                        self.draw_text("Stop", 12.0 * scale, true, false, rect, &self.dark_text_brush, true);
                    }
                }
            }

            self.rt.EndDraw(None, None)?;

            let screen_dc = GetDC(None);
            let dst_pt = origin;
            let sz = SIZE {
                cx: width,
                cy: height,
            };
            let src_pt = POINT { x: 0, y: 0 };
            let blend = windows::Win32::Graphics::Gdi::BLENDFUNCTION {
                BlendOp: 0,
                BlendFlags: 0,
                SourceConstantAlpha: alpha,
                AlphaFormat: 1,
            };
            let _ = UpdateLayeredWindow(
                hwnd,
                screen_dc,
                Some(&dst_pt),
                Some(&sz),
                mem_dc,
                Some(&src_pt),
                COLORREF(0),
                Some(&blend),
                ULW_ALPHA,
            );
            let _ = ReleaseDC(None, screen_dc);
        }
        Ok(())
    }

    fn present_alpha_only(
        &self,
        hwnd: HWND,
        origin: POINT,
        width: i32,
        height: i32,
        alpha: u8,
    ) -> Result<()> {
        let Some(s) = &self.surface else {
            return Ok(());
        };
        unsafe {
            let screen_dc = GetDC(None);
            let sz = SIZE {
                cx: width,
                cy: height,
            };
            let src_pt = POINT { x: 0, y: 0 };
            let blend = windows::Win32::Graphics::Gdi::BLENDFUNCTION {
                BlendOp: 0,
                BlendFlags: 0,
                SourceConstantAlpha: alpha,
                AlphaFormat: 1,
            };
            let _ = UpdateLayeredWindow(
                hwnd,
                screen_dc,
                Some(&origin),
                Some(&sz),
                s.mem_dc,
                Some(&src_pt),
                COLORREF(0),
                Some(&blend),
                ULW_ALPHA,
            );
            let _ = ReleaseDC(None, screen_dc);
        }
        Ok(())
    }

    unsafe fn draw_text(
        &self,
        text: &str,
        size: f32,
        bold: bool,
        rtl: bool,
        rect: D2D_RECT_F,
        brush: &ID2D1SolidColorBrush,
        centered: bool,
    ) {
        let weight = if bold {
            DWRITE_FONT_WEIGHT_SEMI_BOLD
        } else {
            DWRITE_FONT_WEIGHT_NORMAL
        };
        if let Ok(fmt) = self.dwrite.CreateTextFormat(
            w!("Segoe UI"),
            None,
            weight,
            DWRITE_FONT_STYLE_NORMAL,
            DWRITE_FONT_STRETCH_NORMAL,
            size,
            w!(""),
        ) {
            let _ = fmt.SetWordWrapping(DWRITE_WORD_WRAPPING_WRAP);
            let _ = fmt.SetTextAlignment(if centered {
                DWRITE_TEXT_ALIGNMENT_CENTER
            } else {
                DWRITE_TEXT_ALIGNMENT_LEADING
            });
            let _ = fmt.SetParagraphAlignment(if centered {
                DWRITE_PARAGRAPH_ALIGNMENT_CENTER
            } else {
                DWRITE_PARAGRAPH_ALIGNMENT_NEAR
            });
            let _ = fmt.SetReadingDirection(if rtl {
                DWRITE_READING_DIRECTION_RIGHT_TO_LEFT
            } else {
                DWRITE_READING_DIRECTION_LEFT_TO_RIGHT
            });
            let wide: Vec<u16> = text.encode_utf16().collect();
            self.rt.DrawText(
                &wide,
                &fmt,
                &rect,
                brush,
                windows::Win32::Graphics::Direct2D::D2D1_DRAW_TEXT_OPTIONS_ENABLE_COLOR_FONT,
                Default::default(),
            );
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rtl_detection_handles_latin_hindi_and_arabic() {
        assert!(!contains_rtl_script("Hello Neo"));
        assert!(!contains_rtl_script("Chrome kholo aur YouTube chalao"));
        assert!(contains_rtl_script("مرحبا نيو"));
    }

    #[test]
    fn multi_widget_rects_avoid_overlap() {
        let first = compute_widget_rect(WidgetAnchor::TopRight, 340, 110, &[]);
        let second = compute_widget_rect(WidgetAnchor::TopRight, 340, 110, &[first]);
        let overlaps = second.left < first.right
            && second.right > first.left
            && second.top < first.bottom
            && second.bottom > first.top;
        assert!(!overlaps);
    }

    #[test]
    fn fade_alpha_holds_for_2500ms_then_fades_to_zero() {
        assert_eq!(compute_reply_fade_alpha(0), Some(255));
        assert_eq!(compute_reply_fade_alpha(2500), Some(255));
        let mid = compute_reply_fade_alpha(2500 + REPLY_FADE_MS / 2).expect("mid fade");
        assert!(mid > 0 && mid < 255);
        assert_eq!(compute_reply_fade_alpha(2500 + REPLY_FADE_MS), None);
    }
}
