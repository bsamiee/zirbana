use core::fmt::Display;
use std::sync::Arc;

use zirbana::names::Name;
use zirbana::reference::RecordedAddress;
use zirbana_accounts_tests::Outcome;
use zirbana_declarations::{Backend, Environment, backend, environment};
use zirbana_deployment::Absence;
use zirbana_deployment::host::ownership::project;

use super::{Deployment, Plan};
use crate::support::checkout::Workspace;
use crate::support::containers::Containers;
use crate::support::machines::Machine;
use crate::support::{Invocation, Report, unique};

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(derive_more::Deref)]
pub(crate) struct Neighbor<'case> {
    #[deref]
    workspace: Workspace,
    pub(crate) machine: &'case Machine,
    pub(crate) docker: Containers,
}

impl Neighbor<'_> {
    pub(crate) fn production(&self) -> Environment { environment("production").machines(self.machine) }
    pub(crate) async fn apply(&self) -> Outcome<Report> { self.engine(&["apply", "production"]).report().await }
    pub(crate) async fn converge(&self) -> Outcome { self.apply().await?.whole().map_err(|failure| format!("{}: {failure}", self.environment()).into()) }

    pub(crate) async fn deploy(&self, backend: &Backend) -> Outcome {
        self.declare(backend)?;
        self.converge().await
    }

    pub(crate) async fn borrows<const COUNT: usize>(&self, contracts: [String; COUNT], borrowing: impl Fn(&[String; COUNT]) -> Backend) -> Outcome {
        self.declare(&borrowing(&contracts))?;
        let (_, plan) = self.engine(&["plan", "production"]).answered::<Plan>().await?;
        let pinned = contracts.try_map(|contract| {
            let missing = plan.imports.get(&contract.parse::<RecordedAddress>()?).and_then(|import| import.missing.as_ref());
            let pin = if let Some(Absence::Unpinned { pin }) = missing { Some(pin.to_string()) } else { None };
            Outcome::Ok(pin.ok_or_else(|| format!("the plan of {} asks for no revision of {contract}: {missing:?}", self.environment()))?)
        });
        Ok(self.declare(&borrowing(&pinned?))?)
    }

    pub(crate) async fn obtains<const MACHINES: usize, const COUNT: usize>(
        &self,
        lender: &Deployment<MACHINES>,
        contracts: [String; COUNT],
        borrowing: impl Fn(&[String; COUNT]) -> Backend,
    ) -> Outcome {
        self.borrows(contracts, borrowing).await?;
        self.apply().await?;
        lender.converge().await?;
        self.converge().await
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

impl<const MACHINES: usize> Deployment<MACHINES> {
    pub(crate) fn beside<'case>(&self, machine: &'case Machine, purpose: &str) -> Outcome<Neighbor<'case>> {
        let name = Name::try_new(unique(purpose))?;
        let workspace = Workspace {
            project: project(&name, &self.author.environment),
            credentials: self.credentials.clone(),
            base: self.stored(backend(name.to_string())),
            environment: self.author.environment.clone(),
            settings: self.settings.clone(),
            inherits: self.inherits,
            resolver: self.resolver.clone(),
            ..Workspace::local(Arc::clone(&self.home), name)?
        };
        let docker = Containers::of(&machine.docker, &workspace.project);
        Ok(Neighbor { workspace, machine, docker })
    }
}

impl Workspace {
    pub(crate) fn environment(&self) -> String { format!("{}/{}", self.backend, self.environment) }
    pub(crate) fn lends(&self, object: impl Display) -> String { format!("{}/{object}", self.environment()) }
}
