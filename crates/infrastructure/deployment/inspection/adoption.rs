use core::fmt;

use futures::future::OptionFuture;
use serde::{Deserialize, Serialize};
use zirbana::machine::Reach;
use zirbana::names::Name;
use zirbana::reference::{Address, Id, Kind};
use zirbana_provisioning::graph::Change;
use zirbana_state::Scope;

use crate::DeploymentError;
use crate::changes::execution::Executor;
use crate::changes::{Protections, acquisition_action};
use crate::machines::servers;
use crate::operator::Operator;
use crate::state::work::Work;
use crate::state::work::machines::MachineOrder;
use crate::state::{Identities, environment_address};

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct Adoption {
    pub environment: Name,
    pub machine: Id<{ Kind::Machine }>,
    pub ssh_host_key: String,
    pub allocation: Option<String>,
    pub changed: bool,
}

impl fmt::Display for Adoption {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
        let action = if self.changed { "Adopted" } else { "Confirmed" };
        write!(out, "{action} {} in {}", self.machine, self.environment)?;
        self.allocation.iter().try_for_each(|id| write!(out, " ({id})"))?;
        writeln!(out)
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

impl Operator<'_> {
    pub async fn adopt(&self, machine: &Id<{ Kind::Machine }>) -> Result<Adoption, DeploymentError> {
        let machine = self.require(machine)?;
        let order = match machine.reach() {
            Reach::Direct(..) => None,
            Reach::Found(_) => Some(MachineOrder::from(machine)),
            Reach::Created(_) | Reach::Priced => return Err(servers::unsupported(machine, "adoption requires a machine declared with `adopt` or `existing`")),
        };
        let address = Address::from(&machine.id);
        let scope = Scope::write([&address]).reading([environment_address()]);
        let adopting =
            self.claimed(scope, format!("state adopt {} {}", self.name(), machine.id.name()), async |claimed| {
                let recorded = claimed.state();
                let acquisition = match &order {
                    Some(order) if Identities::from(&*recorded).server(machine)?.is_none() => Some(Change {
                        protected: Protections::from(&claimed.view).covers(&address),
                        ..recorded.change(address.clone(), acquisition_action(&machine.origin), Work::Machine(order.clone()))
                    }),
                    Some(_) | None => None,
                };
                let is_acquired = acquisition.is_none();
                let acquiring = acquisition.map(|change| Executor { claimed: claimed.context(), .. }.perform(change, async |step| Box::pin(claimed.converge_server(machine, step, &recorded)).await));
                OptionFuture::from(acquiring).await.transpose()?;
                let state = claimed.state();
                let opening = claimed.run.bounded(async || match &order {
                    Some(_) => Box::pin(claimed.first_login(machine, (&*state).into())).await,
                    None => claimed.open(machine, (&*state).into()).await,
                });
                let ssh_host_key = claimed.enroll(machine, &state, &opening.await?).await?;
                let is_known = state.hosts.get(machine.id.name()) == Some(&ssh_host_key);
                let allocation = Identities::from(&*state).server(machine)?.map(|object| object.identity.id);
                Ok(Adoption { environment: claimed.name().clone(), machine: machine.id.clone(), ssh_host_key, allocation, changed: !(is_acquired && is_known) })
            });
        adopting.await
    }
}
