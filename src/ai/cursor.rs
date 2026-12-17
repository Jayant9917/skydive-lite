use std::ffi::c_void;
use std::mem::size_of;
use std::ptr;
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};

use windows::core::{w, Result};
use windows::Win32::Foundation::{COLORREF, HWND, LPARAM, LRESULT, POINT, RECT, SIZE, WPARAM};
use windows::Win32::Graphics::Direct2D::Common::{
    D2D1_ALPHA_MODE_PREMULTIPLIED, D2D1_COLOR_F, D2D1_FIGURE_BEGIN_FILLED, D2D1_FIGURE_END_CLOSED,
    D2D1_PIXEL_FORMAT, D2D_POINT_2F, D2D_RECT_F,
};
use windows::Win32::Graphics::Direct2D::{
    D2D1CreateFactory, ID2D1DCRenderTarget, ID2D1Factory, ID2D1SolidColorBrush,
    D2D1_ELLIPSE, D2D1_FACTORY_TYPE_SINGLE_THREADED, D2D1_FEATURE_LEVEL_DEFAULT,
    D2D1_RENDER_TARGET_PROPERTIES, D2D1_RENDER_TARGET_TYPE_DEFAULT,
    D2D1_RENDER_TARGET_USAGE_NONE, D2D1_ROUNDED_RECT,
};
use windows::Win32::Graphics::DirectWrite::{
    DWriteCreateFactory, IDWriteFactory, DWRITE_FACTORY_TYPE_SHARED, DWRITE_FONT_STRETCH_NORMAL,
    DWRITE_FONT_STYLE_NORMAL, DWRITE_FONT_WEIGHT_SEMI_BOLD,
};
use windows::Win32::Graphics::Gdi::{
    CreateCompatibleDC, CreateDIBSection, DeleteDC, DeleteObject, GetDC, ReleaseDC, SelectObject,
    BITMAPINFO, BITMAPINFOHEADER, BI_RGB, DIB_RGB_COLORS, HBITMAP, HDC, HGDIOBJ,
};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, DestroyWindow, DispatchMessageW, GetMessageW,
    GetWindowLongPtrW, KillTimer, PostMessageW, RegisterClassExW, SetTimer,
    SetWindowDisplayAffinity, SetWindowLongPtrW, SetWindowPos, ShowWindow, TranslateMessage,
    UpdateLayeredWindow, GWLP_USERDATA, HWND_TOPMOST, MSG, SWP_NOACTIVATE, SWP_NOMOVE,
    SWP_NOSIZE, SWP_SHOWWINDOW, SW_HIDE, ULW_ALPHA, WDA_EXCLUDEFROMCAPTURE, WM_APP, WM_DESTROY,
    WM_NCCREATE, WM_TIMER, WNDCLASSEXW, WS_EX_LAYERED, WS_EX_NOACTIVATE, WS_EX_TOOLWINDOW,
    WS_EX_TOPMOST, WS_EX_TRANSPARENT, WS_POPUP,
};

const CURSOR_WIN_SIZE: i32 = 96;
const CURSOR_CENTER_OFFSET: i32 = 28;
const TIMER_ID: usize = 7;
const WM_CURSOR_SYNC: u32 = WM_APP + 40;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CursorVisualMode {
    Pointer,
    TextBeam,
}

#[derive(Debug, Clone, Copy)]
struct SharedCursorState {
    visible: bool,
    pos_x: i32,
    pos_y: i32,
    mode: CursorVisualMode,
    ripple_started: Option<Instant>,
}

static SHARED_CURSOR: OnceLock<Mutex<SharedCursorState>> = OnceLock::new();
static CURSOR_HWND: OnceLock<Mutex<isize>> = OnceLock::new();

fn shared_state() -> &'static Mutex<SharedCursorState> {
    SHARED_CURSOR.get_or_init(|| {
        Mutex::new(SharedCursorState {
            visible: false,
            pos_x: 960,
            pos_y: 540,
            mode: CursorVisualMode::Pointer,
            ripple_started: None,
        })
    })
}

