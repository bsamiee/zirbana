//! Trials 13 and 15 of `docs/ARCHITECTURE.md` section 09 for slice S9 of `docs/research/phase-07-plan.md`, over the build of
//! `zirbana_drivers::docker::solve::solved`: one `Control.Solve` of `BuildKit` over gRPC on the daemon's own socket, with no session, refuses a
//! snapshot whose commit differs from its checksum naming both commits, gives one image id for two builds of one tree, builds over a base its
//! daemon lacks once the driver pulled it, since the solve takes no registry's token (gap 04.9 row 04), and builds a pnpm workspace app on a
//! machine's Docker through `docker system dial-stdio`, its builder fetching this computer's snapshot through a remote forward of the
//! repository's own port (decision 578).
//!
//! The cases build the apps of `bases_build_an_app`, each image named `zirbana-trial-bases:<case>` and removed by that name, and the case of a
//! base the daemon lacks removes the `hello-world` image it pulled. The machine's case runs where the variables of
//! `ssh_reaches_docker_on_a_machine` are set, and removes the image and the container `zirbana-trial-s9-run` it made there.

use core::assert_matches;
use std::collections::{BTreeMap, BTreeSet};

use bollard::Docker;
use bollard::errors::Error;
use bollard::models::ContainerCreateBody;
use bollard::query_parameters::{CreateContainerOptions, LogsOptions, RemoveContainerOptions, RemoveImageOptions};
use futures::TryStreamExt as _;
use tempfile::TempDir;
use zirbana_catalog::{Base, Build, bases, dockerfile};
use zirbana_drivers::docker::solve::{App, Reach, solved};
use zirbana_drivers::docker::{DriverError, daemon, dialed, reached};
use zirbana_drivers::git::{Snapshot, served, snapshot};

use crate::bases_build_an_app::{NODE, Trial, generated, package, paths, ran, read, stated};
use crate::ssh_reaches_docker_on_a_machine::machine;
use crate::support::socket;

type Failure = Box<dyn core::error::Error>;

/// A repository of the file server's app of `bases_build_an_app`, committed, with its snapshot.
async fn committed() -> Result<(TempDir, Snapshot), Trial> {
    let home = TempDir::new()?;
    for (path, bytes) in [("apps/docs/public/index.html", &b"<p>docs</p>\n"[..]), ("notes.txt", b"outside the folder served\n")] {
        let file = home.path().join(path);
        fs_err::tokio::create_dir_all(file.parent().unwrap_or_else(|| home.path())).await?;
        fs_err::tokio::write(file, bytes).await?;
    }
    ran("git", home.path(), &["init", "--quiet"]).await?;
    ran("git", home.path(), &["add", "--all"]).await?;
    ran("git", home.path(), &["-c", "user.name=zirbana-trial", "-c", "user.email=trial@zirbana.invalid", "commit", "--quiet", "--message", "files"]).await?;
    let taken = snapshot(home.path().to_owned(), Vec::new()).await?;
    Ok((home, taken))
}

/// Builds the file server's app of `taken` on this computer's Docker as `name`.
async fn built(taken: &Snapshot, name: &str) -> Result<String, Trial> {
    let files = Build::Files { folder: "./apps/docs/public" };
    let (dockerfile, bases, held) = (dockerfile(&files), bases(&files), served(&taken.repository).await?);
    let socket = socket().await?;
    let platform = daemon(&reached(&socket)?).await?.platform;
    let app = App { dockerfile: &dockerfile, bases: &bases, platform: &platform, snapshot: taken, served: &held, env: &BTreeMap::new(), rebuild: "0", name };
    Ok(solved(Reach::Socket(&socket), &app).await?)
}

/// Removes `image` from `docker`, gone already or not.
async fn removed(docker: &Docker, image: &str) -> Result<(), Error> {
    match docker.remove_image(image, Some(RemoveImageOptions { force: true, ..RemoveImageOptions::default() }), None).await {
        Ok(_) | Err(Error::DockerResponseServerError { status_code: 404, message: _ }) => Ok(()),
        Err(error) => Err(error),
    }
}

#[tokio::test]
async fn a_snapshot_whose_commit_is_not_its_checksum_is_refused_naming_both_commits() -> Result<(), Failure> {
    let (home, taken) = committed().await?;
    let named = [ran("git", home.path(), &["rev-parse", "HEAD"]).await?, ran("git", home.path(), &["rev-parse", "HEAD:"]).await?];
    let refused = built(&Snapshot { commit: taken.tree, ..taken }, "zirbana-trial-bases:refused").await;
    assert_matches!(
        &refused,
        Err(Trial::Build(DriverError::Built { name, source })) if name == "zirbana-trial-bases:refused" && named.iter().all(|named| source.message().contains(named.as_str())),
        "BuildKit's Git source refuses a ref whose commit differs from the checksum, naming both, got {refused:?}"
    );
    Ok(())
}

