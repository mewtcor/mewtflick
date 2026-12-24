// In-process mpv (libmpv) drawn into the egui GL surface, so the player UI can float over the video like Stremio's.
// libmpv-2.dll is loaded at run time (next to the exe, else from the Stremio install), so there is no link-time dependency.
use libloading::Library;
use std::ffi::{c_char, c_int, c_void, CStr, CString};
use std::ptr::null_mut;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Mutex, OnceLock};

type Handle = *mut c_void;
#[repr(C)] struct Param { kind: c_int, data: *mut c_void }
#[repr(C)] struct GlInit { get_proc_address: extern "C" fn(*mut c_void, *const c_char) -> *mut c_void, ctx: *mut c_void }
#[repr(C)] struct Fbo { fbo: c_int, w: c_int, h: c_int, internal_format: c_int }

struct Api {
    _lib: Library,
    create: unsafe extern "C" fn() -> Handle,
    init: unsafe extern "C" fn(Handle) -> c_int,
    destroy: unsafe extern "C" fn(Handle),
    set_option: unsafe extern "C" fn(Handle, *const c_char, *const c_char) -> c_int,
    set_prop: unsafe extern "C" fn(Handle, *const c_char, *const c_char) -> c_int,
    get_prop: unsafe extern "C" fn(Handle, *const c_char) -> *mut c_char,
    command: unsafe extern "C" fn(Handle, *const *const c_char) -> c_int,
    free: unsafe extern "C" fn(*mut c_void),
    rc_create: unsafe extern "C" fn(*mut *mut c_void, Handle, *mut Param) -> c_int,
    rc_render: unsafe extern "C" fn(*mut c_void, *mut Param) -> c_int,
    rc_free: unsafe extern "C" fn(*mut c_void),
}

fn load() -> Result<Api, String> {
    let exe_dll = std::env::current_exe().ok().and_then(|p| p.parent().map(|d| d.join("libmpv-2.dll").to_string_lossy().into_owned())).unwrap_or_default();
    let stremio = std::env::var("LOCALAPPDATA").map(|d| format!("{d}/Programs/Stremio/libmpv-2.dll")).unwrap_or_default();
    let lib = [exe_dll.as_str(), "libmpv-2.dll", stremio.as_str()].iter().filter(|p| !p.is_empty()).find_map(|p| unsafe { Library::new(p).ok() }).ok_or("libmpv-2.dll not found (put it next to mewtflick.exe)")?;
    unsafe {
        macro_rules! f { ($n:literal) => { *lib.get($n).map_err(|e| e.to_string())? }; }
        Ok(Api {
            create: f!(b"mpv_create\0"), init: f!(b"mpv_initialize\0"), destroy: f!(b"mpv_terminate_destroy\0"),
            set_option: f!(b"mpv_set_option_string\0"), set_prop: f!(b"mpv_set_property_string\0"), get_prop: f!(b"mpv_get_property_string\0"),
            command: f!(b"mpv_command\0"), free: f!(b"mpv_free\0"),
            rc_create: f!(b"mpv_render_context_create\0"), rc_render: f!(b"mpv_render_context_render\0"), rc_free: f!(b"mpv_render_context_free\0"),
            _lib: lib,
        })
    }
}
fn api() -> Result<&'static Api, String> {
    static API: OnceLock<Result<Api, String>> = OnceLock::new();
    API.get_or_init(load).as_ref().map_err(|e| e.clone())
}

// OpenGL function lookup for mpv: wgl for extensions, opengl32.dll for the GL 1.1 core
extern "C" fn gl_proc(_: *mut c_void, name: *const c_char) -> *mut c_void {
    use windows_sys::Win32::{Graphics::OpenGL::wglGetProcAddress, System::LibraryLoader::{GetProcAddress, LoadLibraryA}};
    unsafe {
        let v = wglGetProcAddress(name as _).map_or(0, |f| f as usize);
        if v > 3 && v != usize::MAX { return v as *mut c_void }
        let m = LoadLibraryA(b"opengl32.dll\0".as_ptr());
        GetProcAddress(m, name as _).map_or(null_mut(), |f| f as *mut c_void)
    }
}

pub struct Mpv {
    a: &'static Api,
    h: Handle,
    rc: Mutex<*mut c_void>,
    stop: AtomicBool,   // asks the GL callback to free the render context
    freed: AtomicBool,  // render context gone; safe to drop
    load: Mutex<Option<(String, Vec<String>)>>, // loadfile waits for the render context: vo=libmpv fails without one
}
unsafe impl Send for Mpv {}
unsafe impl Sync for Mpv {}

fn c(s: &str) -> CString { CString::new(s.replace('\0', "")).unwrap() }