fn ensure_cursor_thread() {
    let cell = CURSOR_HWND.get_or_init(|| Mutex::new(0));
    if let Ok(g) = cell.lock() {
        if *g != 0 {
            return;
        }
    }
    std::thread::spawn(|| unsafe {
        let Ok(hinstance) = GetModuleHandleW(None) else {
            return;
        };
        let wc = WNDCLASSEXW {
            cbSize: size_of::<WNDCLASSEXW>() as u32,
            lpfnWndProc: Some(cursor_wnd_proc),
            hInstance: hinstance.into(),
            lpszClassName: w!("MacStyleNeoCursorWindow"),
            ..Default::default()
        };
        let _ = RegisterClassExW(&wc);
        let ex_style = WS_EX_LAYERED
            | WS_EX_TRANSPARENT
            | WS_EX_TOPMOST
            | WS_EX_TOOLWINDOW
            | WS_EX_NOACTIVATE;
        let Ok(hwnd) = CreateWindowExW(
            ex_style,
            w!("MacStyleNeoCursorWindow"),
            w!("Neo Cursor"),
            WS_POPUP,
            0,
            0,
            CURSOR_WIN_SIZE,
            CURSOR_WIN_SIZE,
            None,
            None,
            hinstance,
            None,
        ) else {
            return;
        };
        let _ = SetWindowDisplayAffinity(hwnd, WDA_EXCLUDEFROMCAPTURE);
        if let Ok(renderer) = CursorRenderer::new() {
            let boxed = Box::new(renderer);
            SetWindowLongPtrW(hwnd, GWLP_USERDATA, Box::into_raw(boxed) as isize);
        }
        if let Ok(mut g) = cell.lock() {
            *g = hwnd.0 as isize;
        }
        let _ = SetTimer(hwnd, TIMER_ID, 16, None);
        let mut msg = MSG::default();
        while GetMessageW(&mut msg, None, 0, 0).into() {
            let _ = TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }
    });
}

fn post_sync() {
    ensure_cursor_thread();
    if let Ok(g) = CURSOR_HWND.get_or_init(|| Mutex::new(0)).lock() {
        if *g != 0 {
            let hwnd = HWND(*g as *mut c_void);
            unsafe {
                let _ = PostMessageW(hwnd, WM_CURSOR_SYNC, WPARAM(0), LPARAM(0));
            }
        }
    }
}

pub fn set_cursor_active(active: bool, px: i32, py: i32) {
    if let Ok(mut st) = shared_state().lock() {
        st.visible = active;
        st.pos_x = px;
        st.pos_y = py;
        if !active {
            st.ripple_started = None;
        }
    }
    post_sync();
}

pub fn update_cursor_pos(px: i32, py: i32, mode: CursorVisualMode) {
    if let Ok(mut st) = shared_state().lock() {
        st.visible = true;
        st.pos_x = px;
        st.pos_y = py;
        st.mode = mode;
    }
    post_sync();
}

pub fn trigger_click_ripple(px: i32, py: i32) {
    if let Ok(mut st) = shared_state().lock() {
        st.visible = true;
        st.pos_x = px;
        st.pos_y = py;
        st.ripple_started = Some(Instant::now());
    }
    post_sync();
}

/// Evaluates a smooth cubic ease-in-out quadratic Bezier trajectory between two screen points.
pub fn eval_bezier_ease(from: (i32, i32), to: (i32, i32), t_raw: f32) -> (i32, i32) {
    let t = t_raw.clamp(0.0, 1.0);
    // Cubic ease-in-out
    let ease = if t < 0.5 {
        4.0 * t * t * t
    } else {
        1.0 - (-2.0 * t + 2.0).powi(3) / 2.0
    };
    let dx = (to.0 - from.0) as f32;
    let dy = (to.1 - from.1) as f32;
    let dist = (dx * dx + dy * dy).sqrt();
    let arc = (dist * 0.12).min(36.0);
    let mid_x = (from.0 as f32 + to.0 as f32) * 0.5;
    let mid_y = (from.1 as f32 + to.1 as f32) * 0.5 - arc;

    let inv = 1.0 - ease;
    let x = inv * inv * (from.0 as f32) + 2.0 * inv * ease * mid_x + ease * ease * (to.0 as f32);
    let y = inv * inv * (from.1 as f32) + 2.0 * inv * ease * mid_y + ease * ease * (to.1 as f32);
    (x.round() as i32, y.round() as i32)
}

unsafe extern "system" fn cursor_wnd_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    if msg == WM_NCCREATE {
        return DefWindowProcW(hwnd, msg, wparam, lparam);
    }
    let ptr = GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *mut CursorRenderer;
    if ptr.is_null() {
        return DefWindowProcW(hwnd, msg, wparam, lparam);
    }
    let renderer = &mut *ptr;

    match msg {
        WM_TIMER | WM_CURSOR_SYNC => {
            if msg == WM_TIMER && wparam.0 != TIMER_ID {
                return LRESULT(0);
            }
            let snapshot = shared_state().lock().ok().map(|s| *s);
            if let Some(st) = snapshot {
                if !st.visible {
                    let _ = ShowWindow(hwnd, SW_HIDE);
                    return LRESULT(0);
                }
                let ripple_t = st.ripple_started.and_then(|start| {
                    let elapsed = Instant::now().saturating_duration_since(start);
                    if elapsed <= Duration::from_millis(220) {
                        Some(elapsed.as_secs_f32() / 0.22)
                    } else {
                        None
                    }
                });
                let origin = POINT {
                    x: st.pos_x - CURSOR_CENTER_OFFSET,
                    y: st.pos_y - CURSOR_CENTER_OFFSET,
                };
                let _ = renderer.render(hwnd, origin, st.mode, ripple_t);
                let _ = SetWindowPos(
                    hwnd,
                    HWND_TOPMOST,
                    origin.x,
                    origin.y,
                    0,
                    0,
                    SWP_NOACTIVATE | SWP_NOSIZE | SWP_SHOWWINDOW | SWP_NOMOVE,
                );
            }
            LRESULT(0)
        }
        WM_DESTROY => {
            let _ = KillTimer(hwnd, TIMER_ID);
            SetWindowLongPtrW(hwnd, GWLP_USERDATA, 0);
            drop(Box::from_raw(ptr));
            let _ = DestroyWindow(hwnd);
            LRESULT(0)
        }
        _ => DefWindowProcW(hwnd, msg, wparam, lparam),
    }
}

