use std::collections::{BTreeMap, BTreeSet};

use itertools::Itertools;
use serde::Deserialize;
use serde_json::{Value, json};
use zirbana::reference::{Address, Segment};
use zirbana::{hosting::ServiceKind, names::Name, quantities::Size};
use zirbana_jobs::postgres::schema::{Installed, QueueDefinition, Schema};
use zirbana_placement::{
    catalog::{ServiceEngine, service_memory},
    services::{Instance, InstancePlacement, MessageBinding, ServicePlacement, Share, ShareKind},
};
use zirbana_placement::{connection::Bindings, placement::Placement};

use super::{
    Difference, Field, Reading, fields,
    resources::{known, standing},
};
use crate::plan::Planner;
use crate::services::{
    ServiceTarget,
    postgres::queues::{definitions, session},
    valkey,
};
use crate::state::Snapshot;
use crate::{
    DeploymentError,
    inventory::{Reached, each},
};

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Deserialize)]
struct ServerLimit {
    category: ServiceKind,
    memory: Option<Size>,
}

impl ServerLimit {
    fn bytes(self, engine: ServiceEngine) -> Reading { known(self.memory.or_else(|| service_memory(self.category, engine)).map(|Size(bytes)| bytes.get())) }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(super) async fn read(
    planner: &Planner<'_>,
    placement: &Placement,
    machines: &BTreeMap<Name, Reached>,
    state: &Snapshot,
    concerns: impl Fn(&Address) -> bool,
) -> Vec<Result<Option<Difference>, DeploymentError>> {
    let instances = &placement.resources.instances;
    let project = &planner.operator.project;
    let bindings = Bindings::new(instances);
    let declared = instances.iter().filter_map(|instance| {
        let machine = instance.placed.machine()?.name();
        let mut shares = instance.shares.iter().filter(|share| share.sources().any(&concerns)).peekable();
        (concerns(&instance.address()) || shares.peek().is_some()).then_some(())?;
        let (docker, _, observed) = machines.get(machine)?.engine.as_ref()?;
        let stored = state.services.stored(instance.name()).ok()?;
        let site = ServiceTarget { docker, project, stored, bound: planner.bound };
        let name = site.container();
        let present = |held| zirbana_docker::containers::name_of(held) == Some(name.as_str()) && zirbana_docker::containers::is_running(held);
        observed.containers.iter().any(present).then_some((instance, shares, site))
    });
    each(declared, planner.bound, async |(instance, shares, target)| match instance.placed.engine() {
        Some(ServiceEngine::Postgres) => queues(&instance.address(), shares, &bindings, target, state).await,
        Some(engine @ (ServiceEngine::Valkey | ServiceEngine::Redis)) => valkey_state(instance, shares, engine, target, state).await,
        _ => Vec::new(),
    })
    .await
    .into_iter()
    .flatten()
    .collect()
}

async fn queues<'share>(
    instance: &Address,
    shares: impl Iterator<Item = &'share Share>,
    bindings: &Bindings<'_, InstancePlacement>,
    target: ServiceTarget<'_>,
    state: &Snapshot,
) -> Vec<Result<Option<Difference>, DeploymentError>> {
    let stores = shares.filter_map(|share| {
        let ShareKind::Database { queues, streams, .. } = &share.kind else { return None };
        let work = standing(state, &share.owner)?;
        let declared = !queues.is_empty() || !streams.is_empty();
        let recorded = ["queues", "streams"].into_iter().any(|field| work.get(field).and_then(Value::as_array).is_some_and(|items| !items.is_empty()));
        (declared || recorded).then_some((share, work, queues, streams))
    });
    let answers = each(stores, target.bound, async |(share, work, queues, streams)| {
        let observed = async {
            let read = |field| work.get(field).map(serde_path_to_error::deserialize::<_, BTreeSet<MessageBinding>>).transpose().map(Option::unwrap_or_default);
            let [previous_queues, previous_streams] = ["queues", "streams"].try_map(read)?;
            let desired = definitions(share.object(), queues, streams, bindings)?;
            let previous = definitions(share.object(), &previous_queues, &previous_streams, bindings)?;
            let server = target.postgres()?;
            let observed = session(&server, share.object(), None, async |connection| Schema::default().installed(connection).await).await?;
            let actual = match observed {
                Installed::Absent => BTreeMap::new(),
                Installed::Current(current) => current.into_iter().filter(|(_, queue)| !queue.is_retired).map(|(name, queue)| (name, queue.definition)).collect(),
                Installed::Behind | Installed::Foreign => return Err(crate::storage::refused(&share.owner, "cannot read queue definitions from the installed jobs schema")),
            };
            let by_name = |definitions: Vec<QueueDefinition>| definitions.into_iter().map(|definition| (definition.name.clone(), definition)).collect::<BTreeMap<_, _>>();
            let (desired, previous) = (by_name(desired), by_name(previous));
            let names = queues.iter().chain(streams).chain(&previous_queues).chain(&previous_streams).unique_by(|message| &message.native_name);
            let subject = Some(format!("{instance}/{}", share.object()));
            let all = names.filter_map(|message| {
                let row = |definitions: &BTreeMap<String, QueueDefinition>| definitions.get(&message.native_name).map(|queue| json!(queue));
                let values = [&desired, &previous, &actual].map(row);
                Difference::of(message.name.clone(), subject.clone(), fields("definition", values.each_ref().map(Option::as_ref)))
            });
            Ok::<_, DeploymentError>(all.collect::<Vec<_>>())
        };
        observed.await.map_err(|error| error.at(share.owner.clone()))
    })
    .await;
    answers.into_iter().flatten_ok().map_ok(Some).collect()
}

