use core::{fmt, net::IpAddr, num::NonZero};
use std::collections::{BTreeMap, BTreeSet};

use ipnet::Ipv4Net;
use itertools::Itertools;
use serde::{Deserialize, Serialize};
use zirbana::backups::Backups;
use zirbana::errors::grouped;
use zirbana::names::{Hostname, Name};
use zirbana::reference::{Address, EnvironmentAddress, Id, Kind, RecordedAddress};
use zirbana_managed_databases::servers::Source;

use crate::continuity::{Coverage, Exclusion};
use crate::grants::imports::ImportReport;
use crate::network::certificates::Alias;
use crate::network::certificates::renewals::RenewalWindow;
use crate::network::connectivity::callers::CallerPath;
use crate::state::work::continuity::{Database, Selector};

// --- [TYPES] ---------------------------------------------------------------------------

// --- [NOTES]

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, derive_more::Display, schemars::JsonSchema)]
#[serde(tag = "kind", rename_all = "camelCase", rename_all_fields = "camelCase")]
pub enum Note {
    // --- [MACHINES]
    #[display("SSH is closed to the declared `operators`, so machines behind it were not read. `apply` opens it first and plans the rest then")]
    ClosedSsh,
    #[display("Docker has not answered. Volumes, networks and containers are planned once it does")]
    SilentDocker,
    #[display("{machine} is stopped, which empties its temporary disk")]
    EmptiedDisk { machine: Address },
    #[display("on {machine}, {restart}")]
    RestartedProgram { machine: Address, restart: String },
    #[display(
        "{machine} leaves service, is resized and returns, {}{}",
        follows.as_ref().map_or_else(|| "after the other changes".to_owned(), |former| format!("once {former} is back")),
        if alone.is_empty() { String::new() } else { format!(". Nothing takes over from it for {}, down until then", alone.iter().format(", ")) }
    )]
    ResizedMachine { machine: Address, follows: Option<Address>, alone: BTreeSet<Address> },

    // --- [ORDERS]
    #[display("{pool} has no server, so `apply` orders one that builds {} and gives it back after them", apps.iter().format(", "))]
    OrderedBuilder { pool: Address, apps: BTreeSet<Address> },
    #[display("a quota for {order} could not be read: {reason}")]
    UnreadQuota { order: Address, reason: String },
    #[display("no quota was read for {order}, so its supplier can still refuse the order")]
    UnlistedQuota { order: Address },
    #[display("quota {name} in {scope} changed while it was read, and its lowest reading ({remaining} remaining) counts")]
    VaryingQuota { scope: String, name: String, remaining: u64 },

    #[display("AWS keeps the daily backups of {filesystem} for up to 35 days after this and charges for them")]
    RemainingBackups { filesystem: Address },

    // --- [PLACEMENT]
    #[display("{} wait for the first version of {volume}. `zirbana volume publish` adds it", programs.iter().format(", "))]
    AwaitedVersion { volume: Address, programs: BTreeSet<Address> },
    #[display("{volume} stays on {from} until `zirbana volume move` takes it to {to}")]
    DueMove { volume: Address, from: Address, to: Address },
    #[display("the time for placement ran out, so another assignment may keep more workloads where they run, spread them wider or cost less")]
    UnfinishedPlacement,
    #[display("{process}: {placed} of {desired} copies have a machine{}", limits.iter().format_with("", |limit, line| line(&format_args!("\n  {limit}"))))]
    UnplacedCopies { process: Address, placed: usize, desired: usize, limits: Vec<String> },
    #[display(
        "nobody states where {} stand, so one loss can take the copies of {} there together. State the `site` of each machine, or its zone at the supplier",
        machines.iter().format(", "),
        workloads.iter().format(", ")
    )]
    UnknownSites { machines: BTreeSet<Address>, workloads: BTreeSet<Address> },
    #[display("{cluster} loses its quorum with {domain}, where {servers} of its {of} servers stand")]
    SharedQuorum { cluster: Address, domain: String, servers: usize, of: usize },
    #[display(
        "{server} keeps its data on several machines: {}{}",
        members.iter().format(", "),
        NonZero::new(*synchronous).map_or_else(String::new, |count| format!(". Each commit waits until {count} of those that follow have it"))
    )]
    DatabaseMembers { server: Address, members: Vec<DatabaseMember>, synchronous: u16 },
    #[display(
        "no supplier can switch off {}, so nobody takes over what {server} writes there until its machine answers or a person says `zirbana machine fence --off`",
        machines.iter().format(" and ")
    )]
    AttendedFailover { server: Address, machines: BTreeSet<Address> },
    #[display("no controller is installed, so nobody attends to {}. A controller needs a shared state store", work.iter().format(", "))]
    WithoutController { work: BTreeSet<Unattended> },

    #[display("no registry holds the images of {}, so a loss of {machine} takes them with it. These releases start elsewhere only from the files they were built from", apps.iter().format(", "))]
    UnsavedImages { machine: Address, apps: BTreeSet<Address> },

    // --- [CLUSTERS]
    #[display("{process} runs in {cluster}, where {}", guarantees.iter().format(", "))]
    Scheduled { process: Address, cluster: Address, guarantees: BTreeSet<Guarantee> },
    #[display("what {cluster} answers for {subject}: {}", findings.iter().format("; "))]
    ClusterFindings { subject: Address, cluster: Address, findings: Vec<String> },

    // --- [MESHES]
    #[display("{mesh} needs {}", needs.iter().format(", "))]
    MeshPrerequisites { mesh: String, needs: BTreeSet<String> },
    #[display(
        "{} reach {machine} in their mesh only while its UDP port {port} is open to them, and {}",
        callers.iter().format(" and "),
        manager.as_ref().map_or_else(|| "a firewall in front of it closes it".to_owned(), |manager| format!("`{manager}` there has to let it through"))
    )]
    ClosedPort { machine: Address, port: NonZero<u16>, callers: BTreeSet<Address>, manager: Option<String> },
    #[display(
        "{relay} forwards between {} and can read what it forwards, as neither has an address that the other reaches",
        pairs.iter().format_with(", ", |[one, other], out| out(&format_args!("{one} and {other}")))
    )]
    RelayedTraffic { relay: Address, pairs: Vec<[Address; 2]> },
    #[display("rules of {mesh} that this environment did not write open more between its machines than their connections need: {}", rules.iter().format(", "))]
    WiderRules { mesh: String, rules: BTreeSet<String> },
    #[display("the policy file of {mesh} is kept {}, so `apply` does not write it. Add this there:\n{additions}", link.as_ref().map_or_else(|| "elsewhere".to_owned(), |link| format!("at {link}")))]
    ExternalPolicy { mesh: String, link: Option<String>, additions: String },
    #[display("{mesh} numbers machines in a range that holds {range} of {cluster}, whose members then miss each other. Give the cluster another one")]
    OverlappingRange {
        mesh: String,
        cluster: Address,
        #[schemars(with = "String")]
        range: Ipv4Net,
    },

    // --- [TRAFFIC]
    #[display("nothing encrypts what {from} sends to {} on {to}. {remedy}", servers.iter().format(", "))]
    UnencryptedPath { from: Address, to: Address, servers: BTreeSet<Address>, remedy: Remedy },
    #[display("nothing encrypts the files that {} read and write on {filesystem}, as its server takes no TLS", machines.iter().format(" and "))]
    UnencryptedMount { filesystem: Address, machines: BTreeSet<Address> },
    #[display("{target} answers every address of {network}")]
    OpenMountTarget { target: Address, network: Address },
    #[display("nothing encrypts what {from} sends to `{contract}`. {remedy}")]
    UnencryptedImport { from: Address, contract: RecordedAddress, remedy: Remedy },
    #[display("who reaches the routes shows once {entrance} runs and has its addresses")]
    UnreadEntrance { entrance: Address },
    #[display("{hostname} gets its certificate once the owner of its domain adds {}", records.iter().format(" and "))]
    DelegatedName { hostname: Hostname, records: Vec<Alias> },
    #[display(
        "{hostname} is private and its zone is managed elsewhere, so containers of this environment alone find it. Everyone else, also a program outside containers, needs {}",
        addresses.iter().format_with(" and ", |address, record| record(&format_args!("`{hostname} {} {address}`", if address.is_ipv4() { "A" } else { "AAAA" })))
    )]
    UnmanagedName { hostname: Hostname, addresses: BTreeSet<IpAddr> },
    #[display(
        "{}: {}",
        if *is_attended { "a controller renews these certificates" } else { "no controller is installed, so these certificates need an `apply` of the whole environment" },
        certificates.iter().format_with(", ", |(name, window), out| out(&format_args!("`{name}` {window}")))
    )]
    CertificateRenewals { certificates: BTreeMap<Hostname, RenewalWindow>, is_attended: bool },
    #[display("the traffic of {app} was not read, so whether it decides the limits of a rollout is unknown: {reason}")]
    UnreadTraffic { app: Address, reason: String },
    #[display("{bucket} is public, and {machine} serves it on its private addresses alone, as no route leads to a bucket. Nobody on the internet reads it")]
    UnroutedBucket { bucket: Address, machine: Address },

    // --- [DATA]
    #[display("{bucket} has no bucket `{name}` yet")]
    MissingBucket { bucket: Address, name: String },
    #[display("volume {name} holds {content}, which no declaration uses")]
    UnusedVolume { name: String, content: String },
    #[display("{database} keeps the schema it has, so {} of its request apply elsewhere alone", fields.iter().format_with(", ", |field, out| out(&format_args!("`{field}`"))))]
    KeptSchema { database: Address, fields: BTreeSet<String> },
    #[display("the running version of {app} works on beside the new schema of {database}, and can meet what it did not expect there: {}", objects.iter().format(", "))]
    WidenedSchema { app: Address, database: Address, objects: Vec<String> },
    #[display("{owner} starts without data, as `{environment}` has no sanitized archive of it")]
    WithoutData { owner: Address, environment: Name },
    #[display("messages of {sender} for {receiver} wait in its outbox until a network or mesh leads there, and no app declares their queue any more: {reason}")]
    UndeliveredMessages { sender: Database, receiver: Database, reason: String },
    #[display("{server} {admission}")]
    Admission { server: Address, admission: Admission },

    // --- [ARCHIVES]
    #[display("{data} holds durable data and {archive}")]
    Unarchived { data: Selector, archive: MissingArchive },
    #[display("{data} holds durable data outside this environment's archive coverage")]
    ExcludedData { data: Exclusion },
    #[display("Archive retention needs a distinct deletion credential. Scheduled writes keep earlier archives and unfinished uploads until that credential is supplied")]
    WithoutRetention,
    #[display(
        "this `apply` leaves {store}. Its archives stay under `{prefix}`, and nothing deletes them by itself from then on. `backup list` shows them, `backup prune --apply` deletes those past the \
            `keep` they had, and `backup remove` deletes each one"
    )]
    LeftStore { store: String, prefix: String },
    #[display("archives go to a store on {machine}, so a loss of {domain} takes them together with {}. Choose a `store` elsewhere", data.iter().format(", "))]
    SharedArchives { machine: Address, domain: String, data: BTreeSet<Address> },

    // --- [GRANTS]
    #[display("What this environment grants and imports could not be read: {reason}")]
    UnreadGrants { reason: String },
    #[display(
        "{} may not use {object}, although this definition offers it, as somebody revoked the access. Take them out of the grant, or give it back with `zirbana grant revoke --withdraw`",
        consumers.iter().format(" and ")
    )]
    RevokedGrant { object: Address, consumers: BTreeSet<EnvironmentAddress> },
    #[display("{database} lends its pool to {}. They share the PgBouncer beside its server, each with its own login and its own part of the connections", consumers.iter().format(" and "))]
    SharedPooler { database: Address, consumers: BTreeSet<EnvironmentAddress> },
    #[display("{server} answers other backends: {}", environments.iter().format(", "))]
    SharedServer { server: Address, environments: BTreeSet<EnvironmentAddress> },
    #[display("{object} is in use by {}, and does not stay for that: the programs there run only until others let go of them", users.iter().format(" and "))]
    YieldingUse { object: Address, users: BTreeSet<EnvironmentAddress> },
    #[display("`{task}` could write to the data behind `{endpoint}`, which this environment reads alone, so it does not run here")]
    ReadOnlyTask { task: Address, endpoint: Address },
    #[display("`{task}` fills a database this environment creates, and the one behind `{endpoint}` belongs to others, so it does not run here")]
    LeftOutSeed { task: Address, endpoint: Address },
    #[display("no controller signs in to the database behind `{endpoint}`, so `apply` alone creates the next partitions of {}. Run it again before they are used up", tables.iter().format(", "))]
    PartitionsByApply { endpoint: Address, tables: BTreeSet<String> },
}

