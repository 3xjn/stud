#![allow(non_snake_case, clippy::missing_safety_doc)]

use std::collections::HashMap;
use std::ffi::{c_void, CString, OsStr};
use std::os::windows::ffi::OsStrExt;
use std::path::PathBuf;
use std::ptr;
use std::sync::{Mutex, OnceLock};

#[link_section = ".qtmetad"]
#[used]
pub static QT_METADATA: [u8; 127] = [
    0x51, 0x54, 0x4D, 0x45, 0x54, 0x41, 0x44, 0x41, 0x54, 0x41, 0x20, 0x21, 0x00, 0x05, 0x0F, 0x00,
    0xBF, 0x02, 0x78, 0x3E, 0x6F, 0x72, 0x67, 0x2E, 0x71, 0x74, 0x2D, 0x70, 0x72, 0x6F, 0x6A, 0x65,
    0x63, 0x74, 0x2E, 0x51, 0x74, 0x2E, 0x51, 0x50, 0x41, 0x2E, 0x51, 0x50, 0x6C, 0x61, 0x74, 0x66,
    0x6F, 0x72, 0x6D, 0x49, 0x6E, 0x74, 0x65, 0x67, 0x72, 0x61, 0x74, 0x69, 0x6F, 0x6E, 0x46, 0x61,
    0x63, 0x74, 0x6F, 0x72, 0x79, 0x49, 0x6E, 0x74, 0x65, 0x72, 0x66, 0x61, 0x63, 0x65, 0x2E, 0x35,
    0x2E, 0x33, 0x03, 0x78, 0x19, 0x51, 0x57, 0x69, 0x6E, 0x64, 0x6F, 0x77, 0x73, 0x49, 0x6E, 0x74,
    0x65, 0x67, 0x72, 0x61, 0x74, 0x69, 0x6F, 0x6E, 0x50, 0x6C, 0x75, 0x67, 0x69, 0x6E, 0x04, 0xA1,
    0x64, 0x4B, 0x65, 0x79, 0x73, 0x81, 0x67, 0x77, 0x69, 0x6E, 0x64, 0x6F, 0x77, 0x73, 0xFF,
];

#[repr(C)]
#[derive(Clone, Copy, Debug, Default)]
struct QRect {
    x1: i32,
    y1: i32,
    x2: i32,
    y2: i32,
}

#[repr(C)]
struct QRegionStorage {
    data: [usize; 4],
}

#[link(name = "kernel32")]
extern "system" {
    fn LoadLibraryW(lp_lib_file_name: *const u16) -> *mut c_void;
    fn GetModuleHandleW(lp_module_name: *const u16) -> *mut c_void;
    fn GetProcAddress(h_module: *mut c_void, lp_proc_name: *const u8) -> *mut c_void;
    fn GetModuleFileNameW(h_module: *mut c_void, lp_filename: *mut u16, n_size: u32) -> u32;
    fn GetCurrentProcessId() -> u32;
}

#[link(name = "user32")]
extern "system" {
    fn ShowWindow(hwnd: usize, n_cmd_show: i32) -> i32;
    fn SetWindowPos(
        hwnd: usize,
        hwnd_insert_after: usize,
        x: i32,
        y: i32,
        cx: i32,
        cy: i32,
        u_flags: u32,
    ) -> i32;
    fn GetWindowLongPtrW(hwnd: usize, n_index: i32) -> isize;
    fn SetWindowLongPtrW(hwnd: usize, n_index: i32, dw_new_long: isize) -> isize;
    fn SetLayeredWindowAttributes(hwnd: usize, cr_key: u32, b_alpha: u8, dw_flags: u32) -> i32;
    fn EnumWindows(lp_enum_func: unsafe extern "system" fn(usize, isize) -> i32, l_param: isize) -> i32;
    fn GetWindowThreadProcessId(hwnd: usize, lpdw_process_id: *mut u32) -> u32;
}

const GWL_STYLE: i32 = -16;
const GWL_EXSTYLE: i32 = -20;
const WS_CHILD: isize = 0x4000_0000;
const WS_VISIBLE: isize = 0x1000_0000;
const WS_EX_TRANSPARENT: isize = 0x0000_0020;
const WS_EX_TOOLWINDOW: isize = 0x0000_0080;
const WS_EX_APPWINDOW: isize = 0x0004_0000;
const WS_EX_LAYERED: isize = 0x0008_0000;
const WS_EX_NOACTIVATE: isize = 0x0800_0000;
const LWA_ALPHA: u32 = 0x0000_0002;

