use core::{convert::identity, fmt, time::Duration};
use std::collections::{BTreeMap, BTreeSet};
use std::io::{self, ErrorKind};

use futures::future::join_all;
use itertools::{Either, Itertools};
use serde::{Deserialize, Serialize};
use tokio::time::Instant;

use super::configuration::Routes;
use super::routes::{Desertion, Drafts, Route};
use super::runtime::LoadedConfiguration;
use super::startup::EntryPoint;
use super::{Host, Proxy, RouteError, poll_until};

// --- [TYPES] ---------------------------------------------------------------------------

// --- [STATE]

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Change<R = Routes> {
    pub previous: R,
    pub next: R,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum RouteState<K: Ord, R = Routes> {
    Serving(BTreeMap<K, R>),
    Switching(BTreeMap<K, Change<R>>),
    Switched(BTreeMap<K, Change<R>>),
}

impl<K: Ord, R> RouteState<K, R> {
    #[must_use]
    pub fn routes(&self, proxy: &K) -> Option<&R> {
        match self {
            Self::Serving(routes) => routes.get(proxy),
            Self::Switching(changes) => changes.get(proxy).map(|change| &change.previous),
            Self::Switched(changes) => changes.get(proxy).map(|change| &change.next),
        }
    }

    pub fn served(&self) -> impl Iterator<Item = (&K, &R)> {
        match self {
            Self::Serving(routes) => Either::Left(routes.keys()),
            Self::Switching(changes) | Self::Switched(changes) => Either::Right(changes.keys()),
        }
        .filter_map(|proxy| Some((proxy, self.routes(proxy)?)))
    }

    #[must_use]
    pub const fn changes(&self) -> Option<&BTreeMap<K, Change<R>>> {
        match self {
            Self::Serving(_) => None,
            Self::Switching(changes) | Self::Switched(changes) => Some(changes),
        }
    }

    #[must_use]
    pub fn settled(self) -> Self {
        match self {
            Self::Switched(changes) => Self::Serving(changes.into_iter().map(|(proxy, change)| (proxy, change.next)).collect()),
            Self::Serving(_) | Self::Switching(_) => self,
        }
    }

    #[must_use]
    pub fn returned(self) -> Self {
        match self {
            Self::Switching(changes) | Self::Switched(changes) => Self::Serving(changes.into_iter().map(|(proxy, change)| (proxy, change.previous)).collect()),
            Self::Serving(_) => self,
        }
    }

    #[must_use]
    pub fn without(self, proxy: &K) -> Self {
        match self {
            Self::Serving(routes) => Self::Serving(routes.into_iter().filter(|(name, _)| name != proxy).collect()),
            Self::Switching(changes) => Self::Switching(changes.into_iter().filter(|(name, _)| name != proxy).collect()),
            Self::Switched(changes) => Self::Switched(changes.into_iter().filter(|(name, _)| name != proxy).collect()),
        }
    }
}

// --- [TRANSITIONS]

struct Transition<K> {
    changes: BTreeMap<K, BTreeMap<String, Change>>,
    kept: BTreeMap<K, BTreeMap<String, Routes>>,
}

impl<K: Clone + Ord> Transition<K> {
    fn returning<H>(states: &BTreeMap<String, RouteState<K>>, group: &BTreeMap<K, Proxy<H>>) -> Result<Self, BTreeMap<K, RouteError>> {
        let recorded = states.iter().flat_map(|(file, state)| state.changes().into_iter().flatten().map(move |(proxy, change)| (file, state, proxy, change)));
        let returning = recorded.map(|(file, state, proxy, change)| match (state, change.previous == change.next, group.contains_key(proxy)) {
            (_, false, true) => Ok(Either::Left((proxy.clone(), (file.clone(), change.clone())))),
            (RouteState::Switching(_), false, false) => Err((proxy.clone(), RouteError::LeftOut)),
            (_, true, _) | (RouteState::Serving(_) | RouteState::Switched(_), false, false) => Ok(Either::Right((proxy.clone(), (file.clone(), change.next.clone())))),
        });
        let (returning, unknown): (Vec<_>, BTreeMap<_, _>) = returning.partition_result();
        unknown.is_empty().ok_or(unknown)?;
        let (changes, kept): (Vec<_>, Vec<_>) = returning.into_iter().partition_map(identity);
        Ok(Self { changes: grouped(changes), kept: grouped(kept) })
    }

    fn of(&self, proxy: &K) -> Option<&BTreeMap<String, Change>> { self.changes.get(proxy).filter(|changes| !changes.is_empty()) }

    fn kept(&self) -> impl Iterator<Item = (String, (K, Routes))> {
        self.kept.iter().flat_map(|(proxy, files)| files.iter().filter(|(_, routes)| !routes.is_empty()).map(move |(file, routes)| (file.clone(), (proxy.clone(), routes.clone()))))
    }

    fn states(&self, state: fn(BTreeMap<K, Change>) -> RouteState<K>) -> BTreeMap<String, RouteState<K>> {
        let changed = self.changes.iter().flat_map(|(proxy, files)| files.iter().map(move |(file, change)| (file.clone(), (proxy.clone(), change.clone()))));
        let kept = self.kept().map(|(file, (proxy, routes))| (file, (proxy, Change { previous: routes.clone(), next: routes })));
        grouped(changed.chain(kept)).into_iter().map(|(file, changes)| (file, state(changes))).collect()
    }

    fn returned(&self, former: BTreeMap<K, BTreeMap<String, Routes>>) -> BTreeMap<String, RouteState<K>> {
        let former = former.into_iter().flat_map(|(proxy, files)| files.into_iter().map(move |(file, routes)| (file, (proxy.clone(), routes))));
        grouped(former.chain(self.kept())).into_iter().map(|(file, routes)| (file, RouteState::Serving(routes))).collect()
    }
}

fn grouped<A: Ord, B: Ord, T>(entries: impl IntoIterator<Item = (A, (B, T))>) -> BTreeMap<A, BTreeMap<B, T>> {
    entries.into_iter().fold(BTreeMap::new(), |mut groups: BTreeMap<A, BTreeMap<B, T>>, (outer, (inner, value))| {
        groups.entry(outer).or_default().insert(inner, value);
        groups
    })
}

// --- [ERRORS]

#[derive(Debug, thiserror::Error)]
pub enum Failure<K> {
    Proxies(BTreeMap<K, RouteError>),
    Storage(#[source] io::Error),
}

impl<K> Failure<K> {
    #[must_use]
    pub fn kind(&self) -> ErrorKind {
        let is_lasting = |kind: &ErrorKind| !matches!(kind, ErrorKind::Interrupted | ErrorKind::ResourceBusy | ErrorKind::TimedOut | ErrorKind::WouldBlock);
        match self {
            Self::Proxies(failures) => failures.values().map(RouteError::kind).max_by_key(is_lasting).unwrap_or(ErrorKind::Other),
            Self::Storage(failure) => failure.kind(),
        }
    }
}

impl<K: fmt::Display> fmt::Display for Failure<K> {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Proxies(failures) => write!(out, "{}", failures.iter().format_with("; ", |(proxy, failure), write| write(&format_args!("{proxy}: {failure}")))),
            Self::Storage(_) => out.write_str("the state of the routes could not be saved"),
        }
    }
}

