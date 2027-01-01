use core::{iter, slice};
use std::collections::{BTreeMap, BTreeSet};
use std::ffi::OsStr;
use std::path::{Path, PathBuf};
use std::process::Command;

use futures::future::join_all;
use globset::GlobBuilder;
use itertools::Itertools;
use serde::Deserialize;
use serde_json::{Deserializer, Map, Value};
use tempfile::TempDir;
use walkdir::WalkDir;
use zirbana::app::App;
use zirbana_filesystem::existing;

use super::{Workspace, diagnostic};
use crate::csharp::{LAYOUT, declared_files};
use crate::errors::{ProjectError, blocking, inaccessible, refused};
use crate::protobuf::Protos;
use crate::reader::{Language, Reader};

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Deserialize)]
#[serde(rename_all = "PascalCase")]
struct Evaluation<Evaluated = Properties> {
    properties: Evaluated,
    #[serde(default)]
    items: Items,
}

#[derive(Deserialize)]
struct ProtoCompiler {
    #[serde(rename = "Protobuf_ProtocFullPath")]
    program: PathBuf,
    #[serde(rename = "gRPC_PluginFullPath")]
    plugin: PathBuf,
}

#[derive(Deserialize)]
struct Properties {
    #[serde(rename = "TargetFramework")]
    framework: String,
    #[serde(rename = "TargetFrameworks")]
    frameworks: String,
    #[serde(default, rename = "ProjectAssetsFile")]
    assets: PathBuf,
}

#[derive(Default, Deserialize)]
#[serde(default, rename_all = "PascalCase")]
struct Items {
    compile: Vec<CompileItem>,
    #[serde(rename = "MSBuildItemGlob")]
    globs: Vec<CompileGlob>,
    #[serde(rename = "_RestoreGraphEntry")]
    references: Vec<Reference>,
}

impl Items {
    fn compiles(&self, folder: &Path, file: &Path) -> bool {
        let is_listed = self.compile.iter().any(|item| item.full_path.normalize_lexically().is_ok_and(|item| item == file));
        is_listed
            || match fs_err::canonicalize(file) {
                Ok(actual) => self.compile.iter().any(|item| fs_err::canonicalize(&item.full_path).is_ok_and(|item| item == actual)),
                Err(_) => self.globs.iter().any(|glob| glob.includes(folder, file)),
            }
    }

    fn has_library(&self, project: &Path, framework: &str, restored: &Restoration) -> bool {
        const ASSEMBLY: &str = "Zirbana.dll";
        let mut own = self.references.iter().filter(|reference| reference.is_dependency() && reference.holder == project && reference.framework == framework);
        match restored.targets.get(framework) {
            Some(libraries) => own.any(Reference::is_library) || libraries.values().flat_map(|library| library.compile.keys()).any(|file| Path::new(file).ends_with(ASSEMBLY)),
            None => {
                let bringing = self.bringing();
                own.any(|reference| reference.brings_library(&bringing))
            }
        }
    }

    fn bringing(&self) -> BTreeSet<&Path> {
        let builds = self.references.iter().filter(|reference| reference.is_dependency()).into_group_map_by(|reference| (reference.holder.as_path(), &reference.framework));
        let brought = |known: &BTreeSet<&Path>| {
            let builds = builds.iter().map(|((project, _), own)| (*project, own.iter().any(|reference| reference.is_passed_on() && reference.brings_library(known))));
            let projects = builds.into_grouping_map().fold(true, |brings, _, build| brings && build);
            projects.into_iter().filter_map(|(project, brings)| brings.then_some(project)).collect::<BTreeSet<_>>()
        };
        iter::successors(Some(BTreeSet::new()), |known| Some(brought(known)).filter(|next| next != known)).last().unwrap_or_default()
    }
}

#[derive(Deserialize)]
#[serde(rename_all = "PascalCase")]
struct Reference {
    #[serde(rename = "ProjectUniqueName")]
    holder: PathBuf,
    #[serde(default, rename = "TargetFrameworks", alias = "TargetFramework")]
    framework: String,
    #[serde(default)]
    id: String,
    #[serde(default, rename = "ProjectPath")]
    project: PathBuf,
    #[serde(default)]
    private_assets: String,
}

