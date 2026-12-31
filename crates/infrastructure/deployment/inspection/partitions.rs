use core::{fmt, slice};
use std::collections::BTreeSet;

use futures::future::{FutureExt, OptionFuture};
use futures::stream::{self, StreamExt};
use itertools::Itertools;
use serde::{Deserialize, Serialize};
use zirbana::declaration::Lookup;
use zirbana::environment::Environment;
use zirbana::errors::grouped;
use zirbana::names::Name;
use zirbana::project::Document;
use zirbana::provider::Store;
use zirbana::secrets::Source;
use zirbana::values::View;
use zirbana_state::{Claim, Holder, Readers, Scope, StateFailure};

use super::recipients;
use crate::accounts::Secrets;
use crate::definition::disclosure::Withheld;
use crate::observation::monitoring;
use crate::operator::Context;
use crate::releases::delivery::preview::{self, Active};
use crate::state::ClaimStore;
use crate::state::controllers::leadership;
use crate::{DeploymentError, during};

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize, schemars::JsonSchema, derive_more::Display)]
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
    pub(crate) fn stored_in(&self, store: &ClaimStore) -> zirbana_state::Partition {
        match self {
            Self::Environment(name) => store.environment(name),
            Self::Preview(name) => store.previews().environment(name),
            Self::PreviewIndex => store.preview_index(),
        }
    }

    pub(crate) fn declared<'document>(&self, document: &'document Document) -> Option<&'document Environment> {
        if let Self::Environment(name) = self { document.environments.find(name) } else { None }
    }
}

#[derive(Debug, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(untagged)]
pub enum Rewrite {
    Shared {
        #[schemars(with = "String")]
        readers: Readers,
    },
    Moved {
        from: Withheld<Option<Box<Store>>>,
        to: Withheld<Option<Box<Store>>>,
    },
}

#[derive(Debug, Serialize, Deserialize, schemars::JsonSchema)]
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

struct Rewriting<'run> {
    context: &'run Context<'run>,
    holder: Holder,
    target: &'run Document,
    rewrite: Rewrite,
}

