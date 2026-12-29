use core::net::{IpAddr, Ipv4Addr, SocketAddr};
use core::num::NonZero;
use std::collections::{BTreeMap, BTreeSet};
use std::error::Report;
use std::sync::Arc;

use futures::{StreamExt, stream};
use jiff::{SignedDuration, Timestamp};
use opentelemetry::KeyValue;
use opentelemetry_proto::tonic::metrics::v1::Metric;
use opentelemetry_proto::tonic::metrics::v1::number_data_point::Value;
use opentelemetry_semantic_conventions::attribute::{DB_NAMESPACE, MESSAGING_CONSUMER_GROUP_NAME, MESSAGING_DESTINATION_NAME, SERVER_ADDRESS};
use secrecy::{ExposeSecret, SecretString};
use serde::{Deserialize, Serialize};
use serde_with::serde_as;
use sqlx::postgres::{PgConnectOptions, PgSslMode};
use sqlx::{Connection, PgConnection};
use tokio::time::{Instant, timeout_at};
use zirbana::environment::Environment;
use zirbana::names::Name;
use zirbana::reference::{Id, Kind, Segment};
use zirbana_docker::{Docker, Project};
use zirbana_jobs::postgres::Statistics;
use zirbana_jobs::postgres::schema::Schema;
use zirbana_machine::Machine;
use zirbana_placement::catalog::{Generated, ServiceEngine};
use zirbana_placement::connection::{HostedEndpoint, Tls};
use zirbana_placement::postgres::{EngineRole, engine_role};
use zirbana_postgres::installation::POOLER_PORT;
use zirbana_postgres::statistics::{DatabaseSample, Sample};
use zirbana_provisioning::execution::Exposed;
use zirbana_ssh::forwarding::Target;
use zirbana_telemetry::ServiceIdentity;
use zirbana_telemetry::metrics::{Instrument, Series, metrics, number};

use super::{Reading, Sampling};
use crate::continuity::Database;
use crate::hosted::{Opened, configuration};
use crate::record::{Credentials, Instance, Record};
use crate::services::ServiceTarget;
use crate::services::postgres::queues::session;
use crate::state::Snapshot;
use crate::{DeploymentError, operator::Operator};

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Serialize, Deserialize)]
pub(super) struct Hosted {
    instance: Name,
    source: HostedSource,
}

#[derive(Debug, Serialize, Deserialize)]
enum HostedSource {
    Database { name: String, access: Result<Endpoint, String> },
    Unavailable(String),
}

#[serde_as]
#[derive(Debug, Serialize, Deserialize)]
struct Endpoint {
    host: String,
    port: NonZero<u16>,
    authority: Option<String>,
    reader: String,
    user: String,
    #[serde_as(serialize_as = "Exposed")]
    password: SecretString,
}

impl Hosted {
    pub(super) fn replace_credentials(&mut self, instances: &BTreeSet<&Name>, record: &Record) -> Option<()> {
        let HostedSource::Database { name, access: Ok(endpoint) } = &mut self.source else { return None };
        let held = record.instances.get(&self.instance).filter(|_| instances.contains(&self.instance))?;
        let login = held.credentials.logins.get(&endpoint.reader)?;
        name.clone_from(&login.object);
        endpoint.user.clone_from(&login.user);
        endpoint.password.clone_from(&login.password);
        Some(())
    }

    pub(super) const fn unread(instance: Name, reason: String) -> Self { Self { instance, source: HostedSource::Unavailable(reason) } }

