//! Linux OpenGL support probe via `libEGL.so.1` loaded at run time.
//! Creates a desktop OpenGL context (4.6 core first, then letting the driver pick the highest),
//! surfaceless where offered and else a 16x16 pbuffer, reads `GL_VERSION` and `GL_RENDERER`,
//! and frees everything without showing any window.

use super::wire::{classify, parse_gl_version};
use crate::performance::model::Support;
use std::ffi::{CStr, c_char, c_void};
use std::ptr::null;
use std::ptr::null_mut;

type EglDisplay = *mut c_void;
type EglConfig = *mut c_void;
type EglSurface = *mut c_void;
type EglContext = *mut c_void;

const EGL_FALSE: u32 = 0;
const EGL_NONE: i32 = 0x3038;
const EGL_EXTENSIONS: i32 = 0x3055;
const EGL_OPENGL_API: u32 = 0x30A2;
const EGL_RENDERABLE_TYPE: i32 = 0x3040;
const EGL_OPENGL_BIT: i32 = 0x0008;
const EGL_SURFACE_TYPE: i32 = 0x3033;
const EGL_PBUFFER_BIT: i32 = 0x0001;
const EGL_RED_SIZE: i32 = 0x3024;
const EGL_GREEN_SIZE: i32 = 0x3023;
const EGL_BLUE_SIZE: i32 = 0x3022;
const EGL_WIDTH: i32 = 0x3057;
const EGL_HEIGHT: i32 = 0x3056;
const EGL_CONTEXT_MAJOR_VERSION: i32 = 0x3098;
const EGL_CONTEXT_MINOR_VERSION: i32 = 0x309A;
const EGL_CONTEXT_OPENGL_PROFILE_MASK: i32 = 0x30FD;
const EGL_CONTEXT_OPENGL_CORE_PROFILE_BIT: i32 = 0x0000_0001;
const EGL_PLATFORM_SURFACELESS_MESA: u32 = 0x31DD;

const PBUFFER_SIDE: i32 = 16;

const GL_RENDERER: u32 = 0x1F01;
const GL_VERSION: u32 = 0x1F02;

type PfnEglGetDisplay = unsafe extern "C" fn(*mut c_void) -> EglDisplay;
type PfnEglGetPlatformDisplay = unsafe extern "C" fn(u32, *mut c_void, *const isize) -> EglDisplay;
type PfnEglGetPlatformDisplayExt = unsafe extern "C" fn(u32, *mut c_void, *const i32) -> EglDisplay;
type PfnEglGetProcAddress = unsafe extern "C" fn(*const c_char) -> *const c_void;
type PfnEglInitialize = unsafe extern "C" fn(EglDisplay, *mut i32, *mut i32) -> u32;
type PfnEglTerminate = unsafe extern "C" fn(EglDisplay) -> u32;
type PfnEglQueryString = unsafe extern "C" fn(EglDisplay, i32) -> *const c_char;
type PfnEglBindApi = unsafe extern "C" fn(u32) -> u32;
type PfnEglChooseConfig = unsafe extern "C" fn(EglDisplay, *const i32, *mut EglConfig, i32, *mut i32) -> u32;
type PfnEglCreatePbufferSurface = unsafe extern "C" fn(EglDisplay, EglConfig, *const i32) -> EglSurface;
type PfnEglDestroySurface = unsafe extern "C" fn(EglDisplay, EglSurface) -> u32;
type PfnEglCreateContext = unsafe extern "C" fn(EglDisplay, EglConfig, EglContext, *const i32) -> EglContext;
type PfnEglDestroyContext = unsafe extern "C" fn(EglDisplay, EglContext) -> u32;
type PfnEglMakeCurrent = unsafe extern "C" fn(EglDisplay, EglSurface, EglSurface, EglContext) -> u32;
type PfnEglGetError = unsafe extern "C" fn() -> i32;
type PfnGlGetString = unsafe extern "C" fn(u32) -> *const u8;

struct DynLib(*mut c_void);

