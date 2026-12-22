use crate::Result;
use clap::ValueEnum;
use serde::{Deserialize, Serialize};
use std::{
    env,
    path::{Path, PathBuf},
};

/// Minimum Roblox Studio version supporting official `--headless` MCP mode (`ZHeadlessDaemon` EAP).
pub const MIN_NATIVE_VERSION: (u32, u32, u32, u32) = (0, 752, 400, 7521754);

#[derive(Copy, Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Backend {
    Native,
    Qpa,
}

impl Backend {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Native => "native",
            Self::Qpa => "qpa",
        }
    }
}

#[derive(ValueEnum, Copy, Clone, Debug, Default, PartialEq, Eq)]
pub enum BackendChoice {
    #[default]
    Auto,
    Native,
    Qpa,
}

/// Strips Windows verbatim path prefixes (`\\?\` / `\\?\UNC\`) that Studio CLI flags can reject.
pub fn clean_path(path: &Path) -> PathBuf {
    #[cfg(windows)]
    {
        let s = path.to_string_lossy();
        if let Some(rest) = s.strip_prefix(r"\\?\UNC\") {
            return PathBuf::from(format!(r"\\{rest}"));
        }
        if let Some(rest) = s.strip_prefix(r"\\?\") {
            return PathBuf::from(rest);
        }
    }
    path.to_path_buf()
}

pub fn parse_version(raw: &str) -> Option<(u32, u32, u32, u32)> {
    let parts: Vec<u32> = raw
        .split(['.', ','])
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(|s| s.parse::<u32>().ok())
        .collect::<Option<Vec<_>>>()?;
    if parts.len() != 4 {
        return None;
    }
    Some((parts[0], parts[1], parts[2], parts[3]))
}

pub fn format_version(v: (u32, u32, u32, u32)) -> String {
    format!("{}.{}.{}.{}", v.0, v.1, v.2, v.3)
}

/// Reads Roblox Studio's full 4-part version string.
/// On Windows, reads string `FileVersion` (not `VS_FIXEDFILEINFO`, which truncates build numbers > 65535).
pub fn studio_version(exe: &Path) -> Option<String> {
    if env::var_os("STUD_MOCK_ROOT").is_some() {
        if let Ok(mock) = env::var("STUD_MOCK_STUDIO_VERSION") {
            let trimmed = mock.trim();
            if !trimmed.is_empty() {
                return parse_version(trimmed)
                    .map(format_version)
                    .or_else(|| Some(trimmed.to_owned()));
            }
        }
    }
    #[cfg(windows)]
    {
        win32_file_version(exe).map(|s| parse_version(&s).map(format_version).unwrap_or(s))
    }
    #[cfg(target_os = "macos")]
    {
        // Contents/MacOS/RobloxStudio -> Contents/Info.plist
        let plist = exe.parent()?.parent()?.join("Info.plist");
        let xml = std::fs::read_to_string(plist).ok()?;
        let raw = plist_string(&xml, "CFBundleShortVersionString")
            .or_else(|| plist_string(&xml, "CFBundleVersion"))?;
        Some(parse_version(&raw).map(format_version).unwrap_or(raw))
    }
    #[cfg(not(any(windows, target_os = "macos")))]
    {
        let _ = exe;
        None
    }
}

#[cfg(any(target_os = "macos", test))]
fn plist_string(xml: &str, key: &str) -> Option<String> {
    let needle = format!("<key>{key}</key>");
    let after = xml.split_once(&needle)?.1;
    let start = after.split_once("<string>")?.1;
    let value = start.split_once("</string>")?.0.trim();
    (!value.is_empty()).then(|| value.to_owned())
}

