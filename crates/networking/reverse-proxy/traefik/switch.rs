use core::{fmt, time::Duration};
use std::collections::{BTreeMap, BTreeSet};
use std::io::{self, ErrorKind};

use futures::future::join_all;
use itertools::{Either, Itertools};
use serde::{Deserialize, Serialize};
use tokio::time::Instant;

use super::health::HealthRequest;
use super::routes::Routes;
use super::runtime::LoadedConfiguration;
use super::startup::EntryPoint;
use super::{Host, Proxy, RouteError, poll_until, rendered};

// --- [TYPES] ---------------------------------------------------------------------------

// --- [STATE]

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RouteState<K: Ord, R = Routes> {
    pub serving: BTreeMap<K, R>,
    pub next: BTreeMap<K, R>,
    pub former: BTreeMap<K, R>,
}

impl<K: Ord, R> Default for RouteState<K, R> {
    fn default() -> Self { Self { serving: BTreeMap::new(), next: BTreeMap::new(), former: BTreeMap::new() } }
}

impl<K: Ord, R> RouteState<K, R> {
    pub const fn is_switching(&self) -> bool { !self.next.is_empty() }

    pub const fn is_returnable(&self) -> bool { !self.former.is_empty() }

    pub fn completed(self) -> Self {
        let (serving, former) = replaced(self.serving, self.next);
        Self { serving, next: BTreeMap::new(), former }
    }

    pub fn reversed(self) -> Self {
        let (serving, left) = replaced(self.serving, self.former);
        Self { serving, next: self.next.into_iter().chain(left).collect(), former: BTreeMap::new() }
    }

    pub fn abandoned(self) -> Self { Self { next: BTreeMap::new(), ..self } }

    pub fn settled(self) -> Self { Self { former: BTreeMap::new(), ..self } }

    pub fn filter(self, is_member: impl Fn(&K) -> bool) -> Self {
        let [serving, next, former] = [self.serving, self.next, self.former].map(|side| side.into_iter().filter(|(proxy, _)| is_member(proxy)).collect());
        Self { serving, next, former }
    }
}

fn replaced<K: Ord, R>(serving: BTreeMap<K, R>, next: BTreeMap<K, R>) -> (BTreeMap<K, R>, BTreeMap<K, R>) {
    let (former, kept): (BTreeMap<_, _>, BTreeMap<_, _>) = serving.into_iter().partition(|(proxy, _)| next.contains_key(proxy));
    (kept.into_iter().chain(next).collect(), former)
}

// --- [ERRORS]

