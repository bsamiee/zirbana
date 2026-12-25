use core::error::Error;
use std::collections::BTreeSet;
use std::io::ErrorKind;
use std::{env, thread};

use cargo_metadata::Metadata;
use futures::{StreamExt, TryStreamExt, stream};
use itertools::Itertools;
use oci_spec::distribution::Reference;
use toml_edit::{DocumentMut, Value};
use zirbana_registry::{AuthConfig, Client, PinnedImage};

use crate::files;

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(crate) async fn pin(workspace: &Metadata, keys: &[String]) -> Result<(), Box<dyn Error>> {
    let mut catalogs = workspace
        .workspace_packages()
        .into_iter()
        .map(|package| package.manifest_path.with_file_name("images.toml").into_std_path_buf())
        .filter_map(|path| match fs_err::read_to_string(&path) {
            Err(absent) if absent.kind() == ErrorKind::NotFound => None,
            read => Some(read.map_err(Box::<dyn Error>::from).and_then(|source| {
                let document = source.parse::<DocumentMut>().map_err(|error| format!("{}: {error}", path.display()))?;
                Ok((path, document))
            })),
        })
        .collect::<Result<Vec<_>, _>>()?;
    let selected = keys.iter().map(String::as_str).collect::<BTreeSet<_>>();
    selected.iter().find(|key| !catalogs.iter().any(|(_, catalog)| catalog.contains_key(key))).map_or(Ok(()), |unknown| Err(format!("no images.toml names `{unknown}`")))?;
    let references = catalogs
        .iter_mut()
        .enumerate()
        .flat_map(|(index, (path, catalog))| {
            let file = path.as_path();
            catalog.iter_mut().map(move |(key, row)| (index, file, key, row))
        })
        .filter(|(_, _, key, _)| selected.is_empty() || selected.contains(key.get()))
        .flat_map(|(index, path, key, row)| {
            let settings = match row.as_value_mut() {
                Some(Value::Array(releases)) => releases.iter_mut().map(Some).collect(),
                setting => vec![setting],
            };
            settings.into_iter().map(move |setting| (index, path, key.get().to_owned(), setting))
        })
        .map(|(index, path, key, setting)| {
            let file = path.display();
            let missing = || format!("{file}: image `{key}` needs an OCI reference");
            let setting = setting.ok_or_else(missing)?;
            let source = setting.as_str().ok_or_else(missing)?;
            let parsed = source.parse::<Reference>().map_err(|error| format!("{file}: image `{key}`: {error}"))?;
            let tagged = source.split_once('@').map_or(source, |(head, _)| head);
            let tag = parsed.tag().filter(|tag| tagged.strip_suffix(tag).is_some_and(|prefix| prefix.ends_with(':'))).ok_or_else(|| format!("{file}: image `{key}` needs a tag"))?;
            let reference = Reference::with_tag(parsed.registry().to_owned(), parsed.repository().to_owned(), tag.to_owned());
            Ok::<_, String>((reference, (index, tagged.to_owned(), setting)))
        })
        .process_results(|rows| rows.into_group_map())?;
    if references.is_empty() {
        return Ok(());
    }
    let client = Client::new(AuthConfig { document: env::var(AuthConfig::VARIABLE).ok().map(Into::into), ..AuthConfig::default() });
    let changed = stream::iter(references)
        .map(async |(reference, rows)| {
            let (PinnedImage { digest, .. }, _) = client.resolve(&reference).await?;
            Ok::<_, Box<dyn Error>>(rows.into_iter().filter_map(|(index, tagged, setting)| files::substitute(setting, &format!("{tagged}@{digest}")).then_some(index)).collect_vec())
        })
        .buffer_unordered(thread::available_parallelism()?.get())
        .try_concat()
        .await?
        .into_iter()
        .collect::<BTreeSet<_>>();
    catalogs.into_iter().enumerate().filter(|(index, _)| changed.contains(index)).try_for_each(|(_, (path, catalog))| Ok(files::write(&path, &catalog.to_string())?))
}
