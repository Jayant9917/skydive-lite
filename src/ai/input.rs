use std::mem::size_of;
use std::sync::atomic::{AtomicBool, AtomicI32, Ordering};
use std::sync::{Arc, OnceLock};
use std::thread::JoinHandle;
use std::time::Duration;

use windows::Win32::Foundation::{HANDLE, LPARAM, LRESULT, POINT, RECT, WPARAM};
use windows::Win32::Security::{GetTokenInformation, TokenElevation, TOKEN_ELEVATION, TOKEN_QUERY};
use windows::Win32::System::Threading::{
    GetCurrentThreadId, OpenProcess, OpenProcessToken, PROCESS_QUERY_LIMITED_INFORMATION,
};
use windows::Win32::UI::Input::KeyboardAndMouse::{
    SendInput, INPUT, INPUT_0, INPUT_KEYBOARD, INPUT_MOUSE, KEYBDINPUT, KEYEVENTF_KEYUP,
    KEYEVENTF_UNICODE, MOUSEEVENTF_ABSOLUTE, MOUSEEVENTF_LEFTDOWN, MOUSEEVENTF_LEFTUP,
    MOUSEEVENTF_MOVE, MOUSEEVENTF_RIGHTDOWN, MOUSEEVENTF_RIGHTUP, MOUSEEVENTF_VIRTUALDESK,
    MOUSEEVENTF_WHEEL, MOUSEINPUT, VIRTUAL_KEY, VK_CONTROL, VK_ESCAPE, VK_LWIN, VK_MENU,
    VK_RETURN, VK_SHIFT, VK_TAB,
};
use windows::Win32::UI::WindowsAndMessaging::{
    CallNextHookEx, DispatchMessageW, GetForegroundWindow, GetMessageW, GetSystemMetrics,
    GetWindowThreadProcessId, PostThreadMessageW, SetWindowsHookExW, TranslateMessage,
    UnhookWindowsHookEx, HHOOK, KBDLLHOOKSTRUCT, LLKHF_INJECTED, LLMHF_INJECTED, MSG,
    MSLLHOOKSTRUCT, SM_CXVIRTUALSCREEN, SM_CYVIRTUALSCREEN, SM_XVIRTUALSCREEN,
    SM_YVIRTUALSCREEN, WH_KEYBOARD_LL, WH_MOUSE_LL, WM_KEYDOWN, WM_MOUSEMOVE, WM_QUIT,
};

#[derive(Debug, Clone, Copy)]
pub struct VirtualDesktopBounds {
    pub x: i32,
    pub y: i32,
    pub w: i32,
    pub h: i32,
}

impl VirtualDesktopBounds {
    pub fn query() -> Self {
        unsafe {
            Self {
                x: GetSystemMetrics(SM_XVIRTUALSCREEN),
                y: GetSystemMetrics(SM_YVIRTUALSCREEN),
                w: GetSystemMetrics(SM_CXVIRTUALSCREEN).max(1),
                h: GetSystemMetrics(SM_CYVIRTUALSCREEN).max(1),
            }
        }
    }
}

pub fn norm_to_screen_pixel(nx: f32, ny: f32, mon: RECT) -> (i32, i32) {
    let cx = nx.clamp(0.0, 1000.0) / 1000.0;
    let cy = ny.clamp(0.0, 1000.0) / 1000.0;
    let px = mon.left + ((mon.right - mon.left) as f32 * cx).round() as i32;
    let py = mon.top + ((mon.bottom - mon.top) as f32 * cy).round() as i32;
    (px, py)
}

pub fn pixel_to_virtual_desktop_abs(px: i32, py: i32, vdesk: VirtualDesktopBounds) -> (i32, i32) {
    let ax = (((px - vdesk.x) as f64 * 65535.0) / (vdesk.w - 1).max(1) as f64).round() as i32;
    let ay = (((py - vdesk.y) as f64 * 65535.0) / (vdesk.h - 1).max(1) as f64).round() as i32;
    (ax.clamp(0, 65535), ay.clamp(0, 65535))
}

