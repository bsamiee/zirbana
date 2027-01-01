use core::{assert_matches, error::Error, net::SocketAddr, slice};
use std::collections::{BTreeMap, HashSet};
use std::io::{self, ErrorKind, Read};
use std::sync::Arc;

use futures::future::join_all;
use hyper::Method;
use oci_spec::distribution::Reference;
use oci_spec::image::{Config, Descriptor, MediaType};
use rstest::rstest;
use serde_json::Value;
use tokio::sync::Barrier;
use tokio_util::task::AbortOnDropHandle;
use zirbana_docker_tests::Service;
use zirbana_faults::{Failpoint, Fault, sweep, wire};
use zirbana_registry::layout::Layer;
use zirbana_registry::removal::StoredManifest;
use zirbana_registry::{Client, Layout, PinnedImage, RegistryError, platforms, sha256, tagged};

// --- [VALUES] --------------------------------------------------------------------------

const BOTH: [&str; 2] = ["linux/amd64", "linux/arm64"];
const KIND: &str = "application/x.capture+json";

// --- [TYPES] ---------------------------------------------------------------------------

type Outcome<T> = Result<T, Box<dyn Error>>;

// --- [OPERATIONS] ----------------------------------------------------------------------

async fn program(client: &Client, image: &PinnedImage) -> Result<String, RegistryError> {
    let read = client.unpack(image, |_: &Value, mut layers| {
        let mut text = String::new();
        layers.iter_mut().try_for_each(|files| files.entries()?.try_for_each(|entry| entry?.read_to_string(&mut text).map(drop))).map(|()| text)
    });
    Ok(read.await?.1)
}

async fn programs(client: &Client, image: &Reference) -> Result<Vec<String>, RegistryError> {
    let resolved = client.resolve(image).await?;
    join_all(resolved.variants.into_iter().map(async |variant| program(client, &resolved.image.with_digest(variant.manifest)).await)).await.into_iter().collect()
}

// --- [FIXTURES] ------------------------------------------------------------------------

fn client() -> Client { Client::default() }
fn named(host: &str, repository: &str, tag: &str) -> Reference { Reference::with_tag(host.to_owned(), repository.to_owned(), tag.to_owned()) }

async fn relayed(server: SocketAddr, point: &Arc<Failpoint>) -> io::Result<(String, AbortOnDropHandle<io::Result<()>>)> {
    let (relay, wire) = wire::http_over_tcp(server, point, |method, _| !matches!(*method, Method::GET | Method::HEAD)).await?;
    Ok((relay.to_string(), wire))
}

fn holding(content: &str) -> impl FnOnce(&mut Layer<'_>) -> io::Result<()> + Send + use<> {
    let content = content.to_owned();
    move |files| {
        let mut header = tar::Header::new_gnu();
        header.set_size(content.len().try_into().map_err(io::Error::other)?);
        files.append_data(&mut header, "program", content.as_bytes())
    }
}

async fn packed(programs: &[(&str, &str)]) -> Result<Layout, RegistryError> {
    Layout::pack(programs.iter().filter_map(|(platform, content)| Some((platforms::parse(platform)?, Config::default(), holding(content))))).await
}

async fn artifact(client: &Client, host: &str) -> Result<PinnedImage, RegistryError> {
    let layout = Layout::artifact(MediaType::from(KIND), b"{}".to_vec(), ["source", " and notes"].map(holding)).await?;
    client.publish(&layout, &named(host, "statements", "source")).await
}

// --- [TESTS] ---------------------------------------------------------------------------

// --- [WRITING]

