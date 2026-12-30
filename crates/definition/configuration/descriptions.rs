use std::collections::{BTreeMap, BTreeSet};
use std::ffi::OsStr;
use std::io;
use std::path::{Path, PathBuf};
use std::process::Command;

use futures::{StreamExt, stream};
use nonempty_collections::NEVec;
use serde_json::Value;
use tokio::task::spawn_blocking;
use walkdir::WalkDir;
use zirbana::app::App;
use zirbana::app::api::Api;
use zirbana::decoding::read;
use zirbana::names::VariableName;
use zirbana::reference::ProcessReference;
use zirbana_filesystem::{existing, replace};

use crate::discovery::{SourceTree, Workspace, build_secrets, relative};
use crate::errors::{ProjectError, inaccessible, refused};
use crate::openapi::{Description, DocumentError, Documents, Omission};
use crate::protobuf::{ProtoError, Protos};
use crate::reader::Reader;

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq)]
pub struct Interface {
    pub calls: Calls,
    pub digest: String,
}

#[derive(Debug, Clone, PartialEq)]
pub enum Calls {
    OpenApi(Description),
    Grpc(Protos),
}

#[derive(Debug, Clone, Default)]
pub struct Variables {
    pub supplied: BTreeMap<String, String>,
    pub missing: BTreeSet<String>,
}

#[derive(Debug, thiserror::Error)]
#[non_exhaustive]
pub enum InterfaceError {
    #[error(transparent)]
    Document(#[from] DocumentError),
    #[error("`{}` describes no gRPC service", folder.display())]
    Protos { folder: PathBuf, source: ProtoError },
    #[error(transparent)]
    Project(#[from] ProjectError),
}

// --- [OPERATIONS] ----------------------------------------------------------------------

impl SourceTree<'_> {
    pub async fn interfaces<'app>(&self, apps: impl IntoIterator<Item = &'app App>) -> Vec<(ProcessReference, Result<Interface, InterfaceError>)> {
        let reading = stream::iter(described(apps)).map(async |(process, folder, api)| {
            let folder = self.root.join(folder);
            let reading = spawn_blocking(move || Interface::read(&folder, &api)).await;
            (process, reading.unwrap_or_else(|stopped| Err(inaccessible(self.root)(io::Error::other(stopped)).into())))
        });
        reading.buffered(self.bound()).collect().await
    }

    pub async fn refresh_interfaces<'app>(
        &self,
        apps: impl IntoIterator<Item = &'app App>,
        variables: impl Fn(&ProcessReference) -> Variables,
    ) -> Vec<(ProcessReference, Result<Option<PathBuf>, ProjectError>)> {
        let workspace = &self.workspace(self.root.to_owned());
        let printed = described(apps).filter_map(|(process, folder, api)| if let Api::Openapi { document, print: Some(command) } = api { Some((process, folder, document, command)) } else { None });
        let printing = stream::iter(printed).map(async |(process, folder, document, command)| {
            let folder = workspace.root.join(folder);
            let (document, Variables { supplied, missing }) = (folder.join(&*document), variables(&process));
            let printed = workspace.printed(&folder, &document, &command, &supplied).await;
            let explained = |source| if missing.is_empty() { source } else { ProjectError::Unprinted { document, missing, source: Box::new(source) } };
            (process, printed.map_err(|error| explained(error).within(&workspace.root)))
        });
        printing.buffered(self.bound()).collect().await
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
        let generating = stream::iter(called).map(async |(app, reader, process, protos)| {
            let project = &workspace.root.join(project(app));
            let stubs = async { workspace.stubs(project, reader, protos, &build_secrets(app, project, &secret)?).await };
            (app, process.clone(), stubs.await.map_err(|error| error.within(&workspace.root)))
        });
        generating.buffered(self.bound()).collect().await
    }
}

impl Workspace<'_> {
    async fn printed(&self, folder: &Path, document: &Path, command: &NEVec<String>, variables: &BTreeMap<String, String>) -> Result<Option<PathBuf>, ProjectError> {
        let (program, arguments) = command.split_first();
        let mut program = Command::new(program);
        program.args(arguments).current_dir(folder).envs(variables);
        let printed = self.evaluate::<Value>(program, document, "its `print` command", &[]).await?;
        let (root, file) = (self.root.clone(), document.to_owned());
        let replacing = spawn_blocking(move || {
            let inside = relative(&fs_err::canonicalize(&root).map_err(inaccessible(&root))?, &file)?;
            let present = existing(fs_err::read(&file)).map_err(inaccessible(&file))?.and_then(|bytes| read::<Value>(&bytes).ok());
            let is_changed = present.as_ref() != Some(&printed);
            is_changed.then(|| replace(&file, None, format!("{printed:#}\n").as_bytes()).map_err(inaccessible(&file))).transpose().map(|written| written.map(|()| inside))
        });
        replacing.await.unwrap_or_else(|stopped| Err(inaccessible(document)(io::Error::other(stopped))))
    }
}

impl Interface {
    #[must_use]
    pub fn omissions(&self) -> &[Omission] {
        match &self.calls {
            Calls::OpenApi(description) => &description.omissions,
            Calls::Grpc(_) => &[],
        }
    }

    fn read(folder: &Path, api: &Api) -> Result<Self, InterfaceError> {
        match api {
            Api::Openapi { document, .. } => {
                let documents = Documents::read(document, |path| existing(fs_err::read(folder.join(path))).map_err(|source| InterfaceError::from(inaccessible(&folder.join(path))(source))))?;
                Ok(Self { calls: Calls::OpenApi(Description::from(&documents)), digest: documents.digest() })
            }
            Api::Grpc { protos } => {
                let folder = folder.join(&**protos);
                let files = WalkDir::new(&folder).sort_by_file_name().into_iter().filter_map(|entry| match entry {
                    Ok(entry) if entry.file_type().is_file() && entry.path().extension().is_some_and(|extension| extension == "proto") => Some(source(&folder, entry.path())),
                    Ok(_) => None,
                    Err(error) => Some(Err(inaccessible(&folder)(error.into()))),
                });
                let protos = Protos::compile(files.collect::<Result<_, _>>()?).map_err(|source| InterfaceError::Protos { folder, source })?;
                let digest = protos.digest().to_owned();
                Ok(Self { calls: Calls::Grpc(protos), digest })
            }
        }
    }
}

pub(crate) fn described<'app>(apps: impl IntoIterator<Item = &'app App>) -> impl Iterator<Item = (ProcessReference, PathBuf, Api)> {
    apps.into_iter().flat_map(|app| {
        let folder = folder(app);
        app.processes().filter_map(move |(name, process)| Some((ProcessReference { app: app.id.clone(), process: name.clone() }, folder.clone(), process.api.clone()?)))
    })
}

fn project(app: &App) -> PathBuf { app.source.base().map_or_else(|| folder(app), |base| base.package().path.to_path_buf()) }

fn folder(app: &App) -> PathBuf { app.source.folder().map_or_else(PathBuf::new, |folder| folder.to_path_buf()) }

fn source(folder: &Path, file: &Path) -> Result<(String, String), ProjectError> {
    let parts = file.strip_prefix(folder).unwrap_or(file).iter().map(OsStr::to_str).collect::<Option<Vec<_>>>();
    let name = parts.ok_or_else(|| refused(file, "has a name outside Unicode, which no `import` can state"))?.join("/");
    fs_err::read_to_string(file).map(|text| (name, text)).map_err(inaccessible(file))
}
