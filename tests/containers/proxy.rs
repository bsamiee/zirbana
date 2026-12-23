use std::collections::BTreeSet;

use serde_json::{Value, json};
use zirbana::names::Name;
use zirbana_deployment::ingress::proxies::{has_buckets, overwritable_buckets};
use zirbana_reverse_proxy::traefik::runtime::LoadedConfiguration;

use super::Failure;

// --- [ROUTERS]

#[test]
fn bucket_exemptions_belong_to_one_listener_and_one_path_segment() -> Result<(), Failure> {
    let storage = Name::try_new("object-storage")?;
    let archive = Name::try_new("archive")?;
    let written = overwritable_buckets([(&storage, "media"), (&archive, "media"), (&storage, "media-exports")])?.render()?;
    let config: Value = toml::from_slice(&written)?;
    let routes = config.pointer("/http/routers").and_then(Value::as_object).ok_or(Failure::Unfronted)?;
    let routing = routes
        .values()
        .map(|route| {
            let listener = route.get("entryPoints").and_then(Value::as_array).and_then(|entries| match entries.as_slice() {
                [entry] => entry.as_str(),
                _ => None,
            });
            (route["rule"].as_str(), route["service"].as_str(), listener, route["priority"].as_u64(), route.get("middlewares").is_some())
        })
        .collect::<BTreeSet<_>>();
    assert_eq!(
        (routes.len(), routing),
        (
            3,
            BTreeSet::from([
                (Some("Path(\"/media-exports\") || PathPrefix(\"/media-exports/\")"), Some("object-storage"), Some("object-storage"), Some(3), false),
                (Some("Path(\"/media\") || PathPrefix(\"/media/\")"), Some("object-storage"), Some("object-storage"), Some(3), false),
                (Some("Path(\"/media\") || PathPrefix(\"/media/\")"), Some("archive"), Some("archive"), Some(3), false),
            ])
        )
    );
    Ok(())
}

#[test]
fn removing_a_bucket_exemption_waits_for_the_file_provider_to_drop_its_route() -> Result<(), Failure> {
    let front = Name::try_new("object-storage")?;
    let media = overwritable_buckets([(&front, "media")])?;
    let empty = overwritable_buckets([])?;
    assert!(empty.render()?.is_empty(), "an absent configuration leaves no router");

    let active = |status, listener, service: &str, middlewares: &[&str]| {
        serde_path_to_error::deserialize::<_, LoadedConfiguration>(json!({
            "routers": {
                "object-storage_bucket_media@file": {
                    "using": [listener],
                    "rule": "Path(\"/media\") || PathPrefix(\"/media/\")",
                    "priority": 3,
                    "service": service,
                    "middlewares": middlewares,
                    "status": status
                }
            }
        }))
    };
    let stale = active("enabled", "object-storage", "object-storage@file", &[])?;
    assert!(has_buckets(&stale, &media));
    assert!(!has_buckets(&stale, &empty));
    assert!(!has_buckets(&active("disabled", "object-storage", "object-storage@file", &[])?, &media));
    assert!(!has_buckets(&active("enabled", "archive", "object-storage@file", &[])?, &media));
    assert!(!has_buckets(&active("enabled", "object-storage", "archive@file", &[])?, &media));
    assert!(!has_buckets(&active("enabled", "object-storage", "object-storage@file", &["object-storage_writes@file"])?, &media));

    let unrelated: LoadedConfiguration = serde_path_to_error::deserialize(json!({
        "routers": {
            "object-storage@file": {"status": "enabled"},
            "object-storage_bucket_media@docker": {"status": "enabled"}
        }
    }))?;
    assert!(has_buckets(&unrelated, &empty));
    assert!(!has_buckets(&unrelated, &media));
    Ok(())
}
