use core::assert_matches;
use core::future::ready;
use core::net::SocketAddr;
use core::{mem, slice};
use std::collections::{BTreeMap, BTreeSet, HashSet};
use std::io::{self, ErrorKind, Read};
use std::process::{Command, Stdio};
use std::sync::{Arc, nonpoison::Mutex};

use hyper::Method;
use nonempty_collections::{IntoNonEmptyIterator, NEVec, NonEmptyIterator, nev};
use oci_spec::distribution::Reference;
use oci_spec::image::{Arch, Digest, ImageIndex, MediaType, Os, Platform};
use rcgen::{BasicConstraints, CertificateParams, CertifiedIssuer, DnType, IsCa, KeyPair};
use reqwest::header::ACCEPT;
use rstest::rstest;
use secrecy::SecretSlice;
use tempfile::TempDir;
use zirbana_build::{
    Application, Artifact, Build, BuildError, Builder, Cache, Capture, Content, Destination, Dockerfile, Ecosystem, Evaluation, Evaluator, Identity, Image, Pin, Sources, Tls, VariableError,
    VariableName, WorkingTree,
};
use zirbana_docker::progress::{Event, Observer, Progress};
use zirbana_docker::{Docker, Host, containers::temporary::IMAGES};
use zirbana_docker_tests::{Launch, Network, Object, Service, SystemContainer, buildkit, docker, own};
use zirbana_faults::{Failpoint, Fault, sweep, wire};
use zirbana_registry::{AuthConfig, Client, PinnedImage, ResolvedImage, platforms, tagged};

use super::{NAMESPACE, Outcome, application, captured, checkout, engine, evaluating, repository, run, unique};
use crate::shell;

// --- [FIXTURES] ------------------------------------------------------------------------

const LABEL: &str = "shop.example/app";

fn client() -> Client { Client::new(AuthConfig::default()) }

fn named(host: &str, repository: &str) -> Reference { Reference::with_tag(host.to_owned(), repository.to_owned(), String::new()) }

fn on(architectures: NEVec<Arch>) -> NEVec<Platform> { architectures.into_nonempty_iter().map(|architecture| platforms::new(Os::Linux, architecture, None)).collect() }

async fn page() -> Outcome<Capture> {
    const FOLDER: &str = "site";
    let checkout = TempDir::new()?;
    fs_err::create_dir(checkout.path().join(FOLDER))?;
    fs_err::write(checkout.path().join(FOLDER).join("index.html"), unique("page"))?;
    let labels = BTreeMap::from([(LABEL.to_owned(), "page".to_owned())]);
    let image = Image { content: Content::Files { folder: FOLDER.into(), from: None }, labels, .. };
    let unasked = async |_: Evaluation<'_>| Ok::<_, BuildError>(Vec::new());
    Ok(WorkingTree::read(checkout.path(), None).await?.capture(&image, unasked).await?)
}

async fn declared(dockerfile: &str) -> Outcome<Capture> {
    let checkout = TempDir::new()?;
    fs_err::write(checkout.path().join("Dockerfile"), dockerfile)?;
    let image = Image { content: Content::Dockerfile(Dockerfile { path: "Dockerfile".into(), .. }), .. };
    let unasked = async |_: Evaluation<'_>| Ok::<_, BuildError>(Vec::new());
    Ok(WorkingTree::read(checkout.path(), None).await?.capture(&image, unasked).await?)
}

async fn published(docker: &Docker, capture: &Capture, repository: &Reference, platforms: &NEVec<Platform>) -> Result<PinnedImage, BuildError> {
    let (registry, builders) = (client(), [Builder::docker(docker).await?]);
    capture.build(Destination::Registry(repository, platforms), &Build { builders: &builders, registry: &registry, .. }).await
}

fn architectures(image: &ResolvedImage) -> BTreeSet<String> { image.variants.iter().map(|variant| variant.platform.architecture().to_string()).collect() }