#[cfg(windows)]
fn win32_file_version(exe: &Path) -> Option<String> {
    use std::{ffi::c_void, os::windows::ffi::OsStrExt, ptr};

    #[link(name = "version")]
    extern "system" {
        fn GetFileVersionInfoSizeW(lptstr_filename: *const u16, lpdw_handle: *mut u32) -> u32;
        fn GetFileVersionInfoW(
            lptstr_filename: *const u16,
            dw_handle: u32,
            dw_len: u32,
            lp_data: *mut c_void,
        ) -> i32;
        fn VerQueryValueW(
            p_block: *const c_void,
            lp_sub_block: *const u16,
            lplp_buffer: *mut *mut c_void,
            pu_len: *mut u32,
        ) -> i32;
    }

    fn wide(s: &str) -> Vec<u16> {
        s.encode_utf16().chain([0]).collect()
    }
    unsafe fn query_string(buf: &[u8], sub: &str) -> Option<String> {
        let key = wide(sub);
        let mut ptr_out: *mut c_void = ptr::null_mut();
        let mut len = 0u32;
        if VerQueryValueW(buf.as_ptr().cast(), key.as_ptr(), &mut ptr_out, &mut len) == 0
            || ptr_out.is_null()
            || len == 0
        {
            return None;
        }
        let slice = std::slice::from_raw_parts(ptr_out.cast::<u16>(), len as usize);
        let end = slice.iter().position(|&c| c == 0).unwrap_or(slice.len());
        let text = String::from_utf16_lossy(&slice[..end]).trim().to_owned();
        (!text.is_empty()).then_some(text)
    }

    let path: Vec<u16> = exe.as_os_str().encode_wide().chain([0]).collect();
    let mut handle = 0u32;
    let size = unsafe { GetFileVersionInfoSizeW(path.as_ptr(), &mut handle) };
    if size == 0 {
        return None;
    }
    let mut buf = vec![0u8; size as usize];
    if unsafe { GetFileVersionInfoW(path.as_ptr(), 0, size, buf.as_mut_ptr().cast()) } == 0 {
        return None;
    }
    let mut prefixes = Vec::new();
    unsafe {
        let trans = wide(r"\VarFileInfo\Translation");
        let mut ptr_out: *mut c_void = ptr::null_mut();
        let mut len = 0u32;
        if VerQueryValueW(buf.as_ptr().cast(), trans.as_ptr(), &mut ptr_out, &mut len) != 0
            && !ptr_out.is_null()
            && len >= 4
        {
            let pairs = std::slice::from_raw_parts(ptr_out.cast::<u16>(), 2);
            prefixes.push(format!("{:04X}{:04X}", pairs[0], pairs[1]));
        }
    }
    prefixes.push("040904B0".into());
    prefixes.push("040904E4".into());
    for lang in prefixes {
        for field in ["FileVersion", "ProductVersion"] {
            if let Some(val) = unsafe { query_string(&buf, &format!(r"\StringFileInfo\{lang}\{field}")) } {
                return Some(val);
            }
        }
    }
    None
}

fn env_backend_choice() -> Result<BackendChoice> {
    match env::var("STUD_HEADLESS_BACKEND") {
        Ok(raw) => match raw.trim().to_ascii_lowercase().as_str() {
            "" | "auto" => Ok(BackendChoice::Auto),
            "native" => Ok(BackendChoice::Native),
            "qpa" | "legacy" => Ok(BackendChoice::Qpa),
            other => Err(format!(
                "invalid STUD_HEADLESS_BACKEND={other:?}; expected auto, native, or qpa"
            )
            .into()),
        },
        Err(_) => Ok(BackendChoice::Auto),
    }
}

pub fn resolve_backend(
    studio_exe: Option<&Path>,
    choice: BackendChoice,
    has_viewport: bool,
) -> Result<Backend> {
    let effective = match choice {
        BackendChoice::Auto => env_backend_choice()?,
        explicit => explicit,
    };
    resolve_backend_with_version(
        effective,
        studio_exe.and_then(studio_version).as_deref(),
        has_viewport,
    )
}

fn resolve_backend_with_version(
    choice: BackendChoice,
    version: Option<&str>,
    has_viewport: bool,
) -> Result<Backend> {
    match choice {
        BackendChoice::Native => {
            if has_viewport {
                return Err(
                    "official headless Studio currently fixes the viewport to 1920x1080; omit --viewport or pass --headless-backend qpa"
                        .into(),
                );
            }
            Ok(Backend::Native)
        }
        BackendChoice::Qpa => Ok(Backend::Qpa),
        BackendChoice::Auto => {
            // Official headless Studio ignores custom viewport sizes (always 1920x1080).
            if has_viewport {
                return Ok(Backend::Qpa);
            }
            let supported = version
                .and_then(parse_version)
                .is_some_and(|v| v >= MIN_NATIVE_VERSION);
            Ok(if supported {
                Backend::Native
            } else {
                Backend::Qpa
            })
        }
    }
}

