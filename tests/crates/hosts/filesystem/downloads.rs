use core::assert_matches;
use core::error::Error;
use std::io;
use std::os::unix::fs::PermissionsExt;
use std::path::Path;

use hmac_sha256::Hash;
use tempfile::TempDir;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;
use zirbana_filesystem::downloads::Artifact;
use zirbana_filesystem::{Download, DownloadError};

// --- [FIXTURES] ------------------------------------------------------------------------

async fn served<T>(body: &[u8], answers: usize, caller: impl AsyncFnOnce(&str) -> T) -> io::Result<T> {
    let listener = TcpListener::bind("127.0.0.1:0").await?;
    let url = format!("http://{}/release", listener.local_addr()?);
    let serving = async {
        for _ in 0..answers {
            let (mut peer, _) = listener.accept().await?;
            let mut request = [0; 1024];
            let _read = peer.read(&mut request).await?;
            peer.write_all(&[format!("HTTP/1.1 200 OK\r\nConnection: close\r\nContent-Length: {}\r\n\r\n", body.len()).as_bytes(), body].concat()).await?;
        }
        Ok::<_, io::Error>(())
    };
    let (served, result) = tokio::join!(serving, caller(&url));
    served.map(|()| result)
}

fn archive(member: &str, mode: u32) -> io::Result<Vec<u8>> {
    let mut builder = tar::Builder::new(flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::fast()));
    let mut header = tar::Header::new_gnu();
    header.set_size(5);
    header.set_mode(mode);
    builder.append_data(&mut header, member, b"tool\n".as_slice())?;
    builder.into_inner()?.finish()
}

// --- [TESTS] ---------------------------------------------------------------------------

#[tokio::test]
async fn a_program_is_installed_once_and_a_wrong_digest_leaves_it_in_place() -> Result<(), Box<dyn Error>> {
    let folder = TempDir::new()?;
    let program = folder.path().join("bin/tool");
    let client = reqwest::Client::new();
    served(b"tool\n", 2, async |url| {
        let release = Download { url, sha256: Hash::hash(b"tool\n") };
        release.install(&client, Artifact::Executable(&program)).await?;
        release.install(&client, Artifact::Executable(&program)).await?;
        let other = Download { url, sha256: [7; 32] }.install(&client, Artifact::Executable(&program)).await;
        assert_matches!(other, Err(DownloadError::Digest { expected, .. }) if expected == [7; 32]);
        Ok::<_, DownloadError>(())
    })
    .await??;
    assert_eq!((fs_err::read(&program)?.as_slice(), fs_err::metadata(&program)?.permissions().mode() & 0o777), (b"tool\n".as_slice(), 0o755));
    Ok(())
}

#[tokio::test]
async fn an_archive_is_placed_only_with_the_program_it_promises() -> Result<(), Box<dyn Error>> {
    let folder = TempDir::new()?;
    let client = reqwest::Client::new();
    let installed = async |member, mode| {
        let body = archive(member, mode)?;
        let root = folder.path().join("release");
        let artifact = Artifact::Archive { root: &root, executable: Path::new("bin/tool") };
        served(&body, 1, async |url| Download { url, sha256: Hash::hash(&body) }.install(&client, artifact).await).await
    };
    assert_matches!(installed("bin/tool", 0o644).await?, Err(DownloadError::MissingExecutable { .. }));
    assert!(!fs_err::exists(folder.path().join("release/bin"))?);
    installed("bin/tool", 0o755).await??;
    assert_eq!(fs_err::read(folder.path().join("release/bin/tool"))?, b"tool\n");
    Ok(())
}