async fn builder() -> Outcome<Builder> {
    let name = buildkit(&["--network=host"], &[])?;
    let open = move || {
        let relay = tokio::process::Command::new("docker").args(["exec", "--interactive", &name, "buildctl", "dial-stdio"]).stdin(Stdio::piped()).stdout(Stdio::piped()).spawn();
        ready(
            relay.and_then(|mut relay| relay.stdout.take().zip(relay.stdin.take()).map(|(reader, writer)| tokio::io::join(reader, writer)).ok_or_else(|| io::Error::other("no streams of `buildctl`"))),
        )
    };
    Ok(Builder::connect(open).await?)
}

// --- [TESTS] ---------------------------------------------------------------------------

#[tokio::test]
async fn runners_that_publish_one_capture_together_end_with_one_image_for_every_platform() -> Outcome<()> {
    let (capture, platforms) = (page().await?, on(nev![Arch::Amd64, Arch::ARM64]));
    let (docker, repository) = (engine()?, named(&Service::registry(None)?.address, "apps"));
    own(None, &[Object::Image(&format!("{}/apps", repository.registry()))])?;
    let (image, other) = Box::pin(async { tokio::join!(published(&docker, &capture, &repository, &platforms), published(&docker, &capture, &repository, &platforms)) }).await;
    let image = &image?;
    assert_eq!(&other?, image);
    let registry = client();
    let resolved = registry.resolve(&capture.reference(&repository, &platforms, None)).await?;
    assert_eq!((&resolved.image.digest, architectures(&resolved)), (&image.digest, [Arch::Amd64, Arch::ARM64].map(|architecture| architecture.to_string()).into()));
    let manifests = resolved.variants.iter().map(|variant| variant.manifest.clone()).collect::<HashSet<_>>();
    let parts = manifests.iter().map(|manifest| image.with_digest(manifest.clone())).chain([image.clone(), capture.publish(&registry, &repository).await?]);
    for part in parts {
        assert_eq!(registry.resolve(&part.reference).await?.annotations.get(LABEL).map(String::as_str), Some("page"), "what a cleanup reads of {part}");
    }
    let platform = &docker.daemon().await?.platform;
    let request = reqwest::Client::new().get(format!("http://{}/v2/{}/manifests/{}", repository.registry(), repository.repository(), image.digest)).header(ACCEPT, MediaType::ImageIndex.to_string());
    let index: ImageIndex = serde_path_to_error::deserialize(&mut serde_json::Deserializer::from_slice(&request.send().await?.error_for_status()?.bytes().await?))?;
    let subjects = index.manifests().iter().filter_map(|descriptor| {
        let annotations = descriptor.annotations().as_ref()?;
        (annotations.get("vnd.docker.reference.type")? == "attestation-manifest").then_some(annotations.get("vnd.docker.reference.digest")?)
    });
    assert_eq!(subjects.map(|subject| subject.parse::<Digest>()).collect::<Result<HashSet<_>, _>>()?, manifests, "provenance of each platform");
    assert_eq!(Capture::fetch(&registry, image).await?.map(|held| held.digest()), Some(capture.digest()), "the capture {image} names");
    assert!(docker.acquire(image, Some(platform)).await?.has_digest(&image.digest));
    let version = run(image, &["--version"])?;
    assert!(version.status.success(), "{image} runs: {version:?}");

    let alone = capture.build(Destination::Registry(&repository, &on(nev![Arch::Amd64])), &Build { builders: &[], registry: &registry, .. }).await?;
    assert_eq!(architectures(&registry.resolve(&alone.reference).await?), [Arch::Amd64.to_string()].into(), "another environment takes one platform without a build");
    let both = registry.find(&capture.reference(&repository, &platforms, None)).await?;
    assert_eq!(both.map(|both| both.digest), Some(resolved.image.digest), "and leaves the image for both where it was");
    Ok(())
}