pub fn is_foreground_elevated() -> bool {
    unsafe {
        let fg = GetForegroundWindow();
        if fg.0.is_null() {
            return false;
        }
        let mut pid = 0u32;
        GetWindowThreadProcessId(fg, Some(&mut pid));
        if pid == 0 {
            return false;
        }
        let Ok(proc_handle) = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid) else {
            return false;
        };
        let mut token = HANDLE::default();
        let mut elevated = false;
        if OpenProcessToken(proc_handle, TOKEN_QUERY, &mut token).is_ok() {
            let mut info = TOKEN_ELEVATION::default();
            let mut ret_len = 0u32;
            if GetTokenInformation(
                token,
                TokenElevation,
                Some((&mut info as *mut TOKEN_ELEVATION) as *mut _),
                size_of::<TOKEN_ELEVATION>() as u32,
                &mut ret_len,
            )
            .is_ok()
            {
                elevated = info.TokenIsElevated != 0;
            }
            let _ = windows::Win32::Foundation::CloseHandle(token);
        }
        let _ = windows::Win32::Foundation::CloseHandle(proc_handle);
        elevated
    }
}

pub fn send_mouse_abs(px: i32, py: i32, extra_flags: u32) -> bool {
    let vdesk = VirtualDesktopBounds::query();
    let (ax, ay) = pixel_to_virtual_desktop_abs(px, py, vdesk);
    let flags = MOUSEEVENTF_MOVE
        | MOUSEEVENTF_ABSOLUTE
        | MOUSEEVENTF_VIRTUALDESK
        | windows::Win32::UI::Input::KeyboardAndMouse::MOUSE_EVENT_FLAGS(extra_flags);
    let input = INPUT {
        r#type: INPUT_MOUSE,
        Anonymous: INPUT_0 {
            mi: MOUSEINPUT {
                dx: ax,
                dy: ay,
                mouseData: 0,
                dwFlags: flags,
                time: 0,
                dwExtraInfo: 0,
            },
        },
    };
    unsafe {
        SendInput(&[input], size_of::<INPUT>() as i32) == 1
    }
}

pub fn send_mouse_button(px: i32, py: i32, right: bool, double: bool) -> bool {
    if !send_mouse_abs(px, py, 0) {
        return false;
    }
    let (down, up) = if right {
        (MOUSEEVENTF_RIGHTDOWN, MOUSEEVENTF_RIGHTUP)
    } else {
        (MOUSEEVENTF_LEFTDOWN, MOUSEEVENTF_LEFTUP)
    };
    let count = if double { 2 } else { 1 };
    for _ in 0..count {
        let inputs = [
            INPUT {
                r#type: INPUT_MOUSE,
                Anonymous: INPUT_0 {
                    mi: MOUSEINPUT {
                        dwFlags: down,
                        ..Default::default()
                    },
                },
            },
            INPUT {
                r#type: INPUT_MOUSE,
                Anonymous: INPUT_0 {
                    mi: MOUSEINPUT {
                        dwFlags: up,
                        ..Default::default()
                    },
                },
            },
        ];
        unsafe {
            let sent = SendInput(&inputs, size_of::<INPUT>() as i32);
            if sent != 2 {
                if sent == 1 {
                    let _ = SendInput(&inputs[1..], size_of::<INPUT>() as i32);
                }
                return false;
            }
        }
        if double {
            std::thread::sleep(Duration::from_millis(40));
        }
    }
    true
}

pub fn send_scroll(delta: i32) {
    let input = INPUT {
        r#type: INPUT_MOUSE,
        Anonymous: INPUT_0 {
            mi: MOUSEINPUT {
                mouseData: (delta * 120) as u32,
                dwFlags: MOUSEEVENTF_WHEEL,
                ..Default::default()
            },
        },
    };
    unsafe {
        let _ = SendInput(&[input], size_of::<INPUT>() as i32);
    }
}

pub fn build_unicode_key_inputs(text: &str) -> Vec<INPUT> {
    let units: Vec<u16> = text.encode_utf16().collect();
    let mut out = Vec::with_capacity(units.len() * 2);
    for code in units {
        out.push(INPUT {
            r#type: INPUT_KEYBOARD,
            Anonymous: INPUT_0 {
                ki: KEYBDINPUT {
                    wVk: VIRTUAL_KEY(0),
                    wScan: code,
                    dwFlags: KEYEVENTF_UNICODE,
                    time: 0,
                    dwExtraInfo: 0,
                },
            },
        });
        out.push(INPUT {
            r#type: INPUT_KEYBOARD,
            Anonymous: INPUT_0 {
                ki: KEYBDINPUT {
                    wVk: VIRTUAL_KEY(0),
                    wScan: code,
                    dwFlags: KEYEVENTF_UNICODE | KEYEVENTF_KEYUP,
                    time: 0,
                    dwExtraInfo: 0,
                },
            },
        });
    }
    out
}

