//! The window icon. `build.rs` embeds it in the .exe, but a WinUI window does
//! not pick it up on its own.

use windows::Win32::Foundation::{HWND, LPARAM, WPARAM};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::System::Threading::GetCurrentThreadId;
use windows::Win32::UI::WindowsAndMessaging::{
    EnumThreadWindows, GetSystemMetrics, ICON_BIG, ICON_SMALL, IMAGE_ICON, LR_SHARED, LoadImageW,
    SM_CXICON, SM_CXSMICON, SendMessageW, WM_SETICON,
};
use windows::core::{BOOL, PCWSTR};

/// The resource id `winresource` gives the icon.
const RESOURCE: usize = 1;

/// Call on the window's thread, once the window exists.
pub fn apply() {
    unsafe {
        let _ = EnumThreadWindows(GetCurrentThreadId(), Some(one_window), LPARAM(0));
    }
}

unsafe extern "system" fn one_window(window: HWND, _: LPARAM) -> BOOL {
    unsafe {
        let Ok(module) = GetModuleHandleW(None) else {
            return false.into();
        };
        for (kind, metric) in [(ICON_SMALL, SM_CXSMICON), (ICON_BIG, SM_CXICON)] {
            let side = GetSystemMetrics(metric);
            if let Ok(handle) = LoadImageW(
                Some(module.into()),
                PCWSTR(RESOURCE as *const u16),
                IMAGE_ICON,
                side,
                side,
                LR_SHARED,
            ) {
                SendMessageW(
                    window,
                    WM_SETICON,
                    Some(WPARAM(kind as usize)),
                    Some(LPARAM(handle.0 as isize)),
                );
            }
        }
    }
    true.into()
}
