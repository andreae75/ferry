//! Files dropped from Explorer when Ferry runs elevated. WinUI gets no OLE
//! drag and drop in an elevated process (with UAC off every process is), so
//! the windows also take the old shell drop, `WM_DROPFILES`, which a message
//! hook on the window's thread reads.

use std::path::PathBuf;
use std::sync::OnceLock;

use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, WPARAM};
use windows::Win32::System::Threading::GetCurrentThreadId;
use windows::Win32::UI::Shell::{DragAcceptFiles, DragFinish, DragQueryFileW, HDROP};
use windows::Win32::UI::WindowsAndMessaging::{
    CallNextHookEx, EnumChildWindows, EnumThreadWindows, MSG, PM_REMOVE, SetWindowsHookExW,
    WH_GETMESSAGE, WM_DROPFILES, WM_NULL,
};
use windows::core::BOOL;

static SENDER: OnceLock<async_channel::Sender<Vec<PathBuf>>> = OnceLock::new();

/// Call on the window's thread. The dropped files come out of the channel.
pub fn listen() -> async_channel::Receiver<Vec<PathBuf>> {
    let (tx, rx) = async_channel::unbounded();
    let _ = SENDER.set(tx);
    unsafe {
        let _ = SetWindowsHookExW(WH_GETMESSAGE, Some(hook), None, GetCurrentThreadId());
    }
    rx
}

/// Call on the window's thread, once the window exists: the drop lands on
/// whichever child window is under the pointer.
pub fn accept() {
    unsafe extern "system" fn child(window: HWND, _: LPARAM) -> BOOL {
        unsafe { DragAcceptFiles(window, true) };
        true.into()
    }
    unsafe extern "system" fn top(window: HWND, _: LPARAM) -> BOOL {
        unsafe {
            DragAcceptFiles(window, true);
            let _ = EnumChildWindows(Some(window), Some(child), LPARAM(0));
        }
        true.into()
    }
    unsafe {
        let _ = EnumThreadWindows(GetCurrentThreadId(), Some(top), LPARAM(0));
    }
}

/// Every dropped path; frees the drop.
unsafe fn paths(drop: HDROP) -> Vec<PathBuf> {
    unsafe {
        let count = DragQueryFileW(drop, u32::MAX, None);
        let paths = (0..count)
            .filter_map(|i| {
                let mut name = vec![0u16; DragQueryFileW(drop, i, None) as usize + 1];
                let n = DragQueryFileW(drop, i, Some(&mut name)) as usize;
                (n > 0).then(|| PathBuf::from(String::from_utf16_lossy(&name[..n])))
            })
            .collect();
        DragFinish(drop);
        paths
    }
}

unsafe extern "system" fn hook(code: i32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    unsafe {
        if code >= 0 && wparam.0 == PM_REMOVE.0 as usize {
            let msg = &mut *(lparam.0 as *mut MSG);
            if msg.message == WM_DROPFILES {
                let dropped = paths(HDROP(msg.wParam.0 as *mut _));
                // Taken from the window, which would free the drop a second time.
                msg.message = WM_NULL;
                if let Some(tx) = SENDER.get() {
                    let _ = tx.try_send(dropped);
                }
            }
        }
        CallNextHookEx(None, code, wparam, lparam)
    }
}
