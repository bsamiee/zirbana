use serde_json::json;
use zirbana::quantities::Size;
use zirbana::reference::Segment;
use zirbana_placement::catalog::ServiceEngine;
use zirbana_placement::services::{Hosting, Instance, ServicePlacement, Share};
use zirbana_valkey::LoginState;

use crate::changes::comparison::{Field, Reading};
use crate::host::each;
use crate::machines::hosts::Engine;
use crate::plan::Draft;
use crate::plan::inventory::Findings;
use crate::services::{ServiceTarget, valkey};
use crate::state::Snapshot;
use crate::state::work::servers::Server;
use crate::{DeploymentError, FailureClass};

// --- [OPERATIONS] ----------------------------------------------------------------------

impl Draft<'_> {
    pub(super) async fn compare_logins(&self, state: &Snapshot) -> Findings {
        let instances = self.placement.iter().flat_map(|placement| &placement.resources.instances);
        let servers = instances.filter_map(|instance| {
            let engine = instance.hosting.engine().filter(|engine| matches!(engine, ServiceEngine::Valkey | ServiceEngine::Redis))?;
            let stored = state.writer(instance.name()).ok()?;
            let shares = instance.shares.iter().filter(|share| share.sources().any(|source| self.covers(source))).collect::<Vec<_>>();
            (!shares.is_empty() || self.covers(&instance.address())).then_some(())?;
            let Engine { docker, observed, .. } = self.connections.engine(stored.machine?.name())?;
            let target = ServiceTarget { docker, stored };
            let is_running = observed.running(&target.container()).is_some();
            is_running.then_some((instance, shares, engine, target))
        });
        let compared = each(servers, self.run.parallel, async |(instance, shares, engine, target)| compared(instance, shares, engine, target, state).await);
        compared.await.into_iter().collect()
    }
}

async fn compared(instance: &Instance<Hosting>, shares: Vec<&Share>, engine: ServiceEngine, target: ServiceTarget<'_>, state: &Snapshot) -> Findings {
    let (address, mut findings) = (instance.address().child(Segment::Runtime), Findings::default());
    let grants = valkey::grants(*target.stored, shares.iter().map(|share| share.native_name.as_str()));
    let observed = valkey::connected(target, async |server| Ok(tokio::join!(server.statistics(), server.login_states(&grants)))).await;
    let Some((sample, logins)) = findings.settle(instance.address(), observed) else { return findings };
    let limit = |category, memory: Option<Size>| memory.or_else(|| engine.memory(category)).map(|Size(bytes)| bytes.get());
    let recorded = state.work_of::<Server>(&address).and_then(|server| limit(server.category, server.memory));
    let unreported = || DeploymentError::reported(FailureClass::Unavailable, "INFO did not report maxmemory in bytes");
    let bytes = findings.settle(address.clone(), sample.map_err(DeploymentError::from).and_then(|sample| sample.max_memory().ok_or_else(unreported)));
    findings.extend(bytes.and_then(|bytes| Field::of("maxmemory", limit(instance.category, instance.memory), recorded, bytes)).map(|field| (address, vec![field])));
    let Some(logins) = findings.settle(instance.address(), logins) else { return findings };
    findings.extend(shares.into_iter().filter_map(|share| {
        let user = target.stored.login(&share.native_name).map_or(share.object(), |login| login.user.as_str());
        let [granted, observed] = [LoginState::Granted, logins.get(user).copied().unwrap_or(LoginState::Absent)].map(|login| json!(login.to_string()));
        let recorded = Reading::from(state.work(&share.owner).map(|_| granted.clone()));
        Some((share.owner.clone(), vec![Field::compared("login", [granted.into(), recorded, observed.into()])?.about(user)]))
    }));
    findings
}
