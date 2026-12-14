#[cfg(windows)]
pub use windows::set_pid_mute;

#[cfg(not(windows))]
pub fn set_pid_mute(_pid: u32, _muted: bool) -> crate::Result<bool> {
    Ok(false)
}

/// Applies the requested mute state to audio sessions created during startup.
pub struct PidAudioGuard {
    #[cfg(windows)]
    worker: Option<(std::sync::mpsc::Sender<()>, std::thread::JoinHandle<()>)>,
}

impl PidAudioGuard {
    pub fn start(pid: u32, muted: bool, timeout: std::time::Duration) -> Self {
        #[cfg(windows)]
        {
            use std::{
                sync::mpsc,
                thread,
                time::{Duration, Instant},
            };

            let deadline = Instant::now() + timeout;
            let (stop, receiver) = mpsc::channel();
            let worker = thread::Builder::new()
                .name(format!("stud-audio-{pid}"))
                .spawn(move || {
                    while crate::desktop::pid_alive(pid) {
                        let _ = set_pid_mute(pid, muted);
                        let remaining = deadline.saturating_duration_since(Instant::now());
                        if remaining.is_zero()
                            || receiver.recv_timeout(remaining.min(Duration::from_millis(20)))
                                != Err(mpsc::RecvTimeoutError::Timeout)
                        {
                            break;
                        }
                    }
                });
            match worker {
                Ok(worker) => Self {
                    worker: Some((stop, worker)),
                },
                Err(error) => {
                    eprintln!("warning: cannot watch Studio audio for PID {pid}: {error}");
                    Self { worker: None }
                }
            }
        }
        #[cfg(not(windows))]
        {
            let _ = (pid, muted, timeout);
            Self {}
        }
    }
}

#[cfg(windows)]
impl Drop for PidAudioGuard {
    fn drop(&mut self) {
        if let Some((stop, worker)) = self.worker.take() {
            drop(stop);
            let _ = worker.join();
        }
    }
}

#[cfg(windows)]
mod windows {
    use crate::Result;
    use std::{
        ffi::c_void,
        ptr::{self, NonNull},
    };

    type HResult = i32;
    type This = *mut c_void;
    type Out = *mut *mut c_void;
    const E_NOTFOUND: HResult = 0x80070490_u32 as i32;
    const RPC_E_CHANGED_MODE: HResult = 0x80010106_u32 as i32;
    const CLSCTX_ALL: u32 = 23;
    const E_RENDER: i32 = 0;
    const E_CONSOLE: i32 = 0;

    #[repr(C)]
    struct Guid(u32, u16, u16, [u8; 8]);

    const MM_DEVICE_ENUMERATOR: Guid = Guid(
        0xbcde0395,
        0xe52f,
        0x467c,
        [0x8e, 0x3d, 0xc4, 0x57, 0x92, 0x91, 0x69, 0x2e],
    );
    const DEVICE_ENUMERATOR_IID: Guid = Guid(
        0xa95664d2,
        0x9614,
        0x4f35,
        [0xa7, 0x46, 0xde, 0x8d, 0xb6, 0x36, 0x17, 0xe6],
    );
    const SESSION_MANAGER_IID: Guid = Guid(
        0x77aa99a0,
        0x1bd6,
        0x484f,
        [0x8b, 0xc7, 0x2c, 0x65, 0x4c, 0x9a, 0x9b, 0x6f],
    );
    const SESSION_CONTROL_IID: Guid = Guid(
        0xbfb7ff88,
        0x7239,
        0x4fc9,
        [0x8f, 0xa2, 0x07, 0xc9, 0x50, 0xbe, 0x9c, 0x6d],
    );
    const SIMPLE_VOLUME_IID: Guid = Guid(
        0x87ce5498,
        0x68d6,
        0x44e5,
        [0x92, 0x15, 0x6d, 0xa4, 0x7e, 0xf8, 0x83, 0xd8],
    );

    #[link(name = "ole32")]
    extern "system" {
        fn CoInitializeEx(reserved: *mut c_void, coinit: u32) -> HResult;
        fn CoUninitialize();
        fn CoCreateInstance(
            clsid: *const Guid,
            outer: This,
            context: u32,
            iid: *const Guid,
            object: Out,
        ) -> HResult;
    }

    struct Apartment(bool);

    impl Apartment {
        fn init() -> Result<Self> {
            // COINIT_MULTITHREADED. If the caller already chose another apartment,
            // use it and leave its initialization count alone.
            let hr = unsafe { CoInitializeEx(ptr::null_mut(), 0) };
            if hr == RPC_E_CHANGED_MODE {
                return Ok(Self(false));
            }
            check(hr, "CoInitializeEx")?;
            Ok(Self(true))
        }
    }

    impl Drop for Apartment {
        fn drop(&mut self) {
            if self.0 {
                unsafe { CoUninitialize() };
            }
        }
    }

    // Each COM interface begins with IUnknown. Slots for unused methods are
    // pointer-sized and retain the order declared by the Windows SDK headers.
    #[repr(C)]
    struct Unknown {
        query_interface: unsafe extern "system" fn(This, *const Guid, Out) -> HResult,
        _add_ref: usize,
        release: unsafe extern "system" fn(This) -> u32,
    }

    #[repr(C)]
    struct DeviceEnumerator {
        _base: Unknown,
        _enum_audio_endpoints: usize,
        get_default_audio_endpoint: unsafe extern "system" fn(This, i32, i32, Out) -> HResult,
    }

