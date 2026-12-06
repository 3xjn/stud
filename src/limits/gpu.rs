use super::GpuMode;
use crate::Result;
use std::{
    ffi::c_void,
    fs, io,
    os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle},
    path::{Path, PathBuf},
    ptr,
};

type Handle = *mut c_void;
const HKCU: Handle = (0x80000001u32 as i32 as isize) as Handle;
const QUERY: u32 = 1;
const SET: u32 = 2;
const REG_SZ: u32 = 1;
const MISSING: i32 = 2;
const KEY_WOW64_64KEY: u32 = 0x100;
const MICROSOFT: &str = r"Software\Microsoft";

#[link(name = "advapi32")]
extern "system" {
    fn RegCreateKeyExW(
        root: Handle,
        path: *const u16,
        reserved: u32,
        class: *mut u16,
        options: u32,
        access: u32,
        attributes: Handle,
        key: *mut Handle,
        disposition: *mut u32,
    ) -> i32;
    fn RegOpenKeyExW(
        root: Handle,
        path: *const u16,
        options: u32,
        access: u32,
        key: *mut Handle,
    ) -> i32;
    fn RegQueryValueExW(
        key: Handle,
        name: *const u16,
        reserved: *mut u32,
        kind: *mut u32,
        data: *mut u8,
        size: *mut u32,
    ) -> i32;
    fn RegSetValueExW(
        key: Handle,
        name: *const u16,
        reserved: u32,
        kind: u32,
        data: *const u8,
        size: u32,
    ) -> i32;
    fn RegDeleteValueW(key: Handle, name: *const u16) -> i32;
    fn RegCloseKey(key: Handle) -> i32;
}
#[link(name = "kernel32")]
extern "system" {
    fn CreateMutexW(attributes: Handle, owned: i32, name: *const u16) -> Handle;
    fn WaitForSingleObject(handle: Handle, timeout: u32) -> u32;
    fn ReleaseMutex(handle: Handle) -> i32;
}

fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(Some(0)).collect()
}
fn registry_status(status: i32, operation: &str) -> Result<()> {
    if status != 0 {
        return Err(format!(
            "--gpu {operation}: {}",
            io::Error::from_raw_os_error(status)
        )
        .into());
    }
    Ok(())
}
struct Key(Handle);
impl Drop for Key {
    fn drop(&mut self) {
        unsafe {
            RegCloseKey(self.0);
        }
    }
}
impl Key {
    fn open(path: &str, access: u32) -> Result<Option<Self>> {
        let mut key = ptr::null_mut();
        let status = unsafe {
            RegOpenKeyExW(
                HKCU,
                wide(path).as_ptr(),
                0,
                access | KEY_WOW64_64KEY,
                &mut key,
            )
        };
        if status == MISSING {
            return Ok(None);
        }
        registry_status(status, &format!("open HKCU\\{path}"))?;
        Ok(Some(Self(key)))
    }
    fn create(path: &str) -> Result<(Self, bool)> {
        let mut key = ptr::null_mut();
        let mut disposition = 0;
        let status = unsafe {
            RegCreateKeyExW(
                HKCU,
                wide(path).as_ptr(),
                0,
                ptr::null_mut(),
                0,
                QUERY | SET | KEY_WOW64_64KEY,
                ptr::null_mut(),
                &mut key,
                &mut disposition,
            )
        };
        registry_status(status, &format!("create HKCU\\{path}"))?;
        Ok((Self(key), disposition == 1))
    }
    fn read(&self, name: &str) -> Result<Option<String>> {
        let name = wide(name);
        let (mut kind, mut size) = (0, 0);
        let status = unsafe {
            RegQueryValueExW(
                self.0,
                name.as_ptr(),
                ptr::null_mut(),
                &mut kind,
                ptr::null_mut(),
                &mut size,
            )
        };
        if status == MISSING {
            return Ok(None);
        }
        registry_status(status, "query application name")?;
        if kind != REG_SZ {
            return Ok(None);
        }
        let mut buf = vec![0u16; (size as usize).div_ceil(2)];
        let status = unsafe {
            RegQueryValueExW(
                self.0,
                name.as_ptr(),
                ptr::null_mut(),
                &mut kind,
                buf.as_mut_ptr().cast(),
                &mut size,
            )
        };
        registry_status(status, "read application name")?;
        if kind != REG_SZ || size % 2 != 0 {
            return Err("--gpu invalid registry string".into());
        }
        buf.truncate(size as usize / 2);
        if buf.last() == Some(&0) {
            buf.pop();
        }
        Ok(Some(String::from_utf16(&buf)?))
    }
    fn set(&self, name: &str, value: &str) -> Result<()> {
        let data = wide(value);
        registry_status(
            unsafe {
                RegSetValueExW(
                    self.0,
                    wide(name).as_ptr(),
                    0,
                    REG_SZ,
                    data.as_ptr().cast(),
                    (data.len() * 2) as u32,
                )
            },
            &format!("set {name}"),
        )
    }
}

