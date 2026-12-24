mod connections;

pub use connections::{
    Cache, Fault, Identity, IdentityConfidentialClient, IdentityPublicClient, KeyValue, ObjectStorage, Process, Queue, QueueReceiver, QueueSender, RelationalDatabase, Resource, Secret, Stream, Unset,
    Value, Variables,
};

pub const SOURCE: &str = include_str!("connections.rs");