    #[repr(C)]
    struct Device {
        _base: Unknown,
        activate: unsafe extern "system" fn(This, *const Guid, u32, *mut c_void, Out) -> HResult,
    }

    #[repr(C)]
    struct SessionManager {
        _base: Unknown,
        _session_manager_methods: [usize; 2],
        get_session_enumerator: unsafe extern "system" fn(This, Out) -> HResult,
    }

    #[repr(C)]
    struct SessionEnumerator {
        _base: Unknown,
        get_count: unsafe extern "system" fn(This, *mut i32) -> HResult,
        get_session: unsafe extern "system" fn(This, i32, Out) -> HResult,
    }

    #[repr(C)]
    struct SessionControl {
        _base: Unknown,
        _session_control_methods: [usize; 9],
        _identifiers: [usize; 2],
        get_process_id: unsafe extern "system" fn(This, *mut u32) -> HResult,
    }

    #[repr(C)]
    struct SimpleVolume {
        _base: Unknown,
        _master_volume_methods: [usize; 2],
        set_mute: unsafe extern "system" fn(This, i32, *const Guid) -> HResult,
    }

    struct ComPtr<T>(NonNull<*const T>);

    impl<T> ComPtr<T> {
        fn from_out(raw: This, operation: &str) -> Result<Self> {
            NonNull::new(raw.cast())
                .map(Self)
                .ok_or_else(|| format!("{operation} returned a null interface").into())
        }

        fn get(operation: &str, call: impl FnOnce(Out) -> HResult) -> Result<Self> {
            let mut raw = ptr::null_mut();
            check(call(&mut raw), operation)?;
            Self::from_out(raw, operation)
        }

        fn query<U>(&self, iid: &Guid) -> Result<ComPtr<U>> {
            ComPtr::get("QueryInterface", |out| unsafe {
                (self.unknown().query_interface)(self.raw(), iid, out)
            })
        }

        fn raw(&self) -> This {
            self.0.as_ptr().cast()
        }

        fn vtable(&self) -> &T {
            unsafe { &**self.0.as_ptr() }
        }

        fn unknown(&self) -> &Unknown {
            unsafe { &*(*self.0.as_ptr()).cast() }
        }
    }

    impl<T> Drop for ComPtr<T> {
        fn drop(&mut self) {
            unsafe { (self.unknown().release)(self.raw()) };
        }
    }

    fn check(hr: HResult, operation: &str) -> Result<()> {
        if hr < 0 {
            return Err(format!("{operation} failed (HRESULT 0x{:08X})", hr as u32).into());
        }
        Ok(())
    }

    /// Sets the mute state of sessions owned by this PID on the default render endpoint.
    pub fn set_pid_mute(pid: u32, muted: bool) -> Result<bool> {
        if pid == 0 {
            return Ok(false);
        }
        let _apartment = Apartment::init()?;
        let devices = ComPtr::<DeviceEnumerator>::get(
            "CoCreateInstance(MMDeviceEnumerator)",
            |out| unsafe {
                CoCreateInstance(
                    &MM_DEVICE_ENUMERATOR,
                    ptr::null_mut(),
                    CLSCTX_ALL,
                    &DEVICE_ENUMERATOR_IID,
                    out,
                )
            },
        )?;
        let mut endpoint = ptr::null_mut();
        let hr = unsafe {
            (devices.vtable().get_default_audio_endpoint)(
                devices.raw(),
                E_RENDER,
                E_CONSOLE,
                &mut endpoint,
            )
        };
        if hr == E_NOTFOUND {
            return Ok(false);
        }
        check(hr, "GetDefaultAudioEndpoint")?;
        let endpoint = ComPtr::<Device>::from_out(endpoint, "GetDefaultAudioEndpoint")?;
        let manager = ComPtr::<SessionManager>::get("IMMDevice::Activate", |out| unsafe {
            (endpoint.vtable().activate)(
                endpoint.raw(),
                &SESSION_MANAGER_IID,
                CLSCTX_ALL,
                ptr::null_mut(),
                out,
            )
        })?;
        let sessions = ComPtr::<SessionEnumerator>::get("GetSessionEnumerator", |out| unsafe {
            (manager.vtable().get_session_enumerator)(manager.raw(), out)
        })?;
        let mut count = 0;
        check(
            unsafe { (sessions.vtable().get_count)(sessions.raw(), &mut count) },
            "GetCount",
        )?;

        let mut updated = false;
        for index in 0..count {
            let session = ComPtr::<Unknown>::get("GetSession", |out| unsafe {
                (sessions.vtable().get_session)(sessions.raw(), index, out)
            })?;
            let control = session.query::<SessionControl>(&SESSION_CONTROL_IID)?;
            let mut owner_pid = 0;
            let hr = unsafe { (control.vtable().get_process_id)(control.raw(), &mut owner_pid) };
            check(hr, "GetProcessId")?;
            // A positive success code identifies a session shared by multiple processes.
            if hr == 0 && owner_pid == pid {
                let volume = session.query::<SimpleVolume>(&SIMPLE_VOLUME_IID)?;
                check(
                    unsafe {
                        (volume.vtable().set_mute)(volume.raw(), i32::from(muted), ptr::null())
                    },
                    "SetMute",
                )?;
                updated = true;
            }
        }
        Ok(updated)
    }
}
