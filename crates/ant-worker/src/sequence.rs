//! Numbering and replay for one session (`worker-link.md`, "Sequence numbers and resuming"). Pure values: no
//! socket, no clock, so the rules can be tested alone.

use std::collections::VecDeque;

use crate::frame::Frame;

/// How many sent frames a session keeps so a reconnect can replay what queen missed.
pub const KEPT_FRAMES: usize = 2000;

/// The frames this worker sent in one session.
#[derive(Debug, Default)]
pub struct Outbox {
    last: u64,
    kept: VecDeque<Frame>,
}

impl Outbox {
    /// Numbers `frame`, acknowledges `received` (the highest frame seen from queen) and keeps a copy to replay.
    pub fn stamp(&mut self, mut frame: Frame, received: u64) -> Frame {
        self.last += 1;
        frame.n = self.last;
        frame.a = received;
        self.kept.push_back(frame.clone());
        if self.kept.len() > KEPT_FRAMES {
            self.kept.pop_front();
        }
        frame
    }

    /// Every kept frame after number `n`: what queen has not seen.
    pub fn after(&self, n: u64) -> Vec<Frame> {
        self.kept.iter().filter(|f| f.n > n).cloned().collect()
    }

    /// True when `n` is older than what is kept, so queen's copy has a hole that cannot be filled.
    pub fn lost(&self, n: u64) -> bool {
        self.kept.front().is_some_and(|first| first.n > n + 1)
    }
}

/// What to do with a frame queen sent, by its number.
#[derive(Debug, PartialEq, Eq)]
pub enum Arrival {
    /// The next frame in order.
    Next,
    /// One already seen (a resume replays some).
    Duplicate,
    /// One or more frames are missing before it.
    Gap,
}

/// The highest frame received from queen in one session.
#[derive(Debug, Default)]
pub struct Inbox {
    received: u64,
}

impl Inbox {
    pub fn received(&self) -> u64 {
        self.received
    }

    pub fn arrive(&mut self, n: u64) -> Arrival {
        if n <= self.received {
            return Arrival::Duplicate;
        }
        if n != self.received + 1 {
            return Arrival::Gap;
        }
        self.received = n;
        Arrival::Next
    }
}

#[cfg(test)]
mod tests {
    use serde_json::Value;

    use super::*;
    use crate::frame::kind;

    fn event() -> Frame {
        Frame::in_session(kind::EVENT, "ses_1", "", Value::Null)
    }

    #[test]
    fn frames_are_numbered_from_one_and_carry_the_acknowledgement() {
        let mut out = Outbox::default();
        let first = out.stamp(event(), 4);
        let second = out.stamp(event(), 5);
        assert_eq!((first.n, first.a), (1, 4));
        assert_eq!((second.n, second.a), (2, 5));
    }

    #[test]
    fn a_reconnect_replays_only_what_queen_missed() {
        let mut out = Outbox::default();
        for _ in 0..5 {
            out.stamp(event(), 0);
        }
        let numbers: Vec<u64> = out.after(3).iter().map(|f| f.n).collect();
        assert_eq!(numbers, vec![4, 5]);
        assert!(out.after(5).is_empty());
    }

    #[test]
    fn only_the_newest_frames_are_kept() {
        let mut out = Outbox::default();
        for _ in 0..KEPT_FRAMES + 10 {
            out.stamp(event(), 0);
        }
        assert_eq!(out.after(0).len(), KEPT_FRAMES);
        assert!(out.lost(3), "frame 4 is gone, so a copy that stops at 3 cannot be completed");
        assert!(!out.lost(10));
    }

    #[test]
    fn queen_frames_arrive_in_order_once() {
        let mut inbox = Inbox::default();
        assert_eq!(inbox.arrive(1), Arrival::Next);
        assert_eq!(inbox.arrive(1), Arrival::Duplicate);
        assert_eq!(inbox.arrive(3), Arrival::Gap);
        assert_eq!(inbox.arrive(2), Arrival::Next);
        assert_eq!(inbox.received(), 2);
    }
}
