use core::{pin::pin, time::Duration};
use std::collections::BTreeMap;

use futures::future::{Either, select};
use futures::{StreamExt, stream};
use itertools::Itertools;
use jiff::Timestamp;
use tokio::time::{Instant, sleep, timeout_at};
use uuid::Uuid;

use crate::archives::Subject;
use crate::journal::Entry;
use crate::repository::{Repository, RepositoryError};

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Terms {
    pub term: Duration = Duration::from_mins(10),
    pub patience: Duration = Duration::ZERO,
}

#[derive(Debug, Clone, Copy)]
struct Lease {
    ticket: Uuid,
    renewal: u32,
    began: Instant,
}

impl Lease {
    const fn entry(self) -> Entry { Entry::Lease { ticket: self.ticket, renewal: self.renewal } }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

impl Repository {
    pub async fn leased<T, E: From<RepositoryError>, Work: Future<Output = Result<T, E>>>(&self, subject: &Subject, terms: Terms, work: impl FnOnce() -> Work) -> Result<T, E> {
        let lease = self.acquire(subject, terms).await?;
        let (working, lapsing) = (pin!(work()), pin!(self.lapse(subject, lease, terms.term)));
        match select(working, lapsing).await {
            Either::Left((outcome, _)) => {
                drop(self.release(subject, lease.ticket).await);
                outcome
            }
            Either::Right((lapsed, _)) => Err(lapsed.into()),
        }
    }

    // --- [ACQUISITION]

    async fn acquire(&self, subject: &Subject, Terms { term, patience }: Terms) -> Result<Lease, RepositoryError> {
        let began = Instant::now();
        loop {
            let lease = Lease { ticket: Uuid::new_v4(), renewal: 0, began: Instant::now() };
            let Err(refusal) = self.claim(subject, lease, term).await else { break Ok(lease) };
            drop(self.release(subject, lease.ticket).await);
            let pause = pause(lease.ticket, term);
            match refusal {
                RepositoryError::Leased { .. } if began.elapsed().saturating_add(pause) <= patience => sleep(pause).await,
                refusal => break Err(refusal),
            }
        }
    }

    async fn claim(&self, subject: &Subject, lease: Lease, term: Duration) -> Result<(), RepositoryError> {
        self.write(subject, &lease.entry()).await?;
        let entries = self.entries(subject).await?;
        let now = received(&entries, &lease.entry()).ok_or_else(|| self.lagging(subject, &lease.entry()))?;
        (!is_closed(&entries, lease.ticket)).ok_or_else(|| RepositoryError::Lapsed { subject: subject.clone(), source: None })?;
        let (current, expired): (BTreeMap<_, _>, BTreeMap<_, _>) = others(&entries, lease.ticket).into_iter().partition(|(_, received)| is_current(*received, now, term));
        let Some(request) = current.into_keys().next() else {
            stream::iter(expired.into_keys()).for_each(async |ticket| drop(self.release(subject, ticket).await)).await;
            return Ok(());
        };
        Err(RepositoryError::Leased { subject: subject.clone(), request })
    }

    // --- [RENEWAL]

    async fn lapse(&self, subject: &Subject, mut lease: Lease, term: Duration) -> RepositoryError {
        let (interval, mut renewal, mut failure) = (term / 4, lease.renewal, None);
        loop {
            renewal += 1;
            let renewing = async {
                sleep(interval).await;
                self.renew(subject, lease, renewal, term).await
            };
            let renewed = timeout_at(lease.began + interval * 3, renewing).await;
            match renewed {
                Ok(Ok(Some(renewed))) => (lease, failure) = (renewed, None),
                Ok(Err(unconfirmed)) => failure = Some(unconfirmed),
                Ok(Ok(None)) | Err(_) => break RepositoryError::Lapsed { subject: subject.clone(), source: failure.map(Box::new) },
            }
        }
    }

    async fn renew(&self, subject: &Subject, former: Lease, renewal: u32, term: Duration) -> Result<Option<Lease>, RepositoryError> {
        let lease = Lease { renewal, began: Instant::now(), ..former };
        self.write(subject, &lease.entry()).await?;
        let entries = self.entries(subject).await?;
        let now = received(&entries, &lease.entry()).ok_or_else(|| self.lagging(subject, &lease.entry()))?;
        let is_continued = received(&entries, &former.entry()).is_some_and(|received| is_current(received, now, term));
        Ok((is_continued && !is_closed(&entries, lease.ticket)).then_some(lease))
    }
}

fn received(entries: &[(Entry, Timestamp)], entry: &Entry) -> Option<Timestamp> { entries.iter().find(|(listed, _)| listed == entry).map(|(_, received)| *received) }

fn is_closed(entries: &[(Entry, Timestamp)], ticket: Uuid) -> bool { received(entries, &Entry::Closing { ticket }).is_some() }

fn others(entries: &[(Entry, Timestamp)], own: Uuid) -> BTreeMap<Uuid, Timestamp> {
    let leases = entries.iter().filter_map(|(entry, at)| match entry {
        Entry::Lease { ticket, .. } if *ticket != own && !is_closed(entries, *ticket) => Some((*ticket, *at)),
        _ => None,
    });
    leases.into_grouping_map().max().into_iter().collect()
}

fn is_current(received: Timestamp, now: Timestamp, term: Duration) -> bool { !Duration::try_from(now.duration_since(received)).is_ok_and(|age| age >= term) }

fn pause(ticket: Uuid, term: Duration) -> Duration {
    let ((random, ..), least) = (ticket.as_fields(), term / 8);
    least.saturating_add(least.saturating_mul(random) / u32::MAX)
}
