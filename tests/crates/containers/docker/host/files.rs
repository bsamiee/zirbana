use core::sync::atomic::{AtomicUsize, Ordering};
use core::{assert_matches, future::ready};
use std::sync::Arc;

use itertools::Itertools;
use nonempty_collections::nev;
use rstest::rstest;
use serde_json::{Value, json, value};
use tar::Builder;
use tempfile::TempDir;
use tokio::{io::sink, time::timeout};
use uuid::Uuid;
use zirbana_docker::projects::plan::Change;
use zirbana_docker::{
    ContainerSpec, Docker, DockerError, Project,
    containers::exec::{Exit, Limits},
    containers::files::{Contents, FileOwner, FileUpdate, Upload, UploadChange},
    containers::temporary::IMAGES,
    containers::{Revision, is_running},
};
use zirbana_docker_tests::{docker, image};
use zirbana_faults::{Fault, Line};
use zirbana_registry::{Credential, PinnedImage, sha256};
use zirbana_service_manager::supervision::Reload;
use zirbana_terminal::process::{CommandOutput, ExitStatus};

use super::{BOUND, ENDING, Outcome, PORT, at_each_write, cut, echoing, engine, planned, printing, project, refusal, shell, shown, until_killed, with_settings};

// --- [FIXTURES] ------------------------------------------------------------------------

async fn start_web() -> Outcome<(Docker, Project, String)> {
    let (engine, project) = (engine()?, project("files")?);
    let id = engine.converge(&echoing(&project, "web")).await.map_err(shown)?;
    Ok((engine, project, id))
}

// --- [TESTS] ---------------------------------------------------------------------------

// --- [FILES]

#[rstest]
#[case::with_programs(IMAGES.curl.clone(), "/tmp", json!([]))]
#[case::without_programs(image("static_web_server")?.parse()?, "/public", json!([]))]
#[case::without_capabilities(IMAGES.curl.clone(), "/tmp", json!(["ALL"]))]
#[tokio::test]
async fn a_file_update_leaves_whole_files_and_nothing_beside_them(#[case] image: PinnedImage, #[case] folder: &str, #[case] dropped: Value, #[values(true, false)] runs: bool) -> Outcome<()> {
    let (engine, project) = (engine()?, project("files")?);
    let mut spec = with_settings(echoing(&project, "web"), json!({ "HostConfig": { "CapDrop": dropped } }))?;
    spec.body.entrypoint = spec.body.entrypoint.filter(|_| image == spec.image);
    spec.image = image;
    let id = engine.converge(&spec).await.map_err(shown)?;
    if !runs {
        engine.stop(&id).await?;
    }
    let [settings, key] = ["settings.toml", "key.pem"].map(|name| format!("{folder}/{name}"));
    let update = async |uploads: Vec<Upload>, removed: &[&String]| {
        engine.update_files(&project.namespace, &id, &FileUpdate { uploads, removed: removed.iter().map(|path| (*path).clone()).collect() }).await?;
        engine.download_archive(&id, folder, &mut sink()).await
    };
    let file = |path: &String, mode, content: &[u8]| Upload { path: path.clone(), mode, bytes: content.to_vec().into(), .. };
    let second = b"second \0 generation";
    let first = update(vec![file(&settings, 0o600, b"first"), file(&key, 0o600, b"key")], &[]).await?;
    assert_eq!(first, update(vec![file(&key, 0o600, b"next"), file(&settings, 0o640, second)], &[]).await?, "an update leaves another file in {folder}");
    let mode = engine.file_status(&id, &settings).await?.map(|held| held.file_mode & 0o777);
    assert_eq!((mode, engine.read_file(&project.namespace, &id, &settings, Limits { .. }).await?.as_deref()), (Some(0o640), Some(second.as_slice())));
    if runs {
        let refused = update(vec![file(&settings, 0o600, b"lost")], &[&key, &folder.to_owned()]).await;
        assert_matches!(refused, Err(DockerError::Exited { .. }), "a folder is no file to remove");
        let left = [&key, &settings].map(async |path| engine.read_file(&project.namespace, &id, path, Limits { .. }).await);
        let [former_key, former_settings] = left;
        assert_eq!((former_key.await?.as_deref(), former_settings.await?.as_deref()), (Some(b"next".as_slice()), Some(second.as_slice())), "a refused update changes nothing");
        let (flat, nested) = (format!("{folder}/locales"), format!("{folder}/locales/de/orders"));
        update(vec![file(&nested, 0o600, b"nested")], &[]).await?;
        update(Vec::new(), &[&nested]).await?;
        update(vec![file(&flat, 0o600, b"flat")], &[]).await?;
        assert_eq!(engine.read_file(&project.namespace, &id, &flat, Limits { .. }).await?.as_deref(), Some(b"flat".as_slice()), "a file in place of a folder whose last file is gone");
    }
    let removed = update(Vec::new(), &[&key]).await;
    assert_eq!((removed.is_ok(), engine.file_status(&id, &key).await?.is_none()), (runs, runs), "{removed:?}");
    assert_matches!(engine.read_file(&project.namespace, &id, folder, Limits { .. }).await, Err(DockerError::NotRegularFile { .. }));
    assert_matches!(engine.read_file(&project.namespace, &id, &settings, Limits { bytes: 4, .. }).await, Err(DockerError::OutputLimit { limit: 4, .. }));
    assert_eq!(engine.read_file(&project.namespace, &id, &format!("{folder}/absent"), Limits { .. }).await?, None);
    Ok(())
}

