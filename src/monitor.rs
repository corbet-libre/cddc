//! The state of what each display shows, and when a change is worth publishing. Pure: reads go
//! through an [`InputReader`], time is passed in, so every rule is tested without processes or sleeping.

use crate::config::DisplayCfg;
use crate::reader::InputReader;
use std::time::{Duration, Instant};

/// After a failed read the display is tried again up to three more times, one-shot, at these
/// delays, and then left alone until the next event. No interval ever runs.
pub const RETRY_BACKOFF: [Duration; 3] = [
    Duration::from_secs(1),
    Duration::from_secs(2),
    Duration::from_secs(4),
];

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Observed {
    Input(u8),
    Unreadable,
}

/// What is published: the display's state changed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Change {
    pub display: String,
    /// The input, when the display could be read.
    pub input: Option<u8>,
    pub readable: bool,
    pub cause: String,
}

struct Slot {
    cfg: DisplayCfg,
    last: Option<Observed>,
    retries: u8,
    retry_at: Option<Instant>,
}

pub struct Monitor {
    slots: Vec<Slot>,
}

impl Monitor {
    pub fn new(displays: &[DisplayCfg]) -> Monitor {
        Monitor {
            slots: displays
                .iter()
                .map(|cfg| Slot {
                    cfg: cfg.clone(),
                    last: None,
                    retries: 0,
                    retry_at: None,
                })
                .collect(),
        }
    }

    pub fn len(&self) -> usize {
        self.slots.len()
    }

    pub fn is_empty(&self) -> bool {
        self.slots.is_empty()
    }

    pub fn index_of(&self, id: &str) -> Option<usize> {
        self.slots.iter().position(|s| s.cfg.id == id)
    }

    pub fn config(&self, idx: usize) -> &DisplayCfg {
        &self.slots[idx].cfg
    }

    /// What every display showed at the last read (None: never read).
    pub fn snapshot(&self) -> Vec<(String, Option<Observed>)> {
        self.slots
            .iter()
            .map(|s| (s.cfg.id.clone(), s.last))
            .collect()
    }

    /// Read one display now. `fresh` marks a read caused by a new event: it restarts the retry
    /// sequence; a read caused by a retry continues it. A change is returned only when the state
    /// differs from the last one, so a standing condition (an unreadable monitor) is said once.
    pub fn check(
        &mut self,
        idx: usize,
        reader: &dyn InputReader,
        now: Instant,
        cause: &str,
        fresh: bool,
    ) -> Option<Change> {
        let observed = match reader.read(&self.slots[idx].cfg) {
            Ok(n) => Observed::Input(n),
            Err(_) => Observed::Unreadable,
        };
        let slot = &mut self.slots[idx];
        if fresh {
            slot.retries = 0;
        }
        match observed {
            Observed::Input(_) => {
                slot.retries = 0;
                slot.retry_at = None;
            }
            Observed::Unreadable => {
                slot.retry_at = RETRY_BACKOFF.get(slot.retries as usize).map(|d| now + *d);
                slot.retries = slot.retries.saturating_add(1);
            }
        }
        if slot.last == Some(observed) {
            return None;
        }
        slot.last = Some(observed);
        Some(Change {
            display: slot.cfg.id.clone(),
            input: match observed {
                Observed::Input(n) => Some(n),
                Observed::Unreadable => None,
            },
            readable: matches!(observed, Observed::Input(_)),
            cause: cause.to_string(),
        })
    }

    pub fn check_all(
        &mut self,
        reader: &dyn InputReader,
        now: Instant,
        cause: &str,
    ) -> Vec<Change> {
        (0..self.slots.len())
            .filter_map(|i| self.check(i, reader, now, cause, true))
            .collect()
    }

    /// The displays whose one-shot retry is due.
    pub fn due_retries(&mut self, now: Instant) -> Vec<usize> {
        let mut due = Vec::new();
        for (i, s) in self.slots.iter_mut().enumerate() {
            if s.retry_at.is_some_and(|t| t <= now) {
                s.retry_at = None;
                due.push(i);
            }
        }
        due
    }

    pub fn next_retry(&self) -> Option<Instant> {
        self.slots.iter().filter_map(|s| s.retry_at).min()
    }
}

#[cfg(test)]
pub(crate) mod fake {
    use super::*;
    use crate::reader::ReadError;
    use std::collections::VecDeque;
    use std::sync::Mutex;

    /// Answers from a queue; the last answer repeats.
    pub struct Queue {
        pub answers: Mutex<VecDeque<Result<u8, ReadError>>>,
        pub last: Mutex<Result<u8, ReadError>>,
        pub reads: Mutex<usize>,
    }

    impl Queue {
        pub fn new(answers: Vec<Result<u8, ReadError>>) -> Queue {
            Queue {
                answers: Mutex::new(answers.into()),
                last: Mutex::new(Err(ReadError::NoAnswer)),
                reads: Mutex::new(0),
            }
        }
        pub fn reads(&self) -> usize {
            *self.reads.lock().unwrap()
        }
    }

