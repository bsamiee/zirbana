use core::error::Error;
use core::time::Duration;
use std::collections::BTreeSet;
use std::io;
use std::path::Path;

use nonempty_collections::{NEVec, nev};
use oci_spec::distribution::Reference;
use oci_spec::image::{Arch, Os};
use tempfile::TempDir;
use tokio::time::{sleep, timeout};
use zirbana_build::{Artifact, Build, BuildError, Builder, Capture, Content, Destination, Image, WorkingTree};
use zirbana_docker::Docker;
use zirbana_docker_tests::Object;
use zirbana_registry::{AuthConfig, Client, PinnedImage, platforms};

use crate::image::bases::Trial;
use crate::support::container::run_image;
use crate::support::endpoint::local_docker;
use crate::support::registry::started;
use crate::support::{own, unique};

async fn captured(checkout: &Path) -> Result<Capture, Trial> {
    let folder = checkout.join("public");
    fs_err::tokio::create_dir_all(&folder).await?;
    fs_err::tokio::write(folder.join("index.html"), unique("page")).await?;
    let snapshots = TempDir::new()?;
    let content = Content::Files { folder: "public".into(), from: None };
    let platforms = nev![platforms::new(Os::Linux, Arch::ARM64, None), platforms::new(Os::Linux, Arch::Amd64, None)];
    let request = Image { content, platforms, .. };
    WorkingTree::read(snapshots.path(), checkout).await?.capture(&request, async |_| Err(Trial::from(io::Error::other("a folder of files needs no evaluation")))).await
}

async fn published(docker: &Docker, capture: &Capture, repository: &Reference) -> Result<PinnedImage, NEVec<BuildError>> {
    let (registry, builders) = (Client::new(AuthConfig::default()), [Builder::docker(docker).await?]);
    capture.build(&Build { registry: &registry, repository, destination: Destination::Registry(&builders), .. }).await
}

#[tokio::test]
async fn runners_that_publish_one_capture_together_end_with_one_image() -> Result<(), Box<dyn Error>> {
    let (docker, checkout) = (local_docker().await?, TempDir::new()?);
    let (repository, capture) = (started().await?, captured(checkout.path()).await?);
    own(&docker, &[Object::Image(&format!("{}/{}", repository.registry(), repository.repository()))])?;
    let [first, second] = <[_; 2]>::from(tokio::join!(published(&docker, &capture, &repository), published(&docker, &capture, &repository))).map(|image| image.map_err(Trial::from));
    let (first, second) = (first?, second?);
    assert_eq!(first, second, "both runners of {repository}");

    let registry = Client::new(AuthConfig::default());
    let found = Capture::find(&registry, &repository, &capture.definition().digest()).await?;
    assert!(matches!(&found, Some(Artifact::Image(image)) if *image == first), "a third runner finds {first}, got {found:?}");
    let inspected = registry.find(&capture.definition().published_in(&repository)).await?.ok_or("the capture's tag names no image")?;
    let runs = inspected.variants.iter().map(|variant| platforms::display(&variant.platform).to_string()).collect::<BTreeSet<_>>();
    assert_eq!(runs, BTreeSet::from(["linux/amd64", "linux/arm64"].map(str::to_owned)), "platforms of {first}");
    let platform = &docker.daemon().await?.platform;
    assert!(!registry.attestations(&inspected.image, inspected.variant(platform)?).await?.is_empty(), "{first} states its provenance");
    assert_eq!(Capture::fetch(&registry, &first).await?.definition(), capture.definition(), "the capture {first} refers to");
    let pulled = docker.acquire(&first, Some(platform)).await?;
    assert!(pulled.has_digest(&first.digest), "Docker pulled {first} for {}, got {pulled:?}", platforms::display(platform));
    let (_, status, help, _) = run_image(&docker, &first.reference, &["--version"]).await?;
    assert_eq!(status, 0, "{}", String::from_utf8_lossy(&help));
    Ok(())
}

#[tokio::test]
async fn a_runner_without_the_checkout_finishes_an_interrupted_build() -> Result<(), Box<dyn Error>> {
    let (docker, checkout) = (local_docker().await?, TempDir::new()?);
    let (repository, capture) = (started().await?, captured(checkout.path()).await?);
    let (registry, digest) = (Client::new(AuthConfig::default()), capture.definition().digest());
    let absent = Capture::find(&registry, &repository, &digest).await?;
    assert!(absent.is_none(), "nothing is published yet, got {absent:?}");
    let left = tokio::select! {
        ended = published(&docker, &capture, &repository) => Err(format!("the first build ended before its interruption: {ended:?}")),
        found = timeout(Duration::from_secs(20), async {
            loop {
                match Capture::find(&registry, &repository, &digest).await {
                    Ok(None) => sleep(Duration::from_millis(5)).await,
                    found => break found,
                }
            }
        }) => Ok(found??),
    }?;
    drop(checkout);
    let Some(Artifact::Capture(left)) = left else { return Err(format!("the interrupted build left {left:?}").into()) };
    assert_eq!(left.definition(), capture.definition(), "the capture in {repository}");
    let image = published(&docker, &left, &repository).await.map_err(Trial::from)?;
    let found = Capture::find(&registry, &repository, &digest).await?;
    assert!(matches!(&found, Some(Artifact::Image(named)) if *named == image), "{repository} names {image}, got {found:?}");
    Ok(())
}
