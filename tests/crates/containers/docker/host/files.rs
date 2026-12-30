use core::sync::atomic::{AtomicUsize, Ordering};
use core::{assert_matches, future::ready};
use std::path::{Path, PathBuf};
use std::{io, sync::Arc};

use futures::{StreamExt, TryStreamExt, stream};
use nonempty_collections::nev;
use rstest::rstest;
use serde_json::{Value, json, value};
use tar::Builder;
use tempfile::TempDir;
use tokio::{io::sink, time::timeout};
use uuid::Uuid;
use zirbana_docker::containers::{Container, Exit};
use zirbana_docker::projects::plan::Change;
use zirbana_docker::{
    ContainerSpec, Docker, DockerError, Project,
    containers::Revision,
    containers::exec::Limits,
    containers::files::{Contents, FileOwner, FileUpdate, Upload, UploadChange},
    containers::temporary::IMAGES,
};
use zirbana_docker_tests::{docker, image};
use zirbana_faults::{Failpoint, Fault};
use zirbana_registry::{PinnedImage, sha256};
use zirbana_service_manager::supervision::Reload;
use zirbana_terminal::process::{CommandOutput, ExitStatus};

use super::{BOUND, ENDING, Outcome, at_each_write, cut, echoing, engine, planned, project, refusal, run_program, shell, shown, with_settings};

// --- [FIXTURES] ------------------------------------------------------------------------

async fn start_web() -> Outcome<(Docker, Project, String)> {
    let (engine, project) = (engine()?, project("files")?);
    let id = engine.converge(&echoing(&project, "web")).await.map_err(shown)?;
    Ok((engine, project, id))
}

pub(super) async fn revisions(home: &Path) -> Outcome<[Revision; 2]> {
    let pack = |name: &str, cache: fn(PathBuf) -> io::Result<()>| {
        let (source, revision) = (home.join(name), Revision::new(home, sha256(name.as_bytes())));
        fs_err::create_dir(&source)?;
        fs_err::write(source.join("main"), name)?;
        fs_err::write(source.join(format!("only-{name}")), "")?;
        cache(source.join("cache"))?;
        let mut packing = Builder::new(fs_err::File::create(&revision.archive)?);
        packing.append_dir_all("app", &source)?;
        packing.finish()?;
        Outcome::Ok(revision)
    };
    let (first, second) = (pack("first", fs_err::create_dir)?, pack("second", |file| fs_err::write(file, ""))?);
    let files = second.since(&first.digest).await?.ok_or("the archives of both revisions are there")?;
    let second = Revision { update: Some((first.digest.clone(), files)), ..second };
    Ok([first, second])
}

// --- [TESTS] ---------------------------------------------------------------------------

// --- [FILES]