const HWND_BOTTOM: usize = 1;
const SW_HIDE: i32 = 0;
const SWP_NOZORDER: u32 = 0x0004;
const SWP_NOACTIVATE: u32 = 0x0010;
const SWP_HIDEWINDOW: u32 = 0x0080;
const SWP_NOSENDCHANGING: u32 = 0x0400;

type FnQtPluginInstance = unsafe extern "C" fn() -> *mut c_void;
type FnPluginCreate = unsafe extern "C" fn(*mut c_void, *const c_void, *const c_void) -> *mut c_void;
type FnCreatePlatformWindow = unsafe extern "C" fn(*mut c_void, *mut c_void) -> *mut c_void;

type FnWinDtor = unsafe extern "C" fn(*mut c_void, u32) -> *mut c_void;
type FnWinGeometry = unsafe extern "C" fn(*const c_void, *mut QRect) -> *mut QRect;
type FnWinSetGeometry = unsafe extern "C" fn(*mut c_void, *const QRect);
type FnWinSetVisible = unsafe extern "C" fn(*mut c_void, bool);
type FnWinSetWindowState = unsafe extern "C" fn(*mut c_void, u32);
type FnWinSetWindowFlags = unsafe extern "C" fn(*mut c_void, u32);
type FnWinId = unsafe extern "C" fn(*const c_void) -> usize;
type FnWinIsExposed = unsafe extern "C" fn(*const c_void) -> bool;

type FnQPlatformWindowWindow = unsafe extern "C" fn(*const c_void) -> *mut c_void;
type FnQPlatformWindowParent = unsafe extern "C" fn(*const c_void) -> *const c_void;
type FnQRegionRect = unsafe extern "C" fn(*mut QRegionStorage, i32, i32, i32, i32, i32) -> *mut QRegionStorage;
type FnQRegionEmpty = unsafe extern "C" fn(*mut QRegionStorage) -> *mut QRegionStorage;
type FnQRegionDtor = unsafe extern "C" fn(*mut QRegionStorage);
type FnHandleExpose = unsafe extern "C" fn(*mut c_void, *const QRegionStorage);
type FnHandleGeometry = unsafe extern "C" fn(*mut c_void, *const QRect);

struct QtGuiSyms {
    window: FnQPlatformWindowWindow,
    parent: FnQPlatformWindowParent,
    region_rect: FnQRegionRect,
    region_empty: FnQRegionEmpty,
    region_dtor: FnQRegionDtor,
    handle_expose: FnHandleExpose,
    handle_geometry: FnHandleGeometry,
}

#[derive(Clone, Copy)]
struct OrigWindowVtable {
    dtor: FnWinDtor,
    set_geometry: FnWinSetGeometry,
    geometry: FnWinGeometry,
    set_visible: FnWinSetVisible,
    set_window_flags: FnWinSetWindowFlags,
    set_window_state: FnWinSetWindowState,
    win_id: FnWinId,
    is_exposed: FnWinIsExposed,
    new_vt_ptr: *const usize,
}

unsafe impl Send for OrigWindowVtable {}
unsafe impl Sync for OrigWindowVtable {}

static ORIG_PLUGIN_CREATE: OnceLock<FnPluginCreate> = OnceLock::new();
static ORIG_CREATE_PLATFORM_WINDOW: OnceLock<FnCreatePlatformWindow> = OnceLock::new();
static QT_GUI_SYMS: OnceLock<QtGuiSyms> = OnceLock::new();
static WIN_VTABLES: OnceLock<Mutex<HashMap<usize, OrigWindowVtable>>> = OnceLock::new();
static ORIG_VT_BY_NEW_VT: OnceLock<Mutex<HashMap<usize, OrigWindowVtable>>> = OnceLock::new();
static EXPOSED_STATE: OnceLock<Mutex<HashMap<usize, bool>>> = OnceLock::new();
static NO_GRAPHICS: OnceLock<bool> = OnceLock::new();

