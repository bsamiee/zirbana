#![feature(adt_const_params, default_field_values, deref_patterns, iterator_try_collect)]

use itertools::Itertools as _;
use nonempty_collections::NEVec;
use serde_path_to_error::Error;

// --- [ERRORS] --------------------------------------------------------------------------

#[derive(Debug, thiserror::Error)]
pub enum DocumentError {
    #[error(transparent)]
    Shape(#[from] Error<serde_json::Error>),
    #[error("{}", refusals.iter().format("\n"))]
    Rules { document: Box<Document>, refusals: NEVec<Refusal> },
}

// --- [COMPOSITION] ---------------------------------------------------------------------

mod app;
mod bases;
mod category;
mod decode;
mod environment;
mod host;
mod identity;
mod keep;
mod local;
mod measure;
mod members;
mod names;
mod refusal;
mod registry;
mod request;
mod role;
mod secret;
mod session;
mod slots;
mod tagged;
mod vendors;

// --- [EXPORTS] -------------------------------------------------------------------------

pub use app::{App, Image, Need, Process, ROOT_KEY, Setting, Source, Steady, folder, given, machine_key, processes};
pub use bases::{Base, Crate, Dotnet, Files, Package, SOURCE, SOURCE_DATE_EPOCH};
pub use category::{Category, Form, Part, Served, Slot};
pub use decode::{Document, Schema, decoded};
pub use environment::{Environment, Instance, Machine, Move, On, Place, Route, Scheduling, Serve, Set, Ssh, Target, Weekday, Window, answered};
pub use host::{Os, SYSTEM, Scope, Supervisor};
pub use identity::{Id, Kind, LOCAL, Owner, ProcessReference, Thing, ZoneId, reserved};
pub use keep::{Attempts, Command, Http, HttpPath, Keep, Lifetime, LifetimeDiscriminants, Port, Probe, Ready, Renew, Restart, Signal, Start, Stop};
pub use local::{Absolute, Bare, Binary, CommandLine, Container, Daemon, Docker, DockerStart, Limits, Local, Logs, Program, UserName, WorkingDirectory};
pub use measure::{Days, Duration, Size};
pub use members::{
    ClientType, Digests, ImageBuild, Interface, MachineForm, Member, MemberOverride, Pin, Property, Routing, Service, ServiceMode, Upload, digest, form, instance, interface, major, pin, ports,
    postgres, rustfs, seaweedfs, secret, traefik, valkey, zitadel,
};
pub use names::{ContainerVariable, Domain, Folder, Host, Key, Name, PYTHON_KEYWORDS, VariableName};
pub use refusal::{By, FILE_NAME_LENGTH, Field, PATH_LENGTH, Refusal, Row, Rule, Subject, grouped, repeated};
pub use registry::{DOCKER_AUTH_CONFIG, HUB_KEY, Registry};
pub use request::{BucketOption, Identity, Named, Objects, Queue, Receive, Redirect, Request, Stream, holds, shared};
pub use role::{Fill, Role, builder};
pub use secret::{Generated, Secret};
pub use session::{AttachMethod, FIXTURE, FixtureInstance, FixtureParams, FixtureResult, HoldParams, Label, ReleaseParams, ServeMethod};
pub use slots::{Bucket, Capacity, Network, Zone};
pub use tagged::{ExternallyTagged, Strict, Tagged, Text, read};
pub use vendors::{backblaze, cloudflare, credential, digitalocean, doppler, serves, tailscale};
