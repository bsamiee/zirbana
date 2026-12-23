use core::assert_matches;
use std::collections::BTreeMap;

use serde_json::{Value, json};
use zirbana_reverse_proxy::RouteError;
use zirbana_reverse_proxy::traefik::Routes;

// --- [TESTS] ---------------------------------------------------------------------------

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
        Routes::read(configuration)?.with_upstreams(&BTreeMap::from([(original[0], assigned[0])])),
        Err(RouteError::UnknownUpstream(address)) if address == original[1]
    );
    let rebound = routes.with_upstreams(&original.into_iter().zip(assigned).collect::<BTreeMap<_, _>>())?;
    let config: Value = toml::from_slice(&rebound.render()?)?;
    assert_eq!(config.pointer("/http/services/pipeline/loadBalancer/servers"), Some(&json!([{"url":"https://[2001:db8::67]:8443/upload/chunk%2Ftwo?part=2"}, {"url":"http://127.0.0.1:49202"}])));
    assert_eq!(rebound.upstreams().collect::<Vec<_>>(), assigned);
    Ok(())
}
