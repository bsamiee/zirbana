use core::error::Error;
use core::{iter, mem};
use std::collections::{BTreeSet, HashMap};
use std::env;

use cargo_metadata::Metadata;
use oci_spec::distribution::Reference;
use toml_edit::{DocumentMut, Value};
use zirbana_filesystem::existing;
use zirbana_registry::{AuthConfig, Client};

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(crate) async fn pin(workspace: &Metadata, keys: &BTreeSet<String>) -> Result<(), Box<dyn Error>> {
    let mut catalogs = workspace
        .workspace_packages()
        .into_iter()
        .filter_map(|package| {
            let path = package.manifest_path.with_file_name("images.toml");
            existing(fs_err::read_to_string(&path)).transpose().map(|source| {
                let source = source?;
                let catalog = source.parse::<DocumentMut>().map_err(|error| format!("{path}: {error}"))?;
                Ok::<_, Box<dyn Error>>((path, source, catalog))
            })
        })
        .collect::<Result<Vec<_>, _>>()?;
    keys.iter().find(|key| !catalogs.iter().any(|(_, _, catalog)| catalog.contains_key(key))).map_or(Ok(()), |unknown| Err(format!("no images.toml names `{unknown}`")))?;
    let (references, settings) = catalogs
        .iter_mut()
        .flat_map(|(path, _, catalog)| {
            let path = &*path;
            let selected = catalog.iter_mut().filter(move |(key, _)| keys.is_empty() || keys.contains(key.get()));
            let rows = selected.flat_map(|(key, row)| {
                let settings = match row.as_value_mut() {
                    Some(Value::Array(releases)) => releases.iter_mut().map(Some).collect(),
                    setting => vec![setting],
                };
                settings.into_iter().map(move |setting| (key.get().to_owned(), setting))
            });
            rows.map(move |(key, row)| {
                let stated = row.and_then(|setting| Some((setting.as_str()?.parse::<Reference>(), setting)));
                let (parsed, setting) = stated.ok_or_else(|| format!("{path}: image `{key}` needs an OCI reference"))?;
                let named = parsed.map_err(|error| format!("{path}: image `{key}`: {error}"))?;
                let tag = named.tag().ok_or_else(|| format!("{path}: image `{key}` needs a tag"))?;
                Ok::<_, String>((Reference::with_tag(named.registry().to_owned(), named.repository().to_owned(), tag.to_owned()), setting))
            })
        })
        .collect::<Result<(Vec<_>, Vec<_>), _>>()?;
    let client = Client::new(AuthConfig { document: env::var(AuthConfig::VARIABLE).ok().map(Into::into), ..AuthConfig::default() });
    let resolved = client.resolve_all(&references).await.into_iter();
    let pins = resolved.map(|(reference, found)| found.map(|(image, _)| (reference, image.reference))).collect::<Result<HashMap<_, _>, _>>()?;
    let moved = iter::zip(settings, &references).filter_map(|(setting, reference)| pins.get(reference).filter(|pin| setting.as_str() != Some(pin.as_str())).map(|pin| (setting, pin)));
    moved.for_each(|(setting, pin)| {
        let decor = mem::take(setting.decor_mut());
        *setting = Value::from(pin);
        *setting.decor_mut() = decor;
    });
    let rendered = catalogs.into_iter().map(|(path, source, catalog)| (path, source, catalog.to_string()));
    Ok(rendered.filter(|(_, source, pinned)| source != pinned).try_for_each(|(path, _, pinned)| fs_err::write(path, pinned))?)
}