struct CursorRenderer {
    factory: ID2D1Factory,
    dwrite: IDWriteFactory,
    rt: ID2D1DCRenderTarget,
    cyan_brush: ID2D1SolidColorBrush,
    white_brush: ID2D1SolidColorBrush,
    dark_brush: ID2D1SolidColorBrush,
    mem_dc: HDC,
    hbmp: HBITMAP,
    old_bmp: HGDIOBJ,
}

impl CursorRenderer {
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
            let cyan_brush = rt.CreateSolidColorBrush(
                &D2D1_COLOR_F {
                    r: 0.22,
                    g: 0.80,
                    b: 1.0,
                    a: 0.95,
                },
                None,
            )?;
            let white_brush = rt.CreateSolidColorBrush(
                &D2D1_COLOR_F {
                    r: 0.98,
                    g: 0.99,
                    b: 1.0,
                    a: 0.98,
                },
                None,
            )?;
            let dark_brush = rt.CreateSolidColorBrush(
                &D2D1_COLOR_F {
                    r: 0.05,
                    g: 0.07,
                    b: 0.10,
                    a: 0.92,
                },
                None,
            )?;

            let screen_dc = GetDC(None);
            let mem_dc = CreateCompatibleDC(screen_dc);
            let _ = ReleaseDC(None, screen_dc);
            let bmi = BITMAPINFO {
                bmiHeader: BITMAPINFOHEADER {
                    biSize: size_of::<BITMAPINFOHEADER>() as u32,
                    biWidth: CURSOR_WIN_SIZE,
                    biHeight: -CURSOR_WIN_SIZE,
                    biPlanes: 1,
                    biBitCount: 32,
                    biCompression: BI_RGB.0,
                    ..Default::default()
                },
                ..Default::default()
            };
            let mut bits: *mut c_void = ptr::null_mut();
            let hbmp = CreateDIBSection(mem_dc, &bmi, DIB_RGB_COLORS, &mut bits, None, 0)?;
            let old_bmp = SelectObject(mem_dc, hbmp);