pub fn send_unicode_text(text: &str, press_enter: bool) {
    let mut inputs = build_unicode_key_inputs(text);
    if press_enter {
        inputs.push(INPUT {
            r#type: INPUT_KEYBOARD,
            Anonymous: INPUT_0 {
                ki: KEYBDINPUT {
                    wVk: VK_RETURN,
                    ..Default::default()
                },
            },
        });
        inputs.push(INPUT {
            r#type: INPUT_KEYBOARD,
            Anonymous: INPUT_0 {
                ki: KEYBDINPUT {
                    wVk: VK_RETURN,
                    dwFlags: KEYEVENTF_KEYUP,
                    ..Default::default()
                },
            },
        });
    }
    if !inputs.is_empty() {
        unsafe {
            let _ = SendInput(&inputs, size_of::<INPUT>() as i32);
        }
    }
}

pub fn parse_virtual_key(name: &str) -> Option<VIRTUAL_KEY> {
    let lower = name.trim().to_ascii_lowercase();
    match lower.as_str() {
        "ctrl" | "control" => Some(VK_CONTROL),
        "alt" => Some(VK_MENU),
        "shift" => Some(VK_SHIFT),
        "win" | "super" | "windows" => Some(VK_LWIN),
        "enter" | "return" => Some(VK_RETURN),
        "tab" => Some(VK_TAB),
        "esc" | "escape" => Some(VK_ESCAPE),
        "space" => Some(windows::Win32::UI::Input::KeyboardAndMouse::VK_SPACE),
        "backspace" => Some(windows::Win32::UI::Input::KeyboardAndMouse::VK_BACK),
        "up" => Some(windows::Win32::UI::Input::KeyboardAndMouse::VK_UP),
        "down" => Some(windows::Win32::UI::Input::KeyboardAndMouse::VK_DOWN),
        "left" => Some(windows::Win32::UI::Input::KeyboardAndMouse::VK_LEFT),
        "right" => Some(windows::Win32::UI::Input::KeyboardAndMouse::VK_RIGHT),
        s if s.len() == 1 => {
            let ch = s.chars().next()?.to_ascii_uppercase();
            if ch.is_ascii_alphanumeric() {
                Some(VIRTUAL_KEY(ch as u16))
            } else {
                None
            }
        }
        _ => None,
    }
}

pub struct ModifierDropGuard {
    held: Vec<VIRTUAL_KEY>,
}

impl ModifierDropGuard {
    pub fn release_all(&mut self) {
        if self.held.is_empty() {
            return;
        }
        let inputs: Vec<INPUT> = self
            .held
            .drain(..)
            .rev()
            .map(|vk| INPUT {
                r#type: INPUT_KEYBOARD,
                Anonymous: INPUT_0 {
                    ki: KEYBDINPUT {
                        wVk: vk,
                        dwFlags: KEYEVENTF_KEYUP,
                        ..Default::default()
                    },
                },
            })
            .collect();
        unsafe {
            let _ = SendInput(&inputs, size_of::<INPUT>() as i32);
        }
    }
}

impl Drop for ModifierDropGuard {
    fn drop(&mut self) {
        self.release_all();
    }
}

pub fn send_key_combo(keys: &[String]) {
    let vks: Vec<VIRTUAL_KEY> = keys.iter().filter_map(|k| parse_virtual_key(k)).collect();
    if vks.is_empty() {
        return;
    }
    let mut guard = ModifierDropGuard { held: Vec::new() };
    for &vk in &vks {
        let down = INPUT {
            r#type: INPUT_KEYBOARD,
            Anonymous: INPUT_0 {
                ki: KEYBDINPUT {
                    wVk: vk,
                    ..Default::default()
                },
            },
        };
        unsafe {
            let _ = SendInput(&[down], size_of::<INPUT>() as i32);
        }
        guard.held.push(vk);
    }
    std::thread::sleep(Duration::from_millis(25));
    guard.release_all();
}

// Scoped active-session-only hardware input monitor (physical Esc + physical mouse takeover).
struct HookState {
    abort: Arc<AtomicBool>,
    takeover_px: i32,
    start_pt: Option<POINT>,
}

static HOOK_STATE: OnceLock<std::sync::Mutex<Option<HookState>>> = OnceLock::new();

fn hook_state_cell() -> &'static std::sync::Mutex<Option<HookState>> {
    HOOK_STATE.get_or_init(|| std::sync::Mutex::new(None))
}

pub fn is_hardware_mouse_move(flags: u32) -> bool {
    (flags & LLMHF_INJECTED) == 0
}

pub fn is_hardware_key(flags: u32) -> bool {
    (flags & LLKHF_INJECTED.0) == 0
}

