use core::{assert_matches, future::ready, time::Duration};
use std::collections::BTreeSet;
use std::io::{self, ErrorKind};
use std::sync::Arc;

use bollard::models::{HostConfig, RestartPolicyNameEnum};
use futures::future::{BoxFuture, OptionFuture};
use futures::{StreamExt, TryStreamExt, stream};
use itertools::Itertools;
use nonempty_collections::{NEVec, nev};
use rstest::rstest;
use tempfile::TempDir;
use tokio::io::sink;
use tokio::time::{sleep, timeout};
use zirbana_docker::containers::files::{Contents, FileOwner, FileUpdate, Upload, UploadChange};
use zirbana_docker::containers::{Revision, health::Probe, temporary::IMAGES};
use zirbana_docker::projects::plan::Desired;
use zirbana_docker::{ContainerSpec, DockerError, ProjectClient, Resource};
use zirbana_docker_tests::{Call, docker, image};
use zirbana_faults::{Failpoint, Fault};
use zirbana_registry::{PinnedImage, sha256};
use zirbana_service_manager::supervision::{Reload, Signal};

use super::{BOUND, ENDING, Outcome, Shop, archive, at_each_write, check, on, refusal, restarting, shell};

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy)]
struct Program {
    serve: &'static str = "cp /etc/key /tmp/loaded; exec sleep 600",
    reload: &'static str = "cp /etc/key /tmp/loaded; ! grep -q broken /tmp/loaded",
    restart: RestartPolicyNameEnum = RestartPolicyNameEnum::NO,
}

impl Program {
    const TOLERANT: Self = Self { .. };

    const STRICT: Self = Self {
        serve: "load() { ! grep -q broken /etc/key || exit 1; cp /etc/key /tmp/loaded; }; trap load HUP; load; while :; do sleep 1 & wait; done",
        reload: "until cmp -s /etc/key /tmp/loaded; do kill -HUP 1; sleep 0.1; done",
        ..
    };

