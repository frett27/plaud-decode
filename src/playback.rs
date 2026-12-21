use std::path::Path;
use std::process::{Child, Command, Stdio};

use crate::error::{Error, Result};

const CLIP_PAD_SECS: f64 = 0.08;
const MIN_CLIP_SECS: f64 = 0.12;

/// Plays archive audio, optionally limited to a transcript time frame.
pub struct ClipPlayer {
    child: Option<Child>,
}

impl Default for ClipPlayer {
    fn default() -> Self {
        Self { child: None }
    }
}

impl ClipPlayer {
    pub fn play_file(&mut self, path: &Path) -> Result<()> {
        self.play_range(path, 0.0, None)
    }

    pub fn play_clip(&mut self, path: &Path, start: f64, end: f64) -> Result<()> {
        let (start, end) = padded_range(start, end);
        self.play_range(path, start, Some(end))
    }

    pub fn stop(&mut self) {
        if let Some(mut child) = self.child.take() {
            let _ = child.kill();
            let _ = child.wait();
        }
    }

    pub fn is_playing(&mut self) -> bool {
        let Some(child) = self.child.as_mut() else {
            return false;
        };
        match child.try_wait() {
            Ok(None) => true,
            Ok(Some(_)) | Err(_) => {
                self.child = None;
                false
            }
        }
    }

    fn play_range(&mut self, path: &Path, start: f64, end: Option<f64>) -> Result<()> {
        if !path.exists() {
            return Err(Error::Message(format!(
                "missing audio file {}",
                path.display()
            )));
        }
        self.stop();
        let mut command = player_command(path, start, end)?;
        let child = command
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .map_err(|err| Error::Message(format!("failed to start audio player: {err}")))?;
        self.child = Some(child);
        Ok(())
    }
}

impl Drop for ClipPlayer {
    fn drop(&mut self) {
        self.stop();
    }
}

pub fn padded_range(start: f64, end: f64) -> (f64, f64) {
    let start = (start - CLIP_PAD_SECS).max(0.0);
    let end = (end + CLIP_PAD_SECS).max(start + MIN_CLIP_SECS);
    (start, end)
}

fn player_command(path: &Path, start: f64, end: Option<f64>) -> Result<Command> {
    if command_exists("ffplay") {
        let mut command = Command::new("ffplay");
        command.args(["-nodisp", "-autoexit", "-loglevel", "error"]);
        if start > 0.0 {
            command.arg("-ss").arg(format!("{start:.3}"));
        }
        if let Some(end) = end {
            command
                .arg("-t")
                .arg(format!("{:.3}", (end - start).max(MIN_CLIP_SECS)));
        }
        command.arg(path);
        return Ok(command);
    }
    if command_exists("mpv") {
        let mut command = Command::new("mpv");
        command.args(["--no-video", "--really-quiet", "--force-window=no"]);
        if start > 0.0 {
            command.arg(format!("--start={start:.3}"));
        }
        if let Some(end) = end {
            command.arg(format!("--end={end:.3}"));
        }
        command.arg(path);
        return Ok(command);
    }
    if command_exists("vlc") {
        let mut command = Command::new("vlc");
        command.args(["--intf", "dummy", "--play-and-exit", "--quiet"]);
        if start > 0.0 {
            command.arg(format!("--start-time={start:.3}"));
        }
        if let Some(end) = end {
            command.arg(format!("--stop-time={end:.3}"));
        }
        command.arg(path);
        return Ok(command);
    }
    if start <= 0.0 && end.is_none() && command_exists("xdg-open") {
        let mut command = Command::new("xdg-open");
        command.arg(path);
        return Ok(command);
    }
    Err(Error::Message(
        "no clip player found; install ffmpeg (ffplay), mpv, or vlc to hear transcript time frames"
            .into(),
    ))
}

fn command_exists(name: &str) -> bool {
    std::env::var_os("PATH")
        .map(|paths| {
            std::env::split_paths(&paths).any(|dir| {
                let candidate = dir.join(name);
                candidate.is_file()
            })
        })
        .unwrap_or(false)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pads_short_word_clips() {
        let (start, end) = padded_range(1.0, 1.05);
        assert!(start < 1.0);
        assert!(end > 1.05);
        assert!(end - start >= MIN_CLIP_SECS);
    }

    #[test]
    fn does_not_seek_before_zero() {
        let (start, end) = padded_range(0.0, 0.2);
        assert_eq!(start, 0.0);
        assert!(end > 0.2);
    }
}
