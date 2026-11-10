//! The session-bus face of cddc: `ch.corbet.Cddc1` at `/ch/corbet/Cddc1`.
//!
//! * `Displays() -> a(sbu)`: id, readable, input (0 when unreadable or never read);
//! * `Read(id) -> (bu)`: a forced fresh read, the confirmation step of a consumer;
//! * `Poke()`: re-read everything after the debounce;
//! * signal `InputChanged(id, input, readable, cause)`.
//!
//! Writing an input (VCP 0x60 set) is deliberately absent: it could switch Julian's screen away from
//! the host he is using, and nothing needs it yet.

use crate::monitor::{Change, Observed};
use crate::service::{Cause, Msg, Publisher};
use futures_channel::oneshot;
use std::sync::mpsc::Sender;
use std::sync::{Arc, Mutex};
use zbus::fdo;
use zbus::object_server::SignalEmitter;

pub const NAME: &str = "ch.corbet.Cddc1";
pub const PATH: &str = "/ch/corbet/Cddc1";

type Snapshot = Arc<Mutex<Vec<(String, Option<Observed>)>>>;

pub struct Iface {
    snapshot: Snapshot,
    tx: Sender<Msg>,
}

#[zbus::interface(name = "ch.corbet.Cddc1")]
impl Iface {
    fn displays(&self) -> Vec<(String, bool, u32)> {
        self.snapshot
            .lock()
            .map(|s| {
                s.iter()
                    .map(|(id, o)| match o {
                        Some(Observed::Input(n)) => (id.clone(), true, *n as u32),
                        _ => (id.clone(), false, 0),
                    })
                    .collect()
            })
            .unwrap_or_default()
    }

    async fn read(&self, id: String) -> fdo::Result<(bool, u32)> {
        let (reply, answer) = oneshot::channel();
        self.tx
            .send(Msg::ReadNow { display: id, reply })
            .map_err(|_| fdo::Error::Failed("the daemon loop has ended".into()))?;
        match answer.await {
            Ok(Ok(Some(n))) => Ok((true, n as u32)),
            Ok(Ok(None)) => Ok((false, 0)),
            Ok(Err(m)) => Err(fdo::Error::InvalidArgs(m)),
            Err(_) => Err(fdo::Error::Failed("the daemon loop has ended".into())),
        }
    }

    fn poke(&self) {
        let _ = self.tx.send(Msg::Event(Cause::Poke));
    }

    #[zbus(signal)]
    async fn input_changed(
        emitter: &SignalEmitter<'_>,
        id: &str,
        input: u32,
        readable: bool,
        cause: &str,
    ) -> zbus::Result<()>;
}

/// Serves the interface and publishes changes onto it (and into the journal).
pub struct DbusPublisher {
    conn: zbus::blocking::Connection,
    snapshot: Snapshot,
}

impl DbusPublisher {
    pub fn serve(tx: Sender<Msg>) -> zbus::Result<DbusPublisher> {
        let snapshot: Snapshot = Arc::new(Mutex::new(Vec::new()));
        let conn = zbus::blocking::connection::Builder::session()?
            .name(NAME)?
            .serve_at(
                PATH,
                Iface {
                    snapshot: snapshot.clone(),
                    tx,
                },
            )?
            .build()?;
        Ok(DbusPublisher { conn, snapshot })
    }
}

impl Publisher for DbusPublisher {
    fn publish(&mut self, c: &Change) {
        match c.input {
            Some(n) => eprintln!(
                "cddc: {} shows input {:#04x} ({}) [{}]",
                c.display,
                n,
                crate::vcp::input_label(n),
                c.cause
            ),
            None => eprintln!(
                "cddc: {} cannot be read over DDC (ddcutil failed or timed out) [{}]",
                c.display, c.cause
            ),
        }
        let emit = || -> zbus::Result<()> {
            let iface = self.conn.object_server().interface::<_, Iface>(PATH)?;
            zbus::block_on(Iface::input_changed(
                iface.signal_emitter(),
                &c.display,
                c.input.map_or(0, u32::from),
                c.readable,
                &c.cause,
            ))
        };
        if let Err(e) = emit() {
            eprintln!("cddc: could not emit InputChanged: {e}");
        }
    }

    fn snapshot(&mut self, snapshot: &[(String, Option<Observed>)]) {
        if let Ok(mut s) = self.snapshot.lock() {
            *s = snapshot.to_vec();
        }
    }
}
