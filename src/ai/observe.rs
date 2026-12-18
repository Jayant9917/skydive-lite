use std::ffi::c_void;
use std::mem::size_of;
use std::ptr;
use std::time::{Duration, Instant};

use windows::core::{BSTR, VARIANT};
use windows::Win32::Foundation::RECT;
use windows::Win32::Graphics::Gdi::{
    BitBlt, CreateCompatibleDC, CreateDIBSection, DeleteDC, DeleteObject, GetDC, GetMonitorInfoW,
    MonitorFromWindow, ReleaseDC, SelectObject, BITMAPINFO, BITMAPINFOHEADER, BI_RGB,
    DIB_RGB_COLORS, HBITMAP, HDC, HGDIOBJ, MONITORINFO, MONITOR_DEFAULTTOPRIMARY, SRCCOPY,
};
use windows::Win32::Graphics::Imaging::{
    CLSID_WICImagingFactory, GUID_ContainerFormatJpeg, GUID_WICPixelFormat32bppBGRA,
    IWICImagingFactory,
};
use windows::Win32::System::Com::StructuredStorage::CreateStreamOnHGlobal;
use windows::Win32::System::Com::{
    CoCreateInstance, CoInitializeEx, CoUninitialize, CLSCTX_INPROC_SERVER, COINIT_MULTITHREADED,
    IStream, STATFLAG_NONAME, STATSTG, STREAM_SEEK_SET,
};
use windows::Win32::UI::Accessibility::{
    CUIAutomation, IUIAutomation, IUIAutomationElement, UIA_ButtonControlTypeId,
    UIA_CheckBoxControlTypeId, UIA_ComboBoxControlTypeId, UIA_EditControlTypeId,
    UIA_HyperlinkControlTypeId, UIA_ListItemControlTypeId, UIA_MenuItemControlTypeId,
    UIA_TabItemControlTypeId,
};
use windows::Win32::Foundation::{BOOL, HWND, LPARAM};
use windows::Win32::UI::WindowsAndMessaging::{
    EnumWindows, GetForegroundWindow, GetWindowTextW, IsWindowVisible,
};

use crate::system::ai_config::base64_encode;

#[derive(Debug, Clone)]
pub struct UiaTarget {
    pub id: usize,
    pub role: String,
    pub name: String,
    pub norm_x: f32,
    pub norm_y: f32,
}

#[derive(Debug, Clone)]
pub struct ScreenObservation {
    pub foreground_hwnd: HWND,
    pub monitor_rect: RECT,
    pub image_width: u32,
    pub image_height: u32,
    pub jpeg_data_uri: String,
    pub dhash: u64,
    pub foreground_title: String,
    pub running_apps: Vec<String>,
    pub uia_summary: String,
    pub targets: Vec<UiaTarget>,
    pub sensitive_blocked: bool,
}

pub struct CaptureSurface {
    hdc: HDC,
    hbmp: HBITMAP,
    old: HGDIOBJ,
    bits: *mut u8,
    width: i32,
    height: i32,
}

impl CaptureSurface {
    pub fn ensure(&mut self, width: i32, height: i32) -> bool {
        if self.width == width && self.height == height && !self.bits.is_null() {
            return true;
        }
        self.release();
        if width <= 0 || height <= 0 {
            return false;
        }
        unsafe {
            let screen = GetDC(None);
            let hdc = CreateCompatibleDC(screen);
            let _ = ReleaseDC(None, screen);
            if hdc.is_invalid() {
                return false;
            }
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
            let mut raw: *mut c_void = ptr::null_mut();
            let Ok(hbmp) = CreateDIBSection(hdc, &bmi, DIB_RGB_COLORS, &mut raw, None, 0) else {
                let _ = DeleteDC(hdc);
                return false;
            };
            let old = SelectObject(hdc, hbmp);
            self.hdc = hdc;
            self.hbmp = hbmp;
            self.old = old;
            self.bits = raw as *mut u8;
            self.width = width;
            self.height = height;
            true
        }
    }

    fn release(&mut self) {
        unsafe {
            if !self.hdc.is_invalid() {
                if !self.old.is_invalid() {
                    SelectObject(self.hdc, self.old);
                }
                if !self.hbmp.is_invalid() {
                    let _ = DeleteObject(self.hbmp);
                }
                let _ = DeleteDC(self.hdc);
            }
        }
        self.hdc = HDC::default();
        self.hbmp = HBITMAP::default();
        self.old = HGDIOBJ::default();
        self.bits = ptr::null_mut();
        self.width = 0;
        self.height = 0;
    }
}

