//! Side mouse buttons (MB4 = back, MB5 = forward) through a Windows low-level mouse
//! hook (WH_MOUSE_LL) on its own thread. A press counts only when the pointer is over a
//! window of this process; the event is always passed on to other hooks and apps.

use std::sync::OnceLock;

use windows_sys::Win32::Foundation::{LPARAM, LRESULT, POINT, WPARAM};
use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;
use windows_sys::Win32::System::Threading::GetCurrentProcessId;
use windows_sys::Win32::UI::WindowsAndMessaging::*;

const XBUTTON1: u32 = 1;
const XBUTTON2: u32 = 2;

type Callback = Box<dyn Fn(bool) + Send + Sync>;
static CALLBACK: OnceLock<Callback> = OnceLock::new();

fn under_our_window(pt: POINT) -> bool {
    unsafe {
        let hwnd = WindowFromPoint(pt);
        if hwnd.is_null() {
            return false;
        }
        let root = GetAncestor(hwnd, GA_ROOT);
        let root = if root.is_null() { hwnd } else { root };
        let mut pid = 0u32;
        GetWindowThreadProcessId(root, &mut pid);
        pid == GetCurrentProcessId()
    }
}

unsafe extern "system" fn proc(code: i32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    if code == 0 && wparam as u32 == WM_XBUTTONDOWN {
        let info = unsafe { &*(lparam as *const MSLLHOOKSTRUCT) };
        let button = (info.mouseData >> 16) & 0xFFFF;
        if (button == XBUTTON1 || button == XBUTTON2) && under_our_window(info.pt) {
            if let Some(cb) = CALLBACK.get() {
                cb(button == XBUTTON2);
            }
        }
    }
    unsafe { CallNextHookEx(std::ptr::null_mut(), code, wparam, lparam) }
}

/// Start the hook once. `on_press(forward)` runs on the hook thread: keep it quick.
pub fn start(on_press: impl Fn(bool) + Send + Sync + 'static) {
    if CALLBACK.set(Box::new(on_press)).is_err() {
        return;
    }
    std::thread::Builder::new()
        .name("mouse-buttons".into())
        .spawn(|| unsafe {
            let hook = SetWindowsHookExW(WH_MOUSE_LL, Some(proc), GetModuleHandleW(std::ptr::null()), 0);
            if hook.is_null() {
                return;
            }
            let mut msg: MSG = std::mem::zeroed();
            // hooks need a message loop
            while GetMessageW(&mut msg, std::ptr::null_mut(), 0, 0) > 0 {
                TranslateMessage(&msg);
                DispatchMessageW(&msg);
            }
            UnhookWindowsHookEx(hook);
        })
        .ok();
}
