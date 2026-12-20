use std::collections::{BTreeMap, HashMap, HashSet};
use std::io::ErrorKind;
use std::thread;

use cargo_metadata::Metadata;
use nonempty_collections::NEVec;
use oci_spec::distribution::Reference;
use secrecy::SecretString;
use tokio::runtime::Builder;
use zirbana_document::registry::DOCKER_AUTH_CONFIG;
use zirbana_image::registry::manifest::inspect_images;

use crate::artifacts;
use crate::error::{Unbumped, XtaskError};

pub(crate) fn bump(workspace: &Metadata) -> Result<(), XtaskError> {
    let platforms: Vec<String> = serde_json::from_value(workspace.workspace_metadata["image-platforms"].clone())?;
    let mut catalogs = BTreeMap::new();
    for package in workspace.workspace_packages() {
        let path = package.manifest_path.as_std_path().with_file_name("images.toml");
        let source = match fs_err::read_to_string(&path) {
            Err(error) if error.kind() == ErrorKind::NotFound => continue,
            result => result?,
        };
        let pins = toml::from_str::<BTreeMap<String, String>>(&source)?
            .into_iter()
            .map(|(image, pin)| {
                let (tagged, _) = pin.split_once('@').ok_or_else(|| XtaskError::Unpinned { path: path.clone(), image: image.clone() })?;
                let reference = tagged.parse::<Reference>().map_err(|source| XtaskError::Pin { path: path.clone(), image: image.clone(), source })?;
                Ok::<_, XtaskError>((image, (tagged.to_owned(), reference)))
            }).collect::<Result<BTreeMap<_, _>, _>>()?;
        catalogs.insert(path, pins);
    }
    let references = catalogs.values().flat_map(|pins| pins.values().map(|(_, reference)| reference));
    let credentials = std::env::var(DOCKER_AUTH_CONFIG).ok().map(SecretString::from);
    let inspected = Builder::new_current_thread().enable_all().build()?.block_on(inspect_images(references, credentials.as_ref(), thread::available_parallelism()?));
    let mut failures = Vec::new();
    let mut resolved = HashMap::new();
    for (reference, inspected) in inspected {
        let image = match inspected {
            Ok(image) => image,
            Err(error) => {
                failures.push(Unbumped::Registry(error));
                continue;
            }
        };
        for required in &platforms {
            let count = image.variants.iter().filter(|item| {
                let platform = &item.platform;
                let base = format!("{}/{}", platform.os(), platform.architecture());
                base == *required || platform.variant().as_ref().is_some_and(|variant| format!("{base}/{variant}") == *required)
            }).map(|variant| &variant.manifest).collect::<HashSet<_>>().len();
            if count != 1 {
                failures.push(Unbumped::Platform { reference: image.image.name.clone(), platform: required.clone(), count });
            }
        }
        resolved.insert(reference, image.image.digest);
    }
    if let Some(errors) = NEVec::try_from_vec(failures) {
        return Err(XtaskError::Unbumped(errors));
    }
    let files = catalogs.iter().map(|(path, pins)| {
        let values = pins.iter().map(|(image, (tag, reference))| (image, format!("{tag}@{}", resolved[reference]))).collect::<BTreeMap<_, _>>();
        toml::to_string(&values).map(|text| (path, text))
    }).collect::<Result<Vec<_>, _>>()?;
    files.into_iter().try_for_each(|(path, text)| artifacts::replace(path, &text).map_err(XtaskError::from))
}
