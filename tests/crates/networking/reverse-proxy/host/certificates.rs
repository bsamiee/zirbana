use core::{assert_matches, error::Error, net::SocketAddr, time::Duration};
use std::{collections::BTreeSet, sync::Arc};

use tokio::time::{sleep, timeout};
use zirbana_docker_tests::image;
use zirbana_faults::{Fault, Line};
use zirbana_reverse_proxy::traefik::startup::{EntryPoint, Resolver, Startup};
use zirbana_reverse_proxy::traefik::{Host, Route, RouteError, Routes};

use super::fixtures::{DIRECTORY, WITHIN, connect, create_network, interrupted, start_container, start_proxy};

// --- [FIXTURES] ------------------------------------------------------------------------

const HOST: &str = "shop.example.test";
const NEXT: &str = "blog.example.test";

// --- [TESTS] ---------------------------------------------------------------------------

#[tokio::test]
async fn a_new_host_gets_its_certificate_once_its_name_leads_to_any_entry_point() -> Result<(), Box<dyn Error>> {
    let (engine, network) = (connect()?, create_network()?);
    let (_, names) = start_container(&network, &[image("pebble_challtestsrv")?.as_str(), "-defaultIPv4", "", "-defaultIPv6", ""])?;
    let options = ["--network-alias", "pebble", "--volume", "/test/certs", "--env", "PEBBLE_VA_NOSLEEP=1", "--env", "PEBBLE_WFE_NONCEREJECT=0"];
    let (authority, _) = start_container(&network, &[&options[..], &[image("pebble")?.as_str(), "-strict", "-dnsserver", &format!("{names}:8053")]].concat())?;
    let resolver = Resolver { name: "public", email: "team@example.test", directory: Some("https://pebble:14000/dir"), http: "web", https: "tls" };
    let secure = EntryPoint { name: "tls", port: 443, terminates_tls: true, .. };
    let entry_points = [EntryPoint { name: "web", port: 80, .. }, EntryPoint { name: "tunnel", port: 5002, .. }, secure];
    let startup = Startup { routes: DIRECTORY, entry_points: &entry_points, resolver: Some(resolver), .. };
    let trusted = "--certificatesResolvers.public.acme.caCertificates=/test/certs/pebble.minica.pem".to_owned();
    let proxy = start_proxy(&engine, &network, &["--volumes-from", &authority], startup.arguments().chain([trusted])).await?;

    let route = Route { entry_point: secure, host: Some(HOST), backends: vec!["192.0.2.12:8080".parse::<SocketAddr>()?.into()], .. };
    let (hosts, router) = (BTreeSet::from([HOST.to_owned()]), route.name());
    proxy.install([("shop", &Routes::new([route])?)], WITHIN).await?;
    let files = || Ok::<_, Box<dyn Error>>(proxy.host.exec(&format!("ls {DIRECTORY}"))?.lines().map(str::to_owned).collect::<BTreeSet<_>>());
    let without_orders = files()?;
    let interrupted_order = timeout(Duration::from_secs(5), proxy.certify("public", &hosts, WITHIN)).await;
    assert!(interrupted_order.is_err(), "a name that leads nowhere gets no certificate in the meantime: {interrupted_order:?}");
    assert_ne!(files()?, without_orders, "an order waits in a file of its own");
    proxy.cancel_order(&hosts).await?;
    assert_eq!(files()?, without_orders, "a cancelled order leaves no file");
    let refused = proxy.certify("public", &hosts, Duration::from_secs(15)).await;
    assert_matches!(&refused, Err(RouteError::Uncertified { names: left, reasons }) if *left == hosts && !reasons.is_empty(), "a name that leads nowhere");
    let log = String::from_utf8(proxy.host.log().await?)?;
    assert!(!log.contains(&router), "a route alone orders nothing, so it cannot use up the limit on failed orders: {log}");
    for host in [HOST, NEXT] {
        proxy.host.exec(&format!("wget -qO - --post-data='{{\"host\":\"{host}\",\"addresses\":[\"{}\"]}}' http://{names}:8055/add-a", proxy.host.address))?;
    }
    let issued = proxy.certify("public", &hosts, WITHIN).await?;
    assert_eq!(issued.keys().collect::<BTreeSet<_>>(), hosts.iter().collect());
    assert_eq!(proxy.certify("public", &hosts, Duration::ZERO).await?, issued, "a covered host orders nothing again");
    let (next, line) = (BTreeSet::from([NEXT.to_owned()]), Arc::new(Line::new(Fault::KilledAfter, 1)));
    assert_matches!(line.until_killed(interrupted(&proxy, &line).certify("public", &next, WITHIN)).await, None, "killed once the order is written");
    let covered = async {
        while proxy.certificates(&next).await?.is_none() {
            sleep(Duration::from_millis(250)).await;
        }
        proxy.certify("public", &next, Duration::ZERO).await
    };
    timeout(WITHIN, covered).await??;
    assert_eq!(files()?, BTreeSet::from(["acme.json", "shop.yml"].map(str::to_owned)), "no order leaves a file, whether it ended or was killed");
    Ok(())
}
