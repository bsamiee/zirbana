use core::assert_matches;
use core::time::Duration;
use std::collections::{BTreeMap, BTreeSet};
use std::io;
use std::path::{Path, PathBuf};

use bollard::models::{ContainerCreateBody, ContainerSummary, ContainerSummaryStateEnum, HostConfig};
use bollard::query_parameters::{InspectImageOptions, ListContainersOptions};
use futures::{StreamExt, TryStreamExt, stream};
use nonempty_collections::NEVec;
use oci_spec::image::{ANNOTATION_REVISION, Digest, Sha256Digest};
use rstest::rstest;
use tempfile::TempDir;
use tokio::process::Command;
use tokio::time::{interval, timeout};
use zirbana::application::source::{Base, Crate, Dotnet, Package};
use zirbana::names::Folder;
use zirbana_build::ImageError;
use zirbana_build::acquisition::{Image, spell_platform};
use zirbana_build::closure::{self, Closure, Evaluation, Evaluator};
use zirbana_build::recipe::{Build, Dockerfile};
use zirbana_build::snapshot::WorkingTree;
use zirbana_build::solve::{App, build};
use zirbana_docker::command::{Captured, ExecLimits, Temporary};
use zirbana_docker::endpoint::{Docker, Store, observe_daemon};
use zirbana_docker::project::{Label, Project, labels};
use zirbana_docker::readiness::{DIGEST, PIN};
use zirbana_docker::{At, DockerError};

use crate::image::{commit, git_tree};
use crate::support::cleanup::Cleanup;
use crate::support::container::run_image;
use crate::support::endpoint::local_docker;
use crate::support::{removed, unique};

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
    #[error("{0:?}")]
    Images(NEVec<ImageError>),
}

impl From<NEVec<ImageError>> for Trial {
    fn from(value: NEVec<ImageError>) -> Self { Self::Images(value) }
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
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../tests/host/fixtures/bases").join(case);
    stream::iter(files).then(async |&path| Ok((path.to_owned(), fs_err::tokio::read(root.join(path)).await?))).try_collect().await
}

async fn write_fixture(folder: &Path, files: &BTreeMap<String, Vec<u8>>) -> io::Result<()> {
    stream::iter(files)
        .then(async |(path, bytes)| {
            let file = folder.join(path);
            fs_err::tokio::create_dir_all(file.parent().unwrap_or(folder)).await?;
            fs_err::tokio::write(file, bytes).await
        })
        .try_collect::<()>()
        .await
}

