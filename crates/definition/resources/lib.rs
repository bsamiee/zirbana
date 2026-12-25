mod connections;
mod reading;

pub use connections::{
    Cache, Identity, IdentityConfidentialClient, IdentityPublicClient, KeyValue, ObjectStorage,
    Process, Queue, QueueReceiver, QueueSender, RelationalDatabase, Stream,
};
pub use reading::{Fault, Reason, Resource, Secret, Unset, Value, Variables};

pub const SOURCE: &str = include_str!("reading.rs");
