use core::iter;
use std::{borrow::Cow, ffi::OsString};

use nix::sys::signal::Signal;
use russh::Pty;
use rustix::termios::{InputModes, LocalModes, OutputModes, SpecialCodeIndex, Winsize};
use tokio::io::{AsyncRead, AsyncWrite};
use zirbana_terminal::{console::Console, process::ExitStatus, raw_mode::Terminal};

use crate::client::Client;
use crate::errors::{NoExitStatus, SshError};
use crate::sessions::quote_command;

// --- [OPERATIONS] ----------------------------------------------------------------------

impl Client {
    pub async fn attach<Stdin: AsyncRead, Stdout: AsyncWrite + Unpin, Stderr: AsyncWrite + Unpin>(
        &self,
        command: Option<&[OsString]>,
        console: Console<Stdin, Stdout, Stderr>,
        terminal_name: &str,
    ) -> Result<ExitStatus, SshError> {
        let line = command.map(quote_command).transpose()?;
        let label = line.as_deref().map_or(Cow::Borrowed("login shell"), String::from_utf8_lossy).into_owned();
        let failed = |source| SshError::ShellIo { host: self.host().to_owned(), source };
        let pty = console.terminal().map(|terminal| terminal.size().map(|size| (dimensions(size), terminal_modes(terminal)))).transpose().map_err(failed)?;
        let mut session = self.session().await?;
        if let Some(([cols, rows, width, height], terminal_modes)) = pty {
            session.request("request a terminal", NoExitStatus::Terminal, async |write| write.request_pty(true, terminal_name, cols, rows, width, height, &terminal_modes).await).await?;
        }
        session
            .request("request the interactive process", NoExitStatus::Refused, async |write| match line {
                None => write.request_shell(true).await,
                Some(line) => write.exec(true, line).await,
            })
            .await?;
        let write = session.write.clone();
        let broken_pipe = Some(ExitStatus::Signalled(Signal::SIGPIPE as i32));
        console
            .interact(
                write.make_writer(),
                async |output| session.read_output(output, broken_pipe).await.map_err(failed)?.map_err(|reason| session.missing_status(label, reason, &[])),
                async |window| {
                    let [cols, rows, width, height] = dimensions(window);
                    drop(write.window_change(cols, rows, width, height).await);
                    Ok(())
                },
                failed,
            )
            .await
    }
}

fn dimensions(Winsize { ws_row, ws_col, ws_xpixel, ws_ypixel }: Winsize) -> [u32; 4] { [ws_col, ws_row, ws_xpixel, ws_ypixel].map(u32::from) }

fn terminal_modes(terminal: &Terminal) -> Vec<(Pty, u32)> {
    macro_rules! modes {
        ($value:expr, $modes:ident: $($name:ident)+) => {
            [$((Pty::$name, $value($modes::$name))),+]
        };
    }
    let settings = terminal.settings();
    let special = modes!(
        |index| u32::from(terminal.special_code(index).unwrap_or(u8::MAX)), SpecialCodeIndex: VINTR VQUIT VERASE VKILL VEOF VEOL VEOL2 VSTART VSTOP VSUSP VREPRINT VWERASE VLNEXT VDISCARD
    );
    let input = modes!(|mode| u32::from(settings.input_modes.contains(mode)), InputModes: IGNPAR PARMRK INPCK ISTRIP INLCR IGNCR ICRNL IXON IXANY IXOFF IMAXBEL IUTF8);
    let local = modes!(|mode| u32::from(settings.local_modes.contains(mode)), LocalModes: ISIG ICANON ECHO ECHOE ECHOK ECHONL NOFLSH TOSTOP IEXTEN ECHOCTL ECHOKE);
    let output = modes!(|mode| u32::from(settings.output_modes.contains(mode)), OutputModes: OPOST ONLCR OCRNL ONOCR ONLRET);
    let speed = [(Pty::TTY_OP_ISPEED, settings.input_speed()), (Pty::TTY_OP_OSPEED, settings.output_speed())];
    iter::chain(special, input).chain(local).chain(output).chain(speed).collect()
}
