use core::fmt::Display;
use core::num::NonZero;
use std::collections::BTreeMap;
use std::sync::{Arc, OnceLock};

use oci_spec::distribution::Reference;
use tokio::sync::{Mutex, OnceCell};
use tokio_util::task::TaskTracker;
use zirbana::environment::Environment;
use zirbana::literal;
use zirbana::names::Name;
use zirbana::project::Document;
use zirbana::reference::{Address, Id, Kind, LOCAL};
use zirbana_accounts::fail_fast;
use zirbana_docker::{Docker, Project};
use zirbana_kubernetes::Cluster;
use zirbana_placement::catalog::database_images;
use zirbana_registry::Client;
use zirbana_registry::credentials::InvalidHost;
use zirbana_ssh::Pool;
use zirbana_state::Scope;

use crate::DeploymentError;
use crate::accounts::{Accounts, Secrets};
use crate::host::docker::LocalEngine;
use crate::host::ownership::{checkout, declared_project};
use crate::host::paths::EngineHome;
use crate::host::{Host, Run, Server, boxed};
use crate::state::{Claim, ClaimStore, Review, Snapshot};

// --- [TYPES] ---------------------------------------------------------------------------

pub(crate) struct Operator<'project> {
    pub document: &'project Document,
    pub environment: Option<&'project Environment>,
    pub host: &'project Host,
    pub project: Project,
    pub held: Secrets,
    pub accounts: Accounts,
    pub parallel: NonZero<usize>,
    pub pool: Pool<Server>,
    pub cleanups: TaskTracker,
    pub clusters: Mutex<BTreeMap<Id<{ Kind::Cluster }>, Cluster>>,
    pub meshes: Mutex<()>,
    pub poolers: Mutex<()>,
    store: OnceCell<ClaimStore>,
    registry: OnceLock<Arc<Client>>,
    deferred_accounts: Option<OnceCell<Accounts>>,
}

impl<'project> Operator<'project> {
    pub(crate) fn connecting(run: &Run, document: &'project Document, environment: Option<&'project Environment>, host: &'project Host) -> Self {
        let project = environment.map_or_else(|| checkout(&document.backend, &host.root), |named| declared_project(&document.backend, named));
        Self {
            document,
            environment,
            host,
            project,
            held: Secrets::default(),
            accounts: Accounts::default(),
            parallel: run.parallel,
            pool: run.connections.clone(),
            cleanups: run.cleanups.clone(),
            clusters: Mutex::default(),
            meshes: Mutex::default(),
            poolers: Mutex::default(),
            store: OnceCell::new(),
            registry: OnceLock::new(),
            deferred_accounts: Some(OnceCell::new()),
        }
    }

    pub(crate) fn name(&self) -> Name { self.environment.map_or_else(|| literal!(Name, LOCAL), |named| named.id.name().clone()) }

    // --- [CREDENTIALS]

    pub(crate) fn supplied(&mut self, held: Secrets, accounts: Option<Accounts>) {
        self.held = held;
        if let Some(accounts) = accounts {
            self.accounts = accounts;
            self.deferred_accounts = None;
            self.registry = OnceLock::new();
        }
    }

    pub(crate) async fn supplier_accounts(&self) -> Result<&Accounts, DeploymentError> {
        match &self.deferred_accounts {
            None => Ok(&self.accounts),
            Some(logins) => logins.get_or_try_init(async || Ok(Secrets::suppliers(self.document, self.environment, self.host).await?.accounts())).await,
        }
    }

    pub(crate) async fn access(self, run: &Run) -> Result<Self, DeploymentError> {
        let accounts = run.bounded(async || self.supplier_accounts().await).await?.clone();
        Ok(Self { accounts, registry: OnceLock::new(), deferred_accounts: None, ..self })
    }

    pub(crate) fn repository(&self) -> Option<&'project Reference> { self.document.registry(self.environment?).map(AsRef::as_ref) }