fn is_no_graphics() -> bool {
    *NO_GRAPHICS.get_or_init(|| {
        std::env::var("STUD_HEADLESS_NO_GRAPHICS")
            .map(|v| matches!(v.trim(), "1" | "true" | "TRUE" | "yes"))
            .unwrap_or(false)
    })
}

fn to_wide(s: &OsStr) -> Vec<u16> {
    s.encode_wide().chain(std::iter::once(0)).collect()
}

fn headless_size() -> (i32, i32) {
    if let Ok(val) = std::env::var("STUD_HEADLESS_SIZE") {
        if let Some((w, h)) = val.split_once('x').or_else(|| val.split_once('X')) {
            if let (Ok(pw), Ok(ph)) = (w.trim().parse::<i32>(), h.trim().parse::<i32>()) {
                if pw >= 64 && ph >= 64 {
                    return (pw, ph);
                }
            }
        }
    }
    (1280, 720)
}

unsafe fn get_proc(module: *mut c_void, name: &str) -> *mut c_void {
    let c = CString::new(name).unwrap();
    let p = GetProcAddress(module, c.as_ptr().cast::<u8>());
    assert!(!p.is_null(), "missing Qt export: {name}");
    p
}

unsafe fn qt_gui() -> &'static QtGuiSyms {
    QT_GUI_SYMS.get_or_init(|| {
        let wname = to_wide(OsStr::new("Qt5Gui.dll"));
        let h = GetModuleHandleW(wname.as_ptr());
        assert!(!h.is_null(), "Qt5Gui.dll not loaded");
        QtGuiSyms {
            window: std::mem::transmute(get_proc(h, "?window@QPlatformWindow@@QEBAPEAVQWindow@@XZ")),
            parent: std::mem::transmute(get_proc(h, "?parent@QPlatformWindow@@QEBAPEAV1@XZ")),
            region_rect: std::mem::transmute(get_proc(h, "??0QRegion@@QEAA@HHHHW4RegionType@0@@Z")),
            region_empty: std::mem::transmute(get_proc(h, "??0QRegion@@QEAA@XZ")),
            region_dtor: std::mem::transmute(get_proc(h, "??1QRegion@@QEAA@XZ")),
            handle_expose: std::mem::transmute(get_proc(
                h,
                "??$handleExposeEvent@UDefaultDelivery@QWindowSystemInterface@@@QWindowSystemInterface@@SAXPEAVQWindow@@AEBVQRegion@@@Z",
            )),
            handle_geometry: std::mem::transmute(get_proc(
                h,
                "??$handleGeometryChange@UDefaultDelivery@QWindowSystemInterface@@@QWindowSystemInterface@@SAXPEAVQWindow@@AEBVQRect@@@Z",
            )),
        }
    })
}

unsafe fn orig_for_this(this: *const c_void) -> OrigWindowVtable {
    let vt_ptr = *(this as *const usize);
    let map = ORIG_VT_BY_NEW_VT.get().unwrap().lock().unwrap();
    *map.get(&vt_ptr).expect("unknown wrapped QPlatformWindow vtable")
}

unsafe fn cloak_top_hwnd(hwnd: usize) {
    if hwnd == 0 {
        return;
    }
    let style = GetWindowLongPtrW(hwnd, GWL_STYLE);
    if (style & WS_CHILD) != 0 {
        return;
    }
    let ex = GetWindowLongPtrW(hwnd, GWL_EXSTYLE);
    let wanted = (ex | WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE | WS_EX_LAYERED | WS_EX_TRANSPARENT)
        & !WS_EX_APPWINDOW;
    if wanted != ex {
        SetWindowLongPtrW(hwnd, GWL_EXSTYLE, wanted);
    }
    let alpha = if is_no_graphics() { 0 } else { 1 };
    SetLayeredWindowAttributes(hwnd, 0, alpha, LWA_ALPHA);
    if is_no_graphics() && (style & WS_VISIBLE) != 0 {
        ShowWindow(hwnd, SW_HIDE);
    }
}

unsafe extern "system" fn enum_cloak_cb(hwnd: usize, lparam: isize) -> i32 {
    let my_pid = lparam as u32;
    let mut pid = 0u32;
    GetWindowThreadProcessId(hwnd, &mut pid);
    if pid == my_pid {
        cloak_top_hwnd(hwnd);
    }
    1
}

