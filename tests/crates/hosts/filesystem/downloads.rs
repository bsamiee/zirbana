use core::{assert_matches, slice};
use std::io::{self, ErrorKind};
use std::{path::Path, thread};

use flate2::{Compression, write::GzEncoder};
use reqwest::StatusCode;
use rstest::rstest;
use sha2::{Digest, Sha256};
use tempfile::TempDir;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::runtime::{Builder, Runtime};
use tokio::time::{Duration, sleep};
use tokio::{net::TcpListener, task::spawn_blocking};
use zirbana_faults::cancel_after;
use zirbana_filesystem::replacement::{Content, Placement, place};
use zirbana_filesystem::{Artifact, Download, DownloadError, fetch};

use crate::folder_in_memory;
use crate::replacement::{entries, opened};

// --- [FIXTURES] ------------------------------------------------------------------------

fn archive(content: Content) -> io::Result<Vec<u8>> {
    let folder = TempDir::new()?;
    place([Placement { path: folder.path().join("bin/tool"), content }])?;
    let mut builder = tar::Builder::new(GzEncoder::new(Vec::new(), Compression::fast()));
    builder.follow_symlinks(false);
    builder.append_dir_all("", folder.path())?;
    builder.into_inner()?.finish()
}

fn response(status: u16, body: &[u8]) -> Vec<u8> { [format!("HTTP/1.0 {status}\r\ncontent-length: {}\r\n\r\n", body.len()).as_bytes(), body].concat() }

async fn pacing() -> ! {
    loop {
        drop(spawn_blocking(|| thread::sleep(Duration::from_millis(2))).await);
        sleep(Duration::from_secs(1)).await;
    }
}

fn paced_runtime() -> io::Result<Runtime> {
    let runtime = Builder::new_current_thread().enable_all().start_paused(true).max_blocking_threads(1).build()?;
    drop(runtime.spawn(pacing()));
    Ok(runtime)
}

fn artifact(folder: &Path, program: &str) -> Artifact {
    let root = folder.join("tool");
    if program == "tool" { Artifact::Executable(root) } else { Artifact::Archive { root, executable: "bin/tool".into() } }
}

