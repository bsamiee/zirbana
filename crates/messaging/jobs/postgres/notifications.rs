use std::collections::{BTreeMap, BTreeSet};
use std::sync::{Mutex, MutexGuard, PoisonError};

use sqlx::PgPool;
use sqlx::postgres::PgListener;
use tokio::sync::{Notify, watch};

use super::schema::Schema;

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Default)]
pub(super) struct Subscriptions {
    queues: Mutex<BTreeMap<String, watch::Sender<()>>>,
    added: Notify,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

impl Subscriptions {
    fn queues(&self) -> MutexGuard<'_, BTreeMap<String, watch::Sender<()>>> { self.queues.lock().unwrap_or_else(PoisonError::into_inner) }

    pub(super) fn subscribe(&self, queue: &str) -> watch::Receiver<()> {
        let changes = self.queues().entry(queue.to_owned()).or_default().subscribe();
        self.added.notify_one();
        changes
    }

    pub(super) fn notify(&self, queue: &str) { self.queues().get(queue).into_iter().for_each(|workers| workers.send_replace(())); }

    pub(super) async fn listen(&self, direct: &PgPool, schema: &Schema) -> Result<(), sqlx::Error> {
        let mut listener = PgListener::connect_with(direct).await?;
        listener.eager_reconnect(false);
        let mut heard = BTreeSet::new();
        loop {
            let added = self.queues().keys().filter(|queue| !heard.contains(*queue)).cloned().collect::<Vec<_>>();
            let channels = sqlx::query_scalar::<_, String>(schema.sql("SELECT jobs.channel(queue) FROM unnest($1::text[]) queue")).bind(&added).fetch_all(&mut listener).await?;
            listener.listen_all(channels.iter().map(String::as_str)).await?;
            added.iter().for_each(|queue| self.notify(queue));
            heard.extend(added);
            loop {
                tokio::select! {
                    () = self.added.notified() => break,
                    received = listener.try_recv() => match received? {
                        Some(notification) => self.notify(notification.payload()),
                        None => return Ok(()),
                    },
                }
            }
        }
    }
}
