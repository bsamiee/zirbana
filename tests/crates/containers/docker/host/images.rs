use core::assert_matches;
use core::num::NonZero;
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::io::{self, Read};
use std::path::Path;

use bollard::body_full;
use bollard::models::ContainerCreateBody;
use bollard::query_parameters::{CreateContainerOptions, ImportImageOptions, RemoveImageOptions};
use futures::TryStreamExt;
use nonempty_collections::nev;
use oci_spec::distribution::Reference;
use oci_spec::image::{ConfigBuilder, Digest, MediaType, Platform};
use serde_json::json;
use uuid::Uuid;
use zirbana_docker::{Docker, DockerError};
use zirbana_docker_tests::{Object, own, registry};
use zirbana_registry::layout::{Kind, Layer};
use zirbana_registry::platforms::parse;
use zirbana_registry::{AuthConfig, Client, Credential, Layout, PinnedImage, RegistryError};

use crate::{Outcome, engine, shown};

// --- [FIXTURES] ------------------------------------------------------------------------

const USERS: &str = "ann:$2y$05$T1bUff/Pw2oIjkdgkZ.1..hL/wYIQMDY10K1.fC7IpstMVreEUYKu";

async fn image(label: &str) -> Outcome<(Docker, Platform, Digest, [String; 2])> {
    let docker = engine()?;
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
async fn an_engine_that_holds_the_content_under_another_name_receives_the_requested_one() -> Outcome<()> {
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
async fn an_image_keeps_each_name_while_a_container_uses_it() -> Outcome<()> {
    let label = unique();
    let (docker, _, digest, names) = image(&label).await?;
    let body = ContainerCreateBody { image: Some(digest.to_string()), labels: Some(HashMap::from([(label.clone(), String::new())])), ..ContainerCreateBody::default() };
    let container = docker.api().create_container(None::<CreateContainerOptions>, body).await?.id;
    let prune = async || docker.prune_images(None, |_, name| !name.starts_with(&label), NonZero::<usize>::MIN).await.map_err(shown);
    assert_eq!(prune().await?, Vec::<String>::new(), "names removed while {container} exists");
    let held = docker.image(digest.as_ref(), None).await?.ok_or("the engine lost the image")?;
    assert_eq!(held.names.len(), names.len(), "{:?} are the names left of {names:?}", held.names);
    docker.remove(&container).await?;
    let removed = prune().await?.into_iter().map(|name| format!("docker.io/{name}")).collect::<BTreeSet<_>>();
    assert_eq!(removed, BTreeSet::from(names), "names removed after {container}");
    assert_eq!(docker.image(digest.as_ref(), None).await?, None, "the image goes with its last name");
    Ok(())
}

#[tokio::test]
async fn a_private_image_is_written_and_pulled_only_with_the_credential_of_its_registry() -> Outcome<()> {
    let (docker, platform, digest, [first, _]) = image(&unique()).await?;
    let host = registry(Some(USERS))?;
    let layout = docker.export_image(&first, &nev![platform]).await?;
    let target = Reference::with_tag(host.clone(), "apps".to_owned(), "private".to_owned());
    let refused = Client::new(AuthConfig::default()).publish(&layout, &target).await;
    assert_matches!(refused, Err(RegistryError::Unauthorized { host: named, .. }) if named.to_string() == host);
    let signed = AuthConfig { hosts: BTreeMap::from([(host.parse()?, Credential::Password("ann".to_owned(), "sesame".into()))]), ..AuthConfig::default() };
    let image = Client::new(signed.clone()).publish(&layout, &target).await?;
    let anonymous = PinnedImage { credential: None, ..image.clone() };
    docker.prune_images(None, |held, _| !held.has_digest(&digest), NonZero::<usize>::MIN).await.map_err(shown)?;
    assert_matches!(docker.acquire(&anonymous, None).await, Err(DockerError::Operation { operation: "pull", .. }));
    assert_eq!(docker.acquire(&Client::new(signed).authorize(anonymous).await?, None).await?.id, image.digest);
    Ok(())
}

#[tokio::test]
async fn an_image_whose_content_is_gone_is_not_held_and_is_acquired_again() -> Outcome<()> {
    let (docker, host) = (engine()?, registry(None)?);
    own(None, &[Object::Image(&format!("{host}/apps"))])?;
    let platforms = ["linux/amd64", "linux/arm64"].map(|name| parse(name).unwrap_or_default());
    let label = unique();
    let kinds = platforms.each_ref().map(|platform| {
        let config = ConfigBuilder::default().cmd(["/none".to_owned()]).labels(HashMap::from([(label.clone(), String::new())])).build();
        config.map(|config| (Kind::Image(platform.clone(), Box::new(config)), |_: &mut Layer<'_>| Ok(())))
    });
    let whole = Layout::pack(kinds.into_iter().collect::<Result<Vec<_>, _>>()?).await?;
    let image = Client::new(AuthConfig::default()).publish(&whole, &Reference::with_tag(host, "apps".to_owned(), "current".to_owned())).await?;
    let root = Path::new("blobs/sha256").join(whole.digest().digest());
    let mut bare = tar::Builder::new(Vec::new());
    let mut append = |path: &Path, bytes: &[u8]| {
        let mut header = tar::Header::new_gnu();
        header.set_size(bytes.len().try_into().map_err(io::Error::other)?);
        bare.append_data(&mut header, path, bytes)
    };
    for entry in tar::Archive::new(whole.archive()?).entries()? {
        let (mut entry, mut bytes) = (entry?, Vec::new());
        entry.read_to_end(&mut bytes)?;
        match entry.path()?.to_str() {
            Some("index.json") => {
                let name = image.reference.split('@').next().unwrap_or_default();
                let listed = json!({ "mediaType": MediaType::ImageIndex.to_string(), "digest": whole.digest(), "size": bytes.len(), "annotations": { "io.containerd.image.name": name } });
                append(&root, &bytes)?;
                append(Path::new("index.json"), json!({ "schemaVersion": 2, "manifests": [listed] }).to_string().as_bytes())?;
            }
            Some(layout @ "oci-layout") => append(Path::new(layout), &bytes)?,
            _ => (),
        }
    }
    let archive = body_full(bare.into_inner()?.into());
    docker.api().import_image(ImportImageOptions { quiet: true, platform: None }, archive, None).try_for_each(async |_| Ok(())).await?;
    assert_eq!(docker.image(&image.reference, None).await?, None);
    let acquired = docker.acquire(&image, None).await?;
    assert_eq!((acquired.id == image.digest, acquired.label(&label)), (true, Some("")), "{acquired:?}");
    Ok(())
}
