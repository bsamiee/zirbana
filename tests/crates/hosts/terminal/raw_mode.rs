use core::error::Error;
use core::future::pending;
use core::panic::AssertUnwindSafe;
use core::time::Duration;
use std::io;
use std::os::fd::{AsFd, OwnedFd};
use std::panic::resume_unwind;

use futures::FutureExt;
use rstest::rstest;
use rustix::io::{Errno, read};
use rustix::termios::{InputModes, LocalModes, OptionalActions, OutputModes, Winsize, tcgetattr, tcsetattr};
use tokio::io::duplex;
use tokio::time::timeout;
use zirbana_terminal::console::Console;
use zirbana_terminal::pty::Pty;
use zirbana_terminal::raw_mode::Terminal;

// --- [FIXTURES] ------------------------------------------------------------------------

fn operator() -> Result<(Pty, OwnedFd), Box<dyn Error>> {
    let (pty, peer) = Pty::open(None)?;
    let mut settings = tcgetattr(&peer)?;
    settings.local_modes |= LocalModes::ICANON | LocalModes::ECHO | LocalModes::ISIG;
    settings.output_modes |= OutputModes::OPOST;
    tcsetattr(&peer, OptionalActions::Now, &settings)?;
    Ok((pty, peer))
}

fn opened(peer: &OwnedFd) -> Result<Terminal, Box<dyn Error>> { Ok(Terminal::open(peer.as_fd(), peer.as_fd())?.ok_or("the peer is a terminal")?) }

fn modes(peer: &OwnedFd) -> rustix::io::Result<(InputModes, OutputModes, LocalModes)> { tcgetattr(peer).map(|held| (held.input_modes, held.output_modes, held.local_modes)) }

const fn sized(rows: u16) -> Winsize { Winsize { ws_row: rows, ws_col: 80, ws_xpixel: 0, ws_ypixel: 0 } }

// --- [TESTS] ---------------------------------------------------------------------------

#[rstest]
#[case::returned(async || Ok(()), false)]
#[case::failed(async || Err(io::ErrorKind::Other.into()), true)]
#[case::dropped(async || pending().await, true)]
#[case::panicked(async || resume_unwind(Box::new("the transport broke an invariant")), true)]
#[tokio::test]
async fn a_console_gives_the_terminal_back_however_it_ends(#[case] transport: impl AsyncFn() -> io::Result<()>, #[case] is_broken: bool) -> Result<(), Box<dyn Error>> {
    let (pty, peer) = operator()?;
    let before = modes(&peer)?;
    let (input, _typing) = duplex(64);
    let console = Console::new(input, Vec::new(), Vec::new(), Some(opened(&peer)?));
    let mut during = None;
    let receive = async |_: &mut _| {
        during = modes(&peer).ok();
        transport().await
    };
    let ended = AssertUnwindSafe(console.interact(Vec::new(), receive, async |_| Ok(()), |failure| failure.source)).catch_unwind().now_or_never();
    let mut shown = [0; 256];
    let length = read(&pty, &mut shown).or_else(|error| (error == Errno::AGAIN).then_some(0).ok_or(error))?;
    let is_left = String::from_utf8_lossy(&shown).contains("\x1b[?1049l");
    assert_eq!((during.is_some_and(|raw| raw != before), modes(&peer)?, is_left), (true, before, is_broken), "{ended:?}, {length} bytes shown");
    Ok(())
}

#[tokio::test]
async fn a_terminal_stays_raw_until_its_last_holder_leaves() -> Result<(), Box<dyn Error>> {
    let (_pty, peer) = operator()?;
    let before = modes(&peer)?;
    let (first, second) = (opened(&peer)?, opened(&peer)?);
    let (first, second) = (first.raw()?, second.raw()?);
    let raw = modes(&peer)?;
    let late = opened(&peer)?;
    first.restore()?;
    assert_eq!(modes(&peer)?, raw, "one of two holders left");
    second.restore()?;
    assert_eq!(modes(&peer)?, before);
    drop(late.raw()?);
    assert_eq!(modes(&peer)?, before, "a terminal opened while it was raw knows its settings from before");
    Ok(())
}

#[tokio::test]
async fn a_size_that_changed_while_nobody_waited_is_reported_once() -> Result<(), Box<dyn Error>> {
    let (pty, peer) = operator()?;
    let terminal = opened(&peer)?;
    let mut guard = terminal.raw()?;
    for rows in 24..27 {
        pty.resize(sized(rows))?;
        assert_eq!(timeout(Duration::from_secs(5), guard.resized()).await??, sized(rows));
        assert!(guard.resized().now_or_never().is_none(), "{rows} rows are reported again");
    }
    Ok(())
}
