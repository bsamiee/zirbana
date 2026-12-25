use core::assert_matches;
use core::error::Error;
use core::num::NonZero;
use core::pin::pin;

use bollard::models::ContainerCreateBody;
use futures::future::{Either, select};
use nonempty_collections::{NEVec, nev};
use rstest::rstest;
use zirbana_build::{Application, BuildError, Content, Ecosystem};
use zirbana_deployment::ownership::{NAMESPACE, WorkloadLabel};
use zirbana_docker::containers::exec::Limits;
use zirbana_docker::containers::health::{Check, Probe};
use zirbana_docker::images::Image;
use zirbana_docker::{ContainerSpec, Project};

use crate::image::{application, built, captured, evaluating, loaded, repository, working};
use crate::support::container::run_image;
use crate::support::endpoint::local_docker;
use crate::support::{own_project, unique};

// --- [TESTS] ---------------------------------------------------------------------------

#[rstest]
#[case::node(
    "node",
    Ecosystem::Node { folder: "./apps/portfolio".into() },
    &["apps/portfolio", "packages/ui"],
    ("apps/portfolio/zirbana/resources.js", "const proof = 37;\n"),
    &["dist/server.js"],
    "ui 37\n"
)]
#[case::npm(
    "npm",
    Ecosystem::Node { folder: "./apps/portfolio".into() },
    &["apps/portfolio", "packages/ui"],
    ("apps/portfolio/zirbana/resources.js", "const proof = 37;\n"),
    &["dist/server.js"],
    "ui 37\n"
)]
#[case::yarn(
    "yarn",
    Ecosystem::Node { folder: "./apps/portfolio".into() },
    &["apps/portfolio", "packages/ui"],
    ("apps/portfolio/zirbana/resources.js", "const proof = 37;\n"),
    &["dist/server.js"],
    "ui 37\n"
)]
#[case::bun(
    "bun",
    Ecosystem::Node { folder: "./apps/portfolio".into() },
    &["apps/portfolio", "packages/ui"],
    ("apps/portfolio/zirbana/resources.js", "const proof = 37;\n"),
    &["bun", "dist/server.js"],
    "ui 37\n"
)]
#[case::node_outside_a_workspace("lone", Ecosystem::Node { folder: "./".into() }, &[""], ("zirbana/resources.js", "const proof = 37;\n"), &["dist/server.js"], "lone 37 on 24\n")]
#[case::python(
    "python",
    Ecosystem::Python { folder: "./services/apps/ingest".into() },
    &["services/apps/ingest", "services/packages/lib"],
    ("services/apps/ingest/ingest/app_resources/__init__.py", "proof = 37\n"),
    &["ingest"],
    "lib 37\n"
)]
#[case::python_that_installs_no_package(
    "python",
    Ecosystem::Python { folder: "./services/apps/web".into() },
    &["services/apps/web", "services/packages/lib"],
    ("services/apps/web/app_resources.py", "proof = 37\n"),
    &["python", "main.py"],
    "web lib 37\n"
)]
#[case::rust(
    "rust",
    Ecosystem::Rust { folder: "./apps/tiler".into(), binary: None },
    &["apps/tiler", "crates/geo"],
    ("apps/tiler/backend/mod.rs", "pub const PROOF: u8 = 37;\n"),
    &["tiler"],
    "geo 37\n"
)]
#[case::dotnet(
    "dotnet",
    Ecosystem::Dotnet { project: "./apps/api/Api.csproj".into() },
    &["apps/api", "libs/Shared"],
    ("apps/api/zirbana/Zirbana.g.cs", "namespace Zirbana;\n\npublic static class Proof { public const int Value = 37; }\n"),
    &["./Api"],
    "shared 37\n"
)]
#[tokio::test]
async fn an_app_is_built_from_its_own_closure_and_its_image_runs(
    #[case] case: &str,
    #[case] ecosystem: Ecosystem,
    #[case] sources: &[&str],
    #[case] generated: (&str, &str),
    #[case] command: &[&str],
    #[case] printed: &str,
) -> Result<(), Box<dyn Error>> {
    let docker = local_docker().await?;
    let application = application(ecosystem);
    let inputs = application.inputs(working(case).await?.manifests().await?, evaluating(&docker, &docker.daemon().await?.platform)?).await?;
    assert_eq!(inputs.sources.iter().map(String::as_str).collect::<Vec<_>>(), sources, "the app and what it depends on");
    let image = Box::pin(built(&docker, case, Content::Application(application), &[generated])).await?;
    let (_, status, stdout, stderr) = run_image(&docker, &image.reference, command).await?;
    assert_eq!((status, String::from_utf8_lossy(&stdout).as_ref(), String::from_utf8_lossy(&stderr).as_ref()), (0, printed, ""));
    Ok(())
}

