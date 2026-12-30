use schemars::JsonSchema;
use serde::Deserialize;
use zirbana::names::Name;
use zirbana::reference::{Id, Kind};

use super::{Answered, Operation, Reply, Single, declared, operations};
use crate::DeploymentError;
use crate::containers::volumes::transfer::{self, Course, Transfer};
use crate::containers::volumes::versions::{self, Listing, Origin, Publication};
use crate::errors::refused;
use crate::host::{Host, Run};

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Deserialize, JsonSchema, clap::Args)]
#[serde(deny_unknown_fields)]
pub struct VolumePublish {
    #[arg(help = "The named environment")]
    pub environment: Name,
    #[arg(help = "A volume whose `access` states `versions`, such as `dataset`")]
    pub volume: Name,
    #[arg(help = "A folder on this computer, `volume:NAME/PATH` for a folder of another volume, or `archive:latest` or `archive:UUID` for the version of an archive")]
    pub source: Origin,
    #[arg(long, help = "Upload the version and move the programs that read the volume to it. Without it, the command shows what would change")]
    #[serde(default)]
    pub apply: bool,
}

impl Operation for VolumePublish {
    type Answer<'answer> = Single<Publication>;

    async fn answer(self, lifetime: &Run, host: &Host, reply: Reply<'_, Self>) -> Result<Answered, DeploymentError> {
        let Self { environment, volume, source, apply } = self;
        let volume = Id::<{ Kind::Volume }>::try_from(volume)?;
        let publishing = declared(lifetime, host, Some(&environment), async |run, document| Box::pin(versions::publish(run, document, (&environment, &volume), host, &source, apply)).await);
        reply.send(&publishing.await?)
    }
}

#[derive(Debug, Deserialize, JsonSchema, clap::Args)]
#[serde(deny_unknown_fields)]
pub struct VolumeVersions {
    #[arg(help = "The named environment")]
    pub environment: Name,
    #[arg(help = "A volume whose `access` states `versions`, such as `dataset`")]
    pub volume: Name,
}

impl Operation for VolumeVersions {
    type Answer<'answer> = Single<Listing>;

    async fn answer(self, lifetime: &Run, host: &Host, reply: Reply<'_, Self>) -> Result<Answered, DeploymentError> {
        let Self { environment, volume } = self;
        let volume = Id::<{ Kind::Volume }>::try_from(volume)?;
        reply.send(&declared(lifetime, host, Some(&environment), async |run, document| versions::list(run, document, (&environment, &volume), host).await).await?)
    }
}

#[derive(Debug, Deserialize, JsonSchema, clap::Args)]
#[serde(deny_unknown_fields)]
pub struct VolumeSelect {
    #[arg(help = "The named environment")]
    pub environment: Name,
    #[arg(help = "A volume whose `access` states `versions`, such as `dataset`")]
    pub volume: Name,
    #[arg(help = "The first digits of a version, as `volume versions` lists it")]
    pub version: String,
    #[arg(long, help = "Move the programs that read the volume to this version. Without it, the command shows what would change")]
    #[serde(default)]
    pub apply: bool,
}

impl Operation for VolumeSelect {
    type Answer<'answer> = Single<Publication>;

    async fn answer(self, lifetime: &Run, host: &Host, reply: Reply<'_, Self>) -> Result<Answered, DeploymentError> {
        let Self { environment, volume, version, apply } = self;
        let volume = Id::<{ Kind::Volume }>::try_from(volume)?;
        let selecting = declared(lifetime, host, Some(&environment), async |run, document| Box::pin(versions::select(run, document, (&environment, &volume), host, &version, apply)).await);
        reply.send(&selecting.await?)
    }
}

#[derive(Debug, Deserialize, JsonSchema, clap::Args)]
#[serde(deny_unknown_fields)]
pub struct VolumeMove {
    #[arg(help = "The named environment")]
    pub environment: Name,
    #[arg(help = "A volume with `versions` whose `storage` names another shared filesystem than the one it stands on")]
    pub volume: Name,
    #[arg(long, conflicts_with = "forget", help = "Lead the programs back to the former filesystem and delete the copy, while the move is open")]
    #[serde(default)]
    pub withdraw: bool,
    #[arg(long, help = "Delete the versions that a finished move left on the former filesystem")]
    #[serde(default)]
    pub forget: bool,
    #[arg(long, help = "Copy the versions and move the programs that read them. Without it, the command shows what would change")]
    #[serde(default)]
    pub apply: bool,
}

impl Operation for VolumeMove {
    type Answer<'answer> = Single<Transfer>;

    async fn answer(self, lifetime: &Run, host: &Host, reply: Reply<'_, Self>) -> Result<Answered, DeploymentError> {
        let Self { environment, volume, withdraw, forget, apply } = self;
        let volume = Id::<{ Kind::Volume }>::try_from(volume)?;
        let course = match (withdraw, forget) {
            (false, false) => Course::Forward,
            (true, false) => Course::Withdraw,
            (false, true) => Course::Forget,
            (true, true) => return Err(refused(&(&volume).into(), "takes one of `withdraw` and `forget`")),
        };
        let moving = declared(lifetime, host, Some(&environment), async |run, document| Box::pin(transfer::transfer(run, document, (&environment, &volume), host, course, apply)).await);
        reply.send(&moving.await?)
    }
}

// --- [COMPOSITION] ---------------------------------------------------------------------

operations! {
    volume publish: Change VolumePublish, "Publish a folder as the next version of a volume, and move the programs that read it";
    volume versions: Read VolumeVersions, "List the versions of a volume, who reads them and how long they are kept";
    volume select: Change VolumeSelect, "Return the programs that read a volume to another of its versions";
    volume move: Replace VolumeMove, "Move a volume with its versions to the shared filesystem that its `storage` names, and the programs that read it";
}
