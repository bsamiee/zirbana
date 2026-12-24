use core::error::Error;
use std::io::ErrorKind;
use std::{env, thread};

use cargo_metadata::Metadata;
use futures::{StreamExt, TryStreamExt, stream};
use oci_spec::distribution::Reference;
use toml_edit::DocumentMut;
use zirbana_registry::{AuthConfig, Client};

use crate::files;

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(crate) async fn pin(workspace: &Metadata, keys: &[String]) -> Result<(), Box<dyn Error>> {
    let catalogs = workspace
        .workspace_packages()
        .into_iter()
        .map(|package| package.manifest_path.with_file_name("images.toml").into_std_path_buf())
        .filter_map(|path| match fs_err::read_to_string(&path) {
            Err(absent) if absent.kind() == ErrorKind::NotFound => None,
            read => Some(read.map_err(Box::<dyn Error>::from).and_then(|source| {
                let document = source.parse::<DocumentMut>().map_err(|error| format!("{}: {error}", path.display()))?;
                Ok((path, source, document))
            })),
        })
        .collect::<Result<Vec<_>, _>>()?;
    keys.iter().find(|key| !catalogs.iter().any(|(_, _, catalog)| catalog.contains_key(key))).map_or(Ok(()), |unknown| Err(format!("no images.toml names `{unknown}`")))?;
    let client = Client::new(env::var(AuthConfig::VARIABLE).ok().as_deref())?;
    let limit = thread::available_parallelism()?.get();
    stream::iter(catalogs)
        .map(Ok)
        .try_for_each(async |(path, before, mut catalog)| {
            let selected = catalog
                .iter_mut()
                .filter(|(key, _)| keys.is_empty() || keys.iter().any(|wanted| wanted.as_str() == key.get()))
                .map(|(key, row)| {
                    let missing = || format!("{}: image `{key}` needs an OCI reference", path.display());
                    let setting = row.as_value_mut().ok_or_else(missing)?;
                    let source = setting.as_str().ok_or_else(missing)?;
                    let parse = |text: &str| text.parse::<Reference>().map_err(|error| format!("{}: image `{key}`: {error}", path.display()));
                    let parsed = parse(source)?;
                    let (tagged, reference) = match source.split_once('@') {
                        Some((tagged, _)) => (tagged.to_owned(), parse(tagged)?),
                        None => (source.to_owned(), parsed),
                    };
                    Ok::<_, Box<dyn Error>>((setting, tagged, reference))
                })
                .collect::<Result<Vec<_>, _>>()?;
            stream::iter(selected)
                .map(async |(setting, tagged, reference)| {
                    let digest = client.digest(&reference).await?;
                    files::substitute(setting, &format!("{tagged}@{digest}"));
                    Ok::<(), Box<dyn Error>>(())
                })
                .buffer_unordered(limit)
                .try_collect::<()>()
                .await?;
            let pinned = catalog.to_string();
            (pinned != before).then(|| files::write(&path, &pinned)).transpose()?;
            Ok(())
        })
        .await
}
