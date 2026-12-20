use core::num::NonZero;
use std::collections::{BTreeMap, BTreeSet};
use std::path::PathBuf;

use ipnet::IpNet;
use itertools::Itertools;
use nonempty_collections::{NEBTreeSet, NEVec};
use url::ParseError;

use crate::identity::reserved;
use crate::names::{DOMAIN_LENGTH, LABEL_LENGTH};
use crate::registry::HUB_KEY;
use crate::category::Served;
use crate::definition::Document;
use crate::host::Supervisor;
use crate::identity::{Id, Kind, Owner, ProcessReference, Thing, ZoneId};
use crate::machine::assets::AssetKey;
use crate::names::{Domain, Key, Name};
use crate::process::HttpPath;
use crate::provider::Form;
use crate::registry::Registry;
use crate::secret::Secret;

// --- [CONSTANTS] -----------------------------------------------------------------------

pub(crate) const FILE_NAME_LENGTH: usize = 255;
pub(crate) const PATH_LENGTH: usize = 1023;

// --- [MODELS] --------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq, derive_more::Display)]
pub enum Rule {
    #[display("a name: a lowercase letter, then lowercase letters, digits, and inner hyphens, never two in a row, {LABEL_LENGTH} characters at most")]
    Name,
    #[display("the schema of this engine, `{}`", crate::definition::Schema::VERSION)]
    Schema,
    #[display("an identity written `{_0}:` and a name{}", reserved(*_0).into_iter().format_with("", |word, write| write(&format_args!(" other than `{word}`"))))]
    Identity(Kind),
    #[display("a unit of stored state: `account`, `machine/<machine>`, `environment/<name>`, or `app/<app>`")]
    Unit,
    #[display("a process hostname: its app's name, a dot, and its process name")]
    ProcessHostname,
    #[display("where an HTTP probe asks: a path from `/`, with an optional `:<port>` before it")]
    Http,
    #[display("where a resolved HTTP probe asks: `:<port>`, then a path from `/`")]
    HttpPort,
    #[display("a path: `/`, then no whitespace and no control character")]
    Path,
    #[display("a size above zero: a count of bytes, or a number and an SI or IEC unit")]
    Size,
    #[display("a span of time above zero in whole microseconds, with no month or year")]
    Duration,
    #[display("a span of whole days above zero, with no month or year")]
    Days,
    #[display(
        "a key: an ASCII letter, then ASCII letters and digits, and no name an app file of any language reserves: `toJSON`, a keyword of Python or \
         Rust, `str`, `field`, or a member or record of C#'s `Resources`"
    )]
    Key,
    #[display("an image by digest: a name, then `@sha256:` and 64 lowercase hexadecimal digits")]
    Reference,
    #[display(
        "an image reference: an optional registry host, then a repository of lowercase components joined by `/`, then an optional `:<tag>` and an \
         optional `@<algorithm>:<digest>`"
    )]
    Image,
    #[display("a registry host: a domain, `localhost`, or an address, with an optional `:<port>`, keyed `{HUB_KEY}` for Docker Hub")]
    Registry,
    #[display("a zone: `zone:` and {}", Rule::Domain)]
    Zone,
    #[display(
        "a domain: labels joined by `.`, each a lowercase letter or digit, then lowercase letters, digits, and inner hyphens, {LABEL_LENGTH} \
         characters at most, {DOMAIN_LENGTH} in all"
    )]
    Domain,
    #[display("a host: an IP address, or labels as a domain holds them")]
    Host,
    #[display(
        "a program: a name with no `/` that starts with none of `-`, `@`, `:`, `|`, `+`, and `!` and is none of `.`, `..`, and `;`, or a path from \
         `/` that ends in none of `/`, `/.`, and `/..`, holding no control character, quote, `\\`, `*`, `?`, or `[`, no name past {FILE_NAME_LENGTH} \
         bytes, and {PATH_LENGTH} bytes at most"
    )]
    Program,
    #[display(
        "a folder to run in: a path from `/` with no `..` name and no NUL character, ending in no whitespace, no name past {FILE_NAME_LENGTH} bytes, \
         and {PATH_LENGTH} bytes at most"
    )]
    WorkingDirectory,
    #[display("a variable name: an ASCII letter or `_`, then ASCII letters, digits, and `_`")]
    VariableName,
    #[display(
        "a user name: not empty, with no control character, `:`, or `/`, no space at either end, neither `.` nor `..`, and neither digits alone nor \
         `-` and digits"
    )]
    UserName,
    #[display("text with no NUL character")]
    Text,
    #[display("a container's variable name: not empty, with no `=` and no NUL character")]
    ContainerVariable,
    #[display("a folder inside its app's folder: a relative path of UTF-8 text with no `..` component and no NUL character")]
    Folder,
    #[display("a native redirect: an absolute URI, whose `http` form names `localhost` or a loopback address")]
    Redirect,
    #[display("an absolute URI ({_0})")]
    Uri(ParseError),
    #[display("an HTTP or HTTPS OpenTelemetry endpoint with a host")]
    Collector,
    #[display("a queue with a `name`, a `retention`, a private `database`, or a named sender's `from`. A named queue's receiver chooses its database")]
    Queue,
    #[display("a window: at least one weekday from `mon` to `sun`, and whole UTC hours `start` and `end` from 0 to 23 that differ, `end` excluded")]
    Window,
}

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, derive_more::Display)]
pub enum Row {
    #[display(
        "the route to `{}{}{}`",
        subdomain.iter().format_with("", |subdomain, write| write(&format_args!("{subdomain}."))),
        zone.domain,
        path.iter().format_with("", |path, write| write(&format_args!("{}", path.as_ref())))
    )]
    Route { zone: ZoneId, subdomain: Option<Domain>, path: Option<HttpPath> },
    #[display("the place row of {thing}")]
    Place { thing: Thing },
    #[display("the override of `{app}`")]
    Override { app: Id<{ Kind::App }> },
}

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, derive_more::Display)]
pub enum Subject {
    #[display("{_0}")]
    MachineAsset(AssetKey),
    #[display("network `{_0}`")]
    Network(Name),
    #[display("peering between `{network}` and `{peer}`")]
    Peering { network: Name, peer: Name },
    #[display("prefix `{_0}`")]
    Prefix(IpNet),
    #[display("the backend")]
    Backend,
    #[display("`local`")]
    Local,
    #[display("`{kind}:{name}`")]
    Thing { kind: Kind, name: Name },
    #[display("`{_0}`")]
    Zone(ZoneId),
    #[display("`{_0}`")]
    Owner(Owner),
    #[display("`{name}` of `{app}`")]
    Variable { app: Id<{ Kind::App }>, name: String },
    #[display("{_0}")]
    Process(ProcessReference),
    #[display("port `{_0}`")]
    Port(NonZero<u16>),
    #[display("folder `{}`", _0.display())]
    Folder(PathBuf),
    #[display("program `{_0}`")]
    Program(String),
    #[display("image `{_0}`")]
    Image(String),
    #[display("registry `{_0}`")]
    Registry(Registry),
    #[display("{_0}")]
    Row(Box<Row>),
    #[display("{_0}")]
    Secret(Secret),
    #[display("the config `{config}` of Doppler's project `{project}`")]
    Config { project: Name, config: Name },
}

