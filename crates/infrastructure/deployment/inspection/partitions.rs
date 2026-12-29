use core::fmt;
use std::collections::BTreeSet;

use futures::{FutureExt, StreamExt, stream};
use itertools::Itertools;
use jiff::Timestamp;
use serde::Serialize;
use uuid::Uuid;
use zirbana::errors::grouped;
use zirbana::names::Name;
use zirbana::project::Document;
use zirbana::provider::Store;
use zirbana::reference::Address;
use zirbana::secrets::Source;
use zirbana_state::{Claim, Environment, Holder, Readers, Scope, StateFailure};

use super::recipients;
use crate::DeploymentError;
use crate::accounts::Secrets;
use crate::definition::disclosure::Withheld;
use crate::host::{Host, Run};
use crate::observation::monitoring;
use crate::releases::delivery::preview::{self, Active};
use crate::state::{ClaimStore, Snapshot};

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Serialize, schemars::JsonSchema, derive_more::Display)]
#[serde(tag = "kind", content = "name", rename_all = "camelCase")]
pub enum Partition {
    #[display("{_0}")]
    Environment(Name),
    #[display("preview {_0}")]
    Preview(Name),
    #[display("preview index")]
    PreviewIndex,
}

impl Partition {
    fn environment(&self, store: &ClaimStore) -> Environment {
        match self {
            Self::Environment(name) => store.environment(name),
            Self::Preview(name) => store.previews().environment(name),
            Self::PreviewIndex => store.preview_index(),
        }
    }
}

#[derive(Debug, Serialize, schemars::JsonSchema)]
#[serde(untagged)]
pub enum Rewrite {
    Moved {
        from: Withheld<Option<Box<Store>>>,
        to: Withheld<Option<Box<Store>>>,
    },
    Shared {
        #[schemars(with = "String")]
        readers: Readers,
    },
}

#[derive(Debug, Serialize, schemars::JsonSchema)]
pub struct Rewritten {
    pub backend: Name,
    #[serde(flatten)]
    pub rewrite: Rewrite,
    pub completed: BTreeSet<Partition>,
    pub remaining: BTreeSet<Partition>,
}

impl fmt::Display for Rewritten {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
        let Self { backend, rewrite, completed, remaining } = self;
        match rewrite {
            Rewrite::Moved { from, to } => writeln!(out, "Moving the state of {backend} from {} to {}", location((**from).as_deref()), location((**to).as_deref()))?,
            Rewrite::Shared { readers } => write!(out, "Sealing the state of {backend}\n{}", recipients(readers))?,
        }
        completed.iter().try_for_each(|partition| writeln!(out, "  {partition} done"))?;
        remaining.iter().try_for_each(|partition| writeln!(out, "  {partition} is not finished"))?;
        match rewrite {
            Rewrite::Moved { .. } | Rewrite::Shared { .. } if !remaining.is_empty() => writeln!(out, "Keep the definition and run the same command again to finish"),
            Rewrite::Moved { to, .. } => match &**to {
                Some(store) => writeln!(out, "Set `state` in the definition to {}", serde_json::to_string(store).map_err(|_| fmt::Error)?),
                None => writeln!(out, "Remove `state` from the definition"),
            },
            Rewrite::Shared { .. } if completed.is_empty() => writeln!(out, "No environment has state yet. Share again after the first `apply`"),
            Rewrite::Shared { .. } => Ok(()),
        }
    }
}

// --- [REWRITING]

enum Operation {
    Move(Box<Document>),
    Share(Readers),
}

struct Stores {
    origin: ClaimStore,
    destination: ClaimStore,
}

struct Rewriting<'run> {
    run: &'run Run,
    document: &'run Document,
    host: &'run Host,
    holder: Holder,
    operation: Operation,
}