impl Reference {
    fn is_dependency(&self) -> bool { self.holder != self.project && !self.framework.is_empty() }
    fn brings_library(&self, bringing: &BTreeSet<&Path>) -> bool { self.is_library() || bringing.contains(self.project.as_path()) }

    fn is_library(&self) -> bool {
        const LIBRARIES: [&str; 2] = [LAYOUT.library, "Zirbana.Engine"];
        let name = self.project.file_stem().and_then(OsStr::to_str).unwrap_or(&self.id);
        LIBRARIES.iter().any(|library| name.eq_ignore_ascii_case(library))
    }

    fn is_passed_on(&self) -> bool { !self.private_assets.split(';').any(|asset| ["all", "compile"].iter().any(|kind| asset.trim().eq_ignore_ascii_case(kind))) }
}

#[derive(Default, Deserialize)]
struct Restoration {
    targets: BTreeMap<String, BTreeMap<String, RestoredLibrary>>,
}

impl Restoration {
    async fn read(assets: &Path) -> Result<Self, ProjectError> {
        let Some(text) = existing(fs_err::tokio::read(assets).await).map_err(inaccessible(assets))? else { return Ok(Self::default()) };
        serde_path_to_error::deserialize(&mut Deserializer::from_slice(&text)).map_err(|error| refused(assets, format_args!("holds no restored packages: {error}")))
    }
}

#[derive(Deserialize)]
struct RestoredLibrary {
    #[serde(default)]
    compile: Map<String, Value>,
}

#[derive(Deserialize)]
#[serde(rename_all = "PascalCase")]
struct CompileItem {
    full_path: PathBuf,
}

#[derive(Default, Deserialize)]
#[serde(default, rename_all = "PascalCase")]
struct CompileGlob {
    include: String,
    exclude: String,
    remove: String,
}

