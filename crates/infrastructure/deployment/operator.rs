use core::fmt::Display;

use zirbana::environment::Environment;
use zirbana::errors::Refusal;
use zirbana::literal;
use zirbana::machine::Machine;
use zirbana::names::Name;
use zirbana::project::Document;
use zirbana::reference::LOCAL;
use zirbana_docker::{Docker, Project};
use zirbana_placement::PlanError;
use zirbana_registry::AuthConfig;

use crate::DeploymentError;
use crate::accounts::requirements::{Scope, load_inputs, required};
use crate::accounts::{Accounts, Secrets};
use crate::development::guest;
use crate::host::paths::EngineHome;
use crate::host::{Host, Run, released};
use crate::machines::connections::Connections;
use crate::machines::servers;
use crate::network::Topology;
use crate::ownership::{checkout, project};
use crate::state::{Claim, ClaimStore, Snapshot};

// --- [TYPES] ---------------------------------------------------------------------------

pub(crate) struct Operator<'project> {
    pub document: &'project Document,
    pub environment: Option<&'project Environment>,
    pub host: &'project Host,
    pub project: Project,
    pub held: Secrets,
    pub missing: Vec<Refusal>,
    pub accounts: Accounts,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

impl<'project> Operator<'project> {
    pub(crate) async fn open(run: &Run, document: &'project Document, environment: Option<&'project Environment>, host: &'project Host, scope: Scope<'_>) -> Result<Self, DeploymentError> {
        run.bounded(async || {
            let (project, (held, missing, native)) = match environment {
                Some(named) => (project(&document.backend, named.id.name()), load_inputs(document, named, required(document, named, scope), host).await),
                None => (checkout(&document.backend, &host.root), (Secrets::default(), Vec::new(), false)),
            };
            let accounts = Accounts::new(&held.names, native);
            Ok(Self { document, environment, host, project, held, missing, accounts })
        })
        .await
    }

    pub(crate) fn name(&self) -> Name { self.environment.map_or_else(|| literal!(Name, LOCAL), |named| named.id.name().clone()) }

    pub(crate) fn registries(&self) -> AuthConfig { self.host.registries(self.held.docker_auth_config.as_ref()) }

    pub(crate) async fn store(&self) -> Result<ClaimStore, DeploymentError> {
        match self.environment {
            Some(_) => ClaimStore::declared(self.document, self.host, &self.held).await,
            None => Ok(ClaimStore::checkout(&self.host.home, &self.project.name).renaming(self.document)),
        }
    }

    pub(crate) async fn state(&self) -> Result<Snapshot, DeploymentError> { Ok(self.store().await?.read(&self.name()).await?) }

    pub(crate) async fn claimed<T>(
        &self,
        run: &Run,
        (scope, command): (zirbana_state::Scope, impl Display),
        work: impl AsyncFnOnce(&Claim) -> Result<T, DeploymentError>,
    ) -> Result<T, DeploymentError> {
        let store = run.bounded(async || self.store().await).await?;
        let claim = store.open(&self.name(), scope, &self.host.claimant(command)).await?;
        let outcome = run.bounded(async || work(&claim).await).await;
        released(claim, outcome).await
    }

    pub(crate) fn connections<'opened>(&'opened self, named: &'opened Environment) -> Connections<'opened> { Connections::new(&self.host.home, &self.project, named, &self.accounts, &self.held.names) }

    pub(crate) const fn topology<'opened>(&'opened self, named: &'opened Environment) -> Topology<'opened> {
        Topology { backend: &self.document.backend, environment: named, accounts: &self.accounts }
    }

    pub(crate) async fn docker(&self, machine: Option<&Name>, state: &Snapshot) -> Result<Docker, DeploymentError> {
        match self.environment.zip(machine) {
            None => Ok(guest::connect(EngineHome::User(&self.host.home)).await?),
            Some((named, name)) => {
                let declared = named.machines.iter().find(|declared| declared.id.name() == name);
                let declared = declared.ok_or_else(|| DeploymentError::Unsupported { target: name.clone(), reason: format!("{} declares no machine with this name", named.id) })?;
                self.connections(named).docker(declared, state).await
            }
        }
    }

    pub(crate) fn machine_of<'state>(&self, instance: &Name, state: &'state Snapshot) -> Result<Option<&'state Name>, DeploymentError> {
        self.environment.map(|_| state.contents.volumes.get(instance).ok_or_else(|| PlanError::unrecorded(instance).into())).transpose()
    }
}

impl Connections<'_> {
    pub(crate) async fn client(&self, machine: &Machine, state: &Snapshot) -> Result<zirbana_ssh::Client, DeploymentError> {
        machine.uses_ssh().ok_or_else(|| servers::unsupported(machine, format!("{} has no SSH transport", machine.capacity)))?;
        servers::observe(self, machine, state).await?.connected(machine.id.name())
    }

    pub(crate) async fn docker(&self, machine: &Machine, state: &Snapshot) -> Result<Docker, DeploymentError> { Ok(Docker::connect(zirbana_docker::Host::from(&self.client(machine, state).await?))?) }
}
