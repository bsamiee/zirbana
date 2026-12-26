use core::str::FromStr;
use std::collections::{BTreeMap, BTreeSet};

use schemars::JsonSchema;
use serde_with::{DeserializeFromStr, SerializeDisplay};

use crate::app::App;
use crate::container::{Container, is_undeclared};
use crate::environment::Scope;
use crate::errors::{InvalidValue, Refusal, Site, repeated};
use crate::hosting::Instance;
use crate::local::Local;
use crate::reference::{Id, Kind, Origin, ProcessReference, ResourceOptions};
use crate::schema::{builder, record};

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

pub(crate) fn environment(Scope { site, environment, running, .. }: &Scope<'_>) -> Vec<Refusal> {
    let disks = environment.disks.iter().map(|disk| (&disk.id, disk)).collect::<BTreeMap<_, _>>();
    let volumes = &environment.volumes;
    let backing = site.rows("volumes", volumes).filter_map(|(at, volume)| {
        let disk = volume.disk.as_ref()?;
        let reason = match disks.get(disk) {
            Some(disk) if !disk.detached && disk.filesystem.is_some() => None,
            Some(_) => Some(format!("`{disk}` must be attached with a filesystem to hold `{}`", volume.id)),
            None => Some(format!("no `{disk}` is declared beside `{}`", volume.id)),
        };
        Some(at.key("disk").refuse(reason?))
    });
    backing.chain(declarations(site, volumes, &environment.containers, &environment.instances)).chain(processes(running.iter().copied(), volumes)).collect()
}

pub(crate) fn local(site: &Site, Local { volumes, containers, instances, .. }: &Local) -> Vec<Refusal> {
    let disks = site.rows("volumes", volumes).filter(|(_, volume)| volume.disk.is_some());
    let disks = disks.map(|(at, volume)| at.key("disk").refuse(format!("`{}` is local. Omit `disk` to store it in Docker", volume.id)));
    disks.chain(declarations(site, volumes, containers, instances)).collect()
}

pub fn processes<'app>(apps: impl IntoIterator<Item = &'app App>, volumes: &[Volume]) -> impl Iterator<Item = Refusal> {
    let declared = volumes.iter().map(|volume| &volume.id).collect::<BTreeSet<_>>();
    apps.into_iter()
        .flat_map(move |app| {
            app.processes().flat_map(move |(name, process)| {
                let at = Site::from(&ProcessReference { app: app.id.clone(), process: name.clone() });
                process.mounts.iter().map(move |(path, volume)| (at.keys(&["mounts", path.as_ref()]), volume))
            })
        })
        .filter_map(move |(at, volume)| (!declared.contains(volume)).then(|| at.refuse(format!("no `{volume}` is declared in this environment"))))
}

fn declarations(site: &Site, volumes: &[Volume], containers: &[Container], instances: &[Instance]) -> Vec<Refusal> {
    let declared = volumes.iter().map(|volume| &volume.id).collect::<BTreeSet<_>>();
    let mounts = site.rows("containers", containers).flat_map(|(at, container)| container.mounts.iter().map(move |(path, volume)| (at.keys(&["mounts", path.as_ref()]), volume)));
    let servers = site.rows("instances", instances).filter_map(|(at, instance)| Some((at.key("volume"), instance.volume.as_ref()?)));
    let twice = repeated(servers.clone().map(|(at, volume)| (volume, at)), |volume| format!("another instance already stores its data in `{volume}`"));
    let missing = mounts.chain(servers).filter_map(|(at, volume)| (!declared.contains(volume)).then(|| at.refuse(format!("no `{volume}` is declared in this environment"))));
    let origins =
        site.rows("volumes", volumes).filter_map(|(at, volume)| (!matches!(volume.origin, Origin::Create)).then(|| at.refuse("declare a volume by its name to open the storage of this environment")));
    missing.chain(twice).chain(origins).collect()
}
