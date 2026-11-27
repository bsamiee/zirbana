use core::iter;
use core::net::Ipv4Addr;
use core::num::NonZero;
use std::collections::BTreeMap;

use secrecy::{ExposeSecret as _, SecretString};
use zirbana_catalog::{Base, Member, Property, ports};
use zirbana_document::{App, Source};
use zirbana_types::{Duration, Kind, Name, reserved};

// --- [MODELS] --------------------------------------------------------------------------

#[derive(Debug, Clone, Copy)]
pub enum Connection<'share> {
    Database { spelling: &'share str, password: &'share SecretString },
    Prefix { spelling: &'share str, password: &'share SecretString },
    Bucket { spelling: &'share str, id: &'share SecretString, secret: &'share SecretString },
    Queue { name: &'share str, role: &'share str, database: &'share str, password: &'share SecretString },
    Stream { spelling: &'share str, app: &'share Name, retention: Duration, password: &'share SecretString },
}

// --- [OPERATIONS] ----------------------------------------------------------------------

#[must_use]
pub fn outputs(connection: Connection<'_>, member: Member, loopback: &BTreeMap<NonZero<u16>, NonZero<u16>>) -> Option<Vec<(Property, SecretString)>> {
    const HOST: Ipv4Addr = Ipv4Addr::LOCALHOST;
    const REGION: &str = "us-east-1";
    let published = ports(member).iter().map(|port| loopback.get(port).copied()).collect::<Option<Vec<_>>>()?;
    let url = |role: &str, password: &SecretString, port: NonZero<u16>, database: &str| format!("postgresql://{role}:{}@{HOST}:{port}/{database}?sslmode=disable", password.expose_secret());
    let given = match (connection, &published) {
        (Connection::Database { spelling, password }, &[server, pooler]) => {
            let direct = url(spelling, password, server, spelling);
            vec![
                (Property::Host, HOST.to_string()),
                (Property::Port, server.to_string()),
                (Property::User, spelling.to_owned()),
                (Property::Password, password.expose_secret().to_owned()),
                (Property::Database, spelling.to_owned()),
                (Property::Url, direct.clone()),
                (Property::PoolUrl, url(spelling, password, pooler, spelling)),
                (Property::ReadUrl, format!("{direct}&options=-c%20default_transaction_read_only%3Don")),
            ]
        }
        (Connection::Prefix { spelling, password }, &[port]) => vec![
            (Property::Host, HOST.to_string()),
            (Property::Port, port.to_string()),
            (Property::User, spelling.to_owned()),
            (Property::Password, password.expose_secret().to_owned()),
            (Property::Prefix, format!("{spelling}:")),
            (Property::Url, format!("redis://{spelling}:{}@{HOST}:{port}", password.expose_secret())),
        ],
        (Connection::Bucket { spelling, id, secret }, &[port]) => vec![
            (Property::Endpoint, format!("http://{HOST}:{port}")),
            (Property::Region, REGION.to_owned()),
            (Property::Bucket, spelling.to_owned()),
            (Property::AccessKeyId, id.expose_secret().to_owned()),
            (Property::SecretAccessKey, secret.expose_secret().to_owned()),
        ],
        (Connection::Queue { name, role, database, password }, &[_, pooler]) =>
            vec![(Property::Store, member.to_string()), (Property::Url, url(role, password, pooler, database)), (Property::Name, name.to_owned())],
        (Connection::Stream { spelling, app, retention, password }, &[_, pooler]) => vec![
            (Property::Store, member.to_string()),
            (Property::Url, url(spelling, password, pooler, spelling)),
            (Property::Name, spelling.to_owned()),
            (Property::Retention, retention.to_string()),
            (Property::App, app.to_string()),
        ],
        (
            Connection::Database { spelling: _, password: _ }
            | Connection::Prefix { spelling: _, password: _ }
            | Connection::Bucket { spelling: _, id: _, secret: _ }
            | Connection::Queue { name: _, role: _, database: _, password: _ }
            | Connection::Stream { spelling: _, app: _, retention: _, password: _ },
            _,
        ) => return None,
    };
    Some(iter::chain(given, [(Property::Tls, false.to_string())]).map(|(property, value)| (property, SecretString::from(value))).collect())
}

#[must_use]
pub fn local_telemetry(backend: &Name, app: &App, process: u32) -> Vec<(&'static str, String)> {
    let based = match &app.source {
        Source::Base(Base::Node(_)) => Some(("OTEL_NODE_RESOURCE_DETECTORS", "env,host,os,process")),
        Source::Base(Base::Python(_)) => Some(("OTEL_PYTHON_LOG_CORRELATION", "true")),
        Source::Base(Base::Dotnet(_) | Base::Rust(_)) | Source::Files(_) | Source::Image(_) => None,
    };
    let local = const { reserved(Kind::Environment).unwrap() };
    let attributes = format!("service.namespace={backend},deployment.environment.name={local},service.instance.id={}.{process}", app.id.name);
    let fixed = [
        ("OTEL_EXPORTER_OTLP_PROTOCOL", "http/protobuf"),
        ("OTEL_LOGS_EXPORTER", "none"),
        ("OTEL_ATTRIBUTE_VALUE_LENGTH_LIMIT", "32768"),
        ("OTEL_SPAN_ATTRIBUTE_COUNT_LIMIT", "64"),
        ("OTEL_SPAN_EVENT_COUNT_LIMIT", "16"),
        ("OTEL_EVENT_ATTRIBUTE_COUNT_LIMIT", "16"),
    ];
    let fixed = iter::chain(fixed, based).map(|(name, value)| (name, value.to_owned()));
    fixed.chain([("OTEL_SERVICE_NAME", app.id.name.to_string()), ("OTEL_RESOURCE_ATTRIBUTES", attributes)]).collect()
}
