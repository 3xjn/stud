use crate::Result;
use std::path::Path;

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
pub fn ensure_qpa_plugin_dir() -> Result<std::path::PathBuf> {
    use sha2::{Digest, Sha256};
    use std::{
        fs,
        io::Write,
        sync::atomic::{AtomicU64, Ordering},
    };
    static SEQUENCE: AtomicU64 = AtomicU64::new(0);
    let hash = format!("{:x}", Sha256::digest(QPA_DLL_BYTES));
    let dir = std::env::temp_dir()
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

#[cfg(test)]
mod tests {
    use super::*;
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
