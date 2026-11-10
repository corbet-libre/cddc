//! The daemon's loop: events in, changes out. Time moves only on events and on the one-shot
//! deadlines (the debounce of an event burst, and the bounded retries of an unreadable display).

use crate::monitor::{Change, Monitor, Observed};
use crate::reader::InputReader;
use futures_channel::oneshot;
use std::sync::mpsc::{Receiver, RecvTimeoutError};
use std::time::{Duration, Instant};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Cause {
    Start,
    Udev,
    Resume,
    Poke,
    SensorRestart,
}

impl Cause {
    pub fn as_str(self) -> &'static str {
        match self {
            Cause::Start => "start",
            Cause::Udev => "udev",
            Cause::Resume => "resume",
            Cause::Poke => "poke",
            Cause::SensorRestart => "sensor-restart",
        }
    }
}

pub enum Msg {
    /// Something may have changed: re-read, after the debounce.
    Event(Cause),
    /// A forced read of one display, answered at once (the confirmation step of a consumer).
    ReadNow {
        display: String,
        reply: oneshot::Sender<Result<Option<u8>, String>>,
    },
    Shutdown,
}

/// Where changes go (D-Bus in the daemon, a vector in tests).
pub trait Publisher {
    fn publish(&mut self, change: &Change);
    fn snapshot(&mut self, snapshot: &[(String, Option<Observed>)]);
}

#[derive(Debug, Clone, Copy)]
pub struct Settings {
    /// An event burst (a dock enumerating is dozens of events) becomes one read this long after its last event...
    pub debounce: Duration,
    /// ...but never later than this after its first.
    pub settle: Duration,
}

