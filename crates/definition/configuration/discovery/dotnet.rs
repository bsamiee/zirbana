use core::iter;
use std::path::{Path, PathBuf};
use std::process::Command;

use futures::future::join_all;
use globset::GlobBuilder;
use itertools::Itertools;
use serde::Deserialize;
use zirbana_filesystem::existing;

use super::{GeneratedFile, Library, Target, Workspace};
use crate::errors::{ProjectError, inaccessible, refused};

// --- [VALUES] --------------------------------------------------------------------------

const FILE: &str = "zirbana/Zirbana.g.cs";
const LIBRARIES: [&str; 2] = ["Zirbana", "Zirbana.Engine"];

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

#[derive(Deserialize)]
#[serde(rename_all = "PascalCase")]
struct Items {
    #[serde(default)]
    compile: Vec<CompileItem>,
    #[serde(default, rename = "MSBuildItemGlob")]
    globs: Vec<CompileGlob>,
    #[serde(default, rename = "PackageReference")]
    packages: Vec<Reference>,
    #[serde(default, rename = "ProjectReference")]
    projects: Vec<Reference>,
}

impl Items {
    fn references_library(&self) -> bool {
        let mut names = iter::chain(self.packages.iter().map(|package| &package.identity), self.projects.iter().map(|project| &project.filename));
        names.any(|name| LIBRARIES.iter().any(|library| name.eq_ignore_ascii_case(library)))
    }
}

#[derive(Deserialize)]
#[serde(rename_all = "PascalCase")]
struct Reference {
    identity: String,
    filename: String,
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

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(super) async fn locate(workspace: &Workspace<'_>, project: &Path, environment: &[(&str, &str)]) -> Result<GeneratedFile, ProjectError> {
    let is_project = fs_err::tokio::metadata(project).await.map_err(inaccessible(project))?.is_file() && project.extension().is_some_and(|ext| ext.eq_ignore_ascii_case("csproj"));
    is_project.then_some(()).ok_or_else(|| refused(project, "is no C# project file. Name the `.csproj` itself"))?;
    let folder = project.parent().filter(|path| !path.as_os_str().is_empty()).unwrap_or_else(|| Path::new("."));
    let path = folder.join(FILE);
    let actual = existing(fs_err::tokio::canonicalize(&path).await).map_err(inaccessible(&path))?;

    let evaluated = evaluate(workspace, folder, project, None, environment).await?;
    let frameworks = evaluated.properties.frameworks.split(';').map(str::trim).filter(|name| !name.is_empty() && evaluated.properties.framework.trim().is_empty());
    let evaluations = join_all(frameworks.unique().map(|name| evaluate(workspace, folder, project, Some(name), environment))).await;
    let mut referenced_everywhere = true;
    for evaluation in evaluations.is_empty().then_some(Ok(evaluated)).into_iter().chain(evaluations) {
        let evaluation = evaluation?;
        compiles(&evaluation, folder, &path, actual.as_deref())
            .await
            .then_some(())
            .ok_or_else(|| refused(project, format_args!("excludes `{}` from C# compilation for {}", path.display(), evaluation.properties.framework)))?;
        referenced_everywhere &= evaluation.items.references_library();
    }
    let library = if referenced_everywhere { Library::Referenced } else { Library::Embedded };
    Ok(GeneratedFile { path, target: Target::CSharp { library } })
}

async fn evaluate(workspace: &Workspace<'_>, folder: &Path, project: &Path, framework: Option<&str>, environment: &[(&str, &str)]) -> Result<Evaluation, ProjectError> {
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
    workspace.evaluate(command, project, "MSBuild", environment).await
}

async fn compiles(Evaluation { items, .. }: &Evaluation, folder: &Path, path: &Path, actual: Option<&Path>) -> bool {
    let matches = |list: &str| {
        list.split(';').map(str::trim).filter(|pattern| !pattern.is_empty()).any(|pattern| {
            let spec = PathBuf::from(escape_pattern(&pattern.replace('\\', "/")));
            let glob = spec.normalize_lexically().ok().or_else(|| Path::new(&globset::escape(folder.to_str()?)).join(&spec).normalize_lexically().ok());
            let matcher = glob.as_deref().and_then(Path::to_str).and_then(|glob| GlobBuilder::new(glob).literal_separator(true).case_insensitive(true).build().ok()).map(|glob| glob.compile_matcher());
            let absolute = glob.as_deref().is_some_and(Path::is_absolute);
            let candidates = if absolute { [Some(path), actual] } else { [Some(Path::new(FILE)), None] };
            matcher.is_some_and(|matcher| candidates.into_iter().flatten().any(|candidate| matcher.is_match(candidate)))
        })
    };
    let globbed = items.globs.iter().any(|glob| matches(&glob.include) && !matches(&glob.exclude) && !matches(&glob.remove));
    if actual.is_none() && globbed || items.compile.iter().any(|item| item.full_path.normalize_lexically().is_ok_and(|item| item == path)) {
        return true;
    }
    for item in items.compile.iter().filter(|_| actual.is_some()) {
        if fs_err::tokio::canonicalize(&item.full_path).await.ok().as_deref() == actual {
            return true;
        }
    }
    false
}

fn escape_pattern(pattern: &str) -> String {
    pattern
        .split_inclusive(['*', '?'])
        .map(|part| match part.split_at_checked(part.len().saturating_sub(1)) {
            Some((literal, wildcard @ ("*" | "?"))) => format!("{}{wildcard}", globset::escape(literal)),
            _ => globset::escape(part),
        })
        .collect()
}
