use std::collections::{BTreeMap, BTreeSet};

use itertools::Itertools;
use serde_json::{Value, json};
use zirbana::{names::Name, quantities::Size, reference::Segment};
use zirbana_jobs::postgres::schema::{Installed, QueueDefinition, Schema};
use zirbana_placement::{
    catalog::ServiceEngine,
    services::{Instance, InstancePlacement, MessageBinding, ServicePlacement, ShareKind},
};
use zirbana_placement::{connection::Bindings, placement::Placement};

use super::{
    Difference, Field, Reading, fields,
    resources::{known, standing},
};
use crate::plan::Planner;
use crate::services::{
    ServiceTarget,
    postgres::queues::{QueueRequest, session},
    valkey,
};
use crate::state::Snapshot;
use crate::{
    DeploymentError,
    inventory::{Reached, each},
};

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(super) async fn read(planner: &Planner<'_>, placement: &Placement, machines: &BTreeMap<Name, Reached>, state: &Snapshot) -> Vec<Result<Option<Difference>, DeploymentError>> {
    let instances = &placement.resources.instances;
    let project = &planner.operator.project;
    let bindings = Bindings::new(instances);
    let declared = instances.iter().filter_map(|instance| {
        let machine = instance.placed.machine()?.name();
        let (docker, _, observed) = machines.get(machine)?.engine.as_ref()?;
        let stored = state.services.stored(instance.name()).ok()?;
        let site = ServiceTarget { docker, project, stored, bound: planner.bound };
        let name = site.container();
        let present = |held| zirbana_docker::containers::name_of(held) == Some(name.as_str()) && zirbana_docker::containers::is_running(held);
        observed.containers.iter().any(present).then_some((instance, site))
    });
    each(declared, planner.bound, async |(instance, target)| match instance.placed.engine() {
        Some(ServiceEngine::Postgres) => queues(instance, &bindings, target, state).await,
        Some(ServiceEngine::Valkey | ServiceEngine::Redis) => valkey_state(instance, target, state).await,
        _ => Vec::new(),
    })
    .await
    .into_iter()
    .flatten()
    .collect()
}

async fn queues(instance: &Instance<InstancePlacement>, bindings: &Bindings<'_, InstancePlacement>, target: ServiceTarget<'_>, state: &Snapshot) -> Vec<Result<Option<Difference>, DeploymentError>> {
    let stores = instance.shares.iter().filter_map(|share| {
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
            let desired = QueueRequest::resolve(share.object(), queues, streams, bindings)?;
            let previous = QueueRequest::resolve(share.object(), &previous_queues, &previous_streams, bindings)?;
            let server = target.postgres()?;
            let observed = session(server.endpoints, share.object(), async |connection| Schema::default().installed(connection).await).await?;
            let actual = match observed {
                Installed::Absent => BTreeMap::new(),
                Installed::Current(current) => current.into_iter().filter(|(_, queue)| !queue.is_retired).map(|(name, queue)| (name, queue.definition)).collect(),
                Installed::Behind | Installed::Foreign => return Err(crate::storage::refused(&share.owner, "cannot read queue definitions from the installed jobs schema")),
            };
            let by_name = |definitions: Vec<QueueDefinition>| definitions.into_iter().map(|definition| (definition.name.clone(), definition)).collect::<BTreeMap<_, _>>();
            let (desired, previous) = (by_name(desired.definitions), by_name(previous.definitions));
            let names = queues.iter().chain(streams).chain(&previous_queues).chain(&previous_streams).unique_by(|message| &message.native_name);
            let subject = Some(format!("{}/{}", instance.address(), share.object()));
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
    answers
        .into_iter()
        .flat_map(|answer| match answer {
            Ok(differences) => differences.into_iter().map(|difference| Ok(Some(difference))).collect(),
            Err(error) => vec![Err(error)],
        })
        .collect()
}

async fn valkey_state(instance: &Instance<InstancePlacement>, target: ServiceTarget<'_>, state: &Snapshot) -> Vec<Result<Option<Difference>, DeploymentError>> {
    let observed = valkey::connected(target, async |server| {
        let (statistics, users) = tokio::join!(server.statistics(), server.users());
        Ok((statistics?, users?))
    })
    .await;
    let (sample, users) = match observed {
        Ok(observed) => observed,
        Err(error) => return vec![Err(error.at(instance.address()))],
    };
    let address = instance.address().child(Segment::Runtime);
    let remembered = standing(state, &address).and_then(|work| work.get("memory")).and_then(|memory| serde_path_to_error::deserialize::<_, Size>(memory).ok());
    let limit = |size: Option<Size>| known(size.map(|size| size.0.get()));
    let actual = sample.info.get("maxmemory").and_then(|value| value.parse::<u64>().ok());
    let memory = Field::compared("maxmemory", [limit(instance.memory), limit(remembered), known(actual)]);
    let runtime = Difference::of(address, None, memory);
    let shares = instance.shares.iter().filter_map(|share| {
        let recorded = standing(state, &share.owner);
        let native = target.stored.instance.credentials.logins.get(&share.native_name).map_or(share.object(), |login| login.user.as_str());
        let enabled = users.iter().any(|user| user == native);
        let presence = Field::compared("loginPresent", [json!(true).into(), recorded.map_or(Reading::Absent, |_| json!(true).into()), json!(enabled).into()]);
        Difference::of(share.owner.clone(), Some(native.to_owned()), presence)
    });
    runtime.into_iter().chain(shares).map(|difference| Ok(Some(difference))).collect()
}