#[tokio::test]
async fn an_edit_interrupted_at_any_write_ends_in_the_whole_revision() -> Outcome<()> {
    let digest = |text: &str| sha256(text.as_bytes());
    let trial = async |line: &Arc<Line>| {
        let (engine, project, home) = (engine()?, project("revision")?, TempDir::new_in("/tmp")?);
        let spec = |text: &str, update| {
            let (source, archive) = (home.path().join(text), home.path().join(format!("{text}.tar")));
            fs_err::create_dir(&source)?;
            fs_err::write(source.join("main"), text)?;
            fs_err::write(source.join(format!("only-{text}")), "")?;
            let mut packing = Builder::new(fs_err::File::create(&archive)?);
            packing.append_dir_all("app", &source)?;
            packing.finish()?;
            Outcome::Ok(ContainerSpec { revision: Some(Revision { digest: digest(text), archive, update }), ..echoing(&project, "web") })
        };
        let held = async |id: &str| {
            let files = engine.output(id, shell("cat /app/main; echo; ls /app; test -w /app/main && echo writable")).await?;
            let current = engine.observe_project(&project, BOUND).await.map_err(shown)?.contents;
            Outcome::Ok((String::from_utf8(files)?, current.get(id).and_then(Contents::revision).cloned()))
        };
        let whole = |text: &str| (format!("{text}\nmain\nonly-{text}\nwritable\n"), Some(digest(text)));

        let id = engine.converge(&spec("first", None)?).await.map_err(shown)?;
        assert_eq!(held(&id).await?, whole("first"));
        let uploads = [("/app/main", "second"), ("/app/only-second", "")].map(|(path, text)| Upload { path: path.to_owned(), bytes: text.as_bytes().to_vec().into(), .. });
        let second = spec("second", Some((digest("first"), FileUpdate { uploads: uploads.into(), removed: ["/app/only-first".to_owned()].into() })))?;
        let (docker, _wire) = cut(home.path(), line)?;
        let edited = until_killed(line, docker.converge(&second)).await?;
        assert!(line.intercepted() || matches!(&edited, Some(Ok(container)) if *container == id), "the container stays for an edit of what it holds: {edited:?}");
        let current = engine.converge(&second).await.map_err(shown)?;
        assert_eq!(held(&current).await?, whole("second"), "the next run after {line}");
        assert_matches!(planned(&engine, &second).await?, Change::Keep { files: None, run: None, .. });
        Ok(())
    };
    at_each_write(Fault::KilledAfter, trial).await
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
        image: PinnedImage { credential: Some(Credential::Password("ann".to_owned(), "open sesame".into())), ..IMAGES.curl.clone() },
        uploads: vec![Upload { path: "/etc/key".to_owned(), bytes: key.clone().into_bytes().into(), .. }],
        revision: Some(Revision { digest: sha256(program), archive, update: None }),
        ..with_settings(echoing(&project, "web"), body)?
    };
    let restored = ContainerSpec::deserialize(ContainerSpec::serialize(&declared, value::Serializer)?)?;
    assert_eq!(restored, declared);

    let invocation = restored.invocation(project.container_name("run"), []);
    let id = engine.create(&invocation).await?;
    engine.populate(&invocation, &id).await?;
    engine.launch(&id).await?;
    let exit = timeout(ENDING, engine.wait_exit(&id, None)).await??;
    assert_eq!((exit, engine.tail_logs(&id, 1, Limits { .. }).await?), (Exit { status: 0, cause: None }, format!("{key}{token}")), "run {id}");
    Ok(())
}