impl Default for CaptureSurface {
    fn default() -> Self {
        Self {
            hdc: HDC::default(),
            hbmp: HBITMAP::default(),
            old: HGDIOBJ::default(),
            bits: ptr::null_mut(),
            width: 0,
            height: 0,
        }
    }
}

impl Drop for CaptureSurface {
    fn drop(&mut self) {
        self.release();
    }
}

pub fn foreground_monitor_rect() -> RECT {
    unsafe {
        let fg = GetForegroundWindow();
        let hmon = MonitorFromWindow(fg, MONITOR_DEFAULTTOPRIMARY);
        let mut mi = MONITORINFO {
            cbSize: size_of::<MONITORINFO>() as u32,
            ..Default::default()
        };
        if GetMonitorInfoW(hmon, &mut mi).as_bool() {
            mi.rcMonitor
        } else {
            RECT {
                left: 0,
                top: 0,
                right: 1920,
                bottom: 1080,
            }
        }
    }
}

pub fn foreground_window_title() -> String {
    unsafe {
        let fg = GetForegroundWindow();
        if fg.0.is_null() {
            return String::new();
        }
        let mut buf = [0u16; 256];
        let len = GetWindowTextW(fg, &mut buf);
        String::from_utf16_lossy(&buf[..len as usize])
    }
}

pub fn is_sensitive_title(title: &str) -> bool {
    let lower = title.to_ascii_lowercase();
    [
        "1password",
        "bitwarden",
        "keepass",
        "lastpass",
        "credential manager",
        "windows security",
        "mac style control panel",
    ]
    .iter()
    .any(|k| lower.contains(k))
}

pub fn enumerate_visible_window_titles() -> Vec<String> {
    unsafe extern "system" fn enum_proc(hwnd: HWND, lparam: LPARAM) -> BOOL {
        if IsWindowVisible(hwnd).as_bool() {
            let mut buf = [0u16; 128];
            let len = GetWindowTextW(hwnd, &mut buf);
            if len > 0 {
                let title = String::from_utf16_lossy(&buf[..len as usize]);
                let trim = title.trim();
                if !trim.is_empty()
                    && !trim.starts_with("Mac Style")
                    && trim != "Neo Cursor"
                    && trim != "Neo Widget"
                    && trim != "Program Manager"
                {
                    let list = &mut *(lparam.0 as *mut Vec<String>);
                    if list.len() < 12 {
                        list.push(trim.chars().take(48).collect());
                    }
                }
            }
        }
        BOOL(1)
    }
    let mut titles = Vec::new();
    unsafe {
        let _ = EnumWindows(Some(enum_proc), LPARAM((&mut titles as *mut Vec<String>) as isize));
    }
    titles
}

