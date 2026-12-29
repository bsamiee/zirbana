use core::fmt::Display;
use core::num::NonZero;
use std::error::Report;

use tokio::sync::OnceCell;
use zirbana::environment::Environment;
use zirbana::literal;
use zirbana::machine::{Machine, Reach};
use zirbana::names::Name;
use zirbana::project::Document;
use zirbana::reference::LOCAL;
use zirbana_docker::{Docker, Project};
use zirbana_placement::PlanError;
use zirbana_registry::Client;
use zirbana_registry::credentials::InvalidHost;
use zirbana_ssh::ConnectionGroup;

use crate::DeploymentError;
use crate::accounts::{Accounts, Secrets};
use crate::development::guest;
use crate::host::paths::EngineHome;
use crate::host::{Host, Run};
use crate::machines::connections::Connections;
use crate::machines::servers;
use crate::network::Topology;
use crate::ownership::checkout;
use crate::state::{Claim, ClaimStore, Snapshot};
use crate::suppliers::Suppliers;

// --- [TYPES] ---------------------------------------------------------------------------

pub(crate) struct Operator<'project> {
    pub document: &'project Document,
    pub environment: Option<&'project Environment>,
    pub host: &'project Host,
    pub project: Project,
    pub held: Secrets,
    pub accounts: Accounts,
    pub parallel: NonZero<usize>,
    store: OnceCell<ClaimStore>,
    deferred_accounts: Option<OnceCell<Accounts>>,
    group: ConnectionGroup,
}

impl<'project> Operator<'project> {
    pub(crate) fn connecting(run: &Run, document: &'project Document, environment: Option<&'project Environment>, host: &'project Host) -> Self {
        let project = match environment {
            None => checkout(&document.backend, &host.root),
            Some(named) if named.preview => crate::ownership::preview_project(&document.backend, named.id.name()),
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
            store: OnceCell::new(),
            deferred_accounts: Some(OnceCell::new()),
            group: run.connections.clone(),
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

    pub(crate) fn registry(&self) -> Result<Client, InvalidHost> { self.accounts.credentials.registry(self.document, self.host) }

    // --- [STATE]

    pub(crate) async fn store(&self) -> Result<&ClaimStore, DeploymentError> {
        let opened = self.store.get_or_try_init(async || match self.environment {
            Some(named) => ClaimStore::declared(self.document, self.host, Some(named)).await.map(|store| if named.preview { store.previews().renaming(self.document) } else { store }),
            None => Ok(ClaimStore::local(self.document, self.host)),
        });
        opened.await
    }

    pub(crate) async fn state(&self) -> Result<Snapshot, DeploymentError> { Ok(self.store().await?.read(&self.name()).await?) }

    pub(crate) async fn known_state(&self) -> Result<Snapshot, DeploymentError> {
        match (self.environment, self.state().await) {
            (None, Err(error)) => {
                tracing::warn!(error = %Report::new(error), "could not read the records of local services, so they answer without their credentials");
                Ok(Snapshot::default())
            }
            (_, state) => state,
        }
    }

    pub(crate) async fn claimed<T>(&self, run: &Run, scope: zirbana_state::Scope, command: impl Display, work: impl AsyncFnOnce(&Claim) -> Result<T, DeploymentError>) -> Result<T, DeploymentError> {
        run.bounded(async || self.store().await).await?.claimed(run, &self.name(), scope, &self.host.claimant(command), work).await
    }

    pub(crate) async fn reviewed<T>(
        &self,
        run: &Run,
        scope: zirbana_state::Scope,
        command: impl Display,
        work: impl AsyncFnOnce(crate::state::Review<'_>) -> Result<T, DeploymentError>,
    ) -> Result<T, DeploymentError> {
        run.bounded(async || self.store().await).await?.reviewed(run, &self.name(), scope, &self.host.claimant(command), work).await
    }

    // --- [MACHINES]

    pub(crate) fn connections<'opened>(&'opened self, named: &'opened Environment) -> Connections<'opened> { Connections::new(self, named, self.group.clone()) }

    pub(crate) const fn suppliers<'opened>(&'opened self, connections: &'opened Connections<'opened>, claim: &'opened Claim, state: &'opened Snapshot) -> Suppliers<'opened> {
        Suppliers { backend: &self.document.backend, connections, claim, state, .. }
    }

    pub(crate) const fn topology<'opened>(&'opened self, named: &'opened Environment) -> Topology<'opened> {
        Topology { backend: &self.document.backend, environment: named, accounts: &self.accounts, .. }
    }

    pub(crate) async fn docker(&self, machine: Option<&Name>, state: &Snapshot) -> Result<Docker, DeploymentError> {
        match self.environment.zip(machine) {
            None => guest::reached(EngineHome::User(&self.host.home)).await?.map_err(|(refused, _)| refused.into()),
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

// --- [OPERATIONS] ----------------------------------------------------------------------

impl Connections<'_> {
    pub(crate) async fn client(&self, machine: &Machine, state: &Snapshot) -> Result<zirbana_ssh::Client, DeploymentError> {
        (machine.reach() != Reach::Priced).ok_or_else(|| servers::unsupported(machine, format!("{} has no SSH transport", machine.capacity)))?;
        self.open(machine, state.into()).await
    }

    pub(crate) async fn docker(&self, machine: &Machine, state: &Snapshot) -> Result<Docker, DeploymentError> { Ok(Docker::connect(zirbana_docker::Host::from(&self.client(machine, state).await?))?) }
}
