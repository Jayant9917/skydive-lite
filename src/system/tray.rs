use std::ffi::c_void;
use std::mem::size_of;
use std::ptr;

use windows::core::{w, Result};
use windows::Win32::Foundation::{HWND, LPARAM, POINT, WPARAM};
use windows::Win32::Graphics::Gdi::{
    CreateBitmap, CreateDIBSection, DeleteObject, BITMAPINFO, BITMAPINFOHEADER, BI_RGB,
    DIB_RGB_COLORS, HBITMAP,
};
use windows::Win32::UI::Shell::{
    Shell_NotifyIconW, NIF_ICON, NIF_MESSAGE, NIF_TIP, NIM_ADD, NIM_DELETE, NOTIFYICONDATAW,
};
use windows::Win32::UI::WindowsAndMessaging::{
    AppendMenuW, CreateIconIndirect, CreatePopupMenu, DestroyIcon, DestroyMenu, GetCursorPos,
    LoadIconW, PostMessageW, SetForegroundWindow, TrackPopupMenu, HICON, ICONINFO,
    IDI_APPLICATION, MF_CHECKED, MF_SEPARATOR, MF_STRING, MF_UNCHECKED, TPM_BOTTOMALIGN,
    TPM_LEFTALIGN, WM_APP, WM_NULL,
};

pub const WM_TRAYICON: u32 = WM_APP + 1;
pub const CMD_TOGGLE_NOTCH: usize = 1001;
pub const CMD_TOGGLE_AUTOSTART: usize = 1002;
pub const CMD_QUIT: usize = 1003;
pub const CMD_TOGGLE_DOCK: usize = 1004;
pub const CMD_TOGGLE_REPLACE_TASKBAR: usize = 1005;
pub const CMD_TOGGLE_DOCK_AUTOHIDE: usize = 1006;
pub const CMD_RESTORE_TASKBAR: usize = 1007;
pub const CMD_TOGGLE_GENIE: usize = 1008;
pub const CMD_CONTROL_PANEL: usize = 1009;

#[derive(Debug, Clone, Copy)]
pub struct TrayMenuState {
    pub notch_visible: bool,
    pub dock_visible: bool,
    pub replace_taskbar: bool,
    pub dock_autohide: bool,
    pub taskbar_hidden: bool,
    pub autostart_enabled: bool,
    pub genie_enabled: bool,
}

const TRAY_ICON_ID: u32 = 1;

pub struct TrayIcon {
    hwnd: HWND,
    icon: HICON,
    owns_icon: bool,
    added: bool,
}

impl TrayIcon {
    pub fn new(hwnd: HWND) -> Result<Self> {
        let (icon, owns_icon) = match create_notch_tray_icon() {
            Ok(hicon) => (hicon, true),
            Err(_) => {
                let fallback = unsafe { LoadIconW(None, IDI_APPLICATION)? };
                (fallback, false)
            }
        };

        let mut nid = NOTIFYICONDATAW {
            cbSize: size_of::<NOTIFYICONDATAW>() as u32,
            hWnd: hwnd,
            uID: TRAY_ICON_ID,
            uFlags: NIF_MESSAGE | NIF_ICON | NIF_TIP,
            uCallbackMessage: WM_TRAYICON,
            hIcon: icon,
            ..Default::default()
        };
        write_wide_tip(&mut nid.szTip, "Mac Style Notch & Dock");

        let added = unsafe { Shell_NotifyIconW(NIM_ADD, &nid).as_bool() };
        Ok(Self {
            hwnd,
            icon,
            owns_icon,
            added,
        })
    }

