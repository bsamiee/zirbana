use core::{assert_matches, iter};
use std::collections::{BTreeMap, BTreeSet};
use std::io;
use std::path::{Path, PathBuf};

use futures::{StreamExt, TryStreamExt, stream};
use nonempty_collections::NEVec;
use rstest::rstest;
use tempfile::TempDir;
use tokio::process::Command;
use zirbana_docker::{At, Docker, DockerError, PIN, observe_daemon};
use zirbana_document::{Base, Crate, Dotnet, Folder, Package};
use zirbana_image::{App, Build, Closure, Dockerfile, Evaluation, ImageError, build, evaluate, hash_build, read_closure, serve_repository, snapshot};
use zirbana_plan::{EngineHome, Own, kept};

use crate::support::endpoint::docker_host;
use crate::support::{Cleanup, local_docker, unique};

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
    read_closure(base, snapshot, async |evaluation: Evaluation<'_>| {
        evaluate(docker, EngineHome::User(home.path()), evaluation).await.map_err(|failures| Trial::Failed { stage: Stage::Evaluation, failures })
    })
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
    generated: impl AsyncFnOnce(&BTreeMap<String, Vec<u8>>) -> Result<(Dockerfile, Vec<String>), Trial>,
) -> Result<(String, (String, BTreeMap<String, String>, i64), Cleanup), Trial> {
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
    let (dockerfile, paths) = generated(&fixture).await?;
    let git_command = |arguments: &[&str]| {
        let mut command = Command::new("git");
        command.current_dir(&repository).args(arguments);
        command
    };
    ran(&mut git_command(&["init", "--quiet"])).await?;
    ran(&mut git_command(&["add", "--all"])).await?;
    ran(&mut git_command(&["-c", "user.name=zirbana-trial", "-c", "user.email=trial@zirbana.invalid", "commit", "--quiet", "--message", "snapshot"])).await?;
    let taken = snapshot(root.path(), &repository, Vec::new()).await?;
    let (head, tree, epoch) =
        (ran(&mut git_command(&["rev-parse", "HEAD"])).await?, ran(&mut git_command(&["rev-parse", "HEAD:"])).await?, ran(&mut git_command(&["log", "-1", "--format=%ct"])).await?);
    let trees = stream::iter(paths)
        .then(async |path| {
            let id = ran(&mut git_command(&["rev-parse", &format!("HEAD:{path}")])).await?;
            Ok::<_, Trial>((path, id))
        })
        .try_collect::<BTreeMap<_, _>>()
        .await?;
    let (env, tag) = (BTreeMap::new(), format!("{}:{case}", unique("host-base")));
    let rebuild = hash_build(&dockerfile.text, &env, &trees);
    let serving = serve_repository(&taken).await?;
    let platform = observe_daemon(docker).await?.platform;
    let app = App { dockerfile: &dockerfile, builder: &platform, platform: &platform, snapshot: &taken, served: &serving, env: &env, rebuild: &rebuild, name: &tag };
    let cleanup = Cleanup::images(docker, vec![tag.clone()]);
    let id = build(docker, &app).await?.to_string();
    let labels = BTreeMap::from([("org.opencontainers.image.revision", head), ("zirbana.build", rebuild), ("zirbana.tree", tree)]).into_iter().map(|(key, value)| (key.to_owned(), value)).collect();
    Ok((tag, (id, labels, epoch.parse().map_err(io::Error::other)?), cleanup))
}

pub(crate) async fn stated(docker: &Docker, tag: &str) -> Result<(String, BTreeMap<String, String>, i64), Trial> {
    let inspected = docker.inspect_image(tag, None::<bollard::query_parameters::InspectImageOptions>).await?;
    let labels = inspected.config.and_then(|config| config.labels).unwrap_or_default();
    let ours = labels.into_iter().filter(|(key, _)| key.starts_with("zirbana.") || key == "org.opencontainers.image.revision").collect();
    let unstated = |what: &str| io::Error::other(format!("Docker states no {what} of `{tag}`"));
    let created = inspected.created.ok_or_else(|| unstated("creation time"))?.parse::<jiff::Timestamp>().map_err(io::Error::other)?.as_second();
    Ok((inspected.id.ok_or_else(|| unstated("id"))?, ours, created))
}