impl DynLib {
    fn open(name: &CStr) -> Option<Self> {
        // SAFETY: `name` is a NUL-terminated library soname.
        let handle = unsafe { libc::dlopen(name.as_ptr(), libc::RTLD_NOW | libc::RTLD_LOCAL) };
        (!handle.is_null()).then_some(Self(handle))
    }

    fn symbol<T>(&self, name: &CStr) -> Option<T> {
        // SAFETY: `self.0` is an open `dlopen` handle and `name` is NUL-terminated.
        let ptr = unsafe { libc::dlsym(self.0, name.as_ptr()) };
        if ptr.is_null() {
            return None;
        }
        // SAFETY: Callers pass the exact C function pointer type matching `name`.
        Some(unsafe { std::mem::transmute_copy::<*const c_void, T>(&ptr.cast_const()) })
    }
}

impl Drop for DynLib {
    fn drop(&mut self) {
        // SAFETY: Owned handle opened in `open`, closed once after all objects using it drop.
        unsafe { libc::dlclose(self.0) };
    }
}

struct Egl {
    _lib: DynLib,
    get_display: PfnEglGetDisplay,
    get_platform_display: Option<PfnEglGetPlatformDisplay>,
    get_proc_address: PfnEglGetProcAddress,
    initialize: PfnEglInitialize,
    terminate: PfnEglTerminate,
    query_string: PfnEglQueryString,
    bind_api: PfnEglBindApi,
    choose_config: PfnEglChooseConfig,
    create_pbuffer_surface: PfnEglCreatePbufferSurface,
    destroy_surface: PfnEglDestroySurface,
    create_context: PfnEglCreateContext,
    destroy_context: PfnEglDestroyContext,
    make_current: PfnEglMakeCurrent,
    get_error: PfnEglGetError,
}

impl Egl {
    fn load() -> Result<Self, Support> {
        let lib = DynLib::open(c"libEGL.so.1")
            .ok_or_else(|| Support::Missing("EGL library (libEGL.so.1) is not installed".to_owned()))?;
        let sym = |name: &CStr| -> Result<*const c_void, Support> {
            lib.symbol(name)
                .ok_or_else(|| Support::Failed(format!("libEGL.so.1 is missing {}", name.to_string_lossy())))
        };
        // SAFETY: Every loaded symbol matches the Khronos EGL 1.4/1.5 C signature.
        unsafe {
            Ok(Self {
                get_display: std::mem::transmute::<*const c_void, PfnEglGetDisplay>(sym(c"eglGetDisplay")?),
                get_platform_display: lib.symbol(c"eglGetPlatformDisplay"),
                get_proc_address: std::mem::transmute::<*const c_void, PfnEglGetProcAddress>(sym(
                    c"eglGetProcAddress",
                )?),
                initialize: std::mem::transmute::<*const c_void, PfnEglInitialize>(sym(c"eglInitialize")?),
                terminate: std::mem::transmute::<*const c_void, PfnEglTerminate>(sym(c"eglTerminate")?),
                query_string: std::mem::transmute::<*const c_void, PfnEglQueryString>(sym(
                    c"eglQueryString",
                )?),
                bind_api: std::mem::transmute::<*const c_void, PfnEglBindApi>(sym(c"eglBindAPI")?),
                choose_config: std::mem::transmute::<*const c_void, PfnEglChooseConfig>(sym(
                    c"eglChooseConfig",
                )?),
                create_pbuffer_surface: std::mem::transmute::<*const c_void, PfnEglCreatePbufferSurface>(
                    sym(c"eglCreatePbufferSurface")?,
                ),
                destroy_surface: std::mem::transmute::<*const c_void, PfnEglDestroySurface>(sym(
                    c"eglDestroySurface",
                )?),
                create_context: std::mem::transmute::<*const c_void, PfnEglCreateContext>(sym(
                    c"eglCreateContext",
                )?),
                destroy_context: std::mem::transmute::<*const c_void, PfnEglDestroyContext>(sym(
                    c"eglDestroyContext",
                )?),
                make_current: std::mem::transmute::<*const c_void, PfnEglMakeCurrent>(sym(
                    c"eglMakeCurrent",
                )?),
                get_error: std::mem::transmute::<*const c_void, PfnEglGetError>(sym(c"eglGetError")?),
                _lib: lib,
            })
        }
    }

