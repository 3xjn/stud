use crate::Result;
use std::{path::Path, time::Duration};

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
    spawn_studio_with(
        exe,
        args,
        SpawnOptions {
            desktop_spec,
            ..Default::default()
        },
    )
}

#[derive(Default, Clone, Copy)]
pub struct SpawnOptions<'a> {
    pub desktop_spec: Option<&'a str>,
    pub env_overrides: &'a [(String, String)],
    pub hide_window: bool,
    pub log_path: Option<&'a Path>,
    pub limits: crate::limits::ResourceArgs,
}

/// Reads the trailing portion of a Studio stdout/stderr log for error diagnostics.
pub fn log_tail(path: &Path) -> String {
    use std::io::{Read, Seek, SeekFrom};
    let Ok(mut file) = std::fs::File::open(path) else {
        return String::new();
    };
    let len = file.metadata().map(|m| m.len()).unwrap_or(0);
    if len == 0 {
        return String::new();
    }
    let start = len.saturating_sub(2048);
    if file.seek(SeekFrom::Start(start)).is_err() {
        return String::new();
    }
    let mut buf = Vec::new();
    if file.read_to_end(&mut buf).is_err() {
        return String::new();
    }
    let text = String::from_utf8_lossy(&buf);
    let trimmed = text.trim();
    if trimmed.is_empty() {
        String::new()
    } else {
        trimmed.to_owned()
    }
}

pub(crate) struct StudioProcess {
    pid: u32,
    #[cfg(windows)]
    handle: std::os::windows::io::OwnedHandle,
    #[cfg(not(windows))]
    child: std::process::Child,
}

pub(crate) fn launch(exe: &Path, args: &[String], opts: SpawnOptions<'_>) -> Result<StudioProcess> {
    opts.limits.validate(false)?;
    let mut env = opts.env_overrides.to_vec();
    opts.limits.extend_env(&mut env);
    let opts = SpawnOptions {
        env_overrides: &env,
        ..opts
    };
    #[cfg(windows)]
    {
        let routed;
        let exe = match opts.limits.gpu {
            Some(mode)
                if opts.limits.routes_gpu() && std::env::var_os("STUD_MOCK_ROOT").is_none() =>
            {
                routed = crate::limits::gpu::executable(exe, mode)?;
                &routed
            }
            _ => exe,
        };
        win32::spawn_process(exe, args, opts)
    }
    #[cfg(not(windows))]
    {
        let (stdout, stderr) = if let Some(path) = opts.log_path {
            if let Some(parent) = path.parent().filter(|p| !p.as_os_str().is_empty()) {
                std::fs::create_dir_all(parent)?;
            }
            let file = std::fs::OpenOptions::new()
                .create(true)
                .write(true)
                .truncate(true)
                .open(path)?;
            (
                std::process::Stdio::from(file.try_clone()?),
                std::process::Stdio::from(file),
            )
        } else {
            (std::process::Stdio::null(), std::process::Stdio::null())
        };
        let child = std::process::Command::new(exe)
            .args(args)
            .envs(opts.env_overrides.iter().map(|(k, v)| (k, v)))
            .stdin(std::process::Stdio::null())
            .stdout(stdout)
            .stderr(stderr)
            .spawn()
            .map_err(|e| format!("cannot start {}: {e}", exe.display()))?;
        Ok(StudioProcess {
            pid: child.id(),
            child,
        })
    }
}

impl StudioProcess {
    #[cfg(windows)]
    pub(crate) fn lifetime(&mut self) -> Result<crate::limits::job::Lifetime> {
        crate::limits::job::Lifetime::bind(&self.handle).inspect_err(|_| self.terminate())
    }

    pub(crate) fn pid(&self) -> u32 {
        self.pid
    }

    pub(crate) fn try_exited(&mut self) -> Option<i32> {
        self.wait(Duration::ZERO).ok().flatten()
    }

