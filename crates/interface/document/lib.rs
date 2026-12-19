#![feature(adt_const_params, default_field_values, deref_patterns, iterator_try_collect)]

use itertools::Itertools;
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
mod dns;
mod environment;
mod host;
mod identity;
mod keep;
mod local;
mod machine;
mod measure;
mod members;
mod names;
mod network;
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

pub use app::{App, Image, Need, Process, ROOT_KEY, Setting, Source, Steady, app_secret, folder, given, machine_key, processes, sharing_refusals};
pub use bases::{Base, Crate, Dotnet, Files, Package, SOURCE, SOURCE_DATE_EPOCH};
pub use category::{Category, Part, Served, Slot};
pub use decode::{Document, Schema, decoded};
pub use dns::{AzureDnsZone, CloudflareZone, DomainZone, GoogleDnsZone, Route53Zone, Zone};
pub use environment::{Environment, Instance, Move, On, Override, Place, Route, Scheduling, Serve, Target, Weekday, Window, answered};
pub use host::{Os, SYSTEM, Scope, Supervisor};
pub use identity::{Id, Kind, LOCAL, Owner, ProcessReference, Thing, ZoneId, reserved};
pub use keep::{Attempts, Http, HttpPath, Keep, Lifetime, LifetimeDiscriminants, Port, Probe, Ready, Renew, Restart, Signal, Start, Stop};
pub use local::{Absolute, Bare, Binary, CommandLine, Container, Daemon, Docker, DockerStart, Limits, Local, Logs, Program, UserName, WorkingDirectory};
pub use machine::{Capacity, Machine, Server, Ssh};
pub use measure::{Days, Duration, Size};
pub use members::{
    ClientType, Digests, Interface, MachineForm, Member, MemberOverride, Pin, Property, Routing, Service, ServiceMode, Upload, digest, form, instance, interface, major, ports, postgres, seaweedfs,
    secret, traefik,
};
pub use names::{ContainerVariable, Domain, Folder, Host, Key, Name, PYTHON_KEYWORDS, VariableName};
pub use network::{Network, StaticRoute, Subnet, VirtualNetwork};
pub use refusal::{By, Field, Refusal, Row, Rule, Subject, grouped, repeated};
pub use registry::{DOCKER_AUTH_CONFIG, HUB_KEY, Registry};
pub use request::{Identity, Named, Objects, Queue, QueueRole, Receive, Redirect, Request, Stream, shared};
pub use role::{Fill, Role, builder};
pub use secret::{Generated, Secret};
pub use session::{AttachMethod, FIXTURE, FixtureInstance, FixtureParams, FixtureResult, HoldParams, Label, ReleaseParams, ServeMethod};
pub use slots::{AwsBucket, Bucket, CompatibleBucket};
pub use tagged::{Strict, Tagged, Text, read};
pub use vendors::{Form, HostedForm, aws, azure, backblaze, cloudflare, digitalocean, doppler, google, hosted, hostinger, tailscale};