    impl InputReader for Queue {
        fn read(&self, _d: &DisplayCfg) -> Result<u8, ReadError> {
            *self.reads.lock().unwrap() += 1;
            let mut q = self.answers.lock().unwrap();
            if let Some(a) = q.pop_front() {
                *self.last.lock().unwrap() = a.clone();
                a
            } else {
                self.last.lock().unwrap().clone()
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::fake::Queue;
    use super::*;
    use crate::reader::ReadError::*;

    fn cfg(id: &str) -> DisplayCfg {
        DisplayCfg {
            id: id.into(),
            ddc_model: "m".into(),
            ddc_serial: "s".into(),
            usb_triggers: vec![],
        }
    }

    #[test]
    fn the_first_reading_is_published_and_a_standing_one_is_not() {
        let mut m = Monitor::new(&[cfg("d")]);
        let q = Queue::new(vec![Ok(0x12), Ok(0x12), Ok(0x1b), Ok(0x1b)]);
        let t = Instant::now();
        let a = m.check(0, &q, t, "start", true).unwrap();
        assert_eq!(
            (a.input, a.readable, a.cause.as_str()),
            (Some(0x12), true, "start")
        );
        assert_eq!(
            m.check(0, &q, t, "udev", true),
            None,
            "same input again: nothing happened"
        );
        let c = m.check(0, &q, t, "udev", true).unwrap();
        assert_eq!(c.input, Some(0x1b));
        assert_eq!(m.check(0, &q, t, "udev", true), None);
    }

    #[test]
    fn unreadable_is_said_once_and_the_way_back_is_published() {
        let mut m = Monitor::new(&[cfg("d")]);
        let q = Queue::new(vec![Err(Timeout), Err(NoAnswer), Ok(0x12)]);
        let t = Instant::now();
        let a = m.check(0, &q, t, "start", true).unwrap();
        assert_eq!((a.input, a.readable), (None, false));
        assert_eq!(
            m.check(0, &q, t, "retry", false),
            None,
            "still unreadable: not repeated"
        );
        let c = m.check(0, &q, t, "retry", false).unwrap();
        assert_eq!((c.input, c.readable), (Some(0x12), true));
    }

    #[test]
    fn retries_are_three_one_shots_then_silence_until_the_next_event() {
        let mut m = Monitor::new(&[cfg("d")]);
        let q = Queue::new(vec![Err(Failed("x".into()))]);
        let t0 = Instant::now();
        m.check(0, &q, t0, "start", true);
        assert_eq!(m.next_retry(), Some(t0 + Duration::from_secs(1)));
        assert!(m.due_retries(t0).is_empty(), "not due yet");
        assert_eq!(m.due_retries(t0 + Duration::from_secs(1)), vec![0]);
        assert_eq!(
            m.next_retry(),
            None,
            "a retry that is taken is not due again"
        );
        let t1 = t0 + Duration::from_secs(1);
        m.check(0, &q, t1, "retry", false);
        assert_eq!(m.next_retry(), Some(t1 + Duration::from_secs(2)));
        let t2 = t1 + Duration::from_secs(2);
        m.due_retries(t2);
        m.check(0, &q, t2, "retry", false);
        assert_eq!(m.next_retry(), Some(t2 + Duration::from_secs(4)));
        let t3 = t2 + Duration::from_secs(4);
        m.due_retries(t3);
        m.check(0, &q, t3, "retry", false);
        assert_eq!(
            m.next_retry(),
            None,
            "three retries, then wait for an event"
        );
        assert_eq!(q.reads(), 4);
    }

    #[test]
    fn a_new_event_restarts_the_retry_sequence() {
        let mut m = Monitor::new(&[cfg("d")]);
        let q = Queue::new(vec![Err(Timeout)]);
        let t = Instant::now();
        for _ in 0..4 {
            m.check(0, &q, t, "retry", false);
        }
        assert_eq!(m.next_retry(), None);
        m.check(0, &q, t, "udev", true);
        assert_eq!(m.next_retry(), Some(t + Duration::from_secs(1)));
    }

    #[test]
    fn a_good_reading_cancels_the_pending_retry() {
        let mut m = Monitor::new(&[cfg("d")]);
        let q = Queue::new(vec![Err(Timeout), Ok(0x12)]);
        let t = Instant::now();
        m.check(0, &q, t, "start", true);
        assert!(m.next_retry().is_some());
        m.check(0, &q, t, "udev", true);
        assert_eq!(m.next_retry(), None);
    }

    #[test]
    fn displays_are_independent_and_found_by_id() {
        let mut m = Monitor::new(&[cfg("a"), cfg("b")]);
        assert_eq!(m.index_of("b"), Some(1));
        assert_eq!(m.index_of("c"), None);
        let q = Queue::new(vec![Ok(1), Ok(2)]);
        let ch = m.check_all(&q, Instant::now(), "start");
        assert_eq!(
            ch.iter()
                .map(|c| (c.display.as_str(), c.input))
                .collect::<Vec<_>>(),
            vec![("a", Some(1)), ("b", Some(2))]
        );
        let snap = m.snapshot();
        assert_eq!(snap[1], ("b".to_string(), Some(Observed::Input(2))));
    }
}
