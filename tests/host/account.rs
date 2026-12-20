use std::{env, io};

use bollard::auth::DockerCredentials;
use secrecy::{ExposeSecret, SecretString};
use zirbana_document::registry::DOCKER_AUTH_CONFIG;
use zirbana_image::registry::Credential;

const GHCR_PRIVATE: &str = "ghcr.io/bsamiee/zirbana-trial-private:1";
const HUB_PRIVATE: &str = "docker.io/bsamiee/zirbana-trial-private:1";
const GHCR_REFUSED: &str = r#"{"auths":{"ghcr.io":{"auth":"emlyYmFuYS10cmlhbDpyZWZ1c2Vk"}}}"#;

fn variable(name: &str) -> io::Result<String> { env::var(name).map_err(|source| io::Error::other(format!("{name}: {source}"))) }

fn configured() -> io::Result<SecretString> { variable(DOCKER_AUTH_CONFIG).map(SecretString::from) }

fn docker_credentials(credential: &Credential) -> DockerCredentials {
    DockerCredentials { username: Some(credential.user().to_owned()), password: Some(credential.token().expose_secret().to_owned()), ..DockerCredentials::default() }
}

mod manifests;
mod registry;
mod state;
