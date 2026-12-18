mod settings;

use std::cell::{Cell, RefCell};
use std::mem::size_of;
use std::sync::mpsc::{self, Receiver, Sender};

use windows::core::{w, Result, HSTRING, PCWSTR};
use windows::Win32::Foundation::{COLORREF, HWND, LPARAM, LRESULT, RECT, WPARAM};
use windows::Win32::Graphics::Gdi::{
    CreateFontW, CreateSolidBrush, DeleteObject, DrawFocusRect, DrawTextW, FillRect,
    GetMonitorInfoW, MonitorFromWindow, RedrawWindow, SelectObject, SetBkColor, SetBkMode,
    SetTextColor, DT_CENTER, DT_LEFT, DT_NOPREFIX, DT_SINGLELINE, DT_VCENTER, HBRUSH, HDC, HFONT,
    MONITORINFO, MONITOR_DEFAULTTOPRIMARY, RDW_ALLCHILDREN, RDW_ERASE, RDW_INVALIDATE, TRANSPARENT,
};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::Controls::{DRAWITEMSTRUCT, ODS_FOCUS, ODS_SELECTED};
use windows::Win32::UI::HiDpi::{AdjustWindowRectExForDpi, GetDpiForWindow};
use windows::Win32::UI::WindowsAndMessaging::*;

use crate::ai::llm::LlmClient;
use crate::system::ai_config::{
    AiConfig, ProviderPreset, SecretKey, GROQ_CHAT_URL, OPENROUTER_CHAT_URL,
};
pub use settings::PanelSettings;

pub const WM_CONTROL_PANEL_REQUEST: u32 = WM_APP + 40;
const PANEL_TIMER: usize = 1;
const PANEL_WIDTH: i32 = 980;
const PANEL_HEIGHT: i32 = 720;
const SIDEBAR_WIDTH: i32 = 218;
const BACKGROUND: COLORREF = COLORREF(0x00faf8f6);
const TEXT: COLORREF = COLORREF(0x00332920);
const SIDEBAR: COLORREF = COLORREF(0x00312418);
const SIDEBAR_TEXT: COLORREF = COLORREF(0x00dfd7cf);
const ACCENT: COLORREF = COLORREF(0x00856d08);
const WHITE: COLORREF = COLORREF(0x00ffffff);
// SS_NOPREFIX, the native STATIC control style for literal ampersands.
const STATIC_NO_PREFIX: WINDOW_STYLE = WINDOW_STYLE(0x80);
const BRAND: i32 = 90;
const BRAND_DETAIL: i32 = 91;
const SIDEBAR_FOOTER: i32 = 92;

const NAV_OVERVIEW: i32 = 100;
const NAV_AI: i32 = 101;
const NAV_VOICE: i32 = 102;
const SAVE: i32 = 103;
const RELOAD: i32 = 104;
const STATUS: i32 = 105;
const SUMMARY: i32 = 106;
const USAGE: i32 = 107;
const KEYS: i32 = 108;
const REFRESH_STATUS: i32 = 109;
const PROVIDER: i32 = 110;
const GROQ_TEXT: i32 = 111;
const GROQ_VISION: i32 = 112;
const OR_TEXT: i32 = 113;
const OR_VISION: i32 = 114;
const FAILOVER: i32 = 115;
const KEY_INPUT: i32 = 116;
const SAVE_KEY: i32 = 117;
const TEST_GROQ: i32 = 118;
const TEST_OR: i32 = 119;
const WHISPER: i32 = 120;
const LANGUAGE: i32 = 121;
const SILENCE: i32 = 122;
const TURNS: i32 = 123;
const SPOKEN: i32 = 124;
const BARGE: i32 = 125;
const NOTCH_ONLY: i32 = 126;
const CONFIRM: i32 = 127;

pub struct Snapshot {
    pub settings: PanelSettings,
    pub groq_key: bool,
    pub openrouter_key: bool,
    pub dock_running: bool,
    pub voice_active: bool,
    pub agent_running: bool,
    pub hotkey_registered: bool,
}

pub enum Request {
    Read,
    Apply(PanelSettings),
    SaveKey(SecretKey),
    Test(ProviderPreset, Sender<String>),
}

// The panel and notch share the same message-loop thread. The message carries
// no pointer or secret; the request and response are moved through these slots.
thread_local! {
    static ACTIVE: Cell<HWND> = Cell::new(HWND::default());
    static PENDING: RefCell<Option<Request>> = const { RefCell::new(None) };
    static RESPONSE: RefCell<Option<std::result::Result<Snapshot, String>>> = const { RefCell::new(None) };
}

pub fn take_request() -> Option<Request> {
    PENDING.with(|slot| slot.borrow_mut().take())
}

pub fn respond(result: std::result::Result<Snapshot, String>) {
    RESPONSE.with(|slot| *slot.borrow_mut() = Some(result));
}

