use core::future;
use core::time::Duration;
use std::collections::{BTreeMap, BTreeSet};

use futures::future::join_all;
use futures::stream::{self, Stream, StreamExt};
use jiff::Timestamp;
use reqwest::Client;
use tokio::sync::watch;
use tokio::time::Instant;
use zirbana::names::Name;
use zirbana_monitoring::alerts::{Peers, Receiver};
use zirbana_telemetry::ServiceIdentity;
use zirbana_telemetry::receive::Limits;
use zirbana_telemetry::serve::fetch;
use zirbana_telemetry::storage::{Query, QueueFilter};

use super::Evaluator;
use super::roles::Work;
use crate::DeploymentError;
use crate::errors::both;
use crate::observation::{before, freshness};

// --- [VALUES] --------------------------------------------------------------------------

pub(super) const RENEWAL: Duration = Duration::from_secs(5);

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Clone, Copy)]
struct Peer {
    heard: Instant,
    awaited: Option<Timestamp>,
}

#[derive(Clone, Default)]
struct Renewal {
    peers: BTreeMap<Name, Peer>,
    away: BTreeSet<Name>,
}

pub(in crate::observation) struct Turns {
    host: Name,
    started: Timestamp,
    renewal: watch::Sender<Renewal>,
}

impl Turns {
    pub(in crate::observation) fn new(host: Name) -> Self { Self { host, started: Timestamp::now(), renewal: watch::Sender::default() } }

    pub(in crate::observation) fn is_first<'order>(&self, order: impl IntoIterator<Item = &'order Name>) -> bool {
        let renewal = self.renewal.borrow();
        self.ahead(order).all(|machine| renewal.away.contains(machine))
    }

    pub(super) fn during<Event: Stream>(&self, work: &Work, begin: impl Fn() -> Event) -> impl Stream<Item = Event::Item> {
        let on_turn = move |()| begin().take_while(move |_| future::ready(self.is_due(work, &self.renewal.borrow())));
        stream::repeat(()).then(move |()| self.reached(work)).flat_map(on_turn)
    }

    fn ahead<'order>(&self, order: impl IntoIterator<Item = &'order Name>) -> impl Iterator<Item = &'order Name> { order.into_iter().take_while(move |machine| **machine != self.host) }

    fn is_due(&self, Work { performers, .. }: &Work, Renewal { peers, away }: &Renewal) -> bool {
        let is_awaited = |performer: &Name| !away.contains(performer) && peers.get(performer).is_some_and(|peer| peer.awaited.is_some());
        self.ahead(performers).all(|machine| away.contains(machine)) && !performers.iter().any(is_awaited)
    }

    async fn reached(&self, work: &Work) { drop(self.renewal.subscribe().wait_for(|renewal| self.is_due(work, renewal)).await); }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

impl Evaluator<'_> {
    const PEER_TIMEOUT: Duration = Duration::from_mins(1);

    pub(super) async fn renew(&self, turns: &Turns, client: &Client, at: Instant) -> Result<(), DeploymentError> {
        let (settings, former) = (self.settings, turns.renewal.borrow().clone());
        let peers = self.asked(client, &former, at).await;
        let is_outside = |machine: &Name| !settings.is_store(machine);
        let follows_others = self.alerting.works.iter().flat_map(|work| turns.ahead(&work.performers)).any(is_outside);
        let standings = if follows_others { self.standings(Timestamp::now()).await } else { Ok(Vec::new()) };
        let has_waited = turns.started < before(Timestamp::now(), freshness(settings.period), 1);
        let absent = standings.iter().flatten().filter_map(|standing| standing.absentee(has_waited)).filter(|machine| is_outside(machine));
        let is_heard = |store: &Name| peers.get(store).is_some_and(|peer| peer.heard.elapsed() < RENEWAL.saturating_mul(2));
        let away = absent.chain(settings.stores.iter().map(|store| store.on.name()).filter(|store| !is_heard(store))).cloned().collect();
        let renewal = Renewal { peers, away };
        let receivers = self.measured().filter(|(work, _)| turns.is_due(work, &renewal)).map_or_default(|_| self.receivers.as_slice());
        let exchanged = self.exchange(receivers).await;
        turns.renewal.send_replace(renewal);
        both(exchanged, standings).map(drop)
    }

    async fn asked(&self, client: &Client, Renewal { peers: former, away }: &Renewal, at: Instant) -> BTreeMap<Name, Peer> {
        let (settings, query, now) = (self.settings, Query::from(QueueFilter::default()), Timestamp::now());
        let (own, unheard) = (settings.destination(&settings.host), Peer { heard: at, awaited: Some(now) });
        let peers = settings.peers().filter(|_| settings.is_store(&settings.host));
        let asked = peers.map(async |(_, store)| {
            let (name, answer) = (store.on.name(), fetch(client, [store.endpoint.as_ref()], &query, Limits::default()).await);
            let known = former.get(name).copied();
            let peer = answer.map_or(known.unwrap_or(unheard), |queues| {
                let awaited = known.filter(|_| !away.contains(name)).unwrap_or(unheard).awaited.filter(|since| {
                    let mut owed = queues.records.iter().filter(|queue| queue.destination == own).filter_map(|queue| queue.oldest);
                    since.saturating_add(Self::PEER_TIMEOUT).is_ok_and(|end| now < end) && owed.any(|oldest| oldest <= *since)
                });
                Peer { heard: at, awaited }
            });
            (name.clone(), peer)
        });
        join_all(asked).await.into_iter().collect()
    }

    async fn exchange(&self, receivers: &[Receiver]) -> Result<(), DeploymentError> {
        let (settings, peers) = (self.settings, self.settings.peers().collect::<Vec<_>>());
        if settings.stores.is_empty() {
            return Ok(());
        }
        let destinations = peers.iter().map(|(name, _)| name.as_str()).collect::<Vec<_>>();
        let probes = self.objectives().filter(|declared| declared.of.pinned().is_none()).map(|declared| self.probe_identity(declared.name.as_ref())).collect::<Vec<_>>();
        let (scope, origin) = (self.scope(), ServiceIdentity { host: Some(settings.host.to_string()), ..self.reporting() });
        let place = settings.stores.iter().take_while(|store| *store.on.name() != settings.host).count() + 1;
        let wait = Self::PEER_TIMEOUT.saturating_mul(u32::try_from(place).unwrap_or(u32::MAX));
        let peers = Peers { telemetry: &self.observations, origin, destinations: &destinations, definitions: &[&scope], probes: &probes, receivers, wait };
        Ok(self.alerts.exchange(&peers, Timestamp::now()).await?)
    }
}
