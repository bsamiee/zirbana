use core::fmt::{Debug, Display};
use core::future::ready;

use async_trait::async_trait;
use futures::future::OptionFuture;
use futures::{StreamExt, TryStreamExt};
use serde::Serialize;
use tokio::time::sleep;
use uuid::Uuid;

use crate::errors::{ProviderError, Refusal};
use crate::provider::{Looks, Operation, Progress, Provider, Replay, Submission};
use crate::resource::{Discovery, Identity, Location, Lookup, Observation, Owner, Recorded};
use crate::survey::Records;

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, derive_more::Display)]
#[serde(rename_all = "kebab-case")]
pub enum Standing {
    #[display("stands as declared")]
    Settled,
    #[display("is changing")]
    Underway,
    #[display("changes")]
    Differs,
    #[display("conflicts: {_0}")]
    Refused(Refusal),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Fixed(!);

impl From<Fixed> for &'static str {
    fn from(change: Fixed) -> Self { match change.0 {} }
}

pub trait Resource: Debug + Send + Sync + Sized + 'static {
    type Request<'input>: Send + Sync;
    type Change<'input>: Debug + Send + Sync;

    const MANAGED: &'static [&'static str] = &[];

    fn compare(found: &Observation<Self>, change: &Self::Change<'_>, provider: Provider) -> Standing;

    #[must_use]
    fn removal(_: &Observation<Self>) -> Standing { Standing::Differs }
}

#[async_trait]
pub trait Scope: Debug + Send + Sync {
    fn provider(&self) -> Provider;

    fn location(&self) -> &Location { const { &Location { region: None, zone: None } } }

    fn region(&self) -> Result<&str, ProviderError> { self.location().region(self.provider()).ok_or_else(|| self.provider().refuse("the request", "it needs a region")) }

    async fn account(&self) -> Result<Option<String>, ProviderError>;

    async fn reaches(&self, account: &str) -> Result<bool, ProviderError> { Ok(self.account().await?.as_deref() == Some(account)) }

    async fn verify_account(&self, subject: &str, account: Option<&str>) -> Result<(), ProviderError> {
        let Some(account) = account else { return Ok(()) };
        let unknown = || Refusal::Invalid("the login in use is not known to reach that account, and what it does not find can still exist there");
        self.reaches(account).await?.ok_or_else(|| self.provider().refuse(format_args!("{subject} of account {account}"), unknown()))
    }

    async fn status(&self, operation: &Operation) -> Result<Progress, ProviderError> { Err(self.provider().refuse(operation, "the provider names no operation. Read the resource until it settles")) }

    async fn finish(&self, operation: &Operation, action: &'static str) -> Result<(), ProviderError> {
        let mut looks = Looks::default();
        loop {
            match self.status(operation).await.map_err(ProviderError::unconfirmed)? {
                Progress::Pending { after } => sleep(looks.after(after)).await,
                Progress::Failed { reason } => break Err(ProviderError::sdk(self.provider(), action)(reason)),
                Progress::Finished | Progress::Expired | Progress::Awaiting(_) | Progress::Ending { .. } => break Ok(()),
            }
        }
    }
}

#[async_trait]
pub trait Supplier<T: Resource>: Scope {
    fn list(&self) -> Discovery<'_, T>;