#[tokio::test]
async fn a_reload_interrupted_at_any_write_ends_with_the_new_file_in_the_same_container() -> Outcome<()> {
    const LOAD: &str = r#"cp /etc/key /tmp/loaded; test "$(cat /tmp/loaded)" != broken"#;
    let trial = async |line: &Arc<Line>| {
        let (engine, project, home) = (engine()?, project("reload")?, TempDir::new_in("/tmp")?);
        let spec = |text: &str| {
            let upload = Upload { path: "/etc/key".to_owned(), bytes: text.as_bytes().to_vec().into(), on_change: UploadChange::Reload, .. };
            ContainerSpec { uploads: vec![upload], reload: Reload::Command(nev!["sh".to_owned(), "-c".to_owned(), LOAD.to_owned()]), ..echoing(&project, "web") }
        };
        let loaded = async |id: &str| Outcome::Ok(String::from_utf8(engine.output(id, shell("cat /etc/key; echo; cat /tmp/loaded")).await?)?);

        let id = engine.converge(&spec("first")).await.map_err(shown)?;
        let (docker, _wire) = cut(home.path(), line)?;
        drop(until_killed(line, docker.converge(&spec("second"))).await?);
        assert_eq!(engine.converge(&spec("second")).await.map_err(shown)?, id, "the container stays");
        assert_eq!(loaded(&id).await?, "second\nsecond", "after {line}");
        assert_matches!(planned(&engine, &spec("second")).await?, Change::Keep { files: None, run: None, .. });

        assert_matches!(refusal(engine.converge(&spec("broken")).await)?, DockerError::Exited { .. });
        assert_eq!(loaded(&id).await?, "second\nsecond", "a failed reload puts the former file back");
        assert_matches!(planned(&engine, &spec("second")).await?, Change::Keep { files: None, run: None, .. });
        Ok(())
    };
    at_each_write(Fault::KilledAfter, trial).await
}

#[rstest]
#[case::of_the_container(FileOwner::Container, "$(id -u):$(id -g)")]
#[case::by_name(FileOwner::Named { user: "nobody".to_owned(), group: None }, "$(id -u nobody):$(id -g nobody)")]
#[case::by_name_and_group(FileOwner::Named { user: "nobody".to_owned(), group: Some("daemon".to_owned()) }, "$(id -u nobody):$(id -g daemon)")]
#[case::by_a_number_without_an_account(FileOwner::Named { user: "4000".to_owned(), group: None }, "4000:0")]
#[tokio::test]
async fn an_uploaded_file_gets_the_owner_its_image_knows(#[case] owner: FileOwner, #[case] expected: &str) -> Outcome<()> {
    let (engine, project) = (engine()?, project("files")?);
    let upload = Upload { path: "/tmp/key.pem".to_owned(), owner, bytes: b"key".to_vec().into(), .. };
    let id = engine.converge(&ContainerSpec { uploads: vec![upload], ..echoing(&project, "web") }).await.map_err(shown)?;
    let owners = String::from_utf8(engine.output(&id, shell(&format!("stat -c %u:%g /tmp/key.pem; echo \"{expected}\""))).await?)?;
    assert!(owners.lines().all_equal(), "{owners}");
    Ok(())
}

#[tokio::test]
async fn an_uploaded_file_gets_a_named_owner_whose_accounts_stand_behind_a_link() -> Outcome<()> {
    let (engine, _, id) = start_web().await?;
    docker(&["exec", "--user", "0", &id, "sh", "-c", "cd /etc && mv passwd accounts && ln -s accounts passwd"], "")?;
    let owner = FileOwner::Named { user: "nobody".to_owned(), group: None };
    engine.upload(&id, &[Upload { path: "/tmp/key.pem".to_owned(), owner, bytes: b"key".to_vec().into(), .. }]).await?;
    let owners = String::from_utf8(engine.output(&id, shell("stat -c %u:%g /tmp/key.pem; echo \"$(id -u nobody):$(id -g nobody)\"")).await?)?;
    assert!(owners.lines().all_equal(), "{owners}");
    Ok(())
}

