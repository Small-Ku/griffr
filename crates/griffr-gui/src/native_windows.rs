//! Windows caption integration. Winit already supplies the resizable window
//! style and native frame lifecycle; only the maximize/restore hit target and
//! its non-client mouse handling are needed for drawn caption buttons.
use super::MODAL_OPEN;
use freya::winit::{
    raw_window_handle::{HasWindowHandle, RawWindowHandle},
    window::Window,
};
use std::{cell::Cell, sync::atomic::Ordering};
use windows_sys::Win32::{
    Foundation::{HWND, LPARAM, LRESULT, POINT, RECT, WPARAM},
    Graphics::Gdi::ScreenToClient,
    UI::{
        HiDpi::GetDpiForWindow,
        Input::KeyboardAndMouse::{GetCapture, ReleaseCapture, SetCapture},
        Shell::{DefSubclassProc, RemoveWindowSubclass, SetWindowSubclass},
        WindowsAndMessaging::{
            GetClientRect, IsWindow, IsZoomed, PostMessageW, HTCLIENT, HTMAXBUTTON, SC_MAXIMIZE,
            SC_RESTORE, WM_CANCELMODE, WM_CAPTURECHANGED, WM_LBUTTONUP, WM_NCDESTROY, WM_NCHITTEST,
            WM_NCLBUTTONDBLCLK, WM_NCLBUTTONDOWN, WM_NCLBUTTONUP, WM_SYSCOMMAND,
        },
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
    // The subclass owns its per-window capture state until WM_NCDESTROY.
    let pressed = Box::into_raw(Box::new(Cell::new(false)));
    // SAFETY: Freya calls this on the creating thread while the HWND is valid.
    // The private state stays on that thread and is released at destruction.
    if unsafe {
        SetWindowSubclass(
            hwnd,
            Some(caption_proc),
            CAPTION_SUBCLASS_ID,
            pressed as usize,
        )
    } == 0
    {
        // SAFETY: registration failed, so the callback did not take ownership.
        unsafe { drop(Box::from_raw(pressed)) };
        eprintln!("Could not install native maximize hit testing");
    }
}

unsafe extern "system" fn caption_proc(
    hwnd: HWND,
    message: u32,
    wparam: WPARAM,
    lparam: LPARAM,
    id: usize,
    data: usize,
) -> LRESULT {
    let pressed = data as *mut Cell<bool>;
    // SAFETY: HWND and parameters come from the same-thread subclass
    // dispatcher. `pressed` is the state installed above; do not keep a
    // reference across Win32 calls that can dispatch re-entrant messages.
    unsafe {
        match message {
            WM_NCDESTROY => {
                if RemoveWindowSubclass(hwnd, Some(caption_proc), id) != 0 {
                    drop(Box::from_raw(pressed));
                }
            }
            WM_NCHITTEST => {
                let hit = DefSubclassProc(hwnd, message, wparam, lparam);
                if !MODAL_OPEN.load(Ordering::Acquire)
                    && hit == HTCLIENT as LRESULT
                    && maximize_at_screen(hwnd, lparam)
                {
                    // The shell observes native hover over HTMAXBUTTON.
                    return HTMAXBUTTON as LRESULT;
                }
                return hit;
            }
            WM_NCLBUTTONDOWN | WM_NCLBUTTONDBLCLK
                if wparam == HTMAXBUTTON as WPARAM && !MODAL_OPEN.load(Ordering::Acquire) =>
            {
                // A drawn maximize button has no default non-client action.
                // Capture its press and complete only if release is inside.
                SetCapture(hwnd);
                if GetCapture() == hwnd {
                    (*pressed).set(true);
                }
                return 0;
            }
            WM_NCLBUTTONUP | WM_LBUTTONUP if (*pressed).replace(false) => {
                let inside = if message == WM_NCLBUTTONUP {
                    maximize_at_screen(hwnd, lparam)
                } else {
                    maximize_at_client(hwnd, packed_point(lparam))
                };
                let captured = GetCapture() == hwnd;
                if captured {
                    ReleaseCapture();
                }
                // Deliver one native action on release, not on press. Freya's
                // keyboard/UIA action path remains independent and unchanged.
                if !MODAL_OPEN.load(Ordering::Acquire) && inside && captured && IsWindow(hwnd) != 0
                {
                    let command = if IsZoomed(hwnd) != 0 {
                        SC_RESTORE
                    } else {
                        SC_MAXIMIZE
                    };
                    PostMessageW(hwnd, WM_SYSCOMMAND, command as WPARAM, 0);
                }
                return 0;
            }
            WM_NCLBUTTONUP if wparam == HTMAXBUTTON as WPARAM => return 0,
            WM_CAPTURECHANGED => (*pressed).set(false),
            WM_CANCELMODE if (*pressed).replace(false) && GetCapture() == hwnd => {
                ReleaseCapture();
            }
            _ => {}
        }
        // Hover, system Snap, resize, and unrelated window messages continue
        // through Winit/AccessKit and the original native window procedure.
        DefSubclassProc(hwnd, message, wparam, lparam)
    }
}

fn packed_point(lparam: LPARAM) -> POINT {
    // Sign-extend the packed coordinates: a monitor can have a negative origin.
    POINT {
        x: lparam as i16 as i32,
        y: (lparam >> 16) as i16 as i32,
    }
}

fn maximize_at_screen(hwnd: HWND, lparam: LPARAM) -> bool {
    let mut point = packed_point(lparam);
    // SAFETY: the subclass receives a live HWND and point is an output struct.
    if unsafe { ScreenToClient(hwnd, &mut point) } == 0 {
        return false;
    }
    maximize_at_client(hwnd, point)
}

fn maximize_at_client(hwnd: HWND, point: POINT) -> bool {
    let mut rect = RECT::default();
    // SAFETY: the callback supplies a live HWND and rect is an output struct.
    let dpi = unsafe { GetDpiForWindow(hwnd) };
    if dpi == 0 || unsafe { GetClientRect(hwnd, &mut rect) } == 0 {
        return false;
    }
    let scale = dpi as f32 / 96.;
    super::chrome::maximize_contains(
        (rect.right - rect.left) as f32 / scale,
        point.x as f32 / scale,
        point.y as f32 / scale,
        unsafe { IsZoomed(hwnd) != 0 },
    )
}

pub(super) fn open_external_url(url: &str) {
    let Some(safe) = griffr_runtime::safe_external_url(url) else {
        return;
    };
    use std::os::windows::ffi::OsStrExt;
    let wide: Vec<u16> = std::ffi::OsStr::new(&safe)
        .encode_wide()
        .chain(Some(0))
        .collect();
    let verb: Vec<u16> = std::ffi::OsStr::new("open")
        .encode_wide()
        .chain(Some(0))
        .collect();
    unsafe {
        windows_sys::Win32::UI::Shell::ShellExecuteW(
            std::ptr::null_mut(),
            verb.as_ptr(),
            wide.as_ptr(),
            std::ptr::null(),
            std::ptr::null(),
            1,
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn position_words_sign_extend_negative_coordinates() {
        let packed = ((-400i16 as u16 as u32) | ((-30i16 as u16 as u32) << 16)) as LPARAM;
        let point = packed_point(packed);
        assert_eq!((point.x, point.y), (-400, -30));
    }
}
