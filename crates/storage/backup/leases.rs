use core::{pin::pin, time::Duration};
use std::collections::BTreeSet;

use futures::future::{Either, select};
use futures::{StreamExt, stream};
use jiff::SignedDuration;
use tokio::time::{Instant, sleep, timeout_at};
use uuid::Uuid;

use crate::archives::Subject;
use crate::errors::RepositoryError;
use crate::journal::{Entry, Event, Journal};
use crate::repository::Repository;

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Terms {
    pub term: Duration = Duration::from_mins(10),
    pub patience: Duration = Duration::ZERO,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

impl Repository {
    pub async fn leased<T, E: From<RepositoryError>, Work: Future<Output = Result<T, E>>>(&self, subject: &Subject, terms: Terms, work: impl FnOnce() -> Work) -> Result<T, E> {
        let (request, began) = self.acquire(subject, terms).await?;
        let (working, lapsing) = (pin!(work()), pin!(self.lapse(subject, request, began, terms.term)));
        match select(working, lapsing).await {
            Either::Left((outcome, _)) => {
                drop(self.release(subject, request).await);
                outcome
            }
            Either::Right((lapsed, _)) => Err(lapsed.into()),
        }
    }

    async fn acquire(&self, subject: &Subject, Terms { term, patience }: Terms) -> Result<(Uuid, Instant), RepositoryError> {
        let waiting = Instant::now();
        loop {
            let (request, began) = (Uuid::new_v4(), Instant::now());
            let refusal = match self.renew(subject, request, 0, term).await {
                Ok(journal) => {
                    let ended = journal.leases().map(|(ended, ..)| ended).filter(|ended| *ended != request).collect::<BTreeSet<_>>();
                    stream::iter(ended).for_each(async |ended| drop(self.release(subject, ended).await)).await;
                    break Ok((request, began));
                }
                Err(refusal) => refusal,
            };
            drop(self.release(subject, request).await);
            let pause = pause(request, term);
            match refusal {
                RepositoryError::Leased { .. } if waiting.elapsed().saturating_add(pause) <= patience => sleep(pause).await,
                refusal => break Err(refusal),
            }
        }
    }

    async fn lapse(&self, subject: &Subject, request: Uuid, mut began: Instant, term: Duration) -> RepositoryError {
        let (interval, mut failure) = (term / 4, None);
        for renewal in 1.. {
            let renewing = async {
                sleep(interval).await;
                let began = Instant::now();
                self.renew(subject, request, renewal, term).await.map(|_| began)
            };
            match timeout_at(began + interval * 3, renewing).await {
                Ok(Ok(renewed)) => (began, failure) = (renewed, None),
                Ok(Err(RepositoryError::Lapsed { .. })) | Err(_) => break,
                Ok(Err(unconfirmed)) => failure = Some(unconfirmed),
            }
        }
        RepositoryError::Lapsed { subject: subject.clone(), source: failure.map(Box::new) }
    }

    async fn renew(&self, subject: &Subject, request: Uuid, renewal: u32, term: Duration) -> Result<Journal, RepositoryError> {
        let event = Event::Lease { renewal, term: SignedDuration::try_from(term).unwrap_or(SignedDuration::MAX) };
        self.announce(subject, &Entry { request, event }).await
    }
}

fn pause(request: Uuid, term: Duration) -> Duration {
    let ((random, ..), least) = (request.as_fields(), term / 8);
    least.saturating_add(least.saturating_mul(random) / u32::MAX)
}
