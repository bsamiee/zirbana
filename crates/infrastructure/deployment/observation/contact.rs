use core::hash::Hash;
use core::iter;
use core::net::SocketAddr;
use core::pin::pin;
use core::time::Duration;
use std::collections::{BTreeMap, BTreeSet};
use std::io::ErrorKind;
use std::sync::{Arc, nonpoison::Mutex};

use futures::FutureExt;
use futures::future::LocalBoxFuture;
use futures::stream::{FuturesUnordered, StreamExt};
use http::uri::Scheme;
use itertools::Itertools;
use reqwest::{Client, redirect::Policy};
use tokio::time::{Instant, timeout};
use uuid::Uuid;
use zirbana::names::Hostname;
use zirbana::reference::{Address, Id, Kind, Segment};
use zirbana::route::Visibility;
use zirbana::values::View;
use zirbana_dns::records::RecordSet;
use zirbana_machine::Machine;
use zirbana_monitoring::contact::{Attempt, Contact, Locations};
use zirbana_ssh::SshError;

use crate::observation::ticks;
use crate::operator::Operator;
use crate::state::Snapshot;
use crate::state::availability::Availability;
use crate::state::controllers::{Fleet, Roster};
use crate::{DeploymentError, FailureClass};

// --- [VALUES] --------------------------------------------------------------------------

const BOOT_ID: &str = "/proc/sys/kernel/random/boot_id";

// --- [TYPES] ---------------------------------------------------------------------------

// --- [CONTACTS]

pub(crate) struct Contacts {
    pub roster: Roster,
    pub machines: BTreeMap<Id<{ Kind::Machine }>, Contact<Id<{ Kind::Machine }>, Id<{ Kind::Machine }>>>,
    pub routes: BTreeMap<Address, Contact<Id<{ Kind::Machine }>, Address>>,
}

// --- [SUBJECTS]

struct Subject<'held> {
    address: Address,
    probing: LocalBoxFuture<'held, Result<(Attempt, Option<zirbana_ssh::Client>), DeploymentError>>,
}

// --- [OBSERVER]

#[derive(Default)]
struct Latest {
    subjects: Option<BTreeSet<Address>>,
    attempts: BTreeMap<Address, (Instant, Attempt)>,
}

#[derive(Default)]
pub(crate) struct Observer(Mutex<Latest>);

impl Observer {
    pub(crate) fn round(&self, fresh_for: Duration) -> Option<BTreeMap<Address, Option<Attempt>>> {
        let Latest { subjects, attempts } = &*self.0.lock();
        let recent = |subject: &Address| attempts.get(subject).filter(|(at, _)| at.elapsed() < fresh_for).map(|(_, attempt)| *attempt);
        Some(subjects.as_ref()?.iter().map(|subject| (subject.clone(), recent(subject))).collect())
    }

    pub(crate) async fn observe(&self, operator: &Operator<'_>, location: impl Fn() -> Option<Id<{ Kind::Machine }>>, period: Duration, limit: Duration) -> ! {
        let mut states = pin!(ticks(period).then(async |_| operator.with_run(&operator.run.renewed()).state().await.map(Arc::new)));
        let (mut probes, mut underway) = (FuturesUnordered::new(), BTreeSet::new());
        let mut clients = BTreeMap::new();
        loop {
            tokio::select! {
                Some(read) = states.next() => match (read, location()) {
                    (Ok(_), None) => (),
                    (Err(error), _) => tracing::debug!(%error, "could not read which machines and routes to observe"),
                    (Ok(state), Some(location)) => {
                        let subjects = operator.subjects(&state, &location, &clients);
                        self.0.lock().subjects = Some(subjects.iter().map(|subject| subject.address.clone()).collect());
                        let started = subjects.into_iter().filter(|subject| underway.insert(subject.address.clone()));
                        probes.extend(started.map(async |Subject { address, probing }| (address, timeout(limit, probing).await.unwrap_or(Ok((Attempt::Failed, None))))));
                    }
                },
                Some((subject, probed)) = probes.next() => {
                    let failed = probed.as_ref().err().inspect(|error| tracing::debug!(%subject, %error, "a probe did not succeed")).and_then(evidence);
                    let (attempt, client) = probed.map_or((failed, None), |(attempt, client)| (Some(attempt), client));
                    underway.remove(&subject);
                    self.0.lock().attempts.extend(attempt.map(|attempt| (subject.clone(), (Instant::now(), attempt))));
                    clients.insert(subject, client);
                }
            }
        }
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

// --- [CONTACTS]

impl Operator<'_> {
    pub(crate) async fn contacts(&self) -> Result<Contacts, DeploymentError> {
        let fleet = Fleet::open(self.partition().await?).await?;
        let roster = fleet.roster(&fleet.read().await?).await?;
        let jumps = self.environment.machines.iter().filter_map(|machine| Some((&machine.id, machine.connection.jump.as_ref()?))).collect::<Vec<_>>();
        let machines = located(&roster, jumps.iter().map(|&(machine, jump)| (machine.clone(), jump.clone())), |subject| Id::try_from(subject).ok());
        let all = located(&roster, jumps.iter().map(|&(machine, jump)| (machine.into(), jump.into())), |subject| Some(Address::clone(subject)));
        let routes = all.into_iter().filter(|(subject, _)| matches!(subject.segments(), [Segment::Machine(_), Segment::Route(_)])).collect();
        Ok(Contacts { roster, machines, routes })
    }
}

fn located<Subject: Clone + Hash + Ord>(
    roster: &Roster,
    gateways: impl Iterator<Item = (Subject, Subject)>,
    read: impl Fn(&Address) -> Option<Subject>,
) -> BTreeMap<Subject, Contact<Id<{ Kind::Machine }>, Subject>> {
    let enrolled = roster.members.keys().map(|location| (location.clone(), read(&location.into()))).collect();
    let records = roster.heartbeats().map(|(location, _, received, heartbeat)| (location.clone(), (received, heartbeat.observations.narrowed(&read)))).collect();
    Locations { enrolled, gateways: gateways.collect(), fresh_for: roster.lease }.contacts(&records, roster.at)
}

// --- [SUBJECTS]

impl Operator<'_> {
    fn subjects<'held>(&'held self, state: &Arc<Snapshot>, location: &Id<{ Kind::Machine }>, clients: &BTreeMap<Address, Option<zirbana_ssh::Client>>) -> Vec<Subject<'held>> {
        let Some(named) = state.declared.as_deref() else { return Vec::new() };
        let machines =
            named.machines.iter().filter(|machine| machine.id != *location && state.hosts.contains_key(&machine.id) && !matches!(state.target(*machine).availability, Availability::Off { .. }));
        let machines = machines.map(|machine| {
            let address = Address::from(&machine.id);
            let (state, machine, client) = (Arc::clone(state), machine.clone(), clients.get(&address).cloned().flatten());
            let probing = async move { reach(&self.with_run(&self.run.renewed()), &state, &machine, client).await };
            Subject { address, probing: probing.boxed_local() }
        });
        iter::chain(machines, routes(state, &View::new(self.document, named), location)).collect()
    }
}