    pub fn show_context_menu(&self, state: TrayMenuState) -> Result<()> {
        unsafe {
            let menu = CreatePopupMenu()?;
            AppendMenuW(menu, MF_STRING, CMD_CONTROL_PANEL, w!("Control Panel"))?;
            AppendMenuW(menu, MF_SEPARATOR, 0, None)?;
            let toggle_label = if state.notch_visible {
                w!("Hide Notch")
            } else {
                w!("Show Notch")
            };
            AppendMenuW(menu, MF_STRING, CMD_TOGGLE_NOTCH, toggle_label)?;

            let dock_label = if state.dock_visible {
                w!("Hide Dock")
            } else {
                w!("Show Dock")
            };
            AppendMenuW(menu, MF_STRING, CMD_TOGGLE_DOCK, dock_label)?;

            let replace_flags = MF_STRING
                | if state.replace_taskbar {
                    MF_CHECKED
                } else {
                    MF_UNCHECKED
                };
            AppendMenuW(
                menu,
                replace_flags,
                CMD_TOGGLE_REPLACE_TASKBAR,
                w!("Replace Windows Taskbar"),
            )?;

            let autohide_flags = MF_STRING
                | if state.dock_autohide {
                    MF_CHECKED
                } else {
                    MF_UNCHECKED
                };
            AppendMenuW(
                menu,
                autohide_flags,
                CMD_TOGGLE_DOCK_AUTOHIDE,
                w!("Auto-hide Dock"),
            )?;

            let genie_flags = MF_STRING
                | if state.genie_enabled {
                    MF_CHECKED
                } else {
                    MF_UNCHECKED
                };
            AppendMenuW(
                menu,
                genie_flags,
                CMD_TOGGLE_GENIE,
                w!("Genie Minimize Effect"),
            )?;

            if state.taskbar_hidden {
                AppendMenuW(
                    menu,
                    MF_STRING,
                    CMD_RESTORE_TASKBAR,
                    w!("Restore Windows Taskbar Now"),
                )?;
            }

            AppendMenuW(menu, MF_SEPARATOR, 0, None)?;

            let autostart_flags = MF_STRING
                | if state.autostart_enabled {
                    MF_CHECKED
                } else {
                    MF_UNCHECKED
                };
            AppendMenuW(
                menu,
                autostart_flags,
                CMD_TOGGLE_AUTOSTART,
                w!("Start with Windows"),
            )?;
            AppendMenuW(menu, MF_SEPARATOR, 0, None)?;
            AppendMenuW(menu, MF_STRING, CMD_QUIT, w!("Quit"))?;

            let mut pt = POINT::default();
            let _ = GetCursorPos(&mut pt);

            // Required by Windows so clicking outside dismisses the tray menu cleanly.
            let _ = SetForegroundWindow(self.hwnd);
            let _ = TrackPopupMenu(
                menu,
                TPM_LEFTALIGN | TPM_BOTTOMALIGN,
                pt.x,
                pt.y,
                0,
                self.hwnd,
                None,
            );
            let _ = PostMessageW(self.hwnd, WM_NULL, WPARAM(0), LPARAM(0));
            let _ = DestroyMenu(menu);
        }
        Ok(())
    }
}

impl Drop for TrayIcon {
    fn drop(&mut self) {
        unsafe {
            if self.added {
                let nid = NOTIFYICONDATAW {
                    cbSize: size_of::<NOTIFYICONDATAW>() as u32,
                    hWnd: self.hwnd,
                    uID: TRAY_ICON_ID,
                    ..Default::default()
                };
                let _ = Shell_NotifyIconW(NIM_DELETE, &nid);
            }
            if self.owns_icon && !self.icon.is_invalid() {
                let _ = DestroyIcon(self.icon);
            }
        }
    }
}

fn write_wide_tip(dst: &mut [u16; 128], text: &str) {
    dst.fill(0);
    for (slot, ch) in dst.iter_mut().take(127).zip(text.encode_utf16()) {
        *slot = ch;
    }
}

