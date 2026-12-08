//! Steering and follow-up messages queued while a run is in progress.
//!
//! Steering enters after the current assistant turn; follow-up enters after the
//! agent has finished its pending work. Both are drained by the agent loop, so
//! a front end only enqueues and reports how many messages are waiting.

use std::collections::VecDeque;
use std::sync::{Arc, Mutex};

use wind_pi_base::types::Message;

/// A queue shared between a front end and one agent run.
#[derive(Debug, Clone, Default)]
pub struct MessageQueue {
    inner: Arc<Mutex<Queued>>,
}

#[derive(Debug, Default)]
struct Queued {
    steering: VecDeque<Message>,
    follow_up: VecDeque<Message>,
}

impl MessageQueue {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn steer(&self, message: Message) {
        self.lock().steering.push_back(message);
    }

    pub fn follow_up(&self, message: Message) {
        self.lock().follow_up.push_back(message);
    }

    /// Takes the messages that guide the next turn.
    pub fn take_steering(&self) -> Vec<Message> {
        self.lock().steering.drain(..).collect()
    }

    /// Takes the messages that continue the run after it would have settled.
    pub fn take_follow_up(&self) -> Vec<Message> {
        self.lock().follow_up.drain(..).collect()
    }

    /// Removes the most recently queued message, follow-ups first, so the
    /// editor can take it back.
    pub fn take_back(&self) -> Option<Message> {
        let mut queued = self.lock();
        queued
            .follow_up
            .pop_back()
            .or_else(|| queued.steering.pop_back())
    }

    /// Removes every queued message, follow-ups first.
    pub fn drain_all(&self) -> Vec<Message> {
        let mut queued = self.lock();
        let mut messages: Vec<Message> = queued.follow_up.drain(..).collect();
        messages.extend(queued.steering.drain(..));
        messages
    }

    /// Queued steering and follow-up counts.
    pub fn counts(&self) -> (usize, usize) {
        let queued = self.lock();
        (queued.steering.len(), queued.follow_up.len())
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, Queued> {
        self.inner.lock().expect("message queue is not poisoned")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn message(text: &str) -> Message {
        Message::User {
            content: text.to_string(),
            images: Vec::new(),
            timestamp: 0,
        }
    }

    fn content(message: &Message) -> &str {
        match message {
            Message::User { content, .. } => content,
            _ => panic!("expected a user message"),
        }
    }

    #[test]
    fn steering_and_follow_up_drain_separately() {
        let queue = MessageQueue::new();
        queue.steer(message("left"));
        queue.follow_up(message("later"));
        assert_eq!(queue.counts(), (1, 1));
        let steering = queue.take_steering();
        assert_eq!(content(&steering[0]), "left");
        assert_eq!(queue.counts(), (0, 1));
        let follow_up = queue.take_follow_up();
        assert_eq!(content(&follow_up[0]), "later");
        assert_eq!(queue.counts(), (0, 0));
    }

    #[test]
    fn take_back_prefers_the_newest_follow_up() {
        let queue = MessageQueue::new();
        queue.steer(message("steer"));
        queue.follow_up(message("first"));
        queue.follow_up(message("second"));
        assert_eq!(content(&queue.take_back().unwrap()), "second");
        assert_eq!(content(&queue.take_back().unwrap()), "first");
        assert_eq!(content(&queue.take_back().unwrap()), "steer");
        assert!(queue.take_back().is_none());
    }

    #[test]
    fn drain_all_returns_follow_ups_first() {
        let queue = MessageQueue::new();
        queue.steer(message("steer"));
        queue.follow_up(message("later"));
        let drained = queue.drain_all();
        assert_eq!(content(&drained[0]), "later");
        assert_eq!(content(&drained[1]), "steer");
        assert_eq!(queue.counts(), (0, 0));
    }
}
