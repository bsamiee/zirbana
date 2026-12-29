// --- [MODULES] -------------------------------------------------------------------------

mod app;
mod connections;
mod message;
mod queue;
mod reading;

// --- [VALUES] --------------------------------------------------------------------------

pub const SOURCE: &str = include_str!("reading.rs");

// --- [EXPORTS] -------------------------------------------------------------------------

pub use app::{App, AppProcess};
pub use connections::{
    Cache, Endpoint, Identity, IdentityConfidentialClient, IdentityPublicClient, KeyValue,
    ObjectStorage, Process, Queue, QueueReceiver, QueueSender, RelationalDatabase, Stream,
};
pub use message::{Channel, Message};
pub use queue::QueueSide;
pub use reading::{
    DatabaseUrl, Fault, Reason, Request, Resource, Secret, Unset, Value, Variables,
};
