use std::collections::BTreeMap;

use serde::Deserialize;
use serde::de::IgnoredAny;
use serde_with::{As, FromInto, PickFirst, Same};

use super::{Groups, Package, Reference, Source, located, split_name};
use crate::ecosystems::{EcosystemError, Project, parse};

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Default, Deserialize)]
#[serde(default)]
struct Document {
    #[serde(alias = "importers")]
    projects: BTreeMap<String, Importer>,
    packages: BTreeMap<String, Metadata>,
    snapshots: BTreeMap<String, Groups>,
    settings: Settings,
}

#[derive(Default, Deserialize)]
#[serde(default, rename_all = "camelCase")]
struct Importer {
    name: Option<String>,
    publish_directory: Option<String>,
    package_manager_dependencies: BTreeMap<String, Reference>,
    #[serde(flatten)]
    groups: Groups,
}

#[derive(Default, Deserialize)]
#[serde(default)]
struct Metadata {
    resolution: Resolution,
    snapshots: Vec<Groups>,
    #[serde(flatten)]
    groups: Groups,
}

#[derive(Default, Deserialize)]
#[serde(default)]
struct Resolution {
    tarball: Option<IgnoredAny>,
}

#[derive(Default, Deserialize)]
#[serde(default)]
struct Settings {
    #[serde(with = "As::<BTreeMap<Same, BTreeMap<Same, PickFirst<(Same, FromInto<String>)>>>>")]
    catalogs: BTreeMap<String, BTreeMap<String, Reference>>,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(super) fn read(Project { root, lockfile, files, .. }: &Project<'_>) -> Result<(Option<String>, BTreeMap<String, Package>), EcosystemError> {
    let mut documents = parse(lockfile, files, |text| serde_saphyr::from_multiple_with_options::<Document>(text, serde_saphyr::options! { budget: None }))?;
    let Document { projects, packages, snapshots, settings: Settings { catalogs } } = documents.pop().unwrap_or_default();
    let pinning = documents.first().and_then(|first| first.projects.get(".")).or_else(|| projects.get("."));
    let release = pinning.and_then(|root| root.package_manager_dependencies.get("pnpm")?.resolved()).map(str::to_owned);

    let importers = projects.iter().map(|(path, project)| (located(root, path), project)).collect::<BTreeMap<_, _>>();
    let published = importers.iter().filter_map(|(folder, project)| Some((located(folder, project.publish_directory.as_deref()?), folder.as_str()))).collect::<BTreeMap<_, _>>();
    let link = |folder: &str| format!("link:{}", published.get(folder).copied().unwrap_or(folder));
    let linked = importers.iter().filter_map(|(folder, project)| Some((project.name.as_deref()?, link(folder))));
    let injected = packages.keys().filter_map(|key| Some((key.split_once("@file:")?.0, key.clone())));
    let names = linked.chain(injected).collect::<BTreeMap<_, _>>();

    let installed = |folder: &str, alias: &str, reference: &str| match reference.strip_prefix("link:") {
        Some(inside) if inside.starts_with("<root>/") => None,
        Some(path) => Some(link(&located(folder, path))),
        None => [reference.to_owned(), format!("{alias}@{reference}")].into_iter().find(|key| packages.contains_key(key) || snapshots.contains_key(key)),
    };
    let bound = |reference: &Reference| reference.with.iter().filter_map(|(peer, version)| installed(root, peer, version)).collect::<Vec<_>>();
    let declared = |folder: &str, alias: &str, reference: &Reference| match (reference.version.as_deref(), reference.specifier.as_deref()?.split_once(':')) {
        (Some(version), _) => installed(folder, alias, version),
        (None, Some(("workspace", range))) => names.get(split_name(range).map_or(alias, |(name, _)| name)).cloned(),
        (None, Some(("catalog", catalog))) => {
            let entry = catalogs.get(if catalog.is_empty() { "default" } else { catalog })?.get(alias)?;
            let target = entry.specifier.as_deref()?.strip_prefix("npm:");
            installed(folder, target.map_or(alias, |target| split_name(target).map_or(target, |(name, _)| name)), entry.version.as_deref().or(target).or(entry.specifier.as_deref())?)
        }
        (None, Some(("npm", target))) => installed(folder, alias, target),
        (None, Some(_) | None) => installed(folder, alias, reference.specifier.as_deref()?),
    };

    let members = importers.iter().map(|(folder, project)| {
        let dependencies = project.groups.installed().flat_map(|(group, alias, reference)| declared(folder, alias, reference).into_iter().chain(bound(reference)).map(move |key| (group, key)));
        (format!("link:{folder}"), Package { source: Source::Member, path: folder.clone(), name: project.name.clone(), dependencies: dependencies.collect() })
    });
    let shared = packages.iter().map(|(key, package)| (key, package.groups.installed().chain(package.groups.peers()).chain(package.snapshots.iter().flat_map(Groups::installed)).collect::<Vec<_>>()));
    let references = shared.chain(snapshots.iter().map(|(key, groups)| (key, groups.installed().collect()))).collect::<BTreeMap<_, _>>();
    let dependencies = references.into_iter().map(|(key, references)| {
        let locator = key.split_once('(').map_or(key.as_str(), |(locator, _)| locator);
        let is_archive = packages.get(locator).is_some_and(|package| package.resolution.tarball.is_some());
        let source = if is_archive { Source::Packed } else { Source::Copied };
        let (source, path) = locator.split_once("@file:").map_or((Source::Registry, String::new()), |(_, path)| (source, located(root, path)));
        let dependencies = references.into_iter().flat_map(|(group, alias, reference)| {
            let own = reference.resolved().and_then(|version| installed(root, alias, version));
            own.into_iter().chain(bound(reference)).map(move |key| (group, key))
        });
        (key.clone(), Package { source, path, dependencies: dependencies.collect(), .. })
    });

    let entries = members.chain(dependencies).collect::<BTreeMap<_, _>>();
    let links = entries.values().flat_map(|entry| &entry.dependencies).filter_map(|(_, key)| Some((key, key.strip_prefix("link:")?))).filter(|(key, _)| !entries.contains_key(*key));
    let outside = links.map(|(key, folder)| (key.clone(), Package { source: Source::Linked, path: folder.to_owned(), .. })).collect::<Vec<_>>();
    Ok((release, entries.into_iter().chain(outside).collect()))
}
