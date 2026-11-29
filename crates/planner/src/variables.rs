use core::iter;
use core::net::Ipv4Addr;
use core::num::NonZero;
use std::collections::{BTreeMap, BTreeSet};

use itertools::{Either, Itertools as _};
use nonempty_collections::NEVec;
use secrecy::{ExposeSecret as _, SecretString};
use url::Url;
use zirbana_catalog::{Base, Member, Property, REGION, Reach, interface, ports};
use zirbana_document::{App, Need, Queue, Request, Source, given, shared};
use zirbana_resolver::{Home, Instance, Share, ShareKind, spelled};
use zirbana_types::{Category, Kind, Name, Owner, VariableName, reserved};

use crate::PlanError;

// --- [MODELS] --------------------------------------------------------------------------

#[derive(Debug, Clone, Copy)]
pub enum Connection<'share> {
    Database { spelling: &'share str, password: &'share SecretString },
    Prefix { spelling: &'share str, password: &'share SecretString },
    Bucket { spelling: &'share str, id: &'share SecretString, secret: &'share SecretString },
    Queue { name: &'share str, role: &'share str, database: &'share str, password: &'share SecretString },
    Stream { spelling: &'share str, app: &'share Name, password: &'share SecretString },
}

#[derive(Debug, Clone, Copy)]
pub enum Credential<'kept> {
    Password(&'kept SecretString),
    Key { id: &'kept SecretString, secret: &'kept SecretString },
}

#[derive(Debug, Clone)]
pub struct Serving<'kept> {
    pub ports: &'kept BTreeMap<NonZero<u16>, NonZero<u16>>,
    pub credentials: BTreeMap<&'kept str, Credential<'kept>>,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

#[must_use]
pub fn needed(app: &App, instances: Vec<Instance>) -> Vec<Instance> {
    let own = |owner: &Owner| match owner {
        Owner::App { app: of, key: _ } => *of == app.id,
        Owner::Backend { name: _ } => false,
    };
    let sends = |share: &Share| homed(&share.kind).any(|(_, senders)| senders.iter().any(own));
    let holds = |instance: &Instance| instance.shares.iter().any(|share| own(&share.owner) || sends(share));
    let (held, rest): (Vec<_>, Vec<_>) = instances.into_iter().partition(holds);
    let proxied = held.iter().any(|instance| matches!(interface(instance.category).reach, Reach::Proxied));
    let fronting = rest.into_iter().filter(|instance| proxied && matches!(instance.category, Category::ReverseProxy));
    iter::chain(held, fronting).collect()
}

pub fn connected(app: &App, needed: &[Instance], kept: &BTreeMap<Name, Serving<'_>>) -> Result<Vec<(VariableName, SecretString)>, NEVec<PlanError>> {
    let holders = needed.iter().flat_map(|instance| instance.shares.iter().map(move |share| (&share.owner, instance))).collect::<BTreeMap<_, _>>();
    let shares = needed.iter().flat_map(|instance| &instance.shares);
    let homes = shares.flat_map(|share| homed(&share.kind).map(move |(queue, _)| (queue, &share.owner))).collect::<BTreeMap<_, _>>();
    let postgres = app.needs.iter().find(|(_, request)| matches!(request, Request::Postgres(_)));
    let first = postgres.map(|(key, _)| Owner::App { app: app.id.clone(), key: key.clone() });
    let outcomes = given(app).map(|(key, Need { category, member, widening: _, variable: _, variables, request })| {
        let owner = Owner::App { app: app.id.clone(), key: key.clone() };
        let spelling = spelled(&owner, category);
        let queue = shared(&request).map_or_else(|| owner.clone(), |name| Owner::Backend { name: name.clone() });
        let sends = matches!(*request, Request::Queue(Queue { name: Some(_), retention: _, database: _ }));
        let routed = match (sends, &first, homes.get(&queue).copied()) {
            (true, Some(database), _) => Some((database, database)),
            (true, None, Some(home)) => Some((home, &owner)),
            (false, _, Some(home)) => Some((home, home)),
            (_, _, None) => None,
        };
        let homing = || routed.ok_or_else(|| PlanError::Unhomed { queue: queue.clone() });
        let holder = match &*request {
            Request::Queue(_) | Request::Receive(_) => homing()?.0,
            Request::Postgres(_) | Request::Bucket(_) | Request::Cache | Request::Kv | Request::Stream(_) | Request::Identity(_) => &owner,
        };
        let (holding, member) = holders.get(holder).map_or((category, member), |held| (held.category, held.placed));
        let instance = zirbana_catalog::instance(holding);
        let served = kept.get(&instance).ok_or_else(|| PlanError::Unrecorded { instance: instance.clone() })?;
        let unlogged = |login: &str| PlanError::Unlogged { instance: instance.clone(), spelling: login.to_owned() };
        let password = |login: &str| match served.credentials.get(login) {
            Some(Credential::Password(password)) => Ok(*password),
            Some(Credential::Key { id: _, secret: _ }) | None => Err(unlogged(login)),
        };
        let database = |of| spelled(of, Category::RelationalDatabase);
        let [home, role, name] = routed.map_or_default(|(held, role)| [database(held), database(role), spelled(&queue, Category::Queue)]);
        let connection = match &*request {
            Request::Postgres(_) => Connection::Database { spelling: &spelling, password: password(&spelling)? },
            Request::Cache | Request::Kv => Connection::Prefix { spelling: &spelling, password: password(&spelling)? },
            Request::Bucket(_) => match served.credentials.get(spelling.as_str()) {
                Some(Credential::Key { id, secret }) => Connection::Bucket { spelling: &spelling, id, secret },
                Some(Credential::Password(_)) | None => return Err(unlogged(&spelling)),
            },
            Request::Stream(_) => Connection::Stream { spelling: &spelling, app: app.id.name(), password: password(&spelling)? },
            Request::Queue(_) | Request::Receive(_) => Connection::Queue { name: &name, role: &role, database: &home, password: password(&role)? },
            Request::Identity(_) => return Err(PlanError::Unvalued { instance, category }),
        };
        let mut values = outputs(connection, &instance, member, served.ports)?.into_iter().collect::<BTreeMap<_, _>>();
        let named = variables.into_iter().map(|(property, variable)| values.remove(&property).map(|value| (variable, value)));
        named.collect::<Option<Vec<_>>>().ok_or(PlanError::Unvalued { instance, category })
    });
    let (values, failed): (Vec<_>, Vec<_>) = outcomes.partition_result();
    NEVec::try_from_vec(failed).map_or_else(|| Ok(values.into_iter().flatten().collect()), Err)
}

pub fn outputs(connection: Connection<'_>, instance: &Name, member: Member, loopback: &BTreeMap<NonZero<u16>, NonZero<u16>>) -> Result<Vec<(Property, SecretString)>, PlanError> {
    const HOST: Ipv4Addr = Ipv4Addr::LOCALHOST;
    const DIRECT: &str = "sslmode=disable";
    const READ: &str = "sslmode=disable&options=-c default_transaction_read_only%3Don";
    #[expect(clippy::expect_used, reason = "A loopback URL parses, and its host takes a user and a password")]
    let located = |scheme: &str, user: &str, key: &SecretString, port: NonZero<u16>, path: &str, query: Option<&str>| {
        let mut url = Url::parse(&format!("{scheme}://{HOST}:{port}")).expect("a URL of a host and a port");
        url.set_username(user).expect("a URL with a host takes a user");
        url.set_password(Some(key.expose_secret())).expect("a URL with a host takes a password");
        url.set_path(path);
        url.set_query(query);
        String::from(url)
    };
    let category = match connection {
        Connection::Database { spelling: _, password: _ } => Category::RelationalDatabase,
        Connection::Prefix { spelling: _, password: _ } => Category::Cache,
        Connection::Bucket { spelling: _, id: _, secret: _ } => Category::ObjectStorage,
        Connection::Queue { name: _, role: _, database: _, password: _ } => Category::Queue,
        Connection::Stream { spelling: _, app: _, password: _ } => Category::Stream,
    };
    let unvalued = || PlanError::Unvalued { instance: instance.clone(), category };
    let (published, unported): (Vec<_>, Vec<_>) = ports(member).iter().partition_map(|port| match loopback.get(port) {
        Some(kept) => Either::Left(*kept),
        None => Either::Right((instance.clone(), *port)),
    });
    NEVec::try_from_vec(unported).map_or(Ok(()), |ports| Err(PlanError::Unported { ports }))?;
    let given = match (connection, published.as_slice()) {
        (Connection::Database { spelling, password }, &[server, pooler]) => vec![
            (Property::Host, HOST.to_string()),
            (Property::Port, server.to_string()),
            (Property::User, spelling.to_owned()),
            (Property::Password, password.expose_secret().to_owned()),
            (Property::Database, spelling.to_owned()),
            (Property::Url, located("postgresql", spelling, password, server, spelling, Some(DIRECT))),
            (Property::PoolUrl, located("postgresql", spelling, password, pooler, spelling, Some(DIRECT))),
            (Property::ReadUrl, located("postgresql", spelling, password, server, spelling, Some(READ))),
        ],
        (Connection::Prefix { spelling, password }, &[port]) => vec![
            (Property::Host, HOST.to_string()),
            (Property::Port, port.to_string()),
            (Property::User, spelling.to_owned()),
            (Property::Password, password.expose_secret().to_owned()),
            (Property::Prefix, format!("{spelling}:")),
            (Property::Url, located("redis", spelling, password, port, "", None)),
        ],
        (Connection::Bucket { spelling, id, secret }, &[port]) => vec![
            (Property::Endpoint, format!("http://{HOST}:{port}")),
            (Property::Region, REGION.to_owned()),
            (Property::Bucket, spelling.to_owned()),
            (Property::AccessKeyId, id.expose_secret().to_owned()),
            (Property::SecretAccessKey, secret.expose_secret().to_owned()),
        ],
        (Connection::Queue { name, role, database, password }, &[_, pooler]) => {
            let url = located("postgresql", role, password, pooler, database, Some(DIRECT));
            vec![(Property::Store, member.to_string()), (Property::Url, url), (Property::Name, name.to_owned())]
        }
        (Connection::Stream { spelling, app, password }, &[_, pooler]) => {
            let url = located("postgresql", spelling, password, pooler, spelling, Some(DIRECT));
            vec![(Property::Store, member.to_string()), (Property::Url, url), (Property::Name, spelling.to_owned()), (Property::App, app.to_string())]
        }
        (
            Connection::Database { spelling: _, password: _ }
            | Connection::Prefix { spelling: _, password: _ }
            | Connection::Bucket { spelling: _, id: _, secret: _ }
            | Connection::Queue { name: _, role: _, database: _, password: _ }
            | Connection::Stream { spelling: _, app: _, password: _ },
            _,
        ) => return Err(unvalued()),
    };
    let mut given = iter::chain(given, [(Property::Tls, false.to_string())]).collect::<BTreeMap<_, _>>();
    let ordered = interface(category).properties.iter().map(|property| given.remove(property).map(|value| (*property, SecretString::from(value))));
    ordered.collect::<Option<Vec<_>>>().ok_or_else(unvalued)
}

#[must_use]
pub fn local_telemetry(backend: &Name, app: &App, process: u32) -> Vec<(&'static str, String)> {
    let based = match &app.source {
        Source::Base(Base::Node(_)) => Some(("OTEL_NODE_RESOURCE_DETECTORS", "env,host,os,process")),
        Source::Base(Base::Python(_)) => Some(("OTEL_PYTHON_LOG_CORRELATION", "true")),
        Source::Base(Base::Dotnet(_) | Base::Rust(_)) | Source::Files(_) | Source::Image(_) => None,
    };
    let local = const { reserved(Kind::Environment).unwrap() };
    let attributes = format!("service.namespace={backend},deployment.environment.name={local},service.instance.id={}.{process}", app.id.name());
    let fixed = [
        ("OTEL_EXPORTER_OTLP_PROTOCOL", "http/protobuf"),
        ("OTEL_LOGS_EXPORTER", "none"),
        ("OTEL_ATTRIBUTE_VALUE_LENGTH_LIMIT", "32768"),
        ("OTEL_SPAN_ATTRIBUTE_COUNT_LIMIT", "64"),
        ("OTEL_SPAN_EVENT_COUNT_LIMIT", "16"),
        ("OTEL_EVENT_ATTRIBUTE_COUNT_LIMIT", "16"),
    ];
    let fixed = iter::chain(fixed, based).map(|(name, value)| (name, value.to_owned()));
    fixed.chain([("OTEL_SERVICE_NAME", app.id.name().to_string()), ("OTEL_RESOURCE_ATTRIBUTES", attributes)]).collect()
}

fn homed(kind: &ShareKind) -> impl Iterator<Item = (&Owner, &BTreeSet<Owner>)> {
    let queues = match kind {
        ShareKind::Database { extensions: _, structure: _, queues, streams: _ } => Some(queues),
        ShareKind::Bucket { lock: _ } | ShareKind::Prefix | ShareKind::Project => None,
    };
    queues.into_iter().flatten().filter_map(|work| match &work.home {
        Home::Here { retention: _, senders } => Some((&work.name, senders)),
        Home::There(_) => None,
    })
}
