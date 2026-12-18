#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod ai;
mod control_panel;
mod dock;
mod genie;
mod notch;
mod system;

use windows::core::{w, Result};
use windows::Win32::Security::PSECURITY_DESCRIPTOR;
use windows::Win32::System::Com::{
    CoInitializeEx, CoInitializeSecurity, CoUninitialize, COINIT_APARTMENTTHREADED, EOAC_NONE,
    RPC_C_AUTHN_LEVEL_DEFAULT, RPC_C_IMP_LEVEL_IMPERSONATE,
};
use windows::Win32::UI::HiDpi::{
    SetProcessDpiAwarenessContext, DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2,
};
use windows::Win32::Foundation::{CloseHandle, GetLastError, HANDLE, LPARAM, WPARAM, ERROR_ALREADY_EXISTS};
use windows::Win32::System::Threading::CreateMutexW;
use windows::Win32::UI::WindowsAndMessaging::{
    DispatchMessageW, GetMessageW, MessageBoxW, PostMessageW, TranslateMessage, MB_OK, MB_ICONINFORMATION, MSG, WM_COMMAND,
};

struct InstanceGuard(HANDLE);

impl Drop for InstanceGuard {
    fn drop(&mut self) {
        unsafe { let _ = CloseHandle(self.0); }
    }
}

struct TaskbarRestoreOnExit;

impl Drop for TaskbarRestoreOnExit {
    fn drop(&mut self) {
        dock::taskbar::restore_taskbar();
    }
}

fn run(notch_only: bool, show_control_panel: bool) -> Result<()> {
    let instance = unsafe { InstanceGuard(CreateMutexW(None, false, w!("Local\\MacStyle.Neo.Instance"))?) };
    if unsafe { GetLastError() } == ERROR_ALREADY_EXISTS {
        eprintln!("[MacStyle] Already running. Quit the existing instance from its notification-area menu first.");
        unsafe {
            MessageBoxW(None, w!("Mac Style is already running. Open its notification-area menu to access the Control Panel or Quit."), w!("Mac Style"), MB_OK | MB_ICONINFORMATION);
        }
        return Ok(());
    }
    let _instance_guard = instance;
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
    if show_control_panel {
        unsafe {
            PostMessageW(notch_hwnd, WM_COMMAND, WPARAM(system::tray::CMD_CONTROL_PANEL), LPARAM(0))?;
        }
    }

    unsafe {
        let mut msg = MSG::default();
        while GetMessageW(&mut msg, None, 0, 0).into() {
            if control_panel::handle_dialog_message(&msg) {
                continue;
            }
            let _ = TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }
        CoUninitialize();
    }

    Ok(())
}

fn main() {
    let notch_only = std::env::args_os().skip(1).any(|arg| arg == "--notch-only")
        || system::ai_config::AiConfig::load_or_default().start_notch_only;
    let show_control_panel = std::env::args_os().skip(1).any(|arg| arg == "--control-panel");
    if let Err(err) = run(notch_only, show_control_panel) {
        eprintln!("mac-style exited with error: {err:?}");
        std::process::exit(1);
    }
}