async fn answering<T>(responses: &[Vec<u8>], body: &[u8], work: impl AsyncFnOnce(Download<'_>) -> Result<T, DownloadError>) -> Result<T, DownloadError> {
    let listener = TcpListener::bind(("127.0.0.1", 0)).await?;
    let url = format!("http://{}/release", listener.local_addr()?);
    let download = Download { url: &url, sha256: Sha256::digest(body).into() };
    let serving = async {
        for (turn, bytes) in responses.iter().cycle().enumerate() {
            let (mut peer, _) = listener.accept().await?;
            drop(peer.read(&mut [0; 1024]).await);
            drop(peer.write_all(bytes).await);
            if turn.is_multiple_of(2) {
                drop(tokio::spawn(async move { peer.read_to_end(&mut Vec::new()).await }));
            }
        }
        Err(io::Error::from(ErrorKind::UnexpectedEof).into())
    };
    tokio::select! {
        ended = serving => ended,
        done = work(download) => done,
        () = sleep(Duration::from_hours(1)) => Err(io::Error::from(ErrorKind::TimedOut).into()),
    }
}

async fn install(folder: &Path, program: &str, body: &[u8], responses: &[Vec<u8>]) -> Result<(), DownloadError> {
    answering(responses, body, async |download| download.install(artifact(folder, program)).await).await
}

// --- [TESTS] ---------------------------------------------------------------------------

#[rstest]
fn installation_preserves_complete_executables_across_failures_and_cancellation(#[values("tool", "tool/bin/tool")] program: &str) -> Result<(), DownloadError> {
    let folder = folder_in_memory()?;
    let root = folder.path();
    let release = |text: &str| if program == "tool" { Ok(text.as_bytes().to_vec()) } else { archive(Content::file(text, 0o755)) };
    let [old, new] = [release("old")?, release("new")?];
    let [original, update] = [&old, &new].map(|body| response(200, body));
    let restore = || install(root, program, &old, slice::from_ref(&original));
    let upgrade = || install(root, program, &new, slice::from_ref(&update));
    let runtime = paced_runtime()?;
    runtime.block_on(restore())?;
    let is_installed = |body: &[u8]| runtime.block_on(Download { url: "", sha256: Sha256::digest(body).into() }.is_installed(artifact(root, program)));
    assert_eq!((is_installed(&old)?, is_installed(&new)?), (true, false), "the installed release");
    let before = entries(root)?;
    let installing = async || {
        let refused = async |sent| Ok::<_, io::Error>((install(root, program, &new, &[sent]).await.err(), entries(root)? == before));
        for missing in [update.len(), new.len(), 1] {
            let truncated = update.iter().take(update.len() - missing).copied().collect();
            assert_matches!(refused(truncated).await?, (Some(DownloadError::Request { .. }), true), "response missing {missing} bytes");
        }
        assert_matches!(refused(response(200, b"other")).await?, (Some(DownloadError::Digest { .. }), true));
        install(root, program, &new, &[response(503, b""), response(200, &new)]).await?;
        for polls in 0.. {
            let (cancelled, completed) = tokio::join!(cancel_after(polls, upgrade()), upgrade());
            completed?;
            assert_eq!(opened(&root.join(program))?.1, "new", "installer cancelled after {polls} polls");
            restore().await?;
            assert_eq!(entries(root)?, before, "restoring original after {polls} polls");
            if cancelled.transpose()?.is_some() {
                break;
            }
        }
        Ok::<_, DownloadError>(())
    };
    let reading = || {
        let (mode, text) = opened(&root.join(program))?;
        assert!(mode == 0o755 && ["old", "new"].contains(&text.as_str()), "a reader finds `{text}` with mode {mode:o}");
        Ok(())
    };
    crate::observe(|| runtime.block_on(installing()), reading)?;
    runtime.block_on(async {
        install(root, program, &old, &[response(404, b"already installed")]).await?;
        if program != "tool" {
            fs_err::rename(root.join("tool"), root.join("tool.staged"))?;
            install(root, program, &old, &[response(404, b"already staged")]).await?;
            assert_eq!(entries(root)?, before, "recovering staged release");
        }
        for damaged in [Content::Absent, Content::file("old", 0o644), Content::Link("/bin/sh".into())] {
            place([Placement { path: root.join(program), content: damaged.clone() }])?;
            restore().await?;
            assert_eq!(entries(root)?, before, "after {damaged:?}");
        }
        Ok(())
    })
}

#[rstest]
#[case::absent(Content::Absent)]
#[case::without_the_right_to_run(Content::file("old", 0o644))]
#[case::outside_the_archive(Content::Link("/bin/sh".into()))]
fn an_archive_without_its_executable_installs_nothing(#[case] program: Content) -> Result<(), DownloadError> {
    let (folder, invalid) = (TempDir::new()?, archive(program)?);
    let refused = paced_runtime()?.block_on(install(folder.path(), "tool/bin/tool", &invalid, &[response(200, &invalid)]));
    assert_matches!(refused, Err(DownloadError::MissingExecutable { executable, .. }) if executable == Path::new("bin/tool"));
    assert_eq!(["tool", "tool.staged"].map(|name| fs_err::exists(folder.path().join(name)).ok()), [Some(false); 2]);
    Ok(())
}

#[test]
fn a_refusal_ends_a_download_at_the_first_answer_that_will_not_change() -> Result<(), DownloadError> {
    let responses = [response(503, b""), response(404, &[b'x'; 5_000]), response(200, b"tool")];
    paced_runtime()?.block_on(answering(&responses, b"tool", async |download| {
        let refused = download.read().await;
        assert_matches!(refused, Err(DownloadError::Status { status: StatusCode::NOT_FOUND, body, .. }) if body.len() == 4_096);
        assert_eq!(download.read().await?, b"tool", "the answer after the refusal");
        Ok(())
    }))
}

#[test]
fn a_file_without_a_known_digest_is_read_whole_and_a_silent_server_ends_the_read() -> Result<(), DownloadError> {
    let runtime = paced_runtime()?;
    let read = |responses: &[Vec<u8>]| runtime.block_on(answering(responses, b"", async |download| fetch(download.url).await));
    assert_eq!(read(&[response(503, b""), response(200, b"listed")])?, b"listed");
    assert_matches!(read(&[Vec::new()]), Err(DownloadError::Request { .. }));
    Ok(())
}
