use core::iter;
use core::num::NonZero;
use std::collections::BTreeMap;

use secrecy::{ExposeSecret as _, SecretString};
use zirbana_catalog::{Base, Member, Property, ports};
use zirbana_document::{App, Source};
use zirbana_types::{Category, Generated, Name};

#[must_use]
pub fn outputs(category: Category, member: Member, spelling: &str, ports: &BTreeMap<NonZero<u16>, NonZero<u16>>, secrets: &BTreeMap<Generated, SecretString>) -> Option<Vec<(Property, SecretString)>> {
    const LOOPBACK: &str = "127.0.0.1";
    let published = self::ports(member).iter().map(|port| ports.get(port).map(|loopback| loopback.get())).collect::<Option<Vec<_>>>()?;
    let secret = |word: Generated| secrets.get(&word).map(|text| text.expose_secret().to_owned());
    let outputs = match category {
        Category::RelationalDatabase => {
            let &[server, pooler] = &published else { return None };
            let password = secret(Generated::Password)?;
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
                (Property::AccessKeyId, secret(Generated::AccessKeyId)?),
                (Property::SecretAccessKey, secret(Generated::SecretAccessKey)?),
                (Property::Tls, false.to_string()),
            ]
        }
        Category::Cache | Category::KeyValue => {
            let &[port] = &published else { return None };
            let password = secret(Generated::Password)?;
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
