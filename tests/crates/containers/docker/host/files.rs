use core::assert_matches;
use core::time::Duration;
use std::collections::BTreeSet;
use std::sync::Arc;

use futures::{StreamExt, TryStreamExt, stream};
use itertools::Itertools;
use nonempty_collections::{NEVec, nev};
use rstest::rstest;
use serde_json::{Value, json};
use tempfile::TempDir;
use tokio::io::sink;
use tokio::time::{sleep, timeout};
use zirbana_docker::containers::exec::Limits;
use zirbana_docker::containers::files::{Contents, FileOwner, FileUpdate, Upload, UploadChange};
use zirbana_docker::containers::{Container, Revision, health::Probe, temporary::IMAGES};
use zirbana_docker::projects::plan::Desired;
use zirbana_docker::{ContainerSpec, DockerError, Project, ProjectClient, Resource};
use zirbana_docker_tests::{docker, image};
use zirbana_faults::{Failpoint, Fault};
use zirbana_registry::{PinnedImage, sha256};
use zirbana_service_manager::supervision::{Reload, Signal};
use zirbana_terminal::process::{CommandOutput, ExitStatus};

use super::{BOUND, ENDING, Outcome, archive, at_each_closed_fence, at_each_write, check, cut, echoing, project, refusal, run_program, service, settled, shell, started, with_settings};

// --- [FIXTURES] ------------------------------------------------------------------------

fn key(text: &str) -> Upload { Upload { path: "/etc/key".to_owned(), bytes: text.as_bytes().to_vec().into(), on_change: UploadChange::Reload, .. } }

// --- [REVISIONS]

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

#[derive(Debug, Clone, Copy)]
struct Program {
    serve: &'static str = "cp /etc/key /tmp/loaded; exec sleep 600",
    reload: &'static str = "cp /etc/key /tmp/loaded; ! grep -q broken /tmp/loaded",
    restart: &'static str = "no",
}

impl Program {
    const TOLERANT: Self = Self { .. };
    const STRICT: Self = Self {
        serve: "load() { ! grep -q broken /etc/key || exit 1; cp /etc/key /tmp/loaded; }; trap load HUP; load; while :; do sleep 1 & wait; done",
        reload: "until cmp -s /etc/key /tmp/loaded; do kill -HUP 1; sleep 0.1; done",
        ..
    };

    fn spec(self, project: &Project, revision: &Revision, text: &str) -> Outcome<ContainerSpec> {
        let reload = Reload::Command(nev!["sh".to_owned(), "-c".to_owned(), self.reload.to_owned()]);
        let probe = Probe { check: Some(check("cmp -s /etc/key /tmp/loaded")), within: ENDING, .. };
        let web = ContainerSpec { revision: Some(revision.clone()), uploads: vec![key(text)], reload, probe, ..echoing(project, "web") };
        with_settings(web, json!({ "Entrypoint": ["sh", "-c", self.serve], "HostConfig": { "RestartPolicy": { "Name": self.restart } } }))
    }
}

async fn held(engine: &ProjectClient, id: &str) -> Outcome<String> {
    let files = engine.output(id, shell("cat /app/main /etc/key /tmp/loaded; echo; ls -Ap /app; test -w /app/main && echo writable")).await?;
    let revision = engine.observe().await?.contents.get(id).and_then(Contents::revision).cloned();
    Ok(format!("{}{}", String::from_utf8(files)?, revision.map_or_else(String::new, |digest| digest.to_string())))
}

fn whole(text: &str, cache: &str) -> String { format!("{text}{text}{text}\n{cache}\nmain\nonly-{text}\nwritable\n{}", sha256(text.as_bytes())) }

// --- [TESTS] ---------------------------------------------------------------------------

// --- [UPDATES]