#[rstest]
#[case::without_capabilities(IMAGES.curl.clone(), "/tmp", json!(["ALL"]))]
#[case::without_programs(image("static_web_server")?.parse()?, "/public", json!([]))]
#[tokio::test]
async fn a_file_update_leaves_whole_files_and_nothing_beside_them(#[case] image: PinnedImage, #[case] folder: &str, #[case] dropped: Value) -> Outcome<()> {
    let (engine, project) = (engine()?, project("files")?);
    let mut spec = with_settings(echoing(&project, "web"), json!({ "HostConfig": { "CapDrop": dropped } }))?;
    spec.body.0.entrypoint = spec.body.0.entrypoint.filter(|_| image == spec.image);
    spec.image = image;
    let id = engine.converge(&spec).await.map_err(shown)?;
    let [settings, key] = ["settings.toml", "key.pem"].map(|name| format!("{folder}/{name}"));
    let change = async |uploads: Vec<Upload>, removed: &[&String]| {
        engine.update_files(&project.namespace, &id, &FileUpdate { uploads, removed: removed.iter().map(|path| (*path).clone()).collect(), .. }).await
    };
    let extent = async || engine.download_archive(&id, folder, &mut sink()).await;
    let read = async |path: &String| engine.read_file(&project.namespace, &id, path, Limits { .. }).await;
    let file = |path: &String, mode, content: &[u8]| Upload { path: path.clone(), mode, bytes: content.to_vec().into(), .. };
    let second = b"second \0 generation";

    change(vec![file(&settings, 0o600, b"first"), file(&key, 0o600, b"key")], &[]).await?;
    let first = extent().await?;
    change(vec![file(&key, 0o600, b"next"), file(&settings, 0o640, second)], &[]).await?;
    assert_eq!(first, extent().await?, "an update leaves another file in {folder}");
    let mode = engine.file_status(&id, &settings).await?.map(|held| held.file_mode & 0o777);
    assert_eq!((mode, read(&settings).await?.as_deref()), (Some(0o640), Some(second.as_slice())));
    let refused = change(vec![file(&settings, 0o600, b"lost")], &[&key, &folder.to_owned()]).await;
    assert_matches!(refused, Err(DockerError::Exited { .. }), "a folder is no file to remove");
    assert_eq!((read(&key).await?.as_deref(), read(&settings).await?.as_deref()), (Some(b"next".as_slice()), Some(second.as_slice())), "a refused update changes nothing");
    let (flat, nested) = (format!("{folder}/locales"), format!("{folder}/locales/de/orders"));
    change(vec![file(&nested, 0o600, b"nested")], &[]).await?;
    change(Vec::new(), &[&nested]).await?;
    change(vec![file(&flat, 0o600, b"flat")], &[]).await?;
    assert_eq!(read(&flat).await?.as_deref(), Some(b"flat".as_slice()), "a file in place of a folder whose last file is gone");
    change(Vec::new(), &[&key]).await?;
    assert_eq!((read(&key).await?, read(&format!("{folder}/absent")).await?), (None, None));
    assert_matches!(read(&folder.to_owned()).await, Err(DockerError::NotRegularFile { .. }));
    assert_matches!(engine.read_file(&project.namespace, &id, &settings, Limits { bytes: 4, .. }).await, Err(DockerError::OutputLimit { limit: 4, .. }));

    engine.api().pause_container(&id).await?;
    let removed = change(Vec::new(), &[&flat]).await;
    assert_eq!(removed.is_ok(), engine.file_status(&id, &flat).await?.is_none(), "a paused container: {removed:?}");
    engine.api().unpause_container(&id).await?;
    engine.stop(&id).await?;
    assert_matches!(change(Vec::new(), &[&settings]).await, Err(DockerError::Stopped { .. }));
    change(vec![file(&settings, 0o600, b"third")], &[]).await?;
    assert_eq!(read(&settings).await?.as_deref(), Some(b"third".as_slice()), "a stopped container");
    Ok(())
}

#[tokio::test]
async fn an_edit_interrupted_at_any_write_ends_in_the_whole_revision() -> Outcome<()> {
    let trial = async |point: &Arc<Failpoint>| {
        let (engine, project, home) = (engine()?, project("revision")?, TempDir::new_in("/tmp")?);
        let [first, second] = revisions(home.path()).await?;
        let spec = |revision: &Revision| ContainerSpec { revision: Some(revision.clone()), ..echoing(&project, "web") };
        let held = async |id: &str| {
            let files = engine.output(id, shell("cat /app/main; echo; ls -Ap /app; test -w /app/main && echo writable")).await?;
            let current = engine.observe_project(&project, BOUND).await.map_err(shown)?.contents;
            Outcome::Ok((String::from_utf8(files)?, current.get(id).and_then(Contents::revision).cloned()))
        };

        let id = engine.converge(&spec(&first)).await.map_err(shown)?;
        assert_eq!(held(&id).await?, ("first\ncache/\nmain\nonly-first\nwritable\n".to_owned(), Some(first.digest)));
        let (docker, _wire) = cut(home.path(), point)?;
        let edited = run_program(point, docker.converge(&spec(&second))).await?;
        assert!(point.is_reached() || matches!(&edited, Some(Ok(container)) if *container == id), "the container stays for an edit of what it holds: {edited:?}");
        let current = engine.converge(&spec(&second)).await.map_err(shown)?;
        assert_eq!(held(&current).await?, ("second\ncache\nmain\nonly-second\nwritable\n".to_owned(), Some(second.digest.clone())), "the next run after {point}");
        assert_matches!(planned(&engine, &spec(&second)).await?, Change::Keep { files: None, run: None, .. });
        Ok(())
    };
    at_each_write(Fault::CrashAfter, trial).await
}