impl Mpv {
    /// `lang`: the subtitle language to start with (a code from subs.rs), "off" for none.
    pub fn new(url: &str, start: Option<u64>, subs: &[String], headers: &[String], title: &str, lang: &str) -> Result<Mpv, String> {
        let a = api()?;
        let h = unsafe { (a.create)() };
        if h.is_null() { return Err("mpv_create failed".into()) }
        let m = Mpv { a, h, rc: Mutex::new(null_mut()), stop: AtomicBool::new(false), freed: AtomicBool::new(false), load: Mutex::new(Some((url.to_string(), subs.to_vec()))) };
        for (k, v) in [("vo", "libmpv"), ("hwdec", "no"), ("gpu-hwdec-interop", "no"), ("alang", "eng,en"), ("keep-open", "yes"), ("force-media-title", title), ("terminal", "no")] { m.opt(k, v) }
        if lang == "off" { m.opt("sid", "no") } else { m.opt("slang", &crate::subs::spellings(lang)) }
        if std::env::var_os("MEWTFLICK_TRACE").is_some() { m.opt("log-file", "mpv.log"); m.opt("msg-level", "cplayer=v,ffmpeg=v,stream=v,demux=v") } // timing of a slow start
        if let Some(t) = start { m.opt("start", &t.to_string()) }
        // set_option has no "-append" form (it was rejected with -5, so no header ever reached the server) and the list option splits on commas (User-Agent has one),
        // so the two headers streams need go through their own string options. ponytail: any other header is dropped, add a list-safe path if an addon needs one.
        for hd in headers {
            match hd.split_once(':').map(|(k, v)| (k.trim().to_ascii_lowercase(), v.trim())) {
                Some((k, v)) if k == "referer" => m.opt("referrer", v),
                Some((k, v)) if k == "user-agent" => m.opt("user-agent", v),
                _ => {}
            }
        }
        if unsafe { (a.init)(h) } < 0 { return Err("mpv_initialize failed".into()) }
        Ok(m)
    }
    fn opt(&self, k: &str, v: &str) { let rc = unsafe { (self.a.set_option)(self.h, c(k).as_ptr(), c(v).as_ptr()) }; if rc < 0 { crate::core::trace(&format!("mpv option {k} rejected ({rc})")) } }
    pub fn set(&self, k: &str, v: &str) { unsafe { (self.a.set_prop)(self.h, c(k).as_ptr(), c(v).as_ptr()); } }
    pub fn cmd(&self, args: &[&str]) {
        let owned: Vec<CString> = args.iter().map(|s| c(s)).collect();
        let mut p: Vec<*const c_char> = owned.iter().map(|s| s.as_ptr()).collect();
        p.push(std::ptr::null());
        unsafe { (self.a.command)(self.h, p.as_ptr()); }
    }
    pub fn get(&self, k: &str) -> Option<String> {
        unsafe {
            let p = (self.a.get_prop)(self.h, c(k).as_ptr());
            if p.is_null() { return None }
            let s = CStr::from_ptr(p).to_string_lossy().into_owned();
            (self.a.free)(p as *mut c_void);
            Some(s)
        }
    }
    pub fn num(&self, k: &str) -> Option<f64> { self.get(k)?.parse().ok() }
    pub fn flag(&self, k: &str) -> bool { self.get(k).is_some_and(|v| v == "yes") }

    // call from the GL paint callback with the window size in pixels
    pub fn render(&self, w: i32, h: i32) {
        let mut rc = self.rc.lock().unwrap();
        if self.stop.load(Ordering::Relaxed) {
            if !rc.is_null() { unsafe { (self.a.rc_free)(*rc) }; *rc = null_mut(); }
            self.freed.store(true, Ordering::Relaxed);
            return;
        }
        unsafe {
            if rc.is_null() {
                let mut init = GlInit { get_proc_address: gl_proc, ctx: null_mut() };
                let kind = c("opengl");
                let mut p = [Param { kind: 1, data: kind.as_ptr() as *mut c_void }, Param { kind: 2, data: &mut init as *mut _ as *mut c_void }, Param { kind: 0, data: null_mut() }];
                let mut ctx = null_mut();
                let r = (self.a.rc_create)(&mut ctx, self.h, p.as_mut_ptr());
                if r < 0 { return }
                *rc = ctx;
                if let Some((url, subs)) = self.load.lock().unwrap().take() {
                    self.cmd(&["loadfile", &url]);
                    for s in &subs { self.cmd(&["sub-add", s, "auto", "OpenSubtitles", "eng"]) } // the app only passes English subtitles
                }
            }
            let mut fbo = Fbo { fbo: 0, w, h, internal_format: 0 };
            let mut flip: c_int = 1;
            let mut p = [Param { kind: 3, data: &mut fbo as *mut _ as *mut c_void }, Param { kind: 4, data: &mut flip as *mut _ as *mut c_void }, Param { kind: 0, data: null_mut() }];
            (self.a.rc_render)(*rc, p.as_mut_ptr());
        }
    }
    pub fn request_stop(&self) { self.stop.store(true, Ordering::Relaxed) }
    pub fn freed(&self) -> bool { self.freed.load(Ordering::Relaxed) || self.rc.lock().unwrap().is_null() && self.stop.load(Ordering::Relaxed) }
}
impl Drop for Mpv {
    fn drop(&mut self) { unsafe { (self.a.destroy)(self.h) } } // the render context must already be freed (request_stop + a paint)
}

pub fn available() -> bool { api().is_ok() }
