use core::future;
use core::time::Duration;
use std::collections::BTreeMap;

use futures::future::{OptionFuture, join_all};
use futures::stream::{self, Stream, StreamExt};
use jiff::Timestamp;
use reqwest::Client;
use tokio::sync::watch;
use zirbana::names::Name;
use zirbana::telemetry::ObservationStore;
use zirbana_monitoring::MonitoringStore;
use zirbana_monitoring::alerts::Peers;
use zirbana_telemetry::ServiceIdentity;
use zirbana_telemetry::receive::Limits;
use zirbana_telemetry::serve::fetch;
use zirbana_telemetry::storage::{QueueQuery, Queues};

use super::Monitor;
use crate::DeploymentError;
use crate::errors::both;

// --- [VALUES] --------------------------------------------------------------------------

pub(super) const RENEWAL: Duration = Duration::from_secs(5);
const PEER_TIMEOUT: Duration = Duration::from_mins(1);

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Clone, Copy)]
pub(super) enum Turn {
    Judging,
    Probing,
    Always,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Standing {
    Returned(Timestamp),
    Current,
}

#[derive(Clone, Default)]
struct Held {
    peers: BTreeMap<Name, Standing>,
    judging: bool,
    probing: bool,
    heard: Option<i64>,
}

#[derive(Default)]
pub(super) struct Turns(watch::Sender<Held>);

impl Turns {
    fn has(&self, turn: Turn) -> bool {
        let held = self.0.borrow();
        match turn {
            Turn::Judging => held.judging,
            Turn::Probing => held.probing,
            Turn::Always => true,
        }
    }

    async fn reached(&self, turn: Turn) {
        let mut changes = self.0.subscribe();
        while !self.has(turn) && changes.changed().await.is_ok() {}
    }

    pub(super) fn during<Work: Stream>(&self, turn: Turn, begin: impl Fn() -> Work) -> impl Stream<Item = Work::Item> {
        let on_turn = move |()| begin().take_while(move |_| future::ready(self.has(turn)));
        stream::repeat(()).then(move |()| self.reached(turn)).flat_map(on_turn)
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

impl Monitor<'_> {
    pub(super) async fn renew(&self, turns: &Turns, client: &Client) -> Result<(), DeploymentError> {
        let Held { peers: former, heard, .. } = turns.0.borrow().clone();
        let is_store = |machine: &Name| self.settings.stores.iter().any(|store| store.on.name() == machine);
        let peers = OptionFuture::from(is_store(&self.settings.host).then(|| self.answering(client, &former))).await.unwrap_or_default();
        let exchanged = self.exchange().await;
        let follows_others = self.alerting.probing.iter().flatten().any(|machine| !is_store(machine));
        let absent = OptionFuture::from(follows_others.then(|| self.absent(Timestamp::now()))).await.transpose().map(Option::unwrap_or_default);
        let is_away = |machine: &Name| if is_store(machine) { !peers.contains_key(machine) } else { absent.as_ref().is_ok_and(|absent| absent.contains_key::<str>(machine.as_ref())) };
        let is_caught_up = peers.values().all(|standing| *standing == Standing::Current);
        let is_next = |ahead: Option<&Vec<Name>>| is_caught_up && ahead.is_some_and(|ahead| ahead.iter().all(is_away));
        let (judging, probing) = (is_next(self.alerting.judging.as_ref()), is_next(self.alerting.probing.as_ref()));
        let heeded = OptionFuture::from((judging && !self.settings.stores.is_empty()).then(|| self.heed(heard))).await.transpose();
        turns.0.send_replace(Held { peers, judging, probing, heard: *heeded.as_ref().unwrap_or(&heard) });
        both(both(exchanged, heeded), absent).map(drop)
    }

    async fn answering(&self, client: &Client, former: &BTreeMap<Name, Standing>) -> BTreeMap<Name, Standing> {
        let (own, query, now) = (format!("{}/{}", self.settings.project().name, self.settings.host), QueueQuery::default(), Timestamp::now());
        let asked = self.settings.stores.iter().filter(|store| store.on.name() != &self.settings.host).map(async |store| {
            let Queues(queues) = fetch(client, store.endpoint.as_ref(), &query, Limits::default()).await.ok()?;
            let standing = match former.get(store.on.name()) {
                Some(Standing::Current) => Standing::Current,
                returned => {
                    let since = if let Some(Standing::Returned(since)) = returned { *since } else { now };
                    let mut owed = queues.iter().filter(|queue| queue.destination == own).filter_map(|queue| queue.oldest);
                    let is_awaited = since.saturating_add(PEER_TIMEOUT).is_ok_and(|end| now < end) && owed.any(|oldest| oldest <= since);
                    if is_awaited { Standing::Returned(since) } else { Standing::Current }
                }
            };
            Some((store.on.name().clone(), standing))
        });
        join_all(asked).await.into_iter().flatten().collect()
    }

    pub(super) fn merging(&self) -> MonitoringStore {
        let is_other = |store: &&ObservationStore| store.on.name() != &self.settings.host;
        let ahead = self.settings.stores.iter().take_while(is_other).count();
        let position = ahead + usize::from(self.settings.stores.iter().any(|store| is_other(&store)));
        self.alerts.clone().with_peer_position(u32::try_from(position).unwrap_or(u32::MAX), PEER_TIMEOUT)
    }

    async fn exchange(&self) -> Result<(), DeploymentError> {
        let peers = self.settings.peers();
        if peers.is_empty() {
            return Ok(());
        }
        let destinations = peers.keys().map(String::as_str).collect::<Vec<_>>();
        let probes = self.alerting.objectives.iter().filter(|declared| declared.of.pinned().is_none()).map(|declared| self.probe_identity(declared.name.as_ref())).collect::<Vec<_>>();
        let (scope, origin) = (self.scope(), ServiceIdentity { host: Some(self.settings.host.to_string()), ..self.reporting() });
        let peers = Peers { telemetry: &self.observations, origin, destinations: &destinations, definitions: &[&scope], probes: &probes };
        Ok(self.merging().exchange(&peers, Timestamp::now()).await?)
    }
}
