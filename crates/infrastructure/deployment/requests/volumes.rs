use zirbana::reference::{Id, Kind};

use super::{At, Unary, operations, request};
use crate::DeploymentError;
use crate::containers::volumes::transfer::{Course, Transfer};
use crate::containers::volumes::versions::{Listing, Origin, Publication};
use crate::errors::refused;

// --- [TYPES] ---------------------------------------------------------------------------

#[request(environment)]
pub struct VolumePublish {
    #[arg(help = "A volume whose `access` states `versions`, such as volume:dataset")]
    pub volume: Id<{ Kind::Volume }>,
    #[arg(help = "A folder on this computer, `volume:NAME/PATH` for a folder of another volume, or `archive:latest` or `archive:UUID` for the version of an archive")]
    pub source: Origin,
    #[arg(long, help = "Upload the version and move the programs that read the volume to it. Without it, the command shows what would change")]
    #[serde(default)]
    pub apply: bool,
}

#[request(environment)]
pub struct VolumeVersions {
    #[arg(help = "A volume whose `access` states `versions`, such as volume:dataset")]
    pub volume: Id<{ Kind::Volume }>,
}

#[request(environment)]
pub struct VolumeSelect {
    #[arg(help = "A volume whose `access` states `versions`, such as volume:dataset")]
    pub volume: Id<{ Kind::Volume }>,
    #[arg(help = "The first digits of a version, as `volume versions` lists it")]
    pub version: String,
    #[arg(long, help = "Move the programs that read the volume to this version. Without it, the command shows what would change")]
    #[serde(default)]
    pub apply: bool,
}

#[request(environment)]
pub struct VolumeMove {
    #[arg(help = "A volume with `versions` whose `storage` names another shared filesystem than the one it stands on, such as volume:dataset")]
    pub volume: Id<{ Kind::Volume }>,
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

impl VolumeMove {
    fn course(&self) -> Result<Course, DeploymentError> {
        match (self.withdraw, self.forget) {
            (false, false) => Ok(Course::Forward),
            (true, false) => Ok(Course::Withdraw),
            (false, true) => Ok(Course::Forget),
            (true, true) => Err(refused(&(&self.volume).into(), "takes one of `withdraw` and `forget`")),
        }
    }
}

impl Unary for VolumeMove {
    type Answer = Transfer;

    async fn answer(self, operator: At<'_, Self>) -> Result<Transfer, DeploymentError> { Box::pin(operator.move_volume(&self.volume, self.course()?, self.apply)).await }
}

// --- [COMPOSITION] ---------------------------------------------------------------------

operations! {
    volume publish: Change VolumePublish(volume, source, apply) = operator.publish_version(&volume, &source, apply) => Publication,
        "Publish a folder as the next version of a volume, and move the programs that read it";
    volume versions: Read VolumeVersions(volume) = operator.list_versions(&volume) => Listing, "List the versions of a volume, who reads them and how long they are kept";
    volume select: Change VolumeSelect(volume, version, apply) = operator.select_version(&volume, &version, apply) => Publication, "Return the programs that read a volume to another of its versions";
    volume move: Replace VolumeMove, "Move a volume with its versions to the shared filesystem that its `storage` names, and the programs that read it";
}
