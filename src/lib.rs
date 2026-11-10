//! cddc: a DDC/CI sensor for displays. It publishes which input each display shows, when that
//! changes, and only when something happened (an event or a bounded one-shot retry; never an
//! interval). Layer 1 of the desk suite (cddc, ckvm, cwhr, cdsk).
#![forbid(unsafe_code)]

pub mod config;
pub mod dbus;
pub mod events;
pub mod monitor;
pub mod reader;
pub mod service;
pub mod vcp;
