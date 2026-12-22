use std::collections::VecDeque;
use std::io::{BufRead, BufReader, Write};
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

use crate::error::{Error, Result};

const HISTORY: usize = 240;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct FrameSample {
    pub frame: u64,
    pub unix_ms: u64,
    pub frame_ms: f32,
    pub ui_ms: f32,
    pub fps: f32,
    pub predicted_dt_ms: f32,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct TimingSummary {
    pub frames: usize,
    pub fps_now: f32,
    pub fps_avg: f32,
    pub fps_min: f32,
    pub fps_max: f32,
    pub frame_ms_avg: f32,
    pub frame_ms_p95: f32,
    pub ui_ms_avg: f32,
    pub ui_ms_max: f32,
    pub slow_frames: usize,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct GuiSnapshot {
    pub status: String,
    pub busy: bool,
    pub tab: String,
    pub query: String,
    pub selected_device: Option<String>,
    pub selected_archive: Option<String>,
    pub device_online: bool,
    pub device_model: Option<String>,
    pub device_firmware: Option<String>,
    pub device_recordings: usize,
    pub catalog_len: usize,
    pub prefs_open: bool,
    pub overlay: bool,
    pub window: [f32; 2],
    pub pixels_per_point: f32,
    #[serde(default)]
    pub timeline_marks: usize,
    #[serde(default)]
    pub recording_pane: String,
    #[serde(default)]
    pub memo_pane: String,
    #[serde(default)]
    pub language: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ScreenshotPng {
    pub width: usize,
    pub height: usize,
    pub png_base64: String,
}

#[derive(Default)]
struct HubState {
    running: bool,
    overlay: bool,
    snapshot: GuiSnapshot,
    frames: VecDeque<FrameSample>,
    screenshot: Option<ScreenshotPng>,
    screenshot_error: Option<String>,
    screenshot_requested: bool,
    waker: Option<Box<dyn Fn() + Send>>,
}

#[derive(Clone, Default)]
pub struct DebugHub {
    inner: Arc<Mutex<HubState>>,
    screenshot_ready: Arc<AtomicBool>,
}

impl DebugHub {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn set_running(&self, running: bool) {
        self.inner.lock().expect("debug hub").running = running;
    }

    pub fn set_waker(&self, waker: impl Fn() + Send + 'static) {
        self.inner.lock().expect("debug hub").waker = Some(Box::new(waker));
    }

    pub fn wake(&self) {
        if let Some(waker) = self.inner.lock().expect("debug hub").waker.as_ref() {
            waker();
        }
    }

    pub fn overlay_enabled(&self) -> bool {
        self.inner.lock().expect("debug hub").overlay
    }

    pub fn set_overlay(&self, enabled: bool) {
        let mut state = self.inner.lock().expect("debug hub");
        state.overlay = enabled;
        state.snapshot.overlay = enabled;
    }

    pub fn publish_snapshot(&self, snapshot: GuiSnapshot) {
        self.inner.lock().expect("debug hub").snapshot = snapshot;
    }

    pub fn record_frame(&self, sample: FrameSample) {
        let mut state = self.inner.lock().expect("debug hub");
        if state.frames.len() == HISTORY {
            state.frames.pop_front();
        }
        state.frames.push_back(sample);
    }

    pub fn take_screenshot_request(&self) -> bool {
        let mut state = self.inner.lock().expect("debug hub");
        let requested = state.screenshot_requested;
        state.screenshot_requested = false;
        requested
    }

    pub fn store_screenshot(&self, screenshot: ScreenshotPng) {
        let mut state = self.inner.lock().expect("debug hub");
        state.screenshot = Some(screenshot);
        state.screenshot_error = None;
        self.screenshot_ready.store(true, Ordering::SeqCst);
    }

    pub fn store_screenshot_error(&self, error: String) {
        let mut state = self.inner.lock().expect("debug hub");
        state.screenshot_error = Some(error);
        self.screenshot_ready.store(true, Ordering::SeqCst);
    }

    pub fn snapshot(&self) -> GuiSnapshot {
        self.inner.lock().expect("debug hub").snapshot.clone()
    }

    pub fn frames(&self, limit: usize) -> Vec<FrameSample> {
        let state = self.inner.lock().expect("debug hub");
        state
            .frames
            .iter()
            .rev()
            .take(limit)
            .cloned()
            .collect::<Vec<_>>()
            .into_iter()
            .rev()
            .collect()
    }

    pub fn summary(&self) -> TimingSummary {
        summarize(&self.frames(HISTORY))
    }

    fn request_screenshot(&self) {
        let mut state = self.inner.lock().expect("debug hub");
        state.screenshot_requested = true;
        state.screenshot = None;
        state.screenshot_error = None;
        self.screenshot_ready.store(false, Ordering::SeqCst);
    }

    fn wait_screenshot(&self, timeout: Duration) -> Result<ScreenshotPng> {
        let start = Instant::now();
        while start.elapsed() < timeout {
            if self.screenshot_ready.load(Ordering::SeqCst) {
                let state = self.inner.lock().expect("debug hub");
                if let Some(error) = &state.screenshot_error {
                    return Err(Error::Message(error.clone()));
                }
                if let Some(shot) = &state.screenshot {
                    return Ok(shot.clone());
                }
            }
            thread::sleep(Duration::from_millis(16));
        }
        Err(Error::Message(
            "timed out waiting for a GUI screenshot; is the window visible?".into(),
        ))
    }
}

pub fn socket_path() -> PathBuf {
    if let Ok(path) = std::env::var("PLAUD_DEBUG_SOCK") {
        return PathBuf::from(path);
    }
    if let Ok(runtime) = std::env::var("XDG_RUNTIME_DIR") {
        return PathBuf::from(runtime).join("plaud-decode-gui.sock");
    }
    std::env::temp_dir().join("plaud-decode-gui.sock")
}

pub fn start_server(hub: DebugHub) -> Result<PathBuf> {
    let path = socket_path();
    if path.exists() {
        let _ = std::fs::remove_file(&path);
    }
    let listener = UnixListener::bind(&path)
        .map_err(|err| Error::Message(format!("debug socket {}: {err}", path.display())))?;
    listener
        .set_nonblocking(false)
        .map_err(|err| Error::Message(format!("debug socket: {err}")))?;
    hub.set_running(true);
    thread::Builder::new()
        .name("plaud-debug".into())
        .spawn(move || {
            for stream in listener.incoming() {
                match stream {
                    Ok(stream) => {
                        let hub = hub.clone();
                        thread::spawn(move || {
                            let _ = handle_client(stream, hub);
                        });
                    }
                    Err(_) => break,
                }
            }
        })
        .map_err(|err| Error::Message(format!("debug thread: {err}")))?;
    Ok(path)
}

pub fn request(method: &str, params: Value) -> Result<Value> {
    let path = socket_path();
    let mut stream = UnixStream::connect(&path).map_err(|err| {
        Error::Message(format!(
            "GUI debug socket {} is not available ({err}). Start `plaud gui` first.",
            path.display()
        ))
    })?;
    let payload = json!({ "method": method, "params": params });
    writeln!(stream, "{payload}")?;
    let mut reader = BufReader::new(stream);
    let mut line = String::new();
    reader.read_line(&mut line)?;
    let value: Value = serde_json::from_str(line.trim())?;
    if let Some(error) = value.get("error").and_then(Value::as_str) {
        return Err(Error::Message(error.to_string()));
    }
    Ok(value.get("result").cloned().unwrap_or(Value::Null))
}

fn handle_client(stream: UnixStream, hub: DebugHub) -> Result<()> {
    let mut reader = BufReader::new(stream.try_clone()?);
    let mut line = String::new();
    reader.read_line(&mut line)?;
    let request: Value = serde_json::from_str(line.trim())?;
    let method = request
        .get("method")
        .and_then(Value::as_str)
        .unwrap_or_default();
    let params = request.get("params").cloned().unwrap_or(Value::Null);
    let result = dispatch(&hub, method, params);
    let mut stream = stream;
    match result {
        Ok(value) => writeln!(stream, "{}", json!({ "result": value }))?,
        Err(err) => writeln!(stream, "{}", json!({ "error": err.to_string() }))?,
    }
    Ok(())
}

fn dispatch(hub: &DebugHub, method: &str, params: Value) -> Result<Value> {
    match method {
        "status" => {
            hub.wake();
            Ok(json!({
                "running": hub.inner.lock().expect("debug hub").running,
                "socket": socket_path(),
                "overlay": hub.overlay_enabled(),
                "summary": hub.summary(),
                "snapshot": hub.snapshot(),
            }))
        }
        "inspect" => {
            hub.wake();
            Ok(serde_json::to_value(hub.snapshot())?)
        }
        "metrics" => {
            hub.wake();
            let limit = params.get("limit").and_then(Value::as_u64).unwrap_or(120) as usize;
            Ok(json!({
                "summary": hub.summary(),
                "frames": hub.frames(limit),
            }))
        }
        "overlay" => {
            let enabled = params
                .get("enabled")
                .and_then(Value::as_bool)
                .unwrap_or(true);
            hub.set_overlay(enabled);
            hub.wake();
            Ok(json!({ "overlay": enabled }))
        }
        "screenshot" => {
            hub.request_screenshot();
            hub.wake();
            let shot = hub.wait_screenshot(Duration::from_secs(3))?;
            Ok(serde_json::to_value(shot)?)
        }
        other => Err(Error::Message(format!("unknown debug method {other}"))),
    }
}

pub fn summarize(frames: &[FrameSample]) -> TimingSummary {
    if frames.is_empty() {
        return TimingSummary::default();
    }
    let mut fps: Vec<f32> = frames.iter().map(|f| f.fps).collect();
    let mut frame_ms: Vec<f32> = frames.iter().map(|f| f.frame_ms).collect();
    fps.sort_by(|a, b| a.partial_cmp(b).unwrap_or(std::cmp::Ordering::Equal));
    frame_ms.sort_by(|a, b| a.partial_cmp(b).unwrap_or(std::cmp::Ordering::Equal));
    let fps_avg = frames.iter().map(|f| f.fps).sum::<f32>() / frames.len() as f32;
    let frame_avg = frames.iter().map(|f| f.frame_ms).sum::<f32>() / frames.len() as f32;
    let ui_avg = frames.iter().map(|f| f.ui_ms).sum::<f32>() / frames.len() as f32;
    let ui_max = frames.iter().map(|f| f.ui_ms).fold(0.0, f32::max);
    let p95_idx = ((frames.len() as f32 - 1.0) * 0.95).round() as usize;
    TimingSummary {
        frames: frames.len(),
        fps_now: frames.last().map(|f| f.fps).unwrap_or(0.0),
        fps_avg,
        fps_min: *fps.first().unwrap_or(&0.0),
        fps_max: *fps.last().unwrap_or(&0.0),
        frame_ms_avg: frame_avg,
        frame_ms_p95: frame_ms[p95_idx.min(frame_ms.len() - 1)],
        ui_ms_avg: ui_avg,
        ui_ms_max: ui_max,
        slow_frames: frames.iter().filter(|f| f.frame_ms > 20.0).count(),
    }
}

pub fn now_unix_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

pub fn encode_base64(bytes: &[u8]) -> String {
    const TABLE: &[u8] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::new();
    for chunk in bytes.chunks(3) {
        let a = chunk[0] as u32;
        let b = chunk.get(1).copied().unwrap_or(0) as u32;
        let c = chunk.get(2).copied().unwrap_or(0) as u32;
        let triple = (a << 16) | (b << 8) | c;
        out.push(TABLE[((triple >> 18) & 63) as usize] as char);
        out.push(TABLE[((triple >> 12) & 63) as usize] as char);
        if chunk.len() > 1 {
            out.push(TABLE[((triple >> 6) & 63) as usize] as char);
        } else {
            out.push('=');
        }
        if chunk.len() > 2 {
            out.push(TABLE[(triple & 63) as usize] as char);
        } else {
            out.push('=');
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn summarizes_fps_and_slow_frames() {
        let frames = vec![
            FrameSample {
                frame: 1,
                unix_ms: 1,
                frame_ms: 16.0,
                ui_ms: 4.0,
                fps: 62.5,
                predicted_dt_ms: 16.0,
            },
            FrameSample {
                frame: 2,
                unix_ms: 2,
                frame_ms: 33.0,
                ui_ms: 12.0,
                fps: 30.0,
                predicted_dt_ms: 16.0,
            },
        ];
        let summary = summarize(&frames);
        assert_eq!(summary.frames, 2);
        assert_eq!(summary.slow_frames, 1);
        assert!(summary.fps_avg > 40.0);
        assert_eq!(summary.ui_ms_max, 12.0);
    }

    #[test]
    fn encodes_base64() {
        assert_eq!(encode_base64(b"GUI"), "R1VJ");
    }
}
