use std::{env, io};

fn variable(name: &str) -> io::Result<String> { env::var(name).map_err(|source| io::Error::other(format!("{name}: {source}"))) }

mod credentials;
mod google;
mod manifests;
mod state;
