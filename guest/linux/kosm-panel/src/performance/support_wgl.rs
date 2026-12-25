//! Windows OpenGL support probe via WGL on a hidden window.
//! Loads `opengl32.dll` at run time, creates a never-shown window and WGL context (upgrading via
//! `wglCreateContextAttribsARB` when offered), reads `GL_VERSION` and `GL_RENDERER`, and frees
//! everything before returning.

use super::windows::{Library, wide};
use super::wire::{classify, parse_gl_version};
use crate::performance::model::Support;
use std::ffi::{CStr, c_char, c_void};
use std::ptr::{null, null_mut};
use windows_sys::Win32::Foundation::{HINSTANCE, HWND};
use windows_sys::Win32::Graphics::Gdi::{GetDC, HDC, ReleaseDC};
use windows_sys::Win32::Graphics::OpenGL::{
    ChoosePixelFormat, GL_RENDERER, GL_VERSION, HGLRC, PFD_DOUBLEBUFFER, PFD_DRAW_TO_WINDOW, PFD_MAIN_PLANE,
    PFD_SUPPORT_OPENGL, PFD_TYPE_RGBA, PIXELFORMATDESCRIPTOR, SetPixelFormat,
};
use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;
use windows_sys::Win32::UI::WindowsAndMessaging::{
    CS_OWNDC, CreateWindowExW, DefWindowProcW, DestroyWindow, RegisterClassW, UnregisterClassW, WNDCLASSW,
    WS_OVERLAPPEDWINDOW,
};

const WGL_CONTEXT_MAJOR_VERSION_ARB: i32 = 0x2091;
const WGL_CONTEXT_MINOR_VERSION_ARB: i32 = 0x2092;
const WGL_CONTEXT_PROFILE_MASK_ARB: i32 = 0x9126;
const WGL_CONTEXT_CORE_PROFILE_BIT_ARB: i32 = 0x0000_0001;
const HIDDEN_WINDOW_SIDE: i32 = 16;

type PfnWglCreateContext = unsafe extern "system" fn(HDC) -> HGLRC;
type PfnWglMakeCurrent = unsafe extern "system" fn(HDC, HGLRC) -> i32;
type PfnWglDeleteContext = unsafe extern "system" fn(HGLRC) -> i32;
type PfnWglGetProcAddress = unsafe extern "system" fn(*const u8) -> *const c_void;
type PfnWglCreateContextAttribsArb = unsafe extern "system" fn(HDC, HGLRC, *const i32) -> HGLRC;
type PfnGlGetString = unsafe extern "system" fn(u32) -> *const u8;

struct WindowClassGuard {
    name: Vec<u16>,
    instance: HINSTANCE,
}

impl Drop for WindowClassGuard {
    fn drop(&mut self) {
        // SAFETY: Registered class name is NUL-terminated and unregistered after the window is destroyed.
        unsafe { UnregisterClassW(self.name.as_ptr(), self.instance) };
    }
}

struct WindowGuard(HWND);

impl Drop for WindowGuard {
    fn drop(&mut self) {
        // SAFETY: Owned window created in `probe_opengl`, destroyed after its DC and WGL context drop.
        unsafe { DestroyWindow(self.0) };
    }
}

struct DcGuard {
    hwnd: HWND,
    hdc: HDC,
}

impl Drop for DcGuard {
    fn drop(&mut self) {
        // SAFETY: Owned DC retrieved with `GetDC(self.hwnd)`, released before `DestroyWindow`.
        unsafe { ReleaseDC(self.hwnd, self.hdc) };
    }
}

struct WglContextGuard {
    handle: HGLRC,
    delete: PfnWglDeleteContext,
}

impl Drop for WglContextGuard {
    fn drop(&mut self) {
        // SAFETY: Owned WGL context, deleted once after unbinding via `WglCurrentGuard`.
        unsafe { (self.delete)(self.handle) };
    }
}

struct WglCurrentGuard {
    make_current: PfnWglMakeCurrent,
}

impl Drop for WglCurrentGuard {
    fn drop(&mut self) {
        // SAFETY: Unbinds the current WGL context before deleting any context or releasing the DC.
        unsafe { (self.make_current)(null_mut(), null_mut()) };
    }
}

