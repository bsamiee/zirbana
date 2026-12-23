use jiff::{SignedDuration, Timestamp};
use serde::{Deserialize, Serialize};

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Snapshot {
    pub at: Timestamp,
    pub queues: Vec<Queue>,
    pub consumer_groups: Vec<ConsumerGroup>,
    pub outboxes: Vec<Outbox>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Queue {
    pub name: String,
    pub ready: u64,
    pub delayed: u64,
    pub leased: u64,
    pub suspended: u64,
    pub paused: bool,
    pub dead: u64,
    pub oldest_ready: Option<SignedDuration>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ConsumerGroup {
    pub stream: String,
    pub name: String,
    pub position: i64,
    pub lag: u64,
    pub dropped: u64,
    pub leased: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Outbox {
    pub queue: String,
    pub pending: u64,
    pub conflicts: u64,
    pub oldest_pending: Option<SignedDuration>,
}
