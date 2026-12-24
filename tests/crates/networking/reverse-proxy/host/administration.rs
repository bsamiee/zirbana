use core::iter;
use core::num::NonZero;
use core::time::Duration;
use std::collections::BTreeMap;
use std::io;
use std::thread::sleep;

use nonempty_collections::NEBTreeSet;
use zirbana_docker_tests::{docker, named};
use zirbana_reverse_proxy::traefik::runtime::LoadedConfiguration;
use zirbana_reverse_proxy::traefik::{Administration, Routes};
use zirbana_reverse_proxy::{Listener, Route};

// --- [FIXTURES] ------------------------------------------------------------------------

type Outcome<T> = Result<T, Box<dyn core::error::Error>>;

const ADMINISTRATION: Administration = Administration { port: NonZero::new(8080).unwrap() };
const ENTRY_POINT: &str = "web";
const PAUSE: Duration = Duration::from_millis(100);
const ATTEMPTS: usize = 100;

struct Proxy {
    name: String,
    image: String,
}

impl Proxy {
    fn start(routes: &[u8]) -> Outcome<Self> {
        let mut images: BTreeMap<String, String> = toml::from_str(include_str!("../../../../../crates/infrastructure/placement/images.toml"))?;
        let image = images.remove("traefik").ok_or("the catalog names no Traefik image")?;
        let proxy = Self { name: named("zirbana-reverse-proxy")?, image };
        docker(&["network", "create", &proxy.name], "")?;
        let write = format!(
            "mkdir /routes && printf %s \"$ROUTES\" > /routes/routes.toml && exec traefik {} --entryPoints.{ENTRY_POINT}.address=:80 --providers.file.directory=/routes",
            ADMINISTRATION.arguments().join(" ")
        );
        let routes = format!("ROUTES={}", str::from_utf8(routes)?);
        docker(&["run", "--detach", "--name", &proxy.name, "--network", &proxy.name, "--env", &routes, "--entrypoint", "sh", &proxy.image, "-c", &write], "")?;
        Ok(proxy)
    }

    fn administration(&self) -> io::Result<String> { docker(&["exec", &self.name, "wget", "-qO", "-", &ADMINISTRATION.configuration_url()], "") }

    fn answers_neighbor(&self, port: u16) -> bool { docker(&["run", "--rm", "--network", &self.name, "--entrypoint", "nc", &self.image, "-z", "-w", "3", &self.name, &port.to_string()], "").is_ok() }
}

// --- [TESTS] ---------------------------------------------------------------------------

#[test]
fn administration_answers_inside_the_proxy_and_no_container_beside_it() -> Outcome<()> {
    let backends = NEBTreeSet::new("192.0.2.12:8080".parse()?);
    let route = |path, response_timeout| Route { host: "orders.example.com", path, listener: Listener::Http { entry_point: ENTRY_POINT }, backends: &backends, response_timeout };
    let routes = Routes::new([route(None, None), route(Some("/api{v1}"), Some(Duration::from_secs(5))), route(Some("/files/"), Some(Duration::from_secs(5)))])?;
    let proxy = Proxy::start(&routes.render()?)?;
    let is_loaded = || {
        let answer = proxy.administration()?;
        let loaded: LoadedConfiguration = serde_path_to_error::deserialize(&mut serde_json::Deserializer::from_str(&answer))?;
        Outcome::Ok(routes.are_loaded(&loaded))
    };
    let mut attempts = iter::repeat_with(|| is_loaded().unwrap_or_default())
        .inspect(|loaded| {
            if !loaded {
                sleep(PAUSE)
            }
        })
        .take(ATTEMPTS);
    assert!(attempts.any(|loaded| loaded), "Traefik loads the routes");
    assert!(proxy.answers_neighbor(80), "the entry point serves the network");
    assert!(!proxy.answers_neighbor(ADMINISTRATION.port.get()), "administration refuses the network");
    Ok(())
}