impl Note {
    pub(crate) fn unarchived(backup: Option<&Backups>, Coverage { archived, excluded }: &Coverage) -> impl Iterator<Item = Self> {
        let missing = match backup {
            None => Some(MissingArchive::Destination),
            Some(policy) if policy.schedule.is_none() => Some(MissingArchive::Schedule),
            Some(_) => None,
        };
        let unarchived = missing.into_iter().flat_map(move |archive| archived.iter().cloned().map(move |data| Self::Unarchived { data, archive }));
        let keeps_all = backup.is_some_and(|backup| backup.schedule.is_some() && backup.deletion.is_none());
        unarchived.chain(excluded.iter().cloned().map(|data| Self::ExcludedData { data })).chain(keeps_all.then_some(Self::WithoutRetention))
    }

    pub(crate) fn unencrypted(paths: &[CallerPath], mesh: Option<&str>) -> impl Iterator<Item = Self> {
        let open = paths.iter().filter(|path| path.needs_mesh()).filter_map(|path| Some(((&path.from, path.to.as_ref()?), [path.server.clone()])));
        grouped::<_, _, BTreeSet<_>>(open).into_iter().map(move |((from, to), servers)| {
            let joining = mesh.map_or(Remedy::Declaration, |mesh| Remedy::Membership { mesh: mesh.to_owned() });
            Self::UnencryptedPath { from: from.clone(), to: to.clone(), servers, remedy: Remedy::of(from, joining) }
        })
    }

