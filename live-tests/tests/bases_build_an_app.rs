//! Trials 14 and 28 of `docs/ARCHITECTURE.md` section 09 for slice S8 of `docs/research/phase-07-plan.md`: the Dockerfile the catalog
//! generates for each base builds one app of a small workspace from its closure's paths alone, fetched by Git from the Git driver's `git
//! daemon` with no session, through one `Control.Solve` of `zirbana_drivers::docker::solve::solved` (slice S9), and the image runs that app,
//! its workspace package and the app's own file of decision 344 among what it reads, where `pnpm deploy` of pnpm 12.23.0 yields a runnable
//! app (trial 14). Each image holds the id the solve answered, its revision, its snapshot's tree, and its rebuild hash as labels, and HEAD's
//! committer time as its creation (gap 04.9 row 06, `docs/DESIGN.md` sections 09.1 and 09.2), each read back from Docker.
//!
//! The closures of pnpm and Cargo are read by the catalog from each snapshot, and those of uv and .NET are the ones `uv export
//! --only-emit-local` and the project references give, which a container of their tool reads in a later slice. Each image is tagged
//! `zirbana-trial-bases:<case>` and removed by that name, and each snapshot's repository is served while its case runs. No base image is
//! pulled before a build, since the solve resolves each one itself (`image_builds_over_grpc`).

use core::iter;
use std::collections::BTreeMap;
use std::io;

use bollard::Docker;
use bollard::query_parameters::RemoveImageOptions;
use rstest::rstest;
use tempfile::TempDir;
use tokio::process::Command;
use zirbana_catalog::{Base, Build, Closure, ClosureError, Crate, Dotnet, Package, cargo, dockerfile, pnpm, rebuild};
use zirbana_drivers::docker::DriverError;
use zirbana_drivers::docker::solve::{App, Reach, solved};
use zirbana_drivers::git::{self, Unsnapped};

use crate::support::socket;

type Failure = Box<dyn core::error::Error>;