/// Renders the notch-with-eyes tray icon into premultiplied BGRA bytes at `size x size`.
pub fn render_notch_tray_pbgra(size: u32) -> Vec<u8> {
    let px_count = (size * size) as usize;
    let mut bytes = vec![0u8; px_count * 4];
    let s = (size as f32) / 32.0;

    for y in 0..size {
        for x in 0..size {
            let fx = (x as f32 + 0.5) / s;
            let fy = (y as f32 + 0.5) / s;
            let in_body = in_rounded_rect(fx, fy, 2.0, 7.0, 30.0, 25.0, 6.0);
            if !in_body {
                continue;
            }

            let left_eye = in_circle(fx, fy, 11.5, 16.0, 3.3);
            let right_eye = in_circle(fx, fy, 20.5, 16.0, 3.3);
            let left_pupil = in_circle(fx, fy, 11.8, 16.2, 1.5);
            let right_pupil = in_circle(fx, fy, 20.8, 16.2, 1.5);

            // BGRA premultiplied (all opaque interior pixels have A = 0xFF).
            let bgra: [u8; 4] = if left_pupil || right_pupil {
                [0x18, 0x12, 0x10, 0xFF]
            } else if left_eye || right_eye {
                [0xFB, 0xF7, 0xF4, 0xFF]
            } else {
                [0x18, 0x13, 0x12, 0xFF]
            };

            let off = ((y * size + x) as usize) * 4;
            bytes[off..off + 4].copy_from_slice(&bgra);
        }
    }
    bytes
}

/// Draws a crisp 32x32 notch-with-eyes tray icon into memory with no external image files.
fn create_notch_tray_icon() -> Result<HICON> {
    const SIZE: i32 = 32;
    let bmi = BITMAPINFO {
        bmiHeader: BITMAPINFOHEADER {
            biSize: size_of::<BITMAPINFOHEADER>() as u32,
            biWidth: SIZE,
            biHeight: -SIZE,
            biPlanes: 1,
            biBitCount: 32,
            biCompression: BI_RGB.0,
            ..Default::default()
        },
        ..Default::default()
    };

    let mut bits_ptr: *mut c_void = ptr::null_mut();
    unsafe {
        let color_bmp: HBITMAP =
            CreateDIBSection(None, &bmi, DIB_RGB_COLORS, &mut bits_ptr, None, 0)?;

        let bgra = render_notch_tray_pbgra(SIZE as u32);
        ptr::copy_nonoverlapping(bgra.as_ptr(), bits_ptr as *mut u8, bgra.len());

        let mask_bits = [0u8; (SIZE * SIZE / 8) as usize];
        let mask_bmp = CreateBitmap(SIZE, SIZE, 1, 1, Some(mask_bits.as_ptr() as *const c_void));

        let info = ICONINFO {
            fIcon: true.into(),
            xHotspot: 0,
            yHotspot: 0,
            hbmMask: mask_bmp,
            hbmColor: color_bmp,
        };

        let icon_res = CreateIconIndirect(&info);
        let _ = DeleteObject(color_bmp);
        let _ = DeleteObject(mask_bmp);
        icon_res
    }
}

fn in_circle(x: f32, y: f32, cx: f32, cy: f32, r: f32) -> bool {
    let dx = x - cx;
    let dy = y - cy;
    dx * dx + dy * dy <= r * r
}

fn in_rounded_rect(
    x: f32,
    y: f32,
    left: f32,
    top: f32,
    right: f32,
    bottom: f32,
    r: f32,
) -> bool {
    if x < left || x > right || y < top || y > bottom {
        return false;
    }
    let cx = if x < left + r {
        left + r
    } else if x > right - r {
        right - r
    } else {
        x
    };
    let cy = if y < top + r {
        top + r
    } else if y > bottom - r {
        bottom - r
    } else {
        y
    };
    in_circle(x, y, cx, cy, r)
}

#[cfg(test)]
mod tests {
    use super::render_notch_tray_pbgra;

    #[test]
    fn renders_notch_tray_icon_with_eyes_and_valid_premultiplied_alpha() {
        let px = render_notch_tray_pbgra(128);
        assert_eq!(px.len(), 128 * 128 * 4);
        assert!(px.chunks_exact(4).any(|p| p[3] == 255 && p[2] > 200));
        assert!(px.chunks_exact(4).any(|p| p == [0, 0, 0, 0]));
        assert!(px
            .chunks_exact(4)
            .all(|p| p[0] <= p[3] && p[1] <= p[3] && p[2] <= p[3]));
    }
}
