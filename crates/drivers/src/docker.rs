//! The Docker driver, row 01 of `docs/ARCHITECTURE.md` section 02.2: Docker, through `bollard` at its `http` and `pipe` features alone.

use core::future;

use bollard::models::BuildInfo;
use bollard::query_parameters::{BuildImageOptions, BuilderVersion};
use bollard::{Docker, body_full};
use futures::TryStreamExt as _;

/// Builds an image under `BuildKit` from the Dockerfile the engine holds in memory, sent as the whole body of `/build` with no session.
///
/// `BuildKit` takes a body that is no archive as the Dockerfile itself, so no archive is written. The build is quiet: without `bollard`'s
/// `buildkit_providerless` feature its stream decodes no `BuildKit` progress record and ends at the first one, while a quiet build answers
/// the image id alone. Docker sends no answer until the build ends, so the client's timeout bounds the whole build, and a refused build
/// answers its buffered progress first, which ends the stream before Docker's own words.
pub async fn built(docker: &Docker, options: BuildImageOptions, dockerfile: String) -> Result<Option<String>, bollard::errors::Error> {
    docker
        .build_image(BuildImageOptions { version: BuilderVersion::BuilderBuildKit, q: true, ..options }, None, Some(body_full(dockerfile.into())))
        .try_fold(None, |id, BuildInfo { stream, .. }| future::ready(Ok(stream.map(|line| line.trim_end().to_owned()).or(id))))
        .await
}
