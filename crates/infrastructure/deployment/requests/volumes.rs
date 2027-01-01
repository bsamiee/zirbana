use zirbana::reference::{Id, Kind};

use super::{choice, operations};
use crate::containers::volumes::transfer::{Course, Transfer};
use crate::containers::volumes::versions::{Listing, Origin, Publication};

// --- [OPERATIONS] ----------------------------------------------------------------------

choice! {
    Course {
        Withdraw { #[arg(long, help = "Lead the programs back to the former filesystem and delete the copy, while the move is open")] withdraw: bool } => Self::Withdraw,
        Forget { #[arg(long, help = "Delete the versions that a finished move left on the former filesystem")] forget: bool } => Self::Forget,
        Forward {} => Self::Forward,
    }
}

// --- [COMPOSITION] ---------------------------------------------------------------------

operations! {
    volume publish: Change VolumePublish(environment) {
        #[arg(help = "A volume whose `access` states `versions`, such as volume:dataset")]
        volume: Id<{ Kind::Volume }>,
        #[arg(help = "A folder on this computer, `volume:NAME/PATH` for a folder of another volume, or `archive:latest` or `archive:UUID` for the version of an archive")]
        source: Origin,
        #[arg(long, help = "Upload the version and move the programs that read the volume to it. Without it, the command shows what would change")]
        apply: bool,
    } = |operator| operator.publish_version(&volume, &source, apply) => Publication, "Publish a folder as the next version of a volume, and move the programs that read it";

    volume versions: Read VolumeVersions(environment) {
        #[arg(help = "A volume whose `access` states `versions`, such as volume:dataset")]
        volume: Id<{ Kind::Volume }>,
    } = |operator| operator.list_versions(&volume) => Listing, "List the versions of a volume, who reads them and how long they are kept";

    volume select: Change VolumeSelect(environment) {
        #[arg(help = "A volume whose `access` states `versions`, such as volume:dataset")]
        volume: Id<{ Kind::Volume }>,
        #[arg(help = "The first digits of a version, as `volume versions` lists it")]
        version: String,
        #[arg(long, help = "Move the programs that read the volume to this version. Without it, the command shows what would change")]
        apply: bool,
    } = |operator| operator.select_version(&volume, &version, apply) => Publication, "Return the programs that read a volume to another of its versions";

    volume move: Replace VolumeMove(environment) {
        #[arg(help = "A volume with `versions` whose `storage` names another shared filesystem than the one it stands on, such as volume:dataset")]
        volume: Id<{ Kind::Volume }>,
        #[command(flatten)]
        #[serde(default)]
        course: Course,
        #[arg(long, help = "Copy the versions and move the programs that read them. Without it, the command shows what would change")]
        apply: bool,
    } = |operator| operator.move_volume(&volume, course, apply) => Transfer,
        "Move a volume with its versions to the shared filesystem that its `storage` names, and the programs that read it";
}