    fn spec(self, shop: &Shop, revision: &Revision, text: &str) -> ContainerSpec {
        let reload = Reload::Command(nev!["sh".to_owned(), "-c".to_owned(), self.reload.to_owned()]);
        let probe = Probe { check: Some(check("cmp -s /etc/key /tmp/loaded")), within: ENDING, .. };
        let web = shop.program("web", self.serve, HostConfig { restart_policy: Some(restarting(self.restart)), ..HostConfig::default() });
        ContainerSpec { revision: Some(revision.clone()), uploads: vec![key(text)], reload, probe, keeps_predecessor: true, ..web }
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

fn whole((revision, text, cache): (&Revision, &str, &str)) -> String { format!("{text}{text}{text}\n{cache}\nmain\nonly-{text}\nwritable\n{}", revision.digest) }
async fn runs(docker: &ProjectClient, container: &str) -> Result<Option<bool>, DockerError> { Ok(docker.container(container).await?.map(|held| held.is_running())) }

async fn held(shop: &Shop, id: &str) -> Outcome<String> {
    let files = shop.commands(id).exec(shell("cat /app/main /etc/key /tmp/loaded; echo; ls -Ap /app; test -w /app/main && echo writable")).await?;
    let revision = shop.observe().await?.contents.get(id).and_then(Contents::revision).cloned();
    Ok(format!("{}{}", String::from_utf8(files)?, revision.map_or_else(String::new, |digest| digest.to_string())))
}

// --- [FIXTURES] ------------------------------------------------------------------------

fn key(text: &str) -> Upload { Upload { path: "/etc/key".to_owned(), bytes: text.as_bytes().to_vec().into(), on_change: UploadChange::Reload, .. } }

async fn revisions() -> Outcome<(TempDir, [Revision; 2])> {
    let home = TempDir::new_in("/tmp")?;
    let pack = |name: &str, cache: &str, cached: Option<&[u8]>| {
        let (revision, own) = (Revision::new(home.path(), sha256(name.as_bytes())), format!("app/only-{name}"));
        fs_err::write(&revision.archive, archive(&[("app/", None), ("app/main", Some(name.as_bytes())), (&own, Some(b"")), (cache, cached)])?)?;
        Outcome::Ok(revision)
    };
    let (first, second) = (pack("first", "app/cache/", None)?, pack("second", "app/cache", Some(b""))?);
    let files = second.since(&first.digest).await?.ok_or("the archives of both revisions are there")?;
    let second = Revision { update: Some((first.digest.clone(), files)), ..second };
    Ok((home, [first, second]))
}

// --- [TESTS] ---------------------------------------------------------------------------

// --- [UPDATES]

#[rstest]
#[case::without_capabilities(IMAGES.curl.clone(), "/tmp", Some(vec!["ALL".to_owned()]))]
#[case::without_programs(image("static_web_server")?.parse()?, "/public", None)]
#[tokio::test]
async fn a_file_update_leaves_whole_files_and_nothing_beside_them(#[case] image: PinnedImage, #[case] folder: &str, #[case] cap_drop: Option<Vec<String>>) -> Outcome<()> {
    let shop = Shop::open("files")?;
    let mut spec = on(shop.echoing("web"), HostConfig { cap_drop, ..HostConfig::default() });
    spec.body.0.entrypoint = spec.body.0.entrypoint.filter(|_| image == spec.image);
    spec.image = image;
    let id = shop.install(&spec).await?;
    let path = |name: &str| [folder, name].into_iter().filter(|part| !part.is_empty()).join("/");
    let update = async |uploads: &[(&str, u32, &str)], removed: &[&str]| {
        let uploads = uploads.iter().map(|&(name, mode, content)| Upload { path: path(name), mode, bytes: content.as_bytes().to_vec().into(), .. }).collect();
        shop.update_files(&id, &FileUpdate { uploads, removed: removed.iter().map(|name| path(name)).collect(), .. }).await
    };
    let extent = async || shop.download_archive(&id, folder, &mut sink()).await;
    let read = async |name: &str| shop.read_file(&id, &path(name)).await;

    update(&[("settings", 0o600, "first"), ("key", 0o600, "key")], &[]).await?;
    let first = extent().await?;
    let second = "second \0 generation";
    update(&[("key", 0o600, "next"), ("settings", 0o640, second)], &[]).await?;
    assert_eq!(first, extent().await?, "an update leaves another file in {folder}");
    let mode = shop.file_status(&id, &path("settings")).await?.map(|held| held.file_mode & 0o777);
    assert_eq!((mode, read("settings").await?.as_deref()), (Some(0o640), Some(second.as_bytes())));
    assert_matches!(update(&[("settings", 0o600, "lost")], &["key", ""]).await, Err(DockerError::Exited { .. }), "a folder is no file to remove");
    assert_eq!((read("key").await?.as_deref(), read("settings").await?.as_deref()), (Some(b"next".as_slice()), Some(second.as_bytes())), "a refused update changes nothing");

    update(&[("locales/de/orders", 0o600, "nested")], &[]).await?;
    update(&[], &["locales/de/orders"]).await?;
    update(&[("locales", 0o600, "flat")], &["key"]).await?;
    assert_eq!((read("locales").await?.as_deref(), read("key").await?), (Some(b"flat".as_slice()), None), "a file in place of a folder whose last file is gone");
    assert_matches!(read("").await, Err(folder) if folder.kind() == ErrorKind::InvalidInput);
    update(&[("large", 0o600, &"x".repeat((16 << 20) + 1))], &[]).await?;
    assert_matches!(read("large").await, Err(large) if large.kind() == ErrorKind::FileTooLarge);
    update(&[], &["large"]).await?;

    shop.stop(&id).await?;
    assert_matches!(update(&[], &["settings"]).await, Err(DockerError::Missing { .. }));
    update(&[("settings", 0o600, "third")], &[]).await?;
    assert_eq!(read("settings").await?.as_deref(), Some(b"third".as_slice()), "a stopped container");
    Ok(())
}

#[rstest]
#[case::that_its_program_takes(Program::TOLERANT, "second", true, Fault::CrashAfter)]
#[case::until_its_fence_closes(Program::TOLERANT, "second", true, Fault::Unreachable)]
#[case::that_its_program_refuses(Program::TOLERANT, "broken", true, Fault::CrashAfter)]
#[case::that_its_program_ends_for(Program::STRICT, "broken", false, Fault::CrashAfter)]
#[case::that_its_program_ends_for_until_docker_restarts_it(Program { restart: RestartPolicyNameEnum::UNLESS_STOPPED, ..Program::STRICT }, "broken", false)]
#[case::whose_program_ends_once_the_former_files_are_back(
    Program {
        serve: "load() { [ -z \"$refused\" ] || exit 1; if grep -q broken /etc/key; then refused=1; else cp /etc/key /tmp/loaded; fi; }; trap load HUP; load; while :; do sleep 1 & wait; done",
        reload: "kill -HUP 1; sleep 1; ! grep -q broken /etc/key",
        ..
    },
    "broken",
    false
)]
#[tokio::test]
async fn an_edit_leaves_one_whole_revision_and_the_next_run_installs_its_own(#[case] program: Program, #[case] text: &str, #[case] stays: bool, #[case(opt)] fault: Option<Fault>) -> Outcome<()> {
    let trial = async |point: &Arc<Failpoint>| {
        let (shop, (_home, [first, second]), unused) = (Shop::open("revision")?, revisions().await?, Failpoint::off());
        let [former, next] = [(&first, "first", "cache/"), (&second, "second", "cache")];
        let version = |(revision, text, _): (&Revision, &str, &str)| program.spec(&shop, revision, text);
        let id = shop.install(&version(former)).await?;
        let [wire, fence] = if fault == Some(Fault::Unreachable) { [&unused, point] } else { [point, &unused] };
        let docker = shop.cut(wire, Call::is_write)?;
        let asked = Arc::clone(fence);
        let asking = move || -> BoxFuture<'static, io::Result<()>> {
            let asked = Arc::clone(&asked);
            Box::pin(async move { asked.call(ready(Ok(())), || io::Error::other("the claim ended")).await })
        };
        let edited = docker.run(docker.0.clone().with(|docker| docker.fenced(asking)).install(&program.spec(&shop, &second, text))).await?;
        assert!(!fence.is_reached() || wire.calls() < fence.calls(), "{} writes reached Docker though the fence was asked {} times: {point}", wire.calls(), fence.calls());
        let is_taken = matches!(edited, Some(Ok(_)));
        assert_eq!(is_taken, !point.is_reached() && text == "second", "{edited:?}");
        if !point.is_reached() {
            let lasting = if is_taken { next } else { former };
            let running = shop.summaries().await?.into_iter().filter_map(|held| held.id).exactly_one().map_err(|left| left.to_string())?;
            assert!(!stays || running == id, "a program that went on got a new container after {edited:?}");
            assert_eq!(held(&shop, &running).await?, whole(lasting), "after {edited:?}");
            assert_eq!(shop.settled(&version(lasting)).await?, running, "a run that repeats what is left");
        }
        let current = shop.settled(&version(next)).await?;
        assert_eq!(held(&shop, &current).await?, whole(next), "the next run after {point}");
        Ok(())
    };
    match fault {
        Some(fault) => at_each_write(fault, trial).await,
        None => Box::pin(trial(&Failpoint::off())).await,
    }
}