// Serialize sibling refreshes and allocation of Direct3D ApplicationN slots across stud launches.
struct RouteLock(OwnedHandle);
impl RouteLock {
    fn acquire() -> Result<Self> {
        let raw =
            unsafe { CreateMutexW(ptr::null_mut(), 0, wide(r"Local\stud-gpu-routing").as_ptr()) };
        if raw.is_null() {
            return Err(format!("--gpu create route mutex: {}", io::Error::last_os_error()).into());
        }
        let handle = unsafe { OwnedHandle::from_raw_handle(raw) };
        match unsafe { WaitForSingleObject(raw, 30000) } {
            0 | 0x80 => Ok(Self(handle)), // acquired, including an abandoned mutex
            258 => Err("--gpu timed out acquiring route mutex".into()),
            _ => Err(format!("--gpu wait for route mutex: {}", io::Error::last_os_error()).into()),
        }
    }
}
impl Drop for RouteLock {
    fn drop(&mut self) {
        unsafe {
            ReleaseMutex(self.0.as_raw_handle());
        }
    }
}

fn clean_path(path: &str) -> String {
    if let Some(unc) = path.strip_prefix(r"\\?\UNC\") {
        return format!(r"\\{unc}");
    }
    path.strip_prefix(r"\\?\").unwrap_or(path).to_owned()
}

fn register_warp(path: &str, base: &str, preferences: &str) -> Result<()> {
    if let Some(key) = Key::open(preferences, SET)? {
        let rc = unsafe { RegDeleteValueW(key.0, wide(path).as_ptr()) };
        if rc != MISSING {
            registry_status(rc, "clear WARP executable GPU preference")?;
        }
    }
    let wanted = path.to_lowercase();
    for index in 0..64 {
        let subkey = format!(r"{base}\Direct3D\Application{index}");
        if let Some(key) = Key::open(&subkey, QUERY)? {
            if !key
                .read("Name")?
                .is_some_and(|name| name.to_lowercase() == wanted)
            {
                continue;
            }
            return Key::open(&subkey, SET)?
                .ok_or("--gpu WARP registration disappeared")?
                .set("D3DBehaviors", "ForceWARP=1;");
        }
        let (key, created) = Key::create(&subkey)?;
        if created {
            key.set("Name", path)?;
        } else if !key
            .read("Name")?
            .is_some_and(|name| name.to_lowercase() == wanted)
        {
            continue;
        }
        return key.set("D3DBehaviors", "ForceWARP=1;");
    }
    Err("--gpu warp: all 64 Direct3D application slots are occupied".into())
}

fn ensure_sibling(exe: &Path, sibling: &Path) -> io::Result<()> {
    let source = fs::metadata(exe)?;
    match fs::symlink_metadata(sibling) {
        Ok(meta)
            if meta.is_file()
                && meta.len() == source.len()
                && meta.modified()? == source.modified()? =>
        {
            return Ok(())
        }
        Ok(_) => (),
        Err(e) if e.kind() == io::ErrorKind::NotFound => (),
        Err(e) => return Err(e),
    }
    // Publish only a complete replacement; never overwrite an existing hardlink's contents.
    let tmp = sibling.with_extension(format!(
        "tmp-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap_or_default()
            .as_nanos()
    ));
    let staged = match fs::hard_link(exe, &tmp) {
        Ok(()) => Ok(()),
        Err(e) if e.kind() == io::ErrorKind::AlreadyExists => return Err(e),
        Err(_) => {
            let mut copy = fs::File::create_new(&tmp)?;
            fs::File::open(exe)
                .and_then(|mut source_file| io::copy(&mut source_file, &mut copy))
                .and_then(|_| copy.set_modified(source.modified()?))
        }
    };
    let update = staged.and_then(|_| fs::rename(&tmp, sibling));
    if update.is_err() {
        let _ = fs::remove_file(tmp);
    }
    update
}

pub(crate) fn executable(exe: &Path, mode: GpuMode) -> Result<PathBuf> {
    route(exe, mode, MICROSOFT)
}

fn route(exe: &Path, mode: GpuMode, base: &str) -> Result<PathBuf> {
    let suffix = match mode {
        GpuMode::Integrated => "igpu",
        GpuMode::Discrete => "dgpu",
        GpuMode::Warp => "warp",
        GpuMode::Auto => return Ok(exe.into()),
    };
    let _lock = RouteLock::acquire()?;
    let mut name = exe
        .file_stem()
        .ok_or("--gpu invalid Studio executable name")?
        .to_owned();
    name.push(format!(".stud-{suffix}.exe"));
    let sibling = std::path::absolute(exe)?.with_file_name(&name);
    ensure_sibling(exe, &sibling)
        .map_err(|e| format!("--gpu prepare {}: {e}", sibling.display()))?;
    // Keep the sibling filename as the registry identity, even for hardlinked images.
    let canonical = sibling
        .parent()
        .ok_or("--gpu executable needs a parent directory")?
        .canonicalize()?
        .join(name);
    let path = clean_path(
        canonical
            .to_str()
            .ok_or("--gpu executable path is not Unicode")?,
    );
    let preferences = format!(r"{base}\DirectX\UserGpuPreferences");
    match mode {
        GpuMode::Integrated | GpuMode::Discrete => {
            let (key, _) = Key::create(&preferences)?;
            key.set(
                &path,
                if mode == GpuMode::Integrated {
                    "GpuPreference=1;"
                } else {
                    "GpuPreference=2;"
                },
            )?;
        }
        GpuMode::Warp => register_warp(&path, base, &preferences)?,
        GpuMode::Auto => unreachable!(),
    }
    Ok(PathBuf::from(path))
}

#[test]
fn cleans_dxgi_paths() {
    assert_eq!(clean_path(r"\\?\C:\Studio\a.exe"), r"C:\Studio\a.exe");
    assert_eq!(
        clean_path(r"\\?\UNC\server\share\a.exe"),
        r"\\server\share\a.exe"
    );
    assert_eq!(clean_path(r"C:\a.exe"), r"C:\a.exe");
}

#[cfg(test)]
mod tests {
    use super::*;

    #[link(name = "advapi32")]
    extern "system" {
        fn RegDeleteTreeW(root: Handle, path: *const u16) -> i32;
    }

    // Exercise real Win32 registry operations under a private key; DXGI never reads it.
    #[test]
    fn registers_siblings_and_reuses_the_first_warp_slot() -> Result<()> {
        let tag = format!(
            "stud-gpu-test-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)?
                .as_nanos()
        );
        let base = format!(r"Software\{tag}");
        let dir = std::env::temp_dir().join(tag);
        fs::create_dir(&dir)?;
        struct Cleanup<'a>(&'a str, &'a Path);
        impl Drop for Cleanup<'_> {
            fn drop(&mut self) {
                unsafe {
                    RegDeleteTreeW(HKCU, wide(self.0).as_ptr());
                }
                let _ = fs::remove_dir_all(self.1);
            }
        }
        let _cleanup = Cleanup(&base, &dir);
        let exe = dir.join("Studio.exe");
        fs::write(&exe, "original")?;
        let prefs = Key::create(&format!(r"{base}\DirectX\UserGpuPreferences"))?.0;
        let original_path = clean_path(exe.canonicalize()?.to_str().unwrap());
        prefs.set(&original_path, "original preference")?;
        for (mode, suffix, setting) in [
            (GpuMode::Integrated, "igpu", "GpuPreference=1;"),
            (GpuMode::Discrete, "dgpu", "GpuPreference=2;"),
        ] {
            let output = route(&exe, mode, &base)?;
            assert_eq!(
                output.file_name().unwrap().to_str().unwrap(),
                format!("Studio.stud-{suffix}.exe")
            );
            assert_eq!(
                prefs.read(output.to_str().unwrap())?.as_deref(),
                Some(setting)
            );
            assert_eq!(fs::read(output)?, b"original");
        }
        let warp = dir.join("Studio.stud-warp.exe");
        fs::write(&warp, "stale")?;
        let path = clean_path(warp.canonicalize()?.to_str().unwrap());
        prefs.set(&path, "stale preference")?;
        let slot = |n: u8| format!(r"{base}\Direct3D\Application{n}");
        for i in [0, 2] {
            Key::create(&slot(i))?.0.set("Name", "unrelated.exe")?;
        }
        let output = route(&exe, GpuMode::Warp, &base)?;
        assert_eq!(fs::read(&output)?, b"original");
        assert!(prefs.read(&path)?.is_none());
        let first = Key::open(&slot(1), QUERY | SET)?.unwrap();
        assert_eq!(first.read("Name")?.as_deref(), Some(path.as_str()));
        first.set("Name", &path.to_uppercase())?;
        first.set("D3DBehaviors", "stale")?;
        route(&exe, GpuMode::Warp, &base)?;
        assert_eq!(first.read("D3DBehaviors")?.as_deref(), Some("ForceWARP=1;"));
        assert!(Key::open(&slot(3), QUERY)?.is_none());
        assert_eq!(
            prefs.read(&original_path)?.as_deref(),
            Some("original preference")
        );
        Ok(())
    }
}