pub(crate) async fn read(docker: &Docker, base: &Base, snapshot: &BTreeMap<String, Vec<u8>>) -> Result<Closure, Trial> {
    let home = TempDir::new()?;
    let platform = observe_daemon(docker).await?.platform;
    let evaluator = Evaluator::new(home.path().to_owned());
    closure::read(base, snapshot, async |evaluation: Evaluation<'_>| evaluator.run(docker, &platform, evaluation).await.map_err(Trial::from)).await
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
    write_fixture(&repository, &fixture(case, files).await?).await?;
    commit(&repository).await?;
    let cache = root.path().join("snapshots");
    let working = WorkingTree::capture(&cache, &repository).await?;
    let (dockerfile, inputs) = generated(working.closure_files().await?).await?;
    let paths = inputs.iter().map(|path| match path.as_os_str().is_empty() {
        true => Path::new("."),
        false => path.as_path(),
    });
    let tree = git_tree(&repository, &root.path().join("build-index"), paths).await?;
    let taken = working.scoped(inputs).await?;
    let (env, tag) = (BTreeMap::new(), format!("{}:{case}", unique("host-base")));
    let daemon = observe_daemon(docker).await?;
    let platform = &daemon.platform;
    let app = App { dockerfile: &dockerfile, builder: platform, platform, snapshot: &taken, env: &env, name: &tag };
    let cleanup = Cleanup::images(docker, vec![tag.clone()]);
    let built = build(docker, &app).await?;
    let manifest = matches!(daemon.store, Store::Containerd).then(|| built.to_string());
    let labels = [("zirbana.tree".to_owned(), tree)].into();
    Ok((tag, (manifest, labels, jiff::Timestamp::UNIX_EPOCH.as_second()), cleanup))
}

pub(crate) async fn stated(docker: &Docker, tag: &str) -> Result<(Digest, (Option<String>, BTreeMap<String, String>, i64)), Trial> {
    let inspected = docker.inspect_image(tag, None::<InspectImageOptions>).await?;
    let labels = inspected.config.and_then(|config| config.labels).unwrap_or_default();
    let unstated = |what: &str| io::Error::other(format!("Docker states no {what} of `{tag}`"));
    labels.get("zirbana.build").ok_or_else(|| unstated("build identity"))?.parse::<Sha256Digest>().map(drop).map_err(io::Error::other)?;
    let ours = labels.into_iter().filter(|(key, _)| matches!(key.as_str(), "zirbana.tree" | ANNOTATION_REVISION)).collect();
    let created = inspected.created.ok_or_else(|| unstated("creation time"))?.parse::<jiff::Timestamp>().map_err(io::Error::other)?.as_second();
    let digest = inspected.descriptor.and_then(|descriptor| descriptor.digest);
    let native = inspected.id.ok_or_else(|| unstated("native image ID"))?.parse().map_err(io::Error::other)?;
    Ok((native, (digest, ours, created)))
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

#[derive(serde::Deserialize)]
#[serde(rename_all = "camelCase")]
struct PnpmManifest {
    package_manager: String,
}

#[tokio::test]
async fn pnpm_closure_equals_what_pnpm_lists_of_the_apps_dependencies() -> Result<(), Box<dyn core::error::Error>> {
    let (docker, snapshot, home) = (local_docker().await?, fixture("node", NODE).await?, TempDir::new()?);
    let read = read(&docker, &Base::Node(package("./apps/portfolio")), &snapshot).await?;
    let checkout = home.path().join("workspace");
    write_fixture(&checkout, &snapshot).await?;
    let manager = snapshot.get("package.json").ok_or_else(|| io::Error::other("the pnpm fixture lacks its package manager declaration"))?;
    let manager = serde_json::from_slice::<PnpmManifest>(manager)?.package_manager;
    let printed = ran(Command::new("npm").current_dir(&checkout).env("npm_config_cache", home.path().join("npm-cache")).args([
        "exec",
        "--yes",
        &format!("--package={manager}"),
        "--",
        "pnpm",
        "--filter",
        "{./apps/portfolio}...",
        "list",
        "--json",
        "--depth",
        "-1",
    ]))
    .await?;
    let projects = serde_json::from_str::<Vec<PnpmProject>>(&printed)?;
    let checkout = fs_err::tokio::canonicalize(checkout).await?;
    let listed = projects
        .into_iter()
        .map(|PnpmProject { path }| Path::new(&path).strip_prefix(&checkout).map(|relative| relative.display().to_string()).map_err(io::Error::other))
        .collect::<io::Result<BTreeSet<_>>>()?;
    assert_eq!(listed, ["apps/portfolio", "packages/ui"].map(str::to_owned).into(), "the native filter must distinguish the app's dependency from the unrelated workspace package");
    assert_eq!(read.sources, listed, "pnpm's `{{./apps/portfolio}}...` lists the closure's sources");
    Ok(())
}

#[tokio::test]
async fn an_evaluation_reuses_identical_inputs_across_callers_and_cache_reopening() -> Result<(), Box<dyn core::error::Error>> {
    let (docker, home) = (local_docker().await?, TempDir::new()?);
    let platform = observe_daemon(&docker).await?.platform;
    let run = async |evaluator: &Evaluator, seed: &[u8], workdir: &str, label: &str| {
        let evaluation = Evaluation {
            image: IMAGE,
            files: BTreeMap::from([("seed", seed)]),
            workdir: workdir.to_owned(),
            command: ["sh", "-c", "pwd && printf '%s\\n' \"$1\" && cat /repo/seed && od -An -N16 -tx1 /dev/urandom", "sh", label].map(str::to_owned).to_vec(),
        };
        evaluator.run(&docker, &platform, evaluation).await.map_err(Trial::from)
    };
    let evaluator = Evaluator::new(home.path().to_owned());
    let (first, joined) = tokio::try_join!(run(&evaluator, b"alpha\n", "/repo", "first"), run(&evaluator, b"alpha\n", "/repo", "first"))?;
    drop(evaluator);
    let reopened = Evaluator::new(home.path().to_owned());
    let repeated = run(&reopened, b"alpha\n", "/repo", "first").await?;
    let (changed, moved, renamed) = tokio::try_join!(run(&reopened, b"bravo\n", "/repo", "first"), run(&reopened, b"alpha\n", "/", "first"), run(&reopened, b"alpha\n", "/repo", "renamed"),)?;
    let read_draw = |printed: &[u8], expected: &[u8]| {
        let tail = printed.strip_prefix(expected).ok_or_else(|| io::Error::other(format!("expected {} before the nonce, got {}", expected.escape_ascii(), printed.escape_ascii())))?;
        let draw = core::str::from_utf8(tail).map_err(io::Error::other)?.split_ascii_whitespace().collect::<String>();
        hex::decode_to_slice(draw, &mut [0_u8; 16]).map_err(io::Error::other)
    };
    read_draw(&first, b"/repo\nfirst\nalpha\n")?;
    read_draw(&changed, b"/repo\nfirst\nbravo\n")?;
    read_draw(&moved, b"/\nfirst\nalpha\n")?;
    read_draw(&renamed, b"/repo\nrenamed\nalpha\n")?;
    let mut stored = fs_err::read_dir(home.path())?.map(|entry| fs_err::read(entry?.path())).collect::<io::Result<Vec<_>>>()?;
    stored.sort_unstable();
    assert_eq!((&joined, &repeated), (&first, &first), "concurrent callers and a fresh evaluator read the first execution's nonce");
    let mut expected = [first, changed, moved, renamed];
    expected.sort_unstable();
    assert_eq!(stored, expected, "uploaded bytes, working directory and argument changes each produce a distinct cached result");
    Ok(())
}

#[tokio::test]
async fn a_failed_evaluation_names_its_exit_and_what_it_said_and_keeps_no_reading() -> Result<(), Box<dyn core::error::Error>> {
    let (docker, home) = (local_docker().await?, TempDir::new()?);
    let marker = unique("host-evaluation-failure");
    let script = format!("echo printed; echo {marker} >&2; exit 3");
    let failing = Evaluation { image: IMAGE, files: BTreeMap::new(), workdir: "/".to_owned(), command: ["sh", "-c", &script].map(str::to_owned).to_vec() };
    let platform = observe_daemon(&docker).await?.platform;
    let failed = Evaluator::new(home.path().to_owned()).run(&docker, &platform, failing).await;
    assert_matches!(
        &failed,
        Err(failures) if matches!(failures.split_first(), (ImageError::Exited { at: At::Container(image), command, status: 3, said }, [])
            if image == IMAGE && command == &format!("sh -c '{script}'") && said == &format!("{marker}\n")),
        "exit 3 reports the evaluation image, command and standard error"
    );
    assert_matches!(evaluator_container(&docker, &marker).await?, None, "Docker keeps no container for the failed evaluation");
    assert_matches!(fs_err::read_dir(home.path())?.next(), None, "a failed evaluation keeps no cached output");
    Ok(())
}

async fn evaluator_container(docker: &Docker, marker: &str) -> Result<Option<ContainerSummary>, bollard::errors::Error> {
    let filters = [("label".to_owned(), vec![format!("{}={}", Label::Project, Project::Helper)])].into();
    let options = ListContainersOptions { all: true, filters: Some(filters), ..ListContainersOptions::default() };
    Ok(docker.list_containers(Some(options)).await?.into_iter().find(|container| container.command.as_ref().is_some_and(|command| command.contains(marker))))
}

#[tokio::test]
async fn dropping_an_evaluation_releases_its_running_container_without_a_cache_result() -> Result<(), Box<dyn core::error::Error>> {
    let (docker, home) = (local_docker().await?, TempDir::new()?);
    let platform = observe_daemon(&docker).await?.platform;
    let evaluator = Evaluator::new(home.path().to_owned());
    let marker = unique("host-evaluation-cancelled");
    let evaluation = Evaluation { image: IMAGE, files: BTreeMap::new(), workdir: "/".to_owned(), command: ["sh", "-c", "exec sleep infinity", "sh", &marker].map(str::to_owned).to_vec() };
    let mut pending = Box::pin(evaluator.run(&docker, &platform, evaluation));
    let running = async {
        let mut ticks = interval(Duration::from_millis(100));
        loop {
            ticks.tick().await;
            match evaluator_container(&docker, &marker).await? {
                Some(ContainerSummary { id: Some(id), state: Some(ContainerSummaryStateEnum::RUNNING), .. }) => break Ok::<_, bollard::errors::Error>(id),
                _ => (),
            }
        }
    };
    let id = tokio::select! {
        found = timeout(Duration::from_mins(2), running) => found.map_err(|_| io::Error::other(format!("Docker never started {marker}")))??,
        ended = &mut pending => Err(io::Error::other(format!("{marker} finished before cancellation: {ended:?}")))?,
    };
    let cleanup = Cleanup::containers(&docker, vec![id.clone()]);
    drop(pending);
    let removal = removed(&docker, vec![id]).await;
    let released = cleanup.closed().await;
    removal?;
    released?;
    assert_matches!(fs_err::read_dir(home.path())?.next(), None, "an evaluation cancelled after execution starts keeps no cache entry");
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
        Ok((Dockerfile::try_from(&recipe)?, recipe.inputs()))
    }))
    .await?;
    let observed = async {
        let (native, held) = stated(&docker, &tag).await?;
        let ran = run_image(&docker, &tag, arguments).await?;
        Ok::<_, Box<dyn core::error::Error>>((held, native, ran))
    }
    .await;
    let released = image.closed().await;
    let (held, native, ran) = observed?;
    released?;
    assert_eq!(held, wanted, "the {case} image holds the exported digest and scoped input tree at the reproducible epoch");
    assert_eq!(ran, (native.to_string(), 0, expected.as_bytes().to_vec(), Vec::new()), "the {case} app runs its built entry point, reads its dependency and prints the generated app value");
    Ok(())
}

