use crate::names::{Key, Name};
use crate::quantities::Duration;
use crate::reference::ResourceOptions;
use crate::resource::RETENTION;
use crate::schema::{Annotation, record};

// --- [TYPES] ---------------------------------------------------------------------------

#[record(Default)]
#[schemars(description = "Job queue. A name lets another app receive its jobs. A queue without a name belongs to its app.")]
pub struct Queue {
    #[schemars(description = "Name shared by sending and receiving apps.", transform = Annotation::Named("queue"))]
    pub name: Option<Name> = None,
    #[schemars(description = "Retention of completed and dead-letter jobs. Defaults to 7 days.")]
    pub retention: Duration = RETENTION,
    #[schemars(description = "The app's PostgreSQL request it sends from. It also stores a queue without a name. State it when the app has more than one.", transform = Annotation::Key("postgres"))]
    pub database: Option<Key> = None,
    #[serde(flatten)]
    pub options: ResourceOptions = ResourceOptions { .. },
}

#[record]
#[schemars(description = "Receiver for a named queue. Jobs run in the app's chosen PostgreSQL database.")]
pub struct Receive {
    #[schemars(description = "Named queue this app receives from.", transform = Annotation::Copied("queue"))]
    pub queue: Queue,
    #[schemars(description = "The app's PostgreSQL request for processing jobs. State it when the app has more than one.", transform = Annotation::Key("postgres"))]
    pub database: Option<Key> = None,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, derive_more::Display)]
#[display(rename_all = "lowercase")]
pub enum Role {
    Private,
    Sender,
    Receiver,
}
