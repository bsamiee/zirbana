use core::num::NonZero;
use core::time::Duration;
use std::collections::HashMap;
use std::error::Report;

use futures::{StreamExt as _, stream};
use http::header::{ACCEPT, AUTHORIZATION, HeaderValue, WWW_AUTHENTICATE};
use http::{Request, Response};
use http_auth::basic::encode_credentials;
use hyper::body::Bytes;
use itertools::Itertools as _;
use nonempty_collections::NEVec;
use oci_spec::distribution::Reference;
use oci_spec::image::{MediaType, ToDockerV2S2 as _};
use secrecy::ExposeSecret as _;
use zirbana_planner::docker::Pull;
use zirbana_planner::docker::registry::{Ask, Authorization, Next, Unread, answered};
use zirbana_store::{client, requested};
use zirbana_types::{AuthConfig, Credential};

use crate::{Call, DriverError};

// --- [OPERATIONS] ----------------------------------------------------------------------

pub async fn read<'reference, R>(images: R, config: &AuthConfig, bound: NonZero<usize>) -> Result<HashMap<&'reference Reference, Pull>, NEVec<DriverError>>
where R: IntoIterator<Item = &'reference Reference> {
    const SILENCE: Duration = Duration::from_secs(30);
    let client = client().map_err(DriverError::from)?;
    let kinds = [MediaType::ImageIndex, MediaType::ImageManifest];
    #[expect(clippy::expect_used, reason = "An OCI image index and an OCI image manifest each have a Docker v2 schema 2 media type")]
    let accepted = kinds.each_ref().map(|media| [media.as_ref(), media.to_docker_v2s2().expect("a Docker type of an index or a manifest")]);
    let basic = |credential: &Credential| encode_credentials(credential.user(), credential.token().expose_secret());
    let reads = stream::iter(images.into_iter().unique())
        .map(async |reference: &'reference Reference| -> Result<(&'reference Reference, Pull), DriverError> {
            let call = Call::Manifest { reference: reference.whole() };
            #[expect(clippy::expect_used, reason = "Each reference reaches `read` through oci-spec's parse of its text, which names `latest` where the text names neither a tag nor a digest")]
            let at = reference.digest().or_else(|| reference.tag()).expect("a tag or a digest");
            let manifest = format!("https://{}/v2/{}/manifests/{at}", reference.resolve_registry(), reference.repository());
            let head = || accepted.iter().flatten().fold(Request::head(manifest.as_str()), |built, media| built.header(ACCEPT, *media));
            let sensitive = |text: String| {
                let mut value = HeaderValue::try_from(text).map_err(|source| DriverError::Request { call: call.clone(), source: source.into() })?;
                value.set_sensitive(true);
                Ok::<_, DriverError>(value)
            };
            let request = |ask: &Ask<'_>| -> Result<Request<String>, DriverError> {
                let (asked, signature) = match ask {
                    Ask::Manifest { authorization: None } => (head(), None),
                    Ask::Manifest { authorization: Some(Authorization::Basic { credential }) } => (head(), Some(basic(credential))),
                    Ask::Manifest { authorization: Some(Authorization::Bearer { token, url: _, credential: _ }) } => (head(), Some(format!("Bearer {}", token.expose_secret()))),
                    Ask::Token { url, credential } => (Request::get(url.as_str()), credential.map(basic)),
                };
                let signed = signature.map(sensitive).transpose()?;
                signed.into_iter().fold(asked, |built, value| built.header(AUTHORIZATION, value)).body(String::new()).map_err(|source| DriverError::Request { call: call.clone(), source })
            };
            let failed = |answer: &Response<Bytes>, unread: Unread<'_>| match unread {
                Unread::Digestless { header } => DriverError::Headerless { call: call.clone(), header },
                Unread::Undigested { found, source } => DriverError::Misdigested { call: call.clone(), found, source },
                Unread::Unchallenged { broken } => {
                    for error in broken {
                        tracing::warn!(error = %Report::new(&error), "a registry's `WWW-Authenticate` holds a challenge this engine cannot parse");
                    }
                    DriverError::Headerless { call: call.clone(), header: WWW_AUTHENTICATE }
                }
                Unread::Undecoded { source } => DriverError::Undecoded { call: call.clone(), source },
                Unread::Status => DriverError::Answered { call: call.clone(), status: answer.status(), body: String::from_utf8_lossy(answer.body()).into_owned() },
            };
            let mut ask = Ask::Manifest { authorization: None };
            let pull = loop {
                let answer = requested(&client, SILENCE, request(&ask)?).await.map_err(|source| DriverError::Sent { call: call.clone(), source })?;
                ask = match answered(reference, config, &ask, &answer).map_err(|unread| failed(&answer, unread))? {
                    Next::Ask(next) => next,
                    Next::Pull(planned) => break planned,
                };
            };
            Ok((reference, pull))
        })
        .buffered(bound.get())
        .collect::<Vec<_>>()
        .await;
    let (pulls, failures): (HashMap<_, _>, Vec<_>) = reads.into_iter().partition_result();
    NEVec::try_from_vec(failures).map_or(Ok(pulls), Err)
}