fn request(owner: HWND, value: Request) -> std::result::Result<Snapshot, String> {
    PENDING.with(|slot| *slot.borrow_mut() = Some(value));
    RESPONSE.with(|slot| slot.borrow_mut().take());
    unsafe {
        SendMessageW(owner, WM_CONTROL_PANEL_REQUEST, WPARAM(0), LPARAM(0));
    }
    PENDING.with(|slot| slot.borrow_mut().take());
    RESPONSE
        .with(|slot| slot.borrow_mut().take())
        .unwrap_or_else(|| Err("Mac Style settings are unavailable.".into()))
}

pub fn test_provider(config: &AiConfig, provider: ProviderPreset, sender: Sender<String>) {
    let (endpoint, key) = match provider {
        ProviderPreset::Groq => (GROQ_CHAT_URL, config.resolve_groq_key()),
        ProviderPreset::OpenRouter => (OPENROUTER_CHAT_URL, config.resolve_openrouter_key()),
        ProviderPreset::Custom => return,
    };
    let _ = std::thread::Builder::new()
        .name("neo-provider-test".into())
        .spawn(move || {
            let message = if key.is_empty() {
                format!("{}: add an API key first.", provider.label())
            } else {
                match LlmClient::new().and_then(|client| client.list_models(endpoint, &key)) {
                    Ok(models) => format!(
                        "{}: connected. {} models returned.",
                        provider.label(),
                        models.len()
                    ),
                    Err(err) => {
                        let status = err
                            .strip_prefix("HTTP ")
                            .and_then(|rest| rest.split(':').next())
                            .and_then(|code| code.trim().parse::<u16>().ok());
                        match status {
                            Some(code) => format!(
                                "{}: connection test failed (HTTP {code}).",
                                provider.label()
                            ),
                            None => format!("{}: connection or response error.", provider.label()),
                        }
                    }
                }
            };
            let _ = sender.send(message);
        });
}

struct Panel {
    hwnd: HWND,
    owner: HWND,
    scale: f32,
    font: HFONT,
    heading_font: HFONT,
    brush: HBRUSH,
    sidebar_brush: HBRUSH,
    active_page: usize,
    common_controls: Vec<HWND>,
    pages: [Vec<HWND>; 3],
    custom_language: String,
    connection: Option<Receiver<String>>,
}

impl Drop for Panel {
    fn drop(&mut self) {
        unsafe {
            let _ = DeleteObject(self.font);
            let _ = DeleteObject(self.heading_font);
            let _ = DeleteObject(self.brush);
            let _ = DeleteObject(self.sidebar_brush);
        }
    }
}

pub fn handle_dialog_message(msg: &MSG) -> bool {
    if !(WM_KEYFIRST..=WM_KEYLAST).contains(&msg.message) {
        return false;
    }
    ACTIVE.with(|active| {
        let hwnd = active.get();
        !hwnd.is_invalid()
            && (msg.hwnd == hwnd || unsafe { IsChild(hwnd, msg.hwnd).as_bool() })
            && unsafe { IsDialogMessageW(hwnd, msg).as_bool() }
    })
}

