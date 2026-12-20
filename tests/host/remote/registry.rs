use core::assert_matches;
use core::net::{Ipv4Addr, SocketAddr};
use core::num::NonZero;
use core::time::Duration;
use std::collections::BTreeMap;
use std::io;

use bollard::errors::Error;
use bollard::models::MountType;
use bollard::query_parameters::InspectImageOptions;
use oci_client::Client;
use oci_client::client::{ClientConfig, ClientProtocol};
use oci_client::manifest::OciManifest;
use oci_client::secrets::RegistryAuth;
use oci_spec::distribution::Reference;
use oci_spec::image::ImageConfiguration;
use tempfile::TempDir;
use tokio::process::Command;
use tokio::time::timeout;
use zirbana_docker::endpoint::{Store, dialed, observe_daemon};
use zirbana_docker::project::{Project, network};
use zirbana_docker::readiness::PIN;
use zirbana_document::names::Name;
use zirbana_image::acquisition::Image;
use zirbana_image::recipe::Dockerfile;
use zirbana_image::registry::{push, serve, wanted};
use zirbana_image::snapshot::WorkingTree;
use zirbana_image::solve::{App, build};

use crate::image::bases::{Trial, ran};
use crate::remote::ssh::machine;
use crate::support::cleanup::Cleanup;
use crate::support::container::run_image;
use crate::support::endpoint::local_docker;
use crate::support::unique;

fn newly_owned<T>(name: &str, inspected: Result<T, Error>) -> Result<Option<String>, Error> {
    match inspected {
        Ok(_) => Ok(None),
        Err(Error::DockerResponseServerError { status_code: 404, .. }) => Ok(Some(name.to_owned())),
        Err(error) => Err(error),
    }
}