#[derive(Debug, thiserror::Error)]
pub enum Failure<K> {
    Proxies(BTreeMap<K, RouteError>),
    Storage(#[source] io::Error),
}

impl<K> Failure<K> {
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
    Unsaved(#[source] Failure<K>),
}

impl<K> SwitchError<K> {
    pub const fn failure(&self) -> &Failure<K> {
        match self {
            Self::Refused(failure) | Self::Returned { failure, .. } | Self::Unrestored { restoring: failure, .. } | Self::Unsaved(failure) => failure,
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

    pub async fn answering(&self, within: Duration) -> (BTreeMap<K, LoadedConfiguration>, BTreeMap<K, RouteError>) { self.each(async |_, proxy| proxy.answering(within).await).await }

    pub async fn each<'group, T>(&'group self, work: impl AsyncFn(&'group K, &'group Proxy<H>) -> Result<T, RouteError>) -> (BTreeMap<K, T>, BTreeMap<K, RouteError>) {
        let outcomes = join_all(self.members.iter().map(async |(name, proxy)| (name.clone(), work(name, proxy).await))).await;
        outcomes.into_iter().partition_map(|(name, outcome)| match outcome {
            Ok(value) => Either::Left((name, value)),
            Err(error) => Either::Right((name, error)),
        })
    }

    // --- [SWITCHING]

    pub async fn switch(
        &self,
        routes: impl Fn(&K) -> BTreeMap<String, Routes>,
        earlier: &BTreeMap<String, RouteState<K>>,
        mut save: impl AsyncFnMut(&BTreeMap<String, RouteState<K>>) -> io::Result<()>,
    ) -> Result<BTreeMap<String, RouteState<K>>, SwitchError<K>> {
        let desired = self.members.keys().map(|name| (name, routes(name))).collect::<BTreeMap<_, _>>();
        let files = desired.values().flat_map(BTreeMap::keys).map(String::as_str).collect::<BTreeSet<_>>();
        let concerned = earlier.iter().filter(|(file, _)| files.contains(file.as_str())).map(|(file, state)| (file.clone(), state.clone()));
        let (interrupted, complete): (BTreeMap<_, _>, BTreeMap<_, _>) = concerned.partition(|(_, state)| state.is_switching());
        let returned = self.restore(&interrupted, &mut save).await.map_err(|restoring| SwitchError::Unrestored { failure: None, restoring })?;
        let earlier = complete.into_iter().chain(returned).collect::<BTreeMap<_, _>>();

        let nothing = BTreeMap::new();
        let preparing = self.each(async |name, proxy| {
            let (desired, recorded) = (desired.get(name).unwrap_or(&nothing), |file: &str| earlier.get(file)?.serving.get(name));
            match self.loaded.get(name) {
                Some(loaded) => proxy.prepare(&files, desired, recorded, loaded).await,
                None => proxy.prepare(&files, desired, recorded, &proxy.answering(self.loads_within).await?).await,
            }
        });
        let prepared = everywhere(preparing.await).map_err(SwitchError::Refused)?;
        let changes = prepared.into_iter().flat_map(|(name, files)| files.into_iter().map(move |(file, sides)| (file, (name.clone(), sides)))).into_group_map();
        if changes.is_empty() {
            return Ok(earlier);
        }
        let switching = changes.into_iter().map(|(file, changes)| {
            let (former, next): (Vec<_>, BTreeMap<_, _>) = changes.into_iter().map(|(name, [former, next])| ((name.clone(), former), (name, next))).unzip();
            let serving = earlier.get(&file).into_iter().flat_map(|state| state.serving.clone()).chain(former).collect();
            (file, RouteState { serving, next, ..RouteState::default() })
        });
        let switching = switching.collect::<BTreeMap<_, _>>();

        save(&switching).await.map_err(|error| SwitchError::Refused(Failure::Storage(error)))?;
        let started = Instant::now();
        let installing = self.each(async |name, proxy| proxy.replace(&changes_at(&switching, name).collect::<Vec<_>>(), self.loads_within).await);
        let Err(failure) = everywhere(installing.await) else {
            let switched = switching.into_iter().map(|(file, state)| (file, state.completed())).collect::<BTreeMap<_, _>>();
            save(&switched).await.map_err(|error| SwitchError::Unsaved(Failure::Storage(error)))?;
            return Ok(earlier.into_iter().chain(switched).collect());
        };
        Err(match self.go_back(switching, self.loads_within.saturating_sub(started.elapsed())).await {
            Ok(serving) => SwitchError::Returned { failure, unsaved: save(&serving).await.err() },
            Err(restoring) => SwitchError::Unrestored { failure: Some(failure), restoring },
        })
    }

    pub async fn restore(
        &self,
        states: &BTreeMap<String, RouteState<K>>,
        mut save: impl AsyncFnMut(&BTreeMap<String, RouteState<K>>) -> io::Result<()>,
    ) -> Result<BTreeMap<String, RouteState<K>>, Failure<K>> {
        let is_member = |name: &K| self.members.contains_key(name);
        let returning = states.iter().map(|(file, state)| {
            let former = state.former.iter().filter(|(name, _)| is_member(name)).map(|(name, routes)| (name.clone(), routes.clone())).collect();
            (file.clone(), RouteState { former, ..state.clone() }.reversed())
        });
        let returning = returning.filter(|(_, state)| state.is_switching()).collect::<BTreeMap<_, _>>();
        let unknown = returning.values().flat_map(|state| state.next.keys()).filter(|name| !is_member(name)).map(|name| (name.clone(), RouteError::LeftOut));
        let unknown = unknown.collect::<BTreeMap<_, _>>();
        unknown.is_empty().ok_or(Failure::Proxies(unknown))?;
        if returning.is_empty() {
            return Ok(states.clone());
        }
        if returning.keys().any(|file| states.get(file).is_none_or(|state| !state.is_switching())) {
            save(&returning).await.map_err(Failure::Storage)?;
        }
        let returned = self.go_back(returning, self.loads_within).await?;
        save(&returned).await.map_err(Failure::Storage)?;
        Ok(states.clone().into_iter().chain(returned).collect())
    }

    async fn go_back(&self, switching: BTreeMap<String, RouteState<K>>, answers_within: Duration) -> Result<BTreeMap<String, RouteState<K>>, Failure<K>> {
        let returning = self.each(async |name, proxy| {
            let changes = changes_at(&switching, name).collect::<Vec<_>>();
            if changes.is_empty() {
                return Ok(BTreeMap::new());
            }
            let open = poll_until(answers_within, async || proxy.entry_points().await, |_| true).await?;
            let former = changes.iter().map(|(file, [former, next])| ((*file).to_owned(), former.reachable(next, &open, self.interchangeable))).collect::<BTreeMap<_, _>>();
            let sides = changes.iter().zip(former.values()).map(|((file, [_, next]), former)| (*file, [*next, former])).collect::<Vec<_>>();
            proxy.replace(&sides, self.loads_within).await?;
            Ok(former)
        });
        let former = everywhere(returning.await)?;
        let returned = switching.into_iter().map(|(file, state)| {
            let reached = former.iter().filter_map(|(name, files)| Some((name.clone(), files.get(&file)?.clone())));
            let serving = state.serving.into_iter().chain(reached).collect();
            (file, RouteState { serving, ..RouteState::default() })
        });
        Ok(returned.collect())
    }
}

impl<H: Host> Proxy<H> {
    async fn prepare<'state>(
        &self,
        files: &BTreeSet<&str>,
        desired: &BTreeMap<String, Routes>,
        recorded: impl Fn(&str) -> Option<&'state Routes>,
        loaded: &LoadedConfiguration,
    ) -> Result<BTreeMap<String, [Routes; 2]>, RouteError> {
        let nothing = Routes::default();
        let is_current = |file: &str, routes: &Routes, former: &Routes| routes == former && (routes.is_empty() || recorded(file).is_some()) && loaded.serves(file, routes);
        let sides = files.iter().map(|&file| (file, desired.get(file).unwrap_or(&nothing), recorded(file).or_else(|| loaded.routes(file)).unwrap_or(&nothing)));
        let differing = sides.filter(|(file, desired, former)| !is_current(file, &desired.recalling(former), former)).collect::<Vec<_>>();
        let answers = self.ask(differing.iter().flat_map(|(_, desired, _)| desired.requests())).await?;
        let settling = differing.iter().map(|&(file, desired, former)| {
            let (next, refused) = desired.settle(former, &answers);
            ((file, former, next), refused)
        });
        let (settled, refused): (Vec<_>, Vec<_>) = settling.unzip();
        let refused = refused.concat();

        let silenced = differing.iter().filter(|_| refused.is_empty()).flat_map(|(_, desired, former)| desired.silenced(former, &answers)).collect::<Vec<_>>();
        let left = self.ask(silenced.iter().flat_map(|(_, leaving)| leaving.iter().flatten().cloned())).await?;
        let is_answering = |leaving: &Option<HealthRequest>| leaving.as_ref().is_none_or(|request| left.get(request).is_some_and(|answer| request.accepted(answer).is_some()));
        let deserted = silenced.into_iter().filter(|(_, leaving)| leaving.iter().any(is_answering)).flat_map(|(silent, _)| silent);
        let refused = refused.into_iter().chain(deserted);
        let unready = refused.filter_map(|request| Some((request.clone(), answers.get(request)?.clone()))).collect::<BTreeMap<_, _>>();
        unready.is_empty().ok_or(RouteError::Unready(unready))?;
        Ok(settled.into_iter().filter(|(file, former, next)| !is_current(file, next, former)).map(|(file, former, next)| (file.to_owned(), [former.clone(), next])).collect())
    }