#[derive(Debug, thiserror::Error)]
pub enum SwitchError<K> {
    #[error("nothing was changed, and the former routes serve")]
    Refused(#[source] Failure<K>),
    #[error("the next routes did not go into service, and the former routes serve again")]
    Returned {
        #[source]
        failure: Failure<K>,
        unsaved: Option<io::Error>,
    },
    #[error("the former routes did not return everywhere: {restoring}")]
    Unrestored {
        #[source]
        failure: Option<Failure<K>>,
        restoring: Failure<K>,
    },
    #[error("the next routes serve, and that could not be saved")]
    Unsaved(#[source] io::Error),
}

impl<K> SwitchError<K> {
    #[must_use]
    pub fn kind(&self) -> ErrorKind {
        match self {
            Self::Refused(failure) | Self::Returned { failure, .. } | Self::Unrestored { restoring: failure, .. } => failure.kind(),
            Self::Unsaved(failure) => failure.kind(),
        }
    }
}

// --- [PROXIES]

#[derive(Debug)]
#[expect(unevaluated_default_field_value, reason = "Both defaults are empty for every type of name and host")]
pub struct Proxies<'group, K, H> {
    pub members: BTreeMap<K, Proxy<H>>,
    pub loads_within: Duration,
    pub interchangeable: &'group [EntryPoint<'group>] = &[],
    pub loaded: BTreeMap<K, LoadedConfiguration> = BTreeMap::new(),
}