#[tokio::test]
async fn a_file_changes_only_when_the_program_handles_the_signal_to_reload_it() -> Outcome<()> {
    const IDLE: &str = "exec sleep 600";
    const HANDLING: &str = "trap : HUP; until [ -e /tmp/crashed ]; do sleep 1 & wait; done; rm /tmp/crashed; exit 1";
    let programs = [("idle", IDLE, false, "first"), ("idle-behind-an-init", IDLE, true, "first"), ("handling", HANDLING, false, "second"), ("handling-behind-an-init", HANDLING, true, "second")];
    let shop = Shop::open("reload")?;
    let apply = async |text: &str| {
        let containers = programs.map(|(name, script, init, _)| {
            let host = HostConfig { init: Some(init), restart_policy: Some(restarting(RestartPolicyNameEnum::UNLESS_STOPPED)), ..HostConfig::default() };
            nev![ContainerSpec { uploads: vec![key(text)], ..shop.program(name, script, host) }]
        });
        shop.converge(&Desired { containers: containers.into(), .. }).await
    };
    let started = apply("first").await?;
    let refused = apply("second").await.err().into_iter().flat_map(NEVec::<DockerError>::from).map(|failure| match failure {
        DockerError::IgnoredSignal { container, signal: Signal::Hup } => Ok(container),
        other => Err(other),
    });
    let refused = refused.collect::<Result<BTreeSet<_>, _>>()?;
    for (name, .., text) in programs {
        let id = started.get(&Resource::Container(shop.project.container_name(name))).ok_or("a plan names each container it started")?;
        let held = shop.commands(id).exec(shell("cat /etc/key")).await?;
        assert_eq!((held.as_slice(), refused.contains(id)), (text.as_bytes(), text == "first"), "{name}");
    }

    let crashing = shop.project.container_name("handling");
    shop.commands(&crashing).exec(shell("touch /tmp/crashed")).await?;
    let restarted = async {
        while shop.container(&crashing).await?.is_none_or(|held| held.restarts == 0) {
            sleep(Duration::from_millis(100)).await;
        }
        Outcome::Ok(())
    };
    timeout(ENDING, restarted).await.map_err(|_| "Docker leaves a program down that crashed after it reloaded a file")??;
    Ok(())
}

