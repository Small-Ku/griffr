//! Windows caption integration. Winit already supplies the resizable window
//! style and native frame lifecycle; only the maximize/restore hit target is
//! missing for drawn caption buttons.
use freya::winit::{
    raw_window_handle::{HasWindowHandle, RawWindowHandle},
    window::Window,
};
use windows_sys::Win32::{
    Foundation::{HWND, LPARAM, LRESULT, POINT, RECT, WPARAM},
    Graphics::Gdi::ScreenToClient,
    UI::{
        HiDpi::GetDpiForWindow,
        Shell::{DefSubclassProc, RemoveWindowSubclass, SetWindowSubclass},
        WindowsAndMessaging::{GetClientRect, HTCLIENT, HTMAXBUTTON, WM_NCDESTROY, WM_NCHITTEST},
    },
};

const CAPTION_SUBCLASS_ID: usize = 1;

/// Called by Freya's window-handle hook on the window-owning thread before the
/// launcher is shown. Keep the previous window procedure and AccessKit intact.
pub(super) fn install(window: &mut Window) {
    let Ok(handle) = window.window_handle() else {
        return;
    };
    let RawWindowHandle::Win32(handle) = handle.as_raw() else {
        return;
    };
    let hwnd = handle.hwnd.get() as HWND;
    // SAFETY: Freya calls this on the creating thread while the HWND is valid.
    // No borrowed or owned pointer is stored; the callback detaches at destruction.
    if unsafe { SetWindowSubclass(hwnd, Some(caption_proc), CAPTION_SUBCLASS_ID, 0) } == 0 {
        eprintln!("Could not install native maximize hit testing");
    }
}

unsafe extern "system" fn caption_proc(
    hwnd: HWND,
    message: u32,
    wparam: WPARAM,
    lparam: LPARAM,
    id: usize,
    _data: usize,
) -> LRESULT {
    // SAFETY: HWND, message and parameters are provided by the same-thread
    // subclass dispatcher. Windows owns the chain; remove just our entry.
    if message == WM_NCDESTROY {
        unsafe { RemoveWindowSubclass(hwnd, Some(caption_proc), id) };
    }
    let hit = unsafe { DefSubclassProc(hwnd, message, wparam, lparam) };
    if message == WM_NCHITTEST && hit == HTCLIENT as LRESULT && maximize_at(hwnd, lparam) {
        // Native Windows Snap Layouts identify custom maximize/restore controls
        // through HTMAXBUTTON. Non-client button messages remain owned by Win32.
        HTMAXBUTTON as LRESULT
    } else {
        hit
    }
}

fn maximize_at(hwnd: HWND, lparam: LPARAM) -> bool {
    // Sign-extend the packed screen coordinates (secondary monitors can have
    // negative origins). Convert to logical client coordinates at the HWND DPI.
    let mut point = POINT {
        x: lparam as i16 as i32,
        y: (lparam >> 16) as i16 as i32,
    };
    let mut rect = RECT::default();
    // SAFETY: the callback supplies a live HWND and both output structs exist.
    let dpi = unsafe { GetDpiForWindow(hwnd) };
    if dpi == 0
        || unsafe { ScreenToClient(hwnd, &mut point) } == 0
        || unsafe { GetClientRect(hwnd, &mut rect) } == 0
    {
        return false;
    }
    let scale = dpi as f32 / 96.;
    super::chrome::maximize_contains(
        (rect.right - rect.left) as f32 / scale,
        point.x as f32 / scale,
        point.y as f32 / scale,
    )
}
