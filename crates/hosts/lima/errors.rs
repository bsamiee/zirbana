use std::error::Report;
use std::io;
use std::path::PathBuf;

use zirbana_filesystem::DownloadError;
use zirbana_machine::MachineError;

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, thiserror::Error)]
pub enum LimaError {
    #[error("Lima virtual machines run on macOS alone")]
    UnsupportedPlatform,
    #[error("Lima instance `{instance}` exists and `{}` does not", program.display())]
    NotInstalled { instance: String, program: PathBuf },
    #[error("Lima is still installing or starting instance `{instance}`")]
    Installing { instance: String },
    #[error("Lima reports instance `{instance}` as broken: {}", errors.join("; "))]
    Broken { instance: String, errors: Vec<String> },
    #[error("`{}` gives instance `{instance}` a socket path of {bytes} bytes", home.display())]
    SocketPath { home: PathBuf, instance: String, bytes: usize, source: io::Error },
    #[error("could not decode the template of Lima instance `{instance}`")]
    Decode { instance: String, source: Box<serde_saphyr::Error> },
    #[error("`{}` cannot be part of a search path", folder.display())]
    SearchPath { folder: PathBuf, source: std::env::JoinPathsError },
    #[error("{}\nstarting the instance again also failed: {}", Report::new(failure.as_ref()), Report::new(restart.as_ref()))]
    Restart { failure: Box<Self>, restart: Box<Self> },
    #[error(transparent)]
    Download(#[from] DownloadError),
    #[error(transparent)]
    Machine(#[from] MachineError),
    #[error(transparent)]
    Io(#[from] io::Error),
}
