use core::num::NonZero;
use std::collections::{BTreeMap, BTreeSet};
use std::io;

use bollard::errors::Error;
use bollard::models::ContainerCreateBody;
use bollard::query_parameters::{CreateContainerOptions, InspectImageOptions, LogsOptions};
use futures::TryStreamExt;
use rand::RngExt;
use rand::rand_core::UnwrapErr;
use rand::rngs::SysRng;
use tempfile::TempDir;
use tokio::io::AsyncWriteExt;
use tokio::process::Command;
use tokio::time::Instant;
use zirbana_docker::{Project, dialed, labels, observe_daemon};
use zirbana_document::{Name, SOURCE};
use zirbana_image::{App, Dockerfile, Image, acquire, push, serve_registry, serve_repository, snapshot};
use zirbana_ssh::forwarded;

use crate::image::bases::{Trial, ran};
use crate::remote::ssh::machine;
use crate::support::{Cleanup, local_docker, unique};

fn held<T>(answer: Result<T, Error>) -> Result<bool, Error> {
    match answer {
        Ok(_) => Ok(true),
        Err(Error::DockerResponseServerError { status_code: 404, message: _ }) => Ok(false),
        Err(error) => Err(error),
    }
}

#[tokio::test]
async fn an_image_built_here_runs_on_a_machine_that_pulled_it_by_digest_through_the_tunnel() -> Result<(), Box<dyn core::error::Error>> {
    const BASE: &str = "public.ecr.aws/docker/library/busybox:1.37.0@sha256:a7dbc319b1438115a207e11930dc4bb3e643dcb3ec0bdd694bb36cd8fad289ec";
    const PIN: &str = "ghcr.io/distribution/distribution:3.1.2@sha256:d106962e6fe3fa69c178cec77eeeee5edb626b8df6535b7bd6b95e658a0a5ca9";
    const REGISTRY: &str = "zirbana.registry.distribution";
    const NETWORK: &str = "zirbana.registry";
    let local = local_docker().await?;
    let backend = Name::try_new(unique("host-registry"))?;
    let (built, run) = (format!("{backend}:proof"), format!("{backend}-run"));
    let proof = format!("{:032x}\n", UnwrapErr(SysRng).random::<u128>());
    let home = TempDir::new()?;
    fs_err::tokio::write(home.path().join("proof.txt"), &proof).await?;
    let git_command = |arguments: &[&str]| {
        let mut command = Command::new("git");
        command.current_dir(&home).args(arguments);
        command
    };
    ran(&mut git_command(&["init", "--quiet"])).await?;
    ran(&mut git_command(&["add", "--all"])).await?;
    ran(&mut git_command(&["-c", "user.name=zirbana-trial", "-c", "user.email=trial@zirbana.invalid", "commit", "--quiet", "--message", "proof"])).await?;
    let taken = snapshot(home.path(), home.path(), Vec::new()).await.map_err(Trial::from)?;
    let repository = serve_repository(&taken).await?;
    let file = Dockerfile { text: format!("FROM scratch AS src\nARG {SOURCE}\nADD ${{{SOURCE}}} /\nFROM {BASE}\nCOPY --from=src proof.txt /\n"), bases: BTreeSet::from([BASE]) };
    let app = Name::try_new("proof")?;
    let machine = machine().await?;
    let docker = dialed(&machine)?;
    let (registry, bridge, volume, base, pin) = tokio::join!(
        local.inspect_container(REGISTRY, None),
        local.inspect_network(NETWORK, None),
        local.inspect_volume(REGISTRY),
        local.inspect_image(BASE, None::<InspectImageOptions>),
        local.inspect_image(PIN, None::<InspectImageOptions>)
    );
    let introduced = |name: &str, present: bool| (!present).then(|| name.to_owned()).into_iter().collect();
    let images = [BASE, PIN].into_iter().zip([held(base)?, held(pin)?]).filter_map(|(name, present)| (!present).then(|| name.to_owned()));
    let local_cleanup =
        Cleanup::named(&local, introduced(REGISTRY, held(registry)?), introduced(NETWORK, held(bridge)?), introduced(REGISTRY, held(volume)?), core::iter::once(built.clone()).chain(images).collect());
    let outcome = async {
        let (machined, own) = (observe_daemon(&docker).await?, observe_daemon(&local).await?);
        let built = App { dockerfile: &file, builder: &own.platform, platform: &machined.platform, snapshot: &taken, served: &repository, env: &BTreeMap::new(), rebuild: "0", name: &built };
        let id = zirbana_image::build(&local, &built).await?;
        let every = |failed| io::Error::other(format!("{failed:?}"));
        let registry = serve_registry(&local, own.gateway, NonZero::<usize>::MIN).await.map_err(every)?;
        let again = serve_registry(&local, own.gateway, NonZero::<usize>::MIN).await.map_err(every)?;
        let digests = push(&local, registry, &id, &backend, &app).await.map_err(every)?;
        let repushed = push(&local, registry, &id, &backend, &app).await.map_err(every)?;
        let route = forwarded(&machine, 0, registry).await?;
        let port = u16::try_from(route.port())?;
        let image = Image::from_tunnel(&backend, &app, port, &digests, &machined)?;
        let present = held(docker.inspect_image(&image.name, None::<InspectImageOptions>).await)?;
        let cleanup = Cleanup::objects(&docker, vec![run.clone()], introduced(&image.name, present));
        let executed = async {
            let pulling = Instant::now();
            let pulled = acquire(&docker, &image).await.map_err(every);
            let closed = route.close().await;
            pulled?;
            closed?;
            let pulled = pulling.elapsed();
            let trial = Project::Fixture { label: run.parse()?, home: None, scope: None };
            let body = ContainerCreateBody { image: Some(image.name), cmd: Some(vec!["cat".to_owned(), "/proof.txt".to_owned()]), labels: Some(labels(&trial)), ..ContainerCreateBody::default() };
            docker.create_container(Some(CreateContainerOptions { name: Some(run.clone()), ..CreateContainerOptions::default() }), body).await?;
            docker.start_container(&run, None).await?;
            docker.wait_container(&run, None).try_collect::<Vec<_>>().await?;
            let said = docker.logs(&run, Some(LogsOptions { stdout: true, ..LogsOptions::default() })).map_ok(|output| output.into_bytes().to_vec()).try_concat().await?;
            tokio::io::stdout().write_all(format!("a pull through the forward on port {port} took {pulled:?}\n").as_bytes()).await?;
            Ok::<_, Box<dyn core::error::Error>>(String::from_utf8(said)?)
        }
        .await;
        let cleaned = cleanup.closed().await;
        let said = executed?;
        cleaned?;
        Ok::<_, Box<dyn core::error::Error>>((id, [registry, again], [digests, repushed], present, said))
    }
    .await;
    let cleaned = local_cleanup.closed().await;
    let (id, [registry, again], [digests, repushed], present, said) = outcome?;
    cleaned?;
    assert_eq!(again, registry, "a registry running at the pin's image is served again at its address");
    assert_eq!(repushed, digests, "a second push of one image answers the digests of the first");
    assert_eq!(digests.manifest, id, "a push from the containerd image store keeps the manifest whose digest names the built image");
    assert!(!present, "the machine held no image of the digest its store names the app's image by before the pull, which moved each layer");
    assert_eq!(said, proof, "the container of the image the machine pulled from this computer's loopback read the file drawn for the run");
    Ok(())
}
