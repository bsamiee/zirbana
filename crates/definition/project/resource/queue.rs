use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use crate::errors::InvalidValue;
use crate::names::{Key, Name};
use crate::quantities::Duration;
use crate::reference::ResourceOptions;
use crate::resource::{RETENTION, is_default_retention, retention};
use crate::schema::Annotation;

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize, JsonSchema)]
#[serde(untagged, try_from = "QueueOptions")]
#[schemars(!try_from)]
pub enum Queue {
    Named(Named),
    Private(Private),
}

impl Default for Queue {
    fn default() -> Self { Self::Private(Private { .. }) }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, JsonSchema)]
#[schemars(rename = "NamedQueue", deny_unknown_fields, description = "Named queue for sending jobs to the app that receives it.")]
pub struct Named {
    #[schemars(description = "Name shared by sending and receiving apps.", transform = Annotation::Named("queue"))]
    pub name: Name,
    #[schemars(description = "Retention of completed and dead-letter jobs. Defaults to 7 days.")]
    #[serde(default = "retention", skip_serializing_if = "is_default_retention")]
    pub retention: Duration = RETENTION,
    #[schemars(description = "PostgreSQL request for transactional sending. Specify it when the sending app has more than one PostgreSQL request.", transform = Annotation::Key("postgres"))]
    #[serde(skip_serializing_if = "Option::is_none")]
    pub from: Option<Key> = None,
    #[serde(flatten)]
    pub options: ResourceOptions = ResourceOptions { .. },
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, JsonSchema)]
#[schemars(rename = "PrivateQueue", deny_unknown_fields, description = "Queue its app alone sends to and receives from.")]
pub struct Private {
    #[schemars(description = "Retention of completed and dead-letter jobs. Defaults to 7 days.")]
    #[serde(default = "retention", skip_serializing_if = "is_default_retention")]
    pub retention: Duration = RETENTION,
    #[schemars(description = "PostgreSQL request that stores the queue.", transform = Annotation::Key("postgres"))]
    #[serde(skip_serializing_if = "Option::is_none")]
    pub database: Option<Key> = None,
    #[serde(flatten)]
    pub options: ResourceOptions = ResourceOptions { .. },
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct QueueOptions {
    name: Option<Name>,
    #[serde(default = "retention")]
    retention: Duration,
    database: Option<Key>,
    from: Option<Key>,
    #[serde(flatten)]
    options: ResourceOptions,
}

impl TryFrom<QueueOptions> for Queue {
    type Error = InvalidValue;

    fn try_from(QueueOptions { name, retention, database, from, options }: QueueOptions) -> Result<Self, Self::Error> {
        match (name, database, from) {
            (Some(name), None, from) => Ok(Self::Named(Named { name, retention, from, options })),
            (None, database, None) => Ok(Self::Private(Private { retention, database, options })),
            (Some(name), Some(_), _) => Err(InvalidValue::new("a queue its app alone holds. The receiving app chooses the `database` of a named queue", name.to_string())),
            (None, _, Some(from)) => Err(InvalidValue::new("the sender of a named queue. State the queue's `name` beside `from`", from.to_string())),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, derive_more::Display)]
#[display(rename_all = "lowercase")]
pub enum Role {
    Private,
    Sender,
    Receiver,
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize, JsonSchema)]
#[schemars(description = "Receiver for a named queue. Jobs run in the app's chosen PostgreSQL database.")]
#[serde(deny_unknown_fields)]
pub struct Receive {
    #[schemars(description = "Named queue this app receives from.", transform = Annotation::Copied("queue"))]
    pub queue: Received,
    #[schemars(description = "This app's PostgreSQL request for processing jobs. Specify it when the app has more than one PostgreSQL request.")]
    #[schemars(transform = Annotation::Key("postgres"))]
    #[serde(skip_serializing_if = "Option::is_none")]
    pub database: Option<Key> = None,
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
#[schemars(rename = "ReceivedQueue", description = "Identity and options a named queue's sending and receiving apps agree on.")]
pub struct Received {
    pub name: Name,
    #[serde(default = "retention", skip_serializing_if = "is_default_retention")]
    pub retention: Duration = RETENTION,
    #[serde(flatten)]
    pub options: ResourceOptions = ResourceOptions { .. },
}