impl Rewriting<'_> {
    async fn finish(self) -> Result<(Rewritten, Option<DeploymentError>), DeploymentError> {
        let Self { run, document, holder, .. } = &self;
        let source = |named| document.secret_sources(named).state;
        let (stores, mut names, claim) = run
            .bounded(async || {
                let stores = self.open(source(preview::index_environment(document))).await?;
                let names = stores.origin.environments().await?;
                let claim = unless_moved(stores.origin.preview_index().claim::<Name, Active>(Scope::everything(), holder).await)?;
                Ok::<_, DeploymentError>((stores, names, claim))
            })
            .await?;
        let previews = claim.as_ref().map_or_default(|claim| preview::environments(claim.found()));
        names.extend(document.environments.iter().map(|environment| environment.id.name().clone()));
        let environments = names.into_iter().map(|name| (source(document.environment(&name)), Partition::Environment(name)));
        let partitions = environments.chain(previews.iter().map(|(name, environment)| (source(Some(environment)), Partition::Preview(name.clone())))).collect::<Vec<_>>();
        let known = partitions.iter().map(|(_, partition)| partition.clone()).chain([Partition::PreviewIndex]).collect::<BTreeSet<_>>();
        let (mut completed, mut failures) = self.apply_each(partitions).await;
        let ended = run.interrupted().now_or_never().map(|cancel| run.ended(cancel));
        let has_open_previews = known.difference(&completed).any(|partition| matches!(partition, Partition::Preview(_)));
        match claim {
            claim if ended.is_none() && !has_open_previews => match self.apply_index(&stores, claim).await {
                Ok(()) => completed.extend([Partition::PreviewIndex]),
                Err(error) => failures.push(DeploymentError::from(error).during(format!("rewrite state of {}", Partition::PreviewIndex))),
            },
            Some(claim) => failures.extend(claim.release().await.err().map(DeploymentError::from)),
            None => (),
        }
        let remaining = &known - &completed;
        Ok((Rewritten { backend: document.backend.clone(), rewrite: self.report(), completed, remaining }, DeploymentError::all(failures.into_iter().chain(ended)).err()))
    }

    fn report(&self) -> Rewrite {
        match &self.operation {
            Operation::Move(target) => Rewrite::Moved { from: self.document.state.clone().map(Box::new).into(), to: target.state.clone().map(Box::new).into() },
            Operation::Share(readers) => Rewrite::Shared { readers: readers.clone() },
        }
    }

    async fn open(&self, source: &Source) -> Result<Stores, DeploymentError> {
        let secrets = Secrets::read(source, self.host).await?;
        let origin = ClaimStore::declared_with(self.document, self.host, &secrets).await?;
        let destination = match &self.operation {
            Operation::Move(target) => ClaimStore::declared_with(target, self.host, &secrets).await?,
            Operation::Share(_) => origin.clone(),
        };
        Ok(Stores { origin, destination })
    }

    async fn apply_each<'source>(&self, partitions: impl IntoIterator<Item = (&'source Source, Partition)>) -> (BTreeSet<Partition>, Vec<DeploymentError>) {
        let sources = grouped::<_, _, BTreeSet<_>>(partitions.into_iter().map(|(source, partition)| (source, [partition])));
        let opening = stream::iter(sources).map(async |(source, partitions)| match self.open(source).await {
            Ok(stores) => Ok((stores, partitions)),
            Err(error) => Err(error.during(format!("open state of {}", partitions.iter().format(", ")))),
        });
        let opened = opening.buffer_unordered(self.run.parallel.get()).take_until(self.run.interrupted()).collect::<Vec<_>>().await;
        let (groups, unread): (Vec<_>, Vec<_>) = opened.into_iter().partition_result();
        let accessible = groups.iter().flat_map(|(stores, partitions)| partitions.iter().map(move |partition| (stores, partition)));
        let applying = stream::iter(accessible).take_until(self.run.interrupted()).map(async |(stores, partition)| match self.apply(stores, partition).await {
            Ok(()) => Ok(partition.clone()),
            Err(error) => Err(error.during(format!("rewrite state of {partition}"))),
        });
        let applied = applying.buffer_unordered(self.run.parallel.get()).collect::<Vec<_>>().await;
        let (completed, failed): (BTreeSet<_>, Vec<_>) = applied.into_iter().partition_result();
        (completed, unread.into_iter().chain(failed).collect())
    }

    async fn apply_index(&self, Stores { origin, destination }: &Stores, claim: Option<Claim<Name, Active>>) -> Result<(), StateFailure> {
        let ([from, to], holder) = ([origin, destination].map(ClaimStore::preview_index), &self.holder);
        match (&self.operation, claim) {
            (Operation::Move(_), Some(claim)) => claim.transfer(&to, holder, async |_| Ok(())).await,
            (Operation::Move(_), None) => from.transfer::<Name, Active>(&to, holder).await,
            (Operation::Share(readers), Some(claim)) => claim.share(readers, async |_| Ok(())).await,
            (Operation::Share(readers), None) => from.share::<Name, Active>(readers, holder).await,
        }
    }

    async fn apply(&self, Stores { origin, destination }: &Stores, partition: &Partition) -> Result<(), DeploymentError> {
        let [from, to] = [origin, destination].map(|store| partition.environment(store));
        match &self.operation {
            Operation::Move(target) => {
                relocate([&from, &to], &self.holder).await?;
                monitoring::moved(self.run, target, self.host, &to, matches!(partition, Partition::Preview(_))).await
            }
            Operation::Share(readers) => reseal(&from, readers, &self.holder).await,
        }
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

fn location(store: Option<&Store>) -> String { store.map_or_else(|| "the files of this computer".to_owned(), ToString::to_string) }

pub async fn transfer(run: &Run, document: &Document, host: &Host, to: Option<Store>) -> Result<(Rewritten, Option<DeploymentError>), DeploymentError> {
    let present = || {
        let reason = "the definition already keeps its state there. Move with the definition that names the previous store".to_owned();
        DeploymentError::Destination { name: location(to.as_ref()), reason }
    };
    (document.state != to).ok_or_else(present)?;
    let target = Document { state: to, ..document.clone() }.compile()?.into_document();
    let moving = Rewriting { run, document, host, holder: host.claimant("state move"), operation: Operation::Move(Box::new(target)) };
    Box::pin(moving.finish()).await
}

pub async fn share(run: &Run, document: &Document, host: &Host, readers: Readers) -> Result<(Rewritten, Option<DeploymentError>), DeploymentError> {
    let local = || DeploymentError::Destination { name: location(None), reason: "its files are open to this user alone. Move the state to a shared store first".to_owned() };
    document.state.as_ref().ok_or_else(local)?;
    let sharing = Rewriting { run, document, host, holder: host.claimant("state share"), operation: Operation::Share(readers) };
    Box::pin(sharing.finish()).await
}

// --- [ONE_PARTITION]

async fn relocate([from, to]: [&Environment; 2], holder: &Holder) -> Result<(), DeploymentError> {
    let mut queue = unless_moved(from.partition("runs").claim::<Uuid, Timestamp>(Scope::everything(), holder).await)?;
    let main = match unless_moved(from.claim::<Address, Snapshot>(Scope::everything(), holder).await) {
        Ok(main) => main,
        Err(error) => return released(queue, Err(error)).await,
    };
    let moved = match main {
        None => from.transfer::<Address, Snapshot>(to, holder).await,
        Some(main) =>
            main.transfer(to, holder, async |_| {
                crate::releases::delivery::transfer(from, to, holder).await?;
                crate::controller::transfer(from, to, holder).await?;
                monitoring::transfer(from, to, holder).await?;
                crate::application::workloads::transfer(from, to, holder).await?;
                crate::releases::runs::transfer(from, to, holder, queue.take()).await
            })
            .await,
    };
    released(queue, moved).await
}

async fn reseal(environment: &Environment, readers: &Readers, holder: &Holder) -> Result<(), DeploymentError> {
    let mut queue = Some(environment.partition("runs").claim::<Uuid, Timestamp>(Scope::everything(), holder).await?);
    let main = match environment.claim::<Address, Snapshot>(Scope::everything(), holder).await {
        Ok(main) => main,
        Err(error) => return released(queue, Err(error)).await,
    };
    let sharing = main.share(readers, async |_| {
        crate::releases::delivery::share(environment, readers, holder).await?;
        crate::controller::share(environment, readers, holder).await?;
        monitoring::share(environment, readers, holder).await?;
        crate::application::workloads::share(environment, readers, holder).await?;
        match queue.take() {
            Some(claim) => crate::releases::runs::share(environment, readers, holder, claim).await,
            None => Ok(()),
        }
    });
    let shared = Box::pin(sharing).await;
    released(queue, shared).await
}

fn unless_moved<A, V>(claim: Result<Claim<A, V>, StateFailure>) -> Result<Option<Claim<A, V>>, StateFailure> {
    match claim {
        Err(StateFailure::Moved { .. }) => Ok(None),
        claim => claim.map(Some),
    }
}

async fn released(queue: Option<Claim<Uuid, Timestamp>>, result: Result<(), StateFailure>) -> Result<(), DeploymentError> {
    let release = match &queue {
        Some(claim) => claim.release().await,
        None => Ok(()),
    };
    DeploymentError::cleaned(result.map_err(DeploymentError::from), release.map_err(DeploymentError::from))
}