#[rstest]
#[tokio::test]
async fn interrupted_publishes_preserve_complete_images_and_resume(#[values(Fault::CrashAfter, Fault::LostReply)] fault: Fault) -> Outcome<()> {
    let host = Service::registry(None)?.address;
    let server = host.parse::<SocketAddr>()?;
    let (old, new) = (packed(&BOTH.map(|platform| (platform, "old"))).await?, packed(&BOTH.map(|platform| (platform, "new"))).await?);
    let run = async |point: &Arc<Failpoint>| {
        let (direct, tag) = (client(), named(&host, &format!("apps-{}", uuid::Uuid::new_v4().simple()), "current"));
        direct.publish(&old, &tag).await?;
        let (relay, _wire) = relayed(server, point).await?;
        let published = point.run(client().publish(&new, &named(&relay, tag.repository(), "current"))).await;
        assert!(published.as_ref().is_none_or(Result::is_ok), "{published:?} after {point}");
        let content = programs(&direct, &tag).await?;
        assert!(content == ["old"; 2] || content == ["new"; 2], "{content:?} after {point}");
        assert_eq!(direct.publish(&new, &tag).await?.digest, *new.digest(), "the next publish after {point}");
        let finished = Failpoint::off();
        let (counting, _counted) = relayed(server, &finished).await?;
        client().publish(&new, &named(&counting, tag.repository(), "current")).await?;
        assert_eq!(finished.calls(), 1, "a finished publish writes its tag alone");
        Outcome::Ok(())
    };
    sweep(fault, 4, run).await.map_err(|broken| broken.to_string().into())
}

#[rstest]
#[case::from_a_registry_with_the_referrers_api(Service::zot, || Service::registry(None))]
#[case::from_a_registry_without_it(|| Service::registry(None), Service::zot)]
#[tokio::test]
async fn copy_preserves_image_digests_and_referrers(#[case] source: fn() -> io::Result<Service>, #[case] destination: fn() -> io::Result<Service>) -> Outcome<()> {
    let (client, [from, to]) = (client(), [source()?.address, destination()?.address]);
    let layout = packed(&BOTH.map(|platform| (platform, "relay"))).await?;
    let image = client.publish(&layout, &named(&from, "apps/relay", "built")).await?;
    let artifact = artifact(&client, &from).await?;
    let part = image.with_digest(layout.variant(&platforms::parse("linux/arm64").unwrap_or_default())?.manifest.clone());
    let statement = client.attach(&image, &artifact).await?;
    let signature = client.attach(&statement, &artifact).await?;
    let inventory = client.attach(&part, &artifact).await?;
    let of_cosign = format!("sha256-{}.sig", image.digest.digest());
    client.publish(&packed(&[("linux/amd64", "signed")]).await?, &tagged(&image.reference, &of_cosign)).await?;
    for target in [named(&from, "apps/released", "stable"), named(&to, "relay", "stable")] {
        let copied = client.copy(&image, &target).await?;
        assert_eq!(client.find(&target).await?.map(|held| held.digest).as_ref(), Some(&image.digest), "{target}");
        for (held, content) in [(&part, "relay"), (&statement, "source and notes")] {
            assert_eq!(program(&client, &copied.with_digest(held.digest.clone())).await?, content, "{held} in {target}");
        }
        for (subject, attached) in [(&image, &statement), (&statement, &signature), (&part, &inventory)] {
            let referrers = client.referrers(&copied.with_digest(subject.digest.clone()), Some(KIND)).await?;
            assert_eq!(referrers.iter().map(Descriptor::digest).collect::<Vec<_>>(), [&attached.digest], "what refers to {subject} in {target}");
        }
        assert_eq!(programs(&client, &tagged(&target, &of_cosign)).await?, ["signed"], "the signature under the tag that cosign 2 gives it in {target}");
        client.copy(&image, &target.clone_with_digest(image.digest.to_string())).await?;
        assert!(client.find(&tagged(&target, image.digest.digest())).await?.is_some(), "a copy without a tag gets its digest as one, so that {target} collects nothing");
    }
    Ok(())
}

