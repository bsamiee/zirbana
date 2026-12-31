#![expect(clippy::empty_enums, reason = "Serde derives an enum of its fields for a request that takes no option")]

use core::num::NonZero;
use std::collections::BTreeSet;
use std::path::PathBuf;

use clap::ValueHint;
use futures::FutureExt;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize, Serializer};
use serde_json::Value;
use zirbana::literal;
use zirbana::machine::Ssh;
use zirbana::names::{self, Domain, Folder, Name, UserName};
use zirbana::project::Document;
use zirbana::quantities::Duration;
use zirbana::reference::{Address, Id};
use zirbana_configuration::Written;
use zirbana_placement::selection;

use super::{Project, describe, operations};
use crate::DeploymentError;
use crate::definition::disclosure::Printable;
use crate::definition::starter::{Choices, Installation, Remote};
use crate::definition::target::Target;
use crate::definition::{Definition, Language};
use crate::development::copies::{Copied, CopyFrom, CopyRequest};
use crate::development::environment::Scope;
use crate::development::{self, Update, checkouts, cleanup};
use crate::host::paths::EngineHome;

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Deserialize, JsonSchema, clap::Args)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
#[schemars(transform = describe::<Self>)]
pub struct DeploymentServer {
    #[arg(long, required = false, help = "SSH hostname or IP address of the deployment machine")]
    pub host: names::Host,
    #[arg(long, requires = "host", help = "SSH login user of the deployment machine")]
    pub user: Option<UserName>,
    #[arg(long, requires = "host", help = "SSH port of the deployment machine")]
    pub ssh_port: Option<NonZero<u16>>,
    #[arg(long, requires = "host", help = "Environment name, using production when omitted")]
    pub environment: Option<Name>,
    #[arg(long, requires = "host", help = "Public HTTP hostname whose DNS record you manage")]
    pub domain: Option<Domain>,
}

impl TryFrom<DeploymentServer> for Remote {
    type Error = DeploymentError;

    fn try_from(DeploymentServer { host, user, ssh_port, environment, domain }: DeploymentServer) -> Result<Self, DeploymentError> {
        let environment = environment.map_or_else(|| Ok(literal!(Id<Environment>, "production")), |name| Id::parse_name(name.as_ref()))?;
        Ok(Self { ssh: Ssh { host, user, port: ssh_port }, environment, domain })
    }
}

#[derive(Debug, Serialize, JsonSchema, derive_more::Display)]
#[serde(untagged)]
#[schemars(with = "Document")]
pub enum Evaluated {
    #[display("{}", String::from_utf8_lossy(_0.bytes()))]
    Document(#[serde(serialize_with = "document")] Box<Definition>),
    #[display("{_0}\n")]
    Schema(Value),
}

impl Printable for Evaluated {}

// --- [OPERATIONS] ----------------------------------------------------------------------

fn document<S: Serializer>(definition: &Definition, serializer: S) -> Result<S::Ok, S::Error> { definition.document().serialize(serializer) }

// --- [COMPOSITION] ---------------------------------------------------------------------

operations! {
    init: Create Init(Project::Directory) {
        #[arg(long, help = "Backend name, using the directory name when omitted")]
        name: Option<Name>,
        #[arg(long, value_enum, help = "Definition language, using the one that all discovered projects share when omitted")]
        language: Option<Language>,
        #[arg(long, help = "Select an app by its project folder or manifest path within the directory")]
        app: Option<Folder>,
        #[arg(long, help = "Listening port of the only selected app")]
        port: Option<NonZero<u16>>,
        #[command(flatten)]
        #[schemars(description = "The machine to deploy to")]
        remote: Option<DeploymentServer>,
    } = |place| async {
        let remote = remote.map(Remote::try_from).transpose()?;
        place.host.initialize(place.run, Choices { name, language, app: app.as_deref(), port, remote }).await
    } => Installation, "Discover apps and write a backend definition";

    up: Change Up(Project::Required) {
        #[arg(value_name = "ADDRESS", help = "What to start, with everything it needs, such as app:shop, app:shop/process:web, container:search or app:shop/database:db. Everything by default")]
        #[schemars(description = "Addresses of the apps, processes, containers, daemons and resources to start, with everything they need. Everything by default")]
        names: Vec<Address>,
        #[arg(long, help = "Let scheduled work run in a checkout that holds a copy")]
        #[schemars(description = "Let scheduled processes, daemons and queues run in a checkout that holds a copy, from their next time on")]
        schedules: bool,
    } = |place, reply| async {
        if schedules {
            Definition::load(place.run, place.host).await?.open(place.run, place.host, &Target::Local, async |context| context.start_schedules().await).await?;
        }
        let targets = names.into_iter().map(selection::Target::Component).collect::<BTreeSet<_>>();
        let mut report = |update: &Update<'_>| {
            reply.send(update)?;
            if update.session.settled {
                reply.settled();
            }
            Ok::<_, DeploymentError>(())
        };
        Box::pin(development::up(place.run, place.host, Scope::Session(Some(targets).filter(|targets| !targets.is_empty())), &mut report)).await
    } => Update<'answer> as Watch { overlaps: true }, "Run the apps and their services locally, and follow edits";

