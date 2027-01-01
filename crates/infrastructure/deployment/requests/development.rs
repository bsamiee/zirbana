#![expect(clippy::empty_enums, reason = "Serde derives an enum of its fields for a request that takes no option")]

use std::collections::BTreeSet;
use std::path::PathBuf;

use clap::ValueHint;
use futures::FutureExt;
use zirbana::project::Document;
use zirbana::quantities::Duration;
use zirbana::reference::Address;
use zirbana_configuration::Written;
use zirbana_placement::selection;

use super::{Project, operations};
use crate::DeploymentError;
use crate::definition::Definition;
use crate::definition::starter::{Choices, Installation};
use crate::definition::target::Target;
use crate::development::copies::{Copied, CopyFrom, CopyRequest};
use crate::development::environment::Scope;
use crate::development::{self, Update, checkouts, cleanup};
use crate::host::paths::EngineHome;
use crate::releases::reviews::Rendered;

// --- [COMPOSITION] ---------------------------------------------------------------------

operations! {
    init: Create Init(Project::Directory)[choices: Choices] = |place| place.host.initialize(place.run, choices) => Installation, "Discover apps and write a backend definition";

    up: Change Up(Project::Required) {
        #[arg(value_name = "ADDRESS", help = "What to start, with everything it needs, such as app:shop, app:shop/process:web, container:search or app:shop/database:db. Everything by default")]
        #[schemars(description = "Addresses of the apps, processes, containers, daemons and resources to start, with everything they need. Everything by default")]
        names: Vec<Address>,
        #[arg(long, help = "Let scheduled work run in a checkout that holds a copy")]
        #[schemars(description = "Let scheduled processes, daemons and queues run in a checkout that holds a copy, from their next time on")]
        schedules: bool,
    } = |place, reply| async {
        if schedules {
            place.run.open(place.host, &Target::Local, async |context| context.start_schedules().await).await?;
        }
        let targets = names.into_iter().map(selection::Target::Component).collect::<BTreeSet<_>>();
        let mut report = |update: &Update<'_>| {
            reply.send(update)?;
            if update.session.settled {
                reply.settle();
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
        if schema {
            let schema = Document::schema().to_value();
            return Ok(Rendered::<Document>::recorded(schema.clone(), format!("{schema}\n")));
        }
        let definition = Definition::load(place.run, place.host).await?;
        Ok::<_, DeploymentError>(Rendered::recorded(serde_json::to_value(definition.document())?, String::from_utf8_lossy(definition.bytes()).into_owned()))
    } => Rendered<Document>, "Print the evaluated definition as JSON";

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