    pub(crate) fn terminate(&mut self) {
        #[cfg(windows)]
        win32::terminate(&self.handle);
        #[cfg(not(windows))]
        {
            let _ = self.child.kill();
            let _ = self.child.wait();
        }
    }
    fn wait(&mut self, timeout: Duration) -> Result<Option<i32>> {
        #[cfg(windows)]
        {
            win32::wait(&self.handle, timeout)
        }
        #[cfg(not(windows))]
        {
            let deadline = std::time::Instant::now() + timeout;
            loop {
                if let Some(status) = self.child.try_wait()? {
                    return Ok(Some(status.code().unwrap_or(-1)));
                }
                let remaining = deadline.saturating_duration_since(std::time::Instant::now());
                if remaining.is_zero() {
                    return Ok(None);
                }
                std::thread::sleep(Duration::from_millis(20).min(remaining));
            }
        }
    }

    pub(crate) fn wait_or_terminate(&mut self, timeout: Duration) -> Result<i32> {
        match self.wait(timeout) {
            Ok(Some(code)) => Ok(code),
            result => {
                self.terminate();
                result?.ok_or_else(|| "Studio execution timed out".into())
            }
        }
    }
}

pub fn spawn_studio_with(exe: &Path, args: &[String], opts: SpawnOptions<'_>) -> Result<u32> {
    Ok(launch(exe, args, opts)?.pid)
}