#[tokio::test]
async fn concurrent_tag_claims_agree_on_the_published_image() -> Outcome<()> {
    let (host, writers) = (Service::registry(None)?.address, (0..8).map(|writer| writer.to_string()).collect::<Vec<_>>());
    let (shared, together) = (named(&host, "apps", "shared"), Barrier::new(writers.len()));
    let written = join_all(writers.iter().map(async |writer| client().publish(&packed(&[("linux/arm64", writer)]).await?, &named(&host, "apps", writer)).await))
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

// --- [REMOVAL]

#[tokio::test]
async fn a_cleanup_leaves_what_the_kept_image_the_filter_and_their_referrers_need() -> Outcome<()> {
    let (client, host) = (client(), Service::registry(None)?.address);
    let (apps, owner) = (named(&host, "apps", "current"), BTreeMap::from([("example.owner".to_owned(), "shop".to_owned())]));
    let published = async |tag: &str, programs: &[(&str, &str)], owner: &BTreeMap<String, String>| client.publish(&packed(programs).await?.annotated(owner.clone()).await?, &tagged(&apps, tag)).await;
    let [former, current, single, foreign] = [
        published("former", &[("linux/amd64", "former"), ("linux/arm64", "shared")], &owner).await?,
        published("current", &[("linux/amd64", "current"), ("linux/arm64", "shared")], &owner).await?,
        published("single", &[("linux/amd64", "single")], &owner).await?,
        published("foreign", &[("linux/amd64", "foreign")], &BTreeMap::new()).await?,
    ];
    let part = former.with_digest(client.resolve(&former.reference).await?.variant(&platforms::parse("linux/amd64").unwrap_or_default())?.manifest.clone());
    let artifact = artifact(&client, &host).await?;
    let (stale, signature) = (client.attach(&former, &artifact).await?, client.attach(&current, &artifact).await?);
    let of_cosign = published(&format!("sha256-{}.sig", current.digest.digest()), &[("linux/amd64", "signed")], &owner).await?;

    let may_leave = |manifest: &StoredManifest| manifest.annotations == owner;
    let unknown = client.removal(&apps, &[sha256(b"another repository")], may_leave).await;
    assert_matches!(unknown, Err(failure) if failure.kind() == ErrorKind::NotFound, "nobody knows what an image needs that the repository lacks");
    let removal = client.removal(&apps, slice::from_ref(&current.digest), may_leave).await?;
    assert_eq!(removal.refused.iter().map(|manifest| &manifest.digest).collect::<Vec<_>>(), [&foreign.digest], "what the caller refused is told apart from what it needs");
    client.remove(removal).await?;
    for gone in [&former, &part, &stale, &single] {
        assert_eq!(client.find(&gone.reference).await?, None, "{gone}");
    }
    assert_eq!([programs(&client, &apps).await?, programs(&client, &foreign.reference).await?], [vec!["current", "shared"], vec!["foreign"]]);
    assert_eq!(client.referrers(&current, None).await?.iter().map(Descriptor::digest).collect::<Vec<_>>(), [&signature.digest]);
    assert_eq!([program(&client, &signature).await?, program(&client, &of_cosign).await?], ["source and notes", "signed"], "signatures as referrers and under the tag that cosign 2 gives them");
    Ok(())
}

#[tokio::test]
async fn an_image_that_somebody_names_after_the_plan_stays_with_all_it_needs() -> Outcome<()> {
    let (client, apps) = (client(), named(&Service::zot()?.address, "apps", "release"));
    let published = async |tag: &str, platforms: &[&str]| client.publish(&packed(&platforms.iter().map(|platform| (*platform, tag)).collect::<Vec<_>>()).await?, &tagged(&apps, tag)).await;
    let [joined, copied, unneeded] = [published("joined", &["linux/amd64"]).await?, published("copied", &["linux/amd64"]).await?, published("unneeded", &BOTH).await?];
    let removal = client.removal(&apps, &[], |_| true).await?;
    assert_eq!(removal.manifests.len(), 5, "{removal:?}");
    let index = client.join(&apps, slice::from_ref(&joined.digest), BTreeMap::new()).await?;
    client.copy(&index, &apps).await?;
    client.copy(&copied, &tagged(&apps, "stable")).await?;
    let removed = client.remove(removal).await?;
    assert_eq!((removed.len(), client.find(&unneeded.reference).await?), (3, None), "an index leaves before its parts, as this registry deletes nothing that an index names: {removed:?}");
    assert_eq!([programs(&client, &apps).await?, programs(&client, &tagged(&apps, "stable")).await?], [["joined"], ["copied"]]);
    Ok(())
}
