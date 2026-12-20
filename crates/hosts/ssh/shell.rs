use core::{future, iter};
use std::ffi::OsString;
use std::io::{self, ErrorKind};
use std::os::fd::AsFd;
use std::process::ExitCode;

use russh::{ChannelMsg, Pty, Sig};
use rustix::process::Signal;
use rustix::termios::{InputModes, LocalModes, OutputModes, SpecialCodeIndex, Termios, Winsize};
use zirbana_terminal::streams::{reader, write_output, writer};
use zirbana_terminal::terminal::Terminal;

use crate::exec::{Completion, quote, session};
use crate::error::{TerminalOperation, Unended};
use crate::connection::Connection;
use crate::error::SshError;

// --- [OPERATIONS] ----------------------------------------------------------------------

impl Connection {
    pub async fn shell(&self, command: &[OsString]) -> Result<ExitCode, SshError> {
        let line = quote(command)?;
        let describe = || match command {
            [] => "login shell".to_owned(),
            [_, ..] => String::from_utf8_lossy(&line).into_owned(),
        };
        let failed = |operation| move |source| SshError::ShellIo { host: self.host().to_owned(), operation, source };
        let unended = |reason| SshError::Unended { host: self.host().to_owned(), command: describe(), reason, said: String::new() };
        let mut terminal = Terminal::open().map_err(failed(TerminalOperation::Open))?;
        let mut input = reader(io::stdin().as_fd()).map_err(failed(TerminalOperation::Input))?;
        let mut output = Some(writer(io::stdout().as_fd()).map_err(failed(TerminalOperation::Output))?);
        let mut errors = Some(writer(io::stderr().as_fd()).map_err(failed(TerminalOperation::Errors))?);
        let (mut read, write) = session(self).await?;
        if let Some(settings) = &mut terminal {
            let [cols, rows, width, height] = dimensions(settings.size().map_err(failed(TerminalOperation::Size))?);
            let term = std::env::var("TERM").unwrap_or_else(|_| "dumb".to_owned());
            write.request_pty(true, &term, cols, rows, width, height, &modes(settings.settings())).await?;
            loop {
                match read.wait().await {
                    Some(ChannelMsg::Success) => break,
                    Some(ChannelMsg::Failure | ChannelMsg::Close) | None => return Err(unended(Unended::Terminal)),
                    Some(_) => (),
                }
            }
            settings.raw().map_err(failed(TerminalOperation::Raw))?;
        }
        match command {
            [] => write.request_shell(true).await?,
            [_, ..] => write.exec(true, line.as_slice()).await?,
        }
        let sending = async {
            match write.data(&mut input).await {
                Ok(()) => match write.eof().await {
                    Ok(()) | Err(russh::Error::SendError | russh::Error::Disconnect) => (),
                    Err(error) => return Err(error.into()),
                },
                Err(russh::Error::SendError | russh::Error::Disconnect) => (),
                Err(russh::Error::IO(error)) if error.kind() == ErrorKind::BrokenPipe => (),
                Err(error) => return Err(error.into()),
            }
            future::pending::<Result<ExitCode, SshError>>().await
        };
        let receiving = async {
            let displayed = |written: io::Result<()>, operation| written.or_else(|error| (error.kind() == ErrorKind::BrokenPipe).then_some(()).ok_or(error)).map_err(failed(operation));
            let mut completion = Completion::Open;
            while let Some(message) = read.wait().await {
                match message {
                    ChannelMsg::Data { data } => displayed(write_output(&mut output, &data).await, TerminalOperation::Output)?,
                    ChannelMsg::ExtendedData { data, ext: 1 } => displayed(write_output(&mut errors, &data).await, TerminalOperation::Errors)?,
                    ChannelMsg::Failure => return Err(unended(Unended::Refused)),
                    ChannelMsg::Close => break,
                    message => completion = completion.record(message),
                }
            }
            match completion.result(self.host(), describe, &[]) {
                Ok(status) => u8::try_from(status).map(ExitCode::from).map_err(|_| SshError::ExitRange { host: self.host().to_owned(), command: describe(), status }),
                Err(failure) => match &failure {
                    SshError::Signalled { signal, .. } => signalled(signal).ok_or(failure),
                    _ => Err(failure),
                },
            }
        };
        let resizing = async {
            let Some(terminal) = &mut terminal else { return future::pending::<Result<ExitCode, SshError>>().await };
            loop {
                let [cols, rows, width, height] = dimensions(terminal.resized().await.map_err(failed(TerminalOperation::Resize))?);
                match write.window_change(cols, rows, width, height).await {
                    Ok(()) => (),
                    Err(russh::Error::SendError) => return future::pending().await,
                    Err(error) => return Err(error.into()),
                }
            }
        };
        tokio::select! { biased; result = receiving => result, result = sending => result, result = resizing => result }
    }
}

// --- [TERMINAL] ------------------------------------------------------------------------

fn dimensions(Winsize { ws_row, ws_col, ws_xpixel, ws_ypixel }: Winsize) -> [u32; 4] { [ws_col, ws_row, ws_xpixel, ws_ypixel].map(u32::from) }

fn modes(settings: &Termios) -> Vec<(Pty, u32)> {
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
    .map(|(code, index)| {
        let value = settings.special_codes[index];
        (
            code,
            match value {
                0 if cfg!(target_os = "linux") => u32::from(u8::MAX),
                value => u32::from(value),
            },
        )
    });
    let input = [(Pty::ICRNL, InputModes::ICRNL), (Pty::IGNCR, InputModes::IGNCR), (Pty::IXON, InputModes::IXON), (Pty::IXOFF, InputModes::IXOFF)]
        .map(|(code, flag)| (code, u32::from(settings.input_modes.contains(flag))));
    let local = [
        (Pty::ISIG, LocalModes::ISIG),
        (Pty::ICANON, LocalModes::ICANON),
        (Pty::ECHO, LocalModes::ECHO),
        (Pty::ECHOE, LocalModes::ECHOE),
        (Pty::ECHOK, LocalModes::ECHOK),
        (Pty::ECHONL, LocalModes::ECHONL),
        (Pty::IEXTEN, LocalModes::IEXTEN),
    ]
    .map(|(code, flag)| (code, u32::from(settings.local_modes.contains(flag))));
    let output = [(Pty::OPOST, OutputModes::OPOST), (Pty::ONLCR, OutputModes::ONLCR)].map(|(code, flag)| (code, u32::from(settings.output_modes.contains(flag))));
    let speed = [(Pty::TTY_OP_ISPEED, settings.input_speed()), (Pty::TTY_OP_OSPEED, settings.output_speed())];
    iter::chain(special, input).chain(local).chain(output).chain(speed).collect()
}

fn signalled(signal: &Sig) -> Option<ExitCode> {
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
            "TRAP" => Signal::TRAP,
            "USR2" => Signal::USR2,
            "XCPU" => Signal::XCPU,
            "XFSZ" => Signal::XFSZ,
            _ => return None,
        },
    };
    u8::try_from(128 + signal.as_raw()).ok().map(ExitCode::from)
}
