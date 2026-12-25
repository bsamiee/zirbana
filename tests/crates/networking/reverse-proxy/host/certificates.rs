use core::assert_matches;
use core::time::Duration;
use std::collections::BTreeSet;

use nonempty_collections::NEBTreeSet;
use zirbana_reverse_proxy::traefik::startup::{EntryPoint, Resolver, Startup};
use zirbana_reverse_proxy::traefik::{Host, Routes};
use zirbana_reverse_proxy::{Listener, Route, RouteError};

use crate::proxy::{ADMINISTRATION, DIRECTORY, Failure, Outcome, WITHIN, beside, network, started};

// --- [FIXTURES] ------------------------------------------------------------------------

const AUTHORITY: &str = "ghcr.io/letsencrypt/pebble@sha256:0c81f05db371f436c97fb894bd6d2ab8fc9c8e2ce40f8bef8a8e15941bcd75ef";
const NAMES: &str = "ghcr.io/letsencrypt/pebble-challtestsrv@sha256:0152c8cb506e2ecba2900ed47d23932e27e3e6575a7d2c8ef93c7719ee3dea4c";
const HOST: &str = "shop.example.test";

// --- [TESTS] ---------------------------------------------------------------------------

#[tokio::test]
async fn a_new_host_gets_its_certificate_once_its_name_leads_here() -> Outcome {
    let network = network()?;
    let (_, names) = beside(&network, &[NAMES, "-defaultIPv4", "", "-defaultIPv6", ""])?;
    let options = ["--network-alias", "pebble", "--volume", "/test/certs", "--env", "PEBBLE_VA_NOSLEEP=1", "--env", "PEBBLE_WFE_NONCEREJECT=0"];
    let (authority, _) = beside(&network, &[&options[..], &[AUTHORITY, "-strict", "-dnsserver", &format!("{names}:8053")]].concat())?;
    let resolver = Resolver { name: "public", email: "team@example.test", directory: Some("https://pebble:14000/dir"), http: "web", https: "tls" };
    let entry_points = [EntryPoint { name: "web", port: 5002, .. }, EntryPoint { name: "tls", port: 443, .. }];
    let startup = Startup { administration: ADMINISTRATION, routes: DIRECTORY, entry_points: &entry_points, ping: None, resolver: Some(resolver) };
    let trusted = "--certificatesResolvers.public.acme.caCertificates=/test/certs/pebble.minica.pem".to_owned();
    let proxy = started(&network, &["--volumes-from", &authority], startup.arguments().chain([trusted])).await?;

    let backends = NEBTreeSet::new("192.0.2.12:8080".parse()?);
    let route = Route { host: HOST, path: None, listener: Listener::Https { entry_point: "tls" }, backends: &backends, response_timeout: None };
    let hosts = BTreeSet::from([HOST.to_owned()]);
    let routes = Routes::new([route])?;
    proxy.install("shop", &routes, WITHIN).await?;
    let refused = proxy.certify("public", &hosts, Duration::from_secs(15)).await;
    assert_matches!(&refused, Err(Failure::Route(RouteError::Uncertified { names: left, reasons })) if *left == hosts && !reasons.is_empty(), "a name that leads nowhere");
    let log = String::from_utf8(proxy.host.log().await?)?;
    assert!(!routes.routers.keys().any(|router| log.contains(router)), "a route alone orders nothing, so it cannot use up the limit on failed orders: {log}");
    proxy.host.exec(&format!("wget -qO - --post-data='{{\"host\":\"{HOST}\",\"addresses\":[\"{}\"]}}' http://{names}:8055/add-a", proxy.host.address), "").await?;
    let issued = proxy.certify("public", &hosts, WITHIN).await?;
    assert_eq!(issued.keys().collect::<BTreeSet<_>>(), hosts.iter().collect());
    assert_eq!(proxy.certify("public", &hosts, Duration::ZERO).await?, issued, "a covered host orders nothing again");
    let files = proxy.host.exec(&format!("ls {DIRECTORY}"), "").await?;
    assert_eq!(files.lines().collect::<BTreeSet<_>>(), BTreeSet::from(["acme.json", "shop.toml"]), "the order leaves no file");
    Ok(())
}