    fn extensions(&self, display: EglDisplay) -> String {
        // SAFETY: `display` is either `EGL_NO_DISPLAY` (client extensions) or an initialized display.
        let ptr = unsafe { (self.query_string)(display, EGL_EXTENSIONS) };
        if ptr.is_null() {
            return String::new();
        }
        // SAFETY: EGL returns a static NUL-terminated ASCII extension string.
        unsafe { CStr::from_ptr(ptr) }.to_string_lossy().into_owned()
    }

    fn surfaceless_display(&self) -> EglDisplay {
        let client_exts = self.extensions(null_mut());
        if !has_extension(&client_exts, "EGL_MESA_platform_surfaceless") {
            return null_mut();
        }
        if let Some(get_platform) = self.get_platform_display {
            // SAFETY: Surfaceless Mesa platform takes a null native display and null attribs.
            return unsafe { get_platform(EGL_PLATFORM_SURFACELESS_MESA, null_mut(), null()) };
        }
        // SAFETY: NUL-terminated EGL extension entry point name.
        let ptr = unsafe { (self.get_proc_address)(c"eglGetPlatformDisplayEXT".as_ptr()) };
        if ptr.is_null() {
            return null_mut();
        }
        // SAFETY: Non-null pointer returned for `eglGetPlatformDisplayEXT`.
        let get_ext: PfnEglGetPlatformDisplayExt = unsafe { std::mem::transmute(ptr) };
        // SAFETY: Surfaceless Mesa platform takes a null native display and null attribs.
        unsafe { get_ext(EGL_PLATFORM_SURFACELESS_MESA, null_mut(), null()) }
    }
}

fn has_extension(extensions: &str, wanted: &str) -> bool {
    extensions.split_ascii_whitespace().any(|ext| ext == wanted)
}

struct DisplayGuard<'a> {
    egl: &'a Egl,
    handle: EglDisplay,
}

impl Drop for DisplayGuard<'_> {
    fn drop(&mut self) {
        // SAFETY: Display initialized by `eglInitialize`, terminated once after contexts and surfaces drop.
        unsafe { (self.egl.terminate)(self.handle) };
    }
}

struct SurfaceGuard<'a> {
    egl: &'a Egl,
    display: EglDisplay,
    handle: EglSurface,
}

impl Drop for SurfaceGuard<'_> {
    fn drop(&mut self) {
        if !self.handle.is_null() {
            // SAFETY: Valid surface on `self.display`, destroyed before `eglTerminate`.
            unsafe { (self.egl.destroy_surface)(self.display, self.handle) };
        }
    }
}

struct ContextGuard<'a> {
    egl: &'a Egl,
    display: EglDisplay,
    handle: EglContext,
}

impl Drop for ContextGuard<'_> {
    fn drop(&mut self) {
        // SAFETY: Valid context on `self.display`, destroyed before `eglTerminate`.
        unsafe { (self.egl.destroy_context)(self.display, self.handle) };
    }
}

struct CurrentGuard<'a> {
    egl: &'a Egl,
    display: EglDisplay,
}

impl Drop for CurrentGuard<'_> {
    fn drop(&mut self) {
        // SAFETY: Releases the current context on `self.display` before destroying context and surface.
        unsafe { (self.egl.make_current)(self.display, null_mut(), null_mut(), null_mut()) };
    }
}

fn choose_config(egl: &Egl, display: EglDisplay, attribs: &[i32]) -> Option<EglConfig> {
    let mut config: EglConfig = null_mut();
    let mut count = 0i32;
    // SAFETY: `attribs` is terminated by `EGL_NONE`; space for one config is provided.
    let ok = unsafe { (egl.choose_config)(display, attribs.as_ptr(), &mut config, 1, &mut count) };
    (ok != EGL_FALSE && count > 0 && !config.is_null()).then_some(config)
}