#[tokio::test]
async fn a_stored_service_runs_once_with_its_files_and_secrets() -> Outcome<()> {
    let (engine, project, home) = (engine()?, project("stored")?, TempDir::new_in("/tmp")?);
    let ([key, token], program) = ([(); 2].map(|()| Uuid::new_v4().to_string()), b"cat /etc/key; printf %s \"$TOKEN\"");
    let (source, archive) = (home.path().join("main"), home.path().join("revision.tar"));
    fs_err::write(&source, program)?;
    let mut packing = Builder::new(fs_err::File::create(&archive)?);
    packing.append_path_with_name(&source, "app/main")?;
    packing.finish()?;
    let body = json!({ "Entrypoint": ["sh", "/app/main"], "Env": [format!("TOKEN={token}")], "HostConfig": { "RestartPolicy": { "Name": "unless-stopped" } } });
    let declared = ContainerSpec {
        image: IMAGES.curl.clone(),
        uploads: vec![Upload { path: "/etc/key".to_owned(), bytes: key.clone().into_bytes().into(), .. }],
        revision: Some(Revision { digest: sha256(program), archive, update: None }),
        ..with_settings(echoing(&project, "web"), body)?
    };
    let restored = ContainerSpec::deserialize(ContainerSpec::serialize(&declared, value::Serializer)?)?;
    assert_eq!(restored, declared);

    let invocation = restored.invocation(project.container_name("run"), []);
    let id = engine.create(&invocation).await?;
    engine.launch(&id).await?;
    let exit = timeout(ENDING, engine.wait_exit(&id, None)).await??;
    assert_eq!((exit, engine.tail_logs(&id, 1, Limits { .. }).await?), (Exit { status: 0, cause: None }, format!("{key}{token}")), "run {id}");
    Ok(())
}

#[tokio::test]
async fn a_reload_interrupted_at_any_write_ends_with_the_new_file_in_the_same_container() -> Outcome<()> {
    let trial = async |point: &Arc<Failpoint>| {
        let (engine, project, home) = (engine()?, project("reload")?, TempDir::new_in("/tmp")?);
        let spec = |text: &str, on_change| {
            let upload = Upload { path: "/etc/key".to_owned(), bytes: text.as_bytes().to_vec().into(), on_change, .. };
            ContainerSpec { uploads: vec![upload], reload: Reload::Command(nev!["cp".to_owned(), "/etc/key".to_owned(), "/tmp/loaded".to_owned()]), ..echoing(&project, "web") }
        };
        let id = engine.converge(&spec("first", UploadChange::Keep)).await.map_err(shown)?;
        let second = spec("second", UploadChange::Reload);
        let (docker, _wire) = cut(home.path(), point)?;
        drop(run_program(point, docker.converge(&second)).await?);
        assert_eq!(engine.converge(&second).await.map_err(shown)?, id, "the container stays");
        assert_eq!(engine.output(&id, shell("cat /etc/key /tmp/loaded")).await?, b"secondsecond", "after {point}");
        assert_matches!(planned(&engine, &second).await?, Change::Keep { files: None, run: None, .. });
        Ok(())
    };
    at_each_write(Fault::CrashAfter, trial).await
}

#[tokio::test]
async fn an_uploaded_file_gets_the_owner_its_image_knows() -> Outcome<()> {
    const KNOWN: &str = r#"
        nobody=$(id -u nobody)
        echo "own $(id -u):$(id -g)"
        echo "named $nobody:$(id -g nobody)"
        echo "grouped $nobody:$(id -g daemon)"
        echo "numbered 4000:0"
        echo "linked $nobody:$(id -g nobody)""#;
    let named = |user: &str, group: Option<&str>| FileOwner::Named { user: user.to_owned(), group: group.map(str::to_owned) };
    let upload = |path: &str, owner| Upload { path: path.to_owned(), owner, bytes: b"key".to_vec().into(), .. };
    let (engine, project) = (engine()?, project("files")?);
    let uploads = vec![
        upload("/tmp/own", FileOwner::Container),
        upload("/tmp/named", named("nobody", None)),
        upload("/tmp/grouped", named("nobody", Some("daemon"))),
        upload("/tmp/numbered", named("4000", None)),
    ];
    let id = engine.converge(&ContainerSpec { uploads, ..echoing(&project, "web") }).await.map_err(shown)?;
    docker(&["exec", "--user", "0", &id, "sh", "-c", "cd /etc && mv passwd accounts && ln -s accounts passwd"], "")?;
    engine.upload(&id, &[upload("/tmp/linked", named("nobody", None))]).await?;
    let owners = engine.output(&id, shell("cd /tmp && stat -c '%n %u:%g' own named grouped numbered linked")).await?;
    assert_eq!(String::from_utf8(owners)?, String::from_utf8(engine.output(&id, shell(KNOWN)).await?)?);
    Ok(())
}

