use core::fmt::Display;
use core::num::NonZero;

use tokio::sync::OnceCell;
use zirbana::environment::Environment;
use zirbana::literal;
use zirbana::names::Name;
use zirbana::project::Document;
use zirbana::reference::LOCAL;
use zirbana_docker::{Docker, Project};
use zirbana_placement::PlanError;
use zirbana_registry::Client;
use zirbana_registry::credentials::InvalidHost;
use zirbana_ssh::ConnectionGroup;
use zirbana_state::Scope;

use crate::accounts::{Accounts, Secrets};
use crate::development::docker::LocalEngine;
use crate::host::ownership::checkout;
use crate::host::paths::EngineHome;
use crate::host::{Host, Run};
use crate::state::{Claim, ClaimStore, Review, Snapshot};
use crate::{DeploymentError, continuity, rotation};

// --- [TYPES] ---------------------------------------------------------------------------

pub(crate) struct Operator<'project> {
    pub document: &'project Document,
    pub environment: Option<&'project Environment>,
    pub host: &'project Host,
    pub project: Project,
    pub held: Secrets,
    pub accounts: Accounts,
    pub parallel: NonZero<usize>,
    pub group: ConnectionGroup,
    store: OnceCell<ClaimStore>,
    deferred_accounts: Option<OnceCell<Accounts>>,
}

impl<'project> Operator<'project> {
    pub(crate) fn connecting(run: &Run, document: &'project Document, environment: Option<&'project Environment>, host: &'project Host) -> Self {
        let project = match environment {
            None => checkout(&document.backend, &host.root),
            Some(named) if named.preview => crate::host::ownership::preview_project(&document.backend, named.id.name()),
            Some(named) => crate::observation::collection::project(document, named),
        };
        Self {
            document,
            environment,
            host,
            project,
            held: Secrets::default(),
            accounts: Accounts::default(),
            parallel: run.parallel,
            group: run.connections.clone(),
            store: OnceCell::new(),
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
        Ok(Self { accounts, deferred_accounts: None, ..self })
    }

    pub(crate) fn registry(&self) -> Result<Client, InvalidHost> {
        match self.deferred_accounts.as_ref().map_or(Some(&self.accounts), OnceCell::get) {
            Some(accounts) => accounts.credentials.registry(self.document, self.host),
            None => Secrets::supplier_registry(self.document, self.environment, self.host),
        }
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
        run.bounded(async || self.store().await).await?.claimed(run, &self.name(), scope, &self.host.claimant(command), work).await
    }

    pub(crate) async fn reviewed<T>(&self, run: &Run, scope: Scope, command: impl Display, work: impl AsyncFnOnce(Review<'_>) -> Result<T, DeploymentError>) -> Result<T, DeploymentError> {
        let reviewing = self.overlapping(run, scope, command, async |review| {
            let state = review.state();
            rotation::ensure_idle(&state, &self.name())?;
            continuity::ensure_idle(&state)?;
            work(review).await
        });
        reviewing.await
    }

    pub(crate) async fn overlapping<T>(&self, run: &Run, scope: Scope, command: impl Display, work: impl AsyncFnOnce(Review<'_>) -> Result<T, DeploymentError>) -> Result<T, DeploymentError> {
        run.bounded(async || self.store().await).await?.reviewed(run, &self.name(), scope, &self.host.claimant(command), work).await
    }

    // --- [MACHINES]

    pub(crate) async fn docker(&self, machine: Option<&Name>, state: &Snapshot) -> Result<Docker, DeploymentError> {
        match self.environment.zip(machine) {
            None => LocalEngine::find(EngineHome::User(&self.host.home))?.connect().await,
            Some((named, name)) => {
                let declared = named.machines.iter().find(|declared| declared.id.name() == name);
                let declared = declared.ok_or_else(|| DeploymentError::Unsupported { target: name.clone(), reason: format!("{} declares no machine with this name", named.id) })?;
                self.connections(named).docker(declared, state).await
            }
        }
    }

    pub(crate) fn machine_of<'state>(&self, instance: &Name, state: &'state Snapshot) -> Result<Option<&'state Name>, DeploymentError> {
        self.environment.map(|_| state.home(instance).ok_or_else(|| PlanError::unrecorded(instance).into())).transpose()
    }
}