#[tokio::test]
async fn a_folder_of_files_is_served_by_the_file_server() -> Result<(), Box<dyn core::error::Error>> {
    let engine = local_docker().await?;
    let (tag, _, image) = Box::pin(served(&engine, "files", &["apps/docs/public/index.html", "notes.txt"], async |_| {
        let recipe = Build::Files { folder: Path::new("./apps/docs/public"), file: None };
        Ok((Dockerfile::try_from(&recipe)?, recipe.inputs()))
    }))
    .await?;
    let project = Project::Fixture { label: unique("host-files").parse().map_err(io::Error::other)?, home: None, scope: None };
    let cleanup = Cleanup::labelled(&engine, Label::Project, project.to_string(), None);
    let outcome = async {
        let platform = observe_daemon(&engine).await?.platform;
        let requested = Some(spell_platform(&platform));
        let curl = Image::from_reference(PIN, DIGEST).acquire_for(&engine, &platform).await?;
        let server = Temporary::create(
            &engine,
            ContainerCreateBody { image: Some(tag.clone()), env: Some(vec!["SERVER_ROOT=/public".to_owned()]), labels: Some(labels(&project)), ..ContainerCreateBody::default() },
            requested.clone(),
        )
        .await?;
        engine.start_container(server.id(), None).await?;
        let command = [
            "--silent",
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
        ];
        let probe = Temporary::create(
            &engine,
            ContainerCreateBody {
                image: Some(curl.id.to_string()),
                entrypoint: Some(vec!["curl".to_owned()]),
                cmd: Some(command.map(str::to_owned).to_vec()),
                labels: Some(labels(&project)),
                host_config: Some(HostConfig { network_mode: Some(format!("container:{}", server.id())), ..HostConfig::default() }),
                ..ContainerCreateBody::default()
            },
            requested,
        )
        .await?;
        let answered = probe.run(ExecLimits { .. }).await;
        let released_probe = probe.close().await;
        let released_server = server.close().await;
        let answered = answered?;
        released_probe?;
        released_server?;
        Ok::<_, Trial>(answered)
    }
    .await;
    let cleaned = cleanup.closed().await;
    let untagged = image.closed().await;
    cleaned?;
    untagged?;
    assert_eq!(outcome?, Captured { stdout: b"<p>docs</p>\n200\n404\n".to_vec(), stderr: Vec::new(), status: 0 }, "the server answers the folder's index and excludes its sibling file");
    Ok(())
}