pub fn open(owner: HWND, snapshot: Snapshot) -> Result<()> {
    let existing = ACTIVE.with(Cell::get);
    if !existing.is_invalid() {
        unsafe {
            let _ = ShowWindow(existing, SW_RESTORE);
            let _ = SetForegroundWindow(existing);
        }
        return Ok(());
    }
    unsafe {
        let instance = GetModuleHandleW(None)?;
        let class = w!("MacStyleControlPanel");
        let wc = WNDCLASSEXW {
            cbSize: size_of::<WNDCLASSEXW>() as u32,
            lpfnWndProc: Some(wnd_proc),
            hInstance: instance.into(),
            hCursor: LoadCursorW(None, IDC_ARROW)?,
            lpszClassName: class,
            ..Default::default()
        };
        RegisterClassExW(&wc);
        let dpi = GetDpiForWindow(owner).max(96);
        let mut monitor = MONITORINFO {
            cbSize: size_of::<MONITORINFO>() as u32,
            ..Default::default()
        };
        let known_work_area = GetMonitorInfoW(
            MonitorFromWindow(owner, MONITOR_DEFAULTTOPRIMARY),
            &mut monitor,
        )
        .as_bool();
        let mut scale = dpi as f32 / 96.0;
        if known_work_area {
            scale = scale
                .min(
                    ((monitor.rcWork.right - monitor.rcWork.left - 32) as f32 / PANEL_WIDTH as f32)
                        .min(
                            (monitor.rcWork.bottom - monitor.rcWork.top - 64) as f32
                                / PANEL_HEIGHT as f32,
                        ),
                )
                .max(0.5);
        }
        let style = WS_CAPTION | WS_SYSMENU | WS_MINIMIZEBOX | WS_CLIPCHILDREN;
        let ex_style = WS_EX_CONTROLPARENT | WS_EX_APPWINDOW;
        let mut size = RECT {
            left: 0,
            top: 0,
            right: (PANEL_WIDTH as f32 * scale) as i32,
            bottom: (PANEL_HEIGHT as f32 * scale) as i32,
        };
        AdjustWindowRectExForDpi(&mut size, style, false, ex_style, dpi)?;
        let width = size.right - size.left;
        let height = size.bottom - size.top;
        let (x, y) = if known_work_area {
            (
                monitor.rcWork.left + (monitor.rcWork.right - monitor.rcWork.left - width) / 2,
                monitor.rcWork.top + (monitor.rcWork.bottom - monitor.rcWork.top - height) / 2,
            )
        } else {
            (CW_USEDEFAULT, CW_USEDEFAULT)
        };
        let hwnd = CreateWindowExW(
            ex_style,
            class,
            w!("Mac Style Control Panel"),
            style,
            x,
            y,
            width,
            height,
            owner,
            None,
            instance,
            None,
        )?;
        let font = CreateFontW(
            -(15.0 * scale) as i32,
            0,
            0,
            0,
            400,
            0,
            0,
            0,
            1,
            0,
            0,
            0,
            0,
            w!("Segoe UI"),
        );
        let heading_font = CreateFontW(
            -(24.0 * scale) as i32,
            0,
            0,
            0,
            600,
            0,
            0,
            0,
            1,
            0,
            0,
            0,
            0,
            w!("Segoe UI"),
        );
        let mut panel = Box::new(Panel {
            hwnd,
            owner,
            scale,
            font,
            heading_font,
            brush: CreateSolidBrush(BACKGROUND),
            sidebar_brush: CreateSolidBrush(SIDEBAR),
            active_page: 0,
            common_controls: Vec::new(),
            pages: Default::default(),
            custom_language: snapshot.settings.language.clone(),
            connection: None,
        });
        if let Err(err) = panel.build(&snapshot) {
            let _ = DestroyWindow(hwnd);
            return Err(err);
        }
        SetWindowLongPtrW(
            hwnd,
            GWLP_USERDATA,
            Box::into_raw(Box::new(RefCell::new(*panel))) as isize,
        );
        ACTIVE.with(|active| active.set(hwnd));
        let _ = SetWindowDisplayAffinity(hwnd, WDA_EXCLUDEFROMCAPTURE);
        SetTimer(hwnd, PANEL_TIMER, 500, None);
        let _ = ShowWindow(hwnd, SW_SHOW);
        let _ = SetForegroundWindow(hwnd);
        eprintln!("[MacStyle][ControlPanel] Opened settings window.");
        Ok(())
    }
}

impl Panel {
    fn control(
        &mut self,
        page: Option<usize>,
        class: PCWSTR,
        id: i32,
        text: &str,
        style: WINDOW_STYLE,
        bounds: (i32, i32, i32, i32),
    ) -> Result<HWND> {
        let (x, y, width, height) = bounds;
        let s = |value: i32| (value as f32 * self.scale).round() as i32;
        let hwnd = unsafe {
            CreateWindowExW(
                WINDOW_EX_STYLE(0),
                class,
                &HSTRING::from(text),
                WS_CHILD | WS_CLIPSIBLINGS | style,
                s(x),
                s(y),
                s(width),
                s(height),
                self.hwnd,
                HMENU(id as isize as *mut _),
                GetModuleHandleW(None)?,
                None,
            )?
        };
        unsafe {
            SendMessageW(hwnd, WM_SETFONT, WPARAM(self.font.0 as usize), LPARAM(1));
        }
        if let Some(page) = page {
            self.pages[page].push(hwnd);
        } else {
            self.common_controls.push(hwnd);
            unsafe {
                let _ = ShowWindow(hwnd, SW_SHOW);
            }
        }
        Ok(hwnd)
    }

    fn label(
        &mut self,
        page: Option<usize>,
        id: i32,
        text: &str,
        bounds: (i32, i32, i32, i32),
    ) -> Result<()> {
        self.control(page, w!("STATIC"), id, text, STATIC_NO_PREFIX, bounds)?;
        Ok(())
    }

    fn heading(
        &mut self,
        page: Option<usize>,
        text: &str,
        bounds: (i32, i32, i32, i32),
    ) -> Result<()> {
        let hwnd = self.control(
            page,
            w!("STATIC"),
            if page.is_none() { BRAND } else { 0 },
            text,
            STATIC_NO_PREFIX,
            bounds,
        )?;
        unsafe {
            SendMessageW(
                hwnd,
                WM_SETFONT,
                WPARAM(self.heading_font.0 as usize),
                LPARAM(1),
            );
        }
        Ok(())
    }

    fn button(
        &mut self,
        page: Option<usize>,
        id: i32,
        text: &str,
        bounds: (i32, i32, i32, i32),
    ) -> Result<()> {
        self.control(
            page,
            w!("BUTTON"),
            id,
            text,
            WS_TABSTOP | WINDOW_STYLE(BS_OWNERDRAW as u32),
            bounds,
        )?;
        Ok(())
    }