    pub(crate) fn unencrypted_imports(imports: &BTreeMap<RecordedAddress, ImportReport>) -> impl Iterator<Item = Self> {
        imports.iter().flat_map(|(contract, import)| {
            let from = import.paths.iter().filter(|path| path.needs_mesh()).map(|path| &path.from).unique();
            from.map(move |from| {
                let remedy = Remedy::of(from, Remedy::Agreement { producer: contract.producer.clone() });
                Self::UnencryptedImport { from: from.clone(), contract: contract.clone(), remedy }
            })
        })
    }
}

// --- [MEMBERS]

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, derive_more::Display, schemars::JsonSchema)]
#[serde(rename_all = "camelCase")]
#[display("{machine} ({}) {role}", failure_domain.as_deref().unwrap_or("nobody states where"))]
pub struct DatabaseMember {
    pub machine: Address,
    pub role: DatabaseRole,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub failure_domain: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize, derive_more::Display, schemars::JsonSchema)]
#[serde(rename_all = "camelCase")]
pub enum DatabaseRole {
    #[display("writes")]
    Writer,
    #[display("follows")]
    Standby,
    #[display("copies the data before it follows")]
    Joining,
}

// --- [CLUSTERS]

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize, derive_more::Display, schemars::JsonSchema)]
#[serde(rename_all = "camelCase")]
pub enum Guarantee {
    #[display("copies share a node when the scheduler finds no room on others")]
    Spread,
    #[display("its only copy is away while Kubernetes moves it to another node")]
    Sole,
    #[display("a leaving copy waits all of `keep.drain`, as nobody counts its open connections")]
    Drain,
    #[display("new contents of a file start new copies, whatever its `change` says")]
    Reload,
    #[display("`keep.live` restarts a copy also when that probe never passed")]
    Liveness,
    #[display("nothing listens for it on `127.0.0.1` of a machine")]
    Loopback,
}