            Ok(Self {
                factory,
                dwrite,
                rt,
                cyan_brush,
                white_brush,
                dark_brush,
                mem_dc,
                hbmp,
                old_bmp,
            })
        }
    }

    unsafe fn render(
        &self,
        hwnd: HWND,
        origin: POINT,
        mode: CursorVisualMode,
        ripple_t: Option<f32>,
    ) -> Result<()> {
        let bind = RECT {
            left: 0,
            top: 0,
            right: CURSOR_WIN_SIZE,
            bottom: CURSOR_WIN_SIZE,
        };
        self.rt.BindDC(self.mem_dc, &bind)?;
        self.rt.BeginDraw();
        self.rt.Clear(Some(&D2D1_COLOR_F {
            r: 0.0,
            g: 0.0,
            b: 0.0,
            a: 0.0,
        }));

        let cx = CURSOR_CENTER_OFFSET as f32;
        let cy = CURSOR_CENTER_OFFSET as f32;

        // Soft ambient halo
        self.cyan_brush.SetOpacity(0.22);
        self.rt.FillEllipse(
            &D2D1_ELLIPSE {
                point: D2D_POINT_2F { x: cx + 4.0, y: cy + 6.0 },
                radiusX: 14.0,
                radiusY: 14.0,
            },
            &self.cyan_brush,
        );

        // Expanding click ripple
        if let Some(t) = ripple_t {
            let r = 6.0 + t * 20.0;
            self.cyan_brush.SetOpacity((1.0 - t).clamp(0.0, 1.0) * 0.9);
            self.rt.DrawEllipse(
                &D2D1_ELLIPSE {
                    point: D2D_POINT_2F { x: cx, y: cy },
                    radiusX: r,
                    radiusY: r,
                },
                &self.cyan_brush,
                2.2,
                None,
            );
        }

        self.cyan_brush.SetOpacity(0.95);
        match mode {
            CursorVisualMode::Pointer => {
                if let Ok(geom) = self.factory.CreatePathGeometry() {
                    if let Ok(sink) = geom.Open() {
                        sink.BeginFigure(D2D_POINT_2F { x: cx, y: cy }, D2D1_FIGURE_BEGIN_FILLED);
                        sink.AddLine(D2D_POINT_2F {
                            x: cx,
                            y: cy + 18.0,
                        });
                        sink.AddLine(D2D_POINT_2F {
                            x: cx + 5.0,
                            y: cy + 13.5,
                        });
                        sink.AddLine(D2D_POINT_2F {
                            x: cx + 13.5,
                            y: cy + 13.0,
                        });
                        sink.EndFigure(D2D1_FIGURE_END_CLOSED);
                        let _ = sink.Close();
                        self.rt.FillGeometry(&geom, &self.dark_brush, None);
                        self.rt.DrawGeometry(&geom, &self.cyan_brush, 1.8, None);
                    }
                }
            }
            CursorVisualMode::TextBeam => {
                self.rt.DrawLine(
                    D2D_POINT_2F { x: cx, y: cy - 9.0 },
                    D2D_POINT_2F { x: cx, y: cy + 9.0 },
                    &self.cyan_brush,
                    2.2,
                    None,
                );
                self.rt.DrawLine(
                    D2D_POINT_2F {
                        x: cx - 4.0,
                        y: cy - 9.0,
                    },
                    D2D_POINT_2F {
                        x: cx + 4.0,
                        y: cy - 9.0,
                    },
                    &self.white_brush,
                    1.6,
                    None,
                );
                self.rt.DrawLine(
                    D2D_POINT_2F {
                        x: cx - 4.0,
                        y: cy + 9.0,
                    },
                    D2D_POINT_2F {
                        x: cx + 4.0,
                        y: cy + 9.0,
                    },
                    &self.white_brush,
                    1.6,
                    None,
                );
            }
        }

        // Micro "Neo" pill badge next to pointer
        let pill = D2D1_ROUNDED_RECT {
            rect: D2D_RECT_F {
                left: cx + 13.0,
                top: cy + 16.0,
                right: cx + 43.0,
                bottom: cy + 31.0,
            },
            radiusX: 7.5,
            radiusY: 7.5,
        };
        self.rt.FillRoundedRectangle(&pill, &self.dark_brush);
        self.rt.DrawRoundedRectangle(&pill, &self.cyan_brush, 1.0, None);
        if let Ok(fmt) = self.dwrite.CreateTextFormat(
            w!("Segoe UI"),
            None,
            DWRITE_FONT_WEIGHT_SEMI_BOLD,
            DWRITE_FONT_STYLE_NORMAL,
            DWRITE_FONT_STRETCH_NORMAL,
            9.5,
            w!(""),
        ) {
            let label: Vec<u16> = "Neo".encode_utf16().collect();
            self.rt.DrawText(
                &label,
                &fmt,
                &D2D_RECT_F {
                    left: cx + 16.0,
                    top: cy + 16.5,
                    right: cx + 41.0,
                    bottom: cy + 30.5,
                },
                &self.white_brush,
                windows::Win32::Graphics::Direct2D::D2D1_DRAW_TEXT_OPTIONS_NONE,
                Default::default(),
            );
        }

        self.rt.EndDraw(None, None)?;

        let screen_dc = GetDC(None);
        let sz = SIZE {
            cx: CURSOR_WIN_SIZE,
            cy: CURSOR_WIN_SIZE,
        };
        let src_pt = POINT { x: 0, y: 0 };
        let blend = windows::Win32::Graphics::Gdi::BLENDFUNCTION {
            BlendOp: 0,
            BlendFlags: 0,
            SourceConstantAlpha: 255,
            AlphaFormat: 1,
        };
        let _ = UpdateLayeredWindow(
            hwnd,
            screen_dc,
            Some(&origin),
            Some(&sz),
            self.mem_dc,
            Some(&src_pt),
            COLORREF(0),
            Some(&blend),
            ULW_ALPHA,
        );
        let _ = ReleaseDC(None, screen_dc);
        Ok(())
    }
}

impl Drop for CursorRenderer {
    fn drop(&mut self) {
        unsafe {
            SelectObject(self.mem_dc, self.old_bmp);
            let _ = DeleteObject(self.hbmp);
            let _ = DeleteDC(self.mem_dc);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bezier_ease_starts_and_ends_exact() {
        let start = eval_bezier_ease((100, 200), (500, 600), 0.0);
        let end = eval_bezier_ease((100, 200), (500, 600), 1.0);
        let mid = eval_bezier_ease((100, 200), (500, 600), 0.5);
        assert_eq!(start, (100, 200));
        assert_eq!(end, (500, 600));
        assert!(mid.0 >= 100 && mid.0 <= 500);
    }
}