pub(super) fn probe_opengl() -> Support {
    let opengl = match Library::open("opengl32.dll", "OpenGL (opengl32.dll) is not available") {
        Ok(lib) => lib,
        Err(support) => return support,
    };
    let wgl_create: PfnWglCreateContext = match opengl.symbol(c"wglCreateContext") {
        Ok(f) => f,
        Err(support) => return support,
    };
    let wgl_make_current: PfnWglMakeCurrent = match opengl.symbol(c"wglMakeCurrent") {
        Ok(f) => f,
        Err(support) => return support,
    };
    let wgl_delete: PfnWglDeleteContext = match opengl.symbol(c"wglDeleteContext") {
        Ok(f) => f,
        Err(support) => return support,
    };
    let wgl_get_proc: PfnWglGetProcAddress = match opengl.symbol(c"wglGetProcAddress") {
        Ok(f) => f,
        Err(support) => return support,
    };
    let gl_get_string: PfnGlGetString = match opengl.symbol(c"glGetString") {
        Ok(f) => f,
        Err(support) => return support,
    };

    // SAFETY: Null asks for this executable's own module handle.
    let instance: HINSTANCE = unsafe { GetModuleHandleW(null()) };
    let class_name = wide("KosmodromGlProbe");
    let class = WNDCLASSW {
        style: CS_OWNDC,
        lpfnWndProc: Some(DefWindowProcW),
        hInstance: instance,
        lpszClassName: class_name.as_ptr(),
        ..Default::default()
    };
    // SAFETY: `class` has a valid NUL-terminated name and `DefWindowProcW`.
    if unsafe { RegisterClassW(&class) } == 0 {
        return Support::Failed("RegisterClassW failed for OpenGL probe".to_owned());
    }
    let class_guard = WindowClassGuard { name: class_name, instance };

    let title = wide("Kosmodrom OpenGL Probe");
    // No `WS_VISIBLE` and never `ShowWindow`: the window stays hidden.
    // SAFETY: Registered class name and NUL-terminated title.
    let hwnd = unsafe {
        CreateWindowExW(
            0,
            class_guard.name.as_ptr(),
            title.as_ptr(),
            WS_OVERLAPPEDWINDOW,
            0,
            0,
            HIDDEN_WINDOW_SIDE,
            HIDDEN_WINDOW_SIDE,
            null_mut(),
            null_mut(),
            instance,
            null(),
        )
    };
    if hwnd.is_null() {
        return Support::Failed("CreateWindowExW failed for OpenGL probe".to_owned());
    }
    let window = WindowGuard(hwnd);

    // SAFETY: Valid hidden window handle.
    let hdc = unsafe { GetDC(window.0) };
    if hdc.is_null() {
        return Support::Failed("GetDC failed for OpenGL probe".to_owned());
    }
    let dc = DcGuard { hwnd: window.0, hdc };

    let mut pfd = PIXELFORMATDESCRIPTOR {
        nSize: size_of::<PIXELFORMATDESCRIPTOR>() as u16,
        nVersion: 1,
        dwFlags: PFD_DRAW_TO_WINDOW | PFD_SUPPORT_OPENGL | PFD_DOUBLEBUFFER,
        iPixelType: PFD_TYPE_RGBA,
        cColorBits: 32,
        iLayerType: PFD_MAIN_PLANE as u8,
        ..Default::default()
    };
    // SAFETY: Valid window DC and properly sized `PIXELFORMATDESCRIPTOR`.
    let mut format = unsafe { ChoosePixelFormat(dc.hdc, &pfd) };
    if format == 0 {
        pfd.dwFlags = PFD_DRAW_TO_WINDOW | PFD_SUPPORT_OPENGL;
        // SAFETY: Retry without double-buffering on minimal pixel formats.
        format = unsafe { ChoosePixelFormat(dc.hdc, &pfd) };
    }
    if format == 0 {
        return Support::Failed("ChoosePixelFormat failed for OpenGL probe".to_owned());
    }
    // SAFETY: `format` was returned by `ChoosePixelFormat` for `dc.hdc`.
    if unsafe { SetPixelFormat(dc.hdc, format, &pfd) } == 0 {
        return Support::Failed("SetPixelFormat failed for OpenGL probe".to_owned());
    }

    // SAFETY: `dc.hdc` has an OpenGL pixel format set.
    let raw_base = unsafe { wgl_create(dc.hdc) };
    if raw_base.is_null() {
        return Support::Failed("wglCreateContext failed".to_owned());
    }
    let base_ctx = WglContextGuard { handle: raw_base, delete: wgl_delete };
    // Declared before `current` so `current` always unbinds before either context is deleted.
    let mut core_ctx: Option<WglContextGuard> = None;

    // SAFETY: Valid DC and WGL context.
    if unsafe { wgl_make_current(dc.hdc, base_ctx.handle) } == 0 {
        return Support::Failed("wglMakeCurrent failed".to_owned());
    }
    let current = WglCurrentGuard { make_current: wgl_make_current };

    // Upgrade to a modern core context when the ICD offers `wglCreateContextAttribsARB`.
    // SAFETY: A WGL context is current and the symbol name is NUL-terminated ASCII.
    let attribs_ptr = unsafe { wgl_get_proc(c"wglCreateContextAttribsARB".as_ptr().cast::<u8>()) };
    let addr = attribs_ptr as usize;
    // WGL uses 0, 1, 2, 3 and -1 as error sentinels.
    if addr > 3 && addr != usize::MAX {
        // SAFETY: Valid non-sentinel pointer returned for `wglCreateContextAttribsARB`.
        let create_attribs: PfnWglCreateContextAttribsArb = unsafe { std::mem::transmute(attribs_ptr) };
        const CORE_4_6: [i32; 7] = [
            WGL_CONTEXT_MAJOR_VERSION_ARB,
            4,
            WGL_CONTEXT_MINOR_VERSION_ARB,
            6,
            WGL_CONTEXT_PROFILE_MASK_ARB,
            WGL_CONTEXT_CORE_PROFILE_BIT_ARB,
            0,
        ];
        const CORE_3_2: [i32; 7] = [
            WGL_CONTEXT_MAJOR_VERSION_ARB,
            3,
            WGL_CONTEXT_MINOR_VERSION_ARB,
            2,
            WGL_CONTEXT_PROFILE_MASK_ARB,
            WGL_CONTEXT_CORE_PROFILE_BIT_ARB,
            0,
        ];
        for attribs in [&CORE_4_6[..], &CORE_3_2[..]] {
            // SAFETY: Valid DC and 0-terminated WGL attribute list.
            let raw_core = unsafe { create_attribs(dc.hdc, null_mut(), attribs.as_ptr()) };
            if !raw_core.is_null() {
                let guard = WglContextGuard { handle: raw_core, delete: wgl_delete };
                // SAFETY: Valid DC and newly created core WGL context.
                if unsafe { wgl_make_current(dc.hdc, guard.handle) } != 0 {
                    core_ctx = Some(guard);
                    break;
                }
                // Re-bind the base context before trying anything else.
                // SAFETY: `base_ctx` is still alive and valid for `dc.hdc`.
                let _ = unsafe { wgl_make_current(dc.hdc, base_ctx.handle) };
            }
        }
    }

    let query = |name: u32| -> Option<String> {
        // SAFETY: A WGL OpenGL context is current on this thread.
        let ptr = unsafe { gl_get_string(name) };
        if ptr.is_null() {
            return None;
        }
        // SAFETY: OpenGL returns a static NUL-terminated string while the context is current.
        Some(unsafe { CStr::from_ptr(ptr.cast::<c_char>()) }.to_string_lossy().into_owned())
    };
    let raw_version = query(GL_VERSION);
    let raw_renderer = query(GL_RENDERER);

    drop(current);
    drop(core_ctx);
    drop(base_ctx);
    drop(dc);
    drop(window);
    drop(class_guard);
    drop(opengl);

    let Some(version) = raw_version.as_deref().and_then(parse_gl_version) else {
        return Support::Failed("OpenGL driver returned no usable GL_VERSION".to_owned());
    };
    let Some(renderer) = raw_renderer else {
        return Support::Failed("OpenGL driver returned no GL_RENDERER".to_owned());
    };
    classify(version, renderer, false)
}
