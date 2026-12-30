use core::fmt;

use serde::Serialize;
use zirbana::machine::Reach;
use zirbana::names::Name;
use zirbana::project::Document;
use zirbana::reference::{Address, Id, Kind};
use zirbana_provisioning::graph::{Change, Graph};
use zirbana_state::Scope;

use super::declared_machine;
use crate::DeploymentError;
use crate::accounts::compute::provider;
use crate::changes::execution::Executor;
use crate::changes::{acquisition_action, change, protected};
use crate::definition::target;
use crate::host::{Host, Run};
use crate::machines::servers;
use crate::operator::Operator;
use crate::state::environment_address;
use crate::state::work::Work;
use crate::state::work::machines::MachineOrder;

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Serialize, schemars::JsonSchema)]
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

pub async fn adopt(run: &Run, document: &Document, host: &Host, environment: &Name, machine: &Name) -> Result<Adoption, DeploymentError> {
    let named = target::environment(document, environment)?;
    let machine = declared_machine(named, machine)?;
    let order = match machine.reach() {
        Reach::Direct(..) => None,
        Reach::Found(_) => Some(MachineOrder::from(machine)),
        Reach::Created(_) | Reach::Priced => return Err(servers::unsupported(machine, "adoption requires a machine declared with `adopt` or `existing`")),
    };
    let (name, address, supplier) = (machine.id.name(), Address::from(&machine.id), provider(&machine.capacity));
    let operator = Operator::connecting(run, document, Some(named), host);
    let scope = Scope::write([&address]).reading([environment_address()]);
    let adopting =
        operator.claimed(run, scope, format!("state adopt {environment} {name}"), async |claim| {
            let (connections, recorded) = (operator.connections(named), claim.state());
            let acquisition = match &order {
                Some(order) if recorded.acquired(&address, &machine.origin, supplier)?.is_none() => Some(Change {
                    protected: protected(document, Some(named)).contains(&address),
                    ..change(&recorded, address.clone(), acquisition_action(&machine.origin), Work::Machine(order.clone()))
                }),
                Some(_) | None => None,
            };
            let is_acquired = acquisition.is_none();
            let acquiring =
                Executor { run, claim, .. }.execute(Graph::new(acquisition, [])?, async |step| Box::pin(servers::converge(&connections, machine, None, |_| Ok(None), step, &recorded)).await);
            acquiring.await.completed()?;
            let state = claim.state();
            let opening = run.bounded(async || match &order {
                Some(_) => Box::pin(servers::first_login(&connections, machine, (&*state).into())).await,
                None => connections.open(machine, (&*state).into()).await,
            });
            let ssh_host_key = connections.enroll(claim, machine, &state, &opening.await?).await?;
            let is_known = state.hosts.get(name) == Some(&ssh_host_key);
            let allocation = state.acquired(&address, &machine.origin, supplier)?.map(|object| object.identity.id);
            Ok(Adoption { environment: environment.clone(), machine: machine.id.clone(), ssh_host_key, allocation, changed: !(is_acquired && is_known) })
        });
    adopting.await
}
