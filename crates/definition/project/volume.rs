use core::str::FromStr;
use std::collections::BTreeSet;

use schemars::JsonSchema;
use serde_with::{DeserializeFromStr, SerializeDisplay};

use crate::container::is_undeclared;
use crate::errors::{InvalidValue, Refusal, Site, Subject, repeated};
use crate::machine::assets::Disk;
use crate::program::{Program, ProgramKind};
use crate::reference::{Id, Kind, Origin, ResourceOptions};
use crate::schema::{builder, record};
use crate::values::{Evaluation, View};

// --- [TYPES] ---------------------------------------------------------------------------

#[record]
#[schemars(rename = "Volume", description = "Named storage that outlives the workloads mounting it.", transform = builder(&["id"]))]
#[serde(bound(deserialize = "M: Default", serialize = "M: serde::Serialize"))]
#[expect(unevaluated_default_field_value, reason = "Defaults are independent of the assignment type")]
pub struct Volume<M = ()> {
    pub id: Id<{ Kind::Volume }>,
    #[schemars(description = "Disk holding this volume. It must be attached with a filesystem. Omit for storage on the chosen machine's Docker engine.")]
    #[serde(default)]
    pub disk: Option<Id<{ Kind::Disk }>> = None,
    #[serde(flatten)]
    pub origin: Origin = Origin::Create,
    #[serde(flatten)]
    pub options: ResourceOptions = ResourceOptions { .. },
    #[serde(skip_deserializing, skip_serializing_if = "is_undeclared")]
    #[schemars(skip)]
    pub on: M,
}

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, DeserializeFromStr, SerializeDisplay, JsonSchema, derive_more::Display)]
#[schemars(with = "String", description = "Absolute directory path in the container.")]
pub struct MountPath(String);

impl AsRef<str> for MountPath {
    fn as_ref(&self) -> &str { &self.0 }
}

impl FromStr for MountPath {
    type Err = InvalidValue;

    fn from_str(path: &str) -> Result<Self, Self::Err> {
        path.strip_prefix('/')
            .filter(|tail| tail.split('/').all(|part| !matches!(part, "" | "." | "..") && !part.contains('\0')))
            .map(|_| Self(path.to_owned()))
            .ok_or_else(|| InvalidValue::new("an absolute directory other than the container's root, such as `/data`", path))
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(crate) fn check(evaluation: &Evaluation<'_>) -> Vec<Refusal> {
    let (view, site) = (evaluation.view, &evaluation.site);
    let local = &view.document.local;
    let (volumes, instances, disks) = view.environment.map_or((&local.volumes, &local.instances, None), |environment| (&environment.volumes, &environment.instances, Some(&environment.disks)));
    let rows = site.rows("volumes", volumes);
    let unbacked = rows.clone().filter_map(|(at, Volume { id, disk, .. })| {
        let disk = disk.as_ref()?;
        let reason = match disks.map(|disks| disks.iter().find(|declared| declared.id == *disk)) {
            None => format!("`{id}` is local. Omit `disk` to store it in Docker"),
            Some(None) => format!("no `{disk}` is declared beside `{id}`"),
            Some(Some(Disk { detached: false, filesystem: Some(_), .. })) => return None,
            Some(Some(_)) => format!("`{disk}` must be attached with a filesystem to hold `{id}`"),
        };
        Some(at.key("disk").refuse(reason))
    });
    let foreign = rows.filter(|(_, volume)| volume.origin != Origin::Create).map(|(at, _)| at.refuse("declare a volume by its name to open the storage of this environment"));
    let servers = site.rows("instances", instances).filter_map(|(at, instance)| Some((at.key("volume"), instance.volume.as_ref()?)));
    let shared = repeated(servers.clone().map(|(at, volume)| (volume, at)), |volume| format!("another instance already stores its data in `{volume}`"));
    let programs = evaluation.running().filter(|program| view.environment.is_some() || !matches!(program.kind, ProgramKind::Process(..)));
    let missing = undeclared(view, programs.flat_map(Program::mounts).chain(servers));
    unbacked.chain(foreign).chain(shared).chain(missing).collect()
}

pub fn unmounted(view: View<'_>) -> impl Iterator<Item = Refusal> {
    let processes = view.running().filter(|program| matches!(program.kind, ProgramKind::Process(..)));
    undeclared(view, processes.flat_map(|program| program.mounts()))
}

fn undeclared<'document>(view: View<'document>, mounts: impl Iterator<Item = (Site, &'document Id<{ Kind::Volume }>)>) -> impl Iterator<Item = Refusal> {
    let (place, volumes) = view.environment.map_or((Subject::Local, &view.document.local.volumes), |environment| (Subject::from(&environment.id), &environment.volumes));
    let declared = volumes.iter().map(|volume| &volume.id).collect::<BTreeSet<_>>();
    mounts.filter(move |(_, volume)| !declared.contains(volume)).map(move |(at, volume)| at.refuse(format!("no `{volume}` is declared in {place}")))
}
