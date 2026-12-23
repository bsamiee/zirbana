#[cfg(feature = "archives")]
pub mod archives;
#[cfg(feature = "cache")]
pub mod cache;
pub mod directories;
#[cfg(feature = "downloads")]
pub mod downloads;
pub mod locks;
pub mod replacement;

#[cfg(feature = "cache")]
pub use cache::Cache;
#[cfg(feature = "downloads")]
pub use downloads::{Download, DownloadError};
pub use locks::Lock;
pub use replacement::replace;
