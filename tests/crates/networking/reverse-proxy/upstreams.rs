use core::assert_matches;
use core::error::Error;
use core::net::SocketAddr;
use std::collections::{BTreeMap, BTreeSet};

use nonempty_collections::NEBTreeSet;
use rstest::rstest;
use serde_json::json;
use zirbana_reverse_proxy::traefik::configuration::{Router, Routes, Service};
use zirbana_reverse_proxy::traefik::{LoadedConfiguration, Route, RouteError};

// --- [FIXTURES] ------------------------------------------------------------------------

fn routes(urls: [String; 2]) -> Result<Routes, serde_path_to_error::Error<serde_json::Error>> {
    let [first, second] = urls.map(|url| json!({ "url": url }));
    serde_path_to_error::deserialize(json!({ "services": { "api": { "loadBalancer": { "servers": [first, second] } }, "files": { "loadBalancer": { "servers": [second] } } } }))
}

// --- [TESTS] ---------------------------------------------------------------------------

// --- [HANDOVER]

#[test]
fn a_failed_public_switch_never_publishes_a_private_backend() -> Result<(), Box<dyn Error>> {
    let [internal, public, next] = ["192.0.2.1:8080".parse::<SocketAddr>()?, "192.0.2.2:8080".parse()?, "192.0.2.3:8080".parse()?];
    let [staff, visitors, replacement] = [internal, public, next].map(NEBTreeSet::new);
    let route = |host, entry_point, backends| Route { host, entry_point, backends, path: None, terminates_tls: false, response_timeout: None, health: None };
    let (shared, restricted, withdrawn) = ("orders.example.com", "admin.example.com", "archive.example.com");
    let previous = Routes::new([route(shared, "private", &staff), route(shared, "public", &visitors), route(restricted, "private", &staff), route(withdrawn, "public", &visitors)])?;
    let proposed = Routes::new([route(shared, "edge", &replacement), route(restricted, "edge", &replacement), route(withdrawn, "private", &replacement)])?;
    let restored = previous.with_additional_entry_points(&proposed, ["public", "edge"]);
    let routed = |host, entry| {
        let router = restored.routers.get(&Router::identifier(entry, host, None))?;
        Some(restored.services.get(&router.service).into_iter().flat_map(Service::upstreams).collect::<Vec<_>>())
    };
    assert_eq!(
        (routed(shared, "edge"), routed(restricted, "edge"), routed(restricted, "private"), routed(withdrawn, "private")),
        (Some(vec![public]), None, Some(vec![internal]), None),
        "only the former public service of {shared} can move between public entry points"
    );
    Ok(())
}

// --- [HEALTH]

#[test]
fn a_passing_probe_does_not_cover_a_new_readiness_path() -> Result<(), Box<dyn Error>> {
    let backend = "http://orders:8080";
    let balance = |path: &str| json!({ "servers": [{ "url": backend }], "healthCheck": { "hostname": "orders.example.com", "path": path } });
    let loaded: LoadedConfiguration = serde_path_to_error::deserialize(json!({
        "services": { "orders@file": { "loadBalancer": balance("/"), "serverStatus": { (backend): "UP" } } }
    }))?;
    let expected = |path| serde_path_to_error::deserialize::<_, Routes>(json!({ "services": { "orders": { "loadBalancer": balance(path) } } }));
    assert_eq!((loaded.healthy(&expected("/")?), loaded.healthy(&expected("/ready")?)), (true, false), "changing the probe of {backend}");
    Ok(())
}

// --- [ADDRESS_CHANGES]

#[rstest]
#[case::address_alone("http", "")]
#[case::query_at_the_root("http", "/?part=2")]
#[case::path_and_query("https", "/upload/chunk%2Ftwo?part=2")]
#[case::http2_without_tls("h2c", "/upload")]
fn every_upstream_moves_to_its_assigned_address_and_keeps_the_rest_of_its_url(#[case] scheme: &str, #[case] target: &str) -> Result<(), Box<dyn Error>> {
    let old: [SocketAddr; 2] = ["192.0.2.12:8080".parse()?, "[2001:db8::51]:443".parse()?];
    let new: [SocketAddr; 2] = ["[2001:db8::67]:8443".parse()?, "127.0.0.1:49202".parse()?];
    let serving = |addresses: [SocketAddr; 2]| routes(addresses.map(|address| format!("{scheme}://{address}{target}")));
    let rebound = serving(old)?.with_upstreams(&old.into_iter().zip(new).collect())?;
    assert_eq!((rebound.upstreams().collect::<BTreeSet<_>>(), rebound), (BTreeSet::from(new), serving(new)?), "{scheme} upstreams at {old:?} with `{target}`");
    Ok(())
}

#[rstest]
#[case::another_port_of_an_assigned_address("http://192.0.2.12:8081")]
#[case::name_in_place_of_an_address("http://orders:8080")]
fn an_upstream_without_an_assigned_address_is_refused(#[case] url: &str) -> Result<(), Box<dyn Error>> {
    let assigned = BTreeMap::from([("192.0.2.12:8080".parse()?, "127.0.0.1:49202".parse()?)]);
    let rebound = routes(["http://192.0.2.12:8080", url].map(str::to_owned))?.with_upstreams(&assigned);
    assert_matches!(rebound, Err(RouteError::Upstream(refused)) if refused == url, "{url} beside an assigned upstream");
    Ok(())
}