pub fn capture_observation(
    surface: &mut CaptureSurface,
    max_width: u32,
    jpeg_quality: u8,
) -> Result<ScreenObservation, String> {
    let foreground_hwnd = unsafe { GetForegroundWindow() };
    let fg_title = foreground_window_title();
    let monitor_rect = foreground_monitor_rect();

    if is_sensitive_title(&fg_title) {
        return Ok(ScreenObservation {
            foreground_hwnd,
            monitor_rect,
            image_width: 0,
            image_height: 0,
            jpeg_data_uri: String::new(),
            dhash: 0,
            foreground_title: fg_title,
            running_apps: Vec::new(),
            uia_summary: "Sensitive password/security window active; observation blocked.".into(),
            targets: Vec::new(),
            sensitive_blocked: true,
        });
    }

    let mon_w = (monitor_rect.right - monitor_rect.left).max(1);
    let mon_h = (monitor_rect.bottom - monitor_rect.top).max(1);
    if !surface.ensure(mon_w, mon_h) {
        return Err("Failed to allocate capture DIB surface".into());
    }

    unsafe {
        let screen_dc = GetDC(None);
        if screen_dc.is_invalid() {
            return Err("GetDC(None) failed".into());
        }
        let blt_res = BitBlt(
            surface.hdc,
            0,
            0,
            mon_w,
            mon_h,
            screen_dc,
            monitor_rect.left,
            monitor_rect.top,
            SRCCOPY,
        );
        let _ = ReleaseDC(None, screen_dc);
        if blt_res.is_err() {
            return Err("BitBlt failed".into());
        }
    }

    let raw_slice = unsafe {
        std::slice::from_raw_parts(surface.bits, (mon_w as usize) * (mon_h as usize) * 4)
    };
    let (scaled_w, scaled_h, scaled_bgra) =
        downscale_bgra(raw_slice, mon_w as u32, mon_h as u32, max_width.max(320));
    let dhash = compute_dhash_bgra(raw_slice, mon_w as u32, mon_h as u32);
    let jpeg_bytes = encode_bgra_to_jpeg(&scaled_bgra, scaled_w, scaled_h, jpeg_quality)?;
    let jpeg_data_uri = format!("data:image/jpeg;base64,{}", base64_encode(&jpeg_bytes));
    let (uia_summary, targets, uia_password) = query_bounded_uia(monitor_rect);
    let running_apps = enumerate_visible_window_titles();

    if uia_password {
        return Ok(ScreenObservation {
            foreground_hwnd,
            monitor_rect,
            image_width: 0,
            image_height: 0,
            jpeg_data_uri: String::new(),
            dhash,
            foreground_title: fg_title,
            running_apps,
            uia_summary: "Password input focused; capture suppressed.".into(),
            targets: Vec::new(),
            sensitive_blocked: true,
        });
    }

    if unsafe { GetForegroundWindow() } != foreground_hwnd {
        return Err("Foreground changed during observation; observe again.".into());
    }
    Ok(ScreenObservation {
        foreground_hwnd,
        monitor_rect,
        image_width: scaled_w,
        image_height: scaled_h,
        jpeg_data_uri,
        dhash,
        foreground_title: fg_title,
        running_apps,
        uia_summary,
        targets,
        sensitive_blocked: false,
    })
}

pub fn quick_screen_dhash(surface: &mut CaptureSurface) -> Option<u64> {
    let rect = foreground_monitor_rect();
    let mon_w = (rect.right - rect.left).max(1);
    let mon_h = (rect.bottom - rect.top).max(1);
    if !surface.ensure(mon_w, mon_h) {
        return None;
    }
    unsafe {
        let screen_dc = GetDC(None);
        if screen_dc.is_invalid() {
            return None;
        }
        let ok = BitBlt(
            surface.hdc,
            0,
            0,
            mon_w,
            mon_h,
            screen_dc,
            rect.left,
            rect.top,
            SRCCOPY,
        )
        .is_ok();
        let _ = ReleaseDC(None, screen_dc);
        if !ok {
            return None;
        }
        let raw = std::slice::from_raw_parts(surface.bits, (mon_w as usize) * (mon_h as usize) * 4);
        Some(compute_dhash_bgra(raw, mon_w as u32, mon_h as u32))
    }
}

pub fn dhash_distance(a: u64, b: u64) -> u32 {
    (a ^ b).count_ones()
}

pub fn downscale_bgra(src: &[u8], src_w: u32, src_h: u32, max_w: u32) -> (u32, u32, Vec<u8>) {
    if src_w <= max_w {
        return (src_w, src_h, src.to_vec());
    }
    let dst_w = max_w;
    let dst_h = ((src_h as u64 * dst_w as u64) / src_w as u64).max(1) as u32;
    let mut dst = vec![0u8; (dst_w as usize) * (dst_h as usize) * 4];
    for y in 0..dst_h {
        let sy = ((y as u64 * src_h as u64) / dst_h as u64) as u32;
        for x in 0..dst_w {
            let sx = ((x as u64 * src_w as u64) / dst_w as u64) as u32;
            let si = ((sy * src_w + sx) as usize) * 4;
            let di = ((y * dst_w + x) as usize) * 4;
            dst[di..di + 4].copy_from_slice(&src[si..si + 4]);
        }
    }
    (dst_w, dst_h, dst)
}

pub fn compute_dhash_bgra(bgra: &[u8], w: u32, h: u32) -> u64 {
    if w < 9 || h < 8 || bgra.len() < (w as usize) * (h as usize) * 4 {
        return 0;
    }
    let mut hash: u64 = 0;
    let mut bit = 0u32;
    for row in 0..8u32 {
        let y = ((row * h) / 8).min(h - 1);
        let mut prev_luma = 0u32;
        for col in 0..9u32 {
            let x = ((col * w) / 9).min(w - 1);
            let idx = ((y * w + x) as usize) * 4;
            let luma = (bgra[idx + 2] as u32 * 30 + bgra[idx + 1] as u32 * 59 + bgra[idx] as u32 * 11)
                / 100;
            if col > 0 {
                if luma > prev_luma {
                    hash |= 1u64 << bit;
                }
                bit += 1;
            }
            prev_luma = luma;
        }
    }
    hash
}