#[rstest]
#[case::without_capabilities(IMAGES.curl.clone(), "/tmp", json!(["ALL"]))]
#[case::without_programs(image("static_web_server")?.parse()?, "/public", json!([]))]
#[tokio::test]
async fn a_file_update_leaves_whole_files_and_nothing_beside_them(#[case] image: PinnedImage, #[case] folder: &str, #[case] dropped: Value) -> Outcome<()> {
    let engine = project("files")?;
    let mut spec = with_settings(echoing(&engine.project, "web"), json!({ "HostConfig": { "CapDrop": dropped } }))?;
    spec.body.0.entrypoint = spec.body.0.entrypoint.filter(|_| image == spec.image);
    spec.image = image;
    let id = engine.install(&spec).await?;
    let path = |name: &str| [folder, name].into_iter().filter(|part| !part.is_empty()).join("/");
    let update = async |uploads: &[(&str, u32, &str)], removed: &[&str]| {
        let uploads = uploads.iter().map(|&(name, mode, content)| Upload { path: path(name), mode, bytes: content.as_bytes().to_vec().into(), .. }).collect();
        engine.update_files(&id, &FileUpdate { uploads, removed: removed.iter().map(|name| path(name)).collect(), .. }).await
    };
    let extent = async || engine.download_archive(&id, folder, &mut sink()).await;
    let read = async |name: &str| engine.read_file(&id, &path(name), Limits { .. }).await;

    update(&[("settings", 0o600, "first"), ("key", 0o600, "key")], &[]).await?;
    let first = extent().await?;
    let second = "second \0 generation";
    update(&[("key", 0o600, "next"), ("settings", 0o640, second)], &[]).await?;
    assert_eq!(first, extent().await?, "an update leaves another file in {folder}");
    let mode = engine.file_status(&id, &path("settings")).await?.map(|held| held.file_mode & 0o777);
    assert_eq!((mode, read("settings").await?.as_deref()), (Some(0o640), Some(second.as_bytes())));
    assert_matches!(update(&[("settings", 0o600, "lost")], &["key", ""]).await, Err(DockerError::Exited { .. }), "a folder is no file to remove");
    assert_eq!((read("key").await?.as_deref(), read("settings").await?.as_deref()), (Some(b"next".as_slice()), Some(second.as_bytes())), "a refused update changes nothing");

    update(&[("locales/de/orders", 0o600, "nested")], &[]).await?;
    update(&[], &["locales/de/orders"]).await?;
    update(&[("locales", 0o600, "flat")], &["key"]).await?;
    assert_eq!((read("locales").await?.as_deref(), read("key").await?), (Some(b"flat".as_slice()), None), "a file in place of a folder whose last file is gone");
    assert_matches!(read("").await, Err(DockerError::NotRegularFile { .. }));
    assert_matches!(engine.read_file(&id, &path("settings"), Limits { bytes: 4, .. }).await, Err(DockerError::OutputLimit { limit: 4, .. }));

    engine.api().pause_container(&id).await?;
    let removed = update(&[], &["locales"]).await;
    assert_eq!(removed.is_ok(), engine.file_status(&id, &path("locales")).await?.is_none(), "a paused container: {removed:?}");
    engine.api().unpause_container(&id).await?;
    engine.stop(&id).await?;
    assert_matches!(update(&[], &["settings"]).await, Err(DockerError::Stopped { .. }));
    update(&[("settings", 0o600, "third")], &[]).await?;
    assert_eq!(read("settings").await?.as_deref(), Some(b"third".as_slice()), "a stopped container");
    Ok(())
}

#[tokio::test]
async fn an_edit_interrupted_at_any_write_ends_in_the_whole_revision() -> Outcome<()> {
    let trial = async |point: &Arc<Failpoint>| {
        let (engine, (_home, [first, second])) = (project("revision")?, revisions().await?);
        let id = engine.install(&Program::TOLERANT.spec(&engine.project, &first, "first")?).await?;
        assert_eq!(held(&engine, &id).await?, whole("first", "cache/"));
        let (docker, _wire) = cut(&engine, point)?;
        let next = Program::TOLERANT.spec(&engine.project, &second, "second")?;
        let edited = run_program(point, docker.install(&next)).await?;
        assert!(point.is_reached() || matches!(&edited, Some(Ok(container)) if *container == id), "the container stays for an edit of what it holds: {edited:?}");
        let current = settled(&engine, &next).await?;
        assert_eq!(held(&engine, &current).await?, whole("second", "cache"), "the next run after {point}");
        Ok(())
    };
    at_each_write(Fault::CrashAfter, trial).await
}

#[rstest]
#[case::and_goes_on(Program::TOLERANT)]
#[case::and_ends(Program::STRICT)]
#[case::and_ends_until_docker_restarts_it(Program { restart: "unless-stopped", ..Program::STRICT })]
#[case::and_ends_once_the_former_one_is_back(Program {
    serve: "load() { [ -z \"$refused\" ] || exit 1; if grep -q broken /etc/key; then refused=1; else cp /etc/key /tmp/loaded; fi; }; trap load HUP; load; while :; do sleep 1 & wait; done",
    reload: "kill -HUP 1; sleep 1; ! grep -q broken /etc/key",
    ..
})]
#[tokio::test]
async fn a_program_that_refuses_an_update_gets_all_of_its_former_revision_back(#[case] program: Program) -> Outcome<()> {
    let (engine, (_home, [first, second])) = (project("reload")?, revisions().await?);
    let version = |revision, text| program.spec(&engine.project, revision, text);
    engine.install(&version(&first, "first")?).await?;
    let refused = refusal(engine.install(&version(&second, "broken")?).await)?;
    let running = engine.container(&engine.project.container_name("web")).await?.filter(Container::is_running).ok_or_else(|| format!("nothing runs after {refused:?}"))?.id;
    assert_eq!(held(&engine, &running).await?, whole("first", "cache/"), "after {refused:?}");
    assert_eq!(settled(&engine, &version(&first, "first")?).await?, running, "nothing is left to change for the former version");
    assert_eq!(engine.install(&version(&second, "second")?).await?, running, "the container stays for an update its program takes");
    assert_eq!(held(&engine, &running).await?, whole("second", "cache"));
    Ok(())
}

