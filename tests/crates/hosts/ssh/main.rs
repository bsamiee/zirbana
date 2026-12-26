#![feature(default_field_values, exit_status_error)]

use core::num::NonZero;
use std::sync::Arc;

use russh::keys::PrivateKey;
use russh::keys::ssh_key::private::{Ed25519Keypair, Ed25519PrivateKey};
use zirbana_ssh::{ClientConfig, authentication::Auth, host_keys::HostKeyPolicy};

// --- [MODULES] -------------------------------------------------------------------------

mod client;
mod host_keys;
mod known_hosts;

// --- [FIXTURES] ------------------------------------------------------------------------

fn key(seed: u8) -> PrivateKey { Ed25519Keypair::from_seed(&[seed; Ed25519PrivateKey::BYTE_SIZE]).into() }

fn client_config(host: &str, port: NonZero<u16>, host_keys: HostKeyPolicy) -> ClientConfig { ClientConfig::new(host.into(), port, "fixture".into(), Auth::Key(Arc::new(key(0))), host_keys) }
