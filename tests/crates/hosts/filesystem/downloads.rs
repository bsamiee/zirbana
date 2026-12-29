use core::{assert_matches, slice};
use std::io::{self, ErrorKind};
use std::{path::Path, thread};

use flate2::{Compression, write::GzEncoder};
use rstest::rstest;
use sha2::{Digest, Sha256};
use tempfile::TempDir;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::task::spawn_blocking;
use tokio::time::{Duration, sleep};
use tokio::{net::TcpListener, runtime::Builder};
use zirbana_faults::abandoned;
use zirbana_filesystem::replacement::{Content, Placement, place};
use zirbana_filesystem::{Artifact, Download, DownloadError};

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

async fn install(folder: &Path, program: &str, body: &[u8], responses: &[Vec<u8>]) -> Result<(), DownloadError> {
    let listener = TcpListener::bind(("127.0.0.1", 0)).await?;
    let url = format!("http://{}/release", listener.local_addr()?);
    let root = folder.join("tool");
    let artifact = if program == "tool" { Artifact::Executable(root) } else { Artifact::Archive { root, executable: "bin/tool".into() } };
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
        installed = download.install(artifact) => installed,
        () = sleep(Duration::from_hours(1)) => Err(io::Error::from(ErrorKind::TimedOut).into()),
    }
}

// --- [TESTS] ---------------------------------------------------------------------------

#[rstest]
fn installation_preserves_complete_executables_across_failures_and_cancellation(#[values("tool", "tool/bin/tool")] program: &str) -> Result<(), DownloadError> {
    let folder = TempDir::new()?;
    let root = folder.path();
    let release = |text: &str| if program == "tool" { Ok(text.as_bytes().to_vec()) } else { archive(Content::file(text, 0o755)) };
    let [old, new] = [release("old")?, release("new")?];
    let [original, update] = [&old, &new].map(|body| response(200, body));
    let restore = || install(root, program, &old, slice::from_ref(&original));
    let upgrade = || install(root, program, &new, slice::from_ref(&update));
    let runtime = Builder::new_current_thread().enable_all().start_paused(true).max_blocking_threads(1).build()?;
    drop(runtime.spawn(pacing()));
    runtime.block_on(restore())?;
    let before = entries(root)?;
    let installing = async || {
        let refused = async |sent| Ok::<_, io::Error>((install(root, program, &new, &[sent]).await.err(), entries(root)? == before));
        for missing in (1..=update.len()).step_by(5) {
            let truncated = update.iter().take(update.len() - missing).copied().collect();
            assert_matches!(refused(truncated).await?, (Some(DownloadError::Request { .. }), true), "response missing {missing} bytes");
        }
        assert_matches!(refused(response(200, b"other")).await?, (Some(DownloadError::Digest { .. }), true));
        install(root, program, &new, &[response(503, b""), response(200, &new)]).await?;
        for polls in 0.. {
            let (cancelled, completed) = tokio::join!(abandoned(polls, upgrade()), upgrade());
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
            let invalid = archive(damaged)?;
            assert_matches!(install(TempDir::new()?.path(), "tool/bin/tool", &invalid, &[response(200, &invalid)]).await, Err(DownloadError::MissingExecutable { .. }));
        }
        Ok(())
    })
}