pub fn run(
    rx: Receiver<Msg>,
    mut monitor: Monitor,
    reader: &dyn InputReader,
    publisher: &mut dyn Publisher,
    settings: Settings,
) {
    let publish_all = |monitor: &Monitor, publisher: &mut dyn Publisher, changes: Vec<Change>| {
        if !changes.is_empty() {
            for c in &changes {
                publisher.publish(c);
            }
        }
        publisher.snapshot(&monitor.snapshot());
    };
    let start = monitor.check_all(reader, Instant::now(), Cause::Start.as_str());
    publish_all(&monitor, publisher, start);

    let mut burst: Option<(Instant, Instant, Cause)> = None; // (first event, read at, strongest cause)
    loop {
        let wake = [burst.map(|b| b.1), monitor.next_retry()]
            .into_iter()
            .flatten()
            .min();
        let msg = match wake {
            Some(at) => match rx.recv_timeout(at.saturating_duration_since(Instant::now())) {
                Ok(m) => Some(m),
                Err(RecvTimeoutError::Timeout) => None,
                Err(RecvTimeoutError::Disconnected) => return,
            },
            None => match rx.recv() {
                Ok(m) => Some(m),
                Err(_) => return,
            },
        };
        let now = Instant::now();
        match msg {
            Some(Msg::Shutdown) => return,
            Some(Msg::Event(cause)) => {
                let first = burst.map_or(now, |b| b.0);
                let at = (now + settings.debounce).min(first + settings.settle);
                burst = Some((first, at, cause));
            }
            Some(Msg::ReadNow { display, reply }) => {
                let answer = match monitor.index_of(&display) {
                    None => Err(format!("unknown display {display:?}")),
                    Some(idx) => {
                        let change = monitor.check(idx, reader, now, "read", true);
                        let observed = monitor.snapshot()[idx].1;
                        let changes: Vec<Change> = change.into_iter().collect();
                        publish_all(&monitor, publisher, changes);
                        Ok(match observed {
                            Some(Observed::Input(n)) => Some(n),
                            _ => None,
                        })
                    }
                };
                let _ = reply.send(answer);
            }
            None => {}
        }
        let now = Instant::now();
        if let Some((_, at, cause)) = burst {
            if now >= at {
                burst = None;
                let changes = monitor.check_all(reader, now, cause.as_str());
                publish_all(&monitor, publisher, changes);
            }
        }
        for idx in monitor.due_retries(now) {
            let changes: Vec<Change> = monitor
                .check(idx, reader, now, "retry", false)
                .into_iter()
                .collect();
            publish_all(&monitor, publisher, changes);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::DisplayCfg;
    use crate::monitor::fake::Queue;
    use crate::reader::ReadError;
    use std::sync::mpsc;
    use std::sync::{Arc, Mutex};
    use std::thread;

    fn cfg() -> DisplayCfg {
        DisplayCfg {
            id: "d".into(),
            ddc_model: "m".into(),
            ddc_serial: "s".into(),
            usb_triggers: vec![],
        }
    }

    #[derive(Default, Clone)]
    struct Log(Arc<Mutex<Vec<Change>>>);
    impl Publisher for Log {
        fn publish(&mut self, c: &Change) {
            self.0.lock().unwrap().push(c.clone());
        }
        fn snapshot(&mut self, _s: &[(String, Option<Observed>)]) {}
    }

    const FAST: Settings = Settings {
        debounce: Duration::from_millis(40),
        settle: Duration::from_millis(400),
    };

    fn start(
        answers: Vec<Result<u8, ReadError>>,
        settings: Settings,
    ) -> (mpsc::Sender<Msg>, Arc<Queue>, Log, thread::JoinHandle<()>) {
        let (tx, rx) = mpsc::channel();
        let q = Arc::new(Queue::new(answers));
        let log = Log::default();
        let (q2, mut l2) = (q.clone(), log.clone());
        let h = thread::spawn(move || run(rx, Monitor::new(&[cfg()]), &*q2, &mut l2, settings));
        (tx, q, log, h)
    }

    fn settle() {
        thread::sleep(Duration::from_millis(250));
    }

    #[test]
    fn start_publishes_the_first_reading() {
        let (tx, _q, log, h) = start(vec![Ok(0x12)], FAST);
        settle();
        tx.send(Msg::Shutdown).unwrap();
        h.join().unwrap();
        let l = log.0.lock().unwrap();
        assert_eq!(l.len(), 1);
        assert_eq!((l[0].input, l[0].cause.as_str()), (Some(0x12), "start"));
    }

    #[test]
    fn a_burst_of_events_is_one_read() {
        let (tx, q, log, h) = start(vec![Ok(0x12), Ok(0x1b)], FAST);
        settle();
        for _ in 0..30 {
            tx.send(Msg::Event(Cause::Udev)).unwrap();
        }
        settle();
        tx.send(Msg::Shutdown).unwrap();
        h.join().unwrap();
        assert_eq!(q.reads(), 2, "one read at start, one for the whole burst");
        let l = log.0.lock().unwrap();
        assert_eq!(l.len(), 2);
        assert_eq!((l[1].input, l[1].cause.as_str()), (Some(0x1b), "udev"));
    }

    #[test]
    fn an_endless_burst_is_still_read_by_the_settle_cap() {
        let s = Settings {
            debounce: Duration::from_millis(300),
            settle: Duration::from_millis(200),
        };
        let (tx, q, _log, h) = start(vec![Ok(1)], s);
        settle();
        let t = Instant::now();
        // events keep coming faster than the debounce; the read must still happen
        while t.elapsed() < Duration::from_millis(600) {
            tx.send(Msg::Event(Cause::Udev)).unwrap();
            thread::sleep(Duration::from_millis(20));
        }
        let reads = q.reads();
        tx.send(Msg::Shutdown).unwrap();
        h.join().unwrap();
        assert!(
            reads >= 2,
            "the settle cap forced a read during the burst (reads={reads})"
        );
    }

    #[test]
    fn no_event_no_read() {
        let (tx, q, _log, h) = start(vec![Ok(0x12)], FAST);
        thread::sleep(Duration::from_millis(600));
        tx.send(Msg::Shutdown).unwrap();
        h.join().unwrap();
        assert_eq!(
            q.reads(),
            1,
            "only the start read: nothing wakes the loop on an interval"
        );
    }

    #[test]
    fn read_now_answers_with_a_fresh_reading_and_publishes_what_changed() {
        let (tx, _q, log, h) = start(vec![Ok(0x12), Ok(0x1b)], FAST);
        settle();
        let (rtx, rrx) = oneshot::channel();
        tx.send(Msg::ReadNow {
            display: "d".into(),
            reply: rtx,
        })
        .unwrap();
        let got = futures_executor_block(rrx).unwrap();
        assert_eq!(got, Ok(Some(0x1b)));
        let (rtx, rrx) = oneshot::channel();
        tx.send(Msg::ReadNow {
            display: "nope".into(),
            reply: rtx,
        })
        .unwrap();
        assert!(futures_executor_block(rrx).unwrap().is_err());
        tx.send(Msg::Shutdown).unwrap();
        h.join().unwrap();
        assert_eq!(log.0.lock().unwrap().last().unwrap().cause, "read");
    }

    /// Minimal block_on for a oneshot (no executor crate needed in tests).
    fn futures_executor_block<T>(mut rx: oneshot::Receiver<T>) -> Result<T, oneshot::Canceled> {
        use std::future::Future;
        use std::pin::Pin;
        use std::task::{Context, Poll, Waker};
        let mut cx = Context::from_waker(Waker::noop());
        loop {
            if let Poll::Ready(v) = Pin::new(&mut rx).poll(&mut cx) {
                return v;
            }
            thread::sleep(Duration::from_millis(5));
        }
    }

    #[test]
    fn an_unreadable_display_is_retried_a_bounded_number_of_times_by_deadline_not_by_interval() {
        let (tx, q, log, h) = start(
            vec![Err(ReadError::Timeout), Err(ReadError::Timeout), Ok(0x12)],
            FAST,
        );
        // retries are at 1 s, then 2 s: the second read lands at ~1 s
        thread::sleep(Duration::from_millis(1400));
        tx.send(Msg::Shutdown).unwrap();
        h.join().unwrap();
        let l = log.0.lock().unwrap();
        assert!(q.reads() >= 2, "a retry happened (reads={})", q.reads());
        assert!(!l[0].readable);
        assert_eq!(l[0].cause, "start");
    }
}