#[expect(clippy::expect_used, reason = "Each case names a relative path of normal parts, which `Folder` admits")]
fn folder(path: &str) -> Folder { Folder::try_from(PathBuf::from(path)).expect("a relative path of normal parts") }

pub(crate) fn package(path: &str) -> Package { Package { folder: folder(path), build: None, cache: Vec::new(), env: BTreeMap::new() } }

pub(crate) fn paths(closure: &Closure) -> Vec<String> { iter::chain(&closure.files, &closure.manifests).chain(&closure.sources).cloned().collect() }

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
struct Project {
    path: String,
}

#[tokio::test]
async fn pnpm_closure_equals_what_pnpm_lists_of_the_apps_dependencies() -> Result<(), Box<dyn core::error::Error>> {
    let (docker, snapshot, home) = (local_docker().await?, fixture("node", NODE).await?, TempDir::new()?);
    let read = read(&docker, &Base::Node(package("./apps/portfolio")), &snapshot).await?;
    let files = snapshot.iter().map(|(path, bytes)| (path.as_str(), bytes.as_slice())).collect();
    let script = "npm install --global pnpm@13.0.0-alpha.0 >/dev/null 2>&1 && pnpm --filter '{./apps/portfolio}...' list --json --depth -1";
    let listing = Evaluation { image: read.images.build, files, workdir: "/repo".to_owned(), command: ["sh", "-c", script].map(str::to_owned).to_vec() };
    let printed = evaluate(&docker, EngineHome::User(home.path()), listing).await.map_err(|failures| Trial::Failed { stage: Stage::Evaluation, failures })?;
    let projects = zirbana_document::read::<Vec<Project>>(&printed)?;
    let listed = projects.into_iter().map(|Project { path }| path.trim_start_matches("/repo/").to_owned()).collect::<BTreeSet<_>>();
    assert_eq!(read.sources, listed, "pnpm's `{{./apps/portfolio}}...` lists the closure's sources");
    Ok(())
}

#[tokio::test]
async fn an_evaluation_runs_once_and_later_ones_read_the_reading_kept_under_its_key() -> Result<(), Box<dyn core::error::Error>> {
    let (docker, home) = (local_docker().await?, TempDir::new()?);
    let drawn = || Evaluation {
        image: IMAGE,
        files: BTreeMap::from([("seed", b"uploaded ".as_slice())]),
        workdir: "/repo".to_owned(),
        command: ["sh", "-c", "cat seed && od -An -N16 -tx1 /dev/urandom"].map(str::to_owned).to_vec(),
    };
    let first = evaluate(&docker, EngineHome::User(home.path()), drawn()).await.map_err(|failures| Trial::Failed { stage: Stage::Evaluation, failures })?;
    let again = evaluate(&docker, EngineHome::User(home.path()), drawn()).await.map_err(|failures| Trial::Failed { stage: Stage::Evaluation, failures })?;
    let held = fs_err::tokio::read(kept(EngineHome::User(home.path()), Own::Reading { key: &drawn().key() })).await?;
    assert!(first.starts_with(b"uploaded "), "the command ran in `/repo`, where the evaluation's file was uploaded: {}", String::from_utf8_lossy(&first));
    assert_eq!((again, held), (first.clone(), first), "16 random bytes drawn once: the second evaluation and `readings/<key>` hold the first one's output");
    Ok(())
}

