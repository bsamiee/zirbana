use std::collections::BTreeMap;

use serde_json::json;
use zirbana::reference::{Address, Segment};
use zirbana::{names::Name, quantities::Size};
use zirbana_placement::catalog::ServiceEngine;
use zirbana_placement::placement::Placement;
use zirbana_placement::services::{Hosting, Instance, ServicePlacement, Share};
use zirbana_valkey::LoginState;

use super::{Difference, Field, Reading};
use crate::machines::hosts::{Engine, Reached};
use crate::plan::Planner;
use crate::plan::inventory::each;
use crate::services::{ServiceTarget, valkey};
use crate::state::Snapshot;
use crate::state::work::Resource;
use crate::state::work::servers::Server;
use crate::{DeploymentError, FailureClass};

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
    let declared = instances.iter().filter_map(|instance| {
        let stored = state.writer(instance.name()).ok()?;
        let mut shares = instance.shares.iter().filter(|share| share.sources().any(&concerns)).peekable();
        (concerns(&instance.address()) || shares.peek().is_some()).then_some(())?;
        let Engine { docker, observed, .. } = machines.get(stored.machine?.name())?.engine.as_ref()?;
        let site = ServiceTarget { docker, project, stored, bound: planner.bound };
        let name = site.container();
        let is_present = observed.containers.iter().any(|held| held.name == name.as_str() && held.is_running());
        is_present.then_some((instance, shares, site))
    });
    each(declared, planner.bound, async |(instance, shares, target)| match instance.hosting.engine() {
        Some(engine @ (ServiceEngine::Valkey | ServiceEngine::Redis)) => valkey_state(instance, shares, engine, target, state).await,
        _ => Vec::new(),
    })
    .await
    .into_iter()
    .flatten()
    .collect()
}

async fn valkey_state<'share>(
    instance: &Instance<Hosting>,
    shares: impl Iterator<Item = &'share Share>,
    engine: ServiceEngine,
    target: ServiceTarget<'_>,
    state: &Snapshot,
) -> Vec<Result<Option<Difference>, DeploymentError>> {
    let shares = shares.collect::<Vec<_>>();
    let grants = valkey::grants(*target.stored, shares.iter().map(|share| share.native_name.as_str()));
    let observed = valkey::connected(target, async |server| Ok(tokio::join!(server.statistics(), server.login_states(&grants)))).await;
    let (sample, logins) = match observed {
        Ok(observed) => observed,
        Err(error) => return vec![Err(error.at(instance.address()))],
    };
    let address = instance.address().child(Segment::Runtime);
    let runtime = sample.map_err(DeploymentError::from).and_then(|sample| {
        let limit = |category, memory: Option<Size>| Reading::known(memory.or_else(|| engine.memory(category)).map(|Size(bytes)| bytes.get()));
        let recorded = state.work(&address).and_then(Server::work).map_or(Reading::Unknown, |server| limit(server.category, server.memory));
        let bytes = sample.max_memory().ok_or_else(|| DeploymentError::reported(FailureClass::Unavailable, "INFO did not report maxmemory in bytes"))?;
        let memory = Field::compared("maxmemory", [limit(instance.category, instance.memory), recorded, Reading::Value(bytes.into())]);
        Ok(Difference::of(address.clone(), None, memory))
    });
    let runtime = runtime.map_err(|error| error.at(address));
    let logins = match logins {
        Ok(logins) => logins,
        Err(error) => return vec![runtime, Err(DeploymentError::from(error).at(instance.address()))],
    };
    let shares = shares.into_iter().filter_map(|share| {
        let user = target.stored.login(&share.native_name).map_or(share.object(), |(user, _)| user);
        let [granted, observed] = [LoginState::Granted, logins.get(user).copied().unwrap_or(LoginState::Absent)].map(|login| json!(login.to_string()));
        let recorded = state.work(&share.owner).map_or(Reading::Absent, |_| granted.clone().into());
        Difference::of(share.owner.clone(), Some(user.to_owned()), Field::compared("login", [granted.into(), recorded, observed.into()]))
    });
    core::iter::once(runtime).chain(shares.map(|difference| Ok(Some(difference)))).collect()
}
