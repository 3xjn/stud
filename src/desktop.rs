use crate::Result;
use std::path::Path;

/// Holds an open Win32 desktop handle while child processes attach to it.
/// Windows keeps the desktop alive until every process referencing it exits.
pub struct DesktopGuard {
    pub name: String,
    #[cfg(windows)]
    handle: *mut std::ffi::c_void,
}

impl DesktopGuard {
    pub fn desktop_spec(&self) -> String {
        format!("WinSta0\\{}", self.name)
    }
}

#[cfg(windows)]
impl Drop for DesktopGuard {
    fn drop(&mut self) {
        if !self.handle.is_null() {
            unsafe {
                win32::CloseDesktop(self.handle);
            }
            self.handle = std::ptr::null_mut();
        }
    }
}

/// Returns the active Win32 desktop name (e.g. `"Default"` or `"exebox-..."`).
pub fn current_desktop_name() -> Option<String> {
    #[cfg(windows)]
    {
        win32::current_desktop_name()
    }
    #[cfg(not(windows))]
    {
        None
    }
}

/// True when the current process is already running on a non-Default isolated desktop.
pub fn is_already_hidden_desktop() -> bool {
    current_desktop_name().is_some_and(|name| !name.eq_ignore_ascii_case("Default"))
}

/// Creates a new isolated Win32 desktop inside `WinSta0` so spawned GUI apps
/// render normally with full GPU/StudioMCP support without appearing on `Default`.
/// Returns `Ok(None)` if already inside a hidden desktop or on non-Windows OSes.
pub fn create_hidden_desktop(name: &str) -> Option<DesktopGuard> {
    #[cfg(windows)]
    {
        if is_already_hidden_desktop() {
            return None;
        }
        win32::create_desktop(name)
    }
    #[cfg(not(windows))]
    {
        let _ = name;
        None
    }
}

/// Spawns a Roblox Studio process (optionally attached to a hidden Win32 desktop),
/// returning its OS process ID.
pub fn spawn_studio(exe: &Path, args: &[String], desktop_spec: Option<&str>) -> Result<u32> {
    #[cfg(windows)]
    {
        win32::spawn_process(exe, args, desktop_spec)
    }
    #[cfg(not(windows))]
    {
        let _ = desktop_spec;
        let child = std::process::Command::new(exe)
            .args(args)
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .spawn()
            .map_err(|e| format!("cannot start {}: {e}", exe.display()))?;
        Ok(child.id())
    }
}

/// Returns true if the process with `pid` is currently alive.
pub fn pid_alive(pid: u32) -> bool {
    if pid == 0 {
        return false;
    }
    #[cfg(windows)]
    {
        win32::pid_alive(pid)
    }
    #[cfg(not(windows))]
    {
        std::process::Command::new("kill")
            .args(["-0", &pid.to_string()])
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .status()
            .is_ok_and(|s| s.success())
    }
}

/// Terminates a spawned Studio process cleanly (no error if already exited).
pub fn kill_pid(pid: u32) {
    if pid == 0 {
        return;
    }
    #[cfg(windows)]
    {
        win32::kill_pid(pid);
    }
    #[cfg(not(windows))]
    {
        let _ = std::process::Command::new("kill")
            .args(["-TERM", &pid.to_string()])
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .status();
    }
}

/// Formats an argument for Win32 `CommandLineToArgvW` parsing.
pub fn quote_win32_arg(arg: &str) -> String {
    if !arg.is_empty() && !arg.chars().any(|c| matches!(c, ' ' | '\t' | '\n' | '\r' | '"')) {
        return arg.to_owned();
    }
    let mut out = String::with_capacity(arg.len() + 2);
    out.push('"');
    let mut backslashes = 0usize;
    for ch in arg.chars() {
        if ch == '\\' {
            backslashes += 1;
        } else if ch == '"' {
            for _ in 0..(backslashes * 2 + 1) {
                out.push('\\');
            }
            out.push('"');
            backslashes = 0;
        } else {
            for _ in 0..backslashes {
                out.push('\\');
            }
            backslashes = 0;
            out.push(ch);
        }
    }
    for _ in 0..(backslashes * 2) {
        out.push('\\');
    }
    out.push('"');
    out
}

