use core::assert_matches;
use core::error::Error;
use core::mem;
use core::net::SocketAddr;
use std::collections::{BTreeMap, BTreeSet, HashSet};
use std::io::Read;
use std::process::Command;
use std::sync::{Arc, nonpoison::Mutex};

use hyper::Method;
use nonempty_collections::{NEVec, nev};
use oci_spec::distribution::Reference;
use oci_spec::image::{Arch, Digest, ImageIndex, MediaType, Os, Platform};
use reqwest::header::ACCEPT;
use secrecy::SecretSlice;
use tempfile::TempDir;
use zirbana_build::ecosystems::evaluation::Evaluation;
use zirbana_build::{Application, Artifact, Build, BuildError, Builder, Capture, Content, Destination, Ecosystem, Image, WorkingTree};
use zirbana_docker::Docker;
use zirbana_docker::progress::{Event, Observer, Progress};
use zirbana_docker_tests::{Object, Service, own};
use zirbana_faults::{Fault, Line, sweep, wire};
use zirbana_registry::{AuthConfig, Client, PinnedImage, platforms, tagged};

use super::{Outcome, application, captured, engine, run, unique};

// --- [FIXTURES] ------------------------------------------------------------------------

fn client() -> Client { Client::new(AuthConfig::default()) }

fn named(host: &str, repository: &str) -> Reference { Reference::with_tag(host.to_owned(), repository.to_owned(), String::new()) }

async fn page(platforms: NEVec<Platform>) -> Outcome<Capture> {
    const FOLDER: &str = "site";
    let checkout = TempDir::new()?;
    fs_err::create_dir(checkout.path().join(FOLDER))?;
    fs_err::write(checkout.path().join(FOLDER).join("index.html"), unique("page"))?;
    let image = Image { content: Content::Files { folder: FOLDER.into(), from: None }, platforms, .. };
    let unasked = async |_: Evaluation<'_>| Ok::<_, BuildError>(Vec::new());
    Ok(WorkingTree::read(checkout.path(), None).await?.capture(&image, unasked).await?)
}

async fn published(docker: &Docker, capture: &Capture, repository: &Reference) -> Result<PinnedImage, NEVec<BuildError>> {
    let (registry, builders) = (client(), [Builder::docker(docker).await?]);
    capture.build(&Build { registry: &registry, repository, destination: Destination::Registry(&builders), .. }).await
}

fn shown(failures: impl Into<Vec<BuildError>>) -> Box<dyn Error> { format!("{:?}", failures.into()).into() }

// --- [TESTS] ---------------------------------------------------------------------------

#[tokio::test]
async fn runners_that_publish_one_capture_together_end_with_one_image_for_every_platform() -> Outcome<()> {
    let capture = page(nev![platforms::new(Os::Linux, Arch::Amd64, None), platforms::new(Os::Linux, Arch::ARM64, None)]).await?;
    let (docker, repository) = (engine()?, named(&Service::registry(None)?.address, "apps"));
    own(None, &[Object::Image(&format!("{}/apps", repository.registry()))])?;
    let (image, other) = Box::pin(async { tokio::join!(published(&docker, &capture, &repository), published(&docker, &capture, &repository)) }).await;
    let image = &image.map_err(shown)?;
    assert_eq!(&other.map_err(shown)?, image);
    let registry = client();
    let (resolved, built) = registry.resolve(&capture.definition().published_in(&repository)).await?;
    assert_eq!(resolved.digest, image.digest);
    let requested = &capture.definition().platforms;
    assert_eq!(built.len(), requested.len().get());
    assert!(requested.iter().all(|platform| built.iter().any(|target| platforms::normalized(platform.clone()) == platforms::normalized(target.clone()))), "{built:?} for {requested:?}");
    let platform = &docker.daemon().await?.platform;
    let request = reqwest::Client::new().get(format!("http://{}/v2/{}/manifests/{}", repository.registry(), repository.repository(), image.digest)).header(ACCEPT, MediaType::ImageIndex.to_string());
    let index: ImageIndex = serde_path_to_error::deserialize(&mut serde_json::Deserializer::from_slice(&request.send().await?.error_for_status()?.bytes().await?))?;
    let subjects = index.manifests().iter().filter_map(|descriptor| {
        let annotations = descriptor.annotations().as_ref()?;
        (annotations.get("vnd.docker.reference.type")? == "attestation-manifest").then_some(annotations.get("vnd.docker.reference.digest")?)
    });
    let manifests = index.manifests().iter().filter(|descriptor| descriptor.platform().as_ref().is_some_and(|target| built.contains(target)));
    let digests = manifests.map(|descriptor| descriptor.digest().clone()).collect::<HashSet<_>>();
    assert_eq!((digests.len(), subjects.map(|subject| subject.parse::<Digest>()).collect::<Result<HashSet<_>, _>>()?), (built.len(), digests));
    assert_eq!(Capture::fetch(&registry, image).await?.as_ref().map(Capture::definition), Some(capture.definition()), "the capture {image} refers to");
    assert!(docker.acquire(image, Some(platform)).await?.has_digest(&image.digest));
    let version = run(image, &["--version"])?;
    assert!(version.status.success(), "{image} runs: {version:?}");
    Ok(())
}

