use core::error::Error;
use core::mem;
use core::net::SocketAddr;
use std::collections::{BTreeMap, BTreeSet};
use std::io::Read;
use std::process::Command;
use std::sync::Arc;

use nonempty_collections::{NEVec, nev};
use oci_spec::distribution::Reference;
use oci_spec::image::MediaType;
use reqwest::header::ACCEPT;
use tempfile::TempDir;
use zirbana_build::ecosystems::evaluation::Evaluation;
use zirbana_build::{Application, Artifact, Build, BuildError, Builder, Capture, Content, Destination, Ecosystem, Image, WorkingTree};
use zirbana_docker::Docker;
use zirbana_docker_tests::{Object, registry};
use zirbana_faults::{Fault, Line, sweep, wire};
use zirbana_registry::{AuthConfig, Client, PinnedImage, platforms};

use crate::image::{application, captured};
use crate::support::container::run_image;
use crate::support::endpoint::local_docker;
use crate::support::{own, unique};

// --- [FIXTURES] ------------------------------------------------------------------------

type Outcome<T> = Result<T, Box<dyn Error>>;

fn client() -> Client { Client::new(AuthConfig::default()) }

fn named(host: &str, repository: &str) -> Reference { Reference::with_tag(host.to_owned(), repository.to_owned(), String::new()) }

async fn page(names: &[&str]) -> Outcome<Capture> {
    const FOLDER: &str = "site";
    let checkout = TempDir::new()?;
    fs_err::create_dir(checkout.path().join(FOLDER))?;
    fs_err::write(checkout.path().join(FOLDER).join("index.html"), unique("page"))?;
    let platforms = NEVec::try_from_vec(names.iter().filter_map(|name| platforms::parse(name)).collect()).ok_or("a platform")?;
    let image = Image { content: Content::Files { folder: FOLDER.into(), from: None }, platforms, .. };
    let unasked = async |_: Evaluation<'_>| Ok::<_, BuildError>(Vec::new());
    Ok(WorkingTree::read(checkout.path()).await?.capture(&image, unasked).await?)
}

async fn published(docker: &Docker, capture: &Capture, repository: &Reference) -> Result<PinnedImage, NEVec<BuildError>> {
    let (registry, builders) = (client(), [Builder::docker(docker).await?]);
    capture.build(&Build { registry: &registry, repository, destination: Destination::Registry(&builders), .. }).await
}

fn shown(failures: impl Into<Vec<BuildError>>) -> Box<dyn Error> { format!("{:?}", failures.into()).into() }

// --- [TESTS] ---------------------------------------------------------------------------

#[tokio::test]
async fn runners_that_publish_one_capture_together_end_with_one_image_for_every_platform() -> Outcome<()> {
    let (docker, repository, capture) = (local_docker().await?, named(&registry(None)?, "apps"), page(&["linux/amd64", "linux/arm64"]).await?);
    own(&docker, &[Object::Image(&format!("{}/apps", repository.registry()))])?;
    let (image, other) = Box::pin(async { tokio::join!(published(&docker, &capture, &repository), published(&docker, &capture, &repository)) }).await;
    let image = &image.map_err(shown)?;
    assert_eq!(&other.map_err(shown)?, image);
    let registry = client();
    let (_, built) = registry.resolve(&capture.definition().published_in(&repository)).await?;
    assert_eq!(built.iter().map(|platform| platforms::display(platform).to_string()).collect::<BTreeSet<_>>(), ["linux/amd64", "linux/arm64"].map(str::to_owned).into());
    let platform = &docker.daemon().await?.platform;
    let index = reqwest::Client::new().get(format!("http://{}/v2/apps/manifests/{}", repository.registry(), image.digest)).header(ACCEPT, MediaType::ImageIndex.to_string());
    assert!(index.send().await?.text().await?.contains("attestation-manifest"), "{image} states its provenance");
    assert_eq!(Capture::fetch(&registry, image).await?.as_ref().map(Capture::definition), Some(capture.definition()), "the capture {image} refers to");
    assert!(docker.acquire(image, Some(platform)).await?.has_digest(&image.digest));
    assert_eq!(run_image(&docker, &image.reference, &["--version"]).await?.1, 0, "{image} runs");
    Ok(())
}

