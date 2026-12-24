use std::error::Report;
use std::io;
use std::path::PathBuf;
use std::process::ExitStatus;

use zirbana_filesystem::DownloadError;

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, thiserror::Error)]
pub enum LimaError {
    #[error("Lima virtual machines run on macOS alone")]
    UnsupportedPlatform,
    #[error("Lima instance `{instance}` exists and `{}` does not", program.display())]
    NotInstalled { instance: String, program: PathBuf },
    #[error("Lima is still installing instance `{instance}`")]
    Installing { instance: String },
    #[error("Lima reports instance `{instance}` as broken: {}", errors.join("; "))]
    Broken { instance: String, errors: Vec<String> },
    #[error("`{}` gives instance `{instance}` a socket path of {bytes} bytes", home.display())]
    SocketPath { home: PathBuf, instance: String, bytes: usize, source: io::Error },
    #[error("Lima listed instance `{instance}` in another form")]
    Decode { instance: String, source: serde_path_to_error::Error<serde_json::Error> },
    #[error("`{}` is no Lima template", file.display())]
    Template { file: PathBuf, source: Box<serde_saphyr::Error> },
    #[error("could not encode a Lima configuration")]
    Encode(#[from] serde_json::Error),
    #[error("`{}` cannot be part of a search path", folder.display())]
    SearchPath { folder: PathBuf, source: std::env::JoinPathsError },
    #[error("`{command}` could not run")]
    Start { command: String, source: io::Error },
    #[error("`{command}` ended with {status}: {stderr}")]
    Ended { command: String, status: ExitStatus, stderr: String },
    #[error("the edit failed, and starting the instance again failed: {}", Report::new(restart.as_ref()))]
    Restart {
        #[source]
        failure: Box<Self>,
        restart: Box<Self>,
    },
    #[error(transparent)]
    Download(#[from] DownloadError),
    #[error(transparent)]
    Io(#[from] io::Error),
}
