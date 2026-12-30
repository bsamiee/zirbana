// --- [MODULES] -------------------------------------------------------------------------

#[cfg(feature = "clients")]
pub mod clients;
mod connections;
mod message;
mod reading;
mod request;
mod scalars;

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Module {
    Reading,
    Clients,
}

impl Module {
    #[must_use]
    pub fn source(self) -> String {
        match self {
            Self::Reading => include_str!("reading.rs")
                .replace("#[macro_export]\n", "")
                .replace("$crate::", ""),
            Self::Clients => include_str!("clients.rs").to_owned(),
        }
    }
}

// --- [EXPORTS] -------------------------------------------------------------------------

pub use connections::{
    Cache, Endpoint, Identity, IdentityConfidentialClient, IdentityPublicClient, KeyValue,
    ObjectStorage, Process, Queue, QueueReceiver, QueueSender, RelationalDatabase, Stream,
};
pub use message::{Channel, Message};
pub use reading::{
    DatabaseUrl, Fault, Reason, Rejection, Resource, Scalar, Secret, Unset, Value, Variables,
};
pub use request::{App, AppProcess, ORIGIN, Origin, QueueSide, Request};
