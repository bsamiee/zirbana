#![feature(default_field_values, exit_status_error)]

use core::{error::Error, num::NonZero};

use russh::keys::PrivateKey;
use russh::keys::ssh_key::private::{Ed25519Keypair, Ed25519PrivateKey};
use zirbana_ssh::{ClientConfig, host_keys::HostKeys};
use zirbana_ssh_tests::Server;

// --- [MODULES] -------------------------------------------------------------------------

mod authentication;
mod client;
mod forwarding;
mod host;
mod host_keys;
mod pool;

// --- [FIXTURES] ------------------------------------------------------------------------

fn key(seed: u8) -> PrivateKey { Ed25519Keypair::from_seed(&[seed; Ed25519PrivateKey::BYTE_SIZE]).into() }

fn client_config(host: &str, port: NonZero<u16>) -> ClientConfig { ClientConfig { host: host.into(), port, user: "fixture".into(), auth: key(0).into(), trust: HostKeys { accept_new: true, .. }, .. } }

async fn server(host_key: u8) -> Result<Server, Box<dyn Error>> { Server::start(key(host_key), |_| (143, b"the host is short of memory".to_vec())).await }