#[tokio::test]
async fn a_publication_for_two_platforms_cut_at_any_write_is_finished_by_a_runner_without_the_checkout() -> Outcome<()> {
    let (docker, host) = (engine()?, Service::registry(None)?.address);
    let (server, platforms) = (host.parse::<SocketAddr>()?, on(nev![Arch::Amd64, Arch::ARM64]));
    let run = async |point: &Arc<Failpoint>| {
        let apps = unique("apps");
        let repository = named(&host, &apps);
        let (digest, name, relayed, completed) = {
            let capture = page().await?;
            capture.publish(&client(), &repository).await?;
            let (relay, _wire) = wire::http_over_tcp(server, point, |method, _| !matches!(*method, Method::GET | Method::HEAD)).await?;
            let relayed = named(&relay.to_string(), &apps);
            let attempt = point.run(Box::pin(published(&docker, &capture, &relayed, &platforms))).await;
            (capture.digest(), capture.reference(&repository, &platforms, None), relayed, attempt.transpose()?)
        };
        let registry = client();
        let (reported, origin) = match completed {
            Some(image) => (image, &relayed),
            None => {
                let image = match Capture::find(&registry, &repository, &digest, &platforms, None).await?.ok_or_else(|| format!("lost capture {digest} after {point}"))? {
                    Artifact::Capture(left) => published(&docker, &left, &repository, &platforms).await?,
                    Artifact::Image(image) => image,
                };
                (image, &repository)
            }
        };
        let finished = registry.resolve(&name).await?;
        assert_eq!(reported, PinnedImage::new(&tagged(origin, name.tag().unwrap_or_default()), finished.image.digest.clone()), "after {point}");
        assert_eq!(architectures(&finished), [Arch::Amd64, Arch::ARM64].map(|architecture| architecture.to_string()).into(), "after {point}");
        assert_matches!(Capture::find(&registry, &repository, &digest, &platforms, None).await?, Some(Artifact::Image(image)) if image == finished.image, "{} after {point}", finished.image);
        assert_eq!(Capture::fetch(&registry, &finished.image).await?.map(|held| held.digest()), Some(digest), "the capture after {point}");
        Outcome::Ok(())
    };
    sweep(Fault::CrashAfter, 4, async |point| Box::pin(run(point)).await).await.map(drop).map_err(|broken| broken.to_string().into())
}

#[tokio::test]
async fn a_secret_of_a_build_reaches_its_command_and_nothing_that_is_published() -> Outcome<()> {
    let (docker, Service { container, address: host, .. }, secret) = (engine()?, Service::registry(None)?, unique("secret"));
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
    let [source, status] = ["NuGetPackageSourceCredentials_local".parse::<VariableName>()?, "STATUS".parse()?];
    let stated = Application {
        command: Some(nev!["sh".to_owned(), "-c".to_owned(), script]),
        arguments: BTreeMap::from([("VISIBLE".parse()?, argument.clone())]),
        secrets: [source.clone(), status.clone()].into(),
        ..application(Ecosystem::Node { folder: "./".into(), .. })
    };
    let capture = captured(&docker, "lone", Content::Application(stated), &[], "secret").await?;
    let (repository, registry, builders) = (named(&host, "apps"), client(), [Builder::docker(&docker).await?]);
    let platforms = NEVec::new(docker.daemon().await?.platform);
    let exit = SecretSlice::from(code.to_string().into_bytes());
    let entries = |value: &str| BTreeMap::from([(status.clone(), exit.clone()), (source.clone(), format!("Username={user};Password={value};ValidAuthenticationTypes=Basic\n").into_bytes().into())]);
    let (unset, rejected, supplied) = (BTreeMap::from([(status.clone(), exit.clone())]), entries(&denied), entries(&secret));
    let logs = Arc::new(Mutex::new(Vec::new()));
    let observer: Observer = {
        let logs = Arc::clone(&logs);
        Arc::new(move |Progress { event, .. }| {
            if let Event::Output { text, .. } = event {
                logs.lock().push(text);
            }
        })
    };
    let build = async |secrets| {
        let build = Build { builders: &builders, registry: &registry, secrets, observer: Some(Arc::clone(&observer)), .. };
        capture.build(Destination::Registry(&repository, &platforms), &build).await
    };
    let refused = build(&unset).await;
    assert_matches!(refused, Err(BuildError::Variable(VariableError::Unset { name })) if name == source);
    assert_matches!(Capture::find(&registry, &repository, &capture.digest(), &platforms, None).await?, None, "nothing is written before the secrets are there");
    let failed = build(&rejected).await;
    let Err(BuildError::Command { code: exited, output, .. }) = &failed else { return Err(format!("{failed:?}").into()) };
    assert_eq!(i32::try_from(*exited)?, code);
    let progress = logs.lock().join("\n");
    assert_eq!(output.split_once(':').map(|(visible, _)| visible), Some(argument.as_str()));
    assert!(progress.contains(output.as_ref()));
    assert!(!progress.contains(&user) && !progress.contains(&part));
    build(&supplied).await?;
    let stored = Command::new("docker").args(["cp", &format!("{container}:/var/lib/registry"), "-"]).output()?.stdout;
    let mut found = BTreeSet::new();
    for entry in tar::Archive::new(stored.as_slice()).entries()? {
        let (mut blob, mut bytes) = (Vec::new(), Vec::new());
        entry?.read_to_end(&mut blob)?;
        let mut content: Box<dyn Read> = match blob.as_slice() {
            packed @ [0x1F, 0x8B, ..] => Box::new(flate2::read::GzDecoder::new(packed)),
            packed @ [0x28, 0xB5, 0x2F, 0xFD, ..] => Box::new(zstd::Decoder::new(packed)?),
            plain => Box::new(plain),
        };
        content.read_to_end(&mut bytes)?;
        found.extend([&user, &secret, &part, &argument].into_iter().filter(|text| bytes.windows(text.len()).any(|window| window == text.as_bytes())));
    }
    assert_eq!(found, [&argument].into(), "the argument is found where the secret is not");
    Ok(())
}

