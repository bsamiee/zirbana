use super::{Partial, operations, request};
use crate::images::ImageReport;

// --- [TYPES] ---------------------------------------------------------------------------

#[request(Target::Local)]
pub struct Images {
    #[arg(long, help = "Remove the images nothing needs. Without it, they are listed")]
    #[serde(default)]
    pub apply: bool,
}

// --- [COMPOSITION] ---------------------------------------------------------------------

operations! {
    images: Replace Images(apply) = context.images(apply) => Partial<ImageReport>, "Show why each image of the backend stays in its registry, and remove those nothing needs";
}
