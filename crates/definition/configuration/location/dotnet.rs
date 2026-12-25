use core::iter;
use std::path::{Path, PathBuf};
use std::process::Command;

use futures::future::join_all;
use futures::stream::{self, StreamExt};
use globset::GlobBuilder;
use itertools::Itertools;
use serde::Deserialize;
use zirbana_filesystem::existing;

use super::{GeneratedFile, Library, ProjectError, Target, Workspace, refused, unread};

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Deserialize)]
#[serde(rename_all = "PascalCase")]
struct Evaluation {
    properties: Properties,
    items: Items,
}

#[derive(Deserialize)]
struct Properties {
    #[serde(rename = "TargetFramework")]
    framework: String,
    #[serde(rename = "TargetFrameworks")]
    frameworks: String,
}

#[derive(Default, Deserialize)]
#[serde(default, rename_all = "PascalCase")]
struct Items {
    compile: Vec<Item>,
    #[serde(rename = "MSBuildItemGlob")]
    globs: Vec<Glob>,
    package_reference: Vec<Item>,
    project_reference: Vec<Item>,
}

#[derive(Deserialize)]
#[serde(rename_all = "PascalCase")]
struct Item {
    identity: String,
    filename: String,
    full_path: PathBuf,
}

#[derive(Default, Deserialize)]
#[serde(default, rename_all = "PascalCase")]
struct Glob {
    include: String,
    exclude: String,
    remove: String,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(super) async fn locate(workspace: &Workspace<'_>, project: &Path) -> Result<GeneratedFile, ProjectError> {
    let is_project = fs_err::tokio::metadata(project).await.map_err(unread(project))?.is_file() && project.extension().is_some_and(|ext| ext.eq_ignore_ascii_case("csproj"));
    is_project.ok_or_else(|| refused(project, "is no C# project file. Name the `.csproj` itself"))?;
    let folder = project.parent().unwrap_or(project);
    let path = folder.join("zirbana/Zirbana.g.cs");
    let actual = existing(fs_err::tokio::canonicalize(&path).await).map_err(unread(&path))?;
    let shared = async |Evaluation { properties, items }: &Evaluation| {
        let is_compiled = compiles(items, folder, &path, actual.as_deref()).await;
        is_compiled.ok_or_else(|| refused(project, format_args!("excludes `{}` from C# compilation for {}", path.display(), properties.framework)))?;
        let mut named = iter::chain(items.package_reference.iter().map(|package| &package.identity), items.project_reference.iter().map(|reference| &reference.filename));
        let is_shared = named.any(|name| ["Zirbana", "Zirbana.Engine"].iter().any(|known| name.eq_ignore_ascii_case(known)));
        Ok::<_, ProjectError>(if is_shared { Library::Referenced } else { Library::Embedded })
    };

    let evaluated = evaluate(workspace, folder, project, None).await?;
    let Properties { framework, frameworks } = &evaluated.properties;
    let frameworks = frameworks.split(';').map(str::trim).filter(|name| !name.is_empty() && framework.trim().is_empty()).unique().collect_vec();
    let libraries = match frameworks.as_slice() {
        [] => vec![shared(&evaluated).await],
        names => join_all(names.iter().map(async |&name| shared(&evaluate(workspace, folder, project, Some(name)).await?).await)).await,
    };
    let library = libraries.into_iter().process_results(|held| held.min())?.unwrap_or(Library::Embedded);
    Ok(GeneratedFile { path, target: Target::CSharp { library } })
}

async fn evaluate(workspace: &Workspace<'_>, folder: &Path, project: &Path, framework: Option<&str>) -> Result<Evaluation, ProjectError> {
    let mut command = Command::new("dotnet");
    command
        .current_dir(folder)
        .arg("msbuild")
        .arg(project)
        .env("DOTNET_NOLOGO", "1")
        .args([
            "-nologo",
            "-nodeReuse:false",
            "-verbosity:quiet",
            "-getProperty:TargetFramework,TargetFrameworks",
            "-p:MSBuildProvideItemGlobs=Compile",
            "-getItem:Compile,MSBuildItemGlob,PackageReference,ProjectReference",
        ])
        .args(framework.map(|framework| format!("-p:TargetFramework={framework}")));
    workspace.evaluated(command, project, "MSBuild").await
}

async fn compiles(Items { compile, globs, .. }: &Items, folder: &Path, path: &Path, actual: Option<&Path>) -> bool {
    let path = &path.components().collect::<PathBuf>();
    let matches = |list: &str| {
        list.split(';').map(str::trim).filter(|pattern| !pattern.is_empty()).any(|pattern| {
            let pattern = globset::escape(&pattern.replace('\\', "/")).replace("[*]", "*").replace("[?]", "?");
            let glob = folder.to_str().and_then(|folder| Path::new(&globset::escape(folder)).join(pattern).normalize_lexically().ok());
            let glob = glob.and_then(|glob| GlobBuilder::new(glob.to_str()?).literal_separator(true).case_insensitive(true).build().ok());
            glob.is_some_and(|glob| glob.compile_matcher().is_match(path))
        })
    };
    match actual {
        Some(actual) => stream::iter(compile).any(async |item| fs_err::tokio::canonicalize(&item.full_path).await.is_ok_and(|held| held == actual)).await,
        None => {
            globs.iter().any(|glob| matches(&glob.include) && !matches(&glob.exclude) && !matches(&glob.remove))
                || compile.iter().any(|item| item.full_path.normalize_lexically().is_ok_and(|item| item == *path))
        }
    }
}
