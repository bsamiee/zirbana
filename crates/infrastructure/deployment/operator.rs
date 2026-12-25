use core::fmt::Display;
use std::error::Report;

use tokio::sync::OnceCell;
use zirbana::environment::Environment;
use zirbana::errors::Refusal;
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
use crate::accounts::requirements::{Scope, load_inputs, required};
use crate::accounts::{Accounts, Secrets};
use crate::development::guest;
use crate::host::paths::EngineHome;
use crate::host::{Host, Run};
use crate::machines::connections::Connections;
use crate::machines::servers;
use crate::network::Topology;
use crate::ownership::{checkout, project};
use crate::state::{Claim, ClaimStore, Snapshot};
use crate::suppliers::Suppliers;

// --- [TYPES] ---------------------------------------------------------------------------

pub(crate) struct Operator<'project> {
    pub document: &'project Document,
    pub environment: Option<&'project Environment>,
    pub host: &'project Host,
    pub project: Project,
    pub held: Secrets,
    pub missing: Vec<Refusal>,
    pub accounts: Accounts,
    store: OnceCell<ClaimStore>,
    group: ConnectionGroup,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

impl<'project> Operator<'project> {
    pub(crate) async fn open(run: &Run, document: &'project Document, environment: Option<&'project Environment>, host: &'project Host, scope: Scope<'_>) -> Result<Self, DeploymentError> {
        let is_planned = matches!(scope, Scope::Deploy(_));
        run.bounded(async || {
            let (project, (mut held, missing, native)) = match environment {
                Some(named) => (project(&document.backend, named.id.name()), load_inputs(document, named, required(document, named, scope), host).await),
                None => (checkout(&document.backend, &host.root), (Secrets::default(), Vec::new(), false)),
            };
            held.unread.take_if(|_| !is_planned).map_or(Ok(()), Err)?;
            let accounts = Accounts::new(&held.names, native);
            Ok(Self { document, environment, host, project, held, missing, accounts, store: OnceCell::new(), group: run.connections.clone() })
        })
        .await
    }

    pub(crate) fn name(&self) -> Name { self.environment.map_or_else(|| literal!(Name, LOCAL), |named| named.id.name().clone()) }

    pub(crate) fn registry(&self) -> Result<Client, InvalidHost> { self.host.registry(self.document, self.held.docker_auth_config.as_ref()) }

    pub(crate) async fn store(&self) -> Result<&ClaimStore, DeploymentError> {
        let opened = self.store.get_or_try_init(async || match self.environment {
            Some(_) => ClaimStore::declared(self.document, self.host, &self.held).await,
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

    pub(crate) fn connections<'opened>(&'opened self, named: &'opened Environment) -> Connections<'opened> {
        Connections::new(&self.host.home, &self.project, named, &self.accounts, &self.held.names, self.group.clone())
    }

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
        self.environment.map(|_| state.volumes.get(instance).ok_or_else(|| PlanError::unrecorded(instance).into())).transpose()
    }
}

impl Connections<'_> {
    pub(crate) async fn client(&self, machine: &Machine, state: &Snapshot) -> Result<zirbana_ssh::Client, DeploymentError> {
        (machine.reach() != Reach::Priced).ok_or_else(|| servers::unsupported(machine, format!("{} has no SSH transport", machine.capacity)))?;
        self.open(machine, state.into()).await
    }

    pub(crate) async fn docker(&self, machine: &Machine, state: &Snapshot) -> Result<Docker, DeploymentError> { Ok(Docker::connect(zirbana_docker::Host::from(&self.client(machine, state).await?))?) }
}
