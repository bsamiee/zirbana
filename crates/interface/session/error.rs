use jsonrpsee_types::{ErrorObjectOwned, Id};
use tokio_util::codec::LinesCodecError;
use zirbana_document::session::Label;

#[derive(Debug, thiserror::Error)]
pub enum LeaseError {
    #[error("the session process closed before answering")]
    Closed,
    #[error("the session process sent an unsolicited response")]
    Unexpected,
    #[error("the session process refused the request: {}", .0.message())]
    Refused(ErrorObjectOwned),
    #[error("the session process answered for {received:?}, expected {expected:?}")]
    Identity { expected: Id<'static>, received: Id<'static> },
    #[error("the session socket belongs to process {actual:?}, expected {started}")]
    Peer { started: u32, actual: Option<u32> },
    #[error("the session process answered for label `{received}`, expected `{expected}`")]
    Mismatch { expected: Label, received: Label },
    #[error("the session process omitted the response protocol version")]
    Version,
    #[error("could not decode the session process's response")]
    Decode(#[from] serde_path_to_error::Error<serde_json::Error>),
    #[error("could not write a session request as JSON")]
    Encode(#[from] serde_json::Error),
    #[error("the session process's stream could not be read")]
    Line(#[from] LinesCodecError),
}