    copy: Replace CopyData(Target::Local) {
        #[arg(value_name = "SOURCE", value_hint = ValueHint::DirPath)]
        #[arg(help = "Folder of another checkout of this backend, such as ../main, or an environment with sanitized archives, such as production")]
        source: CopyFrom,
        #[arg(long, value_name = "ADDRESS")]
        #[arg(help = "What to copy, such as app:shop/database:db or volume:uploads. Every database, key-value store and bucket by default")]
        #[schemars(description = "Addresses of the databases, key-value stores, buckets and volumes to copy. Everything but volumes by default")]
        resource: Vec<Address>,
        #[arg(long, help = "Give up the data that this checkout already holds in what is copied")]
        replace: bool,
        #[arg(long, value_name = "TIME", help = "Remove all data of this checkout after this time, such as 7d. Kept by default")]
        #[schemars(description = "Time after which all data of this checkout is removed. Kept by default")]
        expire: Option<Duration>,
        #[arg(long, help = "Let scheduled work run in the copy too, which can repeat what the original does")]
        schedules: bool,
    } = |context| context.copy(CopyRequest { source, resources: resource.into_iter().collect(), replace, expire: expire.map(Into::into), schedules }) => Copied,
        "Start this checkout with the data of another checkout, which goes on running, or with the sanitized data of an environment";

    config: Read Config(Project, |request| if request.schema { Project::Directory } else { Project::Required }) {
        #[arg(long, help = "Print the engine's definition schema")]
        #[serde(skip)]
        schema: bool,
    } = |place| async {
        if schema { Ok(Evaluated::Schema(Document::schema().to_value())) } else { Definition::load(place.run, place.host).await.map(Box::new).map(Evaluated::Document) }
    } => Evaluated, "Print the evaluated definition as JSON";

    generate: Change Generate(Target::Local) = |context| context.generate(&context.document.apps) => Written, "Write each app's typed interface and list the files";

    prune: Replace Prune(Project::Directory) {
        #[arg(long, help = "Prune the engine's system folder instead of the user's")]
        system: bool,
    } = |place| {
        let home = if system { EngineHome::System } else { EngineHome::User(&place.host.home) };
        cleanup::collect(home, place.run.interrupted().map(|cancel| place.run.ended(cancel)))
    } => cleanup::Removed: cleanup::Removed::into_failures, "Remove what ended sessions, expired containers, deleted checkouts and unused engines left";

    rebind: Replace Rebind(Project, |request| if request.folder.is_some() { Project::Directory } else { Project::Optional }) {
        #[arg(help = "ID of the Docker engine to give up with its data, as the refusal of another command names it")]
        engine: String,
        #[arg(long, value_name = "FOLDER", value_hint = ValueHint::DirPath, help = "Folder of the checkout, which can be deleted. Defaults to the project's folder")]
        folder: Option<PathBuf>,
    } = |place| place.run.bounded(async || checkouts::rebind(place.run, place.host, &place.host.root.join(folder.unwrap_or_default()), &engine).await) => checkouts::Rebound,
        "Give up a Docker engine that is gone, with its data, and bind the checkout to the one in use";
}