#[tokio::test]
async fn a_restart_starts_its_container_again_at_whatever_write_its_fence_closes() -> Outcome<()> {
    let (engine, project, id) = start_web().await?;
    let path = "/etc/account";
    for (admitted, written) in [None, None, Some(b"second".as_slice())].into_iter().enumerate() {
        let asked = AtomicUsize::new(0);
        let fenced = engine.clone().fenced(move || Box::pin(ready((asked.fetch_add(1, Ordering::Relaxed) < admitted).then_some(()).ok_or_else(|| io::Error::other("the claim ended")))));
        let restarted = fenced.restart_with(&id, vec![Upload { path: path.to_owned(), bytes: b"second".to_vec().into(), .. }]).await;
        assert!(engine.container(&id).await?.as_ref().is_some_and(Container::is_running), "the container stays down after {admitted} writes: {restarted:?}");
        assert_eq!(engine.read_file(&project.namespace, &id, path, Limits { .. }).await?.as_deref(), written, "{path} after {admitted} writes");
        assert_eq!(matches!(restarted, Err(DockerError::Fenced(_))), written.is_none(), "{admitted} writes were admitted: {restarted:?}");
    }
    Ok(())
}

#[tokio::test]
async fn a_container_is_gone_at_whatever_write_of_its_creation_the_fence_closes() -> Outcome<()> {
    let (engine, project) = (engine()?, project("fenced")?);
    let spec = echoing(&project, "web");
    for admitted in 0.. {
        let asked = AtomicUsize::new(0);
        let fenced = engine.clone().fenced(move || Box::pin(ready((asked.fetch_add(1, Ordering::Relaxed) < admitted).then_some(()).ok_or_else(|| io::Error::other("the claim ended")))));
        let created = fenced.create(&spec).await;
        if created.is_ok() {
            assert!(admitted > 1, "nobody asked the fence again once Docker had created the container");
            break;
        }
        assert_matches!(created, Err(DockerError::Fenced(_)), "after {admitted} writes");
        assert_eq!(engine.container(&spec.name).await?, None, "what {admitted} writes left behind");
    }
    Ok(())
}

#[tokio::test]
async fn a_concurrent_read_returns_one_complete_file_version() -> Outcome<()> {
    let (engine, project, id) = start_web().await?;
    engine.output(&id, shell("printf aa >/tmp/held")).await?;
    let replacing = engine.output(&id, shell("cd /tmp; while :; do printf bbbbb >next; mv -f next held; printf aa >next; mv -f next held; done"));
    let reading = async {
        let reads = stream::iter(0..60).map(async |_| engine.read_file(&project.namespace, &id, "/tmp/held", Limits { .. }).await);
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
async fn an_exclusive_upload_conflicting_with_an_image_file_leaves_no_container() -> Outcome<()> {
    let (engine, project) = (engine()?, project("files")?);
    let taken = Upload { path: "/etc/passwd".to_owned(), bytes: b"root".to_vec().into(), exclusive: true, .. };
    let refused = refusal(engine.converge(&ContainerSpec { uploads: vec![taken], ..echoing(&project, "web") }).await)?;
    assert_matches!(refused, DockerError::Occupied { path, .. } if path == "/etc/passwd");
    assert_eq!(engine.project_containers(&project).await?, []);
    Ok(())
}

// --- [COMMANDS]

#[tokio::test]
async fn a_captured_command_keeps_its_status_and_both_streams_up_to_their_limit() -> Outcome<()> {
    let (engine, _, id) = start_web().await?;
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