impl CompileGlob {
    fn includes(&self, folder: &Path, file: &Path) -> bool {
        let Ok(file) = &file.normalize_lexically() else { return false };
        let matches = |patterns: &String| {
            patterns.split(';').map(str::trim).filter(|pattern| !pattern.is_empty()).any(|pattern| {
                let pattern = globset::escape(&pattern.replace('\\', "/")).replace("[*]", "*").replace("[?]", "?");
                let glob = folder.to_str().and_then(|folder| Path::new(&globset::escape(folder)).join(pattern).normalize_lexically().ok());
                let glob = glob.as_deref().and_then(Path::to_str).map(|glob| GlobBuilder::new(glob).literal_separator(true).case_insensitive(true).build());
                glob.is_some_and(|glob| glob.is_ok_and(|glob| glob.compile_matcher().is_match(file)))
            })
        };
        matches(&self.include) && ![&self.exclude, &self.remove].into_iter().any(matches)
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

// --- [PROJECTS]

pub(super) async fn locate(workspace: &Workspace<'_>, project: &Path, environment: &[(&str, String)], app: &App) -> Result<Reader, ProjectError> {
    let is_project = fs_err::tokio::metadata(project).await.map_err(inaccessible(project))?.is_file() && project.extension().is_some_and(|ext| ext.eq_ignore_ascii_case("csproj"));
    is_project.then_some(()).ok_or_else(|| refused(project, "is no C# project file. Name the `.csproj` itself"))?;
    let folder = project.parent().unwrap_or(project);
    let files = declared_files(folder, app).collect_vec();
    let evaluated = evaluate(workspace, project, None, environment).await?;
    let frameworks = evaluated.properties.frameworks.split(';').map(str::trim).filter(|name| !name.is_empty() && evaluated.properties.framework.trim().is_empty());
    let evaluations = join_all(frameworks.unique().map(|name| evaluate(workspace, project, Some(name), environment))).await.into_iter().collect::<Result<Vec<_>, _>>()?;
    let evaluations = if evaluations.is_empty() { slice::from_ref(&evaluated) } else { &evaluations };
    let excluded = evaluations.iter().find_map(|Evaluation { properties, items }| Some((files.iter().find(|file| !items.compiles(folder, file))?, &properties.framework)));
    excluded
        .map_or(Ok(()), |(file, framework)| Err(refused(project, format_args!("excludes `{}` from C# compilation {}", file.display(), diagnostic(environment, format_args!("for {framework}"))))))?;
    let restored = Restoration::read(&evaluated.properties.assets).await?;
    let is_referenced = evaluations.iter().all(|evaluation| evaluated.items.has_library(project, evaluation.properties.framework.trim(), &restored));
    Ok(Reader::within(folder, Language::CSharp, is_referenced.then(|| LAYOUT.library.to_owned())))
}

async fn evaluate(workspace: &Workspace<'_>, project: &Path, framework: Option<&str>, environment: &[(&str, String)]) -> Result<Evaluation, ProjectError> {
    let mut command = msbuild(project, framework);
    command.args(framework.is_none().then_some("-target:_GenerateRestoreGraph"));
    command.args(["-getProperty:TargetFramework,TargetFrameworks,ProjectAssetsFile", "-p:MSBuildProvideItemGlobs=Compile", "-getItem:Compile,MSBuildItemGlob,_RestoreGraphEntry"]);
    workspace.evaluate(command, project, "MSBuild", environment).await
}

fn msbuild(project: &Path, framework: Option<&str>) -> Command {
    let mut command = Command::new("dotnet");
    command.current_dir(project.parent().unwrap_or(project)).arg("msbuild").arg(project).env("DOTNET_NOLOGO", "1");
    command.args(["-nologo", "-nodeReuse:false", "-verbosity:quiet"]).args(framework.map(|framework| format!("-p:TargetFramework={framework}")));
    command
}

// --- [GRPC]

pub(crate) async fn compile_protos(workspace: &Workspace<'_>, project: &Path, protos: &Protos, environment: &[(&str, String)]) -> Result<Vec<(PathBuf, String)>, ProjectError> {
    const GRPC_PACKAGES: [&str; 3] = ["Google.Protobuf", "Grpc.Net.Client", "Grpc.Tools"];
    const OPTIONS: [&str; 5] =
        ["--descriptor_set_in=/dev/stdin", "--csharp_out=.", "--csharp_opt=base_namespace=,file_extension=.g.cs", "--grpc_out=.", "--grpc_opt=no_server,base_namespace=,file_suffix=Grpc.g.cs"];
    let mut restoring = msbuild(project, None);
    restoring.args(["-target:Restore", "-getProperty:TargetFramework,TargetFrameworks,ProjectAssetsFile"]);
    let Evaluation { properties: Properties { framework, frameworks, assets }, .. } = workspace.evaluate(restoring, project, "MSBuild", environment).await?;
    let framework = iter::once(framework.as_str()).chain(frameworks.split(';')).map(str::trim).find(|name| !name.is_empty()).unwrap_or_default();
    let restored = Restoration::read(&assets).await?;
    let packages = restored.targets.get(framework).into_iter().flat_map(BTreeMap::keys).filter_map(|library| library.split('/').next()).collect_vec();
    let missing = GRPC_PACKAGES.iter().filter(|needed| !packages.iter().any(|package| package.eq_ignore_ascii_case(needed))).map(|package| format!("`{package}`")).collect_vec();
    missing.is_empty().ok_or_else(|| refused(project, format_args!("needs {} among its packages, for the client of a gRPC process", missing.iter().format(" and "))))?;

    let mut resolving = msbuild(project, Some(framework));
    resolving.args(["-target:Protobuf_ResolvePlatform", "-getProperty:Protobuf_ProtocFullPath,gRPC_PluginFullPath"]);
    let Evaluation { properties: ProtoCompiler { program, plugin }, .. } = workspace.evaluate(resolving, project, "MSBuild", environment).await?;
    let output = TempDir::new().map_err(inaccessible(project))?;
    let mut compiling = Command::new(program);
    compiling.current_dir(output.path()).args(OPTIONS).args(&protos.sources).arg(format!("--plugin=protoc-gen-grpc={}", plugin.display()));
    workspace.run(compiling, &protos.descriptors.encode_to_vec(), project, "protoc", &[]).await?;
    let reading = move || {
        let files = WalkDir::new(output.path()).sort_by_file_name().into_iter().filter_ok(|entry| entry.file_type().is_file()).map(|entry| {
            let file = entry.map_err(|error| inaccessible(output.path())(error.into()))?.into_path();
            let text = fs_err::read_to_string(&file).map_err(inaccessible(&file))?;
            Ok((file.strip_prefix(output.path()).unwrap_or(&file).to_owned(), text))
        });
        files.collect()
    };
    blocking(project, reading).await
}
