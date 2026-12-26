use crate::errors::InvalidValue;
use crate::names::{Key, Name};
use crate::quantities::Duration;
use crate::reference::ResourceOptions;
use crate::resource::message::Message;
use crate::resource::retention;
use crate::schema::{Annotation, record};

// --- [TYPES] ---------------------------------------------------------------------------

#[record(Default)]
#[schemars(description = "Job queue. A name lets another app receive its jobs. A queue without a name belongs to its app.")]
pub struct Queue {
    #[schemars(description = "Name shared by sending and receiving apps.", transform = Annotation::Named("queue"))]
    pub name: Option<Name> = None,
    #[schemars(description = "Retention from completion or failure. Defaults to 7 days. Dead letters also wait for alert delivery or manual release.")]
    pub retention: Duration = retention(),
    #[schemars(description = "Type of each job's payload, which the generated connection of each app carries. Without one, a payload is any JSON value.")]
    pub message: Option<Message> = None,
    #[schemars(description = "The app's PostgreSQL request it sends from. It also stores a queue without a name. State it when the app has more than one.", transform = Annotation::Key("postgres"))]
    pub database: Option<Key> = None,
    #[serde(flatten)]
    pub options: ResourceOptions = ResourceOptions { .. },
}

#[record]
#[schemars(description = "Receiver for a named queue. Jobs run in the app's chosen PostgreSQL database.")]
pub struct Receive {
    #[schemars(description = "Named queue this app receives from.", transform = Annotation::Copied("queue"))]
    pub queue: Received,
    #[schemars(description = "The app's PostgreSQL request for processing jobs. State it when the app has more than one.", transform = Annotation::Key("postgres"))]
    pub database: Option<Key> = None,
}

#[record]
#[schemars(rename = "ReceivedQueue", description = "Named queue as its receiver states it. Name, message, retention and options match those of the apps that send to it.")]
pub struct Received {
    #[schemars(description = "Name shared by sending and receiving apps.")]
    pub name: Name,
    #[schemars(description = "Retention from completion or failure. Defaults to 7 days. Dead letters also wait for alert delivery or manual release.")]
    #[serde(default = "retention")]
    pub retention: Duration,
    #[schemars(description = "Type of each job's payload, which the generated connection of each app carries. Without one, a payload is any JSON value.")]
    pub message: Option<Message> = None,
    #[serde(flatten)]
    pub options: ResourceOptions = ResourceOptions { .. },
}

impl TryFrom<Queue> for Received {
    type Error = InvalidValue;

    fn try_from(Queue { name, retention, message, options, database: _ }: Queue) -> Result<Self, Self::Error> {
        let name = name.ok_or_else(|| InvalidValue::new("a queue one app can receive from another: state its `name`", "queue()"))?;
        Ok(Self { name, retention, message, options })
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, derive_more::Display)]
#[display(rename_all = "lowercase")]
pub enum Role {
    Private,
    Sender,
    Receiver,
}
