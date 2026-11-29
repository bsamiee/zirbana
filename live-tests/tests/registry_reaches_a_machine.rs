use core::num::NonZero;
use core::{assert_matches, iter};
use std::collections::{BTreeMap, BTreeSet};
use std::io;

use bollard::errors::Error;
use bollard::models::ContainerCreateBody;
use bollard::query_parameters::{CreateContainerOptions, ListImagesOptions, LogsOptions, RemoveContainerOptions, RemoveImageOptions, RemoveVolumeOptions};
use futures::TryStreamExt as _;
use oci_spec::image::Digest;
use rand::RngExt as _;
use rand::rand_core::UnwrapErr;
use rand::rngs::SysRng;
use tempfile::TempDir;
use tokio::io::AsyncWriteExt as _;
use tokio::time::Instant;
use zirbana_catalog::{Digests, Dockerfile, SOURCE};
use zirbana_drivers::docker::registry::{pushed, served};
use zirbana_drivers::docker::solve::{self, App};
use zirbana_drivers::docker::{Docker, changed, daemon, dialed, reached};
use zirbana_drivers::git::{self, snapshot};
use zirbana_drivers::ssh::forwarded;
use zirbana_planner::PlanError;
use zirbana_planner::docker::{Change, tunnelled};
use zirbana_types::Name;

use crate::bases_build_an_app::{Trial, ran};
use crate::ssh_reaches_docker_on_a_machine::machine;
use crate::support::{inner, socket};

type Failure = Box<dyn core::error::Error>;

const BACKEND: &str = "zirbana-trial-s10";
const RUN: &str = "zirbana-trial-s10-run";

fn held<T>(answer: Result<T, Error>) -> Result<bool, Error> {
    match answer {
        Ok(_) => Ok(true),
        Err(Error::DockerResponseServerError { status_code: 404, message: _ }) => Ok(false),
        Err(error) => Err(error),
    }
}

async fn removed(docker: &Docker) -> Result<(), Error> {
    held(docker.remove_container(RUN, Some(RemoveContainerOptions { force: true, ..RemoveContainerOptions::default() })).await)?;
    let images = docker.list_images(Some(ListImagesOptions { all: true, ..ListImagesOptions::default() })).await?;
    let ours = images.into_iter().filter(|image| iter::chain(&image.repo_tags, &image.repo_digests).any(|name| name.contains(&format!("{BACKEND}/"))));
    for image in ours {
        held(docker.remove_image(&image.id, Some(RemoveImageOptions { force: true, ..RemoveImageOptions::default() }), None).await)?;
    }
    Ok(())
}

