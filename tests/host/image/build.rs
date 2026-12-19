use core::assert_matches;
use std::collections::{BTreeMap, HashMap};
use std::path::Path;

use bollard::errors::Error;
use bollard::query_parameters::InspectImageOptions;
use futures::{StreamExt, TryStreamExt, stream};
use rstest::rstest;
use tempfile::TempDir;
use tokio::process::Command;
use zirbana_docker::observe_daemon;
use zirbana_image::{App, Build, Dockerfile, ImageError, Snapshot, build, serve_repository, snapshot, solve};

use crate::image::bases::{Trial, ran};
use crate::support::{Cleanup, local_docker, unique};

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
    let docker = local_docker().await?;
    let repository = unique("host-build");
    let [first, second] = [format!("{repository}:once"), format!("{repository}:twice")];
    let cleanup = Cleanup::images(&docker, vec![first.clone(), second.clone()]);
    let outcome = async { Ok::<_, Trial>((filed(&taken, &first).await?, filed(&taken, &second).await?)) }.await;
    let cleaned = cleanup.closed().await;
    let (first, second) = outcome?;
    cleaned?;
    assert_eq!(second, first, "the epoch and the rewritten layer times make one input one image");
    Ok(())
}

const BUSYBOX: &str = "busybox@sha256:80e38f9a1b39188b8bdb28879178edb322a4402b081a9aedda1924609decd6f6";

#[rstest]
#[case::secret_mount("RUN --mount=type=secret,id=token true")]
#[case::failing_step("RUN false")]
#[tokio::test]
async fn a_build_refused_answers_its_refusal_and_names_no_image(#[case] step: &str) -> Result<(), Box<dyn core::error::Error>> {
    let name = unique("host-refused-build");
    let docker = local_docker().await?;
    let cleanup = Cleanup::images(&docker, vec![name.clone()]);
    let platform = observe_daemon(&docker).await?.platform;
    let refused = solve(&docker, &format!("FROM {BUSYBOX}\n{step}\n"), [BUSYBOX], &platform, &platform, HashMap::new(), &name).await;
    let named = docker.inspect_image(&name, None::<InspectImageOptions>).await.map(drop);
    cleanup.closed().await?;
    assert_matches!(
        (&refused, named),
        (Err(ImageError::Unsolved { name: wanted, .. }), Err(Error::DockerResponseServerError { status_code: 404, message: _ })) if wanted == &name,
        "a solve with no session refuses a secret mount as it refuses a failing step, by `BuildKit`'s status, and names no image: {refused:?}"
    );
    Ok(())
}
