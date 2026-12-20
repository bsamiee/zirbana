use core::num::NonZero;
use std::collections::BTreeMap;
use std::io;

use bollard::errors::Error;
use bollard::query_parameters::InspectImageOptions;
use oci_client::Client;
use oci_client::client::{ClientConfig, ClientProtocol};
use oci_client::manifest::OciManifest;
use oci_client::secrets::RegistryAuth;
use oci_spec::distribution::Reference;
use oci_spec::image::ImageConfiguration;
use tempfile::TempDir;
use tokio::process::Command;
use zirbana_docker::endpoint::{Store, dialed, observe_daemon};
use zirbana_docker::project::{Project, network};
use zirbana_docker::readiness::PIN;
use zirbana_document::application::source::SOURCE;
use zirbana_document::names::Name;
use zirbana_image::acquisition::Image;
use zirbana_image::recipe::Dockerfile;
use zirbana_image::registry::{push, serve_registry, want_registry};
use zirbana_image::repository::serve_repository;
use zirbana_image::snapshot::snapshot;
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
async fn a_remote_docker_pulls_the_registry_manifest_by_digest_and_runs_it_after_the_forward_closes() -> Result<(), Box<dyn core::error::Error>> {
    const BASE: &str = "public.ecr.aws/docker/library/busybox:1.37.0@sha256:a7dbc319b1438115a207e11930dc4bb3e643dcb3ec0bdd694bb36cd8fad289ec";
    let backend = Name::try_new(unique("host-registry"))?;
    let app = Name::try_new("proof")?;
    let tag = format!("{backend}:proof");
    let proof = format!("{backend}\ncontent from the builder\n");
    let home = TempDir::new()?;
    fs_err::tokio::write(home.path().join("proof.txt"), &proof).await?;
    let git = |arguments: &[&str]| {
        let mut command = Command::new("git");
        command.current_dir(&home).args(arguments);
        command
    };
    ran(&mut git(&["init", "--quiet"])).await?;
    ran(&mut git(&["add", "proof.txt"])).await?;
    ran(&mut git(&["-c", "user.name=zirbana-trial", "-c", "user.email=trial@zirbana.invalid", "commit", "--quiet", "--message", "proof"])).await?;
    let snapshot = snapshot(&home.path().join("snapshots"), home.path(), Vec::new()).await.map_err(Trial::from)?;
    let repository = serve_repository(&snapshot).await?;
    let recipe = Dockerfile {
        text: format!("FROM scratch AS src\nARG {SOURCE}\nADD ${{{SOURCE}}} /\nFROM {BASE}\nCOPY --from=src proof.txt /\n"),
        builder_images: Vec::new(),
        target_images: vec![BASE.parse()?],
    };

    let machine = machine().await?;
    let docker = dialed(&machine)?;
    let local = local_docker().await?;
    let (builder, target) = tokio::try_join!(observe_daemon(&local), observe_daemon(&docker))?;
    let registry = want_registry(builder.gateway)?;
    let name = registry.name.as_str();
    let bridge = network(&Project::Registry).name;
    let (service, network, volume, base, distribution, probe) = tokio::join!(
        local.inspect_container(name, None),
        local.inspect_network(&bridge, None),
        local.inspect_volume(name),
        local.inspect_image(BASE, None::<InspectImageOptions>),
        local.inspect_image(&registry.image.name, None::<InspectImageOptions>),
        local.inspect_image(PIN, None::<InspectImageOptions>),
    );
    let images = [newly_owned(BASE, base)?, newly_owned(&registry.image.name, distribution)?, newly_owned(PIN, probe)?];
    let cleanup = Cleanup::named(
        &local,
        newly_owned(name, service)?.into_iter().collect(),
        newly_owned(&bridge, network)?.into_iter().collect(),
        newly_owned(name, volume)?.into_iter().collect(),
        core::iter::once(tag.clone()).chain(images.into_iter().flatten()).collect(),
    );
    let outcome = async {
        let request = App { dockerfile: &recipe, builder: &builder.platform, platform: &target.platform, snapshot: &snapshot, served: &repository, env: &BTreeMap::new(), name: &tag };
        let built = build(&local, &request).await?;
        let source = local.inspect_image(&tag, None::<InspectImageOptions>).await?;
        let source_id = source.id.ok_or_else(|| io::Error::other(format!("Docker reported no image ID for {tag}")))?;
        let address = serve_registry(&local, builder.gateway, NonZero::<usize>::MIN).await.map_err(Trial::from)?;
        let registry_id = async || -> Result<String, Box<dyn core::error::Error>> {
            local.inspect_container(name, None).await?.id.ok_or_else(|| io::Error::other(format!("Docker reported no container ID for {name}")).into())
        };
        let first_service = registry_id().await?;
        let publication = push(&local, address, &built, &target.platform, &backend, &app).await.map_err(Trial::from)?;
        let again = serve_registry(&local, builder.gateway, NonZero::<usize>::MIN).await.map_err(Trial::from)?;
        let second_service = registry_id().await?;
        let republished = push(&local, again, &built, &target.platform, &backend, &app).await.map_err(Trial::from)?;

        let client = Client::try_from(ClientConfig { protocol: ClientProtocol::Http, no_proxy: Some(address.ip().to_string()), ..ClientConfig::default() })?;
        let reference: Reference = format!("{address}/{backend}/{app}@{}", publication.platform.manifest).parse()?;
        let (manifest, manifest_digest) = client.pull_manifest(&reference, &RegistryAuth::Anonymous).await?;
        let OciManifest::Image(manifest) = manifest else { return Err(io::Error::other(format!("{reference} must return a runnable platform manifest, got {manifest:?}")).into()) };
        let root = reference.clone_with_digest(publication.root.to_string());
        let (_, root_digest) = client.pull_manifest(&root, &RegistryAuth::Anonymous).await?;
        let mut blob = Vec::new();
        client.pull_blob(&reference, &manifest.config, &mut blob).await?;
        let config: ImageConfiguration = serde_json::from_slice(&blob)?;

        let forward = machine.forward(address, None).await?;
        let image = Image::from_tunnel(&backend, &app, forward.port().get(), &publication.platform, &target)?;
        let absent = newly_owned(&image.name, docker.inspect_image(&image.name, None::<InspectImageOptions>).await)?;
        let absent = absent.ok_or_else(|| io::Error::other(format!("the remote daemon already holds {}", image.name)))?;
        let remote = Cleanup::images(&docker, vec![absent]);
        let pulled = image.acquire_for(&docker, &target.platform).await;
        let closed = forward.close().await;
        let ran = async {
            let held = pulled?;
            closed?;
            let ran = run_image(&docker, &image.name, &["cat", "/proof.txt"]).await?;
            Ok::<_, Box<dyn core::error::Error>>((held, ran))
        }
        .await;
        let released = remote.closed().await;
        let (held, (used, status, stdout, stderr)) = ran?;
        released?;

        let native = |store| match store {
            Store::Containerd => manifest_digest.as_str(),
            Store::Graph => manifest.config.digest.as_str(),
        };
        assert_eq!(first_service, second_service, "serving again retains the running registry container");
        assert_eq!(again, address);
        assert_eq!(republished, publication);
        assert_eq!(
            (publication.root.as_ref(), publication.platform.manifest.as_ref(), publication.platform.config.as_ref()),
            (root_digest.as_str(), manifest_digest.as_str(), manifest.config.digest.as_str())
        );
        assert_eq!((config.os(), config.architecture()), (target.platform.os(), target.platform.architecture()));
        assert_eq!(source_id, native(builder.store), "the builder uses its own store's image identity");
        assert_eq!(
            source.descriptor.and_then(|descriptor| descriptor.digest).as_deref().unwrap_or(source_id.as_str()),
            built.as_ref(),
            "the solver reports the digest Docker observed for the written artifact"
        );
        assert_eq!((held.id.as_ref(), used.as_str()), (native(target.store), native(target.store)), "the receiver acquires and runs the published content under its native image ID");
        assert_eq!((status, stdout.as_slice(), stderr.as_slice()), (0, proof.as_bytes(), b"".as_slice()));
        Ok::<_, Box<dyn core::error::Error>>(())
    }
    .await;
    let stopped = repository.close().await;
    let released = cleanup.closed().await;
    outcome?;
    stopped?;
    released?;
    Ok(())
}
