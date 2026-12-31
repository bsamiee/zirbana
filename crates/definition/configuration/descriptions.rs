use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::process::Command;

use futures::future::join_all;
use itertools::Itertools;
use nonempty_collections::NEVec;
use serde_json::Value;
use zirbana::app::App;
use zirbana::app::api::Api;
use zirbana::decoding::read;
use zirbana::names::VariableName;
use zirbana::reference::ProcessReference;
use zirbana_filesystem::{existing, replace};

use crate::discovery::{SourceTree, Workspace, build_secrets, relative};
use crate::errors::{ProjectError, blocking, inaccessible};
use crate::openapi::{Description, Documents, Omission};
use crate::protobuf::Protos;
use crate::reader::Reader;

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug)]
pub struct Interface {
    pub digest: String,
    pub(crate) calls: Calls,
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
    pub async fn interfaces<'app>(&self, apps: impl IntoIterator<Item = &'app App>) -> Vec<(ProcessReference, Result<Interface, ProjectError>)> {
        let reading = described(apps).map(async |(process, folder, api)| {
            let folder = self.root.join(folder);
            let interface = blocking(self.root, move || Interface::read(&folder, &api)).await;
            (process, interface.map_err(|error| error.within(self.root)))
        });
        join_all(reading).await
    }

    pub async fn refresh_interfaces<'app>(
        &self,
        apps: impl IntoIterator<Item = &'app App>,
        variables: impl Fn(&ProcessReference) -> Variables,
    ) -> Vec<(ProcessReference, Result<Option<PathBuf>, ProjectError>)> {
        let workspace = &self.workspace(self.root.to_owned());
        let printed = described(apps).filter_map(|(process, folder, api)| if let Api::Openapi { document, print: Some(command) } = api { Some((process, folder, document, command)) } else { None });
        let printing = printed.map(async |(process, folder, document, command)| {
            let (folder, Variables { supplied, missing }) = (workspace.root.join(folder), variables(&process));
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

    pub async fn stubs<'app, 'secret>(
        &self,
        readers: &[(&'app App, &Reader)],
        interfaces: &[(ProcessReference, Interface)],
        secret: impl Fn(&App, &VariableName) -> Option<&'secret str>,
    ) -> Vec<(&'app App, ProcessReference, Result<Vec<(PathBuf, String)>, ProjectError>)> {
        let workspace = &self.workspace(self.root.to_owned());
        let called = readers.iter().flat_map(|&(app, reader)| {
            let protos = interfaces.iter().filter_map(|(process, interface)| if let Calls::Grpc(protos) = &interface.calls { Some((process, protos)) } else { None });
            protos.filter(move |(process, _)| app.calls(process)).map(move |(process, protos)| (app, reader, process, protos))
        });
        let generating = called.map(async |(app, reader, process, protos)| {
            let project = &workspace.root.join(app.source.base().map_or_else(|| folder(app), |base| base.package().path.to_path_buf()));
            let stubs = async { workspace.stubs(project, reader, protos, &build_secrets(app, project, &secret)?).await };
            (app, process.clone(), stubs.await.map_err(|error| error.within(&workspace.root).of(app.id.name())))
        });
        join_all(generating).await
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

impl Interface {
    pub fn omissions(&self) -> &[Omission] { if let Calls::OpenApi(description) = &self.calls { &description.omissions } else { &[] } }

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
}

pub(crate) fn described<'app>(apps: impl IntoIterator<Item = &'app App>) -> impl Iterator<Item = (ProcessReference, PathBuf, Api)> {
    apps.into_iter().flat_map(|app| app.processes().filter_map(move |(name, process)| Some((ProcessReference { app: app.id.clone(), process: name.clone() }, folder(app), process.api.clone()?))))
}

fn folder(app: &App) -> PathBuf { app.source.folder().map_or_else(PathBuf::new, |folder| folder.to_path_buf()) }