fn create_desktop_context(egl: &Egl, display: EglDisplay, config: EglConfig) -> EglContext {
    const CORE_4_6: [i32; 7] = [
        EGL_CONTEXT_MAJOR_VERSION,
        4,
        EGL_CONTEXT_MINOR_VERSION,
        6,
        EGL_CONTEXT_OPENGL_PROFILE_MASK,
        EGL_CONTEXT_OPENGL_CORE_PROFILE_BIT,
        EGL_NONE,
    ];
    // Asking for 3.2 core lets Mesa/EGL hand back its highest core version when 4.6 is unavailable.
    const CORE_3_2: [i32; 7] = [
        EGL_CONTEXT_MAJOR_VERSION,
        3,
        EGL_CONTEXT_MINOR_VERSION,
        2,
        EGL_CONTEXT_OPENGL_PROFILE_MASK,
        EGL_CONTEXT_OPENGL_CORE_PROFILE_BIT,
        EGL_NONE,
    ];
    const DEFAULT_CTX: [i32; 1] = [EGL_NONE];

    for attribs in [&CORE_4_6[..], &CORE_3_2[..], &DEFAULT_CTX[..]] {
        // SAFETY: `display` is initialized and `attribs` is terminated by `EGL_NONE`.
        let ctx = unsafe { (egl.create_context)(display, config, null_mut(), attribs.as_ptr()) };
        if !ctx.is_null() {
            return ctx;
        }
    }
    null_mut()
}

fn resolve_gl_get_string(egl: &Egl) -> Option<(PfnGlGetString, Option<DynLib>)> {
    // SAFETY: NUL-terminated GL symbol name.
    let ptr = unsafe { (egl.get_proc_address)(c"glGetString".as_ptr()) };
    if !ptr.is_null() {
        // SAFETY: `glGetString` matches `PfnGlGetString`.
        return Some((unsafe { std::mem::transmute::<*const c_void, PfnGlGetString>(ptr) }, None));
    }
    for lib_name in [c"libOpenGL.so.0", c"libGL.so.1"] {
        if let Some(lib) = DynLib::open(lib_name)
            && let Some(func) = lib.symbol::<PfnGlGetString>(c"glGetString")
        {
            return Some((func, Some(lib)));
        }
    }
    None
}