async fn valkey_state<'share>(
    instance: &Instance<InstancePlacement>,
    shares: impl Iterator<Item = &'share Share>,
    engine: ServiceEngine,
    target: ServiceTarget<'_>,
    state: &Snapshot,
) -> Vec<Result<Option<Difference>, DeploymentError>> {
    let observed = valkey::connected(target, async |server| Ok(tokio::join!(server.statistics(), server.users()))).await;
    let (sample, users) = match observed {
        Ok(observed) => observed,
        Err(error) => return vec![Err(error.at(instance.address()))],
    };
    let address = instance.address().child(Segment::Runtime);
    let runtime = sample.map_err(DeploymentError::from).and_then(|sample| {
        let declared = ServerLimit { category: instance.category, memory: instance.memory }.bytes(engine);
        let held = standing(state, &address).map(serde_path_to_error::deserialize::<_, ServerLimit>).transpose()?;
        let recorded = held.map_or(Reading::Unknown, |limit| limit.bytes(engine));
        let bytes = sample.info.get("maxmemory").and_then(|value| value.parse::<u64>().ok()).ok_or_else(|| DeploymentError::Reported("INFO did not report maxmemory in bytes".to_owned()))?;
        let memory = Field::compared("maxmemory", [declared, recorded, Reading::Value(bytes.into())]);
        Ok(Difference::of(address.clone(), None, memory))
    });
    let runtime = runtime.map_err(|error| error.at(address));
    let users = match users {
        Ok(users) => users,
        Err(error) => return vec![runtime, Err(DeploymentError::from(error).at(instance.address()))],
    };
    let shares = shares.filter_map(|share| {
        let recorded = standing(state, &share.owner);
        let native = target.stored.instance.credentials.logins.get(&share.native_name).map_or(share.object(), |login| login.user.as_str());
        let enabled = users.contains(native.as_bytes());
        let presence = Field::compared("loginPresent", [json!(true).into(), recorded.map_or(Reading::Absent, |_| json!(true).into()), json!(enabled).into()]);
        Difference::of(share.owner.clone(), Some(native.to_owned()), presence)
    });
    core::iter::once(runtime).chain(shares.map(|difference| Ok(Some(difference)))).collect()
}