#[tokio::test]
async fn a_publication_cut_at_any_write_is_finished_by_a_runner_without_the_checkout() -> Outcome<()> {
    let (docker, host) = (engine()?, Service::registry(None)?.address);
    let server = host.parse::<SocketAddr>()?;
    let platform = docker.daemon().await?.platform;
    let run = async |line: &Arc<Line>| {
        let apps = unique("apps");
        let repository = named(&host, &apps);
        let (digest, relayed, completed) = {
            let capture = page(NEVec::new(platform.clone())).await?;
            capture.publish(&client(), &repository).await?;
            let (relay, _wire) = wire::http_over_tcp(server, line, |method, _| !matches!(*method, Method::GET | Method::HEAD)).await?;
            let relayed = named(&relay.to_string(), &apps);
            let attempt = line.until_killed(Box::pin(published(&docker, &capture, &relayed))).await;
            (capture.definition().digest(), relayed, attempt.transpose().map_err(shown)?)
        };
        let registry = client();
        let (reported, origin) = match completed {
            Some(image) => (image, &relayed),
            None => {
                let image = match Capture::find(&registry, &repository, &digest).await?.ok_or_else(|| format!("lost capture {digest} after {line}"))? {
                    Artifact::Capture(left) => published(&docker, &left, &repository).await.map_err(shown)?,
                    Artifact::Image(image) => image,
                };
                (image, &repository)
            }
        };
        let (finished, built) = registry.resolve(&tagged(&repository, digest.digest())).await?;
        assert_eq!(reported, PinnedImage::new(&tagged(origin, digest.digest()), finished.digest.clone(), None), "after {line}");
        assert_matches!(built.as_slice(), [target] if platforms::normalized(platform.clone()) == platforms::normalized(target.clone()), "{platform:?} after {line}");
        assert_matches!(Capture::find(&registry, &repository, &digest).await?, Some(Artifact::Image(image)) if image == finished, "{finished} after {line}");
        assert_eq!(Capture::fetch(&registry, &finished).await?.map(|held| held.definition().digest()), Some(digest), "the capture after {line}");
        Outcome::Ok(())
    };
    sweep(Fault::KilledAfter, 4, async |line| Box::pin(run(line)).await).await.map(drop).map_err(|broken| broken.to_string().into())
}