// --- [REASONS]

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, derive_more::Display, schemars::JsonSchema)]
#[serde(rename_all = "camelCase")]
pub enum Remedy {
    #[display("State a `mesh` for this environment, which both machines then join")]
    Declaration,
    #[display("An `apply` of the whole environment joins both machines to {mesh}")]
    Membership { mesh: String },
    #[display("State one network of Tailscale or NetBird as `mesh` here and at `{producer}`, which both machines then join")]
    Agreement { producer: EnvironmentAddress },
    #[display("{cluster} joins no mesh. Run what calls from there on a machine or in a cluster of K3s, which a `mesh` includes")]
    Relocation { cluster: Address },
}

impl Remedy {
    fn of(from: &Address, joining: Self) -> Self { if from.kind() == Kind::Cluster { Self::Relocation { cluster: from.clone() } } else { joining } }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize, derive_more::Display, schemars::JsonSchema)]
#[serde(rename_all = "camelCase")]
pub enum Unattended {
    #[display("scheduled and on-demand workloads")]
    Workloads,
    #[display("rollouts that go on after the command has ended")]
    Rollouts,
    #[display("ranges of copies")]
    Autoscaling,
    #[display("machine pools")]
    Pools,
    #[display("lost machines")]
    Recovery,
    #[display("failover of databases")]
    Failover,
    #[display("alerts on backups, restore rehearsals and dead jobs")]
    Alerts,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, derive_more::Display, schemars::JsonSchema)]