    fn edit(
        &mut self,
        page: usize,
        id: i32,
        bounds: (i32, i32, i32, i32),
        password: bool,
    ) -> Result<()> {
        let style = WS_TABSTOP
            | WS_BORDER
            | WINDOW_STYLE(ES_AUTOHSCROLL as u32)
            | WINDOW_STYLE(if password { ES_PASSWORD as u32 } else { 0 });
        self.control(Some(page), w!("EDIT"), id, "", style, bounds)?;
        Ok(())
    }

    fn combo(
        &mut self,
        page: usize,
        id: i32,
        bounds: (i32, i32, i32, i32),
        choices: &[&str],
    ) -> Result<()> {
        let hwnd = self.control(
            Some(page),
            w!("COMBOBOX"),
            id,
            "",
            WS_TABSTOP | WINDOW_STYLE(CBS_DROPDOWNLIST as u32) | WS_VSCROLL,
            bounds,
        )?;
        for choice in choices {
            let title = HSTRING::from(*choice);
            unsafe {
                SendMessageW(
                    hwnd,
                    CB_ADDSTRING,
                    WPARAM(0),
                    LPARAM(title.as_ptr() as isize),
                );
            }
        }
        Ok(())
    }

    fn check(
        &mut self,
        page: usize,
        id: i32,
        text: &str,
        bounds: (i32, i32, i32, i32),
    ) -> Result<()> {
        self.control(
            Some(page),
            w!("BUTTON"),
            id,
            text,
            WS_TABSTOP | WINDOW_STYLE(BS_AUTOCHECKBOX as u32),
            bounds,
        )?;
        Ok(())
    }

    fn build(&mut self, snapshot: &Snapshot) -> Result<()> {
        self.heading(None, "Mac Style", (24, 30, 175, 36))?;
        self.label(None, BRAND_DETAIL, "NEO CONTROL PANEL", (26, 77, 170, 24))?;
        self.button(None, NAV_OVERVIEW, "Overview", (18, 132, 182, 44))?;
        self.button(None, NAV_AI, "AI Configuration", (18, 188, 182, 44))?;
        self.button(None, NAV_VOICE, "Voice & Neo", (18, 244, 182, 44))?;
        self.label(
            None,
            SIDEBAR_FOOTER,
            "Windows desktop edition",
            (26, 656, 172, 44),
        )?;

        self.heading(Some(0), "Overview", (250, 28, 690, 38))?;
        self.label(
            Some(0),
            0,
            "Application and service status",
            (252, 77, 470, 26),
        )?;
        self.button(
            Some(0),
            REFRESH_STATUS,
            "Refresh status",
            (784, 69, 156, 36),
        )?;
        self.label(Some(0), SUMMARY, "", (252, 132, 688, 174))?;
        self.heading(Some(0), "Session diagnostics", (250, 332, 690, 38))?;
        self.label(Some(0), USAGE, "", (252, 386, 688, 105))?;
        self.check(
            0,
            NOTCH_ONLY,
            "Start with notch and Neo only",
            (252, 515, 688, 32),
        )?;
        self.label(
            Some(0),
            0,
            "This startup preference applies the next time you launch Mac Style.",
            (252, 555, 688, 42),
        )?;

        self.heading(Some(1), "AI configuration", (250, 28, 690, 38))?;
        self.label(
            Some(1),
            0,
            "Choose your providers, models and credentials.",
            (252, 77, 688, 26),
        )?;
        self.label(Some(1), 0, "Primary provider", (252, 120, 324, 24))?;
        self.combo(
            1,
            PROVIDER,
            (252, 150, 324, 150),
            &["Groq", "OpenRouter", "Custom (existing)"],
        )?;
        self.check(
            1,
            FAILOVER,
            "Automatic provider failover",
            (608, 150, 332, 32),
        )?;
        for (id, label, x, y) in [
            (GROQ_TEXT, "Groq text model", 252, 206),
            (GROQ_VISION, "Groq vision model", 608, 206),
            (OR_TEXT, "OpenRouter text model", 252, 286),
            (OR_VISION, "OpenRouter vision model", 608, 286),
        ] {
            self.label(Some(1), 0, label, (x, y, 332, 24))?;
            self.edit(1, id, (x, y + 30, 324, 32), false)?;
        }
        self.heading(Some(1), "API access", (250, 370, 690, 38))?;
        self.label(Some(1), KEYS, "", (252, 415, 688, 36))?;
        self.label(Some(1), 0, "Add or replace API key", (252, 458, 688, 24))?;
        self.edit(1, KEY_INPUT, (252, 489, 500, 34), true)?;
        self.button(Some(1), SAVE_KEY, "Save key", (766, 489, 174, 34))?;
        self.button(Some(1), TEST_GROQ, "Test Groq", (252, 542, 158, 34))?;
        self.button(Some(1), TEST_OR, "Test OpenRouter", (424, 542, 174, 34))?;
        self.label(
            Some(1),
            0,
            "Tests request the model list.",
            (620, 542, 320, 38),
        )?;

        self.heading(Some(2), "Voice & Neo", (250, 28, 690, 38))?;
        self.label(
            Some(2),
            0,
            "Configure transcription, playback and interruption.",
            (252, 77, 688, 26),
        )?;
        self.label(Some(2), 0, "Whisper model", (252, 120, 324, 24))?;
        self.combo(
            2,
            WHISPER,
            (252, 150, 324, 140),
            &["whisper-large-v3-turbo", "whisper-large-v3"],
        )?;
        self.label(Some(2), 0, "Speech language", (608, 120, 332, 24))?;
        self.combo(
            2,
            LANGUAGE,
            (608, 150, 332, 140),
            &["English", "Automatic", "Keep current language"],
        )?;
        self.label(Some(2), 0, "End silence (350–2000 ms)", (252, 210, 324, 24))?;
        self.edit(2, SILENCE, (252, 240, 324, 32), false)?;
        self.label(Some(2), 0, "Max agent turns (1–24)", (608, 210, 332, 24))?;
        self.edit(2, TURNS, (608, 240, 332, 32), false)?;
        self.heading(Some(2), "Playback and controls", (250, 302, 690, 38))?;
        self.check(
            2,
            SPOKEN,
            "Speak replies with local Piper",
            (252, 350, 688, 32),
        )?;
        self.check(
            2,
            BARGE,
            "Listen for spoken Stop during playback (headphones)",
            (252, 394, 688, 32),
        )?;
        self.check(
            2,
            CONFIRM,
            "Confirm destructive desktop actions",
            (252, 438, 688, 32),
        )?;
        self.label(
            Some(2),
            0,
            "Microphone: Windows default recording device. Hotkey: Ctrl+Space.",
            (252, 490, 688, 26),
        )?;
        self.label(
            Some(2),
            0,
            "STT fallback: Groq → OpenRouter → Windows SAPI5.",
            (252, 521, 688, 26),
        )?;
        self.label(
            Some(2),
            0,
            "Environment overrides take precedence. Re-arm Neo after changing session overrides.",
            (252, 553, 688, 44),
        )?;

        self.label(None, STATUS, "Settings loaded.", (252, 617, 688, 42))?;
        self.button(None, RELOAD, "Reload saved", (598, 669, 162, 35))?;
        self.button(None, SAVE, "Apply settings", (774, 669, 166, 35))?;
        self.populate(snapshot);
        self.show_page(0);
        #[cfg(debug_assertions)]
        self.check_layout();
        Ok(())
    }