unsafe fn cloak_all_own_hwnds() {
    let my_pid = GetCurrentProcessId();
    EnumWindows(enum_cloak_cb, my_pid as isize);
}

unsafe fn emit_expose(qwin: *mut c_void, w: i32, h: i32, visible: bool) {
    if qwin.is_null() {
        return;
    }
    let syms = qt_gui();
    let mut reg = QRegionStorage { data: [0; 4] };
    if visible && w > 0 && h > 0 {
        (syms.region_rect)(&mut reg, 0, 0, w, h, 0);
    } else {
        (syms.region_empty)(&mut reg);
    }
    (syms.handle_expose)(qwin, &reg);
    (syms.region_dtor)(&mut reg);
}

unsafe extern "C" fn headless_win_dtor(this: *mut c_void, flags: u32) -> *mut c_void {
    if let Some(m) = EXPOSED_STATE.get() {
        if let Ok(mut guard) = m.lock() {
            guard.remove(&(this as usize));
        }
    }
    let orig = orig_for_this(this);
    (orig.dtor)(this, flags)
}

unsafe extern "C" fn headless_win_set_geometry(this: *mut c_void, rect: *const QRect) {
    let orig = orig_for_this(this);
    let syms = qt_gui();
    let is_top = (syms.parent)(this).is_null();
    if is_top && !rect.is_null() {
        let r = *rect;
        let (def_w, def_h) = headless_size();
        let w = if (r.x2 - r.x1 + 1) >= 320 { r.x2 - r.x1 + 1 } else { def_w };
        let h = if (r.y2 - r.y1 + 1) >= 240 { r.y2 - r.y1 + 1 } else { def_h };
        let hwnd = (orig.win_id)(this);
        cloak_top_hwnd(hwnd);
        if is_no_graphics() {
            SetWindowPos(
                hwnd,
                0,
                -32000,
                -32000,
                w,
                h,
                SWP_NOZORDER | SWP_NOACTIVATE | SWP_HIDEWINDOW,
            );
        } else {
            let norm = QRect {
                x1: 0,
                y1: 0,
                x2: w - 1,
                y2: h - 1,
            };
            (orig.set_geometry)(this, &norm);
            cloak_top_hwnd(hwnd);
        }
    } else {
        (orig.set_geometry)(this, rect);
    }
}

unsafe extern "C" fn headless_win_set_window_flags(this: *mut c_void, flags: u32) {
    let orig = orig_for_this(this);
    (orig.set_window_flags)(this, flags);
    if (qt_gui().parent)(this).is_null() {
        cloak_top_hwnd((orig.win_id)(this));
    }
}

unsafe extern "C" fn headless_win_set_window_state(this: *mut c_void, state: u32) {
    let orig = orig_for_this(this);
    let syms = qt_gui();
    if (syms.parent)(this).is_null() {
        let hwnd = (orig.win_id)(this);
        cloak_top_hwnd(hwnd);
        let _ = state;
        (orig.set_window_state)(this, 0);
        cloak_top_hwnd(hwnd);
    } else {
        (orig.set_window_state)(this, state);
    }
}