#[serde(rename_all = "camelCase")]
pub enum MissingArchive {
    #[display("has no archive destination")]
    Destination,
    #[display("has no automatic archive schedule")]
    Schedule,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(rename_all = "camelCase", rename_all_fields = "camelCase")]
#[schemars(rename = "ServerAdmission")]
pub enum Admission {
    Everyone,
    DefaultSecurityGroup,
    Listed { sources: BTreeSet<Source>, awaited: BTreeSet<Id<{ Kind::Machine }>>, removed: BTreeSet<Source>, adopts: bool },
}

impl fmt::Display for Admission {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Everyone => out.write_str("accepts connections from every address, with its password and TLS as the only protection"),
            Self::DefaultSecurityGroup =>
                out.write_str("joins the default security group of its network, as `securityGroups` names none. Members of that group reach the server, and so does whoever its rules admit"),
            Self::Listed { sources, awaited, removed, adopts } => {
                let pending = awaited.iter().map(|machine| format!("{machine} once it has an address"));
                let accepted = sources.iter().map(ToString::to_string).chain(pending).pad_using(1, |_| "nobody".to_owned()).format(", ");
                match (removed.is_empty(), adopts) {
                    (true, _) => write!(out, "accepts {accepted}"),
                    (false, true) => {
                        write!(out, "accepts {accepted} once `adopt` takes it over and removes the rules for {}. State in `admits` what still connects", removed.iter().format(", "))
                    }
                    (false, false) => write!(out, "accepts {accepted} and removes the rules for {}", removed.iter().format(", ")),
                }
            }
        }
    }
}
