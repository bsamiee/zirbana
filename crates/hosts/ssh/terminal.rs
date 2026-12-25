use core::iter;
use core::ops::ControlFlow;
use std::borrow::Cow;
use std::ffi::OsString;

use nix::sys::signal::Signal;
use russh::Pty;
use rustix::termios::{InputModes, LocalModes, OutputModes, SpecialCodeIndex, Winsize};
use tokio::io::{AsyncRead, AsyncWrite};
use zirbana_terminal::console::Console;
use zirbana_terminal::process::ExitStatus;
use zirbana_terminal::raw_mode::Terminal;

use crate::client::Client;
use crate::commands::quoted;
use crate::errors::{NoExitStatus, SshError};

// --- [OPERATIONS] ----------------------------------------------------------------------

impl Client {
    pub async fn attach<Stdin: AsyncRead, Stdout: AsyncWrite + Unpin, Stderr: AsyncWrite + Unpin>(
        &self,
        command: Option<&[OsString]>,
        console: Console<Stdin, Stdout, Stderr>,
        terminal_name: &str,
    ) -> Result<ExitStatus, SshError> {
        let line = command.map(quoted).transpose()?;
        let label = line.as_deref().map_or(Cow::Borrowed("login shell"), String::from_utf8_lossy).into_owned();
        let failed = |source| SshError::ShellIo { host: self.host().to_owned(), source };
        let pty = console.terminal().map(|terminal| terminal.size().map(|size| (dimensions(size), modes(terminal)))).transpose().map_err(failed)?;
        let mut session = self.session().await?;
        let write = session.write.clone();
        if let Some(([cols, rows, width, height], terminal_modes)) = pty {
            session.request("request a terminal", NoExitStatus::Terminal, write.request_pty(true, terminal_name, cols, rows, width, height, &terminal_modes)).await?;
        }
        let starting = async {
            match line {
                None => write.request_shell(true).await,
                Some(line) => write.exec(true, line).await,
            }
        };
        session.request("request the interactive process", NoExitStatus::Refused, starting).await?;
        let ended = console.interact(
            write.make_writer(),
            async |output| session.relay(output, ControlFlow::Break(ExitStatus::Signalled(Signal::SIGPIPE as i32))).await.map_err(failed)?.map_err(|reason| session.unended(label, reason, &[])),
            async |window| {
                let [cols, rows, width, height] = dimensions(window);
                drop(write.window_change(cols, rows, width, height).await);
                Ok(())
            },
            failed,
        );
        ended.await
    }
}

fn dimensions(Winsize { ws_row, ws_col, ws_xpixel, ws_ypixel }: Winsize) -> [u32; 4] { [ws_col, ws_row, ws_xpixel, ws_ypixel].map(u32::from) }

fn modes(terminal: &Terminal) -> Vec<(Pty, u32)> {
    macro_rules! modes {
        ($value:expr, $modes:ident: $($name:ident)+) => {
            [$((Pty::$name, $value($modes::$name))),+]
        };
    }
    let settings = terminal.settings();
    let special = |index| u32::from(terminal.special_code(index).unwrap_or(u8::MAX));
    let special = modes!(special, SpecialCodeIndex: VINTR VQUIT VERASE VKILL VEOF VEOL VEOL2 VSTART VSTOP VSUSP VREPRINT VWERASE VLNEXT VDISCARD);
    let input = modes!(|mode| u32::from(settings.input_modes.contains(mode)), InputModes: IGNPAR PARMRK INPCK ISTRIP INLCR IGNCR ICRNL IXON IXANY IXOFF IMAXBEL IUTF8);
    let local = modes!(|mode| u32::from(settings.local_modes.contains(mode)), LocalModes: ISIG ICANON ECHO ECHOE ECHOK ECHONL NOFLSH TOSTOP IEXTEN ECHOCTL ECHOKE);
    let output = modes!(|mode| u32::from(settings.output_modes.contains(mode)), OutputModes: OPOST ONLCR OCRNL ONOCR ONLRET);
    let speed = [(Pty::TTY_OP_ISPEED, settings.input_speed()), (Pty::TTY_OP_OSPEED, settings.output_speed())];
    iter::chain(special, input).chain(local).chain(output).chain(speed).collect()
}
