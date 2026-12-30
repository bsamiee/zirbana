use core::{error::Error, fmt};

use reqwest::{StatusCode, header::HeaderMap};

// --- [TYPES] ---------------------------------------------------------------------------

// --- [ANSWERS]

pub type Result<T, Failure = !> = core::result::Result<T, CallError<Failure>>;

#[derive(Clone, PartialEq, Eq)]
pub struct Answer {
    pub status: StatusCode,
    pub headers: HeaderMap,
    pub body: Vec<u8>,
}

impl fmt::Debug for Answer {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("Answer")
            .field("status", &self.status)
            .field("body", &String::from_utf8_lossy(&self.body))
            .finish_non_exhaustive()
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Event<T> {
    pub name: String,
    pub id: String,
    pub data: T,
}

// --- [FAILURES]

pub type Cause = Box<dyn Error + Send + Sync>;

#[derive(Debug)]
pub enum CallError<Failure = !> {
    Documented(StatusCode, Failure),
    Unexpected {
        answer: Box<Answer>,
        source: Option<Cause>,
    },
    Request(Cause),
    Transport(reqwest::Error),
}

impl<Failure> From<Cause> for CallError<Failure> {
    fn from(cause: Cause) -> Self {
        Self::Request(cause)
    }
}

impl<Failure: fmt::Debug> fmt::Display for CallError<Failure> {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Documented(status, failure) => {
                write!(formatter, "the process answered {status} with ")?;
                fmt::Debug::fmt(failure, formatter)
            }
            Self::Unexpected { answer, source } => {
                let form = match source {
                    Some(_) => "in another form than its description",
                    None => "which its description lacks",
                };
                write!(formatter, "the process answered {}, {form}", answer.status)
            }
            Self::Request(_) => formatter.write_str("the request cannot be written"),
            Self::Transport(_) => formatter.write_str("the process gave no complete answer"),
        }
    }
}

impl<Failure: fmt::Debug> Error for CallError<Failure> {
    fn source(&self) -> Option<&(dyn Error + 'static)> {
        match self {
            Self::Documented(..) | Self::Unexpected { source: None, .. } => None,
            Self::Unexpected {
                source: Some(source),
                ..
            }
            | Self::Request(source) => Some(&**source),
            Self::Transport(source) => Some(source),
        }
    }
}
