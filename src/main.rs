//! `cddc daemon | read <id> | status | --version`, configured by `--config PATH` or `$CDDC_CONFIG`
//! (default `$XDG_CONFIG_HOME/cddc/config.json`, then `/etc/cddc/config.json`).
#![forbid(unsafe_code)]

use cddc::config::Config;
use cddc::dbus::DbusPublisher;
use cddc::events::{parse_usb_id, spawn_resume, spawn_udev, Backoff};
use cddc::monitor::Monitor;
use cddc::reader::{Ddcutil, InputReader};
use cddc::service::{run, Msg, Settings};
use cddc::vcp::input_label;
use std::path::PathBuf;
use std::process::ExitCode;
use std::sync::mpsc;
use std::time::Duration;

fn usage() -> ExitCode {
    eprintln!("usage: cddc [--config PATH] daemon | read <display-id> | status | --version");
    ExitCode::from(2)
}

fn config_path(explicit: Option<String>) -> PathBuf {
    if let Some(p) = explicit.or_else(|| std::env::var("CDDC_CONFIG").ok()) {
        return PathBuf::from(p);
    }
    if let Some(dir) = std::env::var_os("XDG_CONFIG_HOME")
        .map(PathBuf::from)
        .or_else(|| std::env::var_os("HOME").map(|h| PathBuf::from(h).join(".config")))
    {
        let p = dir.join("cddc/config.json");
        if p.exists() {
            return p;
        }
    }
    PathBuf::from("/etc/cddc/config.json")
}

fn json_line(id: &str, input: Option<u8>) -> String {
    match input {
        Some(n) => format!(
            r#"{{"display":{id:?},"readable":true,"input":{n},"label":{:?}}}"#,
            input_label(n)
        ),
        None => format!(r#"{{"display":{id:?},"readable":false}}"#),
    }
}

fn main() -> ExitCode {
    let mut args: Vec<String> = std::env::args().skip(1).collect();
    if matches!(args.first().map(String::as_str), Some("--version" | "-V")) {
        println!("cddc {}", env!("CARGO_PKG_VERSION"));
        return ExitCode::SUCCESS;
    }
    let mut explicit = None;
    if args.first().map(String::as_str) == Some("--config") {
        if args.len() < 2 {
            return usage();
        }
        explicit = Some(args[1].clone());
        args.drain(..2);
    }
    let Some(cmd) = args.first().cloned() else {
        return usage();
    };
    let path = config_path(explicit);
    let cfg = match Config::load(&path) {
        Ok(c) => c,
        Err(e) => {
            eprintln!("cddc: {}: {e}", path.display());
            return ExitCode::from(2);
        }
    };
    let reader = Ddcutil {
        bin: cfg.ddcutil.clone(),
        timeout: Duration::from_secs(cfg.timeout_s),
    };
    match cmd.as_str() {
        "read" => {
            let Some(id) = args.get(1) else {
                return usage();
            };
            let Some(d) = cfg.displays.iter().find(|d| &d.id == id) else {
                eprintln!("cddc: no display {id:?} in {}", path.display());
                return ExitCode::from(2);
            };
            let got = reader.read(d).ok();
            println!("{}", json_line(&d.id, got));
            if got.is_some() {
                ExitCode::SUCCESS
            } else {
                ExitCode::from(1)
            }
        }
        "status" => {
            let mut all_ok = true;
            for d in &cfg.displays {
                let got = reader.read(d).ok();
                all_ok &= got.is_some();
                println!("{}", json_line(&d.id, got));
            }
            if all_ok {
                ExitCode::SUCCESS
            } else {
                ExitCode::from(1)
            }
        }
        "daemon" => {
            let (tx, rx) = mpsc::channel::<Msg>();
            let mut publisher = match DbusPublisher::serve(tx.clone()) {
                Ok(p) => p,
                Err(e) => {
                    eprintln!(
                        "cddc: cannot serve {} on the session bus: {e}",
                        cddc::dbus::NAME
                    );
                    return ExitCode::from(1);
                }
            };
            let ids: Vec<(u16, u16)> = cfg
                .displays
                .iter()
                .flat_map(|d| d.usb_triggers.iter().filter_map(|i| parse_usb_id(i)))
                .collect();
            let _udev = spawn_udev(cfg.udevadm.clone(), ids, tx.clone(), Backoff::default());
            let _resume = spawn_resume(tx.clone());
            eprintln!(
                "cddc: watching {} display(s) on events only",
                cfg.displays.len()
            );
            let settings = Settings {
                debounce: Duration::from_millis(cfg.debounce_ms),
                settle: Duration::from_millis(cfg.settle_ms),
            };
            run(
                rx,
                Monitor::new(&cfg.displays),
                &reader,
                &mut publisher,
                settings,
            );
            ExitCode::SUCCESS
        }
        _ => usage(),
    }
}