fn probe_on_display(egl: &Egl, raw_display: EglDisplay) -> Result<Support, Support> {
    if raw_display.is_null() {
        return Err(Support::Missing("no EGL display is available".to_owned()));
    }
    let (mut major, mut minor) = (0i32, 0i32);
    // SAFETY: Valid EGL display handle and two output integers.
    if unsafe { (egl.initialize)(raw_display, &mut major, &mut minor) } == EGL_FALSE {
        // SAFETY: Plain EGL error query.
        let err = unsafe { (egl.get_error)() };
        return Err(Support::Failed(format!("eglInitialize failed (0x{err:x})")));
    }
    let display = DisplayGuard { egl, handle: raw_display };

    // SAFETY: `EGL_OPENGL_API` is a valid EGL API constant.
    if unsafe { (egl.bind_api)(EGL_OPENGL_API) } == EGL_FALSE {
        return Err(Support::Missing("EGL does not offer desktop OpenGL".to_owned()));
    }

    let exts = egl.extensions(display.handle);
    let surfaceless = has_extension(&exts, "EGL_KHR_surfaceless_context");
    let no_config = has_extension(&exts, "EGL_KHR_no_config_context");

    let (config, surface) = if surfaceless {
        const CONFIG_ANY: [i32; 3] = [EGL_RENDERABLE_TYPE, EGL_OPENGL_BIT, EGL_NONE];
        let config = match choose_config(egl, display.handle, &CONFIG_ANY) {
            Some(config) => config,
            None if no_config => null_mut(),
            None => return Err(Support::Missing("no desktop OpenGL EGL config was found".to_owned())),
        };
        (config, SurfaceGuard { egl, display: display.handle, handle: null_mut() })
    } else {
        const PBUFFER_RGB8: [i32; 11] = [
            EGL_SURFACE_TYPE,
            EGL_PBUFFER_BIT,
            EGL_RENDERABLE_TYPE,
            EGL_OPENGL_BIT,
            EGL_RED_SIZE,
            8,
            EGL_GREEN_SIZE,
            8,
            EGL_BLUE_SIZE,
            8,
            EGL_NONE,
        ];
        const PBUFFER_MIN: [i32; 5] =
            [EGL_SURFACE_TYPE, EGL_PBUFFER_BIT, EGL_RENDERABLE_TYPE, EGL_OPENGL_BIT, EGL_NONE];
        let config = choose_config(egl, display.handle, &PBUFFER_RGB8)
            .or_else(|| choose_config(egl, display.handle, &PBUFFER_MIN))
            .ok_or_else(|| Support::Missing("no desktop OpenGL pbuffer EGL config was found".to_owned()))?;
        const PBUFFER_SIZE: [i32; 5] = [EGL_WIDTH, PBUFFER_SIDE, EGL_HEIGHT, PBUFFER_SIDE, EGL_NONE];
        // SAFETY: Valid initialized display, chosen config, and `EGL_NONE`-terminated attributes.
        let handle = unsafe { (egl.create_pbuffer_surface)(display.handle, config, PBUFFER_SIZE.as_ptr()) };
        if handle.is_null() {
            // SAFETY: Plain EGL error query.
            let err = unsafe { (egl.get_error)() };
            return Err(Support::Failed(format!("eglCreatePbufferSurface failed (0x{err:x})")));
        }
        (config, SurfaceGuard { egl, display: display.handle, handle })
    };

    let raw_ctx = create_desktop_context(egl, display.handle, config);
    if raw_ctx.is_null() {
        // SAFETY: Plain EGL error query.
        let err = unsafe { (egl.get_error)() };
        return Err(Support::Failed(format!("eglCreateContext failed (0x{err:x})")));
    }
    let ctx = ContextGuard { egl, display: display.handle, handle: raw_ctx };

    // SAFETY: Valid display, matching surface (or null for surfaceless) and desktop GL context.
    if unsafe { (egl.make_current)(display.handle, surface.handle, surface.handle, ctx.handle) } == EGL_FALSE
    {
        // SAFETY: Plain EGL error query.
        let err = unsafe { (egl.get_error)() };
        return Err(Support::Failed(format!("eglMakeCurrent failed (0x{err:x})")));
    }
    let current = CurrentGuard { egl, display: display.handle };

    let Some((gl_get_string, gl_lib)) = resolve_gl_get_string(egl) else {
        return Err(Support::Failed("could not locate glGetString".to_owned()));
    };

    let query = |name: u32| -> Option<String> {
        // SAFETY: A desktop OpenGL context is current on this thread.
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
    drop(ctx);
    drop(surface);
    drop(display);
    drop(gl_lib);

    let Some(version) = raw_version.as_deref().and_then(parse_gl_version) else {
        return Err(Support::Failed("OpenGL driver returned no usable GL_VERSION".to_owned()));
    };
    let Some(renderer) = raw_renderer else {
        return Err(Support::Failed("OpenGL driver returned no GL_RENDERER".to_owned()));
    };
    Ok(classify(version, renderer, false))
}

pub(super) fn probe_opengl() -> Support {
    let egl = match Egl::load() {
        Ok(egl) => egl,
        Err(support) => return support,
    };

    // Try the session's default display first so we test the same path desktop OpenGL apps use.
    // SAFETY: `EGL_DEFAULT_DISPLAY` (null) is valid per EGL specification.
    let default_display = unsafe { (egl.get_display)(null_mut()) };
    let first_err = match probe_on_display(&egl, default_display) {
        Ok(support) => return support,
        Err(err) => err,
    };

    // Fall back to Mesa's surfaceless platform when no desktop display or pbuffer config is available.
    let surfaceless = egl.surfaceless_display();
    if !surfaceless.is_null()
        && let Ok(support) = probe_on_display(&egl, surfaceless)
    {
        return support;
    }
    first_err
}