impl From<Row> for Subject {
    fn from(value: Row) -> Self { Self::Row(Box::new(value)) }
}

impl<const KIND: Kind> From<&Id<KIND>> for Subject {
    fn from(value: &Id<KIND>) -> Self { Self::Thing { kind: KIND, name: value.name().clone() } }
}

impl From<&ZoneId> for Subject {
    fn from(value: &ZoneId) -> Self { Self::Zone(value.clone()) }
}

#[derive(Debug, Clone, PartialEq, Eq, derive_more::Display)]
pub enum Field {
    #[display("prefix `{_0}`")]
    Prefix(IpNet),
    #[display("a `keep.start`")]
    Start,
    #[display("a `keep.restart`")]
    Restart,
    #[display("a `keep.attempts`")]
    Attempts,
    #[display("a `keep.ready`")]
    Ready,
    #[display("a `port`")]
    Port,
    #[display("a `keep.stop.signal`")]
    Signal,
    #[display("a `limits.memory`")]
    Memory,
    #[display("a `limits.cpus`")]
    Cpus,
    #[display("a `limits.files`")]
    Files,
    #[display("an `after`")]
    After,
    #[display("`logs`")]
    Logs,
    #[display("a `user`")]
    User,
    #[display("`{_0}` in `env`")]
    Env(Key),
    #[display("`{_0}` in `command`")]
    Program(String),
    #[display("a name")]
    Name,
    #[display("`forms`")]
    Forms,
    #[display("`machines`")]
    Machines,
    #[display("a `server`")]
    Server,
    #[display("an explicit `retireMachines` entry")]
    RetireMachine,
    #[display("a `power` target")]
    Power,
    #[display("an `attachment`")]
    Attachment,
    #[display("`state`")]
    State,
    #[display("a `backup`")]
    Backup,
    #[display("a `backupPolicy`")]
    BackupPolicy,
    #[display("`routes`")]
    Routes,
    #[display("an `edge`")]
    Edge,
    #[display("a `target`")]
    Target,
    #[display("`{_0}` in `values`")]
    Value(Key),
    #[display("an `on`")]
    On,
    #[display("`members`")]
    Members,
    #[display("a `scheduling`")]
    Scheduling,
    #[display("a `major`")]
    Major,
    #[display("`place` rows")]
    Place,
    #[display("a `serves`")]
    Serves,
    #[display("a `replicas`")]
    Replicas,
    #[display("a `database`")]
    Database,
    #[display("a `from`")]
    From,
    #[display("`structure`")]
    Structure,
    #[display("`{}` in `structure`", _0.display())]
    StructureFile(PathBuf),
}

