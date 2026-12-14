use crate::{
    cli::VideoCommand,
    commands,
    mcp_client::{payload, Client},
    multi, Result,
};
use serde_json::{json, Value};
use std::{
    fs,
    path::{Path, PathBuf},
    thread,
};

struct Capture {
    recording_id: Option<String>,
    status: Option<String>,
    video: Option<String>,
    manifest: Option<String>,
    frame_times: Option<String>,
    warnings: Vec<String>,
    raw: Value,
}

fn decode_json(mut value: Value) -> Value {
    while let Some(parsed) = value
        .as_str()
        .and_then(|text| serde_json::from_str(text).ok())
    {
        value = parsed;
    }
    value
}

fn field<'a>(value: &'a Value, keys: &[&str]) -> Option<&'a str> {
    keys.iter()
        .filter_map(|key| value.get(key).and_then(Value::as_str))
        .find(|text| !text.trim().is_empty())
}

fn artifact(value: &Value, keys: &[&str]) -> Option<String> {
    field(value, keys)
        .or_else(|| {
            ["artifacts", "files", "paths", "outputs"]
                .iter()
                .find_map(|key| field(&value[key], keys))
        })
        .map(str::to_owned)
}

fn warning(value: &Value) -> String {
    value
        .as_str()
        .or_else(|| field(value, &["message", "warning", "text", "code"]))
        .map_or_else(|| value.to_string(), str::to_owned)
}

impl Capture {
    fn parse(response: &Value) -> Self {
        let raw = decode_json(payload(response));
        let mut body = raw.clone();
        let has_capture_fields = |v: &Value| {
            [
                "recording_id",
                "recordingId",
                "status",
                "video",
                "video_path",
                "videoPath",
                "artifacts",
                "files",
                "paths",
                "outputs",
            ]
            .iter()
            .any(|key| v.get(key).is_some())
        };
        while !has_capture_fields(&body) {
            let Some(inner) = ["result", "data"]
                .iter()
                .filter_map(|key| body.get(key))
                .map(|value| decode_json(payload(value)))
                .find(Value::is_object)
            else {
                break;
            };
            body = inner;
        }
        let warnings = ["warnings", "capture_warnings", "captureWarnings"]
            .iter()
            .find_map(|key| match &body[key] {
                Value::Array(items) => Some(items.iter().map(warning).collect()),
                Value::String(text) => Some(vec![text.clone()]),
                _ => None,
            })
            .unwrap_or_default();
        Self {
            recording_id: field(&body, &["recording_id", "recordingId"]).map(str::to_owned),
            status: field(&body, &["status"]).map(str::to_owned),
            video: artifact(&body, &["video", "video_path", "videoPath"]),
            manifest: artifact(&body, &["manifest", "manifest_path", "manifestPath"]),
            frame_times: artifact(
                &body,
                &[
                    "frame_times",
                    "frameTimes",
                    "frame_times_path",
                    "frameTimesPath",
                ],
            ),
            warnings,
            raw,
        }
    }

    fn summary(&self, mut text: String) -> String {
        if let Some(status) = &self.status {
            let status = if status.eq_ignore_ascii_case("partial") {
                "PARTIAL"
            } else {
                status
            };
            text.push_str(&format!(" [{status}]"));
        }
        if let Some(id) = &self.recording_id {
            text.push_str(&format!(" (recording {id})"));
        }
        text
    }

    fn append_warnings(&self, text: &mut String) {
        for warning in &self.warnings {
            text.push_str(&format!("\n  warning: {warning}"));
        }
    }
}

fn copy_video(video: Option<&str>, output: &Path) -> Result<(PathBuf, u64)> {
    let source = Path::new(
        video
            .filter(|path| !path.trim().is_empty())
            .ok_or("video_capture returned no video path for --output")?,
    );
    if !source.is_file() {
        return Err(format!("recorded video file does not exist: {}", source.display()).into());
    }
    let destination = if output.is_dir() {
        output.join(
            source
                .file_name()
                .unwrap_or_else(|| "recording.mp4".as_ref()),
        )
    } else {
        output.to_owned()
    };
    if let Some(parent) = destination
        .parent()
        .filter(|path| !path.as_os_str().is_empty())
    {
        fs::create_dir_all(parent).map_err(|err| {
            format!(
                "could not create output directory {}: {err}",
                parent.display()
            )
        })?;
    }
    let bytes = if fs::canonicalize(&destination).ok().as_ref() == Some(&source.canonicalize()?) {
        source.metadata()?.len()
    } else {
        fs::copy(source, &destination).map_err(|err| {
            format!(
                "could not copy recorded video from {} to {}: {err}",
                source.display(),
                destination.display()
            )
        })?
    };
    Ok((destination, bytes))
}

