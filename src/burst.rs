//! The caller supplies monotonic time, including in replay.
use std::time::Duration;
use tokio::time::Instant;

use crate::config::Timing;
use crate::domain::{Burst, Message};

struct Waiting {
    burst: Burst,
    deadline: Instant,
    cap: Instant,
    /// Waiting for staff to go quiet.
    held: bool,
}

#[derive(Default)]
pub struct Bursts(Vec<Waiting>);

impl Bursts {
    pub fn contains(&self, id: &str) -> bool {
        self.0
            .iter()
            .any(|w| w.burst.messages.iter().any(|m| m.id == id))
    }

    pub fn mentions(&self, m: &Message, user: &str) -> bool {
        self.0.iter().any(|w| {
            let last = w.burst.latest();
            last.channel_id == m.channel_id
                && last.author_id == m.author_id
                && w.burst.mentions(user)
        })
    }

    /// Staff spoke again. Keep the questions asked meanwhile for later.
    pub fn hold(&mut self, channel: &str, until: Instant) {
        for w in &mut self.0 {
            if w.held && w.burst.latest().channel_id == channel {
                (w.deadline, w.cap) = (until, until);
            }
        }
    }

    /// Take due bursts before appending newly arrived messages. `hold` is
    /// the end of a staff mute that applies to this message.
    /// Return the message if it would start a burst beyond the waiting limit.
    pub fn push(
        &mut self,
        message: Message,
        now: Instant,
        timing: &Timing,
        capacity: usize,
        hold: Option<Instant>,
    ) -> Option<Message> {
        let quiet = now + Duration::from_secs(timing.burst_seconds.into());
        let cap = now + Duration::from_secs(timing.burst_max_seconds.into());
        let deadline = hold.unwrap_or(quiet);
        if let Some(waiting) = self.0.iter_mut().find(|w| {
            let m = w.burst.latest();
            m.channel_id == message.channel_id && m.author_id == message.author_id
        }) {
            waiting.burst.messages.push(message);
            waiting.burst.messages.sort_by_key(|m| m.timestamp);
            if hold.is_some() || waiting.held {
                waiting.cap = hold.unwrap_or(cap);
                waiting.held = hold.is_some();
            }
            waiting.deadline = deadline.min(waiting.cap);
        } else if self.0.len() >= capacity {
            return Some(message);
        } else {
            self.0.push(Waiting {
                burst: Burst {
                    messages: vec![message],
                },
                deadline,
                cap: hold.unwrap_or(cap),
                held: hold.is_some(),
            });
        }
        None
    }

    pub fn edit(&mut self, message: &Message, hold: Option<Instant>) {
        for w in &mut self.0 {
            if let Some(m) = w.burst.messages.iter_mut().find(|m| m.id == message.id) {
                m.clone_from(message);
                if let Some(until) = hold {
                    (w.deadline, w.cap, w.held) = (until, until, true);
                }
            }
        }
    }

    /// A partial deletion leaves the rest of the burst intact.
    pub fn delete(&mut self, id: &str) -> Option<Message> {
        for (index, waiting) in self.0.iter_mut().enumerate() {
            if let Some(i) = waiting.burst.messages.iter().position(|m| m.id == id) {
                let removed = waiting.burst.messages.remove(i);
                return waiting.burst.messages.is_empty().then(|| {
                    self.0.remove(index);
                    removed
                });
            }
        }
        None
    }

    pub fn deadline(&self) -> Option<Instant> {
        self.0.iter().map(|w| w.deadline).min()
    }

    pub fn take(&mut self, mut matches: impl FnMut(&Burst) -> bool) -> Vec<Burst> {
        self.0
            .extract_if(.., |w| matches(&w.burst))
            .map(|w| w.burst)
            .collect()
    }

    pub fn due(&mut self, now: Instant) -> Vec<Burst> {
        let mut due: Vec<_> = self.0.extract_if(.., |w| w.deadline <= now).collect();
        due.sort_by_key(|w| w.deadline);
        due.into_iter().map(|w| w.burst).collect()
    }
}
