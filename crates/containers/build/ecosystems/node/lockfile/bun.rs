use std::collections::BTreeMap;

use jsonc_parser::ParseOptions;
use serde::Deserialize;
use serde_json::Value;

use super::{Groups, Package, Source, located, nearest, split_name};
use crate::ecosystems::{EcosystemError, Project, parse};

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Deserialize)]
struct Document {
    workspaces: BTreeMap<String, Workspace>,
    #[serde(default)]
    packages: BTreeMap<String, Vec<Value>>,
}

#[derive(Deserialize)]
struct Workspace {
    name: Option<String>,
    #[serde(flatten)]
    groups: Groups,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(super) fn read(Project { root, lockfile, files, .. }: &Project<'_>) -> Result<BTreeMap<String, Package>, EcosystemError> {
    let Document { workspaces, packages } = parse(lockfile, files, |text| jsonc_parser::parse_to_serde_value(text, &ParseOptions::default()))?;
    let packages = packages.into_iter().map(|(path, fields)| {
        let origin = fields.first().and_then(Value::as_str).and_then(split_name).map_or_default(|(_, origin)| origin.to_owned());
        let groups = fields.into_iter().find(Value::is_object).map_or_else(|| Ok(Groups::default()), Groups::deserialize);
        Ok((path, origin, groups.map_err(EcosystemError::malformed(*lockfile))?))
    });
    let packages = packages.collect::<Result<Vec<_>, EcosystemError>>()?;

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
        (key, Package { source: Source::Member, path: located(root, path), name: name.clone(), dependencies: dependencies(&from, groups) })
    });
    let installed = packages.iter().filter(|(_, origin, _)| !origin.starts_with("workspace:")).map(|(path, origin, groups)| {
        let (source, place) = match origin.split_once(':') {
            Some(("file", folder)) => (Source::Copied, located(root, folder)),
            None if [".tgz", ".tar.gz"].iter().any(|extension| origin.ends_with(extension)) => (Source::Packed, located(&located(root, declaring(origin)), origin)),
            Some(_) | None => (Source::Registry, String::new()),
        };
        (path.clone(), Package { source, path: place, dependencies: dependencies(path, groups), .. })
    });
    Ok(members.chain(installed).collect())
}