// --- [OPERATIONS] ----------------------------------------------------------------------

impl<K: Clone + Ord, H: Host> Proxies<'_, K, H> {
    // --- [OBSERVATION]

    pub async fn answering(&self, within: Duration) -> (BTreeMap<K, LoadedConfiguration>, BTreeMap<K, RouteError>) { self.each(Some, async |proxy, _| proxy.answering(within).await).await }

    async fn each<'group, Input, T>(
        &'group self,
        input: impl Fn(&'group K) -> Option<Input>,
        work: impl AsyncFn(&'group Proxy<H>, Input) -> Result<T, RouteError>,
    ) -> (BTreeMap<K, T>, BTreeMap<K, RouteError>) {
        let working = self.members.iter().filter_map(|(name, proxy)| Some((name, proxy, input(name)?)));
        let outcomes = join_all(working.map(async |(name, proxy, input)| (name.clone(), work(proxy, input).await))).await;
        outcomes.into_iter().partition_map(|(name, outcome)| match outcome {
            Ok(value) => Either::Left((name, value)),
            Err(error) => Either::Right((name, error)),
        })
    }

    // --- [SWITCHING]

    pub async fn switch<'routes>(
        &self,
        routes: impl Fn(&K) -> BTreeMap<String, Vec<Route<'routes>>>,
        earlier: &BTreeMap<String, RouteState<K>>,
        mut save: impl AsyncFnMut(&BTreeMap<String, RouteState<K>>) -> io::Result<()>,
    ) -> Result<BTreeMap<String, RouteState<K>>, SwitchError<K>> {
        let desired = self.members.keys().map(|name| (name, routes(name))).collect::<BTreeMap<_, _>>();
        let files = desired.values().flat_map(BTreeMap::keys).cloned().collect::<BTreeSet<_>>();
        let concerned = earlier.iter().filter(|(file, _)| files.contains(*file)).map(|(file, state)| (file.clone(), state.clone()));
        let (interrupted, complete): (BTreeMap<_, _>, BTreeMap<_, _>) = concerned.partition(|(_, state)| matches!(state, RouteState::Switching(_)));
        let returned = self.restore(&interrupted, &mut save).await.map_err(|restoring| SwitchError::Unrestored { failure: None, restoring })?;
        let earlier = complete.into_iter().chain(returned).collect::<BTreeMap<_, _>>();

        let preparing = self.each(
            |name| Some((name, desired.get(&name)?)),
            async |proxy, (name, routes)| {
                let recorded = |file: &str| earlier.get(file)?.routes(name);
                match self.loaded.get(name) {
                    Some(loaded) => proxy.prepare(&files, routes, recorded, loaded).await,
                    None => proxy.prepare(&files, routes, recorded, &proxy.answering(self.loads_within).await?).await,
                }
            },
        );
        let prepared = everywhere(preparing.await).map_err(SwitchError::Refused)?;
        let (changes, kept): (BTreeMap<_, BTreeMap<_, _>>, BTreeMap<_, _>) = prepared.into_iter().map(|(name, (changes, kept))| ((name.clone(), changes), (name, kept))).unzip();
        if changes.values().all(BTreeMap::is_empty) {
            return Ok(earlier);
        }

        let left_out =
            earlier.iter().flat_map(|(file, state)| state.served().filter(|(name, _)| !self.members.contains_key(*name)).map(move |(name, routes)| (name.clone(), (file.clone(), routes.clone()))));
        let transition = Transition { changes, kept: kept.into_iter().chain(grouped(left_out)).collect() };
        save(&transition.states(RouteState::Switching)).await.map_err(|error| SwitchError::Refused(Failure::Storage(error)))?;
        let started = Instant::now();
        let installing = self.each(
            |name| transition.of(name),
            async |proxy, changes| {
                let files = changes.iter().map(|(file, Change { previous, next })| (file.as_str(), Change { previous, next })).collect::<Vec<_>>();
                proxy.replace(&files, self.loads_within).await
            },
        );
        let Err(failure) = everywhere(installing.await) else {
            let switched = transition.states(RouteState::Switched);
            save(&switched).await.map_err(SwitchError::Unsaved)?;
            return Ok(switched);
        };
        Err(match self.go_back(&transition, self.loads_within.saturating_sub(started.elapsed())).await {
            Ok(serving) => SwitchError::Returned { failure, unsaved: save(&serving).await.err() },
            Err(restoring) => SwitchError::Unrestored { failure: Some(failure), restoring },
        })
    }

    pub async fn restore(
        &self,
        states: &BTreeMap<String, RouteState<K>>,
        mut save: impl AsyncFnMut(&BTreeMap<String, RouteState<K>>) -> io::Result<()>,
    ) -> Result<BTreeMap<String, RouteState<K>>, Failure<K>> {
        let transition = Transition::returning(states, &self.members).map_err(Failure::Proxies)?;
        if states.values().all(|state| matches!(state, RouteState::Serving(_))) {
            return Ok(states.clone());
        }
        if states.values().any(|state| matches!(state, RouteState::Switched(_))) {
            save(&transition.states(RouteState::Switching)).await.map_err(Failure::Storage)?;
        }
        let returned = self.go_back(&transition, self.loads_within).await?;
        save(&returned).await.map_err(Failure::Storage)?;
        Ok(states.clone().into_iter().chain(returned).collect())
    }

    async fn go_back(&self, transition: &Transition<K>, answers_within: Duration) -> Result<BTreeMap<String, RouteState<K>>, Failure<K>> {
        let returning = self.each(
            |name| transition.of(name),
            async |proxy, changes| {
                let open = poll_until(answers_within, async || proxy.entry_points().await, |_| true).await?;
                let former = changes.iter().map(|(file, Change { previous, next })| (file.clone(), previous.reachable(next, &open, self.interchangeable))).collect::<BTreeMap<_, _>>();
                let files = former.iter().filter_map(|(file, routes)| Some((file.as_str(), Change { previous: &changes.get(file)?.next, next: routes }))).collect::<Vec<_>>();
                proxy.replace(&files, self.loads_within).await?;
                Ok(former)
            },
        );
        Ok(transition.returned(everywhere(returning.await)?))
    }
}

