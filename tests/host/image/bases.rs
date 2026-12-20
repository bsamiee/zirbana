use core::assert_matches;
use std::collections::{BTreeMap, BTreeSet};
use std::io;
use std::path::{Path, PathBuf};

use bollard::query_parameters::{InspectImageOptions, ListContainersOptions};
use futures::{StreamExt, TryStreamExt, stream};
use nonempty_collections::NEVec;
use oci_spec::image::Sha256Digest;
use rstest::rstest;
use tempfile::TempDir;
use tokio::process::Command;
use zirbana_docker::endpoint::{Docker, Store, observe_daemon};
use zirbana_docker::error::{At, DockerError};
use zirbana_docker::project::{Label, Project};
use zirbana_docker::readiness::PIN;
use zirbana_document::application::source::{Base, Crate, Dotnet, Package};
use zirbana_document::names::Folder;
use zirbana_image::closure::{Closure, Evaluation, evaluate, read_closure};
use zirbana_image::error::ImageError;
use zirbana_image::recipe::{Build, Dockerfile};
use zirbana_image::repository::serve_repository;
use zirbana_image::snapshot::WorkingTree;
use zirbana_image::solve::{App, build};

use crate::image::{commit, git_tree};
use crate::support::cleanup::Cleanup;
use crate::support::container::run_image;
use crate::support::endpoint::{docker_host, local_docker};
use crate::support::unique;

#[derive(Debug, Clone, Copy, strum::Display)]
#[strum(serialize_all = "lowercase")]
pub(crate) enum Stage {
    Evaluation,
    Snapshot,
}