/// Exact command-line arguments for official headless Studio (`--headless`).
/// Validates local place files before spawning because Studio silently opens an empty place for missing paths.
pub fn native_args(place: Option<&Path>, place_id: Option<u64>) -> Result<Vec<String>> {
    if place.is_some() && place_id.is_some() {
        return Err("cannot specify both a local place file and --place-id".into());
    }
    if let Some(id) = place_id {
        if id == 0 {
            return Err("--place-id must be positive".into());
        }
        return Ok(vec!["-placeId".into(), id.to_string(), "--headless".into()]);
    }
    if let Some(path) = place {
        if !path.is_file() {
            return Err(format!(
                "place file does not exist: {} (refusing to launch --headless, which silently opens an empty place)",
                path.display()
            )
            .into());
        }
        let abs = clean_path(&path.canonicalize()?);
        return Ok(vec![
            "-localPlaceFile".into(),
            abs.to_string_lossy().into_owned(),
            "--headless".into(),
        ]);
    }
    Ok(vec!["--headless".into()])
}

pub fn parse_viewport(spec: &str) -> Result<(u32, u32)> {
    let dims = spec
        .split_once(['x', 'X', '*'])
        .and_then(|(w, h)| Some((w.trim().parse::<u32>().ok()?, h.trim().parse::<u32>().ok()?)));
    dims.filter(|(w, h)| (64..=7680).contains(w) && (64..=4320).contains(h))
        .ok_or_else(|| {
            format!("invalid viewport {spec:?}; expected WxH from 64x64 to 7680x4320").into()
        })
}

#[cfg(windows)]
const QPA_DLL_BYTES: &[u8] = include_bytes!(concat!(env!("OUT_DIR"), "/qwindows.dll"));

#[cfg(windows)]
pub fn ensure_qpa_plugin_dir() -> Result<PathBuf> {
    use sha2::{Digest, Sha256};
    use std::{
        fs,
        io::Write,
        sync::atomic::{AtomicU64, Ordering},
    };
    static SEQUENCE: AtomicU64 = AtomicU64::new(0);
    let hash = format!("{:x}", Sha256::digest(QPA_DLL_BYTES));
    let dir = env::temp_dir()
        .join(format!("stud-qpa-{}", &hash[..12]))
        .join("platforms");
    fs::create_dir_all(&dir)?;
    let target = dir.join("qwindows.dll");
    let matches = || fs::read(&target).is_ok_and(|bytes| bytes == QPA_DLL_BYTES);
    if !matches() {
        let tmp = dir.join(format!(
            "qwindows.dll.tmp-{}-{}",
            std::process::id(),
            SEQUENCE.fetch_add(1, Ordering::Relaxed)
        ));
        let mut file = fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&tmp)?;
        let result = file.write_all(QPA_DLL_BYTES);
        drop(file);
        if let Err(e) = result.and_then(|_| fs::rename(&tmp, &target)) {
            let _ = fs::remove_file(tmp);
            if !matches() {
                return Err(e.into());
            }
        }
    }
    Ok(dir)
}

pub fn env_overrides(
    studio_exe: &Path,
    no_graphics: bool,
    viewport: Option<(u32, u32)>,
) -> Result<Vec<(String, String)>> {
    let (w, h) = viewport.unwrap_or((1280, 720));
    let base = vec![
        ("STUD_HEADLESS".into(), "1".into()),
        (
            "STUD_HEADLESS_NO_GRAPHICS".into(),
            u8::from(no_graphics).to_string(),
        ),
        ("STUD_HEADLESS_SIZE".into(), format!("{w}x{h}")),
    ];
    #[cfg(windows)]
    {
        let mut env = base;
        env.push((
            "QT_QPA_PLATFORM_PLUGIN_PATH".into(),
            ensure_qpa_plugin_dir()?.display().to_string(),
        ));
        if let Some(parent) = studio_exe.parent() {
            env.push((
                "STUD_REAL_QWINDOWS_DLL".into(),
                parent
                    .join("Plugins/Qt5/platforms/qwindows.dll")
                    .display()
                    .to_string(),
            ));
        }
        Ok(env)
    }
    #[cfg(not(windows))]
    {
        let _ = studio_exe;
        if cfg!(target_os = "linux") && no_graphics {
            let mut env = base;
            env.push(("QT_QPA_PLATFORM".into(), "offscreen".into()));
            return Ok(env);
        }
        Ok(base)
    }
}