#[tokio::test]
async fn an_image_built_here_runs_on_a_machine_that_pulled_it_by_digest_through_the_tunnel() -> Result<(), Failure> {
    const BASE: &str = "public.ecr.aws/docker/library/busybox:1.37.0@sha256:a7dbc319b1438115a207e11930dc4bb3e643dcb3ec0bdd694bb36cd8fad289ec";
    const PIN: &str = "ghcr.io/distribution/distribution:3.1.2@sha256:d106962e6fe3fa69c178cec77eeeee5edb626b8df6535b7bd6b95e658a0a5ca9";
    const REGISTRY: &str = "zirbana.registry.distribution";
    const NETWORK: &str = "zirbana.registry";
    const BUILT: &str = "zirbana-trial-s10:proof";
    let local = reached(&socket().await?)?;
    let kept = [held(local.inspect_container(REGISTRY, None).await)?, held(local.inspect_image(PIN).await)?, held(local.inspect_image(BASE).await)?];
    let proof = format!("{:032x}\n", UnwrapErr(SysRng).random::<u128>());
    let home = TempDir::new()?;
    fs_err::tokio::write(home.path().join("proof.txt"), &proof).await?;
    ran("git", home.path(), &["init", "--quiet"]).await?;
    ran("git", home.path(), &["add", "--all"]).await?;
    ran("git", home.path(), &["-c", "user.name=zirbana-trial", "-c", "user.email=trial@zirbana.invalid", "commit", "--quiet", "--message", "proof"]).await?;
    let taken = snapshot(home.path(), home.path(), Vec::new()).await.map_err(Trial::from)?;
    let repository = git::served(&taken).await?;
    let file = Dockerfile { text: format!("FROM scratch AS src\nARG {SOURCE}\nADD ${{{SOURCE}}} /\nFROM {BASE}\nCOPY --from=src proof.txt /\n"), bases: BTreeSet::from([BASE]) };
    let (backend, app) = (Name::try_new(BACKEND)?, Name::try_new("proof")?);
    let machine = machine().await?;
    let docker = dialed(&machine)?;
    removed(&docker).await?;
    let outcome = async {
        let (machined, own) = (daemon(&docker).await?, daemon(&local).await?);
        let built = App { dockerfile: &file, builder: &own.platform, platform: &machined.platform, snapshot: &taken, served: &repository, env: &BTreeMap::new(), rebuild: "0", name: BUILT };
        let id = solve::built(&local, &built).await?;
        let every = |failed| io::Error::other(format!("{failed:?}"));
        let registry = served(&local, own.gateway, NonZero::<usize>::MIN).await.map_err(every)?;
        let again = served(&local, own.gateway, NonZero::<usize>::MIN).await.map_err(every)?;
        let digests = pushed(&local, registry, &id, &backend, &app).await.map_err(every)?;
        let repushed = pushed(&local, registry, &id, &backend, &app).await.map_err(every)?;
        let port = u16::try_from(forwarded(&machine, 0, registry).await?)?;
        let image = tunnelled(&backend, &app, port, &digests, &machined)?;
        let present = held(docker.inspect_image(&image.name).await)?;
        let pulling = Instant::now();
        Box::pin(changed(&docker, Change::Pull(image.clone()))).await.map_err(every)?;
        let pulled = pulling.elapsed();
        let body = ContainerCreateBody { image: Some(image.name.clone()), cmd: Some(vec!["cat".to_owned(), "/proof.txt".to_owned()]), ..ContainerCreateBody::default() };
        docker.create_container(Some(CreateContainerOptions { name: Some(RUN.to_owned()), ..CreateContainerOptions::default() }), body).await?;
        docker.start_container(RUN, None).await?;
        docker.wait_container(RUN, None).try_collect::<Vec<_>>().await?;
        let said = docker.logs(RUN, Some(LogsOptions { stdout: true, ..LogsOptions::default() })).map_ok(|output| output.into_bytes().to_vec()).try_concat().await?;
        tokio::io::stdout().write_all(format!("a pull through the forward on port {port} took {pulled:?}\n").as_bytes()).await?;
        Ok::<_, Failure>((id, [registry, again], [digests, repushed], present, String::from_utf8(said)?))
    }
    .await;
    removed(&docker).await?;
    held(local.remove_image(BUILT, None::<RemoveImageOptions>, None).await)?;
    if !kept[0] {
        held(local.remove_container(REGISTRY, Some(RemoveContainerOptions { force: true, ..RemoveContainerOptions::default() })).await)?;
        held(local.remove_volume(REGISTRY, None::<RemoveVolumeOptions>).await)?;
        held(local.remove_network(NETWORK).await)?;
    }
    for (image, held_before) in [(PIN, kept[1]), (BASE, kept[2])] {
        if !held_before {
            held(local.remove_image(image, None::<RemoveImageOptions>, None).await)?;
        }
    }
    let (id, [registry, again], [digests, repushed], present, said) = outcome?;
    assert_eq!(again, registry, "a registry running at the pin's image is served again at its address");
    assert_eq!(repushed, digests, "a second push of one image answers the digests of the first");
    assert_eq!(digests.manifest, id, "a push from the containerd image store keeps the manifest whose digest names the built image");
    assert!(!present, "the machine held no image of the digest its store names the app's image by before the pull, which moved each layer");
    assert_eq!(said, proof, "the container of the image the machine pulled from this computer's loopback read the file drawn for the run");
    Ok(())
}

#[tokio::test]
async fn a_docker_listing_insecure_registries_without_loopback_is_refused_where_one_listing_none_is_not() -> Result<(), Failure> {
    const DIND: &str = "docker:29.10.0-dind";
    let local = reached(&socket().await?)?;
    let (manifest, config) = ("sha256:1111111111111111111111111111111111111111111111111111111111111111", "sha256:2222222222222222222222222222222222222222222222222222222222222222");
    let digests = Digests { manifest: manifest.parse::<Digest>()?, config: config.parse::<Digest>()? };
    let unset = inner(&local, "zirbana-trial-s10-default", DIND, &[], async |docker: &Docker| daemon(docker).await).await??;
    let insecure = ["--insecure-registry", "zirbana-trial-s10.invalid:5000"];
    let listing = inner(&local, "zirbana-trial-s10-insecure", DIND, &insecure, async |docker: &Docker| daemon(docker).await).await??;
    let (backend, app) = (Name::try_new(BACKEND)?, Name::try_new("proof")?);
    let [unset, listed] = [unset, listing].map(|read| tunnelled(&backend, &app, 43901, &digests, &read).map(drop));
    assert_matches!(unset, Ok(()), "a Docker with no `insecure-registries` pulls plain HTTP from loopback");
    assert_matches!(listed, Err(PlanError::Untunnelled), "a Docker listing another registry alone pulls over TLS from loopback, and its machine is refused");
    Ok(())
}
