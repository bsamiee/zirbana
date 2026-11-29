#![feature(adt_const_params, default_field_values)]

// --- [COMPOSITION] ---------------------------------------------------------------------

mod category;
mod host;
mod identity;
mod keep;
mod measure;
mod refusal;
mod registry;
mod role;
mod secret;
mod tagged;

// --- [EXPORTS] -------------------------------------------------------------------------

pub use category::{Category, Form, Served, Slot};
pub use host::{Os, Scope, Supervisor};
pub use identity::{
    ContainerVariable, Domain, ENGINE_ROLE_SUFFIX, EngineRole, Folder, Host, Id, Key, Kind, LOCAL, Name, Owner, PYTHON_KEYWORDS, Part, ProcessReference, Thing, VariableName, ZoneId, engine_role,
    reserved,
};
pub use keep::{Attempts, Command, Http, HttpPath, Keep, Lifetime, LifetimeDiscriminants, Port, Probe, Ready, Renew, Restart, Signal, Start, Stop};
pub use measure::{Days, Duration, Size};
pub use refusal::{By, FILE_NAME_LENGTH, Field, PATH_LENGTH, Refusal, Row, Rule, Subject, grouped, repeated};
pub use registry::{AuthConfig, AuthConfigError, Credential, DOCKER_AUTH_CONFIG, Registry, Unpaired};
pub use role::{Fill, Role, builder};
pub use secret::{Generated, Secret};
pub use tagged::{ExternallyTagged, Strict, Tagged, Text, read};