#[tokio::test]
async fn a_publication_cut_at_any_write_is_finished_by_a_runner_without_the_checkout() -> Outcome<()> {
    let (docker, host) = (local_docker().await?, registry(None)?);
    let server = host.parse::<SocketAddr>()?;
    let run = async |line: &Arc<Line>| {
        let (apps, registry, capture) = (unique("apps"), client(), page(&["linux/amd64"]).await?);
        let (repository, digest) = (named(&host, &apps), capture.definition().digest());
        let (relay, wire) = wire::http_over_tcp(server, line, |method, _| !matches!(method.as_str(), "GET" | "HEAD")).await?;
        drop(line.until_killed(Box::pin(published(&docker, &capture, &named(&relay.to_string(), &apps)))).await);
        drop(wire);
        let finished = match Capture::find(&registry, &repository, &digest).await? {
            None => published(&docker, &capture, &repository).await.map_err(shown)?,
            Some(Artifact::Capture(left)) => published(&docker, &left, &repository).await.map_err(shown)?,
            Some(Artifact::Image(image)) => image,
        };
        let found = Capture::find(&registry, &repository, &digest).await?;
        assert!(matches!(&found, Some(Artifact::Image(image)) if image.digest == finished.digest), "{found:?} after {line}");
        assert_eq!(Capture::fetch(&registry, &finished).await?.map(|held| held.definition().digest()), Some(digest), "the capture after {line}");
        registry.copy(&finished, &named(&host, &format!("{apps}-copied")).clone_with_digest(finished.digest.to_string())).await?;
        Outcome::Ok(())
    };
    sweep(Fault::KilledAfter, 4, async |line| Box::pin(run(line)).await).await.map(drop).map_err(|broken| broken.to_string().into())
}

#[tokio::test]
async fn a_secret_of_a_build_reaches_its_command_and_nothing_that_is_published() -> Outcome<()> {
    let (docker, host, secret, argument) = (local_docker().await?, registry(None)?, unique("secret"), unique("argument"));
    let script = format!(r#"test "$TOKEN" = "$(printf %s '{}' | rev)" && mkdir dist && echo "$VISIBLE" > dist/server.js"#, secret.chars().rev().collect::<String>());
    let stated = Application {
        command: Some(nev!["sh".to_owned(), "-c".to_owned(), script]),
        arguments: BTreeMap::from([("VISIBLE".parse()?, argument.clone())]),
        secrets: ["TOKEN".parse()?].into(),
        ..application(Ecosystem::Node { folder: "./".into(), .. })
    };
    let capture = captured(&docker, "lone", Content::Application(stated), &[], "secret").await?;
    let (repository, registry, builders) = (named(&host, "apps"), client(), [Builder::docker(&docker).await?]);
    let (unset, supplied) = (BTreeMap::new(), BTreeMap::from([("TOKEN".to_owned(), secret.clone().into())]));
    let build = |secrets| Build { registry: &registry, repository: &repository, destination: Destination::Registry(&builders), secrets, .. };
    let refused = capture.build(&build(&unset)).await;
    assert!(matches!(refused.as_ref().map_err(NEVec::first), Err(BuildError::Secret { name }) if name.to_string() == "TOKEN"), "{refused:?}");
    capture.build(&build(&supplied)).await.map_err(shown)?;
    let server = zirbana_docker_tests::docker(&["ps", "--quiet", "--filter", &format!("publish={}", host.rsplit(':').next().unwrap_or_default())], "")?;
    let stored = Command::new("docker").args(["cp", &format!("{server}:/var/lib/registry"), "-"]).output()?.stdout;
    let mut found = BTreeSet::new();
    for entry in tar::Archive::new(stored.as_slice()).entries()? {
        let mut bytes = Vec::new();
        entry?.read_to_end(&mut bytes)?;
        if bytes.starts_with(&[0x1F, 0x8B]) {
            let packed = mem::take(&mut bytes);
            flate2::read::GzDecoder::new(packed.as_slice()).read_to_end(&mut bytes)?;
        }
        found.extend([&secret, &argument].into_iter().filter(|text| bytes.windows(text.len()).any(|window| window == text.as_bytes())));
    }
    assert_eq!(found, [&argument].into(), "the argument is found where the secret is not");
    Ok(())
}