    async fn replace(&self, files: &[(&str, [&Routes; 2])], within: Duration) -> Result<(), RouteError> {
        let started = Instant::now();
        let taken = files.iter().flat_map(|(_, [former, next])| next.names_beside(former)).collect::<BTreeSet<_>>();
        let (ceding, others): (Vec<_>, Vec<_>) = files.iter().partition(|(_, [former, next])| former.names_beside(next).any(|name| taken.contains(name)));
        if !(ceding.is_empty() || others.is_empty()) {
            self.upload(&rendered(others.iter().map(|(file, [_, next])| (*file, *next))), within).await?;
        }
        self.put(&files.iter().map(|(file, [_, next])| (*file, *next)).collect::<Vec<_>>(), within.saturating_sub(started.elapsed())).await
    }

    pub async fn resume<'files>(&self, files: impl IntoIterator<Item = (&'files str, &'files Routes)>, within: Duration) -> Result<(), RouteError> {
        let (started, files) = (Instant::now(), files.into_iter().collect::<Vec<_>>());
        self.install(files.iter().copied(), within).await?;
        self.wait_healthy(&files.iter().map(|(_, routes)| *routes).collect::<Vec<_>>(), within.saturating_sub(started.elapsed())).await
    }
}

fn changes_at<'state, K: Ord>(states: &'state BTreeMap<String, RouteState<K>>, proxy: &K) -> impl Iterator<Item = (&'state str, [&'state Routes; 2])> {
    states.iter().filter_map(move |(file, state)| Some((file.as_str(), [state.serving.get(proxy)?, state.next.get(proxy)?])))
}

fn everywhere<K, T>((done, failed): (BTreeMap<K, T>, BTreeMap<K, RouteError>)) -> Result<BTreeMap<K, T>, Failure<K>> { failed.is_empty().ok_or(Failure::Proxies(failed)).map(|()| done) }
