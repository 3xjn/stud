use crate::Result;
use std::{
    io,
    mem::size_of,
    os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle},
};
use windows_sys::Win32::{
    Foundation::{FILETIME, HWND, WAIT_OBJECT_0},
    System::{ProcessStatus::*, StationsAndDesktops::*, Threading::*},
    UI::WindowsAndMessaging::*,
};

pub(super) struct Process {
    handle: OwnedHandle,
    pub created: u64,
}
impl Process {
    pub fn open(pid: u32, discard: bool) -> io::Result<Self> {
        unsafe {
            let mut rights = PROCESS_QUERY_LIMITED_INFORMATION | PROCESS_SYNCHRONIZE;
            if discard {
                rights |= PROCESS_TERMINATE;
            }
            let raw = OpenProcess(rights, 0, pid);
            if raw.is_null() {
                return Err(io::Error::last_os_error());
            }
            let handle = OwnedHandle::from_raw_handle(raw);
            let mut times = [FILETIME::default(); 4];
            if GetProcessTimes(
                raw,
                &mut times[0],
                &mut times[1],
                &mut times[2],
                &mut times[3],
            ) == 0
            {
                return Err(io::Error::last_os_error());
            }
            let created =
                (u64::from(times[0].dwHighDateTime) << 32) | u64::from(times[0].dwLowDateTime);
            Ok(Self { handle, created })
        }
    }
    pub fn exited(&self, ms: u32) -> bool {
        unsafe { WaitForSingleObject(self.handle.as_raw_handle(), ms) == WAIT_OBJECT_0 }
    }
    pub fn ram(&self) -> Option<usize> {
        let mut mem = PROCESS_MEMORY_COUNTERS::default();
        let size = size_of::<PROCESS_MEMORY_COUNTERS>() as u32;
        unsafe {
            (K32GetProcessMemoryInfo(self.handle.as_raw_handle(), &mut mem, size) != 0)
                .then_some(mem.WorkingSetSize)
        }
    }
    pub fn discard(&self) -> Result<()> {
        if unsafe { TerminateProcess(self.handle.as_raw_handle(), 1) } == 0 && !self.exited(0) {
            return Err(io::Error::last_os_error().into());
        }
        if !self.exited(5000) {
            return Err("Studio did not exit".into());
        }
        Ok(())
    }
}

// Ask only the main window to close. Never click through a modal save prompt.
pub(super) fn request_close(pid: u32, desktop: Option<&str>) -> Result<()> {
    struct Search {
        pid: u32,
        window: HWND,
    }
    unsafe extern "system" fn find(hwnd: HWND, param: isize) -> i32 {
        let search = &mut *(param as *mut Search);
        let mut owner = 0;
        GetWindowThreadProcessId(hwnd, &mut owner);
        if owner == search.pid
            && IsWindowVisible(hwnd) != 0
            && GetWindow(hwnd, GW_OWNER).is_null()
            && GetWindowTextLengthW(hwnd) > 0
        {
            search.window = hwnd;
            return 0;
        }
        1
    }
    let mut search = Search {
        pid,
        window: std::ptr::null_mut(),
    };
    unsafe {
        let desk = if let Some(name) = desktop {
            let wide: Vec<_> = name.encode_utf16().chain([0]).collect();
            let d = OpenDesktopW(wide.as_ptr(), 0, 0, DESKTOP_READOBJECTS | DESKTOP_ENUMERATE);
            if d.is_null() {
                return Err(io::Error::last_os_error().into());
            }
            d
        } else {
            std::ptr::null_mut()
        };
        EnumDesktopWindows(desk, Some(find), &mut search as *mut Search as isize);
        // Keep the desktop open while validating and posting to a foreign HWND.
        let mut owner = 0;
        let result = if search.window.is_null()
            || GetWindowThreadProcessId(search.window, &mut owner) == 0
            || owner != pid
        {
            Err("no accessible Studio window. Close it manually, or use --temporary for future disposable launches".into())
        } else if PostMessageW(search.window, WM_CLOSE, 0, 0) == 0 {
            Err(io::Error::last_os_error().into())
        } else {
            Ok(())
        };
        if !desk.is_null() {
            CloseDesktop(desk);
        }
        result
    }
}
