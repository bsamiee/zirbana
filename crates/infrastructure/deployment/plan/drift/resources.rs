use std::collections::BTreeMap;

use futures::future::OptionFuture;
use itertools::{Itertools, chain};
use serde_json::{Value, json};
use zirbana::errors::grouped;
use zirbana::names::Name;
use zirbana::reference::{Address, Segment};
use zirbana::route::Addressed;
use zirbana_placement::placement::Placement;
use zirbana_reverse_proxy::traefik::{Proxy, Routes};

use crate::DeploymentError;
use crate::changes::comparison::{Difference, Field, Reading, fields};
use crate::machines::hosts::Reached;
use crate::network::ingress::{declared_fronts, declared_routes, retained};
use crate::plan::Planner;
use crate::plan::inventory::each;
use crate::state::Snapshot;
use crate::state::work::routes::{Carrier, Publication};

// --- [TYPES] ---------------------------------------------------------------------------

type Evidence = Result<Option<Difference>, DeploymentError>;

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(super) async fn read(
    planner: &Planner<'_>,
    (placement, stated_routes): (Option<&Placement>, &[Addressed]),
    machines: &BTreeMap<Name, Reached>,
    state: &Snapshot,
    concerns: impl Fn(&Address) -> bool + Copy,
) -> Vec<Evidence> {
    let (named, project) = (planner.named, &planner.operator.project);
    let proxies = async {
        let served = state
            .published()
            .filter(|(workload, _)| concerns(workload))
            .flat_map(|(workload, publication)| publication.routes.served().map(|(carrier, routes)| (carrier, [(workload.clone(), publication, routes)])).collect_vec());
        each(grouped::<_, _, Vec<_>>(served), planner.bound, async |(carrier, publications)| {
            let at = Address::from(carrier);
            let Some(docker) = machines.get(carrier.machine().name()).and_then(|host| Some(&host.engine.as_ref()?.docker)) else {
                return vec![Err(crate::errors::refused(&at, "its Docker engine could not be read"))];
            };
            let retained = match retained(docker, project, (carrier, state), planner.bound).await {
                Ok(retained) => retained,
                Err(error) => return vec![Err(error.at(at))],
            };
            let running = retained.as_ref().filter(|(_, stopped)| !stopped).map(|(proxy, _)| proxy);
            let loaded = match OptionFuture::from(running.map(Proxy::loaded)).await.transpose() {
                Ok(loaded) => loaded,
                Err(error) => return vec![Err(DeploymentError::from(error).at(at))],
            };
            let desired = match carrier {
                Carrier::Entrance(_) => declared_routes(named, state, stated_routes, loaded.as_ref()),
                Carrier::ServiceProxy(machine) => declared_fronts(state, machine),
            };
            let desired = match desired {
                Ok(desired) => desired,
                Err(error) => return vec![Err(error.at(at))],
            };
            each(publications, planner.bound, async |(workload, Publication { file, .. }, expected)| {
                let address = workload.child(Segment::Ingress);
                let is_changing = state.publication(&workload).is_some_and(Publication::is_switching);
                (!is_changing).ok_or_else(|| crate::errors::refused(&address, "a change of its routes is under way, or was interrupted. `apply` finishes it"))?;
                let (installed, current) = match running.zip(loaded.as_ref()) {
                    Some((proxy, active)) if proxy.is_current(file, expected, active).await.map_err(|error| DeploymentError::from(error).at(address.clone()))? => (Some(expected.clone()), true),
                    Some((proxy, _)) => (proxy.installed(file).await.map_err(|error| DeploymentError::from(error).at(address.clone()))?, false),
                    None => (None, false),
                };
                let declared = serde_json::to_value(desired.get(&workload).cloned().unwrap_or_default().with_backends_of(expected))?;
                let baseline = serde_json::to_value(expected)?;
                let served_routes = loaded.as_ref().map(|loaded| loaded.routes(expected, installed.as_ref().unwrap_or(&Routes::default())));
                let active = served_routes.as_ref().map(serde_json::to_value).transpose()?;
                let configuration = |section: &str, live: Option<&Value>| fields(section, [Some(&declared), Some(&baseline), live]);
                let mut evidence = configuration("configuration", active.as_ref());
                if running.is_some() && installed != served_routes && installed.as_ref() != Some(expected) {
                    evidence.extend(configuration("installed", installed.map(serde_json::to_value).transpose()?.as_ref()));
                }
                evidence.extend(Field::compared("running", [json!(desired.contains_key(&workload)).into(), json!(true).into(), retained.as_ref().map(|(_, stopped)| json!(!stopped)).into()]));
                let served = loaded.as_ref().is_some_and(|loaded| loaded.serves(file, expected));
                evidence.extend(Field::compared("revisionLoaded", [Reading::Unknown, json!(true).into(), json!(served).into()]));
                evidence.extend(Field::compared("revisionInstalled", [Reading::Unknown, json!(true).into(), Reading::known(served.then_some(current))]));
                Ok(Difference::of(address, Some(format!("{carrier}/{file}")), evidence))
            })
            .await
        })
        .await
        .into_iter()
        .flatten()
        .collect()
    };
    let services = OptionFuture::from(placement.map(|placement| Box::pin(super::services::read(planner, placement, machines, state, concerns))));
    let (proxies, services, volumes): (Vec<_>, _, _) = tokio::join!(proxies, services, super::volumes::read(planner, placement, machines, state, concerns));
    chain!(proxies, services.into_iter().flatten(), volumes).collect()
}
