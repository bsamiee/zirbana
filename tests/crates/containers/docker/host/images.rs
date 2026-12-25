use core::assert_matches;
use core::num::NonZero;
use std::collections::BTreeMap;

use bollard::body_full;
use bollard::query_parameters::{ImportImageOptions, RemoveImageOptions};
use futures::TryStreamExt;
use itertools::Itertools;
use nonempty_collections::nev;
use oci_spec::distribution::Reference;
use uuid::Uuid;
use zirbana_docker::{ContainerSpec, DockerError};
use zirbana_docker_tests::registry;
use zirbana_registry::{AuthConfig, Client, Credential, Layout, PinnedImage, RegistryError, platforms};

use crate::{Outcome, echoing, engine, imported, packed, project, shown};

// --- [FIXTURES] ------------------------------------------------------------------------

const USERS: &str = "ann:$2y$05$T1bUff/Pw2oIjkdgkZ.1..hL/wYIQMDY10K1.fC7IpstMVreEUYKu";

fn unique() -> String { format!("zirbana-docker-images/{}", Uuid::new_v4().simple()) }

// --- [TESTS] ---------------------------------------------------------------------------

#[tokio::test]
async fn an_engine_that_holds_the_content_under_another_name_receives_the_requested_one() -> Outcome<()> {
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
async fn an_image_keeps_each_name_while_a_container_uses_it() -> Outcome<()> {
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
async fn a_private_image_is_written_and_pulled_only_with_the_credential_of_its_registry() -> Outcome<()> {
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
async fn an_image_whose_content_is_gone_is_not_held_and_is_acquired_again() -> Outcome<()> {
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