pub fn capability_status() -> &'static str {
    if cfg!(windows) {
        "qpa-embedded"
    } else if cfg!(target_os = "macos") {
        "process-background"
    } else {
        "offscreen-env"
    }
}

pub fn capability_status_for(studio_exe: Option<&Path>) -> &'static str {
    if matches!(
        resolve_backend(studio_exe, BackendChoice::Auto, false),
        Ok(Backend::Native)
    ) {
        "native-headless"
    } else {
        capability_status()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn parses_studio_versions_and_routes_backends() {
        assert_eq!(parse_version("0, 751, 0, 7511598"), Some((0, 751, 0, 7511598)));
        assert_eq!(
            parse_version("0.752.400.7521754"),
            Some((0, 752, 400, 7521754))
        );
        assert_eq!(parse_version("0.752.400"), None);
        assert_eq!(parse_version("bad"), None);

        assert_eq!(
            resolve_backend_with_version(BackendChoice::Auto, Some("0.751.0.7511598"), false)
                .unwrap(),
            Backend::Qpa
        );
        assert_eq!(
            resolve_backend_with_version(BackendChoice::Auto, Some("0.752.400.7521754"), false)
                .unwrap(),
            Backend::Native
        );
        assert_eq!(
            resolve_backend_with_version(BackendChoice::Auto, Some("0.752.400.7521754"), true)
                .unwrap(),
            Backend::Qpa
        );
        assert_eq!(
            resolve_backend_with_version(BackendChoice::Native, Some("0.751.0.7511598"), false)
                .unwrap(),
            Backend::Native
        );
        assert!(
            resolve_backend_with_version(BackendChoice::Native, Some("0.752.400.7521754"), true)
                .is_err()
        );
        assert_eq!(
            resolve_backend_with_version(BackendChoice::Qpa, Some("0.752.400.7521754"), false)
                .unwrap(),
            Backend::Qpa
        );
        assert_eq!(
            plist_string(
                "<dict><key>CFBundleShortVersionString</key>\n<string>0.752.400.7521754</string></dict>",
                "CFBundleShortVersionString"
            )
            .as_deref(),
            Some("0.752.400.7521754")
        );
    }

    #[test]
    fn native_args_validate_inputs() {
        assert_eq!(native_args(None, None).unwrap(), ["--headless"]);
        assert_eq!(
            native_args(None, Some(12345)).unwrap(),
            ["-placeId", "12345", "--headless"]
        );
        assert!(native_args(None, Some(0)).is_err());
        assert!(native_args(Some(Path::new("nope-missing.rbxl")), None).is_err());
        assert!(native_args(Some(Path::new("a.rbxl")), Some(1)).is_err());
        let tmp = env::temp_dir().join(format!("stud-native-args-{}.rbxl", std::process::id()));
        std::fs::write(&tmp, b"").unwrap();
        let args = native_args(Some(&tmp), None).unwrap();
        let _ = std::fs::remove_file(&tmp);
        assert_eq!(args.len(), 3);
        assert_eq!(args[0], "-localPlaceFile");
        assert_eq!(args[2], "--headless");
        assert!(!args[1].starts_with(r"\\?\"));
    }

    #[test]
    fn viewport_bounds_and_separators() {
        for (s, dims) in [
            ("64*64", (64, 64)),
            ("7680X4320", (7680, 4320)),
            ("1280x720", (1280, 720)),
        ] {
            assert_eq!(parse_viewport(s).unwrap(), dims);
        }
        for s in [
            "",
            "1280",
            "63x720",
            "1280x63",
            "7681x720",
            "1280x4321",
            "1x2x3",
            "x720",
            "-100x100",
        ] {
            assert!(parse_viewport(s).is_err(), "{s}");
        }
    }
    #[test]
    #[cfg(windows)]
    fn extracted_qpa_plugin() {
        let dir = ensure_qpa_plugin_dir().unwrap();
        let bytes = std::fs::read(dir.join("qwindows.dll")).unwrap();
        assert_eq!(bytes, QPA_DLL_BYTES);
        for magic in [b".qtmetad".as_slice(), b"QTMETADATA !"] {
            assert!(bytes.windows(magic.len()).any(|v| v == magic));
        }
        assert_eq!(ensure_qpa_plugin_dir().unwrap(), dir);
    }
}