#[tokio::test]
async fn a_remote_docker_reuses_the_published_digest_after_the_transfer_and_ssh_session_close() -> Result<(), Box<dyn core::error::Error>> {
    const BASE: &str = "public.ecr.aws/docker/library/busybox:1.37.0@sha256:a7dbc319b1438115a207e11930dc4bb3e643dcb3ec0bdd694bb36cd8fad289ec";
    let backend = Name::try_new(unique("host-registry"))?;
    let app = Name::try_new("proof")?;
    let tag = format!("{backend}:{app}");
    let proof = format!("{backend}\ncontent from the builder\n");
    let file = "proof.txt";
    let home = TempDir::new()?;
    let source = home.path().join("source");
    fs_err::tokio::create_dir(&source).await?;
    fs_err::tokio::write(source.join(file), &proof).await?;
    let git = |arguments: &[&str]| {
        let mut command = Command::new("git");
        command.current_dir(&source).env("GIT_CONFIG_GLOBAL", "/dev/null").env("GIT_CONFIG_NOSYSTEM", "1").args(arguments);
        command
    };
    ran(&mut git(&["init", "--quiet"])).await?;
    ran(&mut git(&["add", "--", file])).await?;
    ran(&mut git(&["-c", "user.name=Trial", "-c", "user.email=trial@example.com", "commit", "--quiet", "--message", "fixture"])).await?;
    let snapshot = WorkingTree::capture(&home.path().join("snapshots"), &source).await.map_err(Trial::from)?;
    let snapshot = snapshot.scoped([file.into()].into()).await.map_err(Trial::from)?;
    let recipe = Dockerfile {
        text: format!("FROM scratch AS snapshot\nCOPY --from=build-input . /\nFROM {BASE}\nCOPY --from=snapshot {file} /\n"),
        builder_images: Vec::new(),
        target_images: vec![BASE.parse()?],
    };

    let machine = machine().await?;
    let docker = dialed(&machine)?;
    let local = local_docker().await?;
    let (builder, target) = tokio::try_join!(observe_daemon(&local), observe_daemon(&docker))?;
    let registry = wanted(builder.gateway)?;
    let name = registry.name.as_str();
    let bridge = network(&Project::Registry).name;
    let storage = registry
        .body
        .host_config
        .as_ref()
        .and_then(|host| host.mounts.as_ref())
        .into_iter()
        .flatten()
        .find_map(|mount| (mount.typ == Some(MountType::VOLUME)).then_some(mount.source.as_deref()).flatten())
        .ok_or_else(|| io::Error::other(format!("registry {name} declares no storage volume")))?;
    let (service, network, volume, base, distribution, probe) = tokio::join!(
        local.inspect_container(name, None),
        local.inspect_network(&bridge, None),
        local.inspect_volume(storage),
        local.inspect_image(BASE, None::<InspectImageOptions>),
        local.inspect_image(&registry.image.name, None::<InspectImageOptions>),
        local.inspect_image(PIN, None::<InspectImageOptions>),
    );
    assert_matches!(
        (service, network, volume),
        (
            Err(Error::DockerResponseServerError { status_code: 404, .. }),
            Err(Error::DockerResponseServerError { status_code: 404, .. }),
            Err(Error::DockerResponseServerError { status_code: 404, .. })
        ),
        "the fixture requires its own registry {name}, bridge {bridge}, and volume {storage}"
    );
    let images = [newly_owned(BASE, base)?, newly_owned(&registry.image.name, distribution)?, newly_owned(PIN, probe)?];
    let cleanup = Cleanup::named(&local, vec![name.to_owned()], vec![bridge], vec![storage.to_owned()], core::iter::once(tag.clone()).chain(images.into_iter().flatten()).collect());
    let outcome = async {
        let request = App { dockerfile: &recipe, builder: &builder.platform, platform: &target.platform, snapshot: &snapshot, env: &BTreeMap::new(), name: &tag };
        let built = build(&local, &request).await?;
        let source = local.inspect_image(&tag, None::<InspectImageOptions>).await?;
        let source_id = source.id.ok_or_else(|| io::Error::other(format!("Docker reported no image ID for {tag}")))?;
        let address = serve(&local, builder.gateway, NonZero::<usize>::MIN).await.map_err(Trial::from)?;
        let registry_id = async || -> Result<String, Box<dyn core::error::Error>> {
            local.inspect_container(name, None).await?.id.ok_or_else(|| io::Error::other(format!("Docker reported no container ID for {name}")).into())
        };
        let first_service = registry_id().await?;
        let publication = push(&local, address, &built, &target.platform, &backend, &app).await.map_err(Trial::from)?;
        let again = serve(&local, builder.gateway, NonZero::<usize>::MIN).await.map_err(Trial::from)?;
        let second_service = registry_id().await?;
        let republished = push(&local, again, &built, &target.platform, &backend, &app).await.map_err(Trial::from)?;

        let client = Client::try_from(ClientConfig { protocol: ClientProtocol::Http, platform_resolver: None, no_proxy: Some(address.ip().to_string()), ..ClientConfig::default() })?;
        let reference: Reference = format!("{address}/{backend}/{app}@{}", publication.platform.manifest).parse()?;
        let root = reference.clone_with_digest(publication.root.to_string());
        let ((root_manifest, root_digest), (manifest, manifest_digest, config)) =
            tokio::try_join!(client.pull_manifest(&root, &RegistryAuth::Anonymous), client.pull_manifest_and_config(&reference, &RegistryAuth::Anonymous),)?;
        let config: ImageConfiguration = serde_json::from_str(&config)?;
        let runnable = match &root_manifest {
            OciManifest::Image(_) => vec![root_digest.as_str()],
            OciManifest::ImageIndex(index) => index
                .manifests
                .iter()
                .filter(|entry| entry.platform.as_ref().is_some_and(|platform| &platform.os == config.os() && &platform.architecture == config.architecture()))
                .map(|entry| entry.digest.as_str())
                .collect(),
        };

        let receiver = dialed(&machine.reconnect().await?)?;
        let forward = machine.forward_remote(SocketAddr::from((Ipv4Addr::LOCALHOST, 0)), Some(address)).await?;
        let transfer = async {
            let image = Image::from_tunnel(&backend, &app, forward.port().get(), &publication.platform, &target)?;
            let absent = newly_owned(&image.name, docker.inspect_image(&image.name, None::<InspectImageOptions>).await)?;
            let absent = absent.ok_or_else(|| io::Error::other(format!("the remote daemon already holds {}", image.name)))?;
            let cleanup = Cleanup::images(&receiver, vec![absent]);
            let acquired = image.acquire_for(&docker, &target.platform).await;
            Ok::<_, Box<dyn core::error::Error>>((image, cleanup, acquired))
        }
        .await;
        let closed = forward.close().await;
        let (image, remote, acquired) = transfer?;
        let ran = async {
            let held = acquired?;
            closed?;
            timeout(Duration::from_secs(30), machine.disconnect()).await??;
            let reused = image.acquire_for(&receiver, &target.platform).await?;
            let installed = format!("/{file}");
            let command = ["cat", installed.as_str()];
            let (observed, ran) = tokio::join!(receiver.inspect_image(&image.name, None::<InspectImageOptions>), run_image(&receiver, &image.name, &command));
            Ok::<_, Box<dyn core::error::Error>>((held, reused, observed?, ran?))
        }
        .await;
        let released = remote.closed().await;
        let (held, reused, observed, (used, status, stdout, stderr)) = ran?;
        released?;

        let native = |store| match store {
            Store::Containerd => manifest_digest.as_str(),
            Store::Graph => manifest.config.digest.as_str(),
        };
        assert_eq!((again, second_service, &republished), (address, first_service, &publication), "repeating publication keeps the registry and the same digests");
        assert_eq!(
            (publication.root.as_ref(), publication.platform.manifest.as_ref(), publication.platform.config.as_ref()),
            (root_digest.as_str(), manifest_digest.as_str(), manifest.config.digest.as_str())
        );
        assert_eq!(runnable, [manifest_digest.as_str()], "the published root names the runnable image for this target");
        assert_eq!((config.os(), config.architecture()), (target.platform.os(), target.platform.architecture()));
        assert_eq!(source_id, native(builder.store), "the builder uses its own store's image identity");
        assert_eq!(
            source.descriptor.and_then(|descriptor| descriptor.digest).as_deref().unwrap_or(source_id.as_str()),
            built.as_ref(),
            "the solver reports the digest Docker observed for the written artifact"
        );
        let receiver_id = native(target.store);
        assert_eq!((held.id.as_ref(), reused.id.as_ref(), observed.id.as_deref(), used.as_str()), (receiver_id, receiver_id, Some(receiver_id), receiver_id));
        assert_eq!(observed.root_fs.and_then(|root| root.layers).as_ref(), Some(config.rootfs().diff_ids()), "Docker unpacked every layer in publication order");
        assert_eq!((status, stdout.as_slice(), stderr.as_slice()), (0, proof.as_bytes(), b"".as_slice()));
        Ok::<_, Box<dyn core::error::Error>>(())
    }
    .await;
    let released = cleanup.closed().await;
    outcome?;
    released?;
    Ok(())
}