#[tokio::test]
async fn a_new_builder_compiles_the_crates_of_an_edited_rust_app_and_takes_the_others_from_the_cache() -> Outcome<()> {
    let (engine, host, home) = (engine()?, Service::registry(None)?.address, TempDir::new()?);
    shell(home.path(), r#"cp -R "$1/." ."#, &[&checkout("rust").display().to_string()]).await?;
    let platform = engine.daemon().await?.platform;
    let (repository, cache, registry) = (named(&host, "apps"), tagged(&named(&host, "apps"), "cache"), client());
    let build = async || {
        let content = Content::Application(application(Ecosystem::Rust { folder: "apps/tiler".into(), binary: None }));
        let generated = BTreeMap::from([("apps/tiler/backend/mod.rs".to_owned(), "pub const PROOF: u8 = 37;\n".to_owned())]);
        let app = Image { content, generated, .. };
        let capture = WorkingTree::read(home.path(), None).await?.capture(&app, evaluating(&engine, &platform, BTreeMap::new())?).await?;
        let builders = [builder().await?];
        let compiled = Arc::new(Mutex::new(BTreeSet::new()));
        let observer: Observer = {
            let compiled = Arc::clone(&compiled);
            Arc::new(move |Progress { event, .. }| {
                if let Event::Output { text, .. } = event {
                    compiled.lock().extend(text.lines().filter_map(|line| line.trim_start().strip_prefix("Compiling ")?.split(' ').next().map(str::to_owned)));
                }
            })
        };
        let cache = Cache { export: Some(cache.clone()), imports: vec![cache.clone()] };
        let build = Build { builders: &builders, registry: &registry, cache, observer: Some(observer), .. };
        let image = capture.build(Destination::Registry(&repository, &nev![platform.clone()]), &build).await?;
        let compiled = mem::take(&mut *compiled.lock());
        Outcome::Ok((image, compiled))
    };
    let (_, first) = build().await?;
    assert_eq!(first, ["geo", "itoa", "tiler"].map(str::to_owned).into());

    let library = home.path().join("crates/geo/lib.rs");
    fs_err::write(&library, fs_err::read_to_string(&library)?.replace("geo", "edited"))?;
    let (image, second) = build().await?;
    assert_eq!(second, ["geo", "tiler"].map(str::to_owned).into(), "the crates of the app alone");
    assert_eq!(String::from_utf8(run(&image, &["tiler"])?.stdout)?, "edited 37\n");
    Ok(())
}

#[tokio::test]
async fn an_engine_receives_the_image_another_builder_made_and_gives_it_to_the_next_engine() -> Outcome<()> {
    let [system] = SystemContainer::launch(&Network::create()?, [Launch { hostname: "next", authorized_key: "none", .. }])?;
    let (docker, next, repository, registry, builders) = (engine()?, Docker::connect(Host::socket(&system.engine_socket()))?, repository()?, client(), [builder().await?]);
    let (capture, machine) = (page().await?, docker.daemon().await?.platform);
    let build = async |engines: &NEVec<&Docker>, builders| capture.build(Destination::Engines(&repository, engines), &Build { builders, registry: &registry, .. }).await;
    let image = build(&nev![&docker], &builders).await?;
    let version = run(&image, &["--version"])?;
    assert!(version.status.success(), "{image} runs: {version:?}");
    let shared = build(&nev![&docker, &next], &[]).await?;
    assert_eq!(shared, image, "without a builder, as one of the engines has it");
    assert!(next.image(&image.reference.whole(), Some(&machine)).await?.is_some_and(|held| held.has_digest(&image.digest)), "{image} on the engine that had nothing");
    Ok(())
}

#[tokio::test]
async fn a_builder_behind_tls_takes_the_clients_of_its_authority_alone() -> Outcome<()> {
    const PORT: &str = "1234";
    let folder = TempDir::new()?;
    let mut issuer = CertificateParams::default();
    issuer.is_ca = IsCa::Ca(BasicConstraints::Unconstrained);
    let authority = CertifiedIssuer::self_signed(issuer, KeyPair::generate()?)?;
    let issue = |subject: &str| {
        let key = KeyPair::generate()?;
        let mut leaf = CertificateParams::new([subject.to_owned()])?;
        leaf.distinguished_name.push(DnType::CommonName, subject);
        Ok::<_, rcgen::Error>([leaf.signed_by(&key, &authority)?.pem(), key.serialize_pem()])
    };
    let ([certificate, key], [client_certificate, client_key]) = (issue("127.0.0.1")?, issue("runner")?);
    for (file, content) in [("ca.pem", &authority.pem()), ("cert.pem", &certificate), ("key.pem", &key)] {
        fs_err::write(folder.path().join(file), content)?;
    }
    let (volume, port) = (format!("--volume={}:/certificates:ro", folder.path().display()), format!("--publish=127.0.0.1::{PORT}"));
    let trusted = ["--tlscacert=/certificates/ca.pem", "--tlscert=/certificates/cert.pem", "--tlskey=/certificates/key.pem"];
    let name = buildkit(&[&volume, &port], &[&[format!("--addr=tcp://0.0.0.0:{PORT}").as_str()], &trusted[..]].concat())?;
    let address = docker(&["port", &name, &format!("{PORT}/tcp")], "")?;

    let anonymous = Tls { authority: Some(authority.pem()), .. };
    let identity = Identity { certificate: client_certificate, key: client_key.into() };
    let builder = Builder::tcp(&address, Some(&Tls { identity: Some(identity), ..anonymous.clone() })).await?;
    assert_eq!(builder.offers().first().map(|offer| offer.native.os()), Some(&Os::Linux));
    assert_matches!(Builder::tcp(&address, Some(&anonymous)).await, Err(BuildError::Connection { .. }), "a client without a certificate");
    assert_matches!(Builder::tcp(&address, Some(&Tls { .. })).await, Err(BuildError::Connection { .. }), "a server whose authority is unknown");
    Ok(())
}

#[tokio::test]
async fn a_platform_no_builder_offers_is_refused_before_the_first_write() -> Outcome<()> {
    let (docker, repository, registry) = (engine()?, named(&Service::registry(None)?.address, "apps"), client());
    let windows = platforms::new(Os::Windows, Arch::Amd64, None);
    let (capture, platforms) = (declared("FROM scratch\nCOPY . /\n").await?, nev![docker.daemon().await?.platform, windows.clone()]);
    let refused = published(&docker, &capture, &repository, &platforms).await;
    assert_matches!(refused, Err(BuildError::Unoffered { platform }) if *platform == windows);
    assert_matches!(Capture::find(&registry, &repository, &capture.digest(), &platforms, None).await?, None);
    Ok(())
}

#[tokio::test]
async fn a_promoted_image_is_found_by_its_capture_and_a_cleanup_keeps_both() -> Outcome<()> {
    let (docker, registry, platforms) = (engine()?, client(), on(nev![Arch::Amd64, Arch::ARM64]));
    let [staging, production] = [Service::registry(None)?.address, Service::registry(None)?.address].map(|host| named(&host, "apps"));
    let capture = page().await?;
    let image = published(&docker, &capture, &staging, &platforms).await?;
    let promoted = Capture::promote(&registry, &image, &production).await?;
    assert_eq!(promoted.digest, image.digest, "what was tested");
    assert_matches!(Capture::find(&registry, &production, &capture.digest(), &platforms, None).await?, Some(Artifact::Image(found)) if found.digest == image.digest);
    assert_eq!(Capture::fetch(&registry, &promoted).await?.map(|held| held.digest()), Some(capture.digest()));

    let build = Build { builders: &[], registry: &registry, .. };
    let alone = capture.build(Destination::Registry(&production, &on(nev![Arch::Amd64])), &build).await?;
    let tested = registry.resolve(&image.reference).await?.variants;
    assert_eq!(registry.resolve(&alone.reference).await?.variants, tested.into_iter().filter(|variant| *variant.platform.architecture() == Arch::Amd64).collect::<Vec<_>>(), "for one platform alone");

    let beside = [capture.publish(&registry, &production).await?.digest, alone.digest];
    let is_leaving = async |keep: &[Digest]| Outcome::Ok(registry.removal(&production, keep, |_| true).await?.manifests.iter().any(|manifest| beside.contains(&manifest.digest)));
    assert!(is_leaving(slice::from_ref(&promoted.digest)).await?, "no index names the capture or the image for one platform");
    assert!(!is_leaving(&Capture::retained(&registry, slice::from_ref(&promoted)).await?).await?, "a cleanup that asks for them too");
    Ok(())
}

// --- [SOURCES]

#[tokio::test]
async fn a_recorded_base_image_is_built_on_after_its_tag_moved() -> Outcome<()> {
    let (docker, host, registry) = (engine()?, Service::registry(None)?.address, client());
    let (platforms, builders) = (NEVec::new(docker.daemon().await?.platform), [Builder::docker(&docker).await?]);
    let (bases, apps) = (named(&host, "bases"), named(&host, "apps"));
    let current = tagged(&bases, "current");
    let base = async |word: &str| {
        let capture = declared(&format!("FROM {}\nUSER 0\nRUN echo {word} > /word\nENTRYPOINT [\"cat\"]\n", IMAGES.curl)).await?;
        Outcome::Ok(registry.copy(&published(&docker, &capture, &bases, &platforms).await?, &current).await?)
    };
    let first = base("first").await?;
    let capture = declared(&format!("FROM {current}\n")).await?;
    let build = |builders| Build { builders, registry: &registry, .. };
    let sources = capture.sources(&platforms, &build(&builders)).await?;
    assert_eq!(sources.iter().collect::<Vec<_>>(), [(format!("docker-image://{current}").as_str(), &Pin::Image(first.digest))]);
    assert_eq!(capture.sources(&platforms, &build(&[])).await?, sources, "the registry says the same without a builder");

    base("second").await?;
    let destination = Destination::Registry(&apps, &platforms);
    let floating = capture.build(destination, &build(&builders)).await?;
    let recorded = capture.build(destination, &Build { sources: Some(&sources), ..build(&builders) }).await?;
    let word = |image| Outcome::Ok(String::from_utf8(run(image, &["/word"])?.stdout)?);
    assert_eq!([word(&floating)?, word(&recorded)?], ["second\n", "first\n"]);
    assert_eq!(Sources::recorded(&registry, &recorded).await?, sources);
    assert_eq!(registry.find(&capture.reference(&apps, &platforms, None)).await?.map(|newest| newest.digest), Some(recorded.digest), "the newest image of these files");
    assert!(registry.find(&tagged(&apps, floating.digest.digest())).await?.is_some(), "the one before it keeps a tag, so no registry collects it");
    Ok(())
}

#[tokio::test]
async fn what_buildkit_said_of_a_dockerfile_holds_in_each_worktree_while_the_registry_is_away() -> Outcome<()> {
    let (engine, Service { container, address, .. }, registry, readings) = (engine()?, Service::registry(None)?, client(), TempDir::new()?);
    let (platform, bases) = (engine.daemon().await?.platform, named(&address, "bases"));
    let (base, current) = (declared("FROM scratch\nCOPY Dockerfile /\nENV FOLDER=src\nONBUILD COPY trigger /x\n").await?, tagged(&bases, "current"));
    registry.copy(&published(&engine, &base, &bases, &NEVec::new(platform.clone())).await?, &current).await?;
    let read = async |worktree: &str, capture: &Capture| {
        let cache = zirbana_filesystem::Cache::new(readings.path().join("answers"), readings.path().join(worktree));
        Evaluator { cache, namespace: NAMESPACE, .. }.paths(&engine, &platform, &registry, "web", capture).await
    };
    let (capture, expected) = (declared(&format!("FROM {current}\nCOPY $FOLDER/word /x\n")).await?, BTreeSet::from(["/src/word", "/trigger"].map(str::to_owned)));
    assert_eq!(read("first", &capture).await?, expected, "with the variable and the trigger of the base image");
    docker(&["rm", "--force", &container], "")?;
    assert_eq!(read("second", &capture).await?, expected, "nobody is asked again");
    let edited = declared(&format!("FROM {current}\nCOPY $FOLDER/other /x\n")).await?;
    assert_matches!(read("second", &edited).await, Err(BuildError::Dockerfile { line: Some(1), image: Some(image), .. }) if *image == current);
    Ok(())
}

#[rstest]
#[case::a_file_that_is_not_there("COPY absent /", (ErrorKind::InvalidInput, Some(2)))]
#[case::an_instruction_nobody_knows("ABSENT /", (ErrorKind::InvalidInput, Some(2)))]
#[case::a_server_that_does_not_answer("ADD http://127.0.0.1:9/absent /", (ErrorKind::Other, None))]
#[tokio::test]
async fn a_build_tells_a_mistake_in_its_dockerfile_from_a_failure_outside_it(#[case] instruction: &str, #[case] expected: (ErrorKind, Option<usize>)) -> Outcome<()> {
    let (docker, registry) = (engine()?, client());
    let (builders, native) = ([Builder::docker(&docker).await?], NEVec::new(docker.daemon().await?.platform));
    let (capture, repository) = (declared(&format!("FROM scratch\n{instruction}\n")).await?, named(&Service::registry(None)?.address, "apps"));
    let failed = capture.build(Destination::Registry(&repository, &native), &Build { builders: &builders, registry: &registry, .. }).await;
    let line = |failure: &BuildError| if let BuildError::Dockerfile { line, .. } = failure { *line } else { None };
    assert_eq!(failed.as_ref().map(drop).map_err(|failure| (failure.kind(), line(failure))), Err(expected), "{failed:?}");
    Ok(())
}

#[tokio::test]
async fn a_base_image_that_was_not_recorded_or_does_not_exist_ends_the_build() -> Outcome<()> {
    let (docker, host, registry) = (engine()?, Service::registry(None)?.address, client());
    let (repository, platforms, builders) = (named(&host, "apps"), on(nev![Arch::Amd64, Arch::ARM64]), [Builder::docker(&docker).await?]);
    let (capture, native) = (declared(&format!("ARG TAG=absent\nFROM {host}/bases:$TAG\n")).await?, NEVec::new(docker.daemon().await?.platform));
    let build = async |sources| capture.build(Destination::Registry(&repository, &native), &Build { builders: &builders, registry: &registry, sources, .. }).await;
    let missing = build(None).await;
    assert_matches!(missing, Err(BuildError::Registry(refused)) if refused.kind() == ErrorKind::NotFound);

    let existing = published(&docker, &page().await?, &named(&host, "bases"), &platforms).await?;
    registry.copy(&existing, &tagged(&named(&host, "bases"), "absent")).await?;
    let unrecorded = build(Some(&Sources::default())).await;
    assert_matches!(unrecorded, Err(BuildError::Dockerfile { line: Some(2), .. }));
    Ok(())
}
