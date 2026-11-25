//! What a process `exec` runs on this computer receives beside its settings.
//!
//! Each output of a share its app requests, at `127.0.0.1` and the loopback port the store keeps for it, and OpenTelemetry's own variables.

use core::iter;
use std::collections::BTreeMap;

use secrecy::{ExposeSecret as _, SecretString};
use zirbana_catalog::{Base, Category, Member, Property, ports};
use zirbana_document::{App, Source};
use zirbana_types::{Generated, Name};

/// Each output of a share of `category` on an instance of `member` that a host process receives, in the order its category lists them.
///
/// Each is read from the record alone: the loopback port it keeps for each container port of the instance, `ports`, and the share's own secrets
/// by the name it keeps each under, `secrets` (decisions 279, 287, 331, 333, 334, and 360).
///
/// A database gives its runtime role and its database, its `URL` at the server's port and its `POOL_URL` at `PgBouncer`'s, and its `READ_URL` at
/// the server's port with every transaction of its session read-only by `default_transaction_read_only`, each URL naming `sslmode=disable`; a
/// bucket its key at `http://127.0.0.1:<port>` in `us-east-1`; a cache or kept data its user, the prefix `<spelling>:` its rules hold, and a
/// `redis://` URL; and each its `TLS`, `false`, since no loopback connection takes it (decision 628).
/// None where the record lacks a value one of them reads, where the member publishes another count of ports than its category's outputs read,
/// or where no slice makes a share of the category.
#[must_use]
pub fn outputs(category: Category, member: Member, spelling: &str, ports: &BTreeMap<u16, u16>, secrets: &BTreeMap<String, SecretString>) -> Option<Vec<(Property, SecretString)>> {
    /// The address of every part a host process reaches (decision 284).
    const LOOPBACK: &str = "127.0.0.1";
    let published = self::ports(member).iter().map(|port| ports.get(&port.get()).copied()).collect::<Option<Vec<_>>>()?;
    let secret = |name: &str| secrets.get(name).map(|text| text.expose_secret().to_owned());
    let outputs = match category {
        Category::RelationalDatabase => {
            let &[server, pooler] = &published else { return None };
            let password = secret(spelling)?;
            let url = |port: u16, options: &str| format!("postgresql://{spelling}:{password}@{LOOPBACK}:{port}/{spelling}?sslmode=disable{options}");
            let (url, pool_url, read_url) = (url(server, ""), url(pooler, ""), url(server, "&options=-c%20default_transaction_read_only%3Don"));
            vec![
                (Property::Host, LOOPBACK.to_owned()),
                (Property::Port, server.to_string()),
                (Property::User, spelling.to_owned()),
                (Property::Password, password),
                (Property::Database, spelling.to_owned()),
                (Property::Url, url),
                (Property::PoolUrl, pool_url),
                (Property::ReadUrl, read_url),
                (Property::Tls, false.to_string()),
            ]
        }
        Category::ObjectStorage => {
            let &[port] = &published else { return None };
            vec![
                (Property::Endpoint, format!("http://{LOOPBACK}:{port}")),
                (Property::Region, "us-east-1".to_owned()),
                (Property::Bucket, spelling.to_owned()),
                (Property::AccessKeyId, secret(&Generated::AccessKeyId.to_string())?),
                (Property::SecretAccessKey, secret(&Generated::SecretAccessKey.to_string())?),
                (Property::Tls, false.to_string()),
            ]
        }
        Category::Cache | Category::KeyValue => {
            let &[port] = &published else { return None };
            let password = secret(spelling)?;
            let url = format!("redis://{spelling}:{password}@{LOOPBACK}:{port}");
            vec![
                (Property::Host, LOOPBACK.to_owned()),
                (Property::Port, port.to_string()),
                (Property::User, spelling.to_owned()),
                (Property::Password, password),
                (Property::Prefix, format!("{spelling}:")),
                (Property::Url, url),
                (Property::Tls, false.to_string()),
            ]
        }
        Category::Queue | Category::Stream | Category::Identity | Category::Mail | Category::ReverseProxy => return None,
    };
    Some(outputs.into_iter().map(|(property, value)| (property, SecretString::from(value))).collect())
}

/// OpenTelemetry's own variables of a process of `app` that `exec` runs on this computer, `instance` its `service.instance.id` (decision 580).
///
/// Each limit and the protocol are the engine's, its logs go to no exporter of the SDK, and `node` takes its resource detectors and `python` its
/// log correlation. The Collector's endpoint waits on the Collector of `local`.
#[must_use]
pub fn telemetry(backend: &Name, app: &App, instance: &str) -> Vec<(&'static str, String)> {
    let based = match &app.source {
        Source::Base(Base::Node(_)) => Some(("OTEL_NODE_RESOURCE_DETECTORS", "env,host,os,process")),
        Source::Base(Base::Python(_)) => Some(("OTEL_PYTHON_LOG_CORRELATION", "true")),
        Source::Base(Base::Dotnet(_) | Base::Rust(_)) | Source::Files(_) | Source::Image(_) => None,
    };
    let attributes = format!("service.namespace={backend},deployment.environment.name=local,service.instance.id={instance}");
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
