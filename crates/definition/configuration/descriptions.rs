use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::process::Command;

use futures::future::join_all;
use itertools::Itertools;
use nonempty_collections::NEVec;
use serde_json::Value;
use zirbana::app::{App, api::Api};
use zirbana::decoding::read;
use zirbana::reference::ProcessReference;
use zirbana_filesystem::{existing, replace};

use crate::discovery::{SourceTree, Workspace, relative};
use crate::errors::{ProjectError, blocking, inaccessible};
use crate::openapi::{Description, Documents, Omission};
use crate::protobuf::Protos;

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug)]
pub struct Interface {
    pub digest: String,
    pub(crate) calls: Calls,
}

impl Interface {
    fn read(folder: &Path, api: &Api) -> Result<Self, ProjectError> {
        Ok(match api {
            Api::Openapi { document, .. } => {
                let documents = Documents::read(folder, document)?;
                Self { digest: documents.digest(), calls: Calls::OpenApi(Description::from(&documents)) }
            }
            Api::Grpc { protos } => {
                let protos = Protos::compile(&folder.join(&**protos))?;
                Self { digest: protos.digest.clone(), calls: Calls::Grpc(protos) }
            }
        })
    }

    pub fn omissions(&self) -> &[Omission] { if let Calls::OpenApi(description) = &self.calls { &description.omissions } else { &[] } }
}

#[derive(Debug)]
pub(crate) enum Calls {
    OpenApi(Description),
    Grpc(Protos),
}

#[derive(Debug, Clone, Default)]
pub struct Variables {
    pub supplied: BTreeMap<String, String>,
    pub missing: BTreeSet<String>,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

impl SourceTree<'_> {
    pub async fn interfaces(&self, is_read: impl Fn(&ProcessReference) -> bool) -> Vec<(ProcessReference, Result<Interface, ProjectError>)> {
        let reading = self.described().filter(|(process, ..)| is_read(process)).map(async |(process, folder, api)| {
            let folder = self.root.join(folder);
            let interface = blocking(self.root, move || Interface::read(&folder, &api)).await;
            (process, interface.map_err(|error| error.within(self.root)))
        });
        join_all(reading).await
    }

    pub async fn refresh_interfaces(&self, variables: impl Fn(&ProcessReference) -> Option<Variables>) -> Vec<(ProcessReference, Result<Option<PathBuf>, ProjectError>)> {
        let workspace = &self.workspace(self.root.to_owned());
        let printed = self.described().filter_map(|(process, folder, api)| {
            let Api::Openapi { document, print: Some(command) } = api else { return None };
            Some((variables(&process)?, process, workspace.root.join(folder), document, command))
        });
        let printing = printed.map(async |(Variables { supplied, missing }, process, folder, document, command)| {
            let printed = workspace.printed(&folder, &folder.join(&*document), &command, &supplied).await;
            let absent = missing.iter().format_with(", ", |name, out| out(&format_args!("`{name}`"))).to_string();
            let advice = match absent.as_str() {
                "" => String::new(),
                absent => format!(". The command ran without {absent}. Secrets have to be set, and connections exist once the services of the app run"),
            };
            let explained = |error: ProjectError| ProjectError { reason: format!("{}. The document stays as it was{advice}", error.reason), ..error };
            (process, printed.map_err(|error| explained(error).within(&workspace.root)))
        });
        join_all(printing).await
    }

    pub(crate) fn described(&self) -> impl Iterator<Item = (ProcessReference, PathBuf, Api)> {
        self.document.apps.iter().flat_map(App::processes).filter_map(|process| {
            let folder = process.app.source.folder().map_or_else(PathBuf::new, |folder| folder.to_path_buf());
            Some((process.reference(), folder, process.api.clone()?))
        })
    }
}

impl Workspace<'_> {
    async fn printed(&self, folder: &Path, document: &Path, command: &NEVec<String>, variables: &BTreeMap<String, String>) -> Result<Option<PathBuf>, ProjectError> {
        let (program, arguments) = command.split_first();
        let mut program = Command::new(program);
        program.args(arguments).current_dir(folder).envs(variables);
        let printed = self.evaluate::<Value>(program, document, "its `print` command", &[]).await?;
        let (root, file) = (self.root.clone(), document.to_owned());
        let replacing = move || {
            let inside = relative(&fs_err::canonicalize(&root).map_err(inaccessible(&root))?, &file)?;
            let present = existing(fs_err::read(&file)).map_err(inaccessible(&file))?.and_then(|bytes| read::<Value>(&bytes).ok());
            let is_changed = present.as_ref() != Some(&printed);
            is_changed.then(|| replace(&file, None, format!("{printed:#}\n").as_bytes()).map_err(inaccessible(&file)).map(|()| inside)).transpose()
        };
        blocking(document, replacing).await
    }
}
