use core::iter;
use core::net::{IpAddr, SocketAddr};
use core::pin::pin;
use core::time::Duration;
use std::collections::{BTreeMap, BTreeSet};
use std::io::ErrorKind;
use std::path::Path;
use std::sync::{Arc, nonpoison::Mutex};

use futures::stream::{self, FuturesUnordered, StreamExt};
use http::uri::Scheme;
use itertools::Itertools;
use reqwest::{Client, redirect::Policy};
use tokio::time::{Instant, MissedTickBehavior, interval, timeout};
use uuid::Uuid;
use zirbana::app::App;
use zirbana::environment::Environment;
use zirbana::names::Hostname;
use zirbana::project::Document;
use zirbana::reference::{Address, Id, Kind, Segment};
use zirbana::route::{Addressed, Issuance, Visibility};
use zirbana_dns::records::RecordSet;
use zirbana_machine::Machine;
use zirbana_monitoring::contact::{Attempt, Contact, Locations, Round};
use zirbana_ssh::SshError;

use crate::accounts::Secrets;
use crate::host::{Host, Run};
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

enum Subject {
    Machine { declared: Box<zirbana::machine::Machine>, client: Option<zirbana_ssh::Client> },
    Route { entrance: Id<{ Kind::Machine }>, host: Hostname, scheme: Scheme, addresses: Vec<SocketAddr> },
}

impl Subject {
    fn address(&self) -> Address {
        match self {
            Self::Machine { declared, .. } => (&declared.id).into(),
            Self::Route { entrance, host, .. } => Address::from(entrance).child(Segment::Route(host.clone())),
        }
    }

    async fn probe(self, operator: &Operator<'_>, state: &Snapshot, limit: Duration) -> Outcome {
        let subject = self.address();
        let probing = async {
            match self {
                Self::Machine { declared, client } => reach(operator, state, &declared, client).await,
                Self::Route { host, scheme, addresses, .. } => visit(&host, &scheme, &addresses).await.map(|attempt| (attempt, None)),
            }
        };
        match timeout(limit, probing).await {
            Ok(Ok((attempt, client))) => Outcome { subject, attempt: Some(attempt), client },
            Ok(Err(error)) => {
                tracing::debug!(%subject, error = %std::error::Report::new(&error), "a probe did not succeed");
                Outcome { subject, attempt: evidence(&error), client: None }
            }
            Err(_) => Outcome { subject, attempt: Some(Attempt::Failed), client: None },
        }
    }
}

struct Outcome {
    subject: Address,
    attempt: Option<Attempt>,
    client: Option<zirbana_ssh::Client>,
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
    pub(crate) fn round(&self, fresh_for: Duration) -> Option<Round<Address>> {
        let Latest { subjects, attempts } = &*self.0.lock();
        let subjects = subjects.clone()?;
        let recent = attempts.iter().filter(|(subject, (at, _))| subjects.contains(*subject) && at.elapsed() < fresh_for);
        Some(Round { attempts: recent.map(|(subject, (_, attempt))| (subject.clone(), *attempt)).collect(), subjects })
    }

