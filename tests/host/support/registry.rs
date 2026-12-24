use core::time::Duration;
use std::io;

use oci_spec::distribution::Reference;
use tokio::time::{sleep, timeout};
use zirbana_docker_tests::{docker, named};
use zirbana_registry::{AuthConfig, Client};

use super::unique;

const IMAGE: &str = "public.ecr.aws/docker/library/registry:3@sha256:b16f50434f3fc0f545c4b340b166b0d80f229c027859729bff1407396d006586";

pub(crate) async fn started() -> Result<Reference, Box<dyn core::error::Error>> {
    let name = named("host-registry")?;
    docker(&["run", "--detach", "--name", &name, "--publish", "127.0.0.1::5000", IMAGE], "")?;
    let (host, repository) = (docker(&["port", &name, "5000/tcp"], "")?, unique("apps"));
    let absent = Reference::with_tag(host.clone(), repository.clone(), "absent".to_owned());
    let client = Client::new(AuthConfig::default());
    let answering = async {
        while let Err(error) = client.find(&absent).await {
            if !error.is_transient() {
                return Err(io::Error::other(error));
            }
            sleep(Duration::from_millis(50)).await;
        }
        Ok(())
    };
    timeout(Duration::from_secs(20), answering).await??;
    Ok(Reference::with_tag(host, repository, String::new()))
}
