//! The bus face, end to end on a private session bus (skipped when `dbus-daemon` is missing):
//! Displays(), a forced Read(), and the InputChanged signal after a Poke. No real display, no real
//! ddcutil: the reader is a script of answers.

use cddc::config::DisplayCfg;
use cddc::dbus::{DbusPublisher, NAME, PATH};
use cddc::monitor::Monitor;
use cddc::reader::{InputReader, ReadError};
use cddc::service::{run, Cause, Msg, Settings};
use std::collections::VecDeque;
use std::io::{BufRead, BufReader};
use std::process::{Command, Stdio};
use std::sync::mpsc;
use std::sync::Mutex;
use std::thread;
use std::time::Duration;

struct Script {
    answers: Mutex<VecDeque<u8>>,
    last: Mutex<u8>,
}

impl InputReader for Script {
    fn read(&self, _d: &DisplayCfg) -> Result<u8, ReadError> {
        let mut q = self.answers.lock().unwrap();
        if let Some(n) = q.pop_front() {
            *self.last.lock().unwrap() = n;
        }
        Ok(*self.last.lock().unwrap())
    }
}

#[test]
fn displays_read_and_input_changed_over_a_private_session_bus() {
    let Ok(mut bus) = Command::new("dbus-daemon")
        .args(["--session", "--nofork", "--print-address=1"])
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
    else {
        eprintln!("dbus-daemon is not available: skipped");
        return;
    };
    let mut address = String::new();
    BufReader::new(bus.stdout.take().unwrap())
        .read_line(&mut address)
        .unwrap();
    std::env::set_var("DBUS_SESSION_BUS_ADDRESS", address.trim());

    let (tx, rx) = mpsc::channel::<Msg>();
    let mut publisher = DbusPublisher::serve(tx.clone()).expect("serve on the private bus");
    let displays = vec![DisplayCfg {
        id: "dell".into(),
        ddc_model: "m".into(),
        ddc_serial: "s".into(),
        usb_triggers: vec![],
    }];
    let reader = Script {
        answers: Mutex::new(VecDeque::from([0x12, 0x1b, 0x12])),
        last: Mutex::new(0),
    };
    let settings = Settings {
        debounce: Duration::from_millis(30),
        settle: Duration::from_millis(300),
    };
    let daemon = thread::spawn(move || {
        run(
            rx,
            Monitor::new(&displays),
            &reader,
            &mut publisher,
            settings,
        )
    });

    let client = zbus::blocking::Connection::session().unwrap();
    let proxy = zbus::blocking::Proxy::new(&client, NAME, PATH, NAME).unwrap();

    // the start reading (0x12) is in the snapshot
    thread::sleep(Duration::from_millis(300));
    let list: Vec<(String, bool, u32)> = proxy.call("Displays", &()).unwrap();
    assert_eq!(list, vec![("dell".to_string(), true, 0x12)]);

    // a forced read consumes the next answer (0x1b) and tells the truth
    let (readable, input): (bool, u32) = proxy.call("Read", &("dell",)).unwrap();
    assert_eq!((readable, input), (true, 0x1b));
    let err = proxy.call::<_, _, (bool, u32)>("Read", &("nope",));
    assert!(err.is_err(), "an unknown display is an error, not a guess");

    // a Poke re-reads after the debounce and publishes the change as a signal
    let mut signals = proxy.receive_signal("InputChanged").unwrap();
    let (sig_tx, sig_rx) = mpsc::channel();
    thread::spawn(move || {
        if let Some(m) = signals.next() {
            let _ = sig_tx.send(
                m.body()
                    .deserialize::<(String, u32, bool, String)>()
                    .unwrap(),
            );
        }
    });
    thread::sleep(Duration::from_millis(100));
    proxy.call::<_, _, ()>("Poke", &()).unwrap();
    let got = sig_rx
        .recv_timeout(Duration::from_secs(10))
        .expect("a signal arrived within 10 s");
    assert_eq!(
        (got.0.as_str(), got.1, got.2, got.3.as_str()),
        ("dell", 0x12, true, "poke")
    );

    tx.send(Msg::Shutdown).unwrap();
    daemon.join().unwrap();
    let _ = bus.kill();
    let _ = bus.wait();
    let _ = Cause::Poke; // the public cause type is part of the surface
}