#[tokio::test]
async fn a_secret_of_a_build_reaches_its_command_and_nothing_that_is_published() -> Outcome<()> {
    let (docker, Service { container, address: host }, secret) = (engine()?, Service::registry(None)?, unique("secret"));
    let code = i32::try_from(secret.len())?;
    let [argument, user, part] = ["argument", "user", "denied"].map(|name| unique(name).replace(&code.to_string(), "_"));
    let denied = format!("{};{}", unique("prefix"), part.repeat(1024));
    let script = format!(
        r#"credentials=$NuGetPackageSourceCredentials_local
password=${{credentials#*Password=}}
password=${{password%%;ValidAuthenticationTypes=*}}
test "$password" = "$(printf %s '{}' | rev)" || {{
    username=${{credentials%%;*}}
    printf '%s:%s:%s' "$VISIBLE" "${{username#Username=}}" "$password" >&2
    exit "$STATUS"
}}
mkdir dist && echo "$VISIBLE" > dist/server.js"#,
        secret.chars().rev().collect::<String>()
    );
    let source = "NuGetPackageSourceCredentials_local".parse::<zirbana_build::VariableName>()?;
    let stated = Application {
        command: Some(nev!["sh".to_owned(), "-c".to_owned(), script]),
        arguments: BTreeMap::from([("VISIBLE".parse()?, argument.clone())]),
        secrets: [source.clone(), "STATUS".parse()?].into(),
        ..application(Ecosystem::Node { folder: "./".into(), .. })
    };
    let capture = captured(&docker, "lone", Content::Application(stated), &[], "secret").await?;
    let (repository, registry, builders) = (named(&host, "apps"), client(), [Builder::docker(&docker).await?]);
    let exit = SecretSlice::from(code.to_string().into_bytes());
    let entries =
        |value: &str| BTreeMap::from([("STATUS".to_owned(), exit.clone()), (source.to_string(), format!("Username={user};Password={value};ValidAuthenticationTypes=Basic\n").into_bytes().into())]);
    let (unset, rejected, supplied) = (BTreeMap::from([("STATUS".to_owned(), exit.clone())]), entries(&denied), entries(&secret));
    let binary = BTreeMap::from([("STATUS".to_owned(), vec![0xFE_u8, 0xFF].into()), (source.to_string(), exit)]);
    let logs = Arc::new(Mutex::new(Vec::new()));
    let observer: Observer = {
        let logs = Arc::clone(&logs);
        Arc::new(move |Progress { event, .. }| {
            if let Event::Output { text, .. } = event {
                logs.lock().push(text);
            }
        })
    };
    let build = |secrets| Build { registry: &registry, repository: &repository, destination: Destination::Registry(&builders), secrets, observer: Some(Arc::clone(&observer)), .. };
    let refused = capture.build(&build(&unset)).await;
    assert_matches!(refused.as_ref().map_err(NEVec::first), Err(BuildError::Secret { name }) if name == &source);
    let unreadable = capture.build(&build(&binary)).await;
    assert_matches!(unreadable.as_ref().map_err(NEVec::first), Err(BuildError::SecretEncoding { name, .. }) if name.to_string() == "STATUS");
    let failed = capture.build(&build(&rejected)).await;
    let Err(BuildError::Command { code: status, output, .. }) = failed.as_ref().map_err(NEVec::first) else { return Err(format!("{failed:?}").into()) };
    assert_eq!(*status, code);
    let progress = logs.lock().join("\n");
    assert_eq!(output.split_once(':').map(|(visible, _)| visible), Some(argument.as_str()));
    assert!(progress.contains(output.as_ref()));
    assert!(!progress.contains(&user) && !progress.contains(&part));
    capture.build(&build(&supplied)).await.map_err(shown)?;
    let stored = Command::new("docker").args(["cp", &format!("{container}:/var/lib/registry"), "-"]).output()?.stdout;
    let mut found = BTreeSet::new();
    for entry in tar::Archive::new(stored.as_slice()).entries()? {
        let mut bytes = Vec::new();
        entry?.read_to_end(&mut bytes)?;
        if bytes.starts_with(&[0x1F, 0x8B]) {
            let packed = mem::take(&mut bytes);
            flate2::read::GzDecoder::new(packed.as_slice()).read_to_end(&mut bytes)?;
        }
        found.extend([&user, &secret, &part, &argument].into_iter().filter(|text| bytes.windows(text.len()).any(|window| window == text.as_bytes())));
    }
    assert_eq!(found, [&argument].into(), "the argument is found where the secret is not");
    Ok(())
}
