use std::collections::BTreeSet;
use std::error::Report;

use futures::{StreamExt, TryStreamExt, stream};
use itertools::chain;
use jiff::Timestamp;
use zirbana_backup::{Listing, Versions};

use super::archiving::{Examined, recoverable_since};
use super::{Archives, listed, refused};
use crate::DeploymentError;
use crate::operator::Operator;
use crate::services::postgres::queues::{exchange::messaging, record_recoverable_since};
use crate::services::{Administration, RecordSource};
use crate::state::work::continuity::Database;

// --- [OPERATIONS] ----------------------------------------------------------------------

impl Operator<'_> {
    pub(crate) async fn record_recoverability(&self) -> Result<(), DeploymentError> {
        let (named, state) = (self.environment, self.state().await?);
        let is_here = |database: &Database| state.writer(&database.instance).is_ok_and(|server| server.machine.is_some_and(|machine| !state.is_down(machine.name())));
        let databases = messaging(&state.services).filter(is_here).collect::<BTreeSet<_>>();
        if databases.is_empty() {
            return Ok(());
        }
        let stores = Archives::all(self, &state).collect::<Vec<_>>();
        let listing = stream::iter(&stores).then(async |archives| self.run.bounded(async || listed(archives, None, Versions::Current).await).await);
        let listings = listing.try_collect::<Vec<_>>().await?;
        let examined = self.examined(|instance| databases.iter().any(|database| *database.instance == *instance)).await?;
        let coming = named.backup.as_ref().and_then(|backup| {
            let begun = backup.schedule.map(|schedule| Timestamp::now().saturating_sub(core::time::Duration::from(schedule.limit())).unwrap_or(Timestamp::MIN));
            begun.or_else(|| backup.continuous.map(|_| Timestamp::now()))
        });
        let recording = stream::iter(&databases).map(async |database| {
            let kept = oldest(database, &listings, &examined)?;
            let since = chain!(kept, coming).min();
            let writing = async |server: Administration<'_>| record_recoverable_since(&server, &database.name, since).await;
            self.administer(RecordSource::Plan(&state), &database.instance, writing).await.map_err(|failure| failure.during(format!("record how far back {database} can return")))
        });
        let recorded = recording.buffered(self.run.parallel.get()).collect::<Vec<_>>().await;
        DeploymentError::all(recorded.into_iter().filter_map(Result::err))
    }

    pub(crate) async fn follow_recoverability(&self) {
        if let Err(failure) = Box::pin(self.record_recoverability()).await {
            tracing::warn!(error = %Report::new(failure), "could not record how far back every database can return, so messages between them stay as long as before");
        }
    }
}

fn oldest(database: &Database, listings: &[Listing], examined: &[Examined]) -> Result<Option<Timestamp>, DeploymentError> {
    let unread = || refused(database, "has archives that cannot be read, so its messages stay as long as before");
    let subject = database.subject();
    let server = examined.iter().find(|server| server.instance == *database.instance).map(|server| server.archive.as_ref().map(recoverable_since)).transpose();
    let server = server.map_err(|_| unread())?.flatten();
    let copied = listings.iter().flat_map(|listing| &listing.archives).filter(|archive| archive.subject == subject).map(|archive| archive.captured);
    let is_read = listings.iter().flat_map(|listing| &listing.unread).all(|unread| unread.subject != subject);
    is_read.then(|| chain!(copied, server).min()).ok_or_else(unread)
}
