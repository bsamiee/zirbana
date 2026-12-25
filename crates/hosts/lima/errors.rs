use std::io;
use std::path::PathBuf;

use zirbana_filesystem::DownloadError;
use zirbana_terminal::process::CommandError;

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, thiserror::Error)]
#[non_exhaustive]
pub enum LimaError {
    #[error("Lima virtual machines run on macOS alone")]
    UnsupportedPlatform,
    #[error("Lima is not installed at `{}`", program.display())]
    NotInstalled { program: PathBuf },
    #[error("Lima is starting or stopping instance `{instance}`, or its machine does not answer")]
    Busy { instance: String },
    #[error("`{}` gives instance `{instance}` a socket path of {bytes} bytes", home.display())]
    SocketPath { home: PathBuf, instance: String, bytes: usize, source: io::Error },
    #[error("could not decode what Lima keeps for instance `{instance}`")]
    Decode { instance: String, source: Box<serde_saphyr::Error> },
    #[error("`{}` cannot be part of a search path", folder.display())]
    SearchPath { folder: PathBuf, source: std::env::JoinPathsError },
    #[error(transparent)]
    Download(#[from] DownloadError),
    #[error(transparent)]
    Command(#[from] CommandError),
    #[error(transparent)]
    Io(#[from] io::Error),
}
