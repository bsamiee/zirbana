use core::iter;

use serde_json::json;
use zirbana::quantities::Size;
use zirbana::reference::Segment;
use zirbana_placement::catalog::ServiceEngine;
use zirbana_placement::services::{Hosting, Instance, ServicePlacement, Share};
use zirbana_valkey::LoginState;

use super::Evidence;
use crate::changes::comparison::{Difference, Field, Reading};
use crate::host::each;
use crate::machines::hosts::Engine;
use crate::plan::Draft;
use crate::services::{ServiceTarget, valkey};
use crate::state::Snapshot;
use crate::state::work::servers::Server;
use crate::{DeploymentError, FailureClass};

// --- [OPERATIONS] ----------------------------------------------------------------------

impl Draft<'_> {
    pub(super) async fn compare_logins(&self, state: &Snapshot) -> Vec<Evidence> {
        let instances = self.placement.iter().flat_map(|placement| &placement.resources.instances);
        let servers = instances.filter_map(|instance| {
            let engine = instance.hosting.engine().filter(|engine| matches!(engine, ServiceEngine::Valkey | ServiceEngine::Redis))?;
            let stored = state.writer(instance.name()).ok()?;
            let shares = instance.shares.iter().filter(|share| share.sources().any(|source| self.covers(&source.clone().into()))).collect::<Vec<_>>();
            (!shares.is_empty() || self.covers(&instance.address().into())).then_some(())?;
            let Engine { docker, observed, .. } = self.machines.get(stored.machine?.name())?.engine.as_ref()?;
            let target = ServiceTarget { docker, stored };
            let is_running = observed.running(&target.container()).is_some();
            is_running.then_some((instance, shares, engine, target))
        });
        let compared = each(servers, self.run.parallel, async |(instance, shares, engine, target)| compared(instance, shares, engine, target, state).await);
        compared.await.into_iter().flatten().collect()
    }
}

async fn compared(instance: &Instance<Hosting>, shares: Vec<&Share>, engine: ServiceEngine, target: ServiceTarget<'_>, state: &Snapshot) -> Vec<Evidence> {
    let grants = valkey::grants(*target.stored, shares.iter().map(|share| share.native_name.as_str()));
    let observed = valkey::connected(target, async |server| Ok(tokio::join!(server.statistics(), server.login_states(&grants)))).await;
    let (sample, logins) = match observed {
        Ok(observed) => observed,
        Err(error) => return vec![Err(error.at(instance.address()))],
    };
    let address = instance.address().child(Segment::Runtime);
    let runtime = sample.map_err(DeploymentError::from).and_then(|sample| {
        let limit = |category, memory: Option<Size>| memory.or_else(|| engine.memory(category)).map(|Size(bytes)| bytes.get());
        let recorded = state.work_of::<Server>(&address).and_then(|server| limit(server.category, server.memory));
        let bytes = sample.max_memory().ok_or_else(|| DeploymentError::reported(FailureClass::Unavailable, "INFO did not report maxmemory in bytes"))?;
        Ok(Difference::of(address.clone(), None, Field::of("maxmemory", limit(instance.category, instance.memory), recorded, bytes)))
    });
    let runtime = runtime.map_err(|error| error.at(address));
    let logins = match logins {
        Ok(logins) => logins,
        Err(error) => return vec![runtime, Err(DeploymentError::from(error).at(instance.address()))],
    };
    let shares = shares.into_iter().map(|share| {
        let user = target.stored.login(&share.native_name).map_or(share.object(), |(user, _)| user);
        let [granted, observed] = [LoginState::Granted, logins.get(user).copied().unwrap_or(LoginState::Absent)].map(|login| json!(login.to_string()));
        let recorded = Reading::from(state.work(&share.owner).map(|_| granted.clone()));
        Ok(Difference::of(share.owner.clone(), Some(user.to_owned()), Field::compared("login", [granted.into(), recorded, observed.into()])))
    });
    iter::once(runtime).chain(shares).collect()
}
