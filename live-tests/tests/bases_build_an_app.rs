//! Trials 14 and 28 of `docs/ARCHITECTURE.md` section 09 for slice S8 of `docs/research/phase-07-plan.md`: the Dockerfile the catalog
//! generates for each base builds one app of a small workspace from its closure's paths alone, fetched by Git from `git daemon` with no
//! session, through the quiet `/build` of `zirbana_drivers::docker::built`, and the image runs that app, its workspace package and the app's
//! own file of decision 344 among what it reads, where `pnpm deploy` of pnpm 12.23.0 yields a runnable app (trial 14).
//!
//! The closures of pnpm and Cargo are read by the catalog from each snapshot, and those of uv and .NET are the ones `uv export
//! --only-emit-local` and the project references give, which a container of their tool reads in a later slice. Each image is tagged
//! `zirbana-trial-bases:<case>` and removed by that name, the base images each build pulls first are listed in its report, and each
//! snapshot's repository is served while its case runs.

use std::collections::BTreeMap;
use std::io;
use std::process::Stdio;

use bollard::Docker;
use bollard::query_parameters::{BuildImageOptions, CreateImageOptions, RemoveImageOptions};
use futures::TryStreamExt as _;
use rstest::rstest;
use tempfile::TempDir;
use tokio::io::{AsyncBufReadExt as _, BufReader};
use tokio::net::TcpListener;
use tokio::process::Command;
use zirbana_catalog::{Base, Build, Closure, ClosureError, Crate, Dotnet, Package, cargo, dockerfile, pnpm};
use zirbana_drivers::docker::{DriverError, built};

type Failure = Box<dyn core::error::Error>;

/// What a case's step fails at: a program or a file, Docker's API, a build, or the catalog's reading of a snapshot.
#[derive(Debug, thiserror::Error)]
enum Trial {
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
}

/// A pnpm workspace whose app reads a workspace package, with a package it does not read.
const NODE: &[&str] = &[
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
async fn ran(program: &str, folder: &std::path::Path, arguments: &[&str]) -> Result<String, Trial> {
    let output = Command::new(program).current_dir(folder).args(arguments).output().await?;
    let said = || format!("{program} {} ended with {}: {}", arguments.join(" "), output.status, String::from_utf8_lossy(&output.stderr));
    output.status.success().then(|| String::from_utf8_lossy(&output.stdout).trim_end().to_owned()).ok_or_else(|| io::Error::other(said()).into())
}

/// The daemon the `docker` program reaches.
async fn docker() -> Result<Docker, Trial> {
    let host = ran("docker", std::path::Path::new("."), &["context", "inspect", "--format", "{{.Endpoints.docker.Host}}"]).await?;
    Ok(Docker::connect_with_host(&host)?)
}

/// Commits each of `files`, read from this case's folder beside this file, into a repository under the ref `refs/zirbana/snapshots/<tree>`, serves it with `git daemon`, and builds what `generated`
/// makes of its snapshot, each file by its path, with the snapshot's Git URL as `SOURCE`; returns the image's tag once its build answered.
async fn served(case: &str, files: &[&str], generated: impl FnOnce(&BTreeMap<String, Vec<u8>>) -> Result<String, Trial>) -> Result<String, Trial> {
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
    let dockerfile = generated(&snapshot)?;
    ran("git", &repository, &["init", "--quiet"]).await?;
    ran("git", &repository, &["add", "--all"]).await?;
    ran("git", &repository, &["-c", "user.name=zirbana-trial", "-c", "user.email=trial@zirbana.invalid", "commit", "--quiet", "--message", "snapshot"]).await?;
    let (tree, commit) = (ran("git", &repository, &["rev-parse", "HEAD:"]).await?, ran("git", &repository, &["rev-parse", "HEAD"]).await?);
    ran("git", &repository, &["update-ref", &format!("refs/zirbana/snapshots/{tree}"), &commit]).await?;
    let port = TcpListener::bind("127.0.0.1:0").await?.local_addr()?.port();
    let mut serving = Command::new("git")
        .args(["daemon", "--verbose", "--export-all", "--reuseaddr", "--listen=127.0.0.1", &format!("--port={port}")])
        .arg(format!("--base-path={}", root.path().display()))
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .kill_on_drop(true)
        .spawn()?;
    let mut said = BufReader::new(serving.stderr.take().ok_or_else(|| io::Error::other("git daemon gave no standard error"))?).lines();
    while !said.next_line().await?.ok_or_else(|| io::Error::other("git daemon ended before it listened"))?.ends_with("Ready to rumble") {}
    let host = cfg_select! {
        target_os = "macos" => "host.lima.internal",
        _ => "127.0.0.1",
    };
    let docker = docker().await?;
    let images = dockerfile.lines().filter_map(|line| line.strip_prefix("FROM ")).filter_map(|from| from.split_ascii_whitespace().find(|word| word.contains("@sha256:")));
    for image in images {
        docker.create_image(Some(CreateImageOptions { from_image: Some(image.to_owned()), ..CreateImageOptions::default() }), None, None).try_collect::<Vec<_>>().await?;
    }
    let tag = format!("zirbana-trial-bases:{case}");
    let source = format!("git://{host}:{port}/mono?ref=refs/zirbana/snapshots/{tree}&checksum={commit}");
    let options = BuildImageOptions { t: Some(tag.clone()), buildargs: Some([("SOURCE".to_owned(), source)].into()), ..BuildImageOptions::default() };
    built(&docker, options, dockerfile).await?;
    Ok(tag)
}

/// What the image `tag` prints for `arguments`, with `tag` removed after it ran.
async fn printed(tag: &str, arguments: &[&str]) -> Result<String, Trial> {
    let printed = ran("docker", std::path::Path::new("."), &[&["run", "--rm", tag], arguments].concat()).await;
    docker().await?.remove_image(tag, Some(RemoveImageOptions { force: true, ..RemoveImageOptions::default() }), None).await?;
    printed
}

/// A package folder with nothing of its build stated.
fn package(folder: &str) -> Package { Package { folder: folder.to_owned(), build: None, cache: Vec::new(), env: BTreeMap::new() } }

/// A closure from its parts.
fn closure(root: &str, files: &[&str], manifests: &[&str], sources: &[&str]) -> Closure {
    let set = |paths: &[&str]| paths.iter().map(|path| (*path).to_owned()).collect();
    Closure { root: root.to_owned(), files: set(files), manifests: set(manifests), sources: set(sources) }
}

#[rstest]
#[case::node("node", NODE, &["dist/server.js"], "ui 1")]
#[case::python("python", PYTHON, &["ingest"], "lib 1")]
#[case::rust("rust", RUST, &["tiler"], "geo 1")]
#[case::dotnet("dotnet", DOTNET, &["./Api"], "shared 1")]
#[tokio::test]
async fn each_base_builds_its_app_from_the_closure_alone_and_the_image_runs_it(#[case] case: &str, #[case] files: &[&str], #[case] arguments: &[&str], #[case] expected: &str) -> Result<(), Failure> {
    let tag = served(case, files, |snapshot| {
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
        Ok(dockerfile(&Build::Base { base: &base, closure: &closure, file, served: None })?)
    })
    .await?;
    assert_eq!(printed(&tag, arguments).await?, expected, "the {case} image runs its app, which reads its workspace package and the app's own file");
    Ok(())
}

#[tokio::test]
async fn a_folder_of_files_is_served_by_the_file_server() -> Result<(), Failure> {
    let tag = served("files", &["apps/docs/public/index.html", "notes.txt"], |_| Ok(dockerfile(&Build::Files { folder: "./apps/docs/public" })?)).await?;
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
