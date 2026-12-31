use futures::future::OptionFuture;
use itertools::{Itertools, chain};
use zirbana::errors::grouped;
use zirbana::reference::{Address, Segment};
use zirbana_reverse_proxy::traefik::Proxy;

use crate::changes::comparison::{Field, Reading, fields};
use crate::host::each;
use crate::network::ingress::declared_fronts;
use crate::plan::Draft;
use crate::plan::inventory::Findings;
use crate::state::Snapshot;
use crate::state::work::routes::{Carrier, Publication};
use crate::{DeploymentError, FailureClass};

// --- [OPERATIONS] ----------------------------------------------------------------------

impl Draft<'_> {
    pub(super) async fn compare_routes(&self, state: &Snapshot) -> Findings {
        let (stated, bound) = (self.placement.as_ref().map_or(self.intent.routes.as_slice(), |placement| placement.routes.as_slice()), self.run.parallel);
        let unread = |reason: &str| DeploymentError::reported(FailureClass::Refused, reason);
        let served = state
            .published()
            .filter(|(workload, _)| self.covers(workload))
            .flat_map(|(workload, publication)| publication.routes.serving.iter().map(|(carrier, routes)| (carrier, [(workload.clone(), publication, routes)])).collect_vec());
        let compared = each(grouped::<_, _, Vec<_>>(served), bound, async |(carrier, publications)| {
            let comparing = async {
                let docker = self.connections.engine(carrier.machine().name()).map(|engine| &engine.docker);
                let running = carrier.proxy(docker.ok_or_else(|| unread("its Docker engine could not be read"))?, &self.entrance(), state).await?;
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
                        let declared = desired.get(&workload).cloned().unwrap_or_default().with_backends_of(expected);
                        let live = loaded.as_ref().and_then(|loaded| loaded.routes(file));
                        let is_loaded = loaded.as_ref().is_some_and(|loaded| loaded.serves(file, expected));
                        let is_installed = OptionFuture::from(running.as_ref().map(|proxy| proxy.is_installed(file, expected))).await.transpose()?;
                        let evidence = chain!(
                            fields("routes", [Reading::known(Some(&declared)), Reading::known(Some(expected)), Reading::present(live)]),
                            Field::of("running", desired.contains_key(&workload), true, running.is_some()),
                            Field::of("revisionLoaded", (), true, is_loaded),
                            Field::of("revisionInstalled", (), true, is_installed),
                        );
                        Ok::<_, DeploymentError>((address.clone(), evidence.map(|field| field.about(format_args!("{carrier}/{file}"))).collect_vec()))
                    };
                    comparing.await.map_err(|error| error.at(address.clone()))
                });
                Ok::<_, DeploymentError>(compared.await.into_iter().collect::<Findings>())
            };
            comparing.await.map_err(|error| error.at(Address::from(carrier)))
        });
        compared.await.into_iter().collect()
    }
}
