use core::{assert_matches, num::NonZero};
use std::collections::{BTreeMap, HashMap};
use std::{io, sync::Arc};

use bollard::body_full;
use bollard::query_parameters::{ImportImageOptions, RemoveImageOptions};
use futures::TryStreamExt;
use itertools::Itertools;
use nonempty_collections::nev;
use oci_spec::distribution::Reference;
use oci_spec::image::{ConfigBuilder, Platform};
use uuid::Uuid;
use zirbana_docker::{ContainerSpec, DockerError};
use zirbana_docker_tests::{Object, Service, own};
use zirbana_registry::layout::Layer;
use zirbana_registry::{AuthConfig, Client, Credential, Layout, PinnedImage, platforms};

use super::{Outcome, Shop};

// --- [FIXTURES] ------------------------------------------------------------------------

pub(super) async fn imported(shop: &Shop, repository: &str, volumes: &[&str]) -> Outcome<(Platform, PinnedImage)> {
    let platform = shop.daemon().await?.platform;
    let image = shop.import_image(&packed(repository, platform.clone(), volumes).await?, &platform).await?;
    let name = Reference::with_tag("docker.io".to_owned(), repository.to_owned(), "first".to_owned());
    shop.tag_image(image.id.as_ref(), &name.whole()).await?;
    Ok((platform, PinnedImage::new(&name, image.id)))
}

fn unique() -> String { format!("zirbana-docker-images/{}", Uuid::new_v4().simple()) }

async fn packed(repository: &str, platform: Platform, volumes: &[&str]) -> Outcome<Layout> {
    own(None, &[Object::Image(repository)])?;
    let labels = HashMap::from([(repository.to_owned(), String::new())]);
    let volumes = volumes.iter().map(|&path| path.to_owned()).collect::<Vec<_>>();
    let config = ConfigBuilder::default().cmd(["/none".to_owned()]).volumes(volumes).labels(labels).build()?;
    let content = repository.as_bytes().to_vec();
    let write = move |files: &mut Layer<'_>| {
        let mut header = tar::Header::new_gnu();
        header.set_size(u64::try_from(content.len()).map_err(io::Error::other)?);
        header.set_mode(0o644);
        files.append_data(&mut header, "repository", content.as_slice())
    };
    Ok(Layout::pack([(platform, config, write)]).await?)
}

// --- [TESTS] ---------------------------------------------------------------------------

#[tokio::test]
async fn import_restores_a_missing_tag_for_existing_image_content() -> Outcome<()> {
    let (shop, repository) = (Shop::open("images")?, unique());
    let (platform, held) = imported(&shop, &repository, &[]).await?;
    let name = format!("docker.io/{repository}:second");
    shop.tag_image(held.digest.as_ref(), &name).await?;
    let layout = shop.export_image(&name, &nev![platform.clone()]).await?;
    assert_eq!(layout.names(), core::slice::from_ref(&name), "names in the exported layout");
    shop.api().remove_image(&name, None::<RemoveImageOptions>, None).await?;
    let received = shop.import_image(&layout, &platform).await?;
    let named = shop.image(&format!("{name}@{}", held.digest), Some(&platform)).await?;
    assert_eq!((&received.id, named.map(|image| image.id).as_ref()), (&held.digest, Some(&held.digest)), "the image under {name}");
    Ok(())
}

#[tokio::test]
async fn pruning_preserves_every_tag_of_an_image_in_use() -> Outcome<()> {
    let (shop, repository) = (Shop::open("images")?, unique());
    let (_, image) = imported(&shop, &repository, &[]).await?;
    shop.tag_image(image.digest.as_ref(), &format!("docker.io/{repository}:second")).await?;
    let container = shop.create(&ContainerSpec { image: image.clone(), ..shop.echoing("web") }).await?;
    let prune = async || shop.prune_images(|held, _| !held.labels.contains_key(&repository), NonZero::<usize>::MIN).await;
    assert_eq!(prune().await?, Vec::<String>::new(), "names removed while {container} exists");
    let names = shop.image(image.digest.as_ref(), None).await?.ok_or("the engine lost the image")?.names;
    assert_eq!(names.len(), 2, "{names:?} are the names left");
    shop.remove(&container).await?;
    assert_eq!(prune().await?.into_iter().sorted().collect::<Vec<_>>(), names.into_iter().sorted().collect::<Vec<_>>(), "names removed after {container}");
    assert_eq!(shop.image(image.digest.as_ref(), None).await?, None, "the image goes with its last name");
    Ok(())
}

#[tokio::test]
async fn a_private_image_is_pulled_with_the_login_of_its_registry_alone() -> Outcome<()> {
    const USERS: &str = "ann:$2y$05$T1bUff/Pw2oIjkdgkZ.1..hL/wYIQMDY10K1.fC7IpstMVreEUYKu";
    let (shop, host) = (Shop::open("images")?, Service::registry(Some(USERS))?.address);
    let layout = packed(&format!("{host}/apps"), shop.daemon().await?.platform, &[]).await?;
    let target = Reference::with_tag(host.clone(), "apps".to_owned(), "private".to_owned());
    let signed = Client::new(AuthConfig { hosts: BTreeMap::from([(host.parse()?, Credential::Password("ann".to_owned(), "sesame".into()))]), ..AuthConfig::default() });
    let image = signed.publish(&layout, &target).await?;
    assert_matches!(shop.acquire(&image, None).await, Err(DockerError::Operation { operation: "pull", .. }));
    assert_eq!(&shop.docker.clone().with_registry(Arc::new(signed)).acquire(&image, None).await?.id, layout.digest());
    Ok(())
}

#[tokio::test]
async fn an_incomplete_image_is_pulled_again() -> Outcome<()> {
    let (shop, host) = (Shop::open("images")?, Service::registry(None)?.address);
    let repository = format!("{host}/apps");
    let mut variants = Vec::new();
    for architecture in ["amd64", "arm64"] {
        variants.push(packed(&repository, platforms::new("linux".into(), architecture.into(), None), &[]).await?);
    }
    let target = Reference::with_tag(host, "apps".to_owned(), "current".to_owned());
    let whole = Layout::join(variants, Some(&target)).await?;
    let image = Client::default().publish(&whole, &target).await?;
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
    shop.api().import_image(ImportImageOptions { quiet: true, platform: None }, imported, None).try_for_each(async |_| Ok(())).await?;
    assert_eq!(shop.image(&image.reference.whole(), None).await?, None);
    let acquired = shop.acquire(&image, None).await?;
    assert_eq!((&acquired.id, acquired.label(&repository)), (&image.digest, Some("")), "{acquired:?}");
    Ok(())
}