impl Rewriting<'_> {
    async fn finish(self) -> Result<(Rewritten, Option<DeploymentError>), DeploymentError> {
        let run = self.context.run;
        let document = self.context.document;
        let source = |environment| View::new(document, environment).secret_sources().state;
        let (stores, mut names, claim) = run
            .bounded(async || {
                let stores = self.open(source(preview::index_environment(document))).await?;
                let [origin, _] = &stores;
                let names = origin.environments().await?;
                let claim = unless_moved(origin.preview_index().claim::<Name, Active>(Scope::everything(), &self.holder).await)?;
                Ok::<_, DeploymentError>((stores, names, claim))
            })
            .await?;
        let previews = claim.as_ref().map_or_default(|claim| preview::environments(claim.found()));
        names.extend(document.environments.iter().map(|environment| environment.id.name().clone()));
        let environments = names.into_iter().map(|name| (source(document.environments.find(&name).unwrap_or(&document.local.environment)), Partition::Environment(name)));
        let partitions = environments.chain(previews.iter().map(|(name, environment)| (source(environment), Partition::Preview(name.clone())))).collect::<Vec<_>>();
        let known = partitions.iter().map(|(_, partition)| partition.clone()).chain([Partition::PreviewIndex]).collect::<BTreeSet<_>>();
        let (mut completed, mut failures) = self.apply_each(partitions).await;
        let ended = run.interrupted().now_or_never().map(|cancel| run.ended(cancel));
        let has_open_previews = known.difference(&completed).any(|partition| matches!(partition, Partition::Preview(_)));
        let finishing = (ended.is_none() && !has_open_previews).then(|| self.apply(&stores, &Partition::PreviewIndex));
        match OptionFuture::from(finishing).await {
            Some(Ok(())) => completed.extend([Partition::PreviewIndex]),
            unfinished => {
                let released = OptionFuture::from(claim.as_ref().map(Claim::release)).await.and_then(Result::err);
                failures.extend(unfinished.and_then(Result::err));
                failures.extend(released.filter(|failure| !matches!(failure, StateFailure::Ended { .. })).map(DeploymentError::from));
            }
        }
        let remaining = &known - &completed;
        Ok((Rewritten { backend: document.backend.clone(), rewrite: self.rewrite, completed, remaining }, DeploymentError::all(failures.into_iter().chain(ended)).err()))
    }

    async fn open(&self, source: &Source) -> Result<[ClaimStore; 2], DeploymentError> {
        let host = self.context.host;
        let secrets = Secrets::read(source, &self.context.run.reads, host).await?;
        let origin = ClaimStore::declared_with(self.context.document, host, &secrets).await?;
        let destination = match &self.rewrite {
            Rewrite::Moved { .. } => ClaimStore::declared_with(self.target, host, &secrets).await?,
            Rewrite::Shared { .. } => origin.clone(),
        };
        Ok([origin, destination])
    }

    async fn apply_each<'source>(&self, partitions: impl IntoIterator<Item = (&'source Source, Partition)>) -> (BTreeSet<Partition>, Vec<DeploymentError>) {
        let run = self.context.run;
        let sources = grouped::<_, _, BTreeSet<_>>(partitions.into_iter().map(|(source, partition)| (source, [partition])));
        let opening = stream::iter(sources).map(async |(source, partitions)| match self.open(source).await {
            Ok(stores) => Ok((stores, partitions)),
            Err(error) => Err(error.during(format!("open state of {}", partitions.iter().format(", ")))),
        });
        let opened = opening.buffer_unordered(run.parallel.get()).take_until(run.interrupted()).collect::<Vec<_>>().await;
        let (groups, unread): (Vec<_>, Vec<_>) = opened.into_iter().partition_result();
        let accessible = groups.iter().flat_map(|(stores, partitions)| partitions.iter().map(move |partition| (stores, partition)));
        let applying = stream::iter(accessible).take_until(run.interrupted()).map(async |(stores, partition)| self.apply(stores, partition).await.map(|()| partition.clone()));
        let applied = applying.buffer_unordered(run.parallel.get()).collect::<Vec<_>>().await;
        let (completed, failed): (BTreeSet<_>, Vec<_>) = applied.into_iter().partition_result();
        (completed, unread.into_iter().chain(failed).collect())
    }

    async fn apply(&self, stores: &[ClaimStore; 2], partition: &Partition) -> Result<(), DeploymentError> {
        let Self { context, holder, target, rewrite } = self;
        let [from, to] = stores.each_ref().map(|store| partition.stored_in(store));
        let displaced = if *partition == Partition::PreviewIndex { from.clone() } else { leadership(&from) };
        let applying = async {
            match rewrite {
                Rewrite::Moved { .. } => {
                    from.transfer(&to, holder, slice::from_ref(&displaced)).await?;
                    match partition {
                        Partition::PreviewIndex => Ok(()),
                        Partition::Environment(_) | Partition::Preview(_) => {
                            let is_preview = matches!(partition, Partition::Preview(_));
                            monitoring::moved(&Context::new(context.run, context.host, target), &to, is_preview).await
                        }
                    }
                }
                Rewrite::Shared { readers } => {
                    from.share(readers, holder, slice::from_ref(&displaced)).await?;
                    let sharing = partition.declared(context.document).map(async |named| context.operator(named.id.name())?.share_exchange().await);
                    OptionFuture::from(sharing).await.unwrap_or(Ok(()))
                }
            }
        };
        applying.await.map_err(during(format_args!("rewrite state of {partition}")))
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

fn location(store: Option<&Store>) -> String { store.map_or_else(|| "the files of this computer".to_owned(), ToString::to_string) }

impl Context<'_> {
    pub async fn move_state(&self, to: Option<Store>) -> Result<(Rewritten, Option<DeploymentError>), DeploymentError> {
        let present = || {
            let reason = "the definition already keeps its state there. Move with the definition that names the previous store".to_owned();
            DeploymentError::refused(location(to.as_ref()), reason)
        };
        (self.document.state != to).ok_or_else(present)?;
        let target = Document { state: to, ..self.document.clone() }.compile()?.into_document();
        let rewrite = Rewrite::Moved { from: self.document.state.clone().map(Box::new).into(), to: target.state.clone().map(Box::new).into() };
        Box::pin(Rewriting { context: self, holder: self.host.claimant("state move"), target: &target, rewrite }.finish()).await
    }

    pub async fn share_state(&self, readers: Readers) -> Result<(Rewritten, Option<DeploymentError>), DeploymentError> {
        let local = || DeploymentError::refused(location(None), "its files are open to this user alone. Move the state to a shared store first");
        self.document.state.as_ref().ok_or_else(local)?;
        Box::pin(Rewriting { context: self, holder: self.host.claimant("state share"), target: self.document, rewrite: Rewrite::Shared { readers } }.finish()).await
    }
}

fn unless_moved<T>(answer: Result<T, StateFailure>) -> Result<Option<T>, StateFailure> {
    match answer {
        Err(StateFailure::Moved { .. }) => Ok(None),
        answer => answer.map(Some),
    }
}
