use core::borrow::Borrow;
use core::fmt::{self, Display};
use core::ops::Deref;
use std::collections::{BTreeMap, BTreeSet};
use std::sync::{Arc, OnceLock};

use tokio::sync::{Mutex, OnceCell};
use zirbana::diagnostics::SourceMap;
use zirbana::environment::Environment;
use zirbana::literal;
use zirbana::machine::Machine;
use zirbana::names::Name;
use zirbana::project::Document;
use zirbana::reference::{Address, Id, Kind, LOCAL};
use zirbana::values::View;
use zirbana_accounts::fail_fast;
use zirbana_docker::{Docker, Project, ProjectClient};
use zirbana_kubernetes::Cluster;
use zirbana_placement::catalog::database_images;
use zirbana_provisioning::execution::Ledger;
use zirbana_registry::Client;
use zirbana_registry::credentials::InvalidHost;
use zirbana_state::{Partition, Scope, StateFailure};

use crate::DeploymentError;
use crate::accounts::{Accounts, Secrets};
use crate::definition::target::Target;
use crate::definition::values::Values;
use crate::host::docker::LocalEngine;
use crate::host::ownership::{checkout, declared_project};
use crate::host::paths::EngineHome;
use crate::host::{Host, Run, boxed};
use crate::state::{self, Claim, ClaimStore, Snapshot};

// --- [TYPES] ---------------------------------------------------------------------------

// --- [CONTEXTS]

#[derive(Default)]
pub(crate) struct Shared {
    store: OnceCell<ClaimStore>,
    registry: OnceLock<Arc<Client>>,
    public_registry: OnceLock<Arc<Client>>,
    pub(crate) clusters: Mutex<BTreeMap<Id<{ Kind::Cluster }>, Cluster>>,
    pub(crate) meshes: Mutex<()>,
    pub(crate) poolers: Mutex<()>,
}

#[derive(Clone)]
pub struct Context<'run> {
    pub mut(self) run: &'run Run,
    pub mut(self) host: &'run Host,
    pub mut(self) view: View<'run>,
    pub(crate) positions: Option<&'run SourceMap>,
    pub(crate) project: Project,
    pub(crate) secrets: Secrets,
    pub(crate) accounts: Accounts,
    pub(crate) shared: Arc<Shared>,
}

impl fmt::Debug for Context<'_> {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result { out.debug_struct("Context").field("project", &self.project).finish_non_exhaustive() }
}

impl<'run> Deref for Context<'run> {
    type Target = View<'run>;

    fn deref(&self) -> &View<'run> { &self.view }
}

impl<'run> Context<'run> {
    pub fn new(run: &'run Run, host: &'run Host, document: &'run Document) -> Self { Self::over(run, host, View { document, environment: None }, checkout(&document.backend, &host.root)) }

    fn over(run: &'run Run, host: &'run Host, view: View<'run>, project: Project) -> Self {
        let accounts = Accounts::read(view.secret_sources().suppliers, host);
        Self { run, host, view, positions: None, project, secrets: Secrets::default(), accounts, shared: Arc::default() }
    }

    // --- [PLACES]

    pub fn operator(&self, environment: &Name) -> Result<Operator<'run>, DeploymentError> { Ok(self.recorded(self.require::<Environment>(environment)?)) }

    pub(crate) fn recorded<'other>(&self, environment: &'other Environment) -> Operator<'other>
    where 'run: 'other {
        let view = View { document: self.document, environment: Some(environment) };
        let placed = Context::over(self.run, self.host, view, declared_project(&self.document.backend, environment));
        Operator { context: placed.with_positions(self.positions), environment }
    }

    pub fn at(self, target: &Target) -> Result<Self, DeploymentError> {
        match target {
            Target::Local => Ok(self),
            Target::Named(environment) => Ok(self.operator(environment)?.context),
        }
    }

    pub(crate) fn to_operator(&self) -> Option<Operator<'run>> { self.view.environment.map(|environment| Operator { context: self.clone(), environment }) }

