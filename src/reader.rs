//! Reading one display's input over DDC/CI. First delivery shells out to ddcutil, selected by
//! identity (`--model`, `--sn`), exactly as the script it replaces did; the target is the i2c-dev
//! ioctls directly (no process per read). Everything that needs a process goes through [`InputReader`]
//! so the rest is tested with fakes.

use crate::config::DisplayCfg;
use crate::vcp;
use std::io::Read;
use std::process::{Command, Stdio};
use std::sync::mpsc;
use std::thread;
use std::time::Duration;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ReadError {
    /// The tool could not be run, or exited non-zero.
    Failed(String),
    /// The tool did not answer in time (it is killed).
    Timeout,
    /// It ran and printed something, but no `VCP 60 SNC` answer.
    NoAnswer,
}

impl std::fmt::Display for ReadError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            ReadError::Failed(m) => write!(f, "ddcutil failed: {m}"),
            ReadError::Timeout => write!(f, "ddcutil timed out"),
            ReadError::NoAnswer => write!(f, "ddcutil gave no input-source answer"),
        }
    }
}

pub trait InputReader: Send + Sync {
    fn read(&self, display: &DisplayCfg) -> Result<u8, ReadError>;
}

pub struct Ddcutil {
    pub bin: String,
    pub timeout: Duration,
}

impl InputReader for Ddcutil {
    fn read(&self, d: &DisplayCfg) -> Result<u8, ReadError> {
        let mut child = Command::new(&self.bin)
            .args([
                // ddcutil's own syslog is not ours to flood: every failed read (the normal state of a machine whose
                // port the monitor is not displaying) otherwise wrote thousands of diagnostic lines (lsof reports,
                // stack traces) into the journal; measured on srv 2026-11-10: 43,592 lines in 50 minutes.
                "--syslog",
                "never",
                "--model",
                &d.ddc_model,
                "--sn",
                &d.ddc_serial,
                "getvcp",
                "60",
                "--terse",
            ])
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .map_err(|e| ReadError::Failed(format!("{}: {e}", self.bin)))?;
        let Some(mut out) = child.stdout.take() else {
            return Err(ReadError::Failed("no stdout".into()));
        };
        let (tx, rx) = mpsc::channel();
        thread::spawn(move || {
            let mut text = String::new();
            let _ = out.read_to_string(&mut text);
            let _ = tx.send(text);
        });
        match rx.recv_timeout(self.timeout) {
            Ok(text) => {
                let status = child.wait().map_err(|e| ReadError::Failed(e.to_string()))?;
                if !status.success() {
                    return Err(ReadError::Failed(format!("exit {status}")));
                }
                vcp::parse_input(&text).ok_or(ReadError::NoAnswer)
            }
            Err(_) => {
                let _ = child.kill();
                let _ = child.wait();
                Err(ReadError::Timeout)
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt;
    use std::path::PathBuf;

    struct Dir(PathBuf);
    impl Drop for Dir {
        fn drop(&mut self) {
            if let Ok(rd) = std::fs::read_dir(&self.0) {
                for e in rd.flatten() {
                    let _ = std::fs::remove_file(e.path());
                }
            }
            let _ = std::fs::remove_dir(&self.0);
        }
    }

    fn script(name: &str, body: &str) -> (Dir, String) {
        let dir = std::env::temp_dir().join(format!("cddc-test-{}-{name}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("ddcutil");
        std::fs::write(&path, format!("#!/bin/sh\n{body}\n")).unwrap();
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).unwrap();
        (Dir(dir), path.to_string_lossy().into_owned())
    }

    fn disp() -> DisplayCfg {
        DisplayCfg {
            id: "d".into(),
            ddc_model: "DELL U4323QE".into(),
            ddc_serial: "DPMH1P3".into(),
            usb_triggers: vec![],
        }
    }

    fn reader(bin: String, ms: u64) -> Ddcutil {
        Ddcutil {
            bin,
            timeout: Duration::from_millis(ms),
        }
    }

    #[test]
    fn selects_the_display_by_identity_and_reads_the_answer() {
        let (_d, bin) = script(
            "ok",
            r#"[ "$*" = "--syslog never --model DELL U4323QE --sn DPMH1P3 getvcp 60 --terse" ] || exit 3
echo "VCP 60 SNC x12""#,
        );
        assert_eq!(reader(bin, 5000).read(&disp()), Ok(0x12));
    }

    #[test]
    fn finds_the_answer_behind_diagnostics_on_stdout() {
        let (_d, bin) = script(
            "noise",
            "printf 'Nothing to read from /sys/class\\n%.0s' 1 2 3 4\necho 'VCP 60 SNC x1b'",
        );
        assert_eq!(reader(bin, 5000).read(&disp()), Ok(0x1b));
    }

    #[test]
    fn errors_junk_and_missing_tools_are_errors_not_guesses() {
        let (_d, bin) = script("fail", "exit 1");
        assert!(matches!(
            reader(bin, 5000).read(&disp()),
            Err(ReadError::Failed(_))
        ));
        let (_d, bin) = script("junk", "echo 'Display 1 is on fire'");
        assert_eq!(reader(bin, 5000).read(&disp()), Err(ReadError::NoAnswer));
        // an answer with a failing exit status is not trusted
        let (_d, bin) = script("answer-then-fail", "echo 'VCP 60 SNC x12'; exit 1");
        assert!(matches!(
            reader(bin, 5000).read(&disp()),
            Err(ReadError::Failed(_))
        ));
        assert!(matches!(
            reader("/nonexistent/ddcutil".into(), 5000).read(&disp()),
            Err(ReadError::Failed(_))
        ));
    }

    #[test]
    fn a_hanging_tool_is_cut_off() {
        let (_d, bin) = script("hang", "exec sleep 30");
        let start = std::time::Instant::now();
        assert_eq!(reader(bin, 200).read(&disp()), Err(ReadError::Timeout));
        assert!(start.elapsed() < Duration::from_secs(5));
    }
}
