//! Event sources. Everything that can make a display change what it shows arrives here as an event:
//! udev (usb add/remove of the dock whose hub follows the monitor's KVM, drm hotplug) and logind's
//! resume. The udev monitor is a child process (`udevadm monitor`), restarted with a backoff if it
//! ends, and every restart forces one re-evaluation: events that happened while it was gone are
//! caught by that read, not by a timer.

use crate::service::{Cause, Msg};
use std::io::{BufRead, BufReader};
use std::process::{Command, Stdio};
use std::sync::mpsc::Sender;
use std::thread;
use std::time::{Duration, Instant};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Subsystem {
    Usb,
    Drm,
    Other,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UdevEvent {
    pub subsystem: Subsystem,
    pub action: String,
    /// vendor, product of a usb device (from PRODUCT=vvvv/pppp/rev, hex without padding).
    pub product: Option<(u16, u16)>,
}

/// Incremental parser for `udevadm monitor --property` output: a header line (`UDEV  [t] add  /dev/path (usb)`),
/// `KEY=VALUE` lines, a blank line.
#[derive(Default)]
pub struct BlockParser {
    open: bool,
    subsystem: Option<String>,
    action: Option<String>,
    product: Option<String>,
}

impl BlockParser {
    pub fn push(&mut self, line: &str) -> Option<UdevEvent> {
        if is_header(line) {
            let finished = self.finish();
            self.open = true;
            return finished;
        }
        if line.trim().is_empty() {
            return self.finish();
        }
        if !self.open {
            return None;
        }
        if let Some((k, v)) = line.split_once('=') {
            match k {
                "SUBSYSTEM" => self.subsystem = Some(v.to_string()),
                "ACTION" => self.action = Some(v.to_string()),
                "PRODUCT" => self.product = Some(v.to_string()),
                _ => {}
            }
        }
        None
    }

    fn finish(&mut self) -> Option<UdevEvent> {
        if !self.open {
            return None;
        }
        self.open = false;
        let subsystem = match self.subsystem.take().as_deref() {
            Some("usb") => Subsystem::Usb,
            Some("drm") => Subsystem::Drm,
            _ => Subsystem::Other,
        };
        let action = self.action.take().unwrap_or_default();
        let product = self.product.take().and_then(|p| parse_product(&p));
        Some(UdevEvent {
            subsystem,
            action,
            product,
        })
    }
}

/// `UDEV  [100.1] add  /devpath (usb)`; the banner lines (`UDEV - the event which udev sends out...`)
/// are not headers.
fn is_header(line: &str) -> bool {
    let mut words = line.split_whitespace();
    matches!(words.next(), Some("UDEV" | "KERNEL"))
        && words.next().is_some_and(|w| w.starts_with('['))
}

fn parse_product(p: &str) -> Option<(u16, u16)> {
    let mut it = p.split('/');
    let v = u16::from_str_radix(it.next()?, 16).ok()?;
    let d = u16::from_str_radix(it.next()?, 16).ok()?;
    Some((v, d))
}

/// `vvvv:pppp` into numbers (validated by the configuration).
pub fn parse_usb_id(id: &str) -> Option<(u16, u16)> {
    let (v, p) = id.split_once(':')?;
    Some((
        u16::from_str_radix(v, 16).ok()?,
        u16::from_str_radix(p, 16).ok()?,
    ))
}

/// Does this event warrant a read? Any drm event does (a connector changed); a usb event only when
/// it belongs to a declared trigger device, or when none is declared.
pub fn is_trigger(ev: &UdevEvent, usb_ids: &[(u16, u16)]) -> bool {
    match ev.subsystem {
        Subsystem::Drm => true,
        Subsystem::Usb => usb_ids.is_empty() || ev.product.is_some_and(|p| usb_ids.contains(&p)),
        Subsystem::Other => false,
    }
}

pub struct Backoff {
    pub initial: Duration,
    pub max: Duration,
    /// A run that lasted this long counts as healthy and resets the delay.
    pub healthy_after: Duration,
}

impl Default for Backoff {
    fn default() -> Backoff {
        Backoff {
            initial: Duration::from_secs(1),
            max: Duration::from_secs(30),
            healthy_after: Duration::from_secs(30),
        }
    }
}

/// Run `udevadm monitor` for ever, sending a [`Cause::Udev`] event for each triggering block and a
/// [`Cause::SensorRestart`] event after every restart.
pub fn spawn_udev(
    bin: String,
    usb_ids: Vec<(u16, u16)>,
    tx: Sender<Msg>,
    backoff: Backoff,
) -> thread::JoinHandle<()> {
    thread::spawn(move || {
        let mut delay = backoff.initial;
        let mut started_before = false;
        loop {
            let began = Instant::now();
            match Command::new(&bin)
                .args([
                    "monitor",
                    "--udev",
                    "--property",
                    "--subsystem-match=usb",
                    "--subsystem-match=drm",
                ])
                .stdin(Stdio::null())
                .stdout(Stdio::piped())
                .stderr(Stdio::null())
                .spawn()
            {
                Ok(mut child) => {
                    if started_before && tx.send(Msg::Event(Cause::SensorRestart)).is_err() {
                        return;
                    }
                    started_before = true;
                    if let Some(out) = child.stdout.take() {
                        let mut parser = BlockParser::default();
                        for line in BufReader::new(out).lines().map_while(Result::ok) {
                            if let Some(ev) = parser.push(&line) {
                                if is_trigger(&ev, &usb_ids)
                                    && tx.send(Msg::Event(Cause::Udev)).is_err()
                                {
                                    let _ = child.kill();
                                    let _ = child.wait();
                                    return;
                                }
                            }
                        }
                    }
                    let _ = child.wait();
                    if began.elapsed() >= backoff.healthy_after {
                        delay = backoff.initial;
                    }
                }
                Err(e) => eprintln!("cddc: cannot run {bin}: {e}"),
            }
            eprintln!("cddc: the udev monitor ended; restarting in {delay:?}");
            thread::sleep(delay);
            delay = (delay * 2).min(backoff.max);
        }
    })
}

/// logind's `PrepareForSleep(false)`: the machine woke up and the KVM may have moved meanwhile.
pub fn spawn_resume(tx: Sender<Msg>) -> thread::JoinHandle<()> {
    thread::spawn(move || {
        let run = || -> zbus::Result<()> {
            let conn = zbus::blocking::Connection::system()?;
            let rule = zbus::MatchRule::builder()
                .msg_type(zbus::message::Type::Signal)
                .interface("org.freedesktop.login1.Manager")?
                .member("PrepareForSleep")?
                .build();
            let it = zbus::blocking::MessageIterator::for_match_rule(rule, &conn, None)?;
            for msg in it {
                let Ok(msg) = msg else { continue };
                if let Ok(going_to_sleep) = msg.body().deserialize::<bool>() {
                    if !going_to_sleep && tx.send(Msg::Event(Cause::Resume)).is_err() {
                        return Ok(());
                    }
                }
            }
            Ok(())
        };
        if let Err(e) = run() {
            eprintln!("cddc: no resume events (system bus: {e})");
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::mpsc;

    fn parse_all(text: &str) -> Vec<UdevEvent> {
        let mut p = BlockParser::default();
        text.lines().filter_map(|l| p.push(l)).collect()
    }

    const SAMPLE: &str = "monitor will print the received events for:\nUDEV - the event which udev sends out after rule processing\n\n\
UDEV  [100.1] add      /devices/pci0000:00/usb2/2-1 (usb)\nACTION=add\nDEVPATH=/devices/pci0000:00/usb2/2-1\nSUBSYSTEM=usb\nPRODUCT=17e9/6000/1\nTYPE=0/0/0\n\n\
UDEV  [100.2] change   /devices/pci0000:00/drm/card0 (drm)\nACTION=change\nSUBSYSTEM=drm\nHOTPLUG=1\n\n\
UDEV  [100.3] remove   /devices/pci0000:00/usb2/2-3 (usb)\nACTION=remove\nSUBSYSTEM=usb\nPRODUCT=46d/c52b/2403\n\n";

    #[test]
    fn parses_blocks_with_their_properties() {
        let evs = parse_all(SAMPLE);
        assert_eq!(evs.len(), 3);
        assert_eq!(
            evs[0],
            UdevEvent {
                subsystem: Subsystem::Usb,
                action: "add".into(),
                product: Some((0x17e9, 0x6000))
            }
        );
        assert_eq!(evs[1].subsystem, Subsystem::Drm);
        assert_eq!(evs[2].product, Some((0x046d, 0xc52b)), "unpadded hex");
    }

    #[test]
    fn a_header_without_a_blank_line_still_closes_the_previous_block() {
        let evs = parse_all("UDEV  [1] add /a (drm)\nSUBSYSTEM=drm\nUDEV  [2] add /b (usb)\nSUBSYSTEM=usb\nPRODUCT=1/2/3\n\n");
        assert_eq!(evs.len(), 2);
        assert_eq!(evs[0].subsystem, Subsystem::Drm);
        assert_eq!(evs[1].product, Some((1, 2)));
    }

    #[test]
    fn only_declared_devices_and_drm_trigger() {
        let evs = parse_all(SAMPLE);
        let dock = [(0x17e9, 0x6000)];
        assert_eq!(
            evs.iter().map(|e| is_trigger(e, &dock)).collect::<Vec<_>>(),
            vec![true, true, false]
        );
        assert!(
            is_trigger(&evs[2], &[]),
            "no declared id: every usb event triggers"
        );
        let other = UdevEvent {
            subsystem: Subsystem::Other,
            action: "add".into(),
            product: None,
        };
        assert!(!is_trigger(&other, &[]));
        let no_product = UdevEvent {
            subsystem: Subsystem::Usb,
            action: "add".into(),
            product: None,
        };
        assert!(
            !is_trigger(&no_product, &dock),
            "a usb event we cannot attribute is not the dock"
        );
    }

    #[test]
    fn usb_ids_parse() {
        assert_eq!(parse_usb_id("17e9:6000"), Some((0x17e9, 0x6000)));
        assert_eq!(parse_usb_id("17e9"), None);
    }

    #[cfg(unix)]
    #[test]
    fn the_monitor_restarts_with_backoff_and_forces_one_reevaluation_per_restart() {
        use std::os::unix::fs::PermissionsExt;
        // Cleaned up by Drop, so a failing assertion (or a mutant) leaves nothing behind in /tmp.
        struct Cleanup(std::path::PathBuf);
        impl Drop for Cleanup {
            fn drop(&mut self) {
                let _ = std::fs::remove_file(self.0.join("udevadm"));
                let _ = std::fs::remove_dir(&self.0);
            }
        }
        let dir = std::env::temp_dir().join(format!("cddc-test-{}-udev", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let _cleanup = Cleanup(dir.clone());
        let bin = dir.join("udevadm");
        std::fs::write(
            &bin,
            format!("#!/bin/sh\nprintf '%s' '{}'\n", SAMPLE.replace('\'', "")),
        )
        .unwrap();
        std::fs::set_permissions(&bin, std::fs::Permissions::from_mode(0o755)).unwrap();
        let (tx, rx) = mpsc::channel();
        let _h = spawn_udev(
            bin.to_string_lossy().into_owned(),
            vec![(0x17e9, 0x6000)],
            tx,
            Backoff {
                initial: Duration::from_millis(30),
                max: Duration::from_millis(60),
                healthy_after: Duration::from_secs(60),
            },
        );
        let mut causes = Vec::new();
        while causes.len() < 5 {
            match rx.recv_timeout(Duration::from_secs(5)) {
                Ok(Msg::Event(c)) => causes.push(c),
                other => panic!("unexpected {:?}", other.is_ok()),
            }
        }
        // run 1: two triggering blocks (the dock, drm); then a restart event; run 2 again two blocks...
        assert_eq!(
            causes,
            vec![
                Cause::Udev,
                Cause::Udev,
                Cause::SensorRestart,
                Cause::Udev,
                Cause::Udev
            ]
        );
        drop(rx);
        let _ = std::fs::remove_file(&bin);
        let _ = std::fs::remove_dir(&dir);
    }
}
