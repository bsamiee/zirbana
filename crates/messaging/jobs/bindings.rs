use serde::Deserialize;

use crate::duration::PositiveDuration;
use crate::retry::RetryPolicy;
use crate::schedule::{Cron, MissedTimes};
use crate::stream::InitialPosition;

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, Deserialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct WorkerOptions {
    pub source: Source,
    pub timeout: Option<PositiveDuration>,
    #[serde(default)]
    pub retry: RetryPolicy,
    pub version: Option<String>,
}

#[derive(Debug, Clone, Deserialize, schemars::JsonSchema)]
#[serde(rename_all = "lowercase", deny_unknown_fields)]
pub enum Source {
    Queue(Queue),
    Stream(Stream),
    Schedule {
        cron: Cron,
        #[serde(default)]
        missed: MissedTimes,
        into: Queue,
    },
}

#[derive(Debug, Clone, Deserialize, schemars::JsonSchema)]
#[serde(tag = "store", rename_all = "lowercase", deny_unknown_fields)]
pub enum Queue {
    Memory {
        #[serde(default = "PositiveDuration::week")]
        retention: PositiveDuration,
    },
    Postgres {
        url: String,
        name: String,
    },
}

#[derive(Debug, Clone, Deserialize, schemars::JsonSchema)]
#[serde(tag = "store", rename_all = "lowercase", deny_unknown_fields)]
pub enum Stream {
    Postgres {
        url: String,
        name: String,
        app: String,
        worker: String,
        #[serde(default)]
        from: InitialPosition,
    },
}