    pub(crate) fn registry(&self) -> Result<Arc<Client>, InvalidHost> {
        let opened = self.registry.get_or_try_init(|| {
            let client = match self.deferred_accounts.as_ref().map_or(Some(&self.accounts), OnceCell::get) {
                Some(accounts) => accounts.credentials.registry(self.document, self.host),
                None => Secrets::supplier_registry(self.document, self.environment, self.host),
            };
            let copied = |client: Client| match self.repository() {
                Some(repository) => client.with_copies(database_images().map(|image| image.digest.clone()), repository),
                None => client,
            };
            client.map(copied).map(Arc::new)
        });
        opened.cloned()
    }

    // --- [STATE]

    pub(crate) async fn store(&self) -> Result<&ClaimStore, DeploymentError> {
        let opened = self.store.get_or_try_init(async || match self.environment {
            Some(named) => ClaimStore::declared(self.document, self.host, Some(named)).await.map(|store| if named.preview { store.previews().renaming(self.document) } else { store }),
            None => Ok(ClaimStore::local(self.document, self.host)),
        });
        opened.await
    }

    pub(crate) async fn state(&self) -> Result<Snapshot, DeploymentError> { Ok(self.store().await?.read(&self.name()).await?) }

    pub(crate) async fn claimed<T>(&self, run: &Run, scope: Scope, command: impl Display, work: impl AsyncFnOnce(&Claim) -> Result<T, DeploymentError>) -> Result<T, DeploymentError> {
        let (store, name, holder) = (run.bounded(async || self.store().await).await?, self.name(), self.host.claimant(command));
        boxed(|| store.claimed(run, &name, scope, &holder, work)).await
    }

    pub(crate) async fn briefly<T>(&self, claim: &Claim, address: &Address, command: impl Display, work: impl AsyncFnOnce(&Claim) -> Result<T, DeploymentError>) -> Result<T, DeploymentError> {
        if claim.writes(address) {
            return work(claim).await;
        }
        let claim = self.store().await?.open(&self.name(), Scope::write([address]), &self.host.claimant(command)).await?;
        let worked = work(&claim).await;
        claim.finish(worked).await
    }

    pub(crate) async fn overlapping<T>(&self, run: &Run, scope: Scope, command: impl Display, work: impl AsyncFnOnce(Review<'_>) -> Result<T, DeploymentError>) -> Result<T, DeploymentError> {
        let (store, name, holder) = (run.bounded(async || self.store().await).await?, self.name(), self.host.claimant(command));
        boxed(|| store.reviewed(run, &name, scope, &holder, work)).await
    }

    // --- [MACHINES]

    pub(crate) fn engine(&self, connection: &zirbana_ssh::Client) -> Result<Docker, DeploymentError> { Ok(Docker::connect(connection.into())?.with_registry(self.registry()?)) }

    pub(crate) fn home(&self) -> EngineHome<'_> { self.environment.map_or(EngineHome::User(&self.host.home), |_| EngineHome::System) }

    pub(crate) async fn docker(&self, machine: Option<&Name>, state: &Snapshot) -> Result<Docker, DeploymentError> {
        match self.environment.zip(machine) {
            None => Ok(LocalEngine::find(EngineHome::User(&self.host.home))?.connect().await?.with_registry(self.registry()?)),
            Some((named, name)) => {
                let declared = named.machines.iter().find(|declared| declared.id.name() == name);
                let declared = declared.ok_or_else(|| DeploymentError::Unsupported { target: name.clone(), reason: format!("{} declares no machine with this name", named.id) })?;
                self.connections(named).docker(declared, state).await
            }
        }
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

impl Run {
    pub async fn connected<T>(&self, work: impl AsyncFnOnce(&Self) -> T) -> T { Secrets::fresh(self.with_connections(work)).await }

    pub(crate) async fn observing<T>(&self, work: impl AsyncFnOnce() -> Result<T, DeploymentError>) -> Result<T, DeploymentError> {
        self.bounded(async || Secrets::during(fail_fast(work())).await).await
    }
}
