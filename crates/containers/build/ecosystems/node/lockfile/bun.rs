use std::collections::BTreeMap;

use itertools::{Either, Itertools};
use jsonc_parser::ParseOptions;
use serde::Deserialize;

use super::{Entry, Groups, Package, located, nearest, split_name};
use crate::ecosystems::node::package_manager::PackageManager;
use crate::ecosystems::{EcosystemError, Marker};

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Deserialize)]
struct Document {
    workspaces: BTreeMap<String, Workspace>,
    #[serde(default)]
    packages: BTreeMap<String, Vec<Field>>,
}

#[derive(Deserialize)]
struct Workspace {
    name: Option<String>,
    #[serde(flatten)]
    groups: Groups,
}

#[derive(Deserialize)]
#[serde(untagged)]
enum Field {
    Text(String),
    Groups(Box<Groups>),
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(super) fn read(root: &str, lock: &Marker<'_, PackageManager>) -> Result<BTreeMap<String, Entry>, EcosystemError> {
    let Document { workspaces, packages } = lock.read(|text| jsonc_parser::parse_to_serde_value(text, &ParseOptions::default()))?;
    let packages = packages.into_iter().map(|(path, fields)| {
        let (texts, groups): (Vec<_>, Vec<_>) = fields.into_iter().partition_map(|field| match field {
            Field::Text(text) => Either::Left(text),
            Field::Groups(groups) => Either::Right(*groups),
        });
        let origin = texts.first().and_then(|locator| split_name(locator)).map_or_default(|(_, origin)| origin.to_owned());
        (path, origin, groups.into_iter().next().unwrap_or_default())
    });
    let packages = packages.collect::<Vec<_>>();

    let member = |path: &str| format!("workspace:{path}");
    let named = workspaces.iter().filter(|(path, _)| !path.is_empty()).filter_map(|(path, workspace)| Some((workspace.name.clone()?, member(path))));
    let placed = packages.iter().map(|(path, origin, _)| (path.clone(), if origin.starts_with("workspace:") { origin.clone() } else { path.clone() }));
    let keys = named.chain(placed).collect::<BTreeMap<_, _>>();
    let dependencies = |from: &str, groups: &Groups| groups.installed().chain(groups.peers()).filter_map(|(group, name, _)| Some((group, nearest(&keys, from, "", name)?))).collect::<Vec<_>>();
    let declaring = |archive: &str| {
        let local = packages.iter().filter_map(|(_, origin, groups)| Some((origin.strip_prefix("file:")?, groups)));
        let folders = workspaces.iter().map(|(path, workspace)| (path.as_str(), &workspace.groups)).chain(local);
        let declaring = folders.filter(|(_, groups)| groups.installed().any(|(_, _, reference)| reference.specifier.as_deref().is_some_and(|text| text.trim_start_matches("file:") == archive)));
        declaring.map(|(folder, _)| folder).next().unwrap_or_default()
    };

    let members = workspaces.iter().map(|(path, Workspace { name, groups })| {
        let key = member(path);
        let from = match name {
            Some(name) if keys.get(name) == Some(&key) => name.clone(),
            Some(name) if !path.is_empty() => format!("./{name}"),
            Some(_) | None => String::new(),
        };
        (key, Entry { package: Package::Member { folder: located(root, path), name: name.clone() }, dependencies: dependencies(&from, groups) })
    });
    let installed = packages.iter().filter(|(_, origin, _)| !origin.starts_with("workspace:")).map(|(path, origin, groups)| {
        let package = match origin.split_once(':') {
            Some(("file", folder)) => Package::Copied(located(root, folder)),
            None if [".tgz", ".tar.gz"].iter().any(|extension| origin.ends_with(extension)) => Package::Packed(located(&located(root, declaring(origin)), origin)),
            Some(_) | None => Package::Remote,
        };
        (path.clone(), Entry { package, dependencies: dependencies(path, groups) })
    });
    Ok(members.chain(installed).collect())
}
