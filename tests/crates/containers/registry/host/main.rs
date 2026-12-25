use core::error::Error;
use core::net::SocketAddr;
use std::collections::BTreeSet;
use std::io::Read;
use std::sync::Arc;

use futures::future::join_all;
use hyper::Method;
use oci_spec::distribution::Reference;
use oci_spec::image::{Config, Descriptor, MediaType, Platform};
use rstest::rstest;
use serde_json::Value;
use zirbana_docker_tests::registry;
use zirbana_faults::{Fault, Line, sweep, wire};
use zirbana_registry::layout::{Kind, Layer};
use zirbana_registry::{AuthConfig, Client, Layout, PinnedImage, RegistryError, platforms};

// --- [FIXTURES] ------------------------------------------------------------------------

type Outcome<T> = Result<T, Box<dyn Error>>;

fn client() -> Client { Client::new(AuthConfig::default()) }

fn named(host: &str, repository: &str, tag: &str) -> Reference { Reference::with_tag(host.to_owned(), repository.to_owned(), tag.to_owned()) }

async fn packed(kinds: impl IntoIterator<Item = Kind>, content: &str) -> Result<Layout, RegistryError> {
    let kinds = kinds.into_iter().map(|kind| {
        let content = content.to_owned();
        (kind, move |files: &mut Layer<'_>| {
            let mut header = tar::Header::new_gnu();
            header.set_size(content.len().try_into().map_err(std::io::Error::other)?);
            files.append_data(&mut header, "program", content.as_bytes())
        })
    });
    Layout::pack(kinds).await
}

fn images(names: &[&str]) -> Vec<Kind> { names.iter().filter_map(|name| platforms::parse(name)).map(|platform: Platform| Kind::Image(platform, Box::<Config>::default())).collect() }

async fn program(client: &Client, image: &PinnedImage) -> Result<String, RegistryError> {
    let read = client.unpack(image, |_: &Value, files| {
        let mut text = String::new();
        files.entries()?.try_for_each(|entry| entry?.read_to_string(&mut text).map(drop)).map(|()| text)
    });
    Ok(read.await?.1)
}

// --- [TESTS] ---------------------------------------------------------------------------

#[rstest]
#[tokio::test]
async fn a_publish_cut_at_any_write_leaves_a_tag_that_names_a_whole_image_and_is_finished_by_the_next(#[values(Fault::KilledAfter, Fault::Unanswered)] fault: Fault) -> Outcome<()> {
    const BOTH: [&str; 2] = ["linux/amd64", "linux/arm64"];
    let host = registry(None)?;
    let server = host.parse::<SocketAddr>()?;
    let (old, new) = (packed(images(&BOTH), "old").await?, packed(images(&BOTH), "new").await?);
    let run = async |line: &Arc<Line>| {
        let repository = format!("apps-{}", uuid::Uuid::new_v4().simple());
        let (client, tag) = (client(), named(&host, &repository, "current"));
        client.publish(&old, &tag).await?;
        let (relay, _wire) = wire::http_over_tcp(server, line, |method, _| !matches!(*method, Method::GET | Method::HEAD)).await?;
        drop(line.until_killed(Client::new(AuthConfig::default()).publish(&new, &named(&relay.to_string(), &repository, "current"))).await);
        let found = client.inspect(&tag).await?;
        let content = if found.image.digest == *old.digest() { "old" } else { "new" };
        for platform in BOTH.iter().filter_map(|name| platforms::parse(name)) {
            let image = found.image.with_digest(found.variant(&platform)?.manifest.clone())?;
            assert_eq!(program(&client, &image).await?, content, "{image} after {line}");
        }
        assert_eq!(client.publish(&new, &tag).await?.digest, *new.digest(), "the next publish after {line}");
        let (repeating, _repeated) = wire::http_over_tcp(server, &Arc::new(Line::new(Fault::Unsent, 1)), |method, _| !matches!(*method, Method::GET | Method::HEAD)).await?;
        Client::new(AuthConfig::default()).publish(&new, &named(&repeating.to_string(), &repository, "current")).await?;
        Outcome::Ok(())
    };
    sweep(fault, 4, run).await.map(drop).map_err(|broken| broken.to_string().into())
}

