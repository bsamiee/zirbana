use jiff::Timestamp;
use serde::{Deserialize, Serialize};

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Dispatch {
    Start,
    Retire,
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize, derive_more::Display)]
#[serde(rename_all = "camelCase")]
pub enum Outcome<Output = (), Refusal = String> {
    #[display("its program {exit}")]
    Exited { exit: Exit, at: Timestamp, output: Output },
    #[display("its program never ran: {_0}")]
    Refused(Refusal),
    #[display("it was withdrawn before its program ran")]
    Retired,
    #[display("its program may have run, and nobody knows how it ended")]
    Unknown,
}

impl<Output, Refusal> Outcome<Output, Refusal> {
    pub fn map<Read, Reason>(self, output: impl FnOnce(Output) -> Read, refusal: impl FnOnce(Refusal) -> Reason) -> Outcome<Read, Reason> {
        match self {
            Self::Exited { exit, at, output: printed } => Outcome::Exited { exit, at, output: output(printed) },
            Self::Refused(reason) => Outcome::Refused(refusal(reason)),
            Self::Retired => Outcome::Retired,
            Self::Unknown => Outcome::Unknown,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize, derive_more::Display)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema), schemars(description = "How a program ended. Status 0 without a cause is a success."))]
#[serde(deny_unknown_fields)]
#[display("exited with status {status}{}", cause.as_ref().map_or_default(|cause| format!(" ({cause})")))]
pub struct Exit {
    #[cfg_attr(feature = "schema", schemars(description = "Status that Docker or the cluster reports. A signal adds 128 to its number."))]
    pub status: u32,
    #[cfg_attr(feature = "schema", schemars(description = "What ended the program, where it did not end by itself."))]
    #[serde(skip_serializing_if = "Option::is_none")]
    pub cause: Option<ExitCause>,
}

impl Exit {
    pub const fn is_success(&self) -> bool { matches!(self, Self { status: 0, cause: None }) }

    pub fn signal(&self) -> Option<i32> { self.status.checked_sub(128).filter(|signal| (1..=64).contains(signal)).map(u32::cast_signed) }
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize, derive_more::Display)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema), schemars(description = "What ended a program that did not end by itself."))]
#[serde(rename_all = "camelCase")]
pub enum ExitCause {
    #[cfg_attr(feature = "schema", schemars(description = "It needed more memory than its limit."))]
    #[display("it ran out of memory")]
    OutOfMemory,
    #[cfg_attr(feature = "schema", schemars(description = "It ran for longer than its time limit."))]
    #[display("it passed its time limit")]
    TimeLimit,
    #[cfg_attr(feature = "schema", schemars(description = "Words of Docker or of the cluster, for a person to read."))]
    #[display("{_0}")]
    Runtime(String),
}