unsafe extern "system" fn ll_keyboard_proc(code: i32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    if code >= 0 && wparam.0 as u32 == WM_KEYDOWN {
        let kb = &*(lparam.0 as *const KBDLLHOOKSTRUCT);
        if is_hardware_key(kb.flags.0) && kb.vkCode == VK_ESCAPE.0 as u32 {
            if let Ok(guard) = hook_state_cell().lock() {
                if let Some(st) = &*guard {
                    st.abort.store(true, Ordering::SeqCst);
                }
            }
        }
    }
    CallNextHookEx(HHOOK::default(), code, wparam, lparam)
}

unsafe extern "system" fn ll_mouse_proc(code: i32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    if code >= 0 && wparam.0 as u32 == WM_MOUSEMOVE {
        let ms = &*(lparam.0 as *const MSLLHOOKSTRUCT);
        if is_hardware_mouse_move(ms.flags) {
            if let Ok(mut guard) = hook_state_cell().lock() {
                if let Some(st) = &mut *guard {
                    if let Some(origin) = st.start_pt {
                        let dx = (ms.pt.x - origin.x).abs();
                        let dy = (ms.pt.y - origin.y).abs();
                        if dx > st.takeover_px || dy > st.takeover_px {
                            st.abort.store(true, Ordering::SeqCst);
                        }
                    } else {
                        st.start_pt = Some(ms.pt);
                    }
                }
            }
        }
    }
    CallNextHookEx(HHOOK::default(), code, wparam, lparam)
}

pub struct ScopedTakeoverGuard {
    tid: Arc<AtomicI32>,
    thread: Option<JoinHandle<()>>,
}

impl ScopedTakeoverGuard {
    pub fn start(abort: Arc<AtomicBool>, takeover_px: i32) -> Self {
        if let Ok(mut guard) = hook_state_cell().lock() {
            *guard = Some(HookState {
                abort,
                takeover_px,
                start_pt: None,
            });
        }
        let tid = Arc::new(AtomicI32::new(0));
        let tid_clone = tid.clone();
        let thread = std::thread::spawn(move || unsafe {
            tid_clone.store(GetCurrentThreadId() as i32, Ordering::SeqCst);
            let h_kb = SetWindowsHookExW(WH_KEYBOARD_LL, Some(ll_keyboard_proc), None, 0).ok();
            let h_ms = SetWindowsHookExW(WH_MOUSE_LL, Some(ll_mouse_proc), None, 0).ok();
            let mut msg = MSG::default();
            while GetMessageW(&mut msg, None, 0, 0).into() {
                let _ = TranslateMessage(&msg);
                DispatchMessageW(&msg);
            }
            if let Some(h) = h_kb {
                let _ = UnhookWindowsHookEx(h);
            }
            if let Some(h) = h_ms {
                let _ = UnhookWindowsHookEx(h);
            }
        });
        Self {
            tid,
            thread: Some(thread),
        }
    }
}

impl Drop for ScopedTakeoverGuard {
    fn drop(&mut self) {
        let t = self.tid.load(Ordering::SeqCst);
        if t != 0 {
            unsafe {
                let _ = PostThreadMessageW(t as u32, WM_QUIT, WPARAM(0), LPARAM(0));
            }
        }
        if let Some(h) = self.thread.take() {
            let _ = h.join();
        }
        if let Ok(mut guard) = hook_state_cell().lock() {
            *guard = None;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn maps_negative_secondary_monitor_to_virtual_desktop() {
        let vdesk = VirtualDesktopBounds {
            x: -1920,
            y: 0,
            w: 3840,
            h: 1080,
        };
        let left_mon = RECT {
            left: -1920,
            top: 0,
            right: 0,
            bottom: 1080,
        };
        let (px, py) = norm_to_screen_pixel(500.0, 500.0, left_mon);
        assert_eq!((px, py), (-960, 540));
        let (ax, ay) = pixel_to_virtual_desktop_abs(px, py, vdesk);
        assert!((ax - 16384).abs() < 20);
        assert!((ay - 32768).abs() < 50);
    }

    #[test]
    fn unicode_key_builder_handles_surrogate_pair_emojis_and_hindi() {
        let inputs = build_unicode_key_inputs("नमस्ते 🎵");
        // "नमस्ते " = 7 UTF-16 units, "🎵" = 2 UTF-16 surrogates -> 9 units * 2 (down+up) = 18
        assert_eq!(inputs.len(), 18);
    }

    #[test]
    fn injected_flags_are_filtered_from_hardware_events() {
        assert!(!is_hardware_mouse_move(LLMHF_INJECTED));
        assert!(is_hardware_mouse_move(0));
        assert!(!is_hardware_key(LLKHF_INJECTED.0));
        assert!(is_hardware_key(0));
    }
}