    async fn find(&self, lookup: Lookup<'_>) -> Result<Option<Observation<T>>, ProviderError> { lookup.select(self.provider(), self.list()).await }

    async fn recover(&self, _: &T::Request<'_>, owner: Uuid) -> Result<Option<Observation<T>>, ProviderError> { self.find(Lookup::Owner(owner)).await }

    fn replay(&self) -> Replay { Replay::Name }

    async fn create(&self, _: T::Request<'_>, owner: Uuid) -> Result<Submission, ProviderError> { Err(self.provider().uncreatable(owner)) }

    fn marks(&self) -> bool { true }

    async fn mark(&self, found: &Observation<T>, _: Uuid) -> Result<Option<Operation>, ProviderError> { Err(self.provider().unmarkable(&found.identity.id)) }

    async fn apply(&self, found: &Observation<T>, _: &T::Change<'_>, _: Uuid) -> Result<Option<Operation>, ProviderError> { Err(self.provider().unchangeable(&found.identity.id)) }

    async fn delete(&self, found: &Observation<T>, _: Uuid) -> Result<Option<Operation>, ProviderError> { Err(self.provider().unchangeable(&found.identity.id)) }
}

impl<T: Resource> dyn Supplier<T> + '_ {
    pub fn discover(&self) -> Discovery<'_, T> { self.list().try_filter(|found| ready(self.location().contains(self.provider(), &found.location))).map_ok(Observation::without_released_mark).boxed() }

    pub async fn read(&self, lookup: Lookup<'_>) -> Result<Option<Observation<T>>, ProviderError> {
        let owner = if let Lookup::Owner(owner) = lookup { Some(owner) } else { None };
        self.placed(lookup, owner, self.find(lookup).await?)
    }

    pub async fn made(&self, request: &T::Request<'_>, owner: Uuid) -> Result<Option<Observation<T>>, ProviderError> { self.placed(owner, Some(owner), self.recover(request, owner).await?) }

    fn placed(&self, subject: impl Display, owner: Option<Uuid>, found: Option<Observation<T>>) -> Result<Option<Observation<T>>, ProviderError> {
        match &found {
            Some(held) if owner.is_some_and(|owner| !held.is_owned_by(owner)) => Err(self.provider().refuse(subject, Refusal::Foreign)),
            Some(held) if !self.location().contains(self.provider(), &held.location) => Err(self.provider().refuse(subject, "it is outside the selected region or zone")),
            _ => Ok(found.map(Observation::without_released_mark)),
        }
    }

    pub async fn record(&self, identity: Identity, owner: Option<Uuid>) -> Result<Recorded, ProviderError> { Ok(Recorded { identity, owner, account: self.account().await? }) }

    pub async fn require(&self, held: &Recorded) -> Result<Observation<T>, ProviderError> { self.recorded(held).await?.ok_or_else(|| self.provider().refuse(&held.identity.id, Refusal::Absent)) }

    #[must_use]
    pub fn owns(&self, found: &Observation<T>, owner: Option<Uuid>) -> bool {
        match (&found.owner, owner) {
            (_, None) => true,
            (Some(mark), Some(owner)) => *mark == Owner::Request(owner),
            (None, Some(_)) => !self.marks(),
        }
    }

    pub async fn adopt(&self, held: &Recorded, lost: Option<Uuid>) -> Result<Submission, ProviderError> {
        let owner = self.owner(held)?;
        let found = self.require(&Recorded { owner: None, ..held.clone() }).await?;
        let standing = match lost {
            Some(lost) if found.is_owned_by(lost) => Standing::Differs,
            _ => self.holder(&found, &Records { requests: [owner].into(), ..Records::default() }).adoption(),
        };
        self.submit(held, standing, self.mark(&found, owner)).await
    }

    #[must_use]
    pub fn is_marked(&self, found: &Observation<T>, held: &Recorded) -> bool { self.marks() && found.is(self.provider(), &held.identity) && held.owner.is_some_and(|owner| found.is_owned_by(owner)) }

    pub async fn release(&self, held: &Recorded) -> Result<Submission, ProviderError> {
        let found = self.read(Lookup::Id(&held.identity.id)).await?.filter(|found| self.is_marked(found, held));
        let operation = OptionFuture::from(found.as_ref().map(|found| self.mark(found, Owner::NOBODY))).await.transpose()?.flatten();
        Ok(Submission::new(&held.identity.id, operation))
    }

    pub async fn change(&self, held: &Recorded, change: &T::Change<'_>, request: Uuid) -> Result<Submission, ProviderError> {
        self.owner(held)?;
        let found = self.require(held).await?;
        self.submit(held, T::compare(&found, change, self.provider()), self.apply(&found, change, request)).await
    }

    pub async fn remove(&self, held: &Recorded, request: Uuid) -> Result<Submission, ProviderError> {
        self.owner(held)?;
        match self.recorded(held).await? {
            Some(found) => self.submit(held, T::removal(&found), self.delete(&found, request)).await,
            None => Ok(Submission::new(&held.identity.id, None)),
        }
    }

    async fn submit(&self, held: &Recorded, standing: Standing, send: impl Future<Output = Result<Option<Operation>, ProviderError>> + Send) -> Result<Submission, ProviderError> {
        let operation = match standing {
            Standing::Settled | Standing::Underway => None,
            Standing::Differs => send.await?,
            Standing::Refused(refusal) => return Err(self.provider().refuse(&held.identity.id, refusal)),
        };
        Ok(Submission::new(&held.identity.id, operation))
    }

    pub async fn recorded(&self, held: &Recorded) -> Result<Option<Observation<T>>, ProviderError> {
        match self.read(Lookup::Id(&held.identity.id)).await? {
            None => self.verify_account(&held.identity.id, held.account.as_deref()).await.map(|()| None),
            Some(found) if !found.is(self.provider(), &held.identity) => Err(self.provider().refuse(&held.identity.id, Refusal::Replaced)),
            Some(found) if !self.owns(&found, held.owner) => Err(self.provider().refuse(&held.identity.id, Refusal::Foreign)),
            found => Ok(found),
        }
    }

    fn owner(&self, held: &Recorded) -> Result<Uuid, ProviderError> { held.owner.ok_or_else(|| self.provider().refuse(&held.identity.id, "changing it needs its recorded owner")) }
}