    fn field(&self, id: i32) -> HWND {
        unsafe { GetDlgItem(self.hwnd, id).unwrap_or_default() }
    }

    fn set_text(&self, id: i32, text: &str) {
        unsafe {
            let _ = SetWindowTextW(self.field(id), &HSTRING::from(text));
            let _ = RedrawWindow(self.field(id), None, None, RDW_INVALIDATE | RDW_ERASE);
        }
    }

    fn text(&self, id: i32) -> String {
        unsafe {
            let hwnd = self.field(id);
            let mut buffer = vec![0u16; (GetWindowTextLengthW(hwnd).max(0) as usize).min(4096) + 1];
            let len = GetWindowTextW(hwnd, &mut buffer).max(0) as usize;
            String::from_utf16_lossy(&buffer[..len]).trim().to_string()
        }
    }

    fn select(&self, id: i32, value: usize) {
        unsafe {
            SendMessageW(self.field(id), CB_SETCURSEL, WPARAM(value), LPARAM(0));
        }
    }

    fn selected(&self, id: i32) -> isize {
        unsafe { SendMessageW(self.field(id), CB_GETCURSEL, WPARAM(0), LPARAM(0)).0 }
    }

    fn set_check(&self, id: i32, checked: bool) {
        unsafe {
            SendMessageW(
                self.field(id),
                BM_SETCHECK,
                WPARAM(usize::from(checked)),
                LPARAM(0),
            );
        }
    }

    fn checked(&self, id: i32) -> bool {
        unsafe { SendMessageW(self.field(id), BM_GETCHECK, WPARAM(0), LPARAM(0)).0 == 1 }
    }

    fn show_page(&mut self, page: usize) {
        self.active_page = page;
        unsafe {
            for controls in &self.pages {
                for &control in controls {
                    let _ = ShowWindow(control, SW_HIDE);
                }
            }
            for &control in &self.pages[page] {
                let _ = ShowWindow(control, SW_SHOW);
            }
            let _ = RedrawWindow(
                self.hwnd,
                None,
                None,
                RDW_INVALIDATE | RDW_ERASE | RDW_ALLCHILDREN,
            );
        }
    }