    pub(crate) fn with_run<'other>(&self, run: &'other Run) -> Context<'other>
    where 'run: 'other {
        Context { run, ..self.clone() }
    }

    pub(crate) fn with_positions(self, positions: Option<&'run SourceMap>) -> Self { Self { positions, ..self } }

    pub(crate) fn with_secrets(self, secrets: Secrets) -> Self { Self { secrets, ..self } }

    pub(crate) fn resuming(self, accounts: Accounts, shared: Arc<Shared>) -> Self { Self { accounts, shared, ..self } }

    pub(crate) fn with_project(self, project: Project, store: ClaimStore) -> Self { Self { project, shared: Arc::new(Shared { store: OnceCell::new_with(Some(store)), ..Shared::default() }), ..self } }

    pub(crate) fn name(&self) -> Name { self.view.environment.map_or_else(|| literal!(Name, LOCAL), |environment| environment.id.name().clone()) }

    pub(crate) fn values(&self) -> Values<'_> { Values { document: self.document, environment: self.view.environment, secrets: &self.secrets.names } }

    // --- [REGISTRY]

    pub(crate) fn registry(&self) -> Result<Arc<Client>, InvalidHost> {
        let opened = self.shared.registry.get_or_try_init(|| {
            let client = self.accounts.registry(self.document, self.host)?;
            Ok(Arc::new(match self.repository() {
                Some(repository) => client.with_copies(database_images().map(|image| image.digest.clone()), repository.as_ref()),
                None => client,
            }))
        });
        opened.cloned()
    }

    pub(crate) fn public_registry(&self) -> Result<Arc<Client>, InvalidHost> {
        self.shared.public_registry.get_or_try_init(|| Accounts::default().registry(self.document, self.host).map(Arc::new)).cloned()
    }

    // --- [STATE]

    pub(crate) async fn store(&self) -> Result<&ClaimStore, DeploymentError> {
        let opening = async || match self.view.environment {
            Some(environment) =>
                ClaimStore::declared(self.document, self.host, Some(environment)).await.map(|store| if environment.preview { store.previews().renaming(self.document) } else { store }),
            None => Ok(ClaimStore::local(self.document, self.host)),
        };
        self.shared.store.get_or_try_init(async || self.run.bounded(opening).await).await
    }

    pub(crate) async fn partition(&self) -> Result<Partition, DeploymentError> { Ok(self.store().await?.environment(&self.name())) }

    pub(crate) async fn state(&self) -> Result<Snapshot, DeploymentError> { self.run.bounded(async || Ok(self.store().await?.read(&self.name()).await?)).await }

    pub(crate) async fn claimed<T>(&self, scope: Scope, command: impl Display, work: impl AsyncFnOnce(&Claimed<'_, Self>) -> Result<T, DeploymentError>) -> Result<T, DeploymentError> {
        let (store, name, holder) = (self.store().await?, self.name(), self.host.claimant(command));
        boxed(|| store.claimed(self.run, &name, scope, &holder, async |claim| work(&Claimed { at: self, claim }).await)).await
    }

    pub(crate) async fn overlapping<T>(&self, scope: Scope, command: impl Display, work: impl AsyncFnOnce(Review<'_, Self>) -> Result<T, DeploymentError>) -> Result<T, DeploymentError> {
        let (store, name, holder) = (self.store().await?, self.name(), self.host.claimant(command));
        boxed(|| store.reviewed(self.run, &name, scope, &holder, async |review| work(Review { at: self, pending: review }).await)).await
    }

    // --- [ENGINES]

    pub(crate) fn home(&self) -> EngineHome<'_> { self.view.environment.map_or(EngineHome::User(&self.host.home), |_| EngineHome::System) }

    pub(crate) fn engine(&self, connection: &zirbana_ssh::Client) -> Result<ProjectClient, DeploymentError> { self.client(Docker::connect(zirbana_machine::Machine::from(connection.clone()).into())?) }

    pub(crate) async fn local_docker(&self) -> Result<ProjectClient, DeploymentError> { self.client(LocalEngine::find(EngineHome::User(&self.host.home))?.connect().await?) }

    pub(crate) fn client(&self, docker: Docker) -> Result<ProjectClient, DeploymentError> { Ok(docker.with_registry(self.registry()?).project(&self.project, self.run.parallel)) }

    pub(crate) async fn docker(&self, machine: Option<&Name>, state: &Snapshot) -> Result<ProjectClient, DeploymentError> {
        match self.to_operator().zip(machine) {
            None => self.local_docker().await,
            Some((operator, machine)) => operator.docker(operator.require::<Machine>(machine)?, state).await,
        }
    }
}

#[derive(Clone)]
pub struct Operator<'run> {
    context: Context<'run>,
    pub mut(self) environment: &'run Environment,
}

impl fmt::Debug for Operator<'_> {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result { out.debug_struct("Operator").field("environment", &self.environment.id).finish_non_exhaustive() }
}

impl<'run> Deref for Operator<'run> {
    type Target = Context<'run>;

    fn deref(&self) -> &Context<'run> { &self.context }
}

