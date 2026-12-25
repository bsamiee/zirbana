use core::assert_matches;
use core::error::Error;
use core::net::SocketAddr;
use std::collections::{BTreeMap, BTreeSet};

use rstest::rstest;
use serde_json::json;
use zirbana_reverse_proxy::RouteError;
use zirbana_reverse_proxy::traefik::Routes;

// --- [FIXTURES] ------------------------------------------------------------------------

fn routes(urls: [String; 2]) -> Result<Routes, serde_path_to_error::Error<serde_json::Error>> {
    let [first, second] = urls.map(|url| json!({ "url": url }));
    serde_path_to_error::deserialize(json!({ "services": { "api": { "loadBalancer": { "servers": [first, second] } }, "files": { "loadBalancer": { "servers": [second] } } } }))
}

// --- [TESTS] ---------------------------------------------------------------------------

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
