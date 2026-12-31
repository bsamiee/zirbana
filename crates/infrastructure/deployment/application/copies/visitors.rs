use core::num::NonZero;
use std::collections::{BTreeMap, BTreeSet};
use std::error::Report;
use std::sync::Arc;

use futures::future::join_all;
use itertools::{Either, Itertools};
use jiff::Timestamp;
use uuid::Uuid;
use zirbana::errors::grouped;
use zirbana::reference::{Address, Id, Kind, ProcessReference};
use zirbana::route::{Addressed, Visibility};
use zirbana_docker::DockerError;
use zirbana_kubernetes::KubernetesError;
use zirbana_reverse_proxy::traefik;
use zirbana_rollouts::copies::Version;
use zirbana_state::records::Revision;

use super::process::{Process, ProcessCopy};
use super::{Convergence, Reconciler, Setback};
use crate::DeploymentError;
use crate::application::Platform;
use crate::network::connectivity::names::Names;
use crate::network::ingress::{Entrances, LedRoute};
use crate::operator::{Claimed, Operator};
use crate::state::Snapshot;
use crate::state::work::routes;

// --- [OPERATIONS] ----------------------------------------------------------------------

impl Process<'_> {
    fn routes(&self, version: Version, operator: &Operator<'_>) -> routes::Routes {
        let own = [version, Version::Stable, Version::Candidate].into_iter().find(|version| self.declared[*version].is_some());
        let leading = if self.is_unchanged { Either::Left(self.split.versions().iter().copied()) } else { Either::Right(own.into_iter()) };
        let is_own = |routed: &Addressed| routed.route.target.declared() == Some(&self.address);
        let former = self.releases.stable.filter(|_| self.split.versions().contains(&Version::Stable));
        let former = former.into_iter().flat_map(|release| release.contents.addressed(operator.environment)).filter(|routed| !is_own(routed)).collect_vec();
        let others = || self.state.published().filter(|(workload, _)| workload.root() != self.address.root());
        let is_held = |led: LedRoute<'_>| former.iter().any(|known| LedRoute::from(known).address() == led.address()) || others().any(|(_, publication)| publication.carries(led));
        let routed = leading.filter_map(|version| self.releases[version]).flat_map(|release| release.contents.addressed(operator.environment)).filter(is_own);
        let routed = routed.unique_by(|Addressed { hostname, route, .. }| (hostname.clone(), route.visibility == Visibility::Public, route.path.clone()));
        operator.answerable(self.state, &routed.filter(|routed| !is_held(routed.into())).collect_vec())
    }

    fn lacks(&self, operator: &Operator<'_>, is_meant: impl Fn(LedRoute<'_>) -> bool) -> bool {
        let is_free = |led: LedRoute<'_>| self.state.published().all(|(_, publication)| !publication.carries(led));
        let unpublished = self.unpublished(operator, None).filter(|_| !self.status.is_down).unwrap_or_default();
        unpublished.values().filter(|version| !version.backends.is_empty()).any(|version| version.routes.led().any(|led| is_meant(led) && is_free(led)))
    }

    pub(super) fn is_published(&self, operator: &Operator<'_>) -> bool { self.unpublished(operator, None).is_none() }

    fn unpublished(&self, operator: &Operator<'_>, names: Option<&BTreeMap<Id<{ Kind::Cluster }>, Names>>) -> Option<BTreeMap<Revision, routes::Version>> {
        let publication = self.state.publication(&self.address);
        let known = publication.map_or_default(routes::Publication::names);
        let names = names.unwrap_or(&known);
        let is_fronted = !self.is_undeclared() && !self.state.fronting(&self.address).is_empty();
        let visited = self.visited(operator, is_fronted || !names.is_empty());
        let is_published = match publication {
            Some(publication) => !visited.is_empty() && !publication.is_switching() && !self.state.lacks_fronts(&self.address) && known == *names && publication.split == visited,
            None => names.is_empty() && visited.values().all(|version| version.backends.is_empty()),
        };
        (!is_published).then_some(visited)
    }

    fn visited(&self, operator: &Operator<'_>, is_called: bool) -> BTreeMap<Revision, routes::Version> {
        let weights = self.workload(&BTreeMap::new()).weights(self.split);
        let serving = self.copies.values().filter(|copy| self.is_visited(copy)).map(|copy| ((copy.version, copy.release()), [copy]));
        let serving = grouped::<_, _, Vec<_>>(serving);
        let releases = serving.keys().map(|(_, release)| *release).chain(self.releases.both().into_iter().flatten().map(|release| release.release)).collect::<BTreeSet<_>>();
        let revision = |release: Uuid| self.state.releases.find(release).map_or(Revision { at: Timestamp::UNIX_EPOCH, id: release }, |identity| identity.revision);
        let answered = |release: Uuid, copies: &[&ProcessCopy<'_>]| {
            let containers = copies.iter().map(|copy| copy.container()).collect::<BTreeSet<_>>();
            let mut published = self.state.publication(&self.address)?.split.iter();
            let (known, _) = published.find(|(_, version)| version.backends.keys().map(String::as_str).eq(containers.iter().copied()))?;
            (known.id == release || !releases.contains(&known.id)).then_some(*known)
        };
        let named = |version: Version, release: Uuid| serving.get(&(version, release)).and_then(|copies| answered(release, copies)).unwrap_or_else(|| revision(release));
        let count = |copies: &[&ProcessCopy<'_>]| copies.iter().map(|copy| copy.member.copies.ready() as u64).sum::<u64>();
        let all = |version: Version| serving.iter().filter(|((other, _), _)| *other == version).map(|(_, copies)| count(copies)).sum::<u64>();
        let shares = serving.iter().filter_map(|((version, release), copies)| {
            let whole = NonZero::<u64>::from(NonZero::<u32>::from(weights[*version]?)).get();
            let part = u32::try_from(whole * count(copies) / all(*version).max(1)).ok().and_then(NonZero::new);
            let backends = copies.iter().map(|copy| (copy.container().to_owned(), copy.member.on.clone())).collect();
            Some((named(*version, *release), routes::Version { weight: part.unwrap_or(NonZero::<u32>::MIN), backends, routes: self.routes(*version, operator) }))
        });
        let vacant = self.led.versions().iter().filter_map(|version| {
            let release = self.releases[*version]?.release;
            Some((named(*version, release), routes::Version { weight: NonZero::<u32>::MIN, routes: self.routes(*version, operator), .. }))
        });
        vacant.chain(shares).filter(|(_, version)| is_called || !version.routes.is_empty()).collect()
    }

    fn listener(&self, copy: &ProcessCopy<'_>) -> Option<(NonZero<u16>, traefik::Protocol)> {
        let declared = self.declared[copy.version].as_ref().or(self.declared.stable.as_ref()).or(self.declared.candidate.as_ref());
        Some((copy.member.ports.keys().next().copied().or(declared?.run.port)?, declared?.protocol))
    }
}

impl<P: Platform> Reconciler<'_, P> {
    pub(super) async fn publish(&self, state: &Snapshot, processes: &[Process<'_>]) -> (Vec<(ProcessReference, Setback)>, BTreeMap<Address, Vec<String>>) {
        let (connectivity, entrances) = (self.request.platform.connectivity(state), Entrances::new(&self.claimed));
        let seen = processes.iter().filter(|process| !process.is_unseen());
        let unpublished = seen.filter_map(|process| Some((process, process.unpublished(&self.claimed, Some(&connectivity.names(&process.address)))?)));
        let (gone, routed): (Vec<_>, Vec<_>) = unpublished.partition(|(_, visited)| visited.is_empty());
        let locating = routed.into_iter().map(async |(process, visited)| {
            let places = connectivity.places(&process.address);
            let answers = |copy: &&ProcessCopy<'_>| visited.values().any(|version| version.backends.contains_key(copy.container()));
            let locating = process.copies.values().filter(answers).map(async |copy| {
                let locating = async {
                    let listener = process.listener(copy).ok_or_else(|| DeploymentError::Unplanned { name: process.reference.process.clone() })?;
                    self.runtime(&copy.member.on).await?.backend(copy.container(), listener, &places, &connectivity).await
                };
                locating.await.map(|backend| (copy.container().to_owned(), backend)).map_err(|error| (copy, error))
            });
            let (located, unlocated): (BTreeMap<_, _>, Vec<_>) = join_all(locating).await.into_iter().partition_result();
            let is_absent = |copy: &ProcessCopy<'_>, error: &DeploymentError| {
                (process.is_former(copy) || process.is_unchanged) && (matches!(error.find(), Some(DockerError::Missing { .. })) || matches!(error.find(), Some(KubernetesError::Absent { .. })))
            };
            let (absent, unlocated): (Vec<_>, Vec<_>) = unlocated.into_iter().partition(|(copy, error)| is_absent(copy, error));
            let is_answered = unlocated.is_empty() || !located.is_empty();
            let setbacks = unlocated.into_iter().map(|(copy, error)| match process.setback(copy.version, copy, error) {
                Setback::Place(_, waiting) if !is_answered => Setback::Process(waiting),
                setback => setback,
            });
            let split = visited.into_iter().map(|(revision, version)| {
                let backends = version.backends.keys().filter_map(|container| located.get(container)).map(|backend| (backend.identity.clone(), backend.on.clone())).collect();
                (revision, routes::Version { backends, ..version })
            });
            let split = is_answered.then(|| (process.address.clone(), split.collect::<BTreeMap<_, _>>()));
            (split, located, setbacks.map(|setback| (process.reference.clone(), setback)).collect_vec(), (process.address.clone(), absent.into_iter().map(|(copy, _)| copy.name.clone()).collect_vec()))
        });
        let (splits, backends, setbacks, absent): (Vec<_>, Vec<_>, Vec<_>, BTreeMap<_, _>) = join_all(locating).await.into_iter().multiunzip();
        let backends = backends.into_iter().flat_map(BTreeMap::into_values).map(|backend| (backend.identity.clone(), backend)).collect();
        let (splits, left) = (splits.into_iter().flatten().collect::<BTreeMap<_, _>>(), gone.iter().map(|(process, _)| process.address.clone()).collect::<BTreeSet<_>>());
        let published = if splits.is_empty() { Ok(()) } else { Box::pin(entrances.publish(&splits, &backends, &connectivity)).await };
        let withdrawn = if left.is_empty() { Ok(()) } else { Box::pin(entrances.withdraw(&left)).await };
        let refused = [(published, splits.into_keys().collect()), (withdrawn, left)].into_iter().filter_map(|(outcome, workloads)| Some((Arc::new(DeploymentError::from(outcome.err()?)), workloads)));
        let refused = refused.flat_map(|(error, workloads)| processes.iter().filter(move |process| workloads.contains(&process.address)).map(move |process| (process, Arc::clone(&error))));
        let (down, refused): (Vec<_>, Vec<_>) = refused.partition(|(process, _)| process.status.is_down);
        for (process, error) in down {
            tracing::warn!(process = %process.reference, error = %Report::new(error), "could not take the copies out of the routes, and ends them all the same");
        }
        let refused = refused.into_iter().map(|(process, error)| (process.reference.clone(), Setback::new(None, error.into())));
        (setbacks.into_iter().flatten().chain(refused).collect(), absent.into_iter().filter(|(_, copies)| !copies.is_empty()).collect())
    }
}

impl Claimed<'_> {
    pub(crate) async fn hand_over(&self, platform: &impl Platform, before: &Snapshot, owner: &Address) {
        let handing = async {
            let state = self.claim.current().await?;
            let former = before.published().filter(|(workload, _)| workload.root() == owner.root()).map(|(_, publication)| publication).collect_vec();
            let is_given = |led: LedRoute<'_>| former.iter().any(|publication| publication.carries(led));
            let taking = self.selected_copies(&state, |process| process.lacks(self, |led| process.address.root() == owner.root() || is_given(led)))?;
            if taking.is_empty() {
                return Ok(());
            }
            let convergence = Convergence { operator: self, platform, processes: &taking, .. };
            let publishing = convergence.reconcile(async |copies| {
                let state = copies.claimed.state();
                let (unpublished, _) = copies.publish(&state, &copies.read(&state)).await;
                copies.progress.note(unpublished)?;
                Ok(BTreeMap::new())
            });
            DeploymentError::all(publishing.await?.failures)
        };
        let handed = Box::pin(handing).await;
        handed.unwrap_or_else(|error| tracing::warn!(%owner, error = %Report::new(error), "an address that it gave up has no program until the next `apply` or a controller publishes it"));
    }
}