impl<'run> Operator<'run> {
    pub(crate) fn with_run<'other>(&self, run: &'other Run) -> Operator<'other>
    where 'run: 'other {
        Operator { context: self.context.with_run(run), environment: self.environment }
    }

    pub(crate) fn with_environment<'other>(&self, environment: &'other Environment) -> Operator<'other>
    where 'run: 'other {
        Operator { context: Context { view: View { environment: Some(environment), ..self.view }, ..self.context.clone() }, environment }
    }

    pub(crate) fn with_document<'other>(&self, document: &'other Document) -> Result<Operator<'other>, DeploymentError>
    where 'run: 'other {
        let environment = View { document, ..self.view }.require::<Environment>(self.name())?;
        Ok(Operator { context: Context { view: View { document, environment: Some(environment) }, positions: None, ..self.context.clone() }, environment })
    }

    pub(crate) fn with_secrets(self, secrets: Secrets) -> Self { Self { context: self.context.with_secrets(secrets), ..self } }

    pub(crate) fn as_caller(&self) -> Self { Self { context: Context { accounts: Accounts::caller(self.host), ..self.context.clone() }, ..*self } }

    pub(crate) const fn name(&self) -> &'run Name { self.environment.id.name() }

    pub(crate) fn require_own(&self, backend: &Name, environment: &Name) -> Result<(), DeploymentError> {
        let own = (&self.document.backend, self.name());
        ((backend, environment) == own)
            .ok_or_else(|| DeploymentError::Destination { name: environment.to_string(), reason: format!("the plan is for {environment} of backend {backend}, and not for {} of {}", own.1, own.0) })
    }

    pub(crate) async fn claimed<T>(&self, scope: Scope, command: impl Display, work: impl AsyncFnOnce(&Claimed<'_>) -> Result<T, DeploymentError>) -> Result<T, DeploymentError> {
        self.context.claimed(scope, command, async |claimed| work(&Claimed { at: self, claim: claimed.claim }).await).await
    }

    pub(crate) async fn overlapping<T>(&self, scope: Scope, command: impl Display, work: impl AsyncFnOnce(Review<'_>) -> Result<T, DeploymentError>) -> Result<T, DeploymentError> {
        self.context.overlapping(scope, command, async |review| work(review.at(self)).await).await
    }
}

// --- [CLAIMS]

pub(crate) struct Claimed<'claim, At = Operator<'claim>> {
    at: &'claim At,
    pub(crate) claim: &'claim Claim,
}

impl<At> Clone for Claimed<'_, At> {
    fn clone(&self) -> Self { *self }
}

impl<At> Copy for Claimed<'_, At> {}

impl<At> Deref for Claimed<'_, At> {
    type Target = At;

    fn deref(&self) -> &At { self.at }
}

impl<'claim, At> Claimed<'claim, At> {
    pub(crate) const fn new(at: &'claim At, claim: &'claim Claim) -> Self { Self { at, claim } }

    pub(crate) fn state(&self) -> Arc<Snapshot> { self.claim.state() }

    pub(crate) async fn while_held<T>(&self, work: impl AsyncFnOnce() -> Result<T, DeploymentError>) -> Result<T, DeploymentError> {
        tokio::select! {
            biased;
            ended = self.claim.ended() => Err(ended.into()),
            worked = boxed(|| work()) => worked,
        }
    }
}

impl<'claim> Claimed<'claim> {
    pub(crate) const fn context(&self) -> Claimed<'claim, Context<'claim>> { Claimed { at: &self.at.context, claim: self.claim } }

    pub(crate) async fn briefly<T>(
        &self,
        parts: impl IntoIterator<Item: Borrow<Address>>,
        command: impl Display,
        work: impl AsyncFnOnce(&Claimed<'_>) -> Result<T, DeploymentError>,
    ) -> Result<T, DeploymentError> {
        let unclaimed = self.unclaimed(parts);
        if unclaimed.is_empty() {
            return work(self).await;
        }
        let claim = self.store().await?.open(self.name(), Scope::write(&unclaimed), &self.host.claimant(command)).await?;
        let worked = work(&Claimed { at: self.at, claim: &claim }).await;
        claim.finish(worked).await
    }

    pub(crate) async fn beside<T>(&self, parts: impl IntoIterator<Item: Borrow<Address>>, work: impl AsyncFnOnce(&Claimed<'_>) -> Result<T, DeploymentError>) -> Result<T, DeploymentError> {
        let unclaimed = self.unclaimed(parts);
        if unclaimed.is_empty() {
            return work(self).await;
        }
        let claim = self.claim.beside(unclaimed).await?;
        let worked = work(&Claimed { at: self.at, claim: &claim }).await;
        let worked = claim.finish(worked).await?;
        self.claim.current().await?;
        Ok(worked)
    }

    fn unclaimed(&self, parts: impl IntoIterator<Item: Borrow<Address>>) -> BTreeSet<Address> { parts.into_iter().map(|part| part.borrow().clone()).filter(|part| !self.claim.writes(part)).collect() }
}

pub(crate) struct Review<'claim, At = Operator<'claim>> {
    at: &'claim At,
    pending: state::Review<'claim>,
}

impl<At> Deref for Review<'_, At> {
    type Target = At;

    fn deref(&self) -> &At { self.at }
}

impl<'claim, At> Review<'claim, At> {
    pub(crate) fn at<Other>(self, at: &'claim Other) -> Review<'claim, Other> { Review { at, pending: self.pending } }

    pub(crate) fn state(&self) -> Arc<Snapshot> { self.pending.state() }

    pub(crate) const fn claim(&self) -> &'claim Claim { self.pending.claim }

    pub(crate) async fn accept(self) -> Result<Claimed<'claim, At>, StateFailure> { Ok(Claimed { at: self.at, claim: self.pending.accept().await? }) }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

impl Run {
    pub async fn connected<T>(&self, work: impl AsyncFnOnce(&Self) -> T) -> T { Secrets::fresh(self.with_connections(work)).await }

    pub(crate) async fn observing<T>(&self, work: impl AsyncFnOnce() -> Result<T, DeploymentError>) -> Result<T, DeploymentError> {
        self.bounded(async || Secrets::during(fail_fast(work())).await).await
    }
}