    #[cfg(debug_assertions)]
    fn check_layout(&self) {
        use windows::Win32::Graphics::Gdi::{GetDC, ReleaseDC, DT_CALCRECT, DT_WORDBREAK};

        let dc = unsafe { GetDC(self.hwnd) };
        for (page, controls) in self.pages.iter().enumerate() {
            let mut rects: Vec<(i32, RECT)> = Vec::new();
            let mut overlaps = 0;
            let mut label_overflows = 0;
            for &control in self.common_controls.iter().chain(controls) {
                let mut rect = RECT::default();
                unsafe {
                    if GetWindowRect(control, &mut rect).is_ok() {
                        rects.push((GetDlgCtrlID(control), rect));
                        let mut class = [0u16; 32];
                        let class_len = GetClassNameW(control, &mut class).max(0) as usize;
                        if !dc.is_invalid()
                            && String::from_utf16_lossy(&class[..class_len])
                                .eq_ignore_ascii_case("Static")
                        {
                            let len = GetWindowTextLengthW(control).max(0) as usize;
                            if len == 0 {
                                continue;
                            }
                            let mut text = vec![0u16; len + 1];
                            let len = GetWindowTextW(control, &mut text).max(0) as usize;
                            let font = SendMessageW(control, WM_GETFONT, WPARAM(0), LPARAM(0));
                            let previous = SelectObject(dc, HFONT(font.0 as *mut _));
                            let mut measured = RECT {
                                left: 0,
                                top: 0,
                                right: rect.right - rect.left,
                                bottom: 0,
                            };
                            let height = DrawTextW(
                                dc,
                                &mut text[..len],
                                &mut measured,
                                DT_CALCRECT | DT_WORDBREAK | DT_NOPREFIX,
                            );
                            SelectObject(dc, previous);
                            if height > rect.bottom - rect.top
                                || measured.right > rect.right - rect.left
                            {
                                label_overflows += 1;
                                eprintln!("[MacStyle][ControlPanel] Label exceeds bounds: page={page} control={}", GetDlgCtrlID(control));
                            }
                        }
                    }
                }
            }
            for (index, (id, rect)) in rects.iter().enumerate() {
                for (other_id, other) in &rects[index + 1..] {
                    if rect.left < other.right
                        && other.left < rect.right
                        && rect.top < other.bottom
                        && other.top < rect.bottom
                    {
                        overlaps += 1;
                        eprintln!("[MacStyle][ControlPanel] Layout overlap: page={page} controls={id},{other_id}");
                    }
                }
            }
            eprintln!("[MacStyle][ControlPanel] Layout check: page={page} controls={} overlaps={overlaps} label_overflows={label_overflows}", rects.len());
        }
        unsafe {
            let _ = ReleaseDC(self.hwnd, dc);
        }
    }

    unsafe fn draw_button(&self, item: &DRAWITEMSTRUCT) {
        let id = item.CtlID as i32;
        let nav = (NAV_OVERVIEW..=NAV_VOICE).contains(&id);
        let active = nav && self.active_page == (id - NAV_OVERVIEW) as usize;
        let pressed = item.itemState.0 & ODS_SELECTED.0 != 0;
        let primary = matches!(id, SAVE | SAVE_KEY);
        let (background, foreground) = if nav {
            (
                if active || pressed {
                    COLORREF(0x00634d32)
                } else {
                    SIDEBAR
                },
                if active { WHITE } else { SIDEBAR_TEXT },
            )
        } else if primary {
            (
                if pressed {
                    COLORREF(0x00605008)
                } else {
                    ACCENT
                },
                WHITE,
            )
        } else {
            (
                if pressed {
                    COLORREF(0x00e3dfda)
                } else {
                    COLORREF(0x00eeeae5)
                },
                TEXT,
            )
        };
        let brush = CreateSolidBrush(background);
        FillRect(item.hDC, &item.rcItem, brush);
        let _ = DeleteObject(brush);
        let old_font = SelectObject(item.hDC, self.font);
        SetTextColor(item.hDC, foreground);
        SetBkMode(item.hDC, TRANSPARENT);
        let mut text = self.text(id).encode_utf16().collect::<Vec<_>>();
        let mut rect = item.rcItem;
        rect.left += (14.0 * self.scale) as i32;
        rect.right -= (14.0 * self.scale) as i32;
        DrawTextW(
            item.hDC,
            &mut text,
            &mut rect,
            DT_SINGLELINE | DT_VCENTER | DT_NOPREFIX | if nav { DT_LEFT } else { DT_CENTER },
        );
        SelectObject(item.hDC, old_font);
        if item.itemState.0 & ODS_FOCUS.0 != 0 {
            let mut focus = item.rcItem;
            focus.left += 3;
            focus.right -= 3;
            focus.top += 3;
            focus.bottom -= 3;
            let _ = DrawFocusRect(item.hDC, &focus);
        }
    }

    fn refresh_usage(&self) {
        let (attempts, replies, tokens) = crate::ai::trace::usage_snapshot();
        let usage = format!(
            "{attempts} traced HTTP attempts since launch\r\n{tokens} reported tokens across {replies} responses\r\nUsage may be incomplete when a provider omits token counts."
        );
        if self.text(USAGE) != usage {
            self.set_text(USAGE, &usage);
        }
    }