#[derive(Debug, thiserror::Error)]
pub(crate) enum Trial {
    #[error(transparent)]
    Io(#[from] io::Error),
    #[error(transparent)]
    Docker(#[from] bollard::errors::Error),
    #[error(transparent)]
    Engine(#[from] DockerError),
    #[error(transparent)]
    Build(#[from] ImageError),
    #[error("the {stage} failed: {failures:?}")]
    Failed { stage: Stage, failures: NEVec<ImageError> },
    #[error(transparent)]
    Listed(#[from] serde_path_to_error::Error<serde_json::Error>),
}

impl From<NEVec<ImageError>> for Trial {
    fn from(value: NEVec<ImageError>) -> Self { Self::Failed { stage: Stage::Snapshot, failures: value } }
}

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

const PYTHON: &[&str] = &[
    "services/pyproject.toml",
    "services/.python-version",
    "services/uv.lock",
    "services/apps/ingest/pyproject.toml",
    "services/apps/ingest/ingest/__init__.py",
    "services/apps/ingest/ingest/main.py",
    "services/packages/lib/pyproject.toml",
    "services/packages/lib/lib/__init__.py",
    "services/packages/lib/lib/word.py",
    "services/packages/other/pyproject.toml",
];

const RUST: &[&str] = &["Cargo.toml", "Cargo.lock", "apps/tiler/Cargo.toml", "apps/tiler/main.rs", "crates/geo/Cargo.toml", "crates/geo/lib.rs", "crates/other/Cargo.toml", "crates/other/lib.rs"];

const DOTNET: &[&str] = &["Directory.Build.props", "apps/api/Api.csproj", "apps/api/Program.cs", "libs/Shared/Shared.csproj", "libs/Shared/Word.cs", "libs/Other/Other.csproj"];

const LONE: &[&str] = &["package.json", "pnpm-lock.yaml", "build.js"];

const IMAGE: &str = "public.ecr.aws/docker/library/debian:13.8-slim@sha256:8aa5a7bf5a1955bddbe7d74fcdd0b91ab30e74362a8b73af672b0481b35b44a0";

async fn fixture(case: &str, files: &[&str]) -> Result<BTreeMap<String, Vec<u8>>, Trial> {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/host/fixtures/bases").join(case);
    stream::iter(files).then(async |&path| Ok((path.to_owned(), fs_err::tokio::read(root.join(path)).await?))).try_collect().await
}

pub(crate) async fn read(docker: &Docker, base: &Base, snapshot: &BTreeMap<String, Vec<u8>>) -> Result<Closure, Trial> {
    let home = TempDir::new()?;
    let platform = observe_daemon(docker).await?.platform;
    read_closure(base, snapshot, async |evaluation: Evaluation<'_>| evaluate(docker, home.path(), &platform, evaluation).await.map_err(|failures| Trial::Failed { stage: Stage::Evaluation, failures }))
        .await
}

pub(crate) async fn ran(command: &mut Command) -> Result<String, Trial> {
    let output = command.kill_on_drop(true).output().await?;
    let said = || format!("{:?} ended with {}: {}", command.as_std(), output.status, String::from_utf8_lossy(&output.stderr));
    output.status.success().then(|| String::from_utf8_lossy(&output.stdout).trim_end().to_owned()).ok_or_else(|| io::Error::other(said()).into())
}

pub(crate) async fn served(
    docker: &Docker,
    case: &str,
    files: &[&str],
    generated: impl AsyncFnOnce(&BTreeMap<String, Vec<u8>>) -> Result<(Dockerfile, BTreeSet<PathBuf>), Trial>,
) -> Result<(String, (Option<String>, BTreeMap<String, String>, i64), Cleanup), Trial> {
    let root = TempDir::new()?;
    let repository = root.path().join("mono");
    let fixture = fixture(case, files).await?;
    stream::iter(&fixture)
        .then(async |(path, bytes)| {
            let file = repository.join(path);
            fs_err::tokio::create_dir_all(file.parent().ok_or_else(|| io::Error::other("a path has a folder"))?).await?;
            fs_err::tokio::write(file, bytes).await
        })
        .try_collect::<()>()
        .await?;
    commit(&repository).await?;
    let cache = root.path().join("snapshots");
    let working = WorkingTree::capture(&cache, &repository).await?;
    let (dockerfile, inputs) = generated(&working.closure_files().await?).await?;
    let paths = inputs.iter().map(|path| match path.as_os_str().is_empty() {
        true => Path::new("."),
        false => path.as_path(),
    });
    let tree = git_tree(&repository, &root.path().join("build-index"), paths).await?;
    let taken = working.scoped(inputs).await?;
    let (env, tag) = (BTreeMap::new(), format!("{}:{case}", unique("host-base")));
    let serving = serve_repository(&taken).await?;
    let daemon = observe_daemon(docker).await?;
    let platform = &daemon.platform;
    let app = App { dockerfile: &dockerfile, builder: platform, platform, snapshot: &taken, served: &serving, env: &env, name: &tag };
    let cleanup = Cleanup::images(docker, vec![tag.clone()]);
    let built = build(docker, &app).await;
    serving.close().await.map_err(io::Error::from)?;
    let built = built?;
    let manifest = matches!(daemon.store, Store::Containerd).then(|| built.to_string());
    let labels = [("zirbana.tree".to_owned(), tree)].into();
    Ok((tag, (manifest, labels, jiff::Timestamp::UNIX_EPOCH.as_second()), cleanup))
}

pub(crate) async fn stated(docker: &Docker, tag: &str) -> Result<(Option<String>, BTreeMap<String, String>, i64), Trial> {
    let inspected = docker.inspect_image(tag, None::<InspectImageOptions>).await?;
    let labels = inspected.config.and_then(|config| config.labels).unwrap_or_default();
    let unstated = |what: &str| io::Error::other(format!("Docker states no {what} of `{tag}`"));
    labels.get("zirbana.build").ok_or_else(|| unstated("build identity"))?.parse::<Sha256Digest>().map(drop).map_err(io::Error::other)?;
    let ours = labels.into_iter().filter(|(key, _)| matches!(key.as_str(), "zirbana.tree" | "org.opencontainers.image.revision")).collect();
    let created = inspected.created.ok_or_else(|| unstated("creation time"))?.parse::<jiff::Timestamp>().map_err(io::Error::other)?.as_second();
    let digest = inspected.descriptor.and_then(|descriptor| descriptor.digest);
    Ok((digest, ours, created))
}

#[expect(clippy::expect_used, reason = "Each case names a relative path of normal parts, which `Folder` admits")]
fn folder(path: &str) -> Folder { Folder::try_from(PathBuf::from(path)).expect("a relative path of normal parts") }

pub(crate) fn package(path: &str) -> Package { Package { folder: folder(path), build: None, cache: Vec::new(), env: BTreeMap::new() } }

fn crate_(path: &str) -> Base { Base::Rust(Crate { folder: folder(path), bin: None, build: None, cache: Vec::new(), env: BTreeMap::new() }) }

fn project(path: &str) -> Base { Base::Dotnet(Dotnet { project: folder(path), build: None, cache: Vec::new(), env: BTreeMap::new() }) }

fn listed(files: &[&str], manifests: &[&str], sources: &[&str]) -> [BTreeSet<String>; 3] { [files, manifests, sources].map(|paths| paths.iter().map(|&path| path.to_owned()).collect()) }

#[rstest]
#[case::python(
    "python",
    PYTHON,
    Base::Python(package("./services/apps/ingest")),
    "services",
    listed(
        &["services/.python-version", "services/pyproject.toml", "services/uv.lock"],
        &["services/apps/ingest/pyproject.toml", "services/packages/lib/pyproject.toml", "services/packages/other/pyproject.toml"],
        &["services/apps/ingest", "services/packages/lib"],
    )
)]
#[case::dotnet("dotnet", DOTNET, project("./apps/api/Api.csproj"), "", listed(&["Directory.Build.props"], &["apps/api/Api.csproj", "libs/Shared/Shared.csproj"], &["apps/api", "libs/Shared"]))]
#[tokio::test]
async fn uv_and_dotnet_closures_their_tool_reads_in_a_container_are_the_ones_their_manifests_state(
    #[case] case: &str,
    #[case] files: &[&str],
    #[case] base: Base,
    #[case] root: &str,
    #[case] stated: [BTreeSet<String>; 3],
) -> Result<(), Box<dyn core::error::Error>> {
    let read = read(&local_docker().await?, &base, &fixture(case, files).await?).await?;
    assert_eq!((read.root.as_str(), [read.files, read.manifests, read.sources]), (root, stated), "the {case} tool lists the app's own closure and every member");
    Ok(())
}

#[derive(serde::Deserialize)]
struct PnpmProject {
    path: String,
}

#[tokio::test]
async fn pnpm_closure_equals_what_pnpm_lists_of_the_apps_dependencies() -> Result<(), Box<dyn core::error::Error>> {
    let (docker, snapshot, home) = (local_docker().await?, fixture("node", NODE).await?, TempDir::new()?);
    let read = read(&docker, &Base::Node(package("./apps/portfolio")), &snapshot).await?;
    let files = snapshot.iter().map(|(path, bytes)| (path.as_str(), bytes.as_slice())).collect();
    let script = "npm install --global pnpm@13.0.0-alpha.0 >/dev/null 2>&1 && pnpm --filter '{./apps/portfolio}...' list --json --depth -1";
    let listing = Evaluation { image: read.images.build, files, workdir: "/repo".to_owned(), command: ["sh", "-c", script].map(str::to_owned).to_vec() };
    let platform = observe_daemon(&docker).await?.platform;
    let printed = evaluate(&docker, home.path(), &platform, listing).await.map_err(|failures| Trial::Failed { stage: Stage::Evaluation, failures })?;
    let projects = zirbana_document::wire::read::<Vec<PnpmProject>>(&printed)?;
    let listed = projects.into_iter().map(|PnpmProject { path }| path.trim_start_matches("/repo/").to_owned()).collect::<BTreeSet<_>>();
    assert_eq!(listed, ["apps/portfolio", "packages/ui"].map(str::to_owned).into(), "the native filter must distinguish the app's dependency from the unrelated workspace package");
    assert_eq!(read.sources, listed, "pnpm's `{{./apps/portfolio}}...` lists the closure's sources");
    Ok(())
}

#[tokio::test]
async fn an_evaluation_reuses_identical_inputs_and_runs_again_when_uploaded_bytes_change() -> Result<(), Box<dyn core::error::Error>> {
    let (docker, home) = (local_docker().await?, TempDir::new()?);
    let platform = observe_daemon(&docker).await?.platform;
    let run = async |seed: &[u8]| {
        let evaluation = Evaluation {
            image: IMAGE,
            files: BTreeMap::from([("seed", seed)]),
            workdir: "/repo".to_owned(),
            command: ["sh", "-c", "cat seed && od -An -N16 -tx1 /dev/urandom"].map(str::to_owned).to_vec(),
        };
        evaluate(&docker, home.path(), &platform, evaluation).await.map_err(|failures| Trial::Failed { stage: Stage::Evaluation, failures })
    };
    let first_seed = b"alpha\n";
    let second_seed = b"bravo\n";
    let first = run(first_seed).await?;
    let repeated = run(first_seed).await?;
    let changed = run(second_seed).await?;
    let read_draw = |printed: &[u8], seed: &[u8]| {
        let tail = printed.strip_prefix(seed).ok_or_else(|| io::Error::other(format!("the command did not read {} from /repo/seed: {}", seed.escape_ascii(), printed.escape_ascii())))?;
        let draw = core::str::from_utf8(tail).map_err(io::Error::other)?.split_ascii_whitespace().collect::<String>();
        hex::decode_to_slice(draw, &mut [0_u8; 16]).map_err(io::Error::other)
    };
    read_draw(&first, first_seed)?;
    read_draw(&changed, second_seed)?;
    let mut stored = fs_err::read_dir(home.path())?.map(|entry| fs_err::read(entry?.path())).collect::<io::Result<Vec<_>>>()?;
    stored.sort_unstable();
    assert_eq!(first, repeated, "an identical evaluation returns the same sixteen random bytes");
    assert_eq!(stored, [first, changed], "only one cache entry is written per distinct set of input bytes");
    Ok(())
}

#[tokio::test]
async fn a_failed_evaluation_names_its_exit_and_what_it_said_and_keeps_no_reading() -> Result<(), Box<dyn core::error::Error>> {
    let (docker, home) = (local_docker().await?, TempDir::new()?);
    let marker = unique("host-evaluation-failure");
    let script = format!("echo printed; echo {marker} >&2; exit 3");
    let failing = Evaluation { image: IMAGE, files: BTreeMap::new(), workdir: "/".to_owned(), command: ["sh", "-c", &script].map(str::to_owned).to_vec() };
    let platform = observe_daemon(&docker).await?.platform;
    let failed = evaluate(&docker, home.path(), &platform, failing).await;
    assert_matches!(
        &failed,
        Err(failures) if matches!(failures.split_first(), (ImageError::Exited { at: At::Container(image), command, status: 3, said }, [])
            if image == IMAGE && command == &format!("sh -c '{script}'") && said == &format!("{marker}\n")),
        "exit 3 reports the evaluation image, command and standard error"
    );
    let filters = [("label".to_owned(), vec![format!("{}={}", Label::Project, Project::Helper)])].into();
    let listed = docker.list_containers(Some(ListContainersOptions { all: true, filters: Some(filters), ..ListContainersOptions::default() })).await?;
    let leaked = listed.iter().find(|container| container.command.as_ref().is_some_and(|command| command.contains(&marker)));
    assert_matches!(leaked, None, "Docker keeps no container for the failed evaluation");
    assert_matches!(fs_err::read_dir(home.path())?.next(), None, "a failed evaluation keeps no cached output");
    Ok(())
}

#[rstest]
#[case::node("node", NODE, Base::Node(package("./apps/portfolio")), ("apps/portfolio/zirbana/resources.js", "const proof = 37;\n"), &["dist/server.js"], "ui 37\n")]
#[case::lone("lone", LONE, Base::Node(package("./")), ("zirbana/resources.js", "const proof = 37;\n"), &["dist/server.js"], "lone 37 on 24\n")]
#[case::python("python", PYTHON, Base::Python(package("./services/apps/ingest")), ("services/apps/ingest/ingest/zirbana/__init__.py", "proof = 37\n"), &["ingest"], "lib 37\n")]
#[case::rust("rust", RUST, crate_("./apps/tiler"), ("apps/tiler/backend/mod.rs", "pub const PROOF: u8 = 37;\n"), &["tiler"], "geo 37\n")]
#[case::dotnet(
    "dotnet",
    DOTNET,
    project("./apps/api/Api.csproj"),
    ("apps/api/zirbana/Zirbana.g.cs", "namespace Zirbana;\n\npublic static class Proof { public const int Value = 37; }\n"),
    &["./Api"],
    "shared 37\n"
)]
#[tokio::test]
async fn each_base_builds_its_app_from_the_closure_alone_and_the_image_runs_it(
    #[case] case: &str,
    #[case] files: &[&str],
    #[case] base: Base,
    #[case] file: (&str, &str),
    #[case] arguments: &[&str],
    #[case] expected: &str,
) -> Result<(), Box<dyn core::error::Error>> {
    let docker = local_docker().await?;
    let (tag, wanted, image) = Box::pin(served(&docker, case, files, async |snapshot| {
        let read = read(&docker, &base, snapshot).await?;
        let recipe = Build::Base { base: &base, closure: &read, file: Some(file), served: None };
        Ok((Dockerfile::from(&recipe), recipe.inputs()))
    }))
    .await?;
    assert_eq!(stated(&docker, &tag).await?, wanted, "the {case} image holds the exported digest and scoped input tree at the reproducible epoch");
    let native = docker.inspect_image(&tag, None::<InspectImageOptions>).await?.id.ok_or_else(|| io::Error::other(format!("{tag} has no native Docker image ID")))?;
    let ran = run_image(&docker, &tag, arguments).await;
    image.closed().await?;
    assert_eq!(ran?, (native, 0, expected.as_bytes().to_vec(), Vec::new()), "the {case} app runs its built entry point, reads its dependency and prints the generated app value");
    Ok(())
}

#[tokio::test]
async fn a_folder_of_files_is_served_by_the_file_server() -> Result<(), Box<dyn core::error::Error>> {
    let engine = local_docker().await?;
    let (tag, expected, image) = Box::pin(served(&engine, "files", &["apps/docs/public/index.html", "notes.txt"], async |_| {
        let recipe = Build::Files { folder: Path::new("./apps/docs/public") };
        Ok((Dockerfile::from(&recipe), recipe.inputs()))
    }))
    .await?;
    assert_eq!(stated(&engine, &tag).await?, expected, "the file image holds the exported digest and scoped input tree at the reproducible epoch");
    let name = unique("host-files");
    let probe = format!("{name}-http");
    let cleanup = Cleanup::containers(&engine, vec![probe.clone(), name.clone()]);
    let host = docker_host()?;
    let docker = || {
        let mut command = Command::new("docker");
        command.env("DOCKER_HOST", &host).kill_on_drop(true);
        command
    };
    let outcome = async {
        ran(docker().args(["run", "--detach", "--rm", "--name", &name, "--env", "SERVER_ROOT=/public", &tag])).await?;
        ran(docker().args([
            "run",
            "--rm",
            "--name",
            &probe,
            "--network",
            &format!("container:{name}"),
            "--entrypoint",
            "curl",
            PIN,
            "--silent",
            "--show-error",
            "--retry",
            "5",
            "--retry-connrefused",
            "--retry-max-time",
            "15",
            "--max-time",
            "5",
            "--write-out",
            "%{http_code}\\n",
            "--output",
            "-",
            "http://127.0.0.1:80/",
            "--output",
            "/dev/null",
            "http://127.0.0.1:80/notes.txt",
        ]))
        .await
    }
    .await;
    let cleaned = cleanup.closed().await;
    let untagged = image.closed().await;
    cleaned?;
    untagged?;
    assert_eq!(outcome?, "<p>docs</p>\n200\n404", "the server answers the folder's index and excludes its sibling file");
    Ok(())
}
