use core::{future, iter};
use std::ffi::OsString;

use russh::{ChannelMsg, Pty, Sig};
use rustix::process::Signal;
use rustix::termios::{InputModes, LocalModes, OutputModes, SpecialCodeIndex, Winsize};
use tokio::io::{AsyncRead, AsyncWrite};
use zirbana_terminal::console::Console;
use zirbana_terminal::process::ExitStatus;
use zirbana_terminal::raw_mode::Terminal;

use crate::client::Client;
use crate::commands::{Completion, Privilege, acknowledge, describe};
use crate::errors::{NoExitStatus, SshError};

// --- [OPERATIONS] ----------------------------------------------------------------------

impl Client {
    pub async fn attach<Stdin: AsyncRead, Stdout: AsyncWrite + Unpin, Stderr: AsyncWrite + Unpin>(
        &self,
        launch: Option<(&[OsString], Privilege)>,
        console: Console<Stdin, Stdout, Stderr>,
        terminal_name: &str,
    ) -> Result<ExitStatus, SshError> {
        let line = launch.map(|(command, privilege)| self.command(command, privilege)).transpose()?;
        let label = line.as_deref().map_or_else(|| "login shell".to_owned(), describe);
        let failed = |source| SshError::ShellIo { host: self.host().to_owned(), source };
        let pty = console.terminal().map(|terminal| terminal.size().map(|size| (dimensions(size), modes(terminal)))).transpose().map_err(failed)?;
        let (mut read, mut channel) = self.session().await?;
        let write = channel.write.clone();
        if let Some(([cols, rows, width, height], terminal_modes)) = pty {
            write.request_pty(true, terminal_name, cols, rows, width, height, &terminal_modes).await.map_err(|source| self.failure("request a terminal", source))?;
            acknowledge(&mut read, &mut channel, &label, NoExitStatus::Terminal).await?;
        }
        match line {
            None => write.request_shell(true).await,
            Some(line) => write.exec(true, line).await,
        }
        .map_err(|source| self.failure("request the interactive process", source))?;
        channel.interrupt = true;
        acknowledge(&mut read, &mut channel, &label, NoExitStatus::Refused).await?;
        let completion = console
            .interact(
                write.make_writer(),
                async |output| {
                    let mut completion = Completion::Open;
                    loop {
                        match read.wait().await {
                            Some(ChannelMsg::Data { data }) => output.stdout(&data).await.map_err(failed)?,
                            Some(ChannelMsg::ExtendedData { data, ext: 1 }) => output.stderr(&data).await.map_err(failed)?,
                            Some(ChannelMsg::Close) | None => {
                                channel.closed = true;
                                break Ok(completion);
                            }
                            message => completion = completion.record(message),
                        }
                    }
                },
                async |window| {
                    let [cols, rows, width, height] = dimensions(window);
                    match write.window_change(cols, rows, width, height).await {
                        Ok(()) => Ok(()),
                        Err(russh::Error::SendError | russh::Error::Disconnect) => future::pending().await,
                        Err(source) => Err(self.failure("resize the remote terminal", source)),
                    }
                },
                failed,
            )
            .await?;
        let status = match &completion {
            Completion::Signal(exit) if let Some(termination) = signalled(&exit.signal) => return Ok(termination),
            other => other.result(self, || label.clone(), &[])?,
        };
        u8::try_from(status).map(ExitStatus::Exited).map_err(|_| SshError::Exited { host: self.host().to_owned(), command: label, status, stderr: String::new() })
    }
}

fn dimensions(Winsize { ws_row, ws_col, ws_xpixel, ws_ypixel }: Winsize) -> [u32; 4] { [ws_col, ws_row, ws_xpixel, ws_ypixel].map(u32::from) }

fn modes(terminal: &Terminal) -> Vec<(Pty, u32)> {
    let special = [
        (Pty::VINTR, SpecialCodeIndex::VINTR),
        (Pty::VQUIT, SpecialCodeIndex::VQUIT),
        (Pty::VERASE, SpecialCodeIndex::VERASE),
        (Pty::VKILL, SpecialCodeIndex::VKILL),
        (Pty::VEOF, SpecialCodeIndex::VEOF),
        (Pty::VEOL, SpecialCodeIndex::VEOL),
        (Pty::VEOL2, SpecialCodeIndex::VEOL2),
        (Pty::VSTART, SpecialCodeIndex::VSTART),
        (Pty::VSTOP, SpecialCodeIndex::VSTOP),
        (Pty::VSUSP, SpecialCodeIndex::VSUSP),
        (Pty::VWERASE, SpecialCodeIndex::VWERASE),
        (Pty::VLNEXT, SpecialCodeIndex::VLNEXT),
    ]
    .map(|(code, index)| (code, u32::from(terminal.special_code(index).unwrap_or(u8::MAX))));
    let settings = terminal.settings();
    let input = [(Pty::ICRNL, InputModes::ICRNL), (Pty::IGNCR, InputModes::IGNCR), (Pty::IXON, InputModes::IXON), (Pty::IXOFF, InputModes::IXOFF), (Pty::IUTF8, InputModes::IUTF8)]
        .map(|(code, flag)| (code, u32::from(settings.input_modes.contains(flag))));
    let local = [
        (Pty::ISIG, LocalModes::ISIG),
        (Pty::ICANON, LocalModes::ICANON),
        (Pty::ECHO, LocalModes::ECHO),
        (Pty::ECHOE, LocalModes::ECHOE),
        (Pty::ECHOK, LocalModes::ECHOK),
        (Pty::ECHONL, LocalModes::ECHONL),
        (Pty::ECHOCTL, LocalModes::ECHOCTL),
        (Pty::ECHOKE, LocalModes::ECHOKE),
        (Pty::IEXTEN, LocalModes::IEXTEN),
    ]
    .map(|(code, flag)| (code, u32::from(settings.local_modes.contains(flag))));
    let output = [(Pty::OPOST, OutputModes::OPOST), (Pty::ONLCR, OutputModes::ONLCR)].map(|(code, flag)| (code, u32::from(settings.output_modes.contains(flag))));
    let speed = [(Pty::TTY_OP_ISPEED, settings.input_speed()), (Pty::TTY_OP_OSPEED, settings.output_speed())];
    iter::chain(special, input).chain(local).chain(output).chain(speed).collect()
}

fn signalled(signal: &Sig) -> Option<ExitStatus> {
    let signal = match signal {
        Sig::ABRT => Signal::ABORT,
        Sig::ALRM => Signal::ALARM,
        Sig::FPE => Signal::FPE,
        Sig::HUP => Signal::HUP,
        Sig::ILL => Signal::ILL,
        Sig::INT => Signal::INT,
        Sig::KILL => Signal::KILL,
        Sig::PIPE => Signal::PIPE,
        Sig::QUIT => Signal::QUIT,
        Sig::SEGV => Signal::SEGV,
        Sig::TERM => Signal::TERM,
        Sig::USR1 => Signal::USR1,
        Sig::Custom(name) => match name.as_str() {
            "BUS" => Signal::BUS,
            "IOT" => Signal::ABORT,
            "PROF" => Signal::PROF,
            "SYS" => Signal::SYS,
            "TRAP" => Signal::TRAP,
            "USR2" => Signal::USR2,
            "VTALRM" => Signal::VTALARM,
            "XCPU" => Signal::XCPU,
            "XFSZ" => Signal::XFSZ,
            _ => return None,
        },
    };
    Some(ExitStatus::Signalled(signal.as_raw()))
}