    fn refresh_status(&self, snapshot: &Snapshot) {
        let state = |ready| if ready { "Configured" } else { "Missing" };
        self.set_text(
            KEYS,
            &format!(
                "Groq key: {}    •    OpenRouter key: {}",
                state(snapshot.groq_key),
                state(snapshot.openrouter_key)
            ),
        );
        let summary = format!(
            "Native core: Running\r\nDesktop mode: {}\r\nNeo voice session: {}    •    Agent: {}\r\nPrimary provider: {}    •    API failover: {}\r\nPiper files: {}\r\nCtrl+Space: {}",
            if snapshot.dock_running { "Notch + Dock" } else { "Notch only" },
            if snapshot.voice_active { "Armed" } else { "Inactive" },
            if snapshot.agent_running { "Working" } else { "Idle" },
            snapshot.settings.provider.label(),
            if snapshot.settings.failover { "Enabled" } else { "Disabled" },
            if crate::ai::tts::piper_files_present() { "Present" } else { "Missing" },
            if snapshot.hotkey_registered { "Registered" } else { "Unavailable — use Ask Neo" },
        );
        self.set_text(SUMMARY, &summary);
        self.refresh_usage();
    }

    fn populate(&mut self, snapshot: &Snapshot) {
        let s = &snapshot.settings;
        self.select(
            PROVIDER,
            match s.provider {
                ProviderPreset::Groq => 0,
                ProviderPreset::OpenRouter => 1,
                ProviderPreset::Custom => 2,
            },
        );
        self.set_text(GROQ_TEXT, &s.groq_text);
        self.set_text(GROQ_VISION, &s.groq_vision);
        self.set_text(OR_TEXT, &s.openrouter_text);
        self.set_text(OR_VISION, &s.openrouter_vision);
        self.select(WHISPER, usize::from(s.whisper == "whisper-large-v3"));
        self.custom_language = s.language.clone();
        self.select(
            LANGUAGE,
            match s.language.as_str() {
                "en" => 0,
                "auto" => 1,
                _ => 2,
            },
        );
        self.set_text(SILENCE, &s.silence_ms.to_string());
        self.set_text(TURNS, &s.max_turns.to_string());
        for (id, checked) in [
            (FAILOVER, s.failover),
            (SPOKEN, s.spoken_replies),
            (BARGE, s.barge_in),
            (NOTCH_ONLY, s.start_notch_only),
            (CONFIRM, s.confirm_destructive),
        ] {
            self.set_check(id, checked);
        }
        self.refresh_status(snapshot);
    }

    fn read_settings(&self) -> std::result::Result<PanelSettings, String> {
        Ok(PanelSettings {
            provider: match self.selected(PROVIDER) {
                0 => ProviderPreset::Groq,
                1 => ProviderPreset::OpenRouter,
                2 => ProviderPreset::Custom,
                _ => return Err("Select a provider.".into()),
            },
            groq_text: self.text(GROQ_TEXT),
            groq_vision: self.text(GROQ_VISION),
            openrouter_text: self.text(OR_TEXT),
            openrouter_vision: self.text(OR_VISION),
            whisper: if self.selected(WHISPER) == 1 {
                "whisper-large-v3"
            } else {
                "whisper-large-v3-turbo"
            }
            .into(),
            failover: self.checked(FAILOVER),
            language: match self.selected(LANGUAGE) {
                0 => "en".into(),
                1 => "auto".into(),
                _ => self.custom_language.clone(),
            },
            silence_ms: self
                .text(SILENCE)
                .parse()
                .map_err(|_| "Enter a numeric silence duration.")?,
            max_turns: self
                .text(TURNS)
                .parse()
                .map_err(|_| "Enter a numeric turn limit.")?,
            spoken_replies: self.checked(SPOKEN),
            barge_in: self.checked(BARGE),
            start_notch_only: self.checked(NOTCH_ONLY),
            confirm_destructive: self.checked(CONFIRM),
        })
    }