#[tokio::test]
async fn a_copy_keeps_the_digest_the_content_and_what_refers_to_the_image() -> Outcome<()> {
    let (client, [from, to]) = (client(), [registry(None)?, registry(None)?]);
    let image = client.publish(&packed(images(&["linux/arm64"]), "relay").await?, &named(&from, "apps/relay", "built")).await?;
    let kind = "application/x.capture+json";
    let artifact = packed([Kind::Artifact(MediaType::from(kind), b"{}".to_vec())], "source").await?;
    let attached = client.attach(&image, &client.publish(&artifact, &named(&from, "apps/relay", "capture")).await?).await?;
    for target in [named(&from, "apps/released", "stable"), named(&to, "relay", "stable")] {
        let copied = client.copy(&image, &target).await?;
        assert_eq!((client.find(&target).await?.map(|held| held.digest), program(&client, &copied).await?.as_str()), (Some(image.digest.clone()), "relay"), "{target}");
        let referrers = client.referrers(&copied, Some(kind)).await?;
        assert_eq!(referrers.iter().map(Descriptor::digest).collect::<Vec<_>>(), [&attached.digest], "{target}");
        assert_eq!(program(&client, &copied.with_digest(attached.digest.clone())?).await?, "source", "{target}");
    }
    Ok(())
}

#[tokio::test]
async fn images_are_joined_into_one_for_each_platform_and_two_of_one_are_refused() -> Outcome<()> {
    let (client, host) = (client(), registry(None)?);
    let publish = async |platform: &str, content: &str| client.publish(&packed(images(&[platform]), content).await?, &named(&host, "apps", content)).await;
    let (arm, amd, other) = (publish("linux/arm64", "arm").await?, publish("linux/amd64", "amd").await?, publish("linux/arm64/v8", "other").await?);
    let target = named(&host, "apps", "joined");
    let joined = client.join(&target, &[arm.digest.clone(), amd.digest.clone()]).await?;
    assert_eq!(client.find(&target).await?, None, "a joined image has no name until it is copied to one");
    let inspected = client.inspect(&joined.reference.parse()?).await?;
    for (platform, image) in [("linux/arm64", &arm), ("linux/amd64", &amd)] {
        assert_eq!(inspected.variant(&platforms::parse(platform).unwrap_or_default())?.manifest, image.digest, "{platform}");
    }
    assert!(matches!(client.join(&target, &[arm.digest, amd.digest, other.digest]).await, Err(RegistryError::Platform { .. })));
    Ok(())
}

#[tokio::test]
async fn writers_that_claim_one_tag_together_agree_on_the_image_it_names() -> Outcome<()> {
    let (host, writers) = (registry(None)?, (0..8).map(|writer| writer.to_string()).collect::<Vec<_>>());
    let shared = named(&host, "apps", "shared");
    let written = join_all(writers.iter().map(async |writer| client().publish(&packed(images(&["linux/arm64"]), writer).await?, &named(&host, "apps", writer)).await))
        .await
        .into_iter()
        .collect::<Result<Vec<_>, _>>()?;
    let claimed = join_all(written.iter().map(async |image| client().claim(image, &shared).await))
        .await
        .into_iter()
        .collect::<Result<Vec<_>, _>>()?
        .into_iter()
        .map(|image| image.digest.to_string())
        .collect::<BTreeSet<_>>();
    let named = client().find(&shared).await?.map(|held| held.digest.to_string());
    assert_eq!(claimed, named.into_iter().collect(), "what each writer was told and what {shared} names");
    Ok(())
}
