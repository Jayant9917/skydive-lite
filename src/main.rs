#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod ai;
mod dock;
mod genie;
mod notch;
mod system;

use windows::core::Result;
use windows::Win32::Security::PSECURITY_DESCRIPTOR;
use windows::Win32::System::Com::{
    CoInitializeEx, CoInitializeSecurity, CoUninitialize, COINIT_APARTMENTTHREADED, EOAC_NONE,
    RPC_C_AUTHN_LEVEL_DEFAULT, RPC_C_IMP_LEVEL_IMPERSONATE,
};
use windows::Win32::UI::HiDpi::{
    SetProcessDpiAwarenessContext, DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2,
};
use windows::Win32::UI::WindowsAndMessaging::{DispatchMessageW, GetMessageW, TranslateMessage, MSG};

struct TaskbarRestoreOnExit;

impl Drop for TaskbarRestoreOnExit {
    fn drop(&mut self) {
        dock::taskbar::restore_taskbar();
    }
}

fn run(notch_only: bool) -> Result<()> {
    let _restore_guard = (!notch_only).then(|| TaskbarRestoreOnExit);
    unsafe {
        let _ = SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
        CoInitializeEx(None, COINIT_APARTMENTTHREADED).ok()?;
        let _ = CoInitializeSecurity(
            PSECURITY_DESCRIPTOR::default(),
            -1,
            None,
            None,
            RPC_C_AUTHN_LEVEL_DEFAULT,
            RPC_C_IMP_LEVEL_IMPERSONATE,
            None,
            EOAC_NONE,
            None,
        );
    }

    let notch_hwnd = notch::window::create_and_show_notch()?;
    if !notch_only {
        let dock_hwnd = dock::window::create_and_show_dock(notch_hwnd)?;
        notch::window::set_dock_hwnd(notch_hwnd, dock_hwnd);
    }

    unsafe {
        let mut msg = MSG::default();
        while GetMessageW(&mut msg, None, 0, 0).into() {
            let _ = TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }
        CoUninitialize();
    }

    Ok(())
}

fn main() {
    let notch_only = std::env::args_os().skip(1).any(|arg| arg == "--notch-only");
    if let Err(err) = run(notch_only) {
        eprintln!("mac-style exited with error: {err:?}");
        std::process::exit(1);
    }
}