    fn command(&mut self, id: i32) {
        match id {
            NAV_OVERVIEW | NAV_AI | NAV_VOICE => {
                self.show_page((id - NAV_OVERVIEW) as usize);
                if id == NAV_OVERVIEW {
                    if let Ok(snapshot) = request(self.owner, Request::Read) {
                        self.refresh_status(&snapshot);
                    }
                }
            }
            REFRESH_STATUS => match request(self.owner, Request::Read) {
                Ok(snapshot) => self.refresh_status(&snapshot),
                Err(err) => self.set_text(STATUS, &err),
            },
            RELOAD => match request(self.owner, Request::Read) {
                Ok(snapshot) => {
                    self.populate(&snapshot);
                    self.set_text(KEY_INPUT, "");
                    self.set_text(STATUS, "Saved settings loaded.");
                }
                Err(err) => self.set_text(STATUS, &err),
            },
            SAVE => match self
                .read_settings()
                .and_then(|settings| request(self.owner, Request::Apply(settings)))
            {
                Ok(snapshot) => {
                    self.populate(&snapshot);
                    self.set_text(STATUS, "Settings saved. Startup mode applies next launch.");
                }
                Err(err) => self.set_text(STATUS, &err),
            },
            SAVE_KEY => {
                let secret = SecretKey::new(self.text(KEY_INPUT));
                self.set_text(KEY_INPUT, "");
                if secret.is_empty() {
                    self.set_text(STATUS, "Enter a provider API key.");
                } else {
                    match request(self.owner, Request::SaveKey(secret)) {
                        Ok(snapshot) => {
                            self.select(
                                PROVIDER,
                                match snapshot.settings.provider {
                                    ProviderPreset::Groq => 0,
                                    ProviderPreset::OpenRouter => 1,
                                    ProviderPreset::Custom => 2,
                                },
                            );
                            self.refresh_status(&snapshot);
                            self.set_text(STATUS, "Key saved with DPAPI encryption.");
                        }
                        Err(err) => self.set_text(STATUS, &err),
                    }
                }
            }
            TEST_GROQ | TEST_OR => {
                if self.connection.is_some() {
                    self.set_text(STATUS, "A connection test is already running.");
                    return;
                }
                let (sender, receiver) = mpsc::channel();
                let provider = if id == TEST_GROQ {
                    ProviderPreset::Groq
                } else {
                    ProviderPreset::OpenRouter
                };
                match request(self.owner, Request::Test(provider, sender)) {
                    Ok(_) => {
                        self.connection = Some(receiver);
                        self.set_text(STATUS, "Testing provider connection…");
                    }
                    Err(err) => self.set_text(STATUS, &err),
                }
            }
            _ => {}
        }
    }
}

unsafe extern "system" fn wnd_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    let ptr = GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *mut RefCell<Panel>;
    if ptr.is_null() {
        return DefWindowProcW(hwnd, msg, wparam, lparam);
    }
    if msg == WM_NCDESTROY {
        let _ = KillTimer(hwnd, PANEL_TIMER);
        ACTIVE.with(|active| active.set(HWND::default()));
        SetWindowLongPtrW(hwnd, GWLP_USERDATA, 0);
        drop(Box::from_raw(ptr));
        return DefWindowProcW(hwnd, msg, wparam, lparam);
    }
    if msg == WM_CLOSE {
        let _ = DestroyWindow(hwnd);
        return LRESULT(0);
    }
    let Ok(mut panel) = (*ptr).try_borrow_mut() else {
        return DefWindowProcW(hwnd, msg, wparam, lparam);
    };
    match msg {
        WM_ERASEBKGND => {
            let mut rect = RECT::default();
            if GetClientRect(hwnd, &mut rect).is_ok() {
                let dc = HDC(wparam.0 as *mut _);
                FillRect(dc, &rect, panel.brush);
                let sidebar = RECT {
                    right: (SIDEBAR_WIDTH as f32 * panel.scale) as i32,
                    ..rect
                };
                FillRect(dc, &sidebar, panel.sidebar_brush);
                let divider = RECT {
                    left: sidebar.right + (32.0 * panel.scale) as i32,
                    top: (607.0 * panel.scale) as i32,
                    right: rect.right - (40.0 * panel.scale) as i32,
                    bottom: (607.0 * panel.scale) as i32 + 1,
                };
                let brush = CreateSolidBrush(COLORREF(0x00e1ddd7));
                FillRect(dc, &divider, brush);
                let _ = DeleteObject(brush);
            }
            LRESULT(1)
        }
        WM_CTLCOLORSTATIC | WM_CTLCOLORBTN => {
            let dc = HDC(wparam.0 as *mut _);
            let id = GetDlgCtrlID(HWND(lparam.0 as *mut _));
            if matches!(id, BRAND | BRAND_DETAIL | SIDEBAR_FOOTER) {
                SetTextColor(dc, if id == BRAND { WHITE } else { SIDEBAR_TEXT });
                SetBkColor(dc, SIDEBAR);
                LRESULT(panel.sidebar_brush.0 as isize)
            } else {
                SetTextColor(dc, TEXT);
                SetBkColor(dc, BACKGROUND);
                LRESULT(panel.brush.0 as isize)
            }
        }
        WM_DRAWITEM if lparam.0 != 0 => {
            panel.draw_button(&*(lparam.0 as *const DRAWITEMSTRUCT));
            LRESULT(1)
        }
        WM_COMMAND => {
            if (wparam.0 >> 16) & 0xffff == 0 {
                panel.command((wparam.0 & 0xffff) as i32);
            }
            LRESULT(0)
        }
        WM_TIMER if wparam.0 == PANEL_TIMER => {
            panel.refresh_usage();
            if let Some(receiver) = &panel.connection {
                match receiver.try_recv() {
                    Ok(status) => {
                        panel.set_text(STATUS, &status);
                        panel.connection = None;
                    }
                    Err(mpsc::TryRecvError::Disconnected) => {
                        panel.set_text(STATUS, "Connection test ended unexpectedly.");
                        panel.connection = None;
                    }
                    Err(mpsc::TryRecvError::Empty) => {}
                }
            }
            LRESULT(0)
        }
        _ => DefWindowProcW(hwnd, msg, wparam, lparam),
    }
}
