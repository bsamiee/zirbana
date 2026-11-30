use std::path::PathBuf;

use zirbana_document::Supervisor;

// --- [ERRORS] --------------------------------------------------------------------------

#[derive(Debug, thiserror::Error)]
pub enum PlannerError {
    #[error(transparent)]
    Plan(#[from] zirbana_plan::PlanError),
    #[error("{supervisor} answered exit {exit} and no status of job `{label}`: {output}")]
    Status { supervisor: Supervisor, label: String, exit: u32, output: String },
    #[error(transparent)]
    Shares(#[from] zirbana_shares::SharesError),
    #[error("`{}` is no UTF-8, where a supervisor's file holds each path as text", path.display())]
    Path { path: PathBuf },
    #[error(
        "the value `{}` would end its unit's line early or carry it onto the next: it holds a line break, a carriage return, or a NUL, or ends in an \
         unpaired backslash",
        value.escape_debug()
    )]
    Broken { value: String },
}
