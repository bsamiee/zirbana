use core::{future, iter};
use std::ffi::OsString;
use std::io::{self, ErrorKind};
use std::process::ExitCode;

use russh::{ChannelMsg, Pty, Sig};
use rustix::process::Signal;
use rustix::termios::{InputModes, LocalModes, OutputModes, SpecialCodeIndex, Termios, Winsize};
use tokio::io::{AsyncWrite, AsyncWriteExt};
use zirbana_terminal::{Terminal, stderr, stdin, stdout};

use crate::exec::{quote, session};
use crate::{Connection, SshError, Unended};

// --- [OPERATIONS] ----------------------------------------------------------------------

impl Connection {
    pub async fn shell(&self, command: &[OsString]) -> Result<ExitCode, SshError> {
        let line = quote(command)?;
        let describe = || match command {
            [] => "login shell".to_owned(),
            [_, ..] => String::from_utf8_lossy(&line).into_owned(),
        };
        let failed = |action| move |source| SshError::ShellIo { host: self.host().to_owned(), action, source };
        let unended = |reason| SshError::Unended { host: self.host().to_owned(), command: describe(), reason };
        let mut terminal = Terminal::open().map_err(failed("read terminal settings"))?;
        let mut input = stdin().map_err(failed("read standard input"))?;
        let mut output = Some(stdout().map_err(failed("write standard output"))?);
        let mut errors = Some(stderr().map_err(failed("write standard error"))?);
        let (mut read, write) = session(self).await?;
        if let Some(settings) = &mut terminal {
            let [cols, rows, width, height] = dimensions(settings.size().map_err(failed("read terminal size"))?);
            let term = std::env::var("TERM").unwrap_or_else(|_| "dumb".to_owned());
            write.request_pty(true, &term, cols, rows, width, height, &modes(settings.settings())).await?;
            loop {
                match read.wait().await {
                    Some(ChannelMsg::Success) => break,
                    Some(ChannelMsg::Failure | ChannelMsg::Close) | None => return Err(unended(Unended::Terminal)),
                    Some(_) => (),
                }
            }
            settings.raw().map_err(failed("set terminal raw mode"))?;
        }
        match command {
            [] => write.request_shell(true).await?,
            [_, ..] => write.exec(true, line.as_slice()).await?,
        }
        let sending = async {
            match write.data(&mut input).await {
                Ok(()) => match write.eof().await {
                    Ok(()) | Err(russh::Error::SendError) => (),
                    Err(error) => return Err(error.into()),
                },
                Err(russh::Error::IO(error)) if error.kind() == ErrorKind::BrokenPipe => (),
                Err(error) => return Err(error.into()),
            }
            future::pending::<Result<ExitCode, SshError>>().await
        };
        let receiving = async {
            let mut exit = None;
            while let Some(message) = read.wait().await {
                match message {
                    ChannelMsg::Data { data } => display(&mut output, &data).await.map_err(failed("write standard output"))?,
                    ChannelMsg::ExtendedData { data, ext: 1 } => display(&mut errors, &data).await.map_err(failed("write standard error"))?,
                    ChannelMsg::ExitStatus { exit_status } => exit = Some(Ok(ExitCode::from(exit_status.to_le_bytes()[0]))),
                    ChannelMsg::ExitSignal { signal_name, .. } => {
                        exit = Some(signalled(&signal_name).map_or_else(|| Err(SshError::Signalled { host: self.host().to_owned(), command: describe(), signal: signal_name }), Ok));
                    }
                    ChannelMsg::Failure => return Err(unended(Unended::Refused)),
                    ChannelMsg::Close => break,
                    _ => (),
                }
            }
            exit.unwrap_or_else(|| Err(unended(Unended::Statusless)))
        };
        let resizing = async {
            let Some(terminal) = &mut terminal else { return future::pending::<Result<ExitCode, SshError>>().await };
            loop {
                let [cols, rows, width, height] = dimensions(terminal.resized().await.map_err(failed("read changed terminal size"))?);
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

async fn display(output: &mut Option<impl AsyncWrite + Unpin>, packet: &[u8]) -> io::Result<()> {
    let Some(writer) = output else { return Ok(()) };
    let written = async {
        writer.write_all(packet).await?;
        writer.flush().await
    }
    .await;
    match written {
        Err(error) if error.kind() == ErrorKind::BrokenPipe => {
            *output = None;
            Ok(())
        }
        outcome => outcome,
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
