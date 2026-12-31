use core::{convert::identity, pin::pin, time::Duration};

use backon::{ExponentialBuilder, Retryable};
use futures::future::{Either, select};
use futures::{StreamExt, TryStreamExt, stream};
use itertools::Itertools;
use jiff::{SignedDuration, Timestamp};
use tokio::time::{Instant, sleep};
use uuid::Uuid;

use crate::archives::Subject;
use crate::errors::RepositoryError;
use crate::journal::Journal;
use crate::keys::{Entry, Event};
use crate::repository::Repository;

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Terms {
    pub term: Duration = Duration::from_mins(10),
    pub patience: Duration = Duration::ZERO,
}

#[derive(Debug, Clone, Copy)]
struct Moment {
    awake: Instant,
    wall: Timestamp,
}

impl Moment {
    fn now() -> Self { Self { awake: Instant::now(), wall: Timestamp::now() } }

    fn elapsed(self) -> Duration { self.awake.elapsed().max(Duration::try_from(Timestamp::now().duration_since(self.wall)).unwrap_or_default()) }

    async fn reaches(self, age: Duration) {
        const LOOK: Duration = Duration::from_secs(1);
        while let Some(left) = age.checked_sub(self.elapsed()).filter(|left| !left.is_zero()) {
            sleep(left.min(LOOK)).await;
        }
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

impl Repository {
    pub async fn leased<T, Work: Future<Output = T>>(&self, subject: &Subject, Terms { term, patience }: Terms, work: impl FnOnce() -> Work) -> Result<T, RepositoryError> {
        let pauses = ExponentialBuilder::new().with_factor(1.0).with_min_delay(term / 8).without_max_delay().without_max_times().with_total_delay(Some(patience)).with_jitter();
        let (request, began) = (|| self.acquire(subject, term)).retry(pauses).when(|refusal| matches!(refusal, RepositoryError::Leased { .. })).await?;
        let (working, lapsing) = (pin!(work()), pin!(self.lapse(subject, request, began, term)));
        match select(working, lapsing).await {
            Either::Left((done, _)) => {
                drop(self.release(subject, request).await);
                Ok(done)
            }
            Either::Right((lapsed, _)) => Err(lapsed),
        }
    }

    async fn acquire(&self, subject: &Subject, term: Duration) -> Result<(Uuid, Moment), RepositoryError> {
        let (request, began) = (Uuid::new_v4(), Moment::now());
        let taken = self.renew(subject, request, 0, term).await.and_then(|(journal, received)| {
            let others = journal.leases().filter(|(other, ..)| *other != request).collect::<Vec<_>>();
            match others.iter().find(|(_, began, term)| received.duration_since(*began) < *term) {
                Some(&(request, ..)) => Err(RepositoryError::Leased { subject: subject.clone(), request }),
                None => Ok(others.into_iter().map(|(ended, ..)| ended).unique().collect()),
            }
        });
        let (closing, answer) = taken.map_or_else(|refusal| (vec![request], Err(refusal)), |ended| (ended, Ok((request, began))));
        stream::iter(closing).for_each(async |closed| drop(self.release(subject, closed).await)).await;
        answer
    }

    async fn lapse(&self, subject: &Subject, request: Uuid, began: Moment, term: Duration) -> RepositoryError {
        let interval = term / 4;
        let renewing = stream::iter(1..).map(Ok).try_fold((began, None), async |(began, unconfirmed), renewal| {
            let renewing = async {
                Moment::now().reaches(interval).await;
                let began = Moment::now();
                self.renew(subject, request, renewal, term).await.map(|_| began)
            };
            match select(pin!(began.reaches(interval * 3)), pin!(renewing)).await {
                Either::Right((Ok(renewed), _)) => Ok((renewed, None)),
                Either::Left(_) | Either::Right((Err(RepositoryError::Lapsed { .. } | RepositoryError::Released { .. }), _)) => Err(unconfirmed),
                Either::Right((Err(failure), _)) => Ok((began, Some(failure))),
            }
        });
        let unconfirmed = renewing.await.map_or_else(identity, |(_, unconfirmed)| unconfirmed);
        RepositoryError::Lapsed { subject: subject.clone(), source: unconfirmed.map(Box::new) }
    }

    async fn renew(&self, subject: &Subject, request: Uuid, renewal: u32, term: Duration) -> Result<(Journal, Timestamp), RepositoryError> {
        let event = Event::Lease { renewal, term: SignedDuration::try_from(term).unwrap_or(SignedDuration::MAX) };
        let (journal, received) = self.announce(subject, &Entry { request, event }).await?;
        let own = journal.leases().filter(|(by, ..)| *by == request);
        let is_continuous = own.tuple_windows().all(|((_, former, term), (_, next, _))| next.duration_since(former) < term);
        is_continuous.then_some((journal, received)).ok_or_else(|| RepositoryError::Lapsed { subject: subject.clone(), source: None })
    }
}
