use core::error::Error;
use core::num::NonZero;

use bollard::models::ContainerCreateBody;
use oci_spec::distribution::Reference;
use zirbana_docker::containers::health::Check;
use zirbana_registry::PinnedImage;

use super::shared::Shared;
use super::unique;

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(crate) async fn started() -> Result<Reference, Box<dyn Error>> {
    const IMAGE: &str = "public.ecr.aws/docker/library/registry:3@sha256:b16f50434f3fc0f545c4b340b166b0d80f229c027859729bff1407396d006586";
    let port = const { NonZero::new(5000).unwrap() };
    let server = Shared::start("registry", PinnedImage::parse(IMAGE)?, port, ContainerCreateBody::default(), Check::Tcp(port), Vec::new()).await?;
    Ok(Reference::with_tag(format!("127.0.0.1:{}", server.port), unique("apps"), String::new()))
}
