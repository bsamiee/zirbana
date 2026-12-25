use core::error::Error;
use core::net::SocketAddr;
use std::collections::HashSet;
use std::io::{self, Read};
use std::sync::Arc;

use futures::future::join_all;
use hyper::Method;
use oci_spec::distribution::Reference;
use oci_spec::image::{Descriptor, MediaType};
use rstest::rstest;
use serde_json::Value;
use tokio::sync::Barrier;
use tokio_util::task::AbortOnDropHandle;
use zirbana_docker_tests::registry;
use zirbana_faults::{Fault, Line, sweep, wire};
use zirbana_registry::layout::{Kind, Layer};
use zirbana_registry::{AuthConfig, Client, Layout, PinnedImage, RegistryError, platforms};

// --- [FIXTURES] ------------------------------------------------------------------------

const BOTH: [&str; 2] = ["linux/amd64", "linux/arm64"];

type Outcome<T> = Result<T, Box<dyn Error>>;

fn client() -> Client { Client::new(AuthConfig::default()) }

fn named(host: &str, repository: &str, tag: &str) -> Reference { Reference::with_tag(host.to_owned(), repository.to_owned(), tag.to_owned()) }

async fn relayed(server: SocketAddr, line: &Arc<Line>) -> io::Result<(String, AbortOnDropHandle<io::Result<()>>)> {
    let (relay, wire) = wire::http_over_tcp(server, line, |method, _| !matches!(*method, Method::GET | Method::HEAD)).await?;
    Ok((relay.to_string(), wire))
}

async fn packed(kinds: impl IntoIterator<Item = Kind>, content: &str) -> Result<Layout, RegistryError> {
    let kinds = kinds.into_iter().map(|kind| {
        let content = content.to_owned();
        (kind, move |files: &mut Layer<'_>| {
            let mut header = tar::Header::new_gnu();
            header.set_size(content.len().try_into().map_err(io::Error::other)?);
            files.append_data(&mut header, "program", content.as_bytes())
        })
    });
    Layout::pack(kinds).await
}

fn images(names: &[&str]) -> Vec<Kind> { names.iter().filter_map(|name| platforms::parse(name)).map(|platform| Kind::Image(platform, Box::default())).collect() }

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
async fn a_publish_outlasts_a_lost_answer_and_one_killed_at_any_write_leaves_a_whole_image_the_next_replaces(#[values(Fault::KilledAfter, Fault::Unanswered)] fault: Fault) -> Outcome<()> {
    let host = registry(None)?;
    let server = host.parse::<SocketAddr>()?;
    let (old, new) = (packed(images(&BOTH), "old").await?, packed(images(&BOTH), "new").await?);
    let run = async |line: &Arc<Line>| {
        let repository = format!("apps-{}", uuid::Uuid::new_v4().simple());
        let (direct, tag) = (client(), named(&host, &repository, "current"));
        direct.publish(&old, &tag).await?;
        let (relay, _wire) = relayed(server, line).await?;
        let published = line.until_killed(client().publish(&new, &named(&relay, &repository, "current"))).await;
        assert!(published.as_ref().is_none_or(Result::is_ok), "{published:?} after {line}");
        let (found, _) = direct.resolve(&tag).await?;
        let (layout, content) = if found.digest == *old.digest() { (&old, "old") } else { (&new, "new") };
        for platform in BOTH.iter().filter_map(|name| platforms::parse(name)) {
            let image = found.with_digest(layout.variant(&platform)?.manifest.clone())?;
            assert_eq!(program(&direct, &image).await?, content, "{image} after {line}");
        }
        assert_eq!(direct.publish(&new, &tag).await?.digest, *new.digest(), "the next publish after {line}");
        let finished = Arc::new(Line::intact());
        let (counting, _counted) = relayed(server, &finished).await?;
        client().publish(&new, &named(&counting, &repository, "current")).await?;
        assert_eq!(finished.met(), 1, "a finished publish writes its tag alone");
        Outcome::Ok(())
    };
    sweep(fault, 4, run).await.map(drop).map_err(|broken| broken.to_string().into())
}

#[tokio::test]
async fn a_copy_keeps_the_digest_the_content_and_what_refers_to_each_part_of_the_image() -> Outcome<()> {
    const KIND: &str = "application/x.capture+json";
    let (client, [from, to]) = (client(), [registry(None)?, registry(None)?]);
    let layout = packed(images(&BOTH), "relay").await?;
    let image = client.publish(&layout, &named(&from, "apps/relay", "built")).await?;
    let artifact = packed([Kind::Artifact(MediaType::from(KIND), b"{}".to_vec())], "source").await?;
    let artifact = client.publish(&artifact, &named(&from, "apps/relay", "source")).await?;
    let part = image.with_digest(layout.variant(&platforms::parse("linux/arm64").unwrap_or_default())?.manifest.clone())?;
    let statement = client.attach(&image, &artifact).await?;
    let signature = client.attach(&statement, &artifact).await?;
    let inventory = client.attach(&part, &artifact).await?;
    for target in [named(&from, "apps/released", "stable"), named(&to, "relay", "stable")] {
        let copied = client.copy(&image, &target).await?;
        assert_eq!(client.find(&target).await?.map(|held| held.digest).as_ref(), Some(&image.digest), "{target}");
        for (held, content) in [(&part, "relay"), (&statement, "source")] {
            assert_eq!(program(&client, &copied.with_digest(held.digest.clone())?).await?, content, "{held} in {target}");
        }
        for (subject, attached) in [(&image, &statement), (&statement, &signature), (&part, &inventory)] {
            let referrers = client.referrers(&copied.with_digest(subject.digest.clone())?, Some(KIND)).await?;
            assert_eq!(referrers.iter().map(Descriptor::digest).collect::<Vec<_>>(), [&attached.digest], "what refers to {subject} in {target}");
        }
    }
    Ok(())
}

#[tokio::test]
async fn writers_that_claim_one_tag_together_agree_on_the_image_it_names() -> Outcome<()> {
    let (host, writers) = (registry(None)?, (0..8).map(|writer| writer.to_string()).collect::<Vec<_>>());
    let (shared, together) = (named(&host, "apps", "shared"), Barrier::new(writers.len()));
    let written = join_all(writers.iter().map(async |writer| client().publish(&packed(images(&["linux/arm64"]), writer).await?, &named(&host, "apps", writer)).await))
        .await
        .into_iter()
        .collect::<Result<Vec<_>, _>>()?;
    let claiming = written.iter().map(async |image| {
        let made = async || {
            together.wait().await;
            Ok::<_, RegistryError>(image.digest.clone())
        };
        client().claim(&shared, made).await
    });
    let claimed = join_all(claiming).await.into_iter().collect::<Result<Vec<_>, _>>()?;
    let held = client().find(&shared).await?;
    assert_eq!(claimed.iter().map(|image| &image.digest).collect::<HashSet<_>>(), held.iter().map(|image| &image.digest).collect(), "what each writer was told and what {shared} names");
    Ok(())
}
