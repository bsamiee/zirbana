use std::{env, io};

use secrecy::{ExposeSecret, SecretString};
use zirbana_document::registry::{DOCKER_AUTH_CONFIG, Registry};
use zirbana_image::registry::{AuthConfig, Credential};

const GHCR_PRIVATE: &str = "ghcr.io/bsamiee/zirbana-trial-private:1";
const HUB_PRIVATE: &str = "docker.io/bsamiee/zirbana-trial-private:1";
const GHCR_REFUSED: &str = r#"{"auths":{"ghcr.io":{"auth":"emlyYmFuYS10cmlhbDpyZWZ1c2Vk"}}}"#;

fn variable(name: &str) -> io::Result<String> { env::var(name).map_err(|source| io::Error::other(format!("{name}: {source}"))) }

fn configured() -> io::Result<SecretString> { variable(DOCKER_AUTH_CONFIG).map(SecretString::from) }

fn credential(config: &SecretString, registry: &Registry) -> Result<Credential, Box<dyn core::error::Error>> {
    Ok(config.expose_secret().parse::<AuthConfig>()?.auths.remove(registry).ok_or_else(|| io::Error::other(format!("{DOCKER_AUTH_CONFIG} has no entry for {registry}")))?)
}

mod manifests;
mod registry;
mod state;
mod vendors;
