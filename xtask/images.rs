use core::error::Error;
use std::env;
use std::io::ErrorKind;
use std::path::PathBuf;

use cargo_metadata::Metadata;
use futures::{StreamExt, TryStreamExt, stream};
use oci_spec::distribution::Reference;
use toml_edit::{DocumentMut, value};
use zirbana::registry::DOCKER_AUTH_CONFIG;
use zirbana_registry::{AuthConfig, Client};

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(crate) async fn pin(workspace: &Metadata, keys: &[String]) -> Result<(), Box<dyn Error>> {
    let client = Client::new(env::var(DOCKER_AUTH_CONFIG).map_or_else(|_| Ok(AuthConfig::default()), |text| text.parse()))?;
    let catalogs = workspace.workspace_packages().into_iter().map(|package| package.manifest_path.with_file_name("images.toml").into_std_path_buf());
    let catalogs = catalogs
        .filter_map(|path| match fs_err::read_to_string(&path) {
            Err(absent) if absent.kind() == ErrorKind::NotFound => None,
            read => Some(read.map_err(Box::<dyn Error>::from).and_then(|source| Ok((path, source.parse::<DocumentMut>()?)))),
        })
        .collect::<Result<Vec<(PathBuf, DocumentMut)>, _>>()?;
    if let Some(unknown) = keys.iter().find(|key| !catalogs.iter().any(|(_, catalog)| catalog.contains_key(key))) {
        return Err(format!("no images.toml names `{unknown}`").into());
    }
    stream::iter(catalogs)
        .map(Ok)
        .try_for_each(async |(path, mut catalog)| {
            let selected = catalog.iter().filter(|(key, _)| keys.is_empty() || keys.iter().any(|wanted| wanted == key));
            let images = selected.filter_map(|(key, image)| Some((key.to_owned(), image.as_str()?.split('@').next()?.to_owned()))).collect::<Vec<_>>();
            let pinned = stream::iter(images)
                .map(async |(key, tagged)| {
                    let digest = client.digest(&tagged.parse::<Reference>()?).await?;
                    Ok::<_, Box<dyn Error>>((key, format!("{tagged}@{digest}")))
                })
                .buffer_unordered(usize::MAX)
                .try_collect::<Vec<_>>()
                .await?;
            catalog.extend(pinned.into_iter().map(|(key, image)| (key, value(image))));
            Ok(fs_err::write(path, catalog.to_string())?)
        })
        .await
}
