use std::collections::BTreeSet;

use futures::{StreamExt, TryStreamExt, stream};
use itertools::chain;
use jiff::Timestamp;
use zirbana_backup::Listing;

use super::Archives;
use super::archiving::{Examined, recoverable_since};
use crate::operator::Operator;
use crate::services::postgres::queues::{is_gone, messaging};
use crate::state::work::continuity::Database;
use crate::{DeploymentError, during};

// --- [OPERATIONS] ----------------------------------------------------------------------

impl Operator<'_> {
    pub(crate) async fn record_recoverability(&self) -> Result<(), DeploymentError> {
        let (named, state) = (self.environment, self.state().await?);
        let is_here = |database: &Database| state.writing_machine(&database.instance).is_some_and(|machine| !state.target(machine.name()).is_down());
        let databases = messaging(&state.services).filter(is_here).collect::<BTreeSet<_>>();
        if databases.is_empty() {
            return Ok(());
        }
        let stores = Archives::all(self, &state).collect::<Vec<_>>();
        let listings = stream::iter(&stores).then(Archives::current).try_collect::<Vec<_>>().await?;
        let examined = self.examine_archives(&state, |instance| databases.iter().any(|database| *database.instance == *instance)).await?;
        let coming = named.backup.as_ref().and_then(|backup| {
            let begun = backup.schedule.map(|schedule| Timestamp::now().saturating_sub(core::time::Duration::from(schedule.limit())).unwrap_or(Timestamp::MIN));
            begun.or_else(|| backup.continuous.map(|_| Timestamp::now()))
        });
        let recording = stream::iter(&databases).map(async |database| {
            let kept = oldest(database, &listings, &examined)?;
            let since = chain!(kept, coming).min();
            let recorded = self.with_queues((&state).into(), database, async |connection, schema| schema.record_recoverable_since(connection, since).await).await;
            if recorded.as_ref().is_err_and(is_gone) { Ok(()) } else { recorded.map(drop).map_err(during(format_args!("record how far back {database} can return"))) }
        });
        let recorded = recording.buffered(self.run.parallel.get()).collect::<Vec<_>>().await;
        DeploymentError::collected(recorded)
    }

    pub(crate) async fn follow_recoverability(&self) {
        if let Err(failure) = Box::pin(self.record_recoverability()).await {
            tracing::warn!(error = %failure, "could not record how far back every database can return, so messages between them stay as long as before");
        }
    }
}

fn oldest(database: &Database, listings: &[Listing], examined: &[Examined]) -> Result<Option<Timestamp>, DeploymentError> {
    let unread = || DeploymentError::refused(database, "has archives that cannot be read, so its messages stay as long as before");
    let subject = database.subject();
    let server = examined.iter().find(|server| server.instance == *database.instance).map(|server| server.archive.as_ref().map(recoverable_since)).transpose();
    let server = server.map_err(|_| unread())?.flatten();
    let copied = listings.iter().flat_map(|listing| &listing.archives).filter(|archive| archive.subject == subject).map(|archive| archive.captured);
    let is_read = listings.iter().flat_map(|listing| &listing.unread).all(|unread| unread.subject != subject);
    is_read.then(|| chain!(copied, server).min()).ok_or_else(unread)
}
