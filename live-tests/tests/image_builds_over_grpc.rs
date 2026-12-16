use core::assert_matches;
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::path::Path;

use bollard::errors::Error;
use bollard::models::ContainerCreateBody;
use bollard::query_parameters::{CreateContainerOptions, LogsOptions, RemoveContainerOptions, RemoveImageOptions};
use futures::{StreamExt as _, TryStreamExt as _, stream};
use rstest::rstest;
use tempfile::TempDir;
use tokio::process::Command;
use zirbana_docker::{Docker, Project, dialed, labels, observe_daemon, reached};
use zirbana_document::{Base, SOURCE};
use zirbana_image::{App, Build, Dockerfile, ImageError, Snapshot, build, serve_repository, snapshot, solve};

use crate::bases_build_an_app::{NODE, Trial, package, paths, ran, read, stated};
use crate::ssh_reaches_docker_on_a_machine::machine;
use crate::support::endpoint::guested;
use crate::support::local_docker;

async fn committed() -> Result<(TempDir, Snapshot), Trial> {
    let home = TempDir::new()?;
    stream::iter([("apps/docs/public/index.html", &b"<p>docs</p>\n"[..]), ("notes.txt", b"outside the folder served\n")])
        .then(async |(path, bytes)| {
            let file = home.path().join(path);
            fs_err::tokio::create_dir_all(file.parent().unwrap_or_else(|| home.path())).await?;
            fs_err::tokio::write(file, bytes).await
        })
        .try_collect::<()>()
        .await?;
    let git_command = |arguments: &[&str]| {
        let mut command = Command::new("git");
        command.current_dir(&home).args(arguments);
        command
    };
    ran(&mut git_command(&["init", "--quiet"])).await?;
    ran(&mut git_command(&["add", "--all"])).await?;
    ran(&mut git_command(&["-c", "user.name=zirbana-trial", "-c", "user.email=trial@zirbana.invalid", "commit", "--quiet", "--message", "files"])).await?;
    let taken = snapshot(home.path(), home.path(), Vec::new()).await?;
    Ok((home, taken))
}

async fn removed(docker: &Docker, image: &str) -> Result<(), Error> {
    match docker.remove_image(image, Some(RemoveImageOptions { force: true, ..RemoveImageOptions::default() }), None).await {
        Ok(_) | Err(Error::DockerResponseServerError { status_code: 404, message: _ }) => Ok(()),
        Err(error) => Err(error),
    }
}

#[tokio::test]
async fn two_builds_of_one_tree_give_one_image_id() -> Result<(), Box<dyn core::error::Error>> {
    async fn filed(taken: &Snapshot, name: &str) -> Result<String, Trial> {
        let files = Build::Files { folder: Path::new("./apps/docs/public") };
        let (file, held) = (Dockerfile::from(&files), serve_repository(taken).await?);
        let docker = local_docker().await?;
        let platform = observe_daemon(&docker).await?.platform;
        let app = App { dockerfile: &file, builder: &platform, platform: &platform, snapshot: taken, served: &held, env: &BTreeMap::new(), rebuild: "0", name };
        Ok(build(&docker, &app).await?.to_string())
    }
    let (_committed, taken) = committed().await?;
    let first = filed(&taken, "zirbana-trial-bases:once").await?;
    let second = filed(&taken, "zirbana-trial-bases:twice").await?;
    let docker = reached(&guested().await?)?;
    stream::iter(["zirbana-trial-bases:once", "zirbana-trial-bases:twice"]).then(|tag| removed(&docker, tag)).try_collect::<()>().await?;
    assert_eq!(second, first, "the epoch and the rewritten layer times make one input one image");
    Ok(())
}

