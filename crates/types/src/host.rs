// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy)]
pub enum Os {
    Macos,
    Linux,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, derive_more::Display)]
pub enum Supervisor {
    Docker,
    #[display("launchd")]
    Launchd,
    #[display("systemd")]
    Systemd,
}
