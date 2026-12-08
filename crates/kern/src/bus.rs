//! The observation bus: events for observers, never on the hot path.
//!
//! Token deltas do not travel here; they use the borrowed event listener. The
//! bus carries what an observer may want (`append`, component state changes,
//! audit rows) and a slow or dropped subscriber cannot block a call.

use std::sync::mpsc::{self, Receiver, Sender};

/// One published event.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Event {
    pub topic: String,
    pub payload: String,
}

/// Subscribers of one process.
#[derive(Debug, Default)]
pub struct Bus {
    subscribers: Vec<(String, Sender<Event>)>,
}

impl Bus {
    pub fn new() -> Self {
        Self::default()
    }

    /// Subscribes an observer. The receiver ends when the bus is dropped.
    pub fn subscribe(&mut self, id: impl Into<String>) -> Receiver<Event> {
        let (sender, receiver) = mpsc::channel();
        self.subscribers.push((id.into(), sender));
        receiver
    }

    /// Publishes one event; returns how many subscribers received it.
    ///
    /// A subscriber whose receiver is gone is skipped, not treated as an error:
    /// an observer that exited must not affect the publisher.
    pub fn publish(&self, topic: &str, payload: &str) -> usize {
        let event = Event {
            topic: topic.to_string(),
            payload: payload.to_string(),
        };
        self.subscribers
            .iter()
            .filter(|(_, sender)| sender.send(event.clone()).is_ok())
            .count()
    }

    /// Drops one subscriber; returns whether it existed.
    pub fn remove(&mut self, id: &str) -> bool {
        let before = self.subscribers.len();
        self.subscribers.retain(|(name, _)| name != id);
        before != self.subscribers.len()
    }

    pub fn subscribers(&self) -> usize {
        self.subscribers.len()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_published_event_reaches_every_live_subscriber() {
        let mut bus = Bus::new();
        let first = bus.subscribe("first");
        let _second = bus.subscribe("second");
        assert_eq!(bus.publish("append", r#"{"id":"abc"}"#), 2);
        let event = first.recv().unwrap();
        assert_eq!(event.topic, "append");
        assert_eq!(event.payload, r#"{"id":"abc"}"#);
        assert_eq!(bus.publish("append", "{}"), 2);
    }

    #[test]
    fn a_dropped_subscriber_is_skipped() {
        let mut bus = Bus::new();
        let receiver = bus.subscribe("gone");
        drop(receiver);
        assert_eq!(bus.publish("append", "{}"), 0);
    }

    #[test]
    fn removing_a_subscriber_stops_delivery() {
        let mut bus = Bus::new();
        let _receiver = bus.subscribe("one");
        assert!(bus.remove("one"));
        assert!(!bus.remove("one"));
        assert_eq!(bus.subscribers(), 0);
        assert_eq!(bus.publish("x", "y"), 0);
    }
}