#[tokio::test]
async fn a_base_image_the_daemon_holds_no_image_of_is_pulled_before_the_solve() -> Result<(), Box<dyn core::error::Error>> {
    const BASE: &str = "public.ecr.aws/docker/library/hello-world@sha256:1e4c05b897a751332ce85c7e9449da2d93514ea2dea6dbb0e2753c9e949b2bfa";
    const NAME: &str = "zirbana-trial-bases:resolved";
    let docker = local_docker().await?;
    let unheld = docker.inspect_image(BASE).await.map(drop);
    assert_matches!(unheld, Err(Error::DockerResponseServerError { status_code: 404, message: _ }), "the daemon holds no image of `{BASE}` before the build");
    let (_committed, taken) = committed().await?;
    let file = Dockerfile { text: format!("FROM scratch AS src\nARG {SOURCE}\nADD ${{{SOURCE}}} /\nFROM {BASE}\nCOPY --from=src notes.txt /\n"), bases: BTreeSet::from([BASE]) };
    let served = serve_repository(&taken).await?;
    let platform = observe_daemon(&docker).await?.platform;
    let app = App { dockerfile: &file, builder: &platform, platform: &platform, snapshot: &taken, served: &served, env: &BTreeMap::new(), rebuild: "0", name: NAME };
    let made = build(&docker, &app).await;
    let held = (docker.inspect_image(NAME).await.map(|inspected| inspected.id), docker.inspect_image(BASE).await.map(drop));
    removed(&docker, NAME).await?;
    removed(&docker, BASE).await?;
    assert_matches!(
        (made, held),
        (Ok(made), (Ok(Some(id)), Ok(()))) if made.to_string() == id,
        "a solve with no session takes no registry's token, so the driver pulls a base the daemon lacks first"
    );
    Ok(())
}

#[tokio::test]
async fn an_app_builds_on_a_machine_s_docker_from_this_computer_s_snapshot_through_a_forward_of_its_port() -> Result<(), Box<dyn core::error::Error>> {
    const RUN: &str = "zirbana-trial-s9-run";
    let machine = machine().await?;
    let docker = dialed(&machine)?;
    let (tag, wanted) = Box::pin(crate::bases_build_an_app::served(&docker, "node", NODE, async |snapshot| {
        let base = Base::Node(package("./apps/portfolio"));
        let read = read(&docker, &base, snapshot).await?;
        Ok((Dockerfile::from(&Build::Base { base: &base, closure: &read, file: ("apps/portfolio/zirbana/resources.js", "const proof = 1;\n"), served: None }), paths(&read)))
    }))
    .await?;
    let ran = async {
        let held = stated(&docker, &tag).await?;
        let trial = Project::Fixture { label: RUN.parse()?, own: None };
        let body = ContainerCreateBody { image: Some(tag.clone()), cmd: Some(vec!["dist/server.js".to_owned()]), labels: Some(labels(&trial)), ..ContainerCreateBody::default() };
        docker.create_container(Some(CreateContainerOptions { name: Some(RUN.to_owned()), ..CreateContainerOptions::default() }), body).await?;
        docker.start_container(RUN, None).await?;
        docker.wait_container(RUN, None).try_collect::<Vec<_>>().await?;
        let said = docker.logs(RUN, Some(LogsOptions { stdout: true, ..LogsOptions::default() })).map_ok(|output| output.into_bytes().to_vec()).try_concat().await?;
        Ok::<_, Box<dyn core::error::Error>>((held, String::from_utf8(said)?))
    }
    .await;
    docker.remove_container(RUN, Some(RemoveContainerOptions { force: true, ..RemoveContainerOptions::default() })).await.or_else(|error| match error {
        Error::DockerResponseServerError { status_code: 404, message: _ } => Ok(()),
        error => Err(error),
    })?;
    removed(&docker, &tag).await?;
    let (held, said) = ran?;
    assert_eq!(held, wanted, "on Linux, the machine's image holds the id its solve answered and the engine's labels");
    assert_eq!(said, "ui 1\n", "the image the machine's daemon built runs its app there");
    Ok(())
}

const BUSYBOX: &str = "busybox@sha256:80e38f9a1b39188b8bdb28879178edb322a4402b081a9aedda1924609decd6f6";

#[rstest]
#[case::secret_mount("RUN --mount=type=secret,id=token true")]
#[case::failing_step("RUN false")]
#[tokio::test]
async fn a_build_refused_answers_its_refusal_and_names_no_image(#[case] step: &str) -> Result<(), Box<dyn core::error::Error>> {
    const NAME: &str = "zirbana-trial-bases:refused-step";
    let docker = reached(&guested().await?)?;
    let platform = observe_daemon(&docker).await?.platform;
    let refused = solve(&docker, &format!("FROM {BUSYBOX}\n{step}\n"), [BUSYBOX], &platform, &platform, HashMap::new(), NAME).await;
    let named = docker.inspect_image(NAME).await.map(drop);
    removed(&docker, NAME).await?;
    assert_matches!(
        (&refused, named),
        (Err(ImageError::Unsolved { name, source: _ }), Err(Error::DockerResponseServerError { status_code: 404, message: _ })) if name == NAME,
        "a solve with no session refuses a secret mount as it refuses a failing step, by `BuildKit`'s status, and names no image: {refused:?}"
    );
    Ok(())
}