#[derive(Debug, Clone, PartialEq, Eq, derive_more::Display)]
pub enum By {
    #[display("which has host bits set. Use `{_0}`")]
    HostBits(IpNet),
    #[display("which overlaps `{_0}`")]
    Overlap(IpNet),
    #[display("outside the network's address space")]
    Outside,
    #[display("whose address family differs from subnet `{_0}`")]
    AddressFamily(IpNet),
    #[display("whose part and instance both specify placement")]
    Ambiguous,
    #[display("which overrides the connected route for `{_0}`")]
    Connected(IpNet),
    #[display("which {_0} cannot honor")]
    Supervisor(Supervisor),
    #[display("which its member refuses as a spelling")]
    Spelling,
    #[display("past {_0} characters, the limit of its member")]
    Limit(usize),
    #[display("where an ephemeral container restarts `never`")]
    Ephemeral,
    #[display("which `settings` holds as a secret, never written in code nor baked into a build")]
    Secret,
    #[display("which requires conditional PutObject unavailable on Backblaze B2")]
    Conditional,
    #[display("which shares the backend's state bucket")]
    Backup,
    #[display("which requires a dedicated backup bucket")]
    BackupDestination,
    #[display("whose process or container states no `port`")]
    Port,
    #[display("which a one-shot process cannot use")]
    Task,
    #[display("which names {_0}, without a continuous listener")]
    NonServing(ProcessReference),
    #[display("which requires a private runtime unavailable to static files")]
    PrivateEndpoint,
    #[display("other than `machine`, the one value this release runs")]
    Cluster,
    #[display("left out, where `machines` holds more than one")]
    Several,
    #[display("where its environment holds no machine")]
    NoMachine,
    #[display("which requires provider capacity matching the selected server")]
    Provider,
    #[display("which requires a DigitalOcean region before allocation")]
    Region,
    #[display("which requires a Hostinger data center before allocation")]
    DataCenter,
    #[display("which requires a non-root launch login")]
    NonRoot,
    #[display("which requires a native subnet or an attached virtual network")]
    NetworkBinding,
    #[display("which this provider does not support")]
    AssetProvider,
    #[display("which participates in a storage dependency cycle")]
    AssetCycle,
    #[display("for a machine also selected for retirement")]
    Retired,
    #[display("which requires ownership of the provider machine")]
    PowerOwnership,
    #[display("with no `zone` to answer under")]
    NoZone,
    #[display("which requires a public route in a Cloudflare zone")]
    TunnelAuthority,
    #[display("two of which serve {_0}")]
    Twice(Served),
    #[display("which `{_0}` does not hold")]
    Form(Box<Form>),
    #[display("which the catalog does not name")]
    Catalog,
    #[display("left out, where it is a second instance of its member")]
    Second,
    #[display("where `binary` uploads a file of another name")]
    Upload,
    #[display("past one copy, which this release runs of an app process alone")]
    Copies,
    #[display("over more than one machine, where this release chooses none by capacity")]
    Choice,
    #[display("which differs from the folder its database took, a change no command of this release makes")]
    Changed,
    #[display("inside a subfolder, which a folder's transaction never runs")]
    Nested,
    #[display("whose `.sql` is written in another case, which a folder's transaction never runs")]
    Cased,
    #[display("which no app receives")]
    Unreceived,
    #[display("left out, where its app holds more than one PostgreSQL request")]
    Databases,
    #[display("naming a queue, whose home is its receiving app's database")]
    Homed,
    #[display("where `{_0}` has no form that runs on a machine")]
    Unformed(&'static str),
    #[display("under its replicas and one, where its instance gives {_0} connections to every share")]
    Capacity(i32),
}

// --- [ERRORS] --------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum Refusal {
    #[error("`{found}` is not {rule}")]
    Value { rule: Rule, found: String },
    #[error("{subject} is stated more than once, by {}", by.iter().format(", "))]
    Duplicate { subject: Subject, by: NEBTreeSet<Subject> },
    #[error("{subject} names {names}, which {within} does not hold")]
    Unresolved { subject: Subject, names: Subject, within: Box<Subject> },
    #[error("{subject} holds {field}, {by}")]
    Unhonored { subject: Box<Subject>, field: Field, by: By, within: Box<Subject> },
    #[error("`{daemon}` starts after itself, through `after`")]
    Cycle { daemon: Id<{ Kind::Daemon }>, within: Box<Subject> },
}

