use std::collections::{BTreeMap, BTreeSet};

use futures::{StreamExt, stream};
use itertools::{Either, Itertools};
use uuid::Uuid;
use zirbana::environment::Environment;
use zirbana::names::Name;
use zirbana::reference::{Address, EnvironmentAddress, Segment};
use zirbana_placement::catalog::ServiceEngine;
use zirbana_placement::services::Instance;
use zirbana_postgres::Demand;

use super::Consumer;
use crate::DeploymentError;
use crate::definition::target::placement;
use crate::errors::refused;
use crate::host::Run;
use crate::operator::Operator;
use crate::services::{ServiceTarget, postgres};
use crate::state::clients::{Client, Credential, LoginReference};
use crate::state::record::InstanceRecord;
use crate::state::{Claim, Snapshot};

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Default)]
struct Settled {
    logins: Vec<LoginReference>,
    failures: Vec<(Address, DeploymentError)>,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

// --- [RECORDS]

fn login_address(object: &Address, EnvironmentAddress { backend, environment }: &EnvironmentAddress) -> Address {
    object.join([Segment::Backend(backend.clone()), Segment::Environment(environment.name().clone())])
}

impl Snapshot {
    pub(crate) fn granted_credential(&self, object: &Address, consumer: &EnvironmentAddress, revision: Uuid) -> Option<(Uuid, &Credential)> {
        let address = login_address(object, consumer);
        self.services.instances.values().find_map(|server| server.clients.get(&address, revision).and_then(Client::credential))
    }

    fn admit<P>(&mut self, instances: &[Instance<P>], consumers: impl IntoIterator<Item = (Address, Consumer)>, is_writable: impl Fn(&Address) -> bool) {
        let homes = instances.iter().flat_map(|instance| instance.shares.iter().map(move |share| (&share.owner, (instance.name(), share)))).collect::<BTreeMap<_, _>>();
        let consumers = consumers.into_iter().map(|(object, consumer)| ((login_address(&object, &consumer.environment), consumer.revision), (homes.get(&object), consumer)));
        let consumers = consumers.collect::<BTreeMap<_, _>>();
        let databases = self.services.instances.iter_mut().filter(|(_, server)| server.ownership.as_deref().is_some_and(|ownership| ownership.engine == ServiceEngine::Postgres));
        for (name, server) in databases.filter(|(name, server)| is_writable(&server.address(name))) {
            let here = consumers.iter().filter(|(_, (home, _))| home.is_none_or(|(instance, _)| *instance == name)).collect::<Vec<_>>();
            for (key, (home, consumer)) in &here {
                let Some(client) = server.clients.admit(key, home.map(|(_, share)| *share), consumer.access) else { continue };
                let replicas = consumer.replicas();
                client.serve(Demand { replicas, surge: replicas, reserved_connections: consumer.reserved_connections() });
                client.end_former(|generation| consumer.has_left(generation));
                if consumer.is_replaced {
                    client.issue();
                }
            }
            server.clients.end_absent(&here.into_iter().map(|(key, _)| key).collect::<BTreeSet<_>>());
        }
    }

    pub(crate) fn server_machine(&self, name: &Name) -> Option<Name> {
        let serving = || self.record(&self.services.address(name).child(Segment::Runtime))?.current.as_ref()?.work.get("on")?.as_str()?.parse::<Address>().ok();
        self.home(name).cloned().or_else(|| serving()?.root().try_as_machine_ref().cloned())
    }
}

// --- [CONSUMERS]

pub(crate) async fn admit(operator: &Operator<'_>, named: &Environment, claim: &Claim, consumers: impl IntoIterator<Item = (Address, Consumer)>) -> Result<(), DeploymentError> {
    let resources = placement(operator.document, named, &claim.state().native())?.resources;
    claim
        .update(|draft| {
            draft.admit(&resources.instances, consumers, |server| claim.writes(server));
            Ok(())
        })
        .await
}

pub(crate) async fn settle(run: &Run, operator: &Operator<'_>, named: &Environment, claim: &Claim) -> Result<Vec<(Address, DeploymentError)>, DeploymentError> {
    let state = &claim.state();
    let servers = state.services.instances.iter().filter(|(name, server)| !state.is_stopped() && !server.clients.is_settled() && claim.writes(&server.address(name)));
    let servers = servers.map(|(name, instance)| InstanceRecord { name, instance }).collect::<Vec<_>>();
    if servers.is_empty() {
        return Ok(Vec::new());
    }
    let instances = placement(operator.document, named, &state.native())?.resources.instances;
    let settling = stream::iter(servers).map(async |stored| (stored.name, Box::pin(settle_server(run, operator, named, claim, (state, stored), &instances)).await));
    let settled = settling.buffer_unordered(run.parallel.get()).collect::<Vec<_>>().await;
    let (reached, unreached): (Vec<_>, Vec<_>) = settled.into_iter().partition_map(|(name, settled)| match settled {
        Ok(settled) => Either::Left((name, settled)),
        Err(error) => Either::Right((state.services.address(name), error)),
    });
    claim
        .update(|draft| {
            for (name, Settled { logins, .. }) in &reached {
                if let Some(server) = draft.services.instances.get_mut(*name) {
                    logins.iter().for_each(|login| server.clients.settle(login));
                }
            }
            Ok::<_, DeploymentError>(())
        })
        .await?;
    Ok(unreached.into_iter().chain(reached.into_iter().flat_map(|(_, settled)| settled.failures)).collect())
}

// --- [SERVERS]

async fn settle_server<P>(
    run: &Run,
    operator: &Operator<'_>,
    named: &Environment,
    claim: &Claim,
    (state, stored): (&Snapshot, InstanceRecord<'_>),
    instances: &[Instance<P>],
) -> Result<Settled, DeploymentError> {
    let address = state.services.address(stored.name).child(Segment::Runtime);
    let machine = state.server_machine(stored.name).and_then(|home| named.machines.iter().find(|machine| *machine.id.name() == home));
    let machine = machine.ok_or_else(|| refused(&address, "runs on no machine of this environment"))?;
    let docker = claim.fenced(run.bounded(async || operator.connections(named).docker(machine, state).await).await?);
    let target = ServiceTarget { docker: &docker, project: &operator.project, stored, bound: run.parallel };
    let shares = instances.iter().find(|instance| instance.name() == stored.name).map_or_default(|instance| instance.shares.as_slice());
    let clients = &stored.instance.clients;
    let mut settled = Settled::default();
    let pending = clients.pending().collect::<Vec<_>>();
    if !pending.is_empty() {
        claim.admit().await?;
        let issued = run.bounded(async || postgres::issue_clients(target, shares, instances, state).await).await;
        match DeploymentError::contained(issued)? {
            Ok(()) => settled.logins = pending,
            Err(error) => settled.failures.push((address, error)),
        }
    }
    for login in clients.ending() {
        claim.admit().await?;
        let ended = run.bounded(async || postgres::end_clients(target, clients.ended_users(&login)).await).await;
        match DeploymentError::contained(ended)? {
            Ok(()) => settled.logins.push(login),
            Err(error) => settled.failures.push((login.address, error)),
        }
    }
    Ok(settled)
}
