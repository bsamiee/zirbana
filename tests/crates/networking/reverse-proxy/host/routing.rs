use core::error::Error;
use std::io;

use crate::fixtures::{ADMINISTRATION, WITHIN, get_backend, routes_to, start_proxy_with_backends};

// --- [TESTS] ---------------------------------------------------------------------------

#[tokio::test]
async fn requests_match_their_host_and_path_and_cannot_reach_administration() -> Result<(), Box<dyn Error>> {
    let (proxy, address, [any, archive, shop, cafe, files, braces]) = start_proxy_with_backends().await?;
    let stated = [
        ("*.example.com", "/", any),
        ("*.example.com", "/orders/archive", archive),
        ("a.example.com", "/", shop),
        ("a.example.com", "/caf%C3%A9", cafe),
        ("a.example.com", "/files/", files),
        ("a.example.com", "/api{{v1}}", braces),
    ];
    proxy.install("shop", &routes_to(stated)?, WITHIN).await?;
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
    let listens = async |port: u16| proxy.host.exec(&format!("nc -z -w 3 {} {port}", proxy.host.address), "").await.is_ok();
    assert_eq!((listens(80).await, listens(ADMINISTRATION.port.get()).await), (true, false), "the network reaches the entry point alone");
    Ok(())
}