// --- [OPERATIONS] ----------------------------------------------------------------------

#[must_use]
pub fn grouped<K, V, C>(pairs: impl IntoIterator<Item = (K, V)>) -> BTreeMap<K, C>
where
    K: Ord,
    V: IntoIterator,
    C: Default + Extend<V::Item>,
{
    pairs.into_iter().fold(BTreeMap::new(), |mut groups, (key, values)| {
        groups.entry(key).or_default().extend(values);
        groups
    })
}

#[must_use]
pub fn repeated<K>(pairs: impl IntoIterator<Item = (K, Subject)>) -> BTreeMap<K, NEBTreeSet<Subject>>
where K: Ord {
    grouped::<_, _, BTreeSet<_>>(pairs.into_iter().map(|(key, by)| (key, [by])))
        .into_iter()
        .filter_map(|(key, by)| NEBTreeSet::try_from_set(by).filter(|by| by.len().get() > 1).map(|by| (key, by)))
        .collect()
}

#[derive(Debug, thiserror::Error)]
pub enum DocumentError {
    #[error(transparent)]
    Shape(#[from] serde_path_to_error::Error<serde_json::Error>),
    #[error("{}", refusals.iter().format("\n"))]
    Rules { document: Box<Document>, refusals: NEVec<Refusal> },
}
