// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, thiserror::Error)]
#[error("{setting} {reason}")]
pub struct InvalidSetting {
    pub setting: &'static str,
    pub reason: String,
}

impl InvalidSetting {
    pub(crate) fn new(setting: &'static str, reason: impl Into<String>) -> Self { Self { setting, reason: reason.into() } }
}
