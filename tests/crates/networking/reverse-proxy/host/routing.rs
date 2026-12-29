use core::error::Error;
use core::net::SocketAddr;
use std::collections::BTreeSet;
use std::io;

use zirbana_reverse_proxy::traefik::startup::{EntryPoint, Startup};
use zirbana_reverse_proxy::traefik::{Host, Routes};

use super::fixtures::{DIRECTORY, WITHIN, connect, create_network, get_backend, route_to, start_proxy, start_proxy_with_backends};

// --- [TESTS] ---------------------------------------------------------------------------

#[tokio::test]
async fn requests_match_their_host_and_path_and_cannot_reach_administration() -> Result<(), Box<dyn Error>> {
    let engine = connect()?;
    let (proxy, address, [any, archive, shop, cafe, files, braces]) = start_proxy_with_backends(&engine).await?;
    let routes = [
        ("*.example.com", "/", any),
        ("*.example.com", "/orders/archive", archive),
        ("a.example.com", "/", shop),
        ("a.example.com", "/caf%C3%A9", cafe),
        ("a.example.com", "/files/", files),
        ("a.example.com", "/api{{v1}}", braces),
    ];
    let routes = Routes::new(routes.map(|(host, path, backend)| route_to(host, path, backend)))?;
    proxy.install([("shop", &routes)], WITHIN).await?;
    let requests = [
        ("A.Example.com", "/", Some(shop)),
        ("a.example.com", "/orders/archive", Some(shop)),
        ("b.example.com", "/orders/archive/2026?page=2", Some(archive)),
        ("b.example.com", "/orders/archives", Some(any)),
        ("c.b.example.com", "/", None),
        ("example.com", "/", None),
        ("a.example.com", "/caf%c3%a9/menu", Some(cafe)),
        ("a.example.com", "/files", Some(shop)),
        ("a.example.com", "/files/2026", Some(files)),
        ("a.example.com", "/api{{v1}}/orders", Some(braces)),
    ];
    let reached = requests.iter().map(|&(host, path, _)| Ok((host, path, get_backend(&address, host, path)?))).collect::<io::Result<Vec<_>>>()?;
    assert_eq!(reached, requests, "responses through proxy {address}");
    let listens = |port: u16| proxy.host.exec(&format!("nc -z -w 3 {} {port}", proxy.host.address)).is_ok();
    assert_eq!((listens(80), listens(proxy.administration.port.get())), (true, false), "the network reaches the entry point alone");
    Ok(())
}

#[tokio::test]
async fn a_backend_is_found_by_every_name_its_network_answers_for() -> Result<(), Box<dyn Error>> {
    const ALIAS: &str = "orders.internal.example";
    let (engine, network) = (connect()?, create_network()?);
    let startup = Startup { routes: DIRECTORY, entry_points: &[EntryPoint { name: "web", port: 80, .. }], .. };
    let backend = start_proxy(&engine, &network, &["--network-alias", ALIAS], startup.arguments()).await?;
    let proxy = start_proxy(&engine, &network, &[], startup.arguments()).await?;
    let (name, port, host) = (backend.host.container.id.as_str(), backend.administration.port, &proxy.host.container);
    let (by_container, by_alias) = tokio::join!(host.resolve(name, port), host.resolve(ALIAS, port));
    let address = BTreeSet::from([SocketAddr::new(backend.host.address.parse()?, port.get())]);
    assert_eq!([by_container.ok(), by_alias.ok()], [Some(address.clone()), Some(address)], "{name} and {ALIAS}: a backend nobody finds passes as one without connections");
    Ok(())
}
