use serde::Deserialize;

use crate::duration::PositiveDuration;
use crate::job::InitialPosition;
use crate::retry::RetryPolicy;
use crate::schedule::{Cron, MissedTimes};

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
        name: Option<String>,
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
        pool_url: Option<String>,
        name: String,
    },
}

#[derive(Debug, Clone, Deserialize, schemars::JsonSchema)]
#[serde(tag = "store", rename_all = "lowercase", deny_unknown_fields)]
pub enum Stream {
    Postgres {
        url: String,
        pool_url: Option<String>,
        name: String,
        app: String,
        worker: String,
        #[serde(default)]
        from: InitialPosition,
    },
}

#[cfg(feature = "postgres")]
impl WorkerOptions {
    pub async fn open(self) -> Result<crate::Worker, crate::JobsError> {
        use crate::{MemoryQueue, Postgres, Schedule, WorkerConfig};

        let Self { source, timeout, retry, version } = self;
        let config = WorkerConfig { timeout, retry, version, ..WorkerConfig::default() };
        let postgres = async |url: &str, pool: Option<&str>| {
            let store = Postgres::connect_with(pool.unwrap_or(url).parse()?).await?;
            Ok::<_, crate::JobsError>(store.with_notifications(url.parse()?))
        };
        let (queue, config) = match source {
            Source::Stream(Stream::Postgres { url, pool_url, name, app, worker, from }) => {
                let store = postgres(&url, pool_url.as_deref()).await?;
                return Ok(store.stream(name, format!("{app}/{worker}"), from, config));
            }
            Source::Queue(queue) => (queue, config),
            Source::Schedule { name, cron, missed, into } => {
                let schedule = match name {
                    Some(name) => Schedule::Named { name, cron },
                    None => Schedule::Unnamed(cron),
                };
                (into, WorkerConfig { schedule: Some(schedule), missed, ..config })
            }
        };
        match queue {
            Queue::Memory { retention } => Ok(MemoryQueue::new(retention).worker(config)),
            Queue::Postgres { url, pool_url, name } => Ok(postgres(&url, pool_url.as_deref()).await?.queue(name, config)),
        }
    }
}