#[rstest]
#[case::before_it_stops(0, None)]
#[case::before_the_file_is_written(1, None)]
#[case::after_the_file_is_written(2, Some(b"second".as_slice()))]
#[tokio::test]
async fn a_fenced_restart_leaves_the_container_running(#[case] admitted: usize, #[case] written: Option<&[u8]>) -> Outcome<()> {
    let (engine, project, id) = start_web().await?;
    let asked = AtomicUsize::new(0);
    let fenced = engine.clone().fenced(move || Box::pin(ready((asked.fetch_add(1, Ordering::Relaxed) < admitted).then_some(()).ok_or_else(|| "the claim ended".into()))));
    let path = "/etc/account";
    let restarted = fenced.restart_with(&id, vec![Upload { path: path.to_owned(), bytes: b"second".to_vec().into(), .. }]).await;
    let is_refused = matches!(restarted, Err(DockerError::Fenced(_)));
    let runs = engine.container(&id).await?.as_ref().is_some_and(is_running);
    let held = engine.read_file(&project.namespace, &id, path, Limits { .. }).await?;
    assert_eq!((is_refused, runs, held.as_deref()), (written.is_none(), true, written), "{restarted:?}");
    Ok(())
}

#[tokio::test]
async fn a_concurrent_read_returns_one_complete_file_version() -> Outcome<()> {
    let (engine, project, id) = start_web().await?;
    engine.output(&id, shell("printf aa >/tmp/held")).await?;
    let replacing = engine.output(&id, shell("cd /tmp; while :; do printf bbbbb >next; mv -f next held; printf aa >next; mv -f next held; done"));
    let reading = async {
        for _ in 0..60 {
            let held = engine.read_file(&project.namespace, &id, "/tmp/held", Limits { .. }).await?;
            assert_matches!(held.as_deref(), Some(b"aa" | b"bbbbb"));
        }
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

#[rstest]
#[case::reads_all("sha256sum; echo done >&2", 0, "1f7a6345e9b0e88fbda1b3deadf54bb6f18ccbf548a244bf2de33179c243c0ff  -\n", "done\n")]
#[case::reads_none("echo refused >&2; exit 9", 9, "", "refused\n")]
#[tokio::test]
async fn command_capture_preserves_both_streams_and_exit_status_even_with_unread_input(#[case] script: &str, #[case] status: u32, #[case] stdout: &str, #[case] stderr: &str) -> Outcome<()> {
    let (engine, _, id) = start_web().await?;
    let input = (0_u32..1 << 20).flat_map(u32::to_le_bytes).collect::<Vec<_>>();
    let captured = engine.capture(&id, shell(script), Some(&input), Limits { .. }).await?;
    assert_eq!(captured, CommandOutput { status: ExitStatus::Exited(status), stdout: stdout.into(), stderr: stderr.into() });
    Ok(())
}

#[tokio::test]
async fn full_capture_preserves_binary_output_on_each_stream_at_the_limit() -> Outcome<()> {
    let (engine, _, id) = start_web().await?;
    let input = (0_u32..1 << 19).flat_map(u32::to_le_bytes).collect::<Vec<_>>();
    let limits = Limits { bytes: input.len(), complete_stderr: true, .. };
    let captured = engine.capture(&id, shell("cat >/tmp/record && cat /tmp/record && cat /tmp/record >&2"), Some(&input), limits).await?;
    assert_eq!((captured.stdout.as_slice(), captured.stderr.as_slice()), (input.as_slice(), input.as_slice()));
    Ok(())
}

#[rstest]
#[tokio::test]
async fn output_past_its_limit_ends_a_command_that_still_reads(#[values("cat", "cat >&2")] script: &str) -> Outcome<()> {
    let (engine, _, id) = start_web().await?;
    let captured = timeout(ENDING, engine.capture(&id, shell(script), Some(&vec![0; 4 << 20]), Limits { bytes: 4, complete_stderr: true, .. })).await?;
    assert_matches!(captured, Err(DockerError::OutputLimit { limit: 4, .. }));
    Ok(())
}

// --- [CONNECTIONS]

#[tokio::test]
async fn tcp_peers_report_both_ends_of_a_loopback_connection() -> Outcome<()> {
    let (engine, _, id) = start_web().await?;
    assert_eq!(engine.tcp_peers(&id).await?, [].into(), "nobody is connected");
    let _client = printing(&engine, &id, &format!("(echo; sleep 600) | nc 127.0.0.1 {PORT}")).await?;
    let peers = engine.tcp_peers(&id).await?;
    assert!(peers.len() == 2 && peers.iter().all(|peer| peer.ip().is_loopback()) && peers.iter().any(|peer| peer.port() == PORT.get()), "{peers:?}");
    Ok(())
}