#[cfg(windows)]
mod win32 {
    use super::{quote_win32_arg, DesktopGuard};
    use crate::Result;
    use std::{ffi::c_void, os::windows::ffi::OsStrExt, path::Path, ptr};

    const GENERIC_ALL: u32 = 0x1000_0000;
    const UOI_NAME: i32 = 2;
    const CREATE_NEW_PROCESS_GROUP: u32 = 0x0000_0200;
    const PROCESS_TERMINATE: u32 = 0x0001;
    const PROCESS_QUERY_LIMITED_INFORMATION: u32 = 0x1000;
    const STILL_ACTIVE: u32 = 259;

    #[repr(C)]
    struct StartupInfoW {
        cb: u32,
        lp_reserved: *mut u16,
        lp_desktop: *mut u16,
        lp_title: *mut u16,
        dw_x: u32,
        dw_y: u32,
        dw_x_size: u32,
        dw_y_size: u32,
        dw_x_count_chars: u32,
        dw_y_count_chars: u32,
        dw_fill_attribute: u32,
        dw_flags: u32,
        w_show_window: u16,
        cb_reserved2: u16,
        lp_reserved2: *mut u8,
        h_std_input: *mut c_void,
        h_std_output: *mut c_void,
        h_std_error: *mut c_void,
    }

    #[repr(C)]
    struct ProcessInformation {
        h_process: *mut c_void,
        h_thread: *mut c_void,
        dw_process_id: u32,
        dw_thread_id: u32,
    }

    #[link(name = "user32")]
    extern "system" {
        fn CreateDesktopW(
            lpsz_desktop: *const u16,
            lpsz_device: *const u16,
            p_devmode: *mut c_void,
            dw_flags: u32,
            dw_desired_access: u32,
            lpsa: *mut c_void,
        ) -> *mut c_void;
        pub(super) fn CloseDesktop(h_desktop: *mut c_void) -> i32;
        fn GetThreadDesktop(dw_thread_id: u32) -> *mut c_void;
        fn GetUserObjectInformationW(
            h_obj: *mut c_void,
            n_index: i32,
            pv_info: *mut c_void,
            n_length: u32,
            lpn_length_needed: *mut u32,
        ) -> i32;
    }

    #[link(name = "kernel32")]
    extern "system" {
        fn GetCurrentThreadId() -> u32;
        fn CreateProcessW(
            lp_application_name: *const u16,
            lp_command_line: *mut u16,
            lp_process_attributes: *mut c_void,
            lp_thread_attributes: *mut c_void,
            b_inherit_handles: i32,
            dw_creation_flags: u32,
            lp_environment: *mut c_void,
            lp_current_directory: *const u16,
            lp_startup_info: *const StartupInfoW,
            lp_process_information: *mut ProcessInformation,
        ) -> i32;
        fn OpenProcess(dw_desired_access: u32, b_inherit_handle: i32, dw_process_id: u32) -> *mut c_void;
        fn TerminateProcess(h_process: *mut c_void, u_exit_code: u32) -> i32;
        fn GetExitCodeProcess(h_process: *mut c_void, lp_exit_code: *mut u32) -> i32;
        fn CloseHandle(h_object: *mut c_void) -> i32;
        fn GetLastError() -> u32;
    }

    fn to_wide(s: &str) -> Vec<u16> {
        std::ffi::OsStr::new(s)
            .encode_wide()
            .chain(std::iter::once(0))
            .collect()
    }