#[rstest]
#[case::that_it_stopped(true, async |docker: &ProjectClient, web: &ContainerSpec| docker.restart_with(&web.name, vec![key("second")]).await)]
#[case::that_it_created(false, async |docker: &ProjectClient, web: &ContainerSpec| docker.create(web).await.map(drop))]
#[tokio::test]
async fn a_fence_that_closes_leaves_a_container_as_it_was(#[case] serves: bool, #[case] change: impl AsyncFn(&ProjectClient, &ContainerSpec) -> Result<(), DockerError>) -> Outcome<()> {
    let shop = Shop::open("fenced")?;
    let web = shop.service("web", None, HostConfig::default());
    OptionFuture::from(serves.then(|| shop.install(&web))).await.transpose()?;
    let (former, observer, name) = (runs(&shop, &web.name).await?, shop.clone(), web.name.clone());
    let until_it_changes = move || -> BoxFuture<'static, io::Result<()>> {
        let (observer, name) = (observer.clone(), name.clone());
        Box::pin(async move { (runs(&observer, &name).await? == former).ok_or_else(|| io::Error::other("the claim ended")) })
    };
    let fenced = shop.0.clone().with(|docker| docker.fenced(until_it_changes));
    assert_matches!(change(&fenced, &web).await, Err(DockerError::Fenced(_)));
    fenced.finished().await;
    assert_eq!(runs(&shop, &web.name).await?, former, "whether the container is there and runs");
    change(&shop, &web).await?;
    assert_eq!(shop.read_file(&web.name, "/etc/key").await?, serves.then(|| b"second".to_vec()), "the next owner");
    Ok(())
}

// --- [UPLOADS]

#[tokio::test]
async fn an_uploaded_file_gets_the_owner_its_image_knows_and_takes_no_place_that_is_taken() -> Outcome<()> {
    const KNOWN: &str = r#"
        nobody=$(id -u nobody)
        echo "own $(id -u):$(id -g)"
        echo "named $nobody:$(id -g nobody)"
        echo "grouped $nobody:$(id -g daemon)"
        echo "numbered 4000:0"
        echo "linked $nobody:$(id -g nobody)""#;
    let named = |user: &str, group: Option<&str>| FileOwner::Named { user: user.to_owned(), group: group.map(str::to_owned) };
    let upload = |path: &str, owner| Upload { path: path.to_owned(), owner, bytes: b"key".to_vec().into(), .. };
    let shop = Shop::open("files")?;
    let taken = Upload { exclusive: true, ..upload("/etc/passwd", FileOwner::Container) };
    let web = ContainerSpec { uploads: vec![taken], ..shop.echoing("web") };
    for refused in [shop.install(&web).await, shop.create(&web).await] {
        assert_matches!(refusal(refused)?, DockerError::Occupied { path, .. } if path == "/etc/passwd");
    }
    assert_eq!(shop.summaries().await?, []);

    let owners = [("/tmp/own", FileOwner::Container), ("/tmp/named", named("nobody", None)), ("/tmp/grouped", named("nobody", Some("daemon"))), ("/tmp/numbered", named("4000", None))];
    let uploads = owners.map(|(path, owner)| upload(path, owner)).into();
    let id = shop.install(&ContainerSpec { uploads, ..shop.echoing("web") }).await?;
    docker(&["exec", "--user", "0", &id, "sh", "-c", "cd /etc && mv passwd accounts && ln -s accounts passwd"], "")?;
    shop.upload(&id, &[upload("/tmp/linked", named("nobody", None))]).await?;
    let owners = shop.commands(&id).exec(shell("cd /tmp && stat -c '%n %u:%g' own named grouped numbered linked")).await?;
    assert_eq!(String::from_utf8(owners)?, String::from_utf8(shop.commands(&id).exec(shell(KNOWN)).await?)?);
    Ok(())
}

// --- [READS]

#[tokio::test]
async fn a_concurrent_read_returns_one_complete_file_version() -> Outcome<()> {
    let (shop, id) = Shop::serving("files").await?;
    shop.commands(&id).exec(shell("printf aa >/tmp/held")).await?;
    let replacing = shop.commands(&id).exec(shell("cd /tmp; while :; do printf bbbbb >next; mv -f next held; printf aa >next; mv -f next held; done"));
    let reading = async {
        let reads = stream::iter(0..60).map(async |_| shop.read_file(&id, "/tmp/held").await);
        let held = reads.buffer_unordered(BOUND.get()).try_collect::<Vec<_>>().await?;
        let torn = held.into_iter().filter(|held| !matches!(held.as_deref(), Some(b"aa" | b"bbbbb"))).collect::<Vec<_>>();
        assert_eq!(torn, Vec::<Option<Vec<u8>>>::new());
        Outcome::Ok(())
    };
    tokio::select! {
        ended = replacing => Err(format!("{ended:?} while the file was read").into()),
        read = reading => read,
    }
}
