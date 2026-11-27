use core::fmt;
use core::num::{NonZero, ParseIntError};
use std::path::PathBuf;

use itertools::Itertools as _;
use nonempty_collections::NEVec;
use oci_spec::distribution::Reference;
use shlex::QuoteError;
use zirbana_types::{AuthConfigError, Name, Refusal, Registry};

use crate::docker::access::GROUP;

// --- [MODELS] --------------------------------------------------------------------------

#[derive(Debug, PartialEq, Eq)]
pub struct Held {
    pub name: String,
    pub holder: Holder,
}

#[derive(Debug, PartialEq, Eq)]
pub enum Holder {
    Container(Option<String>),
    Network(Option<String>),
    Volume,
}

// --- [ERRORS] --------------------------------------------------------------------------

#[derive(Debug, thiserror::Error)]
pub enum PlanError {
    #[error("{}", _0.iter().format("\n"))]
    Refused(NEVec<Refusal>),
    #[error("home `{}` is {bytes} bytes, past the {longest} bytes Lima's guest sockets under `~/.zirbana/lima` allow", home.display())]
    Home { home: PathBuf, bytes: usize, longest: usize },
    #[error("Lima listed the engine's guest in a form the engine cannot read")]
    Listed(#[from] serde_path_to_error::Error<serde_json::Error>),
    #[error("group `{GROUP}` does not list user `{user}`: `sudo usermod -aG {GROUP} {user}` adds it")]
    Unlisted { user: String },
    #[error("this process already holds group `{GROUP}`, so running it again under `sg {GROUP}` reaches Docker no further")]
    Grouped,
    #[error("`/etc/group` names group `{GROUP}` by an id that is no number")]
    Group(#[from] ParseIntError),
    #[error("a word of the command run again under `sg {GROUP}` holds a NUL byte, which no word of a shell holds")]
    Nul(#[from] QuoteError),
    #[error("`{command}` exited {exit} with no status of its job: {output}")]
    Status { command: String, exit: i32, output: String },
    #[error(fmt = held)]
    Held(NEVec<Held>),
    #[error("the store keeps no loopback port for port {port} of `{container}`")]
    Unported { container: Name, port: NonZero<u16> },
    #[error("the catalog builds no image of `{platform}`")]
    Unbuilt { platform: String },
    #[error("a container's configuration holds a value canonical JSON cannot write, so it has no hash")]
    Hash(#[from] serde_json::Error),
    #[error(
        "{}, where the credentials held to sign each do not decode",
        pulls.iter().format_with(", ", |(reference, host), line| line(&format_args!("image `{reference}` is signed by registry `{host}`")))
    )]
    Unsigned { pulls: NEVec<(Reference, Registry)>, source: AuthConfigError },
    #[error("Docker lists `insecure-registries` without `127.0.0.0/8`, so it pulls no image from the tunnelled registry on its loopback: add `127.0.0.0/8` to that list and reload Docker")]
    Untunnelled,
    #[error("the time an expiring container states is refused: {0}")]
    Time(Refusal),
    #[error("a container's deadline falls past the last instant a timestamp holds")]
    Instant(#[from] jiff::Error),
    #[error("`{}` is no UTF-8, where a supervisor's file holds each path as text", path.display())]
    Path { path: PathBuf },
    #[error(
        "the value `{}` would end its unit's line early or carry it onto the next: it holds a line break, a carriage return, or a NUL, or ends in an \
         unpaired backslash",
        value.escape_debug()
    )]
    Broken { value: String },
}

fn held(names: &NEVec<Held>, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
    let lines = names.iter().format_with("\n", |Held { name, holder }, line| {
        let by = fmt::from_fn(|by| match holder {
            Holder::Container(Some(id)) => write!(by, "the container `{id}`"),
            Holder::Network(Some(id)) => write!(by, "the network `{id}`"),
            Holder::Container(None) => by.write_str("a container Docker gives no id"),
            Holder::Network(None) => by.write_str("a network Docker gives no id"),
            Holder::Volume => by.write_str("a volume"),
        });
        let remedy = match holder {
            Holder::Container(_) | Holder::Network(_) => "remove or rename it",
            Holder::Volume => "remove it",
        };
        line(&format_args!("the name `{name}` is held by {by}, which the engine did not make: {remedy}, and run again"))
    });
    write!(formatter, "{lines}")
}
