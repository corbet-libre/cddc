//! Configuration: which displays to watch and how to reach the tools. Plain JSON, produced from the
//! estate's data (cdsk); nothing here names a desk.

use serde::Deserialize;
use std::path::Path;

fn default_ddcutil() -> String {
    "ddcutil".into()
}
fn default_udevadm() -> String {
    "udevadm".into()
}
fn default_timeout() -> u64 {
    8
}
fn default_debounce_ms() -> u64 {
    700
}
fn default_settle_ms() -> u64 {
    3000
}

#[derive(Debug, Clone, Deserialize, PartialEq, Eq)]
pub struct DisplayCfg {
    /// Stable name used on the bus and in the journal ("dell-u4323qe").
    pub id: String,
    /// ddcutil's `--model` and `--sn`: the display is selected by identity, never by i2c bus number
    /// (that changes with every boot and every USB-C port).
    pub ddc_model: String,
    pub ddc_serial: String,
    /// `vvvv:pppp` USB ids whose add/remove should trigger a read (the dock whose hub follows the
    /// monitor's KVM). Empty: every usb event triggers.
    #[serde(default)]
    pub usb_triggers: Vec<String>,
}

#[derive(Debug, Clone, Deserialize, PartialEq, Eq)]
pub struct Config {
    #[serde(default = "default_ddcutil")]
    pub ddcutil: String,
    #[serde(default = "default_udevadm")]
    pub udevadm: String,
    #[serde(default = "default_timeout")]
    pub timeout_s: u64,
    #[serde(default = "default_debounce_ms")]
    pub debounce_ms: u64,
    #[serde(default = "default_settle_ms")]
    pub settle_ms: u64,
    pub displays: Vec<DisplayCfg>,
}

#[derive(Debug)]
pub enum ConfigError {
    Io(std::io::Error),
    Parse(serde_json::Error),
    Invalid(String),
}

impl std::fmt::Display for ConfigError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            ConfigError::Io(e) => write!(f, "cannot read the configuration: {e}"),
            ConfigError::Parse(e) => write!(f, "cannot parse the configuration: {e}"),
            ConfigError::Invalid(m) => write!(f, "invalid configuration: {m}"),
        }
    }
}

impl std::error::Error for ConfigError {}

impl Config {
    pub fn parse(text: &str) -> Result<Config, ConfigError> {
        let cfg: Config = serde_json::from_str(text).map_err(ConfigError::Parse)?;
        cfg.validate()?;
        Ok(cfg)
    }

    pub fn load(path: &Path) -> Result<Config, ConfigError> {
        let text = std::fs::read_to_string(path).map_err(ConfigError::Io)?;
        Config::parse(&text)
    }

    fn validate(&self) -> Result<(), ConfigError> {
        if self.displays.is_empty() {
            return Err(ConfigError::Invalid("no display is configured".into()));
        }
        let mut seen = std::collections::HashSet::new();
        for d in &self.displays {
            if d.id.is_empty() || d.ddc_model.is_empty() || d.ddc_serial.is_empty() {
                return Err(ConfigError::Invalid(format!(
                    "display {:?} lacks an id, model or serial",
                    d.id
                )));
            }
            if !seen.insert(d.id.as_str()) {
                return Err(ConfigError::Invalid(format!(
                    "display id {:?} appears twice",
                    d.id
                )));
            }
            for id in &d.usb_triggers {
                if !is_usb_id(id) {
                    return Err(ConfigError::Invalid(format!(
                        "{id:?} is not a vvvv:pppp usb id"
                    )));
                }
            }
        }
        Ok(())
    }
}

fn is_usb_id(s: &str) -> bool {
    let Some((v, p)) = s.split_once(':') else {
        return false;
    };
    let ok = |h: &str| h.len() == 4 && h.bytes().all(|b| b.is_ascii_hexdigit());
    ok(v) && ok(p)
}

#[cfg(test)]
mod tests {
    use super::*;

    const GOOD: &str = r#"{"displays":[{"id":"dell-u4323qe","ddc_model":"DELL U4323QE","ddc_serial":"DPMH1P3","usb_triggers":["17e9:6000"]}]}"#;

    #[test]
    fn defaults_fill_in() {
        let c = Config::parse(GOOD).unwrap();
        assert_eq!(c.ddcutil, "ddcutil");
        assert_eq!(c.udevadm, "udevadm");
        assert_eq!((c.timeout_s, c.debounce_ms, c.settle_ms), (8, 700, 3000));
        assert_eq!(c.displays[0].usb_triggers, ["17e9:6000"]);
    }

    #[test]
    fn rejects_what_would_silently_do_nothing() {
        for bad in [
            r#"{"displays":[]}"#,
            r#"{"displays":[{"id":"","ddc_model":"m","ddc_serial":"s"}]}"#,
            r#"{"displays":[{"id":"a","ddc_model":"m","ddc_serial":"s"},{"id":"a","ddc_model":"m","ddc_serial":"s"}]}"#,
            r#"{"displays":[{"id":"a","ddc_model":"m","ddc_serial":"s","usb_triggers":["17e9"]}]}"#,
            r#"{"displays":[{"id":"a","ddc_model":"m","ddc_serial":"s","usb_triggers":["17e9:60zz"]}]}"#,
            "not json",
        ] {
            assert!(Config::parse(bad).is_err(), "{bad}");
        }
    }
}