    pub(crate) async fn observe(
        &self,
        run: &Run,
        (document, environment): (&Document, &Environment),
        host: &Host,
        location: impl Fn() -> Option<Id<{ Kind::Machine }>>,
        (period, limit): (Duration, Duration),
    ) -> ! {
        let mut clock = interval(period);
        clock.set_missed_tick_behavior(MissedTickBehavior::Skip);
        let mut states = pin!(stream::unfold(clock, async |mut clock| {
            clock.tick().await;
            let operator = Operator::connecting(run, document, Some(environment), host);
            let state = Secrets::fresh(operator.state()).await;
            Some((state.map(|state| (Arc::new(operator), Arc::new(state))), clock))
        }));
        let (mut probes, mut underway) = (FuturesUnordered::new(), BTreeSet::new());
        let mut clients = BTreeMap::new();
        loop {
            tokio::select! {
                Some(read) = states.next() => match (read, location()) {
                    (Ok(_), None) => (),
                    (Err(error), _) => tracing::debug!(error = %std::error::Report::new(&error), "could not read which machines and routes to observe"),
                    (Ok((operator, state)), Some(location)) => {
                        let subjects = subjects(&state, &document.apps, &location, &clients);
                        self.0.lock().subjects = Some(subjects.iter().map(Subject::address).collect());
                        probes.extend(subjects.into_iter().filter(|subject| underway.insert(subject.address())).map(|subject| {
                            let (operator, state) = (Arc::clone(&operator), Arc::clone(&state));
                            async move { Box::pin(Secrets::fresh(subject.probe(&operator, &state, limit))).await }
                        }));
                    }
                },
                Some(Outcome { subject, attempt, client }) = probes.next() => {
                    underway.remove(&subject);
                    match client {
                        Some(client) => drop(clients.insert(subject.clone(), client)),
                        None => drop(clients.remove(&subject)),
                    }
                    self.0.lock().attempts.extend(attempt.map(|attempt| (subject, (Instant::now(), attempt))));
                }
            }
        }
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

// --- [CONTACTS]

pub(crate) async fn contacts(operator: &Operator<'_>, environment: &Environment) -> Result<Contacts, DeploymentError> {
    let fleet = Fleet::open(operator.store().await?.environment(&operator.name())).await?;
    let roster = fleet.roster(&fleet.read().await?).await?;
    let jumps = environment.machines.iter().filter_map(|machine| Some((&machine.id, machine.connection.jump.as_ref()?))).collect::<Vec<_>>();
    let machines = located(&roster, jumps.iter().map(|&(machine, jump)| (machine.clone(), jump.clone())), |subject| Id::try_from(subject).ok());
    let all = located(&roster, jumps.iter().map(|&(machine, jump)| (machine.into(), jump.into())), |subject| Some(Address::clone(subject)));
    let routes = all.into_iter().filter(|(subject, _)| matches!(subject.segments(), [Segment::Machine(_), Segment::Route(_)])).collect();
    Ok(Contacts { roster, machines, routes })
}

fn located<Subject: Clone + Ord>(
    roster: &Roster,
    gateways: impl Iterator<Item = (Subject, Subject)>,
    read: impl Fn(&Address) -> Option<Subject>,
) -> BTreeMap<Subject, Contact<Id<{ Kind::Machine }>, Subject>> {
    let enrolled = roster.members.keys().map(|location| (location.clone(), read(&location.into()))).collect();
    let records = roster.heartbeats().map(|(location, _, received, heartbeat)| (location.clone(), (received, heartbeat.observations.narrowed(&read)))).collect();
    Locations { enrolled, gateways: gateways.collect(), fresh_for: roster.lease }.contacts(&records, roster.at)
}

// --- [SUBJECTS]

fn subjects(state: &Snapshot, apps: &[App], location: &Id<{ Kind::Machine }>, clients: &BTreeMap<Address, zirbana_ssh::Client>) -> Vec<Subject> {
    let Some(named) = state.declared.as_deref() else { return Vec::new() };
    let machines = named.machines.iter().filter(|machine| machine.id != *location && state.hosts.contains_key(&machine.id) && !matches!(state.availability(machine), Availability::Off { .. }));
    let machines = machines.map(|machine| Subject::Machine { client: clients.get(&Address::from(&machine.id)).cloned(), declared: Box::new(machine.clone()) });
    iter::chain(machines, routes(state, (named, apps), location)).collect()
}

fn routes(state: &Snapshot, (named, apps): (&Environment, &[App]), location: &Id<{ Kind::Machine }>) -> Vec<Subject> {
    let (routes, _) = named.addressed_routes(apps);
    let issued = named.certificates(routes.iter().map(|(_, routed)| routed));
    let direct = routes.iter().map(|(_, routed)| routed).filter(|routed| matches!((routed.route.visibility, &routed.route.edge), (Visibility::Public, None))).unique_by(|routed| &routed.hostname);
    let published = direct.filter_map(|Addressed { hostname, .. }| {
        let scheme = if let Some(Ok(Issuance::Http(_) | Issuance::Dns(..))) = issued.get(hostname) { Scheme::HTTPS } else { Scheme::HTTP };
        Some((hostname, scheme, &state.name(hostname)?.publication.records))
    });
    let entrances = state.entered().filter(|(machine, entrance)| machine != location && entrance.withdrawal.as_ref().is_none_or(|withdrawal| withdrawal.cause.is_observed())).collect::<Vec<_>>();
    let routes = published.cartesian_product(&entrances).filter_map(|((host, scheme, records), (machine, entrance))| {
        let answers = records.iter().flat_map(RecordSet::zone_values).filter_map(|value| value.parse::<IpAddr>().ok()).collect::<BTreeSet<_>>();
        let visited = entrance.exposure.public.iter().filter(|&address| entrance.withdrawal.is_some() || answers.contains(address));
        let addresses = visited.map(|&address| SocketAddr::new(address, 0)).collect::<Vec<_>>();
        (!addresses.is_empty()).then(|| Subject::Route { entrance: machine.clone(), host: host.clone(), scheme, addresses })
    });
    routes.collect()
}

// --- [PROBES]

async fn reach(operator: &Operator<'_>, state: &Snapshot, machine: &zirbana::machine::Machine, open: Option<zirbana_ssh::Client>) -> Result<(Attempt, Option<zirbana_ssh::Client>), DeploymentError> {
    let client = match (open.filter(|client| !client.is_closed()), state.declared.as_deref()) {
        (Some(client), _) => client,
        (None, Some(named)) => operator.connections(named).open(machine, state.into()).await?,
        (None, None) => return Err(DeploymentError::Unplanned { name: machine.id.name().clone() }),
    };
    match Machine::from(client.clone()).read(Path::new(BOOT_ID)).await {
        Err(_) if client.is_closed() => Ok((Attempt::Failed, None)),
        read => Ok((Attempt::Answered { boot: read.ok().flatten().and_then(|text| Uuid::try_parse_ascii(text.trim_ascii()).ok()) }, Some(client))),
    }
}

async fn visit(host: &Hostname, scheme: &Scheme, addresses: &[SocketAddr]) -> Result<Attempt, DeploymentError> {
    let host = host.wildcard_domain().map_or_else(|| host.to_string(), |domain| format!("any.{domain}"));
    let client = Client::builder().no_proxy().redirect(Policy::none()).tls_danger_accept_invalid_certs(true).resolve_to_addrs(&host, addresses).build();
    let client = client.map_err(|error| DeploymentError::foreign(FailureClass::Defect, error))?;
    Ok(match client.get(format!("{scheme}://{host}/")).send().await {
        Ok(_) => Attempt::Answered { boot: None },
        Err(_) => Attempt::Failed,
    })
}

fn evidence(error: &DeploymentError) -> Option<Attempt> {
    error.leaves(None).find_map(|(_, leaf)| match leaf {
        DeploymentError::Ssh(failure) => match &**failure {
            SshError::HostKey { .. } | SshError::Login { .. } => Some(Attempt::Answered { boot: None }),
            SshError::Unreached { source, .. } if source.kind() == ErrorKind::ConnectionRefused => Some(Attempt::Answered { boot: None }),
            failure => failure.is_retryable().then_some(Attempt::Failed),
        },
        _ => None,
    })
}