unsafe extern "C" fn headless_win_set_visible(this: *mut c_void, visible: bool) {
    let orig = orig_for_this(this);
    let syms = qt_gui();
    let is_top = (syms.parent)(this).is_null();
    let qwin = (syms.window)(this);

    EXPOSED_STATE
        .get_or_init(|| Mutex::new(HashMap::new()))
        .lock()
        .unwrap()
        .insert(this as usize, visible);

    if is_top {
        let hwnd = (orig.win_id)(this);
        cloak_top_hwnd(hwnd);
        let mut r = QRect::default();
        (orig.geometry)(this, &mut r);
        let (def_w, def_h) = headless_size();
        let w = if (r.x2 - r.x1 + 1) >= 320 { r.x2 - r.x1 + 1 } else { def_w };
        let h = if (r.y2 - r.y1 + 1) >= 240 { r.y2 - r.y1 + 1 } else { def_h };

        if is_no_graphics() {
            SetWindowPos(
                hwnd,
                0,
                -32000,
                -32000,
                w,
                h,
                SWP_NOZORDER | SWP_NOACTIVATE | SWP_HIDEWINDOW,
            );
            if !visible {
                (orig.set_visible)(this, false);
            }
            if !qwin.is_null() {
                let off = QRect {
                    x1: -32000,
                    y1: -32000,
                    x2: -32000 + w - 1,
                    y2: -32000 + h - 1,
                };
                (syms.handle_geometry)(qwin, &off);
                emit_expose(qwin, w, h, visible);
            }
            cloak_all_own_hwnds();
        } else {
            let norm = QRect {
                x1: 0,
                y1: 0,
                x2: w - 1,
                y2: h - 1,
            };
            (orig.set_geometry)(this, &norm);
            cloak_top_hwnd(hwnd);
            (orig.set_visible)(this, visible);
            cloak_all_own_hwnds();
            if visible {
                SetWindowPos(
                    hwnd,
                    HWND_BOTTOM,
                    0,
                    0,
                    w,
                    h,
                    SWP_NOACTIVATE | SWP_NOSENDCHANGING,
                );
                cloak_all_own_hwnds();
                if !qwin.is_null() {
                    (syms.handle_geometry)(qwin, &norm);
                    emit_expose(qwin, w, h, true);
                }
            } else {
                ShowWindow(hwnd, SW_HIDE);
                emit_expose(qwin, w, h, false);
            }
        }
    } else {
        (orig.set_visible)(this, visible);
        let mut r = QRect::default();
        (orig.geometry)(this, &mut r);
        let w = (r.x2 - r.x1 + 1).max(1);
        let h = (r.y2 - r.y1 + 1).max(1);
        emit_expose(qwin, w, h, visible && !is_no_graphics());
    }
}

unsafe extern "C" fn headless_win_is_exposed(this: *const c_void) -> bool {
    if is_no_graphics() {
        return false;
    }
    if let Some(m) = EXPOSED_STATE.get() {
        if let Ok(guard) = m.lock() {
            if let Some(&v) = guard.get(&(this as usize)) {
                return v;
            }
        }
    }
    let orig = orig_for_this(this);
    (orig.is_exposed)(this)
}

unsafe extern "C" fn headless_win_noop(_this: *mut c_void) {}
unsafe extern "C" fn headless_win_grab_noop(_this: *mut c_void, _grab: bool) -> bool {
    false
}

unsafe extern "C" fn headless_create_platform_window(
    this_integration: *mut c_void,
    qwindow: *mut c_void,
) -> *mut c_void {
    let orig_fn = *ORIG_CREATE_PLATFORM_WINDOW.get().unwrap();
    let pwin = orig_fn(this_integration, qwindow);
    if pwin.is_null() {
        return ptr::null_mut();
    }
    let vt_slot = pwin as *mut *const usize;
    let orig_vt = *vt_slot;
    let vt_map = WIN_VTABLES.get_or_init(|| Mutex::new(HashMap::new()));
    let rev_map = ORIG_VT_BY_NEW_VT.get_or_init(|| Mutex::new(HashMap::new()));

    let wrapped = {
        let mut guard = vt_map.lock().unwrap();
        if let Some(&existing) = guard.get(&(orig_vt as usize)) {
            existing
        } else {
            let mut cloned = Box::new([0usize; 64]);
            for i in 0..64 {
                cloned[i] = *orig_vt.add(i);
            }
            let entry_dtor: FnWinDtor = std::mem::transmute(cloned[0]);
            let entry_set_geom: FnWinSetGeometry = std::mem::transmute(cloned[4]);
            let entry_geom: FnWinGeometry = std::mem::transmute(cloned[5]);
            let entry_set_vis: FnWinSetVisible = std::mem::transmute(cloned[9]);
            let entry_set_flags: FnWinSetWindowFlags = std::mem::transmute(cloned[10]);
            let entry_set_state: FnWinSetWindowState = std::mem::transmute(cloned[11]);
            let entry_win_id: FnWinId = std::mem::transmute(cloned[12]);
            let entry_exposed: FnWinIsExposed = std::mem::transmute(cloned[20]);

            cloned[0] = headless_win_dtor as *const () as usize;
            cloned[4] = headless_win_set_geometry as *const () as usize;
            cloned[9] = headless_win_set_visible as *const () as usize;
            cloned[10] = headless_win_set_window_flags as *const () as usize;
            cloned[11] = headless_win_set_window_state as *const () as usize;
            cloned[18] = headless_win_noop as *const () as usize;
            cloned[20] = headless_win_is_exposed as *const () as usize;
            cloned[30] = headless_win_noop as *const () as usize;
            cloned[33] = headless_win_grab_noop as *const () as usize;
            cloned[34] = headless_win_grab_noop as *const () as usize;

            let leaked: &'static [usize; 64] = Box::leak(cloned);
            let info = OrigWindowVtable {
                dtor: entry_dtor,
                set_geometry: entry_set_geom,
                geometry: entry_geom,
                set_visible: entry_set_vis,
                set_window_flags: entry_set_flags,
                set_window_state: entry_set_state,
                win_id: entry_win_id,
                is_exposed: entry_exposed,
                new_vt_ptr: leaked.as_ptr(),
            };
            guard.insert(orig_vt as usize, info);
            rev_map.lock().unwrap().insert(leaked.as_ptr() as usize, info);
            info
        }
    };

    *vt_slot = wrapped.new_vt_ptr;
    let syms = qt_gui();
    if (syms.parent)(pwin).is_null() {
        let hwnd = (wrapped.win_id)(pwin);
        cloak_top_hwnd(hwnd);
    }
    pwin
}

