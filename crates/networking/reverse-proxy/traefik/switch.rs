use core::net::SocketAddr;
use core::{iter, slice, time::Duration};
use std::collections::{BTreeMap, BTreeSet};

use futures::{StreamExt, TryStreamExt, stream};
use serde::{Deserialize, Serialize};
use tokio::time::Instant;

use super::configuration::Routes;
use super::routes::{Endpoint, Route};
use super::runtime::LoadedConfiguration;
use super::startup::EntryPoint;
use super::{Host, Proxy, poll_until};

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone)]
pub struct Release<'release> {
    pub file: &'release str,
    pub routes: Vec<Route<'release>>,
    pub drain_timeout: Duration,
    pub revision: Option<&'release str> = None,
    pub verified: Option<&'release Routes> = None,
    pub interchangeable: &'release [EntryPoint<'release>] = &[],
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum Stage {
    Switching,
    Serving,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Previous {
    pub routes: Routes,
    pub drain_timeout: Duration,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Switch {
    pub file: String,
    pub stage: Stage,
    pub routes: Routes,
    pub drain_timeout: Duration,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub previous: Option<Previous>,
    #[serde(default, skip_serializing_if = "BTreeSet::is_empty")]
    pub retired: BTreeSet<SocketAddr>,
    #[serde(default, skip_serializing_if = "BTreeSet::is_empty")]
    pub interchangeable: BTreeSet<String>,
}

impl Switch {
    #[must_use]
    pub fn unrecorded(file: String, drain_timeout: Duration) -> Self { Self::serving(file, Previous { routes: Routes::default(), drain_timeout }, BTreeSet::new()) }

    #[must_use]
    pub fn settled(self) -> Self {
        match self.stage {
            Stage::Switching => self,
            Stage::Serving => Self::serving(self.file, Previous { routes: self.routes, drain_timeout: self.drain_timeout }, BTreeSet::new()),
        }
    }

    fn serving(file: String, Previous { routes, drain_timeout }: Previous, retired: BTreeSet<SocketAddr>) -> Self {
        Self { file, stage: Stage::Serving, routes, drain_timeout, previous: None, retired, interchangeable: BTreeSet::new() }
    }

    fn interrupted(&self) -> Option<&Previous> { self.previous.as_ref().filter(|_| self.stage == Stage::Switching) }

    fn known_routes(&self) -> impl Iterator<Item = &Routes> + Clone { iter::once(&self.routes).chain(self.interrupted().map(|previous| &previous.routes)) }

    fn way_back(&self, loaded: &LoadedConfiguration) -> Previous {
        let Previous { routes, drain_timeout } = self.previous.clone().unwrap_or_else(|| Previous { routes: Routes::default(), drain_timeout: self.drain_timeout });
        Previous { routes: routes.reachable_at(&self.routes, &self.interchangeable, |route| loaded.routed_service(route).is_some()), drain_timeout }
    }

    fn retiring(&self) -> impl Iterator<Item = (SocketAddr, Duration)> {
        let within = self.previous.as_ref().map_or(self.drain_timeout, |previous| previous.drain_timeout);
        self.retired.iter().map(move |address| (*address, within))
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Drain {
    pub idle: BTreeSet<SocketAddr>,
    pub routed: BTreeSet<SocketAddr>,
    pub connected: BTreeSet<SocketAddr>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Switched<E> {
    pub switch: Switch,
    pub drain: Result<Drain, E>,
}

#[derive(Debug, thiserror::Error)]
pub enum SwitchError<E> {
    #[error("nothing was changed, and the previous routes serve")]
    Refused(#[source] E),
    #[error("the new routes did not go into service, and the previous routes serve")]
    Returned {
        #[source]
        failure: E,
        drain: Result<Drain, E>,
    },
    #[error("the new routes did not go into service, and the previous routes did not return: {restoring}")]
    Unrestored {
        #[source]
        failure: E,
        restoring: E,
    },
    #[error("the new routes serve, and that could not be saved")]
    Unsaved(#[source] E),
}

impl<E> SwitchError<E> {
    pub fn map<T>(self, convert: impl Fn(E) -> T) -> SwitchError<T> {
        match self {
            Self::Refused(failure) => SwitchError::Refused(convert(failure)),
            Self::Returned { failure, drain } => SwitchError::Returned { failure: convert(failure), drain: drain.map_err(convert) },
            Self::Unrestored { failure, restoring } => SwitchError::Unrestored { failure: convert(failure), restoring: convert(restoring) },
            Self::Unsaved(failure) => SwitchError::Unsaved(convert(failure)),
        }
    }
}

enum Replaced<E> {
    Serving(Result<Drain, E>),
    Returned { failure: E, ways: Vec<Previous>, drain: Result<Drain, E> },
    Unrestored { failure: E, restoring: E },
}

// --- [OPERATIONS] ----------------------------------------------------------------------

fn connected<E>(drain: &Result<Drain, E>) -> BTreeSet<SocketAddr> { drain.as_ref().map_or_default(|drain| drain.connected.clone()) }

impl<H: Host> Proxy<H> {
    // --- [SWITCHING]

    pub async fn switch<E: From<H::Error>>(
        &self,
        release: Release<'_>,
        earlier: Option<&Switch>,
        load: Duration,
        mut save: impl AsyncFnMut(&Switch) -> Result<(), E>,
    ) -> Result<Switched<E>, SwitchError<E>> {
        let earlier = earlier.filter(|change| change.file == release.file);
        let interrupted = earlier.filter(|change| change.stage == Stage::Switching);
        let change = match (self.prepare(release, earlier, load).await, interrupted) {
            (Ok(change), _) => change,
            (Err(failure), None) => return Err(SwitchError::Refused(failure.into())),
            (Err(failure), Some(change)) =>
                return Err(match self.restore(change, load).await {
                    Ok(Switched { switch, drain }) => {
                        let saved = save(&switch).await;
                        SwitchError::Returned { failure: failure.into(), drain: drain.map_err(E::from).and_then(|drain| saved.map(|()| drain)) }
                    }
                    Err(restoring) => SwitchError::Unrestored { failure: failure.into(), restoring: restoring.into() },
                }),
        };
        let replaced = match change.stage {
            Stage::Serving if change.retired.is_empty() => return Ok(Switched { switch: change, drain: Ok(Drain::default()) }),
            Stage::Serving => Replaced::Serving(self.drain(&change.retiring().collect()).await),
            Stage::Switching => {
                save(&change).await.map_err(SwitchError::Refused)?;
                self.replace(slice::from_ref(&change), load).await
            }
        };
        match replaced {
            Replaced::Serving(drain) => {
                let retired = drain.as_ref().map_or_else(|_| change.retired.clone(), |drain| drain.connected.clone());
                let switch = Switch { stage: Stage::Serving, retired, ..change };
                save(&switch).await.map_err(SwitchError::Unsaved)?;
                Ok(Switched { switch, drain: drain.map_err(E::from) })
            }
            Replaced::Returned { failure, ways, drain } => {
                let returned = ways.into_iter().next().map(|way| Switch::serving(change.file, way, connected(&drain)));
                let saved = match &returned {
                    Some(switch) => save(switch).await,
                    None => Ok(()),
                };
                Err(SwitchError::Returned { failure: failure.into(), drain: drain.map_err(E::from).and_then(|drain| saved.map(|()| drain)) })
            }
            Replaced::Unrestored { failure, restoring } => Err(SwitchError::Unrestored { failure: failure.into(), restoring: restoring.into() }),
        }
    }

    pub async fn restore(&self, change: &Switch, load: Duration) -> Result<Switched<H::Error>, H::Error> {
        if change.previous.is_none() {
            return Ok(Switched { switch: change.clone(), drain: Ok(Drain::default()) });
        }
        let loaded = self.answering(load).await?;
        let abandoned = Switch { stage: Stage::Serving, ..change.clone() };
        let returning = self.change(&change.file, change.way_back(&loaded), Some(&abandoned), &loaded).await?;
        drop(self.install([(change.file.as_str(), &returning.routes)], load).await?);
        let drain = self.drain(&returning.retiring().collect()).await;
        let way = Previous { routes: returning.routes, drain_timeout: returning.drain_timeout };
        Ok(Switched { switch: Switch::serving(returning.file, way, connected(&drain)), drain })
    }

    pub async fn withdraw<'serving>(&self, serving: impl IntoIterator<Item = &'serving Switch>, load: Duration) -> Result<Result<Drain, H::Error>, SwitchError<H::Error>> {
        let withdrawing = async {
            let loaded = &self.answering(load).await?;
            let changes = stream::iter(serving).then(async |current| {
                let gone = Previous { routes: Routes::default(), drain_timeout: current.drain_timeout };
                self.change(&current.file, gone, Some(current), loaded).await
            });
            changes.try_collect::<Vec<_>>().await
        };
        match self.replace(&withdrawing.await.map_err(SwitchError::Refused)?, load).await {
            Replaced::Serving(drain) => Ok(drain),
            Replaced::Returned { failure, drain, .. } => Err(SwitchError::Returned { failure, drain }),
            Replaced::Unrestored { failure, restoring } => Err(SwitchError::Unrestored { failure, restoring }),
        }
    }

    pub async fn resume<'changes>(&self, changes: impl IntoIterator<Item = &'changes Switch>, within: Duration) -> Result<(), H::Error> {
        let started = Instant::now();
        let left = || within.saturating_sub(started.elapsed());
        let serving = changes.into_iter().map(|change| (change.file.as_str(), change.interrupted().map_or(&change.routes, |previous| &previous.routes))).collect::<Vec<_>>();
        let loaded = self.answering(within).await?;
        let outdated = stream::iter(&serving).map(Ok).try_filter_map(async |&(file, routes)| Ok::<_, H::Error>((!self.is_current(file, routes, &loaded).await?).then_some((file, routes))));
        drop(self.install(outdated.try_collect::<Vec<_>>().await?, left()).await?);
        self.wait_healthy(&serving.iter().map(|(_, routes)| *routes).collect::<Vec<_>>(), left()).await
    }

    async fn prepare(&self, Release { file, routes, drain_timeout, revision, verified, interchangeable }: Release<'_>, earlier: Option<&Switch>, within: Duration) -> Result<Switch, H::Error> {
        let loaded = self.answering(within).await?;
        let routes = Routes::new(self.verify(routes, verified).await?)?.revised(verified, revision);
        let unchanged = earlier.filter(|change| change.stage == Stage::Serving && (&change.routes, change.drain_timeout) == (&routes, drain_timeout));
        if let Some(current) = unchanged
            && self.is_current(file, &routes, &loaded).await?
        {
            return Ok(current.clone());
        }
        let change = self.change(file, Previous { routes, drain_timeout }, earlier, &loaded).await?;
        Ok(Switch { interchangeable: interchangeable.iter().map(|entry_point| entry_point.name.to_owned()).collect(), ..change })
    }

    async fn change(&self, file: &str, next: Previous, earlier: Option<&Switch>, loaded: &LoadedConfiguration) -> Result<Switch, H::Error> {
        let installed = self.installed(file).await?;
        let known = iter::chain(&installed, earlier.into_iter().flat_map(Switch::known_routes));
        let live = loaded.endpoints_of(iter::once(&next.routes).chain(known.clone()).flat_map(Routes::names));
        let retiring = earlier.into_iter().flat_map(|change| &change.retired).copied().map(Endpoint::Socket);
        let retired = self.leaving(known.flat_map(Routes::endpoints).chain(live).chain(retiring), next.routes.endpoints().collect()).await?;
        let interrupted = earlier.and_then(Switch::interrupted);
        let recorded = earlier.map(|change| &change.routes).filter(|routes| !routes.is_empty());
        let serving = installed.as_ref().filter(|routes| loaded.serves(file, routes)).or(recorded).or(installed.as_ref());
        let longest = earlier.map(|change| change.drain_timeout).max(interrupted.map(|former| former.drain_timeout));
        let previous = Previous { routes: interrupted.map(|former| &former.routes).or(serving).cloned().unwrap_or_default(), drain_timeout: longest.unwrap_or(next.drain_timeout) };
        Ok(Switch { stage: Stage::Switching, previous: Some(previous), ..Switch::serving(file.to_owned(), next, retired) })
    }

    async fn replace(&self, changes: &[Switch], load: Duration) -> Replaced<H::Error> {
        let Err(failure) = self.install(changes.iter().map(|change| (change.file.as_str(), &change.routes)), load).await else {
            return Replaced::Serving(self.drain(&changes.iter().flat_map(Switch::retiring).collect()).await);
        };
        let returning = async {
            let loaded = self.answering(load).await?;
            let ways = changes.iter().map(|change| change.way_back(&loaded)).collect::<Vec<_>>();
            drop(self.install(iter::zip(changes, &ways).map(|(change, way)| (change.file.as_str(), &way.routes)), load).await?);
            Ok::<_, H::Error>(ways)
        };
        let ways = match returning.await {
            Ok(ways) => ways,
            Err(restoring) => return Replaced::Unrestored { failure, restoring },
        };
        let draining = async {
            let withdrawn = changes.iter().flat_map(|change| change.routes.endpoints().chain(change.retired.iter().copied().map(Endpoint::Socket)));
            let withdrawn = self.leaving(withdrawn, ways.iter().flat_map(|way| way.routes.endpoints()).collect()).await?;
            let longest = changes.iter().map(|change| change.drain_timeout).max().unwrap_or_default();
            self.drain(&withdrawn.into_iter().map(|address| (address, longest)).collect()).await
        };
        let drain = draining.await;
        Replaced::Returned { failure, ways, drain }
    }

    // --- [DRAINING]

    pub async fn drain(&self, retired: &BTreeMap<SocketAddr, Duration>) -> Result<Drain, H::Error> {
        if retired.is_empty() {
            return Ok(Drain::default());
        }
        let addresses = retired.keys().copied().collect::<BTreeSet<_>>();
        let ports = addresses.iter().map(SocketAddr::port).collect::<BTreeSet<_>>();
        let routed = async || {
            let loaded = self.answering(Duration::ZERO).await?;
            Ok::<_, H::Error>(&addresses & &self.addresses(loaded.endpoints().filter(|endpoint| ports.contains(&endpoint.port()))).await?)
        };
        let before = routed().await?;
        let (leaving, started) = (&addresses - &before, Instant::now());
        let is_over = |connected: &BTreeSet<SocketAddr>| connected.iter().filter_map(|address| retired.get(address)).all(|within| started.elapsed() >= *within);
        let longest = retired.values().copied().max().unwrap_or_default();
        let connected = poll_until(longest, async || Ok::<_, H::Error>(&self.connected().await? & &leaving), is_over).await?;
        let routed = &before | &routed().await?;
        let connected = &connected - &routed;
        Ok(Drain { idle: &(&addresses - &routed) - &connected, routed, connected })
    }

    async fn leaving(&self, former: impl IntoIterator<Item = Endpoint>, remaining: BTreeSet<Endpoint>) -> Result<BTreeSet<SocketAddr>, H::Error> {
        let leaving = former.into_iter().collect::<BTreeSet<_>>().difference(&remaining).cloned().collect::<Vec<_>>();
        if leaving.is_empty() {
            return Ok(BTreeSet::new());
        }
        let (leaving, remaining) = tokio::join!(self.addresses(leaving), self.addresses(remaining));
        Ok(&leaving? - &remaining?)
    }
}
