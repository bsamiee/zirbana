use core::{error::Error, net::SocketAddr};
use std::collections::BTreeMap;

use ipnet::IpNet;
use rstest::rstest;
use zirbana_docker_tests::image;
use zirbana_reverse_proxy::traefik::startup::{EntryPoint, Startup};
use zirbana_reverse_proxy::traefik::{Backend, Http, Revision, Route, Routes};

use super::fixtures::{DIRECTORY, WITHIN, connect, create_network, exchange, start_container, start_proxy};

// --- [VALUES] --------------------------------------------------------------------------

const VISITOR: &str = "203.0.113.9";
const ECHO: &str = r#"read -r _; printf "HTTP/1.1 200 OK\r\nconnection: close\r\n\r\n"; while read -r line && [ ${#line} -gt 1 ]; do printf "%s\n" "$line"; done"#;

// --- [TESTS] ---------------------------------------------------------------------------

#[rstest]
#[case::declared("127.0.0.1", true)]
#[case::anybody_else("$(hostname -i)", false)]
#[tokio::test]
async fn a_backend_believes_the_visitor_that_a_declared_proxy_names_and_nobody_else(#[case] peer: &str, #[case] is_trusted: bool) -> Result<(), Box<dyn Error>> {
    let (engine, network) = (connect()?, create_network()?);
    let (_, address) = start_container(&network, &["--env", &format!("ECHO={ECHO}"), "--entrypoint", "sh", &image("traefik")?, "-c", r#"exec nc -lk -p 8080 -e sh -c "$ECHO""#])?;
    let ranges = ["127.0.0.0/8".parse::<IpNet>()?];
    let web = EntryPoint { name: "web", port: 80, forwarded_headers: &ranges, removed_headers: &["CF-Connecting-IP", "Forwarded"], .. };
    let balanced = EntryPoint { name: "balanced", port: 81, proxy_protocol: &ranges, .. };
    let tunnel = EntryPoint { name: "tunnel", port: 82, forwarded_headers: &ranges, appends_peer: false, requires_proxy: true, .. };
    let startup = Startup { directory: DIRECTORY, entry_points: &[web, balanced, tunnel], .. };
    let proxy = start_proxy(&engine, &network, &[], startup.arguments()).await?;
    let backend = format!("{address}:8080").parse::<SocketAddr>()?;
    let revisions = BTreeMap::from([("v1".to_owned(), Revision { backends: [Backend { endpoint: backend.into(), .. }].into(), .. })]);
    let routes = Routes::new([web, balanced, tunnel].map(|entry_point| Route { entry_point: entry_point.into(), http: Some(Http { .. }), revisions: revisions.clone() }))?;
    proxy.install([("shop", &routes)], WITHIN).await?;

    let received = |port: u16, sent: &str| -> Result<BTreeMap<String, String>, Box<dyn Error>> {
        let headers = proxy.host.exec(&exchange(peer, port, sent))?.lines().filter_map(|line| line.split_once(':')).map(|(name, value)| (name.to_ascii_lowercase(), value.trim().to_owned())).collect();
        Ok(headers)
    };
    let named = ["X-Forwarded-For", "X-Real-Ip", "X-Forwarded-Host", "X.Forwarded.For", "CF-Connecting-IP"].map(|header| format!(r"{header}: {VISITOR}\r\n")).concat();
    let forged = format!(r"GET / HTTP/1.0\r\nHost: shop\r\nX-Forwarded-Proto: https\r\nForwarded: for={VISITOR}\r\n{named}\r\n");
    let headers = received(80, &forged)?;
    let believed = (headers.get("x-forwarded-for").is_some_and(|visitor| visitor.starts_with(VISITOR)), headers.get("x-forwarded-proto").map(String::as_str));
    assert_eq!(believed, (is_trusted, Some(if is_trusted { "https" } else { "http" })), "{headers:?} through {peer}");
    let passed = ["x-real-ip", "x-forwarded-host", "x.forwarded.for", "forwarded", "cf-connecting-ip"].map(|name| headers.get(name));
    assert_eq!(passed, [None; 5], "a balancer passes on what the visitor wrote there");

    let through = received(82, &forged)?;
    assert_eq!(through.get("x-forwarded-for").map(String::as_str), is_trusted.then_some(VISITOR), "{through:?} through {peer} at a port that answers its proxy alone");

    let introduced = received(81, &format!(r"PROXY TCP4 {VISITOR} 192.0.2.1 40000 81\r\nGET / HTTP/1.0\r\nHost: shop\r\n\r\n"))?;
    let visitor = introduced.get("x-forwarded-for").ok_or("Traefik names no visitor")?;
    assert_eq!(visitor == VISITOR, is_trusted, "{visitor} over the PROXY protocol through {peer}");
    Ok(())
}
