#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Os {
    Macos,
    Linux,
}

impl Os {
    #[must_use]
    pub const fn default_path(self) -> &'static str {
        match self {
            Self::Macos => "/usr/bin:/bin:/usr/sbin:/sbin",
            Self::Linux => "/usr/local/sbin:/usr/local/bin:/usr/sbin:/usr/bin",
        }
    }
}

pub const SYSTEM: Os = cfg_select! {
    target_os = "macos" => Os::Macos,
    target_os = "linux" => Os::Linux,
};

pub const HOUSEKEEPING_MINUTES: u8 = 15;

pub mod paths;
