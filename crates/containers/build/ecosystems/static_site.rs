use std::path::{Path, PathBuf};

use crate::definition::{ImageDefinition, assemble, copy, literal_file};
use crate::ecosystems::{EcosystemError, IMAGES, join_within, normalize};

// --- [VALUES] --------------------------------------------------------------------------

pub(crate) const FILE_SERVER: &str = IMAGES.static_web_server;

pub(crate) const PUBLIC: &str = "/public";

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(crate) fn definition(folder: &Path, generated: Option<(&str, &str)>) -> Result<ImageDefinition, EcosystemError> {
    const RESOURCE: &str = "/resource";
    let folder = join_within("", &normalize(folder))?;
    let generated = generated
        .map(|(path, text)| {
            let path = PathBuf::from(join_within("", path)?);
            let relative = path.strip_prefix(&folder).ok().filter(|path| !path.as_os_str().is_empty()).ok_or_else(|| EcosystemError::Outside { path: path.clone() })?;
            let destination = Path::new(PUBLIC).join(relative);
            let written = literal_file(text, |delimiter| format!("COPY --chmod=0644 <<'{delimiter}' {RESOURCE}"));
            let destination = destination.to_str().ok_or_else(|| EcosystemError::NonUtf8 { path: destination.clone() })?;
            Ok::<_, EcosystemError>((format!("FROM scratch AS generated\n{written}"), copy("generated", RESOURCE, destination)))
        })
        .transpose()?;
    let output = copy("src", &folder, PUBLIC);
    let (stage, output) = match generated {
        Some((stage, written)) => (Some(stage), format!("{output}\n{written}")),
        None => (None, output),
    };
    Ok(ImageDefinition::new(assemble(stage, FILE_SERVER, output), Vec::new(), vec![FILE_SERVER.to_owned()]))
}