fn encode_bgra_to_jpeg(bgra: &[u8], w: u32, h: u32, _quality: u8) -> Result<Vec<u8>, String> {
    unsafe {
        let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
        let factory: IWICImagingFactory =
            CoCreateInstance(&CLSID_WICImagingFactory, None, CLSCTX_INPROC_SERVER)
                .map_err(|e| format!("WIC factory: {e}"))?;
        let stream: IStream =
            CreateStreamOnHGlobal(None, true).map_err(|e| format!("CreateStream: {e}"))?;
        let encoder = factory
            .CreateEncoder(&GUID_ContainerFormatJpeg, ptr::null())
            .map_err(|e| format!("CreateEncoder: {e}"))?;
        encoder
            .Initialize(&stream, windows::Win32::Graphics::Imaging::WICBitmapEncoderNoCache)
            .map_err(|e| format!("Encoder init: {e}"))?;

        let mut frame = None;
        let mut bag = None;
        encoder
            .CreateNewFrame(&mut frame, &mut bag)
            .map_err(|e| format!("CreateNewFrame: {e}"))?;
        let frame = frame.ok_or_else(|| "missing WIC frame".to_string())?;
        frame
            .Initialize(bag.as_ref())
            .map_err(|e| format!("Frame init: {e}"))?;
        frame
            .SetSize(w, h)
            .map_err(|e| format!("Frame SetSize: {e}"))?;
        let mut fmt = GUID_WICPixelFormat32bppBGRA;
        frame
            .SetPixelFormat(&mut fmt)
            .map_err(|e| format!("Frame SetPixelFormat: {e}"))?;

        let stride = w * 4;
        frame
            .WritePixels(h, stride, bgra)
            .map_err(|e| format!("WritePixels: {e}"))?;
        frame.Commit().map_err(|e| format!("Frame Commit: {e}"))?;
        encoder
            .Commit()
            .map_err(|e| format!("Encoder Commit: {e}"))?;

        let mut stat = STATSTG::default();
        stream
            .Stat(&mut stat, STATFLAG_NONAME)
            .map_err(|e| format!("Stream Stat: {e}"))?;
        let len = stat.cbSize as usize;
        let mut new_pos = 0u64;
        stream
            .Seek(0, STREAM_SEEK_SET, Some(&mut new_pos))
            .map_err(|e| format!("Stream Seek: {e}"))?;

        let mut out = vec![0u8; len];
        let mut read = 0u32;
        stream
            .Read(out.as_mut_ptr() as *mut c_void, len as u32, Some(&mut read))
            .ok()
            .map_err(|e| format!("Stream Read: {e}"))?;
        out.truncate(read as usize);
        Ok(out)
    }
}

pub fn query_bounded_uia(mon: RECT) -> (String, Vec<UiaTarget>, bool) {
    let deadline = Instant::now() + Duration::from_millis(180);
    let mon_w = (mon.right - mon.left).max(1) as f32;
    let mon_h = (mon.bottom - mon.top).max(1) as f32;

    let mut targets = Vec::new();
    let mut password_focused = false;

    unsafe {
        let com_ok = CoInitializeEx(None, COINIT_MULTITHREADED).is_ok();
        if let Ok(uia) = CoCreateInstance::<_, IUIAutomation>(&CUIAutomation, None, CLSCTX_INPROC_SERVER)
        {
            if let Ok(focused) = uia.GetFocusedElement() {
                if let Ok(is_pw) = focused.CurrentIsPassword() {
                    if is_pw.as_bool() {
                        password_focused = true;
                    }
                }
            }

            if !password_focused {
                if let Ok(root) = uia.GetRootElement() {
                    if let Ok(walker) = uia.ControlViewWalker() {
                        let fg = GetForegroundWindow();
                        let start_el = uia.ElementFromHandle(fg).unwrap_or(root);
                        walk_uia(
                            &walker,
                            &start_el,
                            0,
                            12,
                            60,
                            deadline,
                            mon,
                            mon_w,
                            mon_h,
                            &mut targets,
                        );
                    }
                }
            }
        }
        if com_ok {
            CoUninitialize();
        }
    }

    let summary = targets
        .iter()
        .map(|t| {
            format!(
                "[{}] {} \"{}\" @({:.0},{:.0})",
                t.id, t.role, t.name, t.norm_x, t.norm_y
            )
        })
        .collect::<Vec<_>>()
        .join("\n");

    (summary, targets, password_focused)
}

