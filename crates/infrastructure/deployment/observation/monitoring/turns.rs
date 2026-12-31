use core::future;
use core::time::Duration;
use std::collections::{BTreeMap, BTreeSet};

use futures::future::{OptionFuture, join_all};
use futures::stream::{self, Stream, StreamExt};
use jiff::Timestamp;
use reqwest::Client;
use tokio::sync::watch;
use zirbana::names::Name;
use zirbana_monitoring::MonitoringStore;
use zirbana_monitoring::alerts::Peers;
use zirbana_telemetry::ServiceIdentity;
use zirbana_telemetry::receive::Limits;
use zirbana_telemetry::serve::fetch;
use zirbana_telemetry::storage::{Query, QueueFilter};

use super::Monitor;
use super::roles::Turn;
use crate::DeploymentError;
use crate::errors::both;

// --- [VALUES] --------------------------------------------------------------------------

pub(super) const RENEWAL: Duration = Duration::from_secs(5);
const PEER_TIMEOUT: Duration = Duration::from_mins(1);

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Clone, Copy, PartialEq, Eq)]
enum Peer {
    Returned(Timestamp),
    Current,
}

#[derive(Clone, Default)]
struct Renewal {
    peers: BTreeMap<Name, Peer>,
    turns: BTreeSet<Turn>,
    heeded: Option<i64>,
}

#[derive(Default)]
pub(super) struct Turns(watch::Sender<Renewal>);

impl Turns {
    pub(super) fn during<Work: Stream>(&self, turn: Turn, begin: impl Fn() -> Work) -> impl Stream<Item = Work::Item> {
        let on_turn = move |()| begin().take_while(move |_| future::ready(self.0.borrow().turns.contains(&turn)));
        stream::repeat(()).then(move |()| self.reached(turn)).flat_map(on_turn)
    }

    async fn reached(&self, turn: Turn) { drop(self.0.subscribe().wait_for(|renewal| renewal.turns.contains(&turn)).await); }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

impl Monitor<'_> {
    pub(super) async fn renew(&self, turns: &Turns, client: &Client) -> Result<(), DeploymentError> {
        let Renewal { peers: former, heeded: latest, .. } = turns.0.borrow().clone();
        let (settings, order) = (self.settings, &self.alerting.turns);
        let peers = OptionFuture::from(settings.is_store(&settings.host).then(|| self.answering(client, &former))).await.unwrap_or_default();
        let exchanged = self.exchange().await;
        let follows_others = order.get(&Turn::Probing).into_iter().flatten().any(|machine| !settings.is_store(machine));
        let absent = OptionFuture::from(follows_others.then(|| self.absent(Timestamp::now()))).await.transpose().map(Option::unwrap_or_default);
        let is_away = |machine: &Name| {
            if settings.is_store(machine) { !peers.contains_key(machine) } else { absent.as_ref().is_ok_and(|absent| absent.contains_key::<str>(machine.as_ref())) }
        };
        let is_caught_up = peers.values().all(|peer| *peer == Peer::Current);
        let reached = order.iter().filter(|(_, ahead)| is_caught_up && ahead.iter().all(is_away)).map(|(turn, _)| *turn).collect::<BTreeSet<_>>();
        let heeded = OptionFuture::from((reached.contains(&Turn::Judging) && !settings.stores.is_empty()).then(|| self.heed(latest))).await.transpose();
        turns.0.send_replace(Renewal { peers, turns: reached, heeded: *heeded.as_ref().unwrap_or(&latest) });
        both(both(exchanged, heeded), absent).map(drop)
    }

    async fn answering(&self, client: &Client, former: &BTreeMap<Name, Peer>) -> BTreeMap<Name, Peer> {
        let (own, query, now) = (self.settings.destination(&self.settings.host), Query::from(QueueFilter::default()), Timestamp::now());
        let asked = self.settings.peers().into_values().map(async |(_, store)| {
            let queues = fetch(client, store.endpoint.as_ref(), &query, Limits::default()).await.ok()?.records;
            let peer = match former.get(store.on.name()) {
                Some(Peer::Current) => Peer::Current,
                returned => {
                    let since = if let Some(Peer::Returned(since)) = returned { *since } else { now };
                    let mut owed = queues.iter().filter(|queue| queue.destination == own).filter_map(|queue| queue.oldest);
                    let is_awaited = since.saturating_add(PEER_TIMEOUT).is_ok_and(|end| now < end) && owed.any(|oldest| oldest <= since);
                    if is_awaited { Peer::Returned(since) } else { Peer::Current }
                }
            };
            Some((store.on.name().clone(), peer))
        });
        join_all(asked).await.into_iter().flatten().collect()
    }

    fn merging(&self) -> MonitoringStore {
        let position = self.settings.ahead().count() + self.settings.peers().len().min(1);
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