fn routes(state: &Snapshot, view: &View<'_>, location: &Id<{ Kind::Machine }>) -> Vec<Subject<'static>> {
    let direct = view.routes().filter(|routed| matches!((routed.route.visibility, &routed.route.edge), (Visibility::Public, None))).unique_by(|routed| &routed.hostname);
    let published = direct.filter_map(|routed| Some((&routed.hostname, view.scheme(routed)?, &state.name(&routed.hostname)?.publication.records)));
    let entrances = state.entered().filter(|(machine, entrance)| machine != location && entrance.withdrawal.as_ref().is_none_or(|withdrawal| withdrawal.cause.is_observed())).collect::<Vec<_>>();
    let routes = published.cartesian_product(&entrances).filter_map(|((host, scheme, records), (machine, entrance))| {
        let answers = records.iter().flat_map(RecordSet::ips).collect::<BTreeSet<_>>();
        let visited = entrance.exposure.public.iter().filter(|&address| entrance.withdrawal.is_some() || answers.contains(address));
        let addresses = visited.map(|&address| SocketAddr::new(address, 0)).collect::<Vec<_>>();
        (!addresses.is_empty()).then(|| Subject { address: Address::from(machine).child(Segment::Route(host.clone())), probing: visit(host.clone(), scheme, addresses).boxed_local() })
    });
    routes.collect()
}

// --- [PROBES]

async fn reach(operator: &Operator<'_>, state: &Snapshot, machine: &zirbana::machine::Machine, open: Option<zirbana_ssh::Client>) -> Result<(Attempt, Option<zirbana_ssh::Client>), DeploymentError> {
    let client = match open.filter(|client| !client.is_closed()) {
        Some(client) => client,
        None => operator.with_environment(state.declared.as_deref().unwrap_or(operator.environment)).open(machine, state.into()).await?,
    };
    match Machine::from(client.clone()).read(BOOT_ID).await {
        Err(_) if client.is_closed() => Ok((Attempt::Failed, None)),
        read => Ok((Attempt::Answered { boot: read.ok().flatten().and_then(|text| Uuid::try_parse_ascii(text.trim_ascii()).ok()) }, Some(client))),
    }
}

async fn visit(host: Hostname, scheme: Scheme, addresses: Vec<SocketAddr>) -> Result<(Attempt, Option<zirbana_ssh::Client>), DeploymentError> {
    let host = host.wildcard_domain().map_or_else(|| host.to_string(), |domain| format!("any.{domain}"));
    let client = Client::builder().no_proxy().redirect(Policy::none()).tls_danger_accept_invalid_certs(true).resolve_to_addrs(&host, &addresses).build();
    let client = client.map_err(|error| DeploymentError::reported(FailureClass::Defect, error))?;
    let answered = client.get(format!("{scheme}://{host}/")).send().await;
    Ok((answered.map_or(Attempt::Failed, |_| Attempt::Answered { boot: None }), None))
}

fn evidence(error: &DeploymentError) -> Option<Attempt> {
    error.causes().find_map(|cause| match cause.exact::<SshError>()? {
        SshError::HostKey { .. } | SshError::Login { .. } => Some(Attempt::Answered { boot: None }),
        SshError::Unreached { source, .. } if source.kind() == ErrorKind::ConnectionRefused => Some(Attempt::Answered { boot: None }),
        failure => failure.is_retryable().then_some(Attempt::Failed),
    })
}