#[allow(clippy::too_many_arguments)]
unsafe fn walk_uia(
    walker: &windows::Win32::UI::Accessibility::IUIAutomationTreeWalker,
    el: &IUIAutomationElement,
    depth: usize,
    max_depth: usize,
    max_nodes: usize,
    deadline: Instant,
    mon: RECT,
    mon_w: f32,
    mon_h: f32,
    out: &mut Vec<UiaTarget>,
) {
    if depth > max_depth || out.len() >= max_nodes || Instant::now() >= deadline {
        return;
    }

    let offscreen = el
        .CurrentIsOffscreen()
        .map(|b| b.as_bool())
        .unwrap_or(false);
    if !offscreen {
        if let Ok(ct) = el.CurrentControlType() {
            let role = if ct == UIA_ButtonControlTypeId {
                Some("Button")
            } else if ct == UIA_EditControlTypeId {
                Some("Edit")
            } else if ct == UIA_HyperlinkControlTypeId {
                Some("Link")
            } else if ct == UIA_MenuItemControlTypeId {
                Some("MenuItem")
            } else if ct == UIA_TabItemControlTypeId {
                Some("Tab")
            } else if ct == UIA_ListItemControlTypeId {
                Some("ListItem")
            } else if ct == UIA_ComboBoxControlTypeId {
                Some("Combo")
            } else if ct == UIA_CheckBoxControlTypeId {
                Some("Check")
            } else {
                None
            };
            if let Some(kind) = role {
                let name = el
                    .CurrentName()
                    .map(|b: BSTR| b.to_string())
                    .unwrap_or_default();
                let name_trim: String = name.trim().chars().take(48).collect();
                if !name_trim.is_empty() || kind == "Edit" {
                    if let Ok(rc) = el.CurrentBoundingRectangle() {
                        if rc.right > rc.left && rc.bottom > rc.top {
                            let cx = ((rc.left + rc.right) as f32 * 0.5 - mon.left as f32) / mon_w
                                * 1000.0;
                            let cy = ((rc.top + rc.bottom) as f32 * 0.5 - mon.top as f32) / mon_h
                                * 1000.0;
                            if (0.0..=1000.0).contains(&cx) && (0.0..=1000.0).contains(&cy) {
                                let idx = out.len() + 1;
                                out.push(UiaTarget {
                                    id: idx,
                                    role: kind.to_string(),
                                    name: name_trim,
                                    norm_x: cx,
                                    norm_y: cy,
                                });
                            }
                        }
                    }
                }
            }
        }
    }

    if let Ok(mut child) = walker.GetFirstChildElement(el) {
        while out.len() < max_nodes && Instant::now() < deadline {
            walk_uia(
                walker,
                &child,
                depth + 1,
                max_depth,
                max_nodes,
                deadline,
                mon,
                mon_w,
                mon_h,
                out,
            );
            match walker.GetNextSiblingElement(&child) {
                Ok(next) => child = next,
                Err(_) => break,
            }
        }
    }
    let _ = VARIANT::default();
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dhash_identical_images_have_zero_distance() {
        let mut img = vec![0u8; 32 * 32 * 4];
        for y in 0..32u32 {
            for x in 0..32u32 {
                let i = ((y * 32 + x) as usize) * 4;
                img[i] = (x * 7) as u8;
                img[i + 1] = (y * 5) as u8;
                img[i + 2] = ((x + y) * 3) as u8;
                img[i + 3] = 255;
            }
        }
        let h1 = compute_dhash_bgra(&img, 32, 32);
        let h2 = compute_dhash_bgra(&img, 32, 32);
        assert_eq!(dhash_distance(h1, h2), 0);
    }

    #[test]
    fn sensitive_title_detects_vaults() {
        assert!(is_sensitive_title("Bitwarden - Chrome"));
        assert!(is_sensitive_title("Windows Security"));
        assert!(!is_sensitive_title("YouTube - Google Chrome"));
    }
}
