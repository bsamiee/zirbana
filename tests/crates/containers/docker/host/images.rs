use core::{assert_matches, num::NonZero};
use std::collections::{BTreeMap, HashMap};

use bollard::body_full;
use bollard::query_parameters::{ImportImageOptions, RemoveImageOptions};
use futures::TryStreamExt;
use itertools::Itertools;
use nonempty_collections::nev;
use oci_spec::distribution::Reference;
use oci_spec::image::{ConfigBuilder, Platform};
use uuid::Uuid;
use zirbana_docker::{ContainerSpec, Docker, DockerError, images::Image};
use zirbana_docker_tests::{Object, own, registry};
use zirbana_registry::layout::{Kind, Layer};
use zirbana_registry::{AuthConfig, Client, Credential, Layout, PinnedImage, RegistryError, platforms};

use crate::{Outcome, echoing, engine, project, shown};

// --- [FIXTURES] ------------------------------------------------------------------------

const USERS: &str = "ann:$2y$05$T1bUff/Pw2oIjkdgkZ.1..hL/wYIQMDY10K1.fC7IpstMVreEUYKu";

fn unique() -> String { format!("zirbana-docker-images/{}", Uuid::new_v4().simple()) }

async fn packed(repository: &str, platform: Platform, volumes: &[&str]) -> Outcome<Layout> {
    own(None, &[Object::Image(repository)])?;
    let labels = HashMap::from([(repository.to_owned(), String::new())]);
    let volumes = volumes.iter().map(|&path| path.to_owned()).collect::<Vec<_>>();
    let config = ConfigBuilder::default().cmd(["/none".to_owned()]).volumes(volumes).labels(labels).build()?;
    Ok(Layout::pack([(Kind::Image(platform, Box::new(config)), |_: &mut Layer<'_>| Ok(()))]).await?)
}

pub(super) async fn imported(engine: &Docker, repository: &str, volumes: &[&str]) -> Outcome<(Platform, Image)> {
    let platform = engine.daemon().await?.platform;
    let image = engine.import_image(&packed(repository, platform.clone(), volumes).await?, &platform).await?;
    engine.tag_image(image.id.as_ref(), &format!("docker.io/{repository}:first")).await?;
    Ok((platform, image))
}

// --- [TESTS] ---------------------------------------------------------------------------

#[tokio::test]
async fn import_restores_a_missing_tag_for_existing_image_content() -> Outcome<()> {
    let (engine, repository) = (engine()?, unique());
    let (platform, held) = imported(&engine, &repository, &[]).await?;
    let name = format!("docker.io/{repository}:second");
    engine.tag_image(held.id.as_ref(), &name).await?;
    let layout = engine.export_image(&name, &nev![platform.clone()]).await?;
    assert_eq!(layout.names(), core::slice::from_ref(&name), "names in the exported layout");
    engine.api().remove_image(&name, None::<RemoveImageOptions>, None).await?;
    let received = engine.import_image(&layout, &platform).await?;
    let named = engine.image(&format!("{name}@{}", held.id), Some(&platform)).await?;
    assert_eq!((&received.id, named.map(|image| image.id).as_ref()), (&held.id, Some(&held.id)), "the image under {name}");
    Ok(())
}

#[tokio::test]
async fn pruning_preserves_every_tag_of_an_image_in_use() -> Outcome<()> {
    let (engine, project, repository) = (engine()?, project("images")?, unique());
    let (_, image) = imported(&engine, &repository, &[]).await?;
    engine.tag_image(image.id.as_ref(), &format!("docker.io/{repository}:second")).await?;
    let container = engine.create(&ContainerSpec { image: image.reference(), ..echoing(&project, "web") }).await?;
    let prune = async || engine.prune_images(None, |held, _| held.label(&repository).is_none(), NonZero::<usize>::MIN).await.map_err(shown);
    assert_eq!(prune().await?, Vec::<String>::new(), "names removed while {container} exists");
    let names = engine.image(image.id.as_ref(), None).await?.ok_or("the engine lost the image")?.names;
    assert_eq!(names.len(), 2, "{names:?} are the names left");
    engine.remove(&container).await?;
    assert_eq!(prune().await?.into_iter().sorted().collect::<Vec<_>>(), names.into_iter().sorted().collect::<Vec<_>>(), "names removed after {container}");
    assert_eq!(engine.image(image.id.as_ref(), None).await?, None, "the image goes with its last name");
    Ok(())
}

#[tokio::test]
async fn publishing_and_pulling_private_images_require_registry_credentials() -> Outcome<()> {
    let (engine, host) = (engine()?, registry(Some(USERS))?);
    let layout = packed(&format!("{host}/apps"), engine.daemon().await?.platform, &[]).await?;
    let target = Reference::with_tag(host.clone(), "apps".to_owned(), "private".to_owned());
    let refused = Client::new(AuthConfig::default()).publish(&layout, &target).await;
    assert_matches!(refused, Err(RegistryError::Unauthorized { host: named, .. }) if named.to_string() == host);
    let signed = Client::new(AuthConfig { hosts: BTreeMap::from([(host.parse()?, Credential::Password("ann".to_owned(), "sesame".into()))]), ..AuthConfig::default() });
    let anonymous = PinnedImage { credential: None, ..signed.publish(&layout, &target).await? };
    assert_matches!(engine.acquire(&anonymous, None).await, Err(DockerError::Operation { operation: "pull", .. }));
    let held = signed.find(&target).await?.ok_or("the image that was published")?;
    assert_eq!(&engine.acquire(&held, None).await?.id, layout.digest());
    Ok(())
}

#[tokio::test]
async fn an_incomplete_image_is_pulled_again() -> Outcome<()> {
    let (engine, host) = (engine()?, registry(None)?);
    let repository = format!("{host}/apps");
    let mut variants = Vec::new();
    for architecture in ["amd64", "arm64"] {
        variants.push(packed(&repository, platforms::new("linux".into(), architecture.into(), None), &[]).await?);
    }
    let target = Reference::with_tag(host, "apps".to_owned(), "current".to_owned());
    let whole = Layout::join(variants, Some(&target))?;
    let image = Client::new(AuthConfig::default()).publish(&whole, &target).await?;
    let root = format!("blobs/sha256/{}", whole.digest().digest());
    let mut bare = tar::Builder::new(Vec::new());
    let archive = whole.archive()?.try_collect::<Vec<_>>().await?.concat();
    for entry in tar::Archive::new(archive.as_slice()).entries()? {
        let entry = entry?;
        if ["oci-layout", "index.json", &root].contains(&entry.path()?.to_str().unwrap_or_default()) {
            bare.append(&entry.header().clone(), entry)?;
        }
    }
    let imported = body_full(bare.into_inner()?.into());
    engine.api().import_image(ImportImageOptions { quiet: true, platform: None }, imported, None).try_for_each(async |_| Ok(())).await?;
    assert_eq!(engine.image(&image.reference, None).await?, None);
    let acquired = engine.acquire(&image, None).await?;
    assert_eq!((&acquired.id, acquired.label(&repository)), (&image.digest, Some("")), "{acquired:?}");
    Ok(())
}