#[tokio::test]
async fn two_builds_of_one_tree_give_one_image_id() -> Result<(), Failure> {
    let (_home, taken) = committed().await?;
    let first = built(&taken, "zirbana-trial-bases:once").await?;
    let second = built(&taken, "zirbana-trial-bases:twice").await?;
    let docker = reached(&socket().await?)?;
    for tag in ["zirbana-trial-bases:once", "zirbana-trial-bases:twice"] {
        removed(&docker, tag).await?;
    }
    assert_eq!(second, first, "trial 15: the epoch and the rewritten layer times make one input one image");
    Ok(())
}

#[tokio::test]
async fn a_base_image_the_daemon_holds_no_image_of_is_pulled_before_the_solve() -> Result<(), Failure> {
    /// `hello-world` on ECR Public, the registry of the base pins, by the index digest it served on 2026-11-25, which no other case pulls.
    const BASE: &str = "public.ecr.aws/docker/library/hello-world@sha256:1e4c05b897a751332ce85c7e9449da2d93514ea2dea6dbb0e2753c9e949b2bfa";
    const NAME: &str = "zirbana-trial-bases:resolved";
    let docker = reached(&socket().await?)?;
    let unheld = docker.inspect_image(BASE).await.map(drop);
    assert_matches!(unheld, Err(Error::DockerResponseServerError { status_code: 404, message: _ }), "the daemon holds no image of `{BASE}` before the build");
    let (_home, taken) = committed().await?;
    let dockerfile = format!("FROM scratch AS src\nARG SOURCE\nADD ${{SOURCE}} /\nFROM {BASE}\nCOPY --from=src notes.txt /\n");
    let served = served(&taken.repository).await?;
    let platform = daemon(&docker).await?.platform;
    let app = App { dockerfile: &dockerfile, bases: &BTreeSet::from([BASE]), platform: &platform, snapshot: &taken, served: &served, env: &BTreeMap::new(), rebuild: "0", name: NAME };
    let made = solved(Reach::Socket(&socket().await?), &app).await;
    let held = (docker.inspect_image(NAME).await.map(|inspected| inspected.id), docker.inspect_image(BASE).await.map(drop));
    removed(&docker, NAME).await?;
    removed(&docker, BASE).await?;
    assert_matches!(
        (made, held),
        (Ok(made), (Ok(Some(id)), Ok(()))) if made == id,
        "gap 04.9 row 04: a solve with no session takes no registry's token, so the driver pulls a base the daemon lacks first"
    );
    Ok(())
}

#[tokio::test]
async fn an_app_builds_on_a_machine_s_docker_from_this_computer_s_snapshot_through_a_forward_of_its_port() -> Result<(), Failure> {
    const RUN: &str = "zirbana-trial-s9-run";
    let machine = machine().await?;
    let docker = dialed(&machine)?;
    let (tag, wanted) = crate::bases_build_an_app::served(Reach::Machine(&machine), "node", NODE, async |snapshot| {
        let base = Base::Node(package("./apps/portfolio"));
        let read = read(&docker, &base, snapshot).await?;
        Ok(generated(&Build::Base { base: &base, closure: &read, file: ("apps/portfolio/zirbana/resources.js", "const proof = 1;\n"), served: None }, paths(&read)))
    })
    .await?;
    let ran = async {
        let held = stated(&docker, &tag).await?;
        let body = ContainerCreateBody { image: Some(tag.clone()), cmd: Some(vec!["dist/server.js".to_owned()]), ..ContainerCreateBody::default() };
        docker.create_container(Some(CreateContainerOptions { name: Some(RUN.to_owned()), ..CreateContainerOptions::default() }), body).await?;
        docker.start_container(RUN, None).await?;
        docker.wait_container(RUN, None).try_collect::<Vec<_>>().await?;
        let said = docker.logs(RUN, Some(LogsOptions { stdout: true, ..LogsOptions::default() })).map_ok(|output| output.into_bytes().to_vec()).try_concat().await?;
        Ok::<_, Failure>((held, String::from_utf8(said)?))
    }
    .await;
    docker.remove_container(RUN, Some(RemoveContainerOptions { force: true, ..RemoveContainerOptions::default() })).await.or_else(|error| match error {
        Error::DockerResponseServerError { status_code: 404, message: _ } => Ok(()),
        error => Err(error),
    })?;
    removed(&docker, &tag).await?;
    let (held, said) = ran?;
    assert_eq!(held, wanted, "trial 13 on Linux: the machine's image holds the id its solve answered and the engine's labels");
    assert_eq!(said, "ui 1\n", "the image the machine's daemon built runs its app there");
    Ok(())
}
