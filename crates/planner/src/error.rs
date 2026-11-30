// --- [ERRORS] --------------------------------------------------------------------------

#[derive(Debug, thiserror::Error)]
pub enum PlannerError {
    #[error(transparent)]
    Plan(#[from] zirbana_plan::PlanError),
    #[error(transparent)]
    Shares(#[from] zirbana_shares::SharesError),
}