    pub(super) async fn observe(&self, machine: &Machine, identity: &ServiceIdentity, sampling: &Sampling) -> Reading {
        let (database, access) = match &self.source {
            HostedSource::Database { name, access } => (Some(name.as_str()), access.as_ref().map(|endpoint| (name.as_str(), endpoint)).map_err(String::as_str)),
            HostedSource::Unavailable(reason) => (None, Err(reason.as_str())),
        };
        let (online, sampled) = match access {
            Ok((name, endpoint)) => endpoint.sample(machine, name, sampling).await,
            Err(error) => (None, Err(DeploymentError::Reported(error.to_owned()))),
        };
        let observed = Timestamp::now();
        let attributes = [database.map(|name| KeyValue::new(DB_NAMESPACE, name.to_owned())), access.ok().map(|(_, endpoint)| KeyValue::new(SERVER_ADDRESS, endpoint.host.clone()))];
        let outcome = sampled.map(|sample| sample.metrics().collect()).map_err(Arc::new);
        let identity = ServiceIdentity { name: Some(self.instance.to_string()), instance: database.map(str::to_owned), ..identity.clone() };
        let mut reading = Reading::new(identity, "hosted-postgres", observed, attributes.into_iter().flatten(), outcome);
        reading.metrics.extend(online.into_iter().flat_map(|active| up(observed, active)));
        reading
    }
}