#[tokio::test]
async fn a_file_changes_only_when_the_program_handles_the_signal_to_reload_it() -> Outcome<()> {
    const IDLE: &str = "exec sleep 600";
    const HANDLING: &str = "trap : HUP; until [ -e /tmp/crashed ]; do sleep 1 & wait; done; rm /tmp/crashed; exit 1";
    let programs = [("idle", IDLE, false, "first"), ("idle-behind-an-init", IDLE, true, "first"), ("handling", HANDLING, false, "second"), ("handling-behind-an-init", HANDLING, true, "second")];
    let engine = project("reload")?;
    let apply = async |text: &str| {
        let specs = programs.map(|(name, script, init, _)| {
            let web = ContainerSpec { uploads: vec![key(text)], ..echoing(&engine.project, name) };
            with_settings(web, json!({ "Entrypoint": ["sh", "-c", script], "HostConfig": { "Init": init, "RestartPolicy": { "Name": "unless-stopped" } } }))
        });
        let containers = specs.into_iter().map(|spec| spec.map(NEVec::new)).collect::<Outcome<_>>()?;
        Outcome::Ok(engine.converge(&Desired { containers, .. }).await)
    };
    let started = apply("first").await??;
    let refused = apply("second").await?.err().into_iter().flat_map(NEVec::<DockerError>::from).map(|failure| match failure {
        DockerError::IgnoredSignal { container, signal: Signal::Hup } => Ok(container),
        other => Err(other),
    });
    let refused = refused.collect::<Result<BTreeSet<_>, _>>()?;
    for (name, .., text) in programs {
        let id = started.get(&Resource::Container(engine.project.container_name(name))).ok_or("a plan names each container it started")?;
        let held = engine.output(id, shell("cat /etc/key")).await?;
        assert_eq!((held.as_slice(), refused.contains(id)), (text.as_bytes(), text == "first"), "{name}");
    }

    let crashing = engine.project.container_name("handling");
    let begun = async || Outcome::Ok(engine.container(&crashing).await?.filter(Container::is_running).and_then(|running| running.started));
    let first = begun().await?;
    engine.output(&crashing, shell("touch /tmp/crashed")).await?;
    let restarted = async {
        while [None, first].contains(&begun().await?) {
            sleep(Duration::from_millis(100)).await;
        }
        Outcome::Ok(())
    };
    timeout(ENDING, restarted).await.map_err(|_| "Docker leaves a program down that crashed after it reloaded a file")??;
    Ok(())
}

// --- [FENCES]

#[tokio::test]
async fn a_reload_sends_no_write_after_its_fence_closed() -> Outcome<()> {
    let (engine, (_home, [first, _]), writes) = (project("reload")?, revisions().await?, Failpoint::off());
    let plain = Program::TOLERANT.spec(&engine.project, &first, "first")?;
    let version = |admitted: usize| ContainerSpec { uploads: vec![key(&admitted.to_string())], ..plain.clone() };
    let id = engine.install(&plain).await?;
    let (docker, _wire) = cut(&engine, &writes)?;
    let reload = async |fenced: &ProjectClient, admitted: usize| fenced.install(&version(admitted)).await;
    let admitted = at_each_closed_fence(&docker, reload, async |admitted| {
        assert_eq!(writes.calls(), (0..=admitted).sum::<usize>(), "writes that reached Docker before the fence closed after {admitted}");
        assert_eq!(engine.install(&version(admitted)).await?, id, "the next owner goes on in the same container");
        assert_eq!(engine.output(&id, shell("cat /etc/key /tmp/loaded")).await?, admitted.to_string().repeat(2).as_bytes(), "the next owner after {admitted} writes");
        Ok(())
    });
    assert!(admitted.await? > 0, "a reload writes nothing");
    Ok(())
}

#[tokio::test]
async fn a_restart_starts_its_container_again_at_whatever_write_its_fence_closes() -> Outcome<()> {
    let (engine, id) = started("files").await?;
    let written = async || engine.read_file(&id, "/etc/key", Limits { .. }).await;
    let restart = async |fenced: &ProjectClient, _| fenced.restart_with(&id, vec![key("second")]).await;
    let admitted = at_each_closed_fence(&engine, restart, async |admitted| {
        assert!(engine.container(&id).await?.as_ref().is_some_and(Container::is_running), "the container stays down after {admitted} writes");
        assert_eq!(written().await?, None, "a file is written after {admitted} writes");
        Ok(())
    });
    assert!(admitted.await? > 1, "a stop and an upload are two writes");
    assert_eq!((engine.container(&id).await?.is_some_and(|web| web.is_running()), written().await?.as_deref()), (true, Some(b"second".as_slice())));
    Ok(())
}