pub fn run_studio_blocking(
    exe: &Path,
    args: &[String],
    opts: SpawnOptions<'_>,
    timeout: Duration,
) -> Result<i32> {
    launch(exe, args, opts)?.wait_or_terminate(timeout)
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
    use super::{quote_win32_arg, DesktopGuard, Duration, SpawnOptions, StudioProcess};
    use crate::Result;
    use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle};
    use std::{ffi::c_void, os::windows::ffi::OsStrExt, path::Path, ptr};

    const GENERIC_ALL: u32 = 0x1000_0000;
    const UOI_NAME: i32 = 2;
    const CREATE_NEW_PROCESS_GROUP: u32 = 0x0000_0200;
    const CREATE_SUSPENDED: u32 = 0x0000_0004;
    const CREATE_UNICODE_ENVIRONMENT: u32 = 0x0400;
    const EXTENDED_STARTUPINFO_PRESENT: u32 = 0x0008_0000;
    const PROC_THREAD_ATTRIBUTE_HANDLE_LIST: usize = 0x0002_0002;
    const STARTF_USESTDHANDLES: u32 = 0x100;
    const STARTF_USESHOWWINDOW: u32 = 1;
    const PROCESS_TERMINATE: u32 = 0x0001;
    const PROCESS_QUERY_LIMITED_INFORMATION: u32 = 0x1000;
    const STILL_ACTIVE: u32 = 259;

    #[repr(C)]
    struct StartupInfoExW {
        startup_info: StartupInfoW,
        lp_attribute_list: *mut c_void,
    }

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
        fn WaitForSingleObject(handle: *mut c_void, milliseconds: u32) -> u32;
        fn CompareStringOrdinal(
            a: *const u16,
            a_len: i32,
            b: *const u16,
            b_len: i32,
            ignore_case: i32,
        ) -> i32;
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
        fn SetHandleInformation(h_object: *mut c_void, dw_mask: u32, dw_flags: u32) -> i32;
        fn InitializeProcThreadAttributeList(
            lp_attribute_list: *mut c_void,
            dw_attribute_count: u32,
            dw_flags: u32,
            lp_size: *mut usize,
        ) -> i32;
        fn UpdateProcThreadAttribute(
            lp_attribute_list: *mut c_void,
            dw_flags: u32,
            attribute: usize,
            lp_value: *const c_void,
            cb_size: usize,
            lp_previous_value: *mut c_void,
            lp_return_size: *mut usize,
        ) -> i32;
        fn DeleteProcThreadAttributeList(lp_attribute_list: *mut c_void);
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

    fn environment(
        inherited: impl Iterator<Item = (std::ffi::OsString, std::ffi::OsString)>,
        overrides: &[(String, String)],
    ) -> Result<Vec<u16>> {
        let mut entries = Vec::<(Vec<u16>, Vec<u16>)>::new();
        for (key, value) in inherited.chain(overrides.iter().map(|(k, v)| (k.into(), v.into()))) {
            let key: Vec<u16> = key.encode_wide().collect();
            let value: Vec<u16> = value.encode_wide().collect();
            if key.is_empty()
                || key.contains(&0)
                || key[1..].contains(&u16::from(b'='))
                || value.contains(&0)
            {
                return Err("invalid process environment entry".into());
            }
            let pos = entries.binary_search_by(|(other, _)| unsafe {
                CompareStringOrdinal(
                    other.as_ptr(),
                    other.len() as i32,
                    key.as_ptr(),
                    key.len() as i32,
                    1,
                )
                .cmp(&2)
            });
            match pos {
                Ok(i) => entries[i] = (key, value),
                Err(i) => entries.insert(i, (key, value)),
            }
        }
        let mut block = Vec::new();
        for (key, value) in entries {
            block.extend(key);
            block.push(u16::from(b'='));
            block.extend(value);
            block.push(0);
        }
        if block.is_empty() {
            block.push(0);
        }
        block.push(0);
        Ok(block)
    }

    #[test]
    fn unicode_environment_replaces_and_sorts() {
        let vars = [
            ("z".into(), "last".into()),
            ("PATH".into(), "old".into()),
            ("=C:".into(), "C:\\".into()),
        ];
        let overrides = [("path".into(), "é=雪".into()), ("A".into(), "".into())];
        let block = environment(vars.into_iter(), &overrides).unwrap();
        assert_eq!(
            String::from_utf16(&block).unwrap(),
            "=C:=C:\\\0A=\0path=é=雪\0z=last\0\0"
        );
    }

    #[test]
    fn log_path_captures_child_stderr_without_leaking_handles() {
        let log = std::env::temp_dir().join(format!("stud-log-test-{}.log", std::process::id()));
        let mut p = spawn_process(
            Path::new("C:\\Windows\\System32\\cmd.exe"),
            &["/C".into(), "echo stud-stderr-probe 1>&2".into()],
            SpawnOptions {
                log_path: Some(&log),
                hide_window: true,
                ..Default::default()
            },
        )
        .unwrap();
        let code = p.wait_or_terminate(Duration::from_secs(5)).unwrap();
        let tail = super::log_tail(&log);
        let _ = std::fs::remove_file(&log);
        assert_eq!(code, 0);
        assert!(tail.contains("stud-stderr-probe"), "got {tail:?}");
    }

    pub(super) fn wait(handle: &OwnedHandle, timeout: Duration) -> Result<Option<i32>> {
        unsafe {
            match WaitForSingleObject(
                handle.as_raw_handle(),
                timeout.as_millis().min(u128::from(u32::MAX - 1)) as u32,
            ) {
                0 => {
                    let mut code = 0;
                    if GetExitCodeProcess(handle.as_raw_handle(), &mut code) == 0 {
                        return Err(std::io::Error::last_os_error().into());
                    }
                    Ok(Some(code as i32))
                }
                258 => Ok(None),
                _ => Err(std::io::Error::last_os_error().into()),
            }
        }
    }

    pub(super) fn terminate(handle: &OwnedHandle) {
        unsafe {
            if TerminateProcess(handle.as_raw_handle(), 1) != 0 {
                WaitForSingleObject(handle.as_raw_handle(), u32::MAX);
            }
        }
    }

    pub(super) fn spawn_process(
        exe: &Path,
        args: &[String],
        opts: SpawnOptions<'_>,
    ) -> Result<StudioProcess> {
        let exe_str = exe.to_string_lossy();
        let mut cmdline = quote_win32_arg(&exe_str);
        for arg in args {
            cmdline.push(' ');
            cmdline.push_str(&quote_win32_arg(arg));
        }
        let app_wide = to_wide(&exe_str);
        let mut cmd_wide = to_wide(&cmdline);
        let mut desktop_wide = opts.desktop_spec.map(to_wide);
        let mut block = if opts.env_overrides.is_empty() {
            Vec::new()
        } else {
            environment(std::env::vars_os(), opts.env_overrides)?
        };

        let log_file = if let Some(path) = opts.log_path {
            if let Some(parent) = path.parent().filter(|p| !p.as_os_str().is_empty()) {
                std::fs::create_dir_all(parent)?;
            }
            let file = std::fs::OpenOptions::new()
                .create(true)
                .write(true)
                .truncate(true)
                .open(path)?;
            unsafe {
                // HANDLE_FLAG_INHERIT = 1
                if SetHandleInformation(file.as_raw_handle(), 1, 1) == 0 {
                    return Err(std::io::Error::last_os_error().into());
                }
            }
            Some(file)
        } else {
            None
        };
        let log_handle = log_file
            .as_ref()
            .map_or(ptr::null_mut(), |f| f.as_raw_handle());
        let inherit_handles = i32::from(log_file.is_some());

        struct AttrList(Vec<u8>);
        impl Drop for AttrList {
            fn drop(&mut self) {
                unsafe { DeleteProcThreadAttributeList(self.0.as_mut_ptr().cast()) };
            }
        }
        // Restrict inheritance to ONLY the log file so caller stdout/stderr pipes never leak into Studio.
        let handle_list = [log_handle];
        let mut attr_list = None;
        if log_file.is_some() {
            let mut size = 0usize;
            unsafe { InitializeProcThreadAttributeList(ptr::null_mut(), 1, 0, &mut size) };
            let mut buf = vec![0u8; size];
            if unsafe { InitializeProcThreadAttributeList(buf.as_mut_ptr().cast(), 1, 0, &mut size) }
                == 0
            {
                return Err(std::io::Error::last_os_error().into());
            }
            let list = AttrList(buf);
            if unsafe {
                UpdateProcThreadAttribute(
                    list.0.as_ptr().cast_mut().cast(),
                    0,
                    PROC_THREAD_ATTRIBUTE_HANDLE_LIST,
                    handle_list.as_ptr().cast(),
                    std::mem::size_of_val(&handle_list),
                    ptr::null_mut(),
                    ptr::null_mut(),
                )
            } == 0
            {
                return Err(std::io::Error::last_os_error().into());
            }
            attr_list = Some(list);
        }

        let mut si = StartupInfoExW {
            startup_info: StartupInfoW {
                cb: if attr_list.is_some() {
                    std::mem::size_of::<StartupInfoExW>() as u32
                } else {
                    std::mem::size_of::<StartupInfoW>() as u32
                },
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
                // Detached headless processes must not keep a caller's redirected pipes open.
                dw_flags: (if block.is_empty() && log_file.is_none() {
                    0
                } else {
                    STARTF_USESTDHANDLES
                }) | (if opts.hide_window {
                    STARTF_USESHOWWINDOW
                } else {
                    0
                }),
                w_show_window: 0,
                cb_reserved2: 0,
                lp_reserved2: ptr::null_mut(),
                h_std_input: ptr::null_mut(),
                h_std_output: log_handle,
                h_std_error: log_handle,
            },
            lp_attribute_list: attr_list
                .as_ref()
                .map_or(ptr::null_mut(), |l| l.0.as_ptr().cast_mut().cast()),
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
                inherit_handles,
                CREATE_NEW_PROCESS_GROUP
                    | if attr_list.is_some() {
                        EXTENDED_STARTUPINFO_PRESENT
                    } else {
                        0
                    }
                    | if opts.limits.has_job() {
                        CREATE_SUSPENDED
                    } else {
                        0
                    }
                    | if block.is_empty() {
                        0
                    } else {
                        CREATE_UNICODE_ENVIRONMENT
                    },
                if block.is_empty() {
                    ptr::null_mut()
                } else {
                    block.as_mut_ptr().cast()
                },
                ptr::null(),
                &mut si.startup_info,
                &mut pi,
            )
        };
        drop(attr_list);
        drop(log_file);
        if ok == 0 {
            let err = unsafe { GetLastError() };
            return Err(format!(
                "CreateProcessW failed for {} (Win32 error {err})",
                exe.display()
            )
            .into());
        }
        let thread = unsafe { OwnedHandle::from_raw_handle(pi.h_thread) };
        let handle = unsafe { OwnedHandle::from_raw_handle(pi.h_process) };
        if opts.limits.has_job() {
            if let Err(e) = crate::limits::job::apply(&handle, &thread, &opts.limits) {
                terminate(&handle);
                return Err(e);
            }
        }
        Ok(StudioProcess {
            pid: pi.dw_process_id,
            handle,
        })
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