fn capture(client: &mut Client, id: &str, is_start: bool) -> Result<Capture> {
    let response = client.call(
        "video_capture",
        json!({"studio_id": id, "datamodel_type": "Client", "is_start": is_start}),
    )?;
    Ok(Capture::parse(&response))
}

pub(crate) fn run(client: &mut Client, id: &str, action: &VideoCommand) -> Result<(Value, String)> {
    let (timeout, output, duration) = match action {
        VideoCommand::Start { timeout } => (*timeout, None, None),
        VideoCommand::Stop { timeout, output } => (*timeout, output.as_deref(), None),
        VideoCommand::Record {
            timeout,
            output,
            duration,
        } => (*timeout, output.as_deref(), Some(*duration)),
    };
    if let Some(timeout) = timeout {
        client.timeout = timeout;
    }
    if !commands::available(&commands::state(client, id)?, "Client") {
        let hint = if matches!(multi::role_for_studio(id), Some(("Server", _))) {
            "The selected Studio is the multi-client Server. Target a client with -s client:1."
        } else {
            "Run stud play or target a stud multi client with -s client:1."
        };
        return Err(format!("video capture requires an active Client playtest. {hint}").into());
    }
    if matches!(action, VideoCommand::Start { .. }) {
        let capture = capture(client, id, true)?;
        let mut text = capture.summary("started video recording".into());
        capture.append_warnings(&mut text);
        return Ok((
            json!({
                "studio_id": id,
                "action": "start",
                "recording_id": capture.recording_id,
                "status": capture.status,
                "warnings": capture.warnings,
                "raw": capture.raw,
            }),
            text,
        ));
    }
    if let Some(duration) = duration {
        capture(client, id, true)?;
        thread::sleep(duration);
    }
    let capture = capture(client, id, false)?;
    let mut report = json!({
        "studio_id": id,
        "recording_id": capture.recording_id,
        "status": capture.status,
        "video": capture.video,
        "manifest": capture.manifest,
        "frame_times": capture.frame_times,
        "warnings": capture.warnings,
        "raw": capture.raw,
    });
    let mut text = if let Some(output) = output {
        let (destination, bytes) = copy_video(capture.video.as_deref(), output)?;
        report["output"] = json!(destination.to_string_lossy());
        report["bytes"] = json!(bytes);
        capture.summary(format!(
            "saved {} ({:.1} KiB)",
            destination.display(),
            bytes as f64 / 1024.0
        ))
    } else {
        if let Some(metadata) = capture
            .video
            .as_ref()
            .and_then(|path| fs::metadata(path).ok())
        {
            if metadata.is_file() {
                report["bytes"] = json!(metadata.len());
            }
        }
        let mut text = capture.summary("stopped video recording".into());
        for (name, path) in [
            ("video", &capture.video),
            ("manifest", &capture.manifest),
            ("frame times", &capture.frame_times),
        ] {
            if let Some(path) = path {
                text.push_str(&format!("\n  {name}: {path}"));
            }
        }
        text
    };
    if let Some(duration) = duration {
        let millis = duration.as_millis() as u64;
        report["duration_ms"] = json!(millis);
        text.push_str(&format!("\n  duration: {millis}ms"));
    }
    capture.append_warnings(&mut text);
    Ok((report, text))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::{SystemTime, UNIX_EPOCH};

    #[test]
    fn parses_flat_capture_and_preserves_raw_metadata() {
        let raw = json!({
            "recording_id": "rec-1",
            "status": "completed",
            "video": "capture.mp4",
            "manifest": "manifest.json",
            "frame_times": "frame_times.json",
            "warnings": ["dropped a frame"],
            "extra": {"frames": 10},
        });
        let parsed = Capture::parse(&json!({"structuredContent": raw}));
        assert_eq!(parsed.recording_id.as_deref(), Some("rec-1"));
        assert_eq!(parsed.status.as_deref(), Some("completed"));
        assert_eq!(parsed.video.as_deref(), Some("capture.mp4"));
        assert_eq!(parsed.manifest.as_deref(), Some("manifest.json"));
        assert_eq!(parsed.frame_times.as_deref(), Some("frame_times.json"));
        assert_eq!(parsed.warnings, ["dropped a frame"]);
        assert_eq!(parsed.raw, raw);
    }

    #[test]
    fn parses_nested_artifacts_and_optional_warnings() {
        for container in ["artifacts", "files", "paths", "outputs"] {
            let mut raw = json!({"status": "completed", "warnings": null});
            raw[container] = json!({
                "video": "capture.mp4",
                "manifest": "manifest.json",
                "frame_times": "frame_times.json",
            });
            let parsed = Capture::parse(&raw);
            assert_eq!(parsed.video.as_deref(), Some("capture.mp4"));
            assert_eq!(parsed.manifest.as_deref(), Some("manifest.json"));
            assert_eq!(parsed.frame_times.as_deref(), Some("frame_times.json"));
            assert!(parsed.warnings.is_empty());
        }
        let parsed = Capture::parse(&json!({"capture_warnings": "encoder stopped"}));
        assert_eq!(parsed.warnings, ["encoder stopped"]);
        assert!(Capture::parse(&json!({})).warnings.is_empty());
    }

    #[test]
    fn parses_stringified_mcp_text_and_camel_case_fields() {
        let body = json!({
            "recordingId": "rec-2",
            "status": "partial",
            "videoPath": "capture.mp4",
            "manifestPath": "manifest.json",
            "frameTimesPath": "frame_times.json",
            "captureWarnings": [
                {"message": "message"},
                {"warning": "warning"},
                {"text": "text"},
                {"code": "code"},
                {"count": 3},
            ],
        });
        let raw = json!({"result": {"data": body.to_string()}, "version": 2});
        let response =
            json!({"content": [{"type": "text", "text": json!(raw.to_string()).to_string()}]});
        let parsed = Capture::parse(&response);
        assert_eq!(parsed.recording_id.as_deref(), Some("rec-2"));
        assert_eq!(parsed.status.as_deref(), Some("partial"));
        assert_eq!(parsed.video.as_deref(), Some("capture.mp4"));
        assert_eq!(parsed.manifest.as_deref(), Some("manifest.json"));
        assert_eq!(parsed.frame_times.as_deref(), Some("frame_times.json"));
        assert_eq!(
            parsed.warnings,
            ["message", "warning", "text", "code", r#"{"count":3}"#]
        );
        assert_eq!(parsed.raw, raw);
    }

    #[test]
    fn parses_real_studiomcp_start_string_and_nested_stop_without_shadowing_extra_data() {
        let start = Capture::parse(&json!({"content": [{"type": "text", "text": "Success"}]}));
        assert_eq!(start.recording_id, None);
        assert_eq!(start.status, None);
        assert!(start.warnings.is_empty());
        assert_eq!(start.raw, json!("Success"));

        let stop_body = json!({
            "recording_id": "wob-57568000000",
            "status": "completed",
            "artifacts": {
                "video": "C:\\tmp\\wob-57568000000.mp4",
                "manifest": "C:\\tmp\\manifest.json",
                "frame_times": "C:\\tmp\\pts.json",
            },
            "warnings": [],
            "data": {"extra": true},
        });
        let stop = Capture::parse(&json!({
            "content": [{"type": "text", "text": stop_body.to_string()}]
        }));
        assert_eq!(stop.recording_id.as_deref(), Some("wob-57568000000"));
        assert_eq!(stop.status.as_deref(), Some("completed"));
        assert_eq!(stop.video.as_deref(), Some("C:\\tmp\\wob-57568000000.mp4"));
        assert_eq!(stop.manifest.as_deref(), Some("C:\\tmp\\manifest.json"));
        assert_eq!(stop.frame_times.as_deref(), Some("C:\\tmp\\pts.json"));
        assert!(stop.warnings.is_empty());
        assert_eq!(stop.raw, stop_body);
    }

    struct TempDir(PathBuf);

    impl TempDir {
        fn new() -> Self {
            let now = SystemTime::now().duration_since(UNIX_EPOCH).unwrap();
            let path = std::env::temp_dir().join(format!(
                "stud-video-test-{}-{}",
                std::process::id(),
                now.as_nanos()
            ));
            fs::create_dir(&path).unwrap();
            Self(path)
        }
    }

    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn copy_rejects_absent_video_paths_and_files() {
        let temp = TempDir::new();
        let output = temp.0.join("nested/clip.mp4");
        for video in [None, Some(""), Some("  ")] {
            assert!(copy_video(video, &output)
                .unwrap_err()
                .to_string()
                .contains("no video path"));
        }
        let missing = temp.0.join("missing.mp4");
        let error = copy_video(missing.to_str(), &output)
            .unwrap_err()
            .to_string();
        assert!(
            error.contains("recorded video file does not exist"),
            "{error}"
        );
        assert!(!temp.0.join("nested").exists());
    }

    #[test]
    fn copy_creates_parents_preserves_names_and_avoids_copying_onto_source() {
        let temp = TempDir::new();
        let source = temp.0.join("studio.mp4");
        fs::write(&source, b"clip").unwrap();
        let directory = temp.0.join("existing");
        fs::create_dir(&directory).unwrap();
        let in_directory = directory.join("studio.mp4");
        let nested = temp.0.join("new/subdir/clip.mp4");
        for (output, expected) in [
            (directory, in_directory),
            (nested.clone(), nested),
            (temp.0.join("./studio.mp4"), temp.0.join("./studio.mp4")),
        ] {
            let (destination, bytes) = copy_video(source.to_str(), &output).unwrap();
            assert_eq!(destination, expected);
            assert_eq!(bytes, 4);
            assert_eq!(fs::read(destination).unwrap(), b"clip");
        }
    }
}