#[tokio::test]
async fn a_container_is_gone_at_whatever_write_of_its_creation_the_fence_closes() -> Outcome<()> {
    let engine = project("fenced")?;
    let web = echoing(&engine.project, "web");
    let admitted = at_each_closed_fence(
        &engine,
        async |fenced: &ProjectClient, _| fenced.create(&web).await,
        async |admitted| {
            assert_eq!(engine.container(&web.name).await?, None, "what {admitted} writes left behind");
            Ok(())
        },
    );
    assert!(admitted.await? > 1, "nobody asked the fence again once Docker had created the container");

    let id = engine.create(&service(&engine.project, "joined", json!({}))?).await?;
    engine.launch(&id).await?;
    assert!(engine.network(&engine.project.network().name).await?.is_some(), "a single container brings the network of its project");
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
    let engine = project("files")?;
    let taken = Upload { exclusive: true, ..upload("/etc/passwd", FileOwner::Container) };
    let refused = refusal(engine.install(&ContainerSpec { uploads: vec![taken], ..echoing(&engine.project, "web") }).await)?;
    assert_matches!(refused, DockerError::Occupied { path, .. } if path == "/etc/passwd");
    assert_eq!(engine.summaries().await?, []);

    let owners = [("/tmp/own", FileOwner::Container), ("/tmp/named", named("nobody", None)), ("/tmp/grouped", named("nobody", Some("daemon"))), ("/tmp/numbered", named("4000", None))];
    let uploads = owners.map(|(path, owner)| upload(path, owner)).into();
    let id = engine.install(&ContainerSpec { uploads, ..echoing(&engine.project, "web") }).await?;
    docker(&["exec", "--user", "0", &id, "sh", "-c", "cd /etc && mv passwd accounts && ln -s accounts passwd"], "")?;
    engine.upload(&id, &[upload("/tmp/linked", named("nobody", None))]).await?;
    let owners = engine.output(&id, shell("cd /tmp && stat -c '%n %u:%g' own named grouped numbered linked")).await?;
    assert_eq!(String::from_utf8(owners)?, String::from_utf8(engine.output(&id, shell(KNOWN)).await?)?);
    Ok(())
}

// --- [READS]

#[tokio::test]
async fn a_concurrent_read_returns_one_complete_file_version() -> Outcome<()> {
    let (engine, id) = started("files").await?;
    engine.output(&id, shell("printf aa >/tmp/held")).await?;
    let replacing = engine.output(&id, shell("cd /tmp; while :; do printf bbbbb >next; mv -f next held; printf aa >next; mv -f next held; done"));
    let reading = async {
        let reads = stream::iter(0..60).map(async |_| engine.read_file(&id, "/tmp/held", Limits { .. }).await);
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

#[tokio::test]
async fn a_captured_command_keeps_its_status_and_both_streams_up_to_their_limit() -> Outcome<()> {
    let (engine, id) = started("files").await?;
    let input = (0_u32..1 << 20).flat_map(u32::to_le_bytes).collect::<Vec<_>>();
    let capture = async |script, limits| timeout(ENDING, engine.capture(&id, shell(script), Some(&input), limits)).await;
    let ended = |status, stdout: &str, stderr: &str| CommandOutput { status: ExitStatus::Exited(status), stdout: stdout.into(), stderr: stderr.into() };
    let digest = "1f7a6345e9b0e88fbda1b3deadf54bb6f18ccbf548a244bf2de33179c243c0ff  -\n";
    assert_eq!(capture("sha256sum; echo done >&2", Limits { .. }).await??, ended(0, digest, "done\n"));
    assert_eq!(capture("echo refused >&2; exit 9", Limits { .. }).await??, ended(9, "", "refused\n"), "a command that reads none of its input");
    let CommandOutput { stdout, stderr, .. } = capture("cat >/tmp/record && cat /tmp/record && cat /tmp/record >&2", Limits { bytes: input.len(), complete_stderr: true, .. }).await??;
    assert!([&stdout, &stderr] == [&input; 2], "{} and {} of {} bytes", stdout.len(), stderr.len(), input.len());
    for script in ["cat", "cat >&2"] {
        assert_matches!(capture(script, Limits { bytes: 4, complete_stderr: true, .. }).await?, Err(DockerError::OutputLimit { limit: 4, .. }), "`{script}` still reads");
    }
    Ok(())
}