impl<H: Host> Proxy<H> {
    async fn prepare<'state>(
        &self,
        files: &BTreeSet<String>,
        routes: &BTreeMap<String, Vec<Route<'_>>>,
        recorded: impl Fn(&str) -> Option<&'state Routes>,
        loaded: &LoadedConfiguration,
    ) -> Result<(BTreeMap<String, Change>, BTreeMap<String, Routes>), RouteError> {
        let present = loaded.files().collect::<BTreeSet<_>>();
        let governed = files.iter().filter(|file| routes.contains_key(*file) || recorded(file).is_some() || present.contains(file.as_str()));
        let reading = governed.map(async |file| {
            let drafts = Drafts::new(routes.get(file).into_iter().flatten())?;
            let previous = match recorded(file) {
                Some(routes) => Some(routes.clone()),
                None if present.contains(file.as_str()) => self.installed(file).await?,
                None => None,
            };
            Ok::<_, RouteError>((file, drafts, previous.unwrap_or_default()))
        });
        let read = join_all(reading).await.into_iter().collect::<Result<Vec<_>, _>>()?;

        let serves = |file: &str, routes: &Routes| recorded(file).map_or_else(|| routes.is_empty(), |recorded| recorded == routes) && loaded.serves(file, routes);
        let (current, differing): (Vec<_>, Vec<_>) = read.into_iter().partition(|(file, drafts, previous)| drafts.kept(previous).is_some_and(|kept| kept == *previous && serves(file, &kept)));
        let answers = self.ask(differing.iter().flat_map(|(_, drafts, _)| drafts.requests())).await?;
        let settled = differing.into_iter().map(|(file, drafts, previous)| (file, drafts.settle(&answers, &previous), previous)).collect::<Vec<_>>();
        let unready = settled.iter().flat_map(|(_, settled, _)| &settled.unready).cloned().collect::<Vec<_>>();
        unready.is_empty().ok_or(RouteError::Unready(unready))?;
        let deserted = || settled.iter().flat_map(|(_, settled, _)| &settled.desertions);
        let answers = self.ask(deserted().flat_map(Desertion::requests)).await?;
        let silent = deserted().filter(|desertion| desertion.is_answered(&answers)).flat_map(|desertion| &desertion.silent).cloned().collect::<Vec<_>>();
        silent.is_empty().ok_or(RouteError::Unready(silent))?;

        let settled = settled.into_iter().map(|(file, settled, previous)| (file.clone(), Change { previous, next: settled.routes }));
        let (unchanged, changes): (BTreeMap<_, _>, BTreeMap<_, _>) = settled.partition(|(file, change)| serves(file, &change.next));
        let kept = current.into_iter().map(|(file, _, previous)| (file.clone(), previous)).chain(unchanged.into_iter().map(|(file, change)| (file, change.previous)));
        Ok((changes, kept.collect()))
    }

    async fn replace(&self, files: &[(&str, Change<&Routes>)], within: Duration) -> Result<LoadedConfiguration, RouteError> {
        let started = Instant::now();
        let taken = files.iter().flat_map(|(_, Change { previous, next })| &next.routers() - &previous.routers()).collect::<BTreeSet<_>>();
        let cedes = |Change { previous, next }: &Change<&Routes>| !(&previous.routers() - &next.routers()).is_disjoint(&taken);
        let (ceding, others): (Vec<_>, Vec<_>) = files.iter().partition(|(_, change)| cedes(change));
        if !(ceding.is_empty() || others.is_empty()) {
            self.upload(&self.contents(others.into_iter().map(|(file, change)| (*file, change.next)))?, within).await?;
        }
        self.install(files.iter().map(|(file, change)| (*file, change.next)), within.saturating_sub(started.elapsed())).await
    }

    pub async fn resume<'files>(&self, files: impl IntoIterator<Item = (&'files str, &'files Routes)>, within: Duration) -> Result<(), RouteError> {
        let started = Instant::now();
        let left = || within.saturating_sub(started.elapsed());
        let files = files.into_iter().collect::<Vec<_>>();
        let loaded = self.answering(within).await?;
        self.install(files.iter().copied().filter(|(file, routes)| !loaded.serves(file, routes)), left()).await?;
        self.wait_healthy(&files.iter().map(|(_, routes)| *routes).collect::<Vec<_>>(), left()).await
    }
}

fn everywhere<K, T>((done, failed): (BTreeMap<K, T>, BTreeMap<K, RouteError>)) -> Result<BTreeMap<K, T>, Failure<K>> { failed.is_empty().ok_or(Failure::Proxies(failed)).map(|()| done) }
