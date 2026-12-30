#![feature(default_field_values, exit_status_error)]

use core::num::NonZero;

use russh::keys::PrivateKey;
use russh::keys::ssh_key::private::{Ed25519Keypair, Ed25519PrivateKey};
use zirbana_ssh::{ClientConfig, host_keys::HostKeys};

// --- [MODULES] -------------------------------------------------------------------------

mod agent;
mod authorized_keys;
mod client;
mod forwarding;
mod gateway;
mod host;
mod host_keys;
mod known_hosts;
mod pool;

// --- [FIXTURES] ------------------------------------------------------------------------

fn key(seed: u8) -> PrivateKey { Ed25519Keypair::from_seed(&[seed; Ed25519PrivateKey::BYTE_SIZE]).into() }

fn client_config(host: &str, port: NonZero<u16>) -> ClientConfig {
    ClientConfig { host: host.into(), port, user: "fixture".into(), auth: key(0).into(), trust: HostKeys::default().or_first_use(), .. }
}
