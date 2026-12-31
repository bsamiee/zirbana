use futures::future::OptionFuture;
use itertools::Itertools;
use serde_json::json;
use zirbana::errors::grouped;
use zirbana::reference::{Address, Segment};
use zirbana_reverse_proxy::traefik::{Configuration, Proxy, Routes};

use super::Evidence;
use crate::changes::comparison::{Difference, Field, Reading, fields};
use crate::host::each;
use crate::network::ingress::declared_fronts;
use crate::plan::Draft;
use crate::state::Snapshot;
use crate::state::work::routes::{Carrier, Publication};
use crate::{DeploymentError, FailureClass};

// --- [OPERATIONS] ----------------------------------------------------------------------

impl Draft<'_> {
    pub(super) async fn compare_routes(&self, state: &Snapshot) -> Vec<Evidence> {
        let (stated, bound) = (self.placement.as_ref().map_or(self.intent.routes.as_slice(), |placement| placement.routes.as_slice()), self.run.parallel);
        let unread = |reason: &str| DeploymentError::reported(FailureClass::Refused, reason);
        let served = state
            .published()
            .filter(|(workload, _)| self.covers(&workload.clone().into()))
            .flat_map(|(workload, publication)| publication.routes.serving.iter().map(|(carrier, routes)| (carrier, [(workload.clone(), publication, routes)])).collect_vec());
        let compared = each(grouped::<_, _, Vec<_>>(served), bound, async |(carrier, publications)| {
            let comparing = async {
                let docker = self.machines.get(carrier.machine().name()).and_then(|host| Some(&host.engine.as_ref()?.docker));
                let running = carrier.proxy(docker.ok_or_else(|| unread("its Docker engine could not be read"))?, state).await?;
                let loaded = OptionFuture::from(running.as_ref().map(Proxy::loaded)).await.transpose()?;
                let desired = match carrier {
                    Carrier::Entrance(_) => self.declared_routes(state, stated, loaded.as_ref()),
                    Carrier::ServiceProxy(machine) => declared_fronts(state, machine),
                }?;
                let compared = each(publications, bound, async |(workload, Publication { file, .. }, expected)| {
                    let address = workload.child(Segment::Ingress);
                    let comparing = async {
                        let is_changing = state.publication(&workload).is_some_and(Publication::is_switching);
                        (!is_changing).ok_or_else(|| unread("a change of its routes is under way, or was interrupted. `apply` finishes it"))?;
                        let [declared, recorded] = [&desired.get(&workload).cloned().unwrap_or_default().with_backends_of(expected), expected].map(Routes::configuration);
                        let installed = OptionFuture::from(running.as_ref().map(|proxy| proxy.installed(file))).await.transpose()?.flatten();
                        let active = loaded.as_ref().map(|loaded| loaded.configuration(&recorded));
                        let [declared, baseline] = [&declared, &recorded].map(|stated| Reading::known(Some(stated)));
                        let configuration = |section: &str, live: Option<&Configuration>| fields(section, [declared.clone(), baseline.clone(), live.map(|live| json!(live)).into()]);
                        let mut evidence = configuration("configuration", active.as_ref());
                        if running.is_some() && ![active.as_ref(), Some(&recorded)].contains(&installed.as_ref()) {
                            evidence.extend(configuration("installed", installed.as_ref()));
                        }
                        let is_served = loaded.as_ref().is_some_and(|loaded| loaded.serves(file, expected));
                        evidence.extend(Field::of("running", desired.contains_key(&workload), true, running.is_some()));
                        evidence.extend(Field::of("revisionLoaded", (), true, is_served));
                        evidence.extend(Field::of("revisionInstalled", (), true, is_served.then(|| installed.as_ref() == Some(&recorded))));
                        Ok::<_, DeploymentError>(Difference::of(address.clone(), Some(format!("{carrier}/{file}")), evidence))
                    };
                    comparing.await.map_err(|error| error.at(address.clone()))
                });
                Ok::<_, DeploymentError>(compared.await)
            };
            comparing.await.unwrap_or_else(|error| vec![Err(error.at(Address::from(carrier)))])
        });
        compared.await.into_iter().flatten().collect()
    }
}
