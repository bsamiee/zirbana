use core::error::Error;
use core::num::NonZero;
use std::collections::{BTreeSet, HashMap};
use std::path::Path;

use bollard::models::ContainerCreateBody;
use bollard::query_parameters::{CreateContainerOptions, RemoveImageOptions};
use nonempty_collections::nev;
use oci_spec::image::{ConfigBuilder, Digest, Platform};
use uuid::Uuid;
use zirbana_docker::client::hosts::SYSTEM_SOCKET;
use zirbana_docker::{Docker, Host};
use zirbana_docker_tests::{Object, own};
use zirbana_registry::Layout;
use zirbana_registry::layout::{Kind, Layer};

// --- [FIXTURES] ------------------------------------------------------------------------

async fn image(label: &str) -> Result<(Docker, Platform, Digest, [String; 2]), Box<dyn Error>> {
    let docker = Docker::connect(Host::socket(Path::new(SYSTEM_SOCKET)))?;
    let platform = docker.daemon().await?.platform;
    own(None, &[Object::Image(label), Object::Labelled(label, "")])?;
    let config = ConfigBuilder::default().cmd(["/none".to_owned()]).labels(HashMap::from([(label.to_owned(), String::new())])).build()?;
    let packed = Layout::pack([(Kind::Image(platform.clone(), Box::new(config)), |_: &mut Layer<'_>| Ok(()))]).await?;
    let digest = docker.import_image(&packed, &platform).await?.id;
    let names = ["first", "second"].map(|tag| format!("docker.io/{label}:{tag}"));
    for name in &names {
        docker.tag_image(digest.as_ref(), name).await?;
    }
    Ok((docker, platform, digest, names))
}

fn unique() -> String { format!("zirbana-docker-images/{}", Uuid::new_v4().simple()) }

// --- [TESTS] ---------------------------------------------------------------------------

#[tokio::test]
async fn an_engine_that_holds_the_content_under_another_name_receives_the_requested_one() -> Result<(), Box<dyn Error>> {
    let (docker, platform, digest, [_, second]) = image(&unique()).await?;
    let layout = docker.export_image(&second, &nev![platform.clone()]).await?;
    assert_eq!(layout.names(), core::slice::from_ref(&second), "names in the exported layout");
    docker.api().remove_image(&second, None::<RemoveImageOptions>, None).await?;
    let imported = docker.import_image(&layout, &platform).await?;
    let named = docker.image(&format!("{second}@{digest}"), Some(&platform)).await?;
    assert_eq!((imported.id, named.map(|held| held.id)), (digest.clone(), Some(digest)), "the image under {second}");
    Ok(())
}

#[tokio::test]
async fn an_image_keeps_each_name_while_a_container_uses_it() -> Result<(), Box<dyn Error>> {
    let label = unique();
    let (docker, _, digest, names) = image(&label).await?;
    let body = ContainerCreateBody { image: Some(digest.to_string()), labels: Some(HashMap::from([(label.clone(), String::new())])), ..ContainerCreateBody::default() };
    let container = docker.api().create_container(None::<CreateContainerOptions>, body).await?.id;
    let prune = async || docker.prune_images(None, |_, name| !name.starts_with(&label), NonZero::<usize>::MIN).await.map_err(|failures| format!("{failures:?}"));
    assert_eq!(prune().await?, Vec::<String>::new(), "names removed while {container} exists");
    let held = docker.image(digest.as_ref(), None).await?.ok_or("the engine lost the image")?;
    assert_eq!(held.names.len(), names.len(), "{:?} are the names left of {names:?}", held.names);
    docker.remove(&container).await?;
    let removed = prune().await?.into_iter().map(|name| format!("docker.io/{name}")).collect::<BTreeSet<_>>();
    assert_eq!(removed, BTreeSet::from(names), "names removed after {container}");
    assert_eq!(docker.image(digest.as_ref(), None).await?, None, "the image goes with its last name");
    Ok(())
}
