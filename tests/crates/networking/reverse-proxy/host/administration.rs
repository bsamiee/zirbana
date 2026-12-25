use zirbana_docker_tests::docker;
use zirbana_reverse_proxy::traefik::Proxy;

use crate::proxy::{ADMINISTRATION, Container, DIRECTORY, Outcome};
use crate::switch::{WITHIN, routes};

// --- [TESTS] ---------------------------------------------------------------------------

#[tokio::test]
async fn administration_answers_inside_the_proxy_and_no_container_beside_it() -> Outcome {
    let host = Container::start()?;
    let proxy = Proxy { host: host.clone(), administration: ADMINISTRATION, directory: DIRECTORY.to_owned() };
    let backend = "192.0.2.12:8080".parse()?;
    let wanted = routes([(None, backend), (Some("/api{v1}"), backend), (Some("/files/"), backend)])?;
    proxy.install("orders", &wanted, |_, _| true, WITHIN).await?;
    let answers_neighbor = |port: &str| docker(&["run", "--rm", "--network", &host.name, "--entrypoint", "nc", &host.image, "-z", "-w", "3", &host.name, port], "").is_ok();
    assert_eq!((answers_neighbor("80"), answers_neighbor(&ADMINISTRATION.port.to_string())), (true, false), "the entry point serves the network and administration refuses it");
    Ok(())
}
