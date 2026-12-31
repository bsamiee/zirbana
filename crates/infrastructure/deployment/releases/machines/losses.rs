use std::collections::BTreeMap;
use std::error::Report;

use futures::{StreamExt, stream};
use itertools::{Either, Itertools};
use zirbana::machine::Machine;
use zirbana::reference::{Address, Id, Kind};
use zirbana_compute::fencing::Halted;
use zirbana_compute::health::Health;
use zirbana_monitoring::contact::{Contact, Silence, StoreTime, losses};

use super::is_overdue;
use crate::DeploymentError;
use crate::observation::Contacts;
use crate::operator::Operator;
use crate::state::Snapshot;
use crate::state::availability::Confirmation;
use crate::state::work::lifecycle::{Downtime, MachineLoss};

// --- [OPERATIONS] ----------------------------------------------------------------------

impl Operator<'_> {
    pub(super) async fn losses(&self, state: &Snapshot) -> Result<BTreeMap<Id<{ Kind::Machine }>, MachineLoss>, DeploymentError> {
        let Some(recovery) = self.environment.recovery.automatic().filter(|_| !state.is_stopped()) else { return Ok(BTreeMap::new()) };
        let Contacts { roster, machines: contacts, routes } = self.contacts().await?;
        let now = roster.at;
        let is_serving = |machine: &Id<{ Kind::Machine }>| routes.iter().any(|(route, contact)| matches!(contact, Contact::Reachable { .. }) && Address::from(machine).contains(route));
        let contacts = contacts.into_iter().map(|(machine, contact)| match contact {
            Contact::Silent(silence) => {
                let since = state.returning_since(machine.name()).map_or(silence.since, |returned| silence.since.max(StoreTime(returned)));
                (machine, Contact::Silent(Silence { since, ..silence }))
            }
            contact @ (Contact::Reachable { .. } | Contact::Unknown { .. }) => (machine, contact),
        });
        let contacts = contacts.collect::<BTreeMap<_, _>>();
        let is_missed = |machine: &&Machine| {
            let stage = state.machine_operation(machine.id.name()).and_then(|open| open.stage);
            let is_silent = match (contacts.get(&machine.id), stage.map_or(Downtime::Unplanned, |stage| stage.properties().downtime)) {
                (None | Some(Contact::Reachable { .. }), _) | (_, Downtime::Indefinite) | (Some(Contact::Unknown { .. }), Downtime::Limited) => false,
                (Some(Contact::Silent(silence)), Downtime::Limited) => is_overdue(machine, silence.since.0, now.0),
                (Some(Contact::Silent(_) | Contact::Unknown { .. }), Downtime::Unplanned) => true,
            };
            is_silent && state.availability(machine).retains_work()
        };
        let confirming = stream::iter(self.environment.machines.iter().filter(is_missed)).map(async |machine| {
            let reason = self.confirmed_loss(state, machine).await.unwrap_or_else(|error| {
                tracing::warn!(machine = %machine.id, error = %Report::new(error), "the supplier of a silent machine did not say how it is");
                None
            });
            (&machine.id, reason)
        });
        let confirming = confirming.buffer_unordered(self.run.parallel.get()).collect::<Vec<_>>().await;
        let (confirmed, silent): (Vec<_>, Vec<_>) = confirming.into_iter().partition_map(|(machine, reason)| match reason {
            Some(reason) => Either::Left((machine.clone(), MachineLoss { since: now.0, confirmation: Confirmation::Supplier { reason }, .. })),
            None => Either::Right(machine),
        });
        let observed = losses(silent.into_iter().filter_map(|machine| contacts.get_key_value(machine)), is_serving, recovery.after.into(), now).filter_map(|(machine, verdict)| match verdict {
            Ok(Silence { since, observers, of }) => Some((machine.clone(), MachineLoss { since: since.0, confirmation: Confirmation::Observers { observers, of }, .. })),
            Err(doubt) => {
                tracing::info!(%machine, %doubt, "a silent machine is not taken for lost");
                None
            }
        });
        Ok(observed.chain(confirmed).collect())
    }

    pub(crate) async fn confirmed_loss(&self, state: &Snapshot, machine: &Machine) -> Result<Option<String>, DeploymentError> {
        let Some(server) = state.server(&machine.id) else { return Ok(None) };
        let account = self.accounts.compute(&machine.capacity, Some(&server.identity.id)).await?;
        let health = match Halted::read(account.machines(), server).await? {
            (_, Some(halted)) => return Ok(Some(halted.to_string())),
            (Some(observed), None) => account.compute().health(&observed).await?.host,
            (None, None) => Health::Unreported,
        };
        Ok(match health {
            Health::Impaired { reason, .. } => Some(reason.unwrap_or_else(|| format!("the host of server {} is impaired", server.identity.id))),
            Health::Unreported | Health::Undetermined | Health::Healthy => None,
        })
    }
}
