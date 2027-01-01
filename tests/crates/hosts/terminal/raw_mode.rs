use core::error::Error;
use core::future::pending;
use core::ops::ControlFlow;
use core::time::Duration;
use std::io;
use std::os::fd::{AsFd, OwnedFd};

use futures::{FutureExt, stream};
use rstest::rstest;
use rustix::io::{Errno, read};
use rustix::termios::{InputModes, LocalModes, OutputModes, tcgetattr};
use tokio::io::duplex;
use tokio::time::timeout;
use zirbana_terminal::TerminalError;
use zirbana_terminal::console::{Console, OutputStream};
use zirbana_terminal::raw_mode::Terminal;

use crate::{open_terminal, resize};

// --- [OPERATIONS] ----------------------------------------------------------------------

fn modes(peer: &OwnedFd) -> rustix::io::Result<(InputModes, OutputModes, LocalModes)> {
    tcgetattr(peer).map(|held| (held.input_modes, held.output_modes, held.local_modes.difference(LocalModes::PENDIN)))
}

// --- [FIXTURES] ------------------------------------------------------------------------

fn opened(peer: &OwnedFd) -> Result<Terminal, Box<dyn Error>> { Ok(Terminal::open(peer.as_fd(), peer.as_fd())?.ok_or("the peer is a terminal")?) }

// --- [TESTS] ---------------------------------------------------------------------------

#[rstest]
#[case::returned(async || Ok(()), false)]
#[case::failed(async || Err(TerminalError { operation: "read the transport", source: io::ErrorKind::Other.into() }), true)]
#[case::dropped(async || pending().await, true)]
#[tokio::test]
async fn a_console_gives_the_terminal_back_however_it_ends(#[case] transport: impl AsyncFn() -> Result<(), TerminalError>, #[case] is_broken: bool) -> Result<(), Box<dyn Error>> {
    let (controller, peer) = open_terminal()?;
    let before = modes(&peer)?;
    let (input, _typing) = duplex(64);
    let console = Console { terminal: Some(opened(&peer)?), ..Console::new(Vec::new(), Vec::new()).with_input(input) };
    let mut during = None;
    let receive = async |_: &mut _| {
        during = modes(&peer).ok();
        transport().await
    };
    let ended = console.interact(Vec::new(), receive, async |_| ()).now_or_never();
    let mut shown = [0; 256];
    let length = read(&controller, &mut shown).or_else(|error| (error == Errno::AGAIN).then_some(0).ok_or(error))?;
    let is_left = String::from_utf8_lossy(&shown).contains("\x1b[?1049l");
    assert_eq!((during.is_some_and(|raw| raw != before), modes(&peer)?, is_left), (true, before, is_broken), "{ended:?}, {length} bytes shown");
    Ok(())
}

#[tokio::test]
async fn a_console_passes_over_an_output_it_lacks_and_stops_once_a_reader_left() -> Result<(), TerminalError> {
    let frames = || stream::iter([(OutputStream::Stdout, "out"), (OutputStream::Stderr, "problem")].map(Ok::<_, TerminalError>));
    let (mut shown, (_, abandoned)) = (Vec::new(), duplex(64));
    let whole = Console { stdout: None, ..Console::new(Vec::new(), &mut shown) }.relay(frames()).await?;
    let cut = Console::new(abandoned, &mut shown).relay(frames()).await?;
    assert_eq!((whole, cut, shown.as_slice()), (ControlFlow::Continue(()), ControlFlow::Break(()), b"problem".as_slice()));
    Ok(())
}

#[tokio::test]
async fn a_terminal_stays_raw_until_its_last_holder_leaves() -> Result<(), Box<dyn Error>> {
    let (_controller, peer) = open_terminal()?;
    let before = modes(&peer)?;
    let (first, second) = (opened(&peer)?.raw()?, opened(&peer)?.raw()?);
    let raw = modes(&peer)?;
    first.restore()?;
    assert_eq!(modes(&peer)?, raw, "the first of two holders left");
    second.restore()?;
    assert_eq!(modes(&peer)?, before);
    Ok(())
}

#[tokio::test]
async fn a_size_that_changed_while_nobody_waited_is_reported_once() -> Result<(), Box<dyn Error>> {
    let (controller, peer) = open_terminal()?;
    let terminal = opened(&peer)?;
    let mut guard = terminal.raw()?;
    for rows in 24..27 {
        resize(&controller, rows, 80)?;
        assert_eq!(timeout(Duration::from_secs(5), guard.resized()).await??.ws_row, rows);
        assert!(guard.resized().now_or_never().is_none(), "{rows} rows are reported again");
    }
    Ok(())
}
