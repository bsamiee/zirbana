use core::error::Error;
use core::time::Duration;
use std::fs::File;
use std::io::{Read, Write};
use std::os::fd::{AsFd, OwnedFd};
use std::os::unix::net::UnixStream;

use futures::FutureExt;
use rstest::rstest;
use rustix::fs::{CWD, FileType, Mode, OFlags, fcntl_getfl, mknodat, open};
use rustix::io::ioctl_fionbio;
use rustix::termios::{OptionalActions, tcgetattr, tcsetattr};
use tempfile::{NamedTempFile, TempDir};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::time::timeout;
use zirbana_terminal::standard_streams::{Reader, Writer};

use super::pty;

// --- [FIXTURES] ------------------------------------------------------------------------

fn socket() -> Result<[OwnedFd; 2], Box<dyn Error>> { Ok(UnixStream::pair().map(|(near, far)| [near.into(), far.into()])?) }

fn pipe() -> Result<[OwnedFd; 2], Box<dyn Error>> { Ok(std::io::pipe().map(|(near, far)| [near.into(), far.into()])?) }

fn named_pipe() -> Result<[OwnedFd; 2], Box<dyn Error>> {
    let folder = TempDir::new()?;
    let path = folder.path().join("pipe");
    mknodat(CWD, &path, FileType::Fifo, Mode::RUSR | Mode::WUSR, 0)?;
    let near = open(&path, OFlags::RDONLY | OFlags::NONBLOCK, Mode::empty())?;
    Ok([near, open(&path, OFlags::WRONLY, Mode::empty())?])
}

fn terminal() -> Result<[OwnedFd; 2], Box<dyn Error>> { Ok(pty::open().map(<[_; 2]>::from)?) }

fn controller() -> Result<[OwnedFd; 2], Box<dyn Error>> {
    let [controller, peer] = terminal()?;
    let mut settings = tcgetattr(&peer)?;
    settings.make_raw();
    tcsetattr(&peer, OptionalActions::Now, &settings)?;
    ioctl_fionbio(&controller, false)?;
    Ok([peer, controller])
}

// --- [TESTS] ---------------------------------------------------------------------------

#[rstest]
#[case::socket(socket)]
#[case::pipe(pipe)]
#[case::terminal(terminal)]
#[case::controller(controller)]
#[tokio::test]
async fn a_descriptor_keeps_blocking_its_other_holders_while_a_stream_writes_to_it(#[case] ends: fn() -> Result<[OwnedFd; 2], Box<dyn Error>>) -> Result<(), Box<dyn Error>> {
    let [near, shared] = ends()?;
    let mut stream = Writer::from_fd(shared.as_fd())?;
    stream.write_all(b"written").await?;
    let is_blocking = !fcntl_getfl(&shared)?.contains(OFlags::NONBLOCK);
    let mut written = [0; 7];
    File::from(near).read_exact(&mut written)?;
    assert_eq!((is_blocking, &written), (true, b"written"));
    Ok(())
}

#[test]
fn what_was_written_to_a_file_stands_there_when_the_process_ends_unflushed() -> Result<(), Box<dyn Error>> {
    let file = NamedTempFile::new()?;
    let mut stream = Writer::from_fd(file.as_file().as_fd())?;
    let written = stream.write(b"last frame").now_or_never().ok_or("a write to a file waits for nobody")??;
    assert_eq!((written, fs_err::read(file.path())?.as_slice()), (10, b"last frame".as_slice()));
    Ok(())
}

#[rstest]
#[case::socket(socket)]
#[case::pipe(pipe)]
#[case::named_pipe(named_pipe)]
#[tokio::test]
async fn a_reader_gets_the_last_words_of_a_writer_who_left_and_then_the_end(
    #[case] ends: fn() -> Result<[OwnedFd; 2], Box<dyn Error>>,
    #[values("", "last words")] words: &str,
) -> Result<(), Box<dyn Error>> {
    let [near, far] = ends()?;
    File::from(far).write_all(words.as_bytes())?;
    let mut heard = Vec::new();
    timeout(Duration::from_secs(5), Reader::from_fd(near.as_fd())?.read_to_end(&mut heard)).await??;
    assert_eq!(heard, words.as_bytes());
    Ok(())
}
