//! Windows: the blurred glass behind the window, which shows wherever the page paints nothing opaque.
//!
//! It is the system's acrylic, asked for with `SetWindowCompositionAttribute` and a colour of our own. That function
//! is not documented, yet Tauri's `windowEffects` will not do: on Windows 11 its `acrylic` is the system backdrop
//! (`DWMSBT_TRANSIENTWINDOW`), which lays a fixed grey layer over the blur that no setting removes, and goes flat grey
//! while the window is inactive. This one adds no layer (the page decides how much shows through) and stays the same
//! with the window in the background. If a version of Windows drops the function, Tauri's effect takes its place:
//! greyer, but still glass, and never a see-through window without any blur.
//!
//! The window has to be transparent (`tauri.windows.conf.json`).

use core::ffi::c_void;

use tauri::WebviewWindow;
use tauri::window::{Effect, EffectsBuilder};
use windows_sys::Win32::System::LibraryLoader::{GetModuleHandleA, GetProcAddress};

/// `ACCENT_POLICY`, as `SetWindowCompositionAttribute` takes it.
#[repr(C)]
struct AccentPolicy {
    state: u32,
    flags: u32,
    /// 0xAABBGGRR.
    color: u32,
    animation: u32,
}

/// `WINDOWCOMPOSITIONATTRIBDATA`.
#[repr(C)]
struct CompositionData {
    attribute: u32,
    data: *mut c_void,
    size: usize,
}

type SetWindowCompositionAttribute = unsafe extern "system" fn(*mut c_void, *mut CompositionData) -> i32;

const WCA_ACCENT_POLICY: u32 = 19;
const ACCENT_ENABLE_ACRYLICBLURBEHIND: u32 = 4;
/// Black at 1 of 255: as good as no colour. At 0 Windows turns the blur off.
const COLOR: u32 = 0x0100_0000;

/// Puts the glass behind the window. On the thread that owns the window (the main one).
pub fn install(window: &WebviewWindow) {
    let Err(reason) = blur_behind(window) else { return };
    log::warn!("[window] no glass of our own ({reason}): the system's acrylic instead");
    if let Err(e) = window.set_effects(EffectsBuilder::new().effect(Effect::Acrylic).build()) {
        log::warn!("[window] could not set the system's acrylic: {e}");
    }
}

fn blur_behind(window: &WebviewWindow) -> Result<(), &'static str> {
    let hwnd = window.hwnd().map_err(|_| "the window has no handle")?;
    // SAFETY: both names are NUL-terminated; user32 is loaded for as long as the process lives (it owns the window).
    let found = unsafe {
        let user32 = GetModuleHandleA(c"user32.dll".as_ptr().cast());
        if user32.is_null() { None } else { GetProcAddress(user32, c"SetWindowCompositionAttribute".as_ptr().cast()) }
    };
    let found = found.ok_or("SetWindowCompositionAttribute is missing")?;
    // SAFETY: this is the function's signature, the same in every version of Windows that has it.
    let set: SetWindowCompositionAttribute = unsafe { core::mem::transmute(found) };
    let mut policy = AccentPolicy { state: ACCENT_ENABLE_ACRYLICBLURBEHIND, flags: 0, color: COLOR, animation: 0 };
    let mut data = CompositionData {
        attribute: WCA_ACCENT_POLICY,
        data: (&raw mut policy).cast(),
        size: size_of::<AccentPolicy>(),
    };
    // SAFETY: `hwnd` is this window's live handle; `policy` and `data` outlive the call, which keeps neither.
    if unsafe { set(hwnd.0, &mut data) } == 0 {
        return Err("SetWindowCompositionAttribute failed");
    }
    Ok(())
}