#[tokio::test]
async fn a_folder_is_served_with_each_byte_mode_and_link_and_nothing_beside_it() -> Result<(), Box<dyn Error>> {
    let (docker, project) = (local_docker().await?, Project::new(NAMESPACE, unique("host-files")));
    own_project(&docker, &project.to_string())?;
    let content = Content::Files { folder: "./apps/docs/public".into(), from: None };
    let image = Box::pin(built(&docker, "files", content, &[])).await?;
    let probe = Probe { check: Some(Check::Http { port: const { NonZero::new(80).unwrap() }, path: "/index.html".to_owned() }), .. };
    let body = ContainerCreateBody { env: Some(vec!["SERVER_ROOT=/public".to_owned()]), ..ContainerCreateBody::default() };
    let spec = ContainerSpec { identity: "files".to_owned(), name: project.container_name("files"), project, image, body, probe, .. };
    let id = docker.converge(&spec).await.map_err(|failures| format!("{failures:?}"))?;
    let words = include_bytes!("../fixtures/bases/files/apps/docs/public/words.bin");
    assert_eq!(docker.read_file(&id, "/public/words.bin", Limits { .. }).await?.as_deref(), Some(words.as_slice()), "a file longer than one chunk of the transfer");
    let mode = async |path: &str| docker.file_status(&id, path).await.map(|held| held.map(|held| (held.file_mode & 0o777, held.link_target.is_empty())));
    assert_eq!((mode("/public/index.html").await?, mode("/public/words.bin").await?), (Some((0o644, true)), Some((0o755, true))));
    assert_eq!((mode("/public/home.html").await?.map(|(_, plain)| plain), mode("/public/notes.txt").await?), (Some(false), None));
    Ok(())
}

#[tokio::test]
async fn a_folder_of_thousands_of_small_files_is_built() -> Result<(), Box<dyn Error>> {
    let (docker, run) = (local_docker().await?, unique("page"));
    let pages = (0..8_000).map(|page| (format!("apps/docs/public/pages/{page}.html"), format!("{run} {page}"))).collect::<Vec<_>>();
    let pages = pages.iter().map(|(path, text)| (path.as_str(), text.as_str())).collect::<Vec<_>>();
    let image = Box::pin(built(&docker, "files", Content::Files { folder: "./apps/docs/public".into(), from: None }, &pages)).await?;
    assert!(docker.acquire(&image, None).await?.has_digest(&image.digest));
    Ok(())
}

#[tokio::test]
async fn a_refused_build_returns_what_its_command_said_and_names_no_image() -> Result<(), Box<dyn Error>> {
    let (docker, script) = (local_docker().await?, "printf 'fixture refused the build\\n' >&2; exit 17");
    let application = Application { command: Some(nev!["sh".to_owned(), "-c".to_owned(), script.to_owned()]), ..application(Ecosystem::Node { folder: "./".into() }) };
    let repository = repository(&docker)?;
    let capture = captured(&docker, "lone", Content::Application(application), &[], repository.repository()).await?;
    let refused = loaded(&docker, &capture, &repository).await;
    assert_matches!(refused.as_ref().map_err(NEVec::first), Err(BuildError::Solve { step: Some(_), output, status, .. }) if output.as_ref() == "fixture refused the build" && status.message().contains("exit code: 17"));
    assert_eq!(docker.image(&capture.definition().published_in(&repository).whole(), None).await?, None);
    Ok(())
}

#[tokio::test]
async fn a_build_ends_with_its_image_while_another_home_removes_images_without_a_name() -> Result<(), Box<dyn Error>> {
    let (docker, bound) = (local_docker().await?, const { NonZero::new(4).unwrap() });
    for _ in 0..4 {
        let repository = repository(&docker)?;
        let capture = captured(&docker, "files", Content::Files { folder: "./apps/docs/public".into(), from: None }, &[], repository.repository()).await?;
        let key = NAMESPACE.key(WorkloadLabel::Build);
        let is_needed = |held: &Image| held.label(&key) != Some(repository.repository()) || !held.names.is_empty();
        let pruning = pin!(async {
            loop {
                if let Err(failures) = docker.prune_images(is_needed, bound).await {
                    break failures;
                }
            }
        });
        let image = match select(pin!(loaded(&docker, &capture, &repository)), pruning).await {
            Either::Left((image, _)) => image.map_err(|failures| format!("{failures:?}"))?,
            Either::Right((failures, _)) => return Err(format!("{failures:?}").into()),
        };
        assert!(docker.image(&image.reference, None).await?.is_some_and(|held| held.has_digest(&image.digest)), "{image}");
    }
    Ok(())
}
