use core::future::ready;
use core::num::NonZero;
use std::collections::HashMap;
use std::error::Report;

use futures::{StreamExt as _, TryStreamExt as _, stream};
use http::Response;
use http::header::{ACCEPT, WWW_AUTHENTICATE};
use http_body_util::BodyExt as _;
use hyper::body::Bytes;
use itertools::Itertools as _;
use nonempty_collections::NEVec;
use oci_spec::distribution::Reference;
use oci_spec::image::{MediaType, ToDockerV2S2 as _};
use reqwest::redirect::Policy;
use secrecy::ExposeSecret as _;
use zirbana_docker::client;

use crate::acquisition::Authenticated;
use crate::registry::authentication::{Ask, Authorization, Next, Unread, read_answer};
use crate::registry::{AuthConfig, Credential};
use crate::{Call, ImageError};

// --- [OPERATIONS] ----------------------------------------------------------------------

pub async fn read_manifests<'reference, R>(images: R, config: &AuthConfig, bound: NonZero<usize>) -> Result<HashMap<&'reference Reference, Authenticated>, NEVec<ImageError>>
where R: IntoIterator<Item = &'reference Reference> {
    let warn = |error: crate::registry::authentication::Unparsed<'_>| tracing::warn!(error = %Report::new(&error), "a registry's `WWW-Authenticate` holds a challenge this engine cannot parse");
    let client = client(Policy::none()).map_err(ImageError::from)?;
    let kinds = [MediaType::ImageIndex, MediaType::ImageManifest];
    #[expect(clippy::expect_used, reason = "An OCI image index and an OCI image manifest each have a Docker v2 schema 2 media type")]
    let accepted = kinds.each_ref().map(|media| [media.as_ref(), media.to_docker_v2s2().expect("a Docker type of an index or a manifest")]);
    let reads = stream::iter(images.into_iter().unique())
        .map(async |reference: &'reference Reference| -> Result<(&'reference Reference, Authenticated), ImageError> {
            let call = Call::Manifest { reference: reference.whole() };
            #[expect(clippy::expect_used, reason = "Each reference reaches `read` through oci-spec's parse of its text, which names `latest` where the text names neither a tag nor a digest")]
            let at = reference.digest().or_else(|| reference.tag()).expect("a tag or a digest");
            let manifest = format!("https://{}/v2/{}/manifests/{at}", reference.resolve_registry(), reference.repository());
            let head = || accepted.iter().flatten().fold(client.head(&manifest), |built, &media| built.header(ACCEPT, media));
            let basic = |built: reqwest::RequestBuilder, credential: &Credential| built.basic_auth(credential.user(), Some(credential.token().expose_secret()));
            let request = |ask: &Ask<'_>| match ask {
                Ask::Manifest { authorization: None } => head(),
                Ask::Manifest { authorization: Some(Authorization::Basic { credential }) } => basic(head(), credential),
                Ask::Manifest { authorization: Some(Authorization::Bearer { token, url: _, credential: _ }) } => head().bearer_auth(token.expose_secret()),
                Ask::Token { url, credential: None } => client.get(url.as_str()),
                Ask::Token { url, credential: Some(credential) } => basic(client.get(url.as_str()), credential),
            };
            let failed = |answer: &Response<Bytes>, unread: Unread<'_>| match unread {
                Unread::Digestless { header } => ImageError::Headerless { call: call.clone(), header },
                Unread::Undigested { found, source } => ImageError::Misdigested { call: call.clone(), found, source },
                Unread::Unchallenged { broken } => {
                    broken.into_iter().for_each(warn);
                    ImageError::Headerless { call: call.clone(), header: WWW_AUTHENTICATE }
                }
                Unread::Undecoded { source } => ImageError::Undecoded { call: call.clone(), source },
                Unread::Status => ImageError::Answered { call: call.clone(), status: answer.status(), body: String::from_utf8_lossy(answer.body()).into_owned() },
            };
            let sent = |source| ImageError::Sent { call: call.clone(), source };
            let initial = Ask::Manifest { authorization: None };
            let responses = stream::unfold(Some(initial), async |ask| {
                let ask = ask?;
                let next: Result<_, ImageError> = try {
                    let (parts, body) = Response::from(request(&ask).send().await.map_err(sent)?).into_parts();
                    let answer = Response::from_parts(parts, body.collect().await.map_err(sent)?.to_bytes());
                    read_answer(reference, config, &ask, &answer).map_err(|unread| failed(&answer, unread))?
                };
                Some(match next {
                    Ok(Next::Ask(next)) => (None, Some(next)),
                    Ok(Next::Authenticated(planned)) => (Some(Ok(planned)), None),
                    Err(error) => (Some(Err(error)), None),
                })
            });
            let pulls = responses.filter_map(ready);
            let pull = core::pin::pin!(pulls).try_next().await?.ok_or_else(|| ImageError::Unanswered { subject: reference.whole() })?;
            Ok((reference, pull))
        })
        .buffered(bound.get())
        .collect::<Vec<_>>()
        .await;
    let (pulls, failures): (HashMap<_, _>, Vec<_>) = reads.into_iter().partition_result();
    NEVec::try_from_vec(failures).map_or(Ok(pulls), Err)
}
