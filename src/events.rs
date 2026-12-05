use std::sync::Arc;

use serde_json::Value;
use tokio::sync::broadcast;

#[derive(Debug, Clone)]
pub struct Event {
    pub name: String,
    pub data: Value,
}

#[derive(Clone)]
pub struct EventBroker {
    tx: Arc<broadcast::Sender<Event>>,
}

impl EventBroker {
    pub fn new() -> Self {
        let (tx, _) = broadcast::channel(256);
        Self { tx: Arc::new(tx) }
    }

    pub fn subscribe(&self) -> broadcast::Receiver<Event> {
        self.tx.subscribe()
    }

    pub fn publish(&self, name: impl Into<String>, data: Value) {
        let event = Event {
            name: name.into(),
            data,
        };
        let _ = self.tx.send(event);
    }
}

impl Default for EventBroker {
    fn default() -> Self {
        Self::new()
    }
}