/// What a case's step fails at: a program or a file, Docker's API, a build, or the catalog's reading of a snapshot.
#[derive(Debug, thiserror::Error)]
pub(crate) enum Trial {
    #[error(transparent)]
    Io(#[from] io::Error),
    #[error(transparent)]
    Docker(#[from] bollard::errors::Error),
    #[error(transparent)]
    Build(#[from] DriverError),
    #[error(transparent)]
    Closure(#[from] ClosureError),
    #[error(transparent)]
    Pin(#[from] serde_path_to_error::Error<serde_json::Error>),
    #[error(transparent)]
    Snapshot(#[from] Unsnapped),
    #[error(transparent)]
    Hash(#[from] serde_json::Error),
}

/// A pnpm workspace whose app reads a workspace package, with a package it does not read.
pub(crate) const NODE: &[&str] = &[
    "package.json",
    "pnpm-workspace.yaml",
    "pnpm-lock.yaml",
    "apps/portfolio/package.json",
    "apps/portfolio/build.js",
    "packages/ui/package.json",
    "packages/ui/index.js",
    "packages/unrelated/package.json",
];

/// A uv workspace below the repository's root whose app reads a workspace package, with a package it does not read.
const PYTHON: &[&str] = &[
    "services/pyproject.toml",
    "services/.python-version",
    "services/uv.lock",
    "services/apps/ingest/pyproject.toml",
    "services/apps/ingest/src/ingest/__init__.py",
    "services/packages/lib/pyproject.toml",
    "services/packages/lib/src/lib/__init__.py",
    "services/packages/other/pyproject.toml",
];

/// A Cargo workspace whose app reads a member, with a member it does not read, whose sources the snapshot holds but no build copies.
const RUST: &[&str] =
    &["Cargo.toml", "Cargo.lock", "apps/tiler/Cargo.toml", "apps/tiler/src/main.rs", "crates/geo/Cargo.toml", "crates/geo/src/lib.rs", "crates/other/Cargo.toml", "crates/other/src/lib.rs"];

/// A .NET project referencing a library, with a library it does not reference, under one `Directory.Build.props`.
const DOTNET: &[&str] = &["Directory.Build.props", "apps/api/Api.csproj", "apps/api/Program.cs", "libs/Shared/Shared.csproj", "libs/Shared/Word.cs", "libs/Other/Other.csproj"];

/// Runs `program` with `arguments` in `folder`, and returns its standard output, or its status and standard error where it fails.
pub(crate) async fn ran(program: &str, folder: &std::path::Path, arguments: &[&str]) -> Result<String, Trial> {
    let output = Command::new(program).current_dir(folder).args(arguments).output().await?;
    let said = || format!("{program} {} ended with {}: {}", arguments.join(" "), output.status, String::from_utf8_lossy(&output.stderr));
    output.status.success().then(|| String::from_utf8_lossy(&output.stdout).trim_end().to_owned()).ok_or_else(|| io::Error::other(said()).into())
}

/// The daemon the `docker` program reaches.
async fn docker() -> Result<Docker, Trial> {
    let host = ran("docker", std::path::Path::new("."), &["context", "inspect", "--format", "{{.Endpoints.docker.Host}}"]).await?;
    Ok(Docker::connect_with_host(&host)?)
}

/// What an image states of its build: its id, its labels of the engine's (`docs/DESIGN.md` section 09.2), and its creation time in seconds.
pub(crate) type Stated = (String, BTreeMap<String, String>, i64);

/// Commits each of `files`, read from this case's folder beside this file, into a repository, writes its snapshot and serves it through the
/// Git driver, and builds the Dockerfile `generated` makes of the snapshot over gRPC on the daemon `reach` names, naming the image
/// `zirbana-trial-bases:<case>`; returns that tag and what the image must state, each value read by the Git program, the rebuild hash over the
/// tree id of each path the build reads.
pub(crate) async fn served(
    reach: Reach<'_>,
    case: &str,
    files: &[&str],
    generated: impl FnOnce(&BTreeMap<String, Vec<u8>>) -> Result<(String, Vec<String>), Trial>,
) -> Result<(String, Stated), Trial> {
    let root = TempDir::new()?;
    let repository = root.path().join("mono");
    let mut snapshot = BTreeMap::new();
    for path in files {
        let (from, file) = (std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/bases_build_an_app").join(case).join(path), repository.join(path));
        let bytes = fs_err::tokio::read(from).await?;
        fs_err::tokio::create_dir_all(file.parent().ok_or_else(|| io::Error::other("a path has a folder"))?).await?;
        fs_err::tokio::write(file, &bytes).await?;
        snapshot.insert((*path).to_owned(), bytes);
    }
    let (dockerfile, paths) = generated(&snapshot)?;
    ran("git", &repository, &["init", "--quiet"]).await?;
    ran("git", &repository, &["add", "--all"]).await?;
    ran("git", &repository, &["-c", "user.name=zirbana-trial", "-c", "user.email=trial@zirbana.invalid", "commit", "--quiet", "--message", "snapshot"]).await?;
    let taken = git::snapshot(repository.clone(), Vec::new()).await?;
    let (head, tree, epoch) =
        (ran("git", &repository, &["rev-parse", "HEAD"]).await?, ran("git", &repository, &["rev-parse", "HEAD:"]).await?, ran("git", &repository, &["log", "-1", "--format=%ct"]).await?);
    let mut trees = BTreeMap::new();
    for path in paths {
        let id = ran("git", &repository, &["rev-parse", &format!("HEAD:{path}")]).await?;
        trees.insert(path, id);
    }
    let (env, tag) = (BTreeMap::new(), format!("zirbana-trial-bases:{case}"));
    let rebuild = rebuild(&dockerfile, &env, &trees)?;
    let serving = git::served(&taken.repository).await?;
    let app = App { dockerfile: &dockerfile, snapshot: &taken, served: &serving, env: &env, rebuild: &rebuild, name: &tag };
    let id = solved(reach, &app).await?;
    let labels = BTreeMap::from([("org.opencontainers.image.revision", head), ("zirbana.build", rebuild), ("zirbana.tree", tree)]).into_iter().map(|(key, value)| (key.to_owned(), value)).collect();
    Ok((tag, (id, labels, epoch.parse().map_err(io::Error::other)?)))
}

/// What the image `tag` states of its build, read back from `docker`.
pub(crate) async fn stated(docker: &Docker, tag: &str) -> Result<Stated, Trial> {
    let inspected = docker.inspect_image(tag).await?;
    let labels = inspected.config.and_then(|config| config.labels).unwrap_or_default();
    let ours = labels.into_iter().filter(|(key, _)| key.starts_with("zirbana.") || key == "org.opencontainers.image.revision").collect();
    let unstated = |what: &str| io::Error::other(format!("Docker states no {what} of `{tag}`"));
    let created = inspected.created.ok_or_else(|| unstated("creation time"))?.parse::<jiff::Timestamp>().map_err(io::Error::other)?.as_second();
    Ok((inspected.id.ok_or_else(|| unstated("id"))?, ours, created))
}

/// What the image `tag` prints for `arguments`, with `tag` removed after it ran.
async fn printed(tag: &str, arguments: &[&str]) -> Result<String, Trial> {
    let printed = ran("docker", std::path::Path::new("."), &[&["run", "--rm", tag], arguments].concat()).await;
    docker().await?.remove_image(tag, Some(RemoveImageOptions { force: true, ..RemoveImageOptions::default() }), None).await?;
    printed
}

/// A package folder with nothing of its build stated.
pub(crate) fn package(folder: &str) -> Package { Package { folder: folder.to_owned(), build: None, cache: Vec::new(), env: BTreeMap::new() } }

/// A closure from its parts.
fn closure(root: &str, files: &[&str], manifests: &[&str], sources: &[&str]) -> Closure {
    let set = |paths: &[&str]| paths.iter().map(|path| (*path).to_owned()).collect();
    Closure { root: root.to_owned(), files: set(files), manifests: set(manifests), sources: set(sources) }
}

/// Each path a build of `closure` reads, which its rebuild hash covers.
pub(crate) fn paths(closure: &Closure) -> Vec<String> { iter::chain(&closure.files, &closure.manifests).chain(&closure.sources).cloned().collect() }

#[rstest]
#[case::node("node", NODE, &["dist/server.js"], "ui 1")]
#[case::python("python", PYTHON, &["ingest"], "lib 1")]
#[case::rust("rust", RUST, &["tiler"], "geo 1")]
#[case::dotnet("dotnet", DOTNET, &["./Api"], "shared 1")]
#[tokio::test]
async fn each_base_builds_its_app_from_the_closure_alone_and_the_image_runs_it(#[case] case: &str, #[case] files: &[&str], #[case] arguments: &[&str], #[case] expected: &str) -> Result<(), Failure> {
    let (tag, wanted) = served(Reach::Socket(&socket().await?), case, files, |snapshot| {
        let (base, closure, file): (Base, Closure, (&str, &str)) = match case {
            "node" => (Base::Node(package("./apps/portfolio")), pnpm("./apps/portfolio", snapshot)?, ("apps/portfolio/zirbana/resources.js", "const proof = 1;\n")),
            "python" => (
                Base::Python(package("./services/apps/ingest")),
                closure(
                    "services",
                    &["services/.python-version", "services/pyproject.toml", "services/uv.lock"],
                    &["services/apps/ingest/pyproject.toml", "services/packages/lib/pyproject.toml", "services/packages/other/pyproject.toml"],
                    &["services/apps/ingest", "services/packages/lib"],
                ),
                ("services/apps/ingest/src/ingest/zirbana/__init__.py", "proof = 1\n"),
            ),
            "rust" => (
                Base::Rust(Crate { folder: "./apps/tiler".to_owned(), bin: None, build: None, cache: Vec::new(), env: BTreeMap::new() }),
                cargo("./apps/tiler", snapshot)?,
                ("apps/tiler/src/backend/mod.rs", "pub const PROOF: u8 = 1;\n"),
            ),
            _ => (
                Base::Dotnet(Dotnet { project: "./apps/api/Api.csproj".to_owned(), build: None, cache: Vec::new(), env: BTreeMap::new() }),
                closure("", &["Directory.Build.props"], &["apps/api/Api.csproj", "libs/Shared/Shared.csproj"], &["apps/api", "libs/Shared"]),
                ("apps/api/zirbana/Zirbana.g.cs", "namespace Zirbana;\n\npublic static class Proof { public const int Value = 1; }\n"),
            ),
        };
        Ok((dockerfile(&Build::Base { base: &base, closure: &closure, file, served: None })?, paths(&closure)))
    })
    .await?;
    assert_eq!(
        stated(&docker().await?, &tag).await?,
        wanted,
        "the {case} image holds the id its solve answered, HEAD as its revision, its snapshot's tree, its rebuild hash, and HEAD's committer time"
    );
    assert_eq!(printed(&tag, arguments).await?, expected, "the {case} image runs its app, which reads its workspace package and the app's own file");
    Ok(())
}

#[tokio::test]
async fn a_folder_of_files_is_served_by_the_file_server() -> Result<(), Failure> {
    let (tag, expected) = served(Reach::Socket(&socket().await?), "files", &["apps/docs/public/index.html", "notes.txt"], |_| {
        Ok((dockerfile(&Build::Files { folder: "./apps/docs/public" })?, vec!["apps/docs/public".to_owned()]))
    })
    .await?;
    assert_eq!(stated(&docker().await?, &tag).await?, expected, "the file server's image holds the engine's labels over its base's own, and HEAD's committer time");
    let name = "zirbana-trial-bases-files";
    let started = ran("docker", std::path::Path::new("."), &["run", "--detach", "--rm", "--name", name, "--publish", "127.0.0.1::80", &tag]).await;
    let answered = async {
        started?;
        let port = ran("docker", std::path::Path::new("."), &["port", name, "80/tcp"]).await?;
        ran("curl", std::path::Path::new("."), &["--silent", "--fail", "--retry", "5", "--retry-all-errors", &format!("http://{port}/")]).await
    }
    .await;
    ran("docker", std::path::Path::new("."), &["rm", "--force", name]).await?;
    docker().await?.remove_image(&tag, Some(RemoveImageOptions { force: true, ..RemoveImageOptions::default() }), None).await?;
    assert_eq!(answered?, "<p>docs</p>", "the file server answers the folder's index at its root");
    Ok(())
}
