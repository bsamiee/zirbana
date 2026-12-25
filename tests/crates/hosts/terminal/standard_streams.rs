use core::error::Error;
use std::fs::File;
use std::io::Read;
use std::os::fd::{AsFd, OwnedFd};
use std::os::unix::net::UnixStream;

use futures::FutureExt;
use rstest::rstest;
use rustix::fs::{OFlags, fcntl_getfl};
use rustix::io::ioctl_fionbio;
use tokio::io::AsyncWriteExt;
use zirbana_terminal::pty::Pty;
use zirbana_terminal::standard_streams::Writer;

// --- [FIXTURES] ------------------------------------------------------------------------

fn socket() -> Result<[OwnedFd; 2], Box<dyn Error>> { Ok(UnixStream::pair().map(|(near, far)| [near.into(), far.into()])?) }

fn pipe() -> Result<[OwnedFd; 2], Box<dyn Error>> { Ok(std::io::pipe().map(|(near, far)| [near.into(), far.into()])?) }

fn terminal() -> Result<[OwnedFd; 2], Box<dyn Error>> { Ok(Pty::open(None).map(|(pty, peer)| pty.as_fd().try_clone_to_owned().map(|near| [near, peer]))??) }

fn controller() -> Result<[OwnedFd; 2], Box<dyn Error>> {
    let [controller, peer] = terminal()?;
    ioctl_fionbio(&controller, false)?;
    Ok([peer, controller])
}

// --- [TESTS] ---------------------------------------------------------------------------

#[rstest]
#[case::socket(socket, cfg!(target_os = "macos"))]
#[case::pipe(pipe, cfg!(target_os = "macos"))]
#[case::terminal(terminal, false)]
#[case::controller(controller, true)]
#[tokio::test]
async fn a_descriptor_blocks_its_other_holders_again_once_the_last_stream_over_it_is_gone(
    #[case] ends: fn() -> Result<[OwnedFd; 2], Box<dyn Error>>,
    #[case] changes: bool,
) -> Result<(), Box<dyn Error>> {
    let [near, shared] = ends()?;
    let is_blocking = || fcntl_getfl(&shared).map(|flags| !flags.contains(OFlags::NONBLOCK));
    let [mut first, mut last] = [Writer::from_fd(shared.as_fd())?, Writer::from_fd(shared.as_fd())?];
    first.write_all(b"first ").await?;
    drop(first);
    let meanwhile = is_blocking()?;
    last.write_all(b"last").await?;
    drop(last);
    let mut written = [0; 10];
    File::from(near).read_exact(&mut written)?;
    assert_eq!((meanwhile, is_blocking()?, &written), (!changes, true, b"first last"));
    Ok(())
}

#[test]
fn what_was_written_to_a_file_stands_there_when_the_process_ends_unflushed() -> Result<(), Box<dyn Error>> {
    let file = tempfile::NamedTempFile::new()?;
    let mut stream = Writer::from_fd(file.as_file().as_fd())?;
    let written = stream.write(b"last frame").now_or_never().ok_or("a write to a file waits for nobody")??;
    assert_eq!((written, fs_err::read(file.path())?.as_slice()), (10, b"last frame".as_slice()));
    Ok(())
}