impl Endpoint {
    async fn sample(&self, machine: &Machine, database: &str, sampling: &Sampling) -> (Option<bool>, Result<DatabaseSample, DeploymentError>) {
        let options = PgConnectOptions::new_without_pgpass()
            .host(&self.host)
            .port(self.port.get())
            .username(&self.user)
            .password(self.password.expose_secret())
            .database(database)
            .application_name(env!("CARGO_PKG_NAME"));
        let options = match &self.authority {
            Some(authority) => options.ssl_mode(PgSslMode::VerifyFull).ssl_root_cert_from_pem(authority.as_bytes().to_vec()),
            None => options.ssl_mode(PgSslMode::Require),
        };
        let run = async |connection_options: &PgConnectOptions| {
            let ordinary = Sampling { until: None, ..*sampling };
            let connect = ordinary.within("connect to hosted PostgreSQL", async { PgConnection::connect_with(connection_options).await.map_err(zirbana_postgres::PostgresError::from) });
            let attempt = match sampling.until {
                None => Some(connect.await),
                Some(until) if until <= Instant::now() => None,
                Some(until) => timeout_at(until, connect).await.ok(),
            };
            match attempt {
                None => (None, Err(DeploymentError::Reported("The collection deadline elapsed before hosted PostgreSQL reachability could be determined".to_owned()))),
                Some(Err(error)) => (Some(false), Err(error)),
                Some(Ok(mut connection)) => {
                    let sample = sampling.within("sample hosted PostgreSQL", DatabaseSample::observe(&mut connection)).await;
                    let close = async { connection.close().await.map_err(zirbana_postgres::PostgresError::from) };
                    (Some(true), DeploymentError::cleaned(sample, sampling.within("close the database connection", close).await))
                }
            }
        };
        match machine {
            Machine::Local => run(&options).await,
            Machine::Ssh(connection) => {
                let target = Target::Tcp { host: self.host.clone().into(), port: self.port.get() };
                let forwarding = connection.forward_local(SocketAddr::from((Ipv4Addr::LOCALHOST, 0)), target);
                match sampling.within("reach hosted PostgreSQL through SSH", forwarding).await {
                    Err(error) => (None, Err(error)),
                    Ok(forward) => {
                        let options = options.hostaddr(IpAddr::V4(Ipv4Addr::LOCALHOST)).port(forward.address().port());
                        let (online, result) = run(&options).await;
                        (online, DeploymentError::cleaned(result, sampling.within("close the PostgreSQL tunnel", forward.close()).await))
                    }
                }
            }
        }
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

// --- [LOCAL_DATABASES]

pub(super) fn local(record: &Record, selected: impl Fn(&Name) -> bool) -> (Record, BTreeSet<Database>) {
    let instances = record.instances.iter().filter(|(name, held)| {
        selected(name) && (held.postgres.is_some() || held.ports.contains_key(&POOLER_PORT) || held.ownership.as_ref().is_some_and(|ownership| ownership.engine == ServiceEngine::Postgres))
    });
    let queues = crate::worker::historical(instances.clone().map(|(instance, _)| instance), record).map(|(stored, name)| Database { instance: stored.name.clone(), name }).collect();
    let instances = instances
        .map(|(name, held)| {
            let secrets = held.secrets.get(&Generated::Password).map(|password| (Generated::Password, password.clone()));
            (name.clone(), Instance {
                secrets: secrets.into_iter().collect(),
                ports: held.ports.clone(),
                credentials: Credentials { administrator: held.credentials.administrator.clone(), ..Credentials::default() },
                postgres: held.postgres.clone(),
                system_identifier: held.system_identifier,
                ..Instance::default()
            })
        })
        .collect();
    (Record { instances }, queues)
}

pub(super) async fn queues(docker: &Docker, project: &Project, record: &Record, databases: &BTreeSet<Database>, identity: &ServiceIdentity, sampling: &Sampling) -> Vec<Reading> {
    let schema = Schema::default();
    stream::iter(databases)
        .map(async |database| {
            let work = async {
                let stored = record.stored(&database.instance)?;
                let target = ServiceTarget { docker, project, stored, bound: sampling.parallel };
                session(&target.postgres()?, &database.name, None, async |connection| schema.statistics(connection).await).await
            };
            let outcome = sampling.within("sample queues", work).await.map(|sample| queue_metrics(&sample)).map_err(Arc::new);
            Reading::new(subject(identity, database), "queue", Timestamp::now(), [KeyValue::new(DB_NAMESPACE, database.name.clone())], outcome)
        })
        .buffer_unordered(sampling.parallel.get())
        .collect()
        .await
}

fn queue_metrics(sample: &Statistics) -> Vec<Metric> {
    let reading = |name, unit| Series { time: sample.at, start: None, name, unit, instrument: Instrument::Gauge };
    let count = |name, unit, value, attributes| reading(name, unit).point(number(value), attributes);
    let age = |name, value: Option<SignedDuration>, attributes| value.map(|value| reading(name, "s").point(Value::AsDouble(value.as_secs_f64()), attributes));
    let queues = sample.queues.iter().flat_map(|queue| {
        let attributes = [KeyValue::new(MESSAGING_DESTINATION_NAME, queue.name.clone())];
        let counts =
            [("queue.jobs.ready", queue.ready), ("queue.jobs.delayed", queue.delayed), ("queue.jobs.leased", queue.leased), ("queue.jobs.suspended", queue.suspended), ("queue.jobs.dead", queue.dead)];
        let state = [("queue.paused", queue.paused), ("queue.retired", queue.retired)].map(|(name, value)| count(name, "1", value.into(), attributes.clone()));
        let oldest = queue.oldest_ready.or((queue.ready == 0).then_some(SignedDuration::ZERO));
        counts.map(|(metric, value)| count(metric, "{job}", value, attributes.clone())).into_iter().chain(state).chain(age("queue.jobs.oldest_ready", oldest, attributes))
    });
    let groups = sample.consumer_groups.iter().flat_map(|group| {
        let attributes = [KeyValue::new(MESSAGING_DESTINATION_NAME, group.stream.clone()), KeyValue::new(MESSAGING_CONSUMER_GROUP_NAME, group.name.clone())];
        let counts = [("stream.consumer.lag", group.lag), ("stream.consumer.dropped", group.dropped), ("stream.consumer.leased", group.leased), ("stream.consumer.dead", group.dead)];
        counts.map(move |(metric, value)| reading(metric, "{message}").point(number(value), attributes.clone()))
    });
    let streams = sample.streams.iter().map(|stream| count("stream.pending", "{message}", stream.pending, [KeyValue::new(MESSAGING_DESTINATION_NAME, stream.name.clone())]));
    let outboxes = sample.outboxes.iter().flat_map(|outbox| {
        let attributes = [KeyValue::new(MESSAGING_DESTINATION_NAME, outbox.queue.clone())];
        let counts = [("queue.outbox.pending", outbox.pending), ("queue.outbox.conflicts", outbox.conflicts)];
        let oldest = outbox.oldest_pending.or((outbox.pending == 0).then_some(SignedDuration::ZERO));
        counts.map(|(metric, value)| count(metric, "{job}", value, attributes.clone())).into_iter().chain(age("queue.outbox.oldest_pending", oldest, attributes))
    });
    metrics(queues.chain(groups).chain(streams).chain(outboxes))
}

// --- [HOSTED_DATABASES]

pub(super) async fn hosted(
    environment: &Environment,
    host: &Id<{ Kind::Machine }>,
    state: &Snapshot,
    operator: &Operator<'_>,
    serving: &BTreeMap<&Name, &HostedEndpoint>,
    sampling: &Sampling,
) -> Vec<Hosted> {
    let fallback = crate::monitoring::machines(environment).next();
    let runtimes = state.records.keys().filter_map(|address| match address.segments() {
        [Segment::Instance(name), Segment::Runtime] => Some((address, name)),
        _ => None,
    });
    let selected = runtimes.filter_map(|(address, name)| match configuration(state, address) {
        Ok(Some(configuration)) if configuration.collector(environment) == Some(host) => Some((address, configuration.name().clone(), Ok(()))),
        Err(error) if fallback == Some(host) => Some((address, name.clone(), Err(Report::new(&error).to_string()))),
        _ => None,
    });
    let opening = stream::iter(selected).map(async |(address, instance, configured)| {
        let databases = state
            .services
            .instances
            .get(&instance)
            .into_iter()
            .flat_map(|held| {
                held.shares.keys().filter_map(move |name| {
                    let reader = engine_role(name, EngineRole::Reader);
                    let database = held.credentials.logins.get(&reader).map_or(name, |login| &login.object);
                    held.shares.contains_key(&reader).then(|| (held, database.clone(), reader))
                })
            })
            .collect::<Vec<_>>();
        let outcome = async {
            configured.map_err(DeploymentError::Reported)?;
            (!databases.is_empty()).ok_or_else(|| DeploymentError::Reported(format!("no database readers of {address} are recorded")))?;
            Ok::<_, DeploymentError>(match serving.get(&instance) {
                Some(endpoint) => {
                    let authority = match &endpoint.tls {
                        Tls::Verified { authority } => Some(authority.clone()),
                        Tls::Disabled | Tls::Require => None,
                    };
                    (endpoint.host.to_string(), endpoint.port, authority)
                }
                None => {
                    let opened = Opened::of(operator.supplier_accounts().await?, state, address, state.held(address)?)
                        .await?
                        .ok_or_else(|| DeploymentError::Reported(format!("{address} has no recorded database server")))?;
                    let access = opened.account.connection(&opened.server, false).await?;
                    let port = NonZero::new(access.endpoint.port).ok_or_else(|| DeploymentError::Reported(format!("{address} has no PostgreSQL port")))?;
                    (access.endpoint.host, port, access.authority)
                }
            })
        };
        let resolved = sampling.within("locate the hosted PostgreSQL server", outcome).await.map_err(|error| Report::new(&error).to_string());
        let unrecorded = resolved.as_ref().err().filter(|_| databases.is_empty()).map(|cause| Hosted::unread(instance.clone(), cause.clone()));
        databases
            .into_iter()
            .map(|(held, name, reader)| {
                let access = resolved.as_ref().map_err(Clone::clone).and_then(|(hostname, port, authority)| {
                    let (user, password) = held.login(&reader).ok_or_else(|| format!("no reader for {instance}/{name} is recorded"))?;
                    Ok(Endpoint { host: hostname.clone(), port: *port, authority: authority.clone(), reader, user: user.to_owned(), password: password.clone() })
                });
                Hosted { instance: instance.clone(), source: HostedSource::Database { name, access } }
            })
            .chain(unrecorded)
            .collect::<Vec<_>>()
    });
    opening.buffer_unordered(sampling.parallel.get()).flat_map(stream::iter).collect().await
}

// --- [MEASUREMENTS]

pub(super) fn up(at: Timestamp, active: bool) -> impl Iterator<Item = Metric> {
    let state = Series { time: at, start: None, name: "postgres.up", unit: "1", instrument: Instrument::Gauge };
    metrics([state.point(number(active.into()), [])]).into_iter()
}

fn subject(identity: &ServiceIdentity, database: &Database) -> ServiceIdentity {
    ServiceIdentity { name: Some(database.instance.to_string()), instance: Some(database.name.clone()), ..identity.clone() }
}