#[tokio::test]
async fn a_failed_evaluation_names_its_exit_and_what_it_said_and_keeps_no_reading() -> Result<(), Box<dyn core::error::Error>> {
    let (docker, home) = (local_docker().await?, TempDir::new()?);
    let failing = || Evaluation { image: IMAGE, files: BTreeMap::new(), workdir: "/".to_owned(), command: ["sh", "-c", "echo printed; echo said >&2; exit 3"].map(str::to_owned).to_vec() };
    let failed = evaluate(&docker, EngineHome::User(home.path()), failing()).await;
    assert_matches!(
        &failed,
        Err(failures) if matches!(failures.split_first(), (ImageError::Exited { at: At::Container(_), command: "sh -c 'echo printed; echo said >&2; exit 3'", status: 3, said: "said\n" }, [])),
        "exit 3 with its standard error alone, the command quoted as a shell reads it"
    );
    let stored = fs_err::tokio::try_exists(kept(EngineHome::User(home.path()), Own::Reading { key: &failing().key() })).await?;
    assert!(!stored, "a failed evaluation keeps no reading, so the next one runs again");
    Ok(())
}

#[rstest]
#[case::node("node", NODE, Base::Node(package("./apps/portfolio")), ("apps/portfolio/zirbana/resources.js", "const proof = 1;\n"), &["dist/server.js"], "ui 1")]
#[case::lone("lone", LONE, Base::Node(package("./")), ("zirbana/resources.js", "const proof = 1;\n"), &["dist/server.js"], "lone 1 on 24")]
#[case::python("python", PYTHON, Base::Python(package("./services/apps/ingest")), ("services/apps/ingest/ingest/zirbana/__init__.py", "proof = 1\n"), &["ingest"], "lib 1")]
#[case::rust("rust", RUST, crate_("./apps/tiler"), ("apps/tiler/backend/mod.rs", "pub const PROOF: u8 = 1;\n"), &["tiler"], "geo 1")]
#[case::dotnet(
    "dotnet",
    DOTNET,
    project("./apps/api/Api.csproj"),
    ("apps/api/zirbana/Zirbana.g.cs", "namespace Zirbana;\n\npublic static class Proof { public const int Value = 1; }\n"),
    &["./Api"],
    "shared 1"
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
        Ok((Dockerfile::from(&Build::Base { base: &base, closure: &read, file: Some(file), served: None }), paths(&read)))
    }))
    .await?;
    assert_eq!(stated(&docker, &tag).await?, wanted, "the {case} image holds the id its solve answered, HEAD as its revision, its snapshot's tree, its rebuild hash, and HEAD's committer time");
    let name = unique("host-base-run");
    let container = Cleanup::containers(&docker, vec![name.clone()]);
    let printed = ran(Command::new("docker").env("DOCKER_HOST", docker_host()?).args(["run", "--rm", "--name", &name, &tag]).args(arguments)).await;
    let cleaned = container.closed().await;
    let untagged = image.closed().await;
    assert_eq!(printed?, expected, "the {case} image runs its app, which reads its workspace package and the app's own file");
    cleaned?;
    untagged?;
    Ok(())
}

#[tokio::test]
async fn a_folder_of_files_is_served_by_the_file_server() -> Result<(), Box<dyn core::error::Error>> {
    let engine = local_docker().await?;
    let (tag, expected, image) = served(&engine, "files", &["apps/docs/public/index.html", "notes.txt"], async |_| {
        Ok((Dockerfile::from(&Build::Files { folder: Path::new("./apps/docs/public") }), vec!["apps/docs/public".to_owned()]))
    })
    .await?;
    assert_eq!(stated(&engine, &tag).await?, expected, "the file server's image holds the engine's labels over its base's own, and HEAD's committer time");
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
            "--fail",
            "--retry",
            "5",
            "--retry-all-errors",
            "http://127.0.0.1:80/",
        ]))
        .await
    }
    .await;
    let cleaned = cleanup.closed().await;
    let untagged = image.closed().await;
    assert_eq!(outcome?, "<p>docs</p>", "the file server answers the folder's index at its root");
    cleaned?;
    untagged?;
    Ok(())
}