    pub fn current_desktop_name() -> Option<String> {
        unsafe {
            let desktop = GetThreadDesktop(GetCurrentThreadId());
            if desktop.is_null() {
                return None;
            }
            let mut buf = [0u16; 256];
            let mut needed = 0u32;
            let ok = GetUserObjectInformationW(
                desktop,
                UOI_NAME,
                buf.as_mut_ptr().cast::<c_void>(),
                (buf.len() * 2) as u32,
                &mut needed,
            );
            if ok == 0 {
                return None;
            }
            let len = buf.iter().position(|&c| c == 0).unwrap_or(buf.len());
            Some(String::from_utf16_lossy(&buf[..len]))
        }
    }

    pub fn create_desktop(name: &str) -> Option<DesktopGuard> {
        let wide = to_wide(name);
        let handle = unsafe {
            CreateDesktopW(
                wide.as_ptr(),
                ptr::null(),
                ptr::null_mut(),
                0,
                GENERIC_ALL,
                ptr::null_mut(),
            )
        };
        if handle.is_null() {
            None
        } else {
            Some(DesktopGuard {
                name: name.to_owned(),
                handle,
            })
        }
    }

    pub fn spawn_process(exe: &Path, args: &[String], desktop_spec: Option<&str>) -> Result<u32> {
        let exe_str = exe.to_string_lossy();
        let mut cmdline = quote_win32_arg(&exe_str);
        for arg in args {
            cmdline.push(' ');
            cmdline.push_str(&quote_win32_arg(arg));
        }
        let app_wide = to_wide(&exe_str);
        let mut cmd_wide = to_wide(&cmdline);
        let mut desktop_wide = desktop_spec.map(to_wide);

        let mut si = StartupInfoW {
            cb: std::mem::size_of::<StartupInfoW>() as u32,
            lp_reserved: ptr::null_mut(),
            lp_desktop: desktop_wide
                .as_mut()
                .map_or(ptr::null_mut(), |v| v.as_mut_ptr()),
            lp_title: ptr::null_mut(),
            dw_x: 0,
            dw_y: 0,
            dw_x_size: 0,
            dw_y_size: 0,
            dw_x_count_chars: 0,
            dw_y_count_chars: 0,
            dw_fill_attribute: 0,
            dw_flags: 0,
            w_show_window: 0,
            cb_reserved2: 0,
            lp_reserved2: ptr::null_mut(),
            h_std_input: ptr::null_mut(),
            h_std_output: ptr::null_mut(),
            h_std_error: ptr::null_mut(),
        };
        let mut pi = ProcessInformation {
            h_process: ptr::null_mut(),
            h_thread: ptr::null_mut(),
            dw_process_id: 0,
            dw_thread_id: 0,
        };
        let ok = unsafe {
            CreateProcessW(
                app_wide.as_ptr(),
                cmd_wide.as_mut_ptr(),
                ptr::null_mut(),
                ptr::null_mut(),
                0,
                CREATE_NEW_PROCESS_GROUP,
                ptr::null_mut(),
                ptr::null(),
                &mut si,
                &mut pi,
            )
        };
        if ok == 0 {
            let err = unsafe { GetLastError() };
            return Err(format!(
                "CreateProcessW failed for {} (Win32 error {err})",
                exe.display()
            )
            .into());
        }
        unsafe {
            if !pi.h_thread.is_null() {
                CloseHandle(pi.h_thread);
            }
            if !pi.h_process.is_null() {
                CloseHandle(pi.h_process);
            }
        }
        Ok(pi.dw_process_id)
    }

    pub fn pid_alive(pid: u32) -> bool {
        unsafe {
            let h = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid);
            if h.is_null() {
                return false;
            }
            let mut code = 0u32;
            let ok = GetExitCodeProcess(h, &mut code);
            CloseHandle(h);
            ok != 0 && code == STILL_ACTIVE
        }
    }

    pub fn kill_pid(pid: u32) {
        unsafe {
            let h = OpenProcess(PROCESS_TERMINATE, 0, pid);
            if !h.is_null() {
                TerminateProcess(h, 1);
                CloseHandle(h);
            }
        }
    }
}
