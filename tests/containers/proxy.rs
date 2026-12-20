use core::assert_matches;
use std::collections::{BTreeMap, BTreeSet};

use serde_json::{Value, json};
use zirbana_document::names::Name;
use zirbana_shares::error::ShareFailure;
use zirbana_shares::traefik::{Observed, Routes};

use super::Failure;

// --- [ROUTERS]

#[test]
fn bucket_exemptions_belong_to_one_listener_and_one_path_segment() -> Result<(), Failure> {
    let storage = Name::try_new("object-storage")?;
    let archive = Name::try_new("archive")?;
    let written = Routes::buckets([(&storage, "media"), (&archive, "media"), (&storage, "media-exports")])?.changed(None)?.ok_or(Failure::Unfronted)?;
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
                (Some("Path(`/media-exports`) || PathPrefix(`/media-exports/`)"), Some("object-storage"), Some("object-storage"), Some(3), false),
                (Some("Path(`/media`) || PathPrefix(`/media/`)"), Some("object-storage"), Some("object-storage"), Some(3), false),
                (Some("Path(`/media`) || PathPrefix(`/media/`)"), Some("archive"), Some("archive"), Some(3), false),
            ])
        )
    );
    Ok(())
}

#[test]
fn removing_a_bucket_exemption_waits_for_the_file_provider_to_drop_its_route() -> Result<(), Failure> {
    let front = Name::try_new("object-storage")?;
    let media = Routes::buckets([(&front, "media")])?;
    let written = media.changed(None)?.ok_or(Failure::Unfronted)?;
    let empty = Routes::buckets([])?;
    assert_eq!((media.changed(Some(&written))?, empty.changed(Some(&written))?, empty.changed(Some(&[]))?), (None, Some(Vec::new()), None));

    let active = |status, listener, service: &str, middlewares: &[&str]| {
        serde_path_to_error::deserialize::<_, Observed>(json!({
            "routers": {
                "object-storage_bucket_media@file": {
                    "using": [listener],
                    "rule": "Path(`/media`) || PathPrefix(`/media/`)",
                    "priority": 3,
                    "service": service,
                    "middlewares": middlewares,
                    "status": status
                }
            }
        }))
    };
    let stale = active("enabled", "object-storage", "object-storage@file", &[])?;
    assert!(media.buckets_loaded(&stale));
    assert!(!empty.buckets_loaded(&stale));
    assert!(!media.buckets_loaded(&active("disabled", "object-storage", "object-storage@file", &[])?));
    assert!(!media.buckets_loaded(&active("enabled", "archive", "object-storage@file", &[])?));
    assert!(!media.buckets_loaded(&active("enabled", "object-storage", "archive@file", &[])?));
    assert!(!media.buckets_loaded(&active("enabled", "object-storage", "object-storage@file", &["object-storage_writes@file"])?));

    let unrelated: Observed = serde_path_to_error::deserialize(json!({
        "routers": {
            "object-storage@file": {"status": "enabled"},
            "object-storage_bucket_media@docker": {"status": "enabled"}
        }
    }))?;
    assert!(empty.buckets_loaded(&unrelated));
    assert!(!media.buckets_loaded(&unrelated));
    Ok(())
}

#[test]
fn rebinding_an_https_ipv6_upstream_preserves_its_request_target() -> Result<(), Box<dyn core::error::Error>> {
    let configuration = br#"
[http.routers]
[[http.services.pipeline.loadBalancer.servers]]
url = "https://[2001:db8::51]/upload/chunk%2Ftwo?part=2"
[[http.services.pipeline.loadBalancer.servers]]
url = "http://192.0.2.12:8080"
"#;
    let original = ["[2001:db8::51]:443".parse()?, "192.0.2.12:8080".parse()?];
    let assigned = ["[2001:db8::67]:8443".parse()?, "127.0.0.1:49202".parse()?];
    let routes = Routes::read(configuration)?;
    assert_eq!(routes.upstreams().collect::<Vec<_>>(), original);
    assert_matches!(
        Routes::read(configuration)?.rebound(&BTreeMap::from([(original[0], assigned[0])])),
        Err(ShareFailure::RouteUnbound(address)) if address == original[1]
    );
    let rebound = routes.rebound(&original.into_iter().zip(assigned).collect::<BTreeMap<_, _>>())?;
    let config: Value = toml::from_slice(&rebound.configuration()?)?;
    assert_eq!(config.pointer("/http/services/pipeline/loadBalancer/servers"), Some(&json!([{"url":"https://[2001:db8::67]:8443/upload/chunk%2Ftwo?part=2"}, {"url":"http://127.0.0.1:49202"}])));
    assert_eq!(rebound.upstreams().collect::<Vec<_>>(), assigned);
    Ok(())
}