unsafe extern "C" fn headless_plugin_create(
    this: *mut c_void,
    key: *const c_void,
    param_list: *const c_void,
) -> *mut c_void {
    let orig = *ORIG_PLUGIN_CREATE.get().unwrap();
    let integration = orig(this, key, param_list);
    if integration.is_null() {
        return ptr::null_mut();
    }
    let vt_slot = integration as *mut *const usize;
    let orig_vt = *vt_slot;
    if ORIG_CREATE_PLATFORM_WINDOW.get().is_none() {
        let orig_cpw: FnCreatePlatformWindow = std::mem::transmute(*orig_vt.add(3));
        let _ = ORIG_CREATE_PLATFORM_WINDOW.set(orig_cpw);
        let mut cloned = Box::new([0usize; 36]);
        for i in 0..36 {
            cloned[i] = *orig_vt.add(i);
        }
        cloned[3] = headless_create_platform_window as *const () as usize;
        let leaked = Box::leak(cloned);
        *vt_slot = leaked.as_ptr();
    }
    integration
}

fn resolve_real_qwindows() -> PathBuf {
    if let Some(p) = std::env::var_os("STUD_REAL_QWINDOWS_DLL") {
        return PathBuf::from(p);
    }
    let mut buf = vec![0u16; 2048];
    let len = unsafe { GetModuleFileNameW(ptr::null_mut(), buf.as_mut_ptr(), buf.len() as u32) } as usize;
    let exe = PathBuf::from(String::from_utf16_lossy(&buf[..len]));
    exe.parent()
        .unwrap_or_else(|| std::path::Path::new("."))
        .join("Plugins")
        .join("Qt5")
        .join("platforms")
        .join("qwindows.dll")
}

#[no_mangle]
pub unsafe extern "C" fn qt_plugin_query_metadata() -> *const u8 {
    QT_METADATA.as_ptr()
}

#[no_mangle]
pub unsafe extern "C" fn qt_plugin_instance() -> *mut c_void {
    let real_path = resolve_real_qwindows();
    let wide = to_wide(real_path.as_os_str());
    let h = LoadLibraryW(wide.as_ptr());
    if h.is_null() {
        return ptr::null_mut();
    }
    let instance_fn: FnQtPluginInstance =
        std::mem::transmute(get_proc(h, "qt_plugin_instance"));
    let plugin = instance_fn();
    if plugin.is_null() {
        return ptr::null_mut();
    }
    if ORIG_PLUGIN_CREATE.get().is_none() {
        let vt_slot = plugin as *mut *const usize;
        let orig_vt = *vt_slot;
        let orig_create: FnPluginCreate = std::mem::transmute(*orig_vt.add(11));
        let _ = ORIG_PLUGIN_CREATE.set(orig_create);
        let mut cloned = Box::new([0usize; 16]);
        for i in 0..16 {
            cloned[i] = *orig_vt.add(i);
        }
        cloned[11] = headless_plugin_create as *const () as usize;
        let leaked = Box::leak(cloned);
        *vt_slot = leaked.as_ptr();
    }
    plugin
}
