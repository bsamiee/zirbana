use core::future::ready;
use core::num::NonZero;
use std::sync::Arc;

use aws_sdk_s3::primitives::SdkBody;
use aws_smithy_runtime_api::client::http::{HttpClient, HttpConnector, HttpConnectorFuture, SharedHttpConnector, http_client_fn};
use aws_smithy_runtime_api::client::orchestrator::HttpRequest;
use aws_smithy_runtime_api::client::result::ConnectorError;
use futures::TryStreamExt;
use uuid::Uuid;
use zirbana_accounts::{Location, Lookup, Owner, Recorded, Refusal, Supplier};
use zirbana_docker_tests::cloud;
use zirbana_faults::{Line, wire};
use zirbana_object_storage::ObjectStorage;
use zirbana_object_storage::buckets::{Bucket, BucketSpec};

use crate::{Failure, REGION, config, every_fault, intact};

// --- [FIXTURES] ------------------------------------------------------------------------

#[derive(Debug)]
struct TagsAtCreation(SharedHttpConnector);

impl HttpConnector for TagsAtCreation {
    fn call(&self, request: HttpRequest) -> HttpConnectorFuture {
        let (held, uri) = (self.0.clone(), format!("{}?tagging", request.uri()));
        let stated = request.body().bytes().and_then(|body| str::from_utf8(body).ok()?.split_once("<Tags>")?.1.split_once("</Tags>")).map(|(tags, _)| tags.to_owned());
        HttpConnectorFuture::new(async move {
            let answer = held.call(request).await?;
            if let Some(tags) = stated.filter(|_| answer.status().is_success()) {
                let mut tagging = HttpRequest::new(SdkBody::from(format!("<Tagging><TagSet>{tags}</TagSet></Tagging>")));
                tagging.set_method("PUT").map_err(|source| ConnectorError::user(source.into()))?;
                tagging.set_uri(uri).map_err(|source| ConnectorError::user(source.into()))?;
                held.call(tagging).await?;
            }
            Ok(answer)
        })
    }
}

fn account(endpoint: &str, line: &Arc<Line>) -> ObjectStorage {
    let client = aws_smithy_http_client::Builder::new().build_http();
    let tagged = http_client_fn(move |settings, components| SharedHttpConnector::new(TagsAtCreation(client.http_connector(settings, components))));
    let config = config(endpoint, "testing", "testing", line).http_client(wire::sdk(tagged, line)).build();
    ObjectStorage::aws(&config, Location { region: Some(REGION.to_owned()), zone: None })
}

async fn kept(buckets: &dyn Supplier<Bucket>, name: &str, spec: BucketSpec, owner: Uuid) -> Result<Recorded, Failure> {
    buckets.create((name, spec), owner).await?;
    let found = buckets.made(&(name, spec), owner).await?.ok_or("the bucket was not made")?;
    let held = Recorded { identity: found.identity, owner: Some(owner) };
    buckets.change(&held, &spec, Uuid::new_v4()).await?;
    Ok(held)
}

// --- [TESTS] ---------------------------------------------------------------------------

#[tokio::test]
async fn a_bucket_cut_at_any_request_is_made_changed_and_removed_once() -> Result<(), Failure> {
    let endpoint = cloud()?;
    let whole = account(&endpoint, &intact());
    let spec = BucketSpec { public: true, append_only: true, expiration_days: NonZero::new(30), ..BucketSpec::default() };
    let making = every_fault(4, async |line| {
        let (name, owner, other) = (Uuid::new_v4().to_string(), Uuid::new_v4(), Uuid::new_v4());
        let ended = line.until_killed(kept(&account(&endpoint, line), &name, spec, owner)).await;
        let held = kept(&whole, &name, spec, owner).await.map_err(|failure| format!("{failure:?} after {ended:?}"))?;

        let again = intact();
        kept(&account(&endpoint, &again), &name, spec, owner).await?;
        assert_eq!(again.met(), 0, "a further run writes nothing");
        let buckets: &dyn Supplier<Bucket> = &whole;
        let stranger = buckets.create((&name, spec), other).await;
        assert!(stranger.is_err_and(|error| error.rejected()), "the bucket of another request is not made again");
        let foreign = Recorded { owner: Some(other), ..held.clone() };
        assert!(matches!(buckets.remove(&foreign, other).await.map_err(|error| error.refusal()), Err(Some(Refusal::Foreign))));
        let mine = buckets.discover().try_filter(|found| ready(found.owner == Some(Owner::Request(owner)))).try_collect::<Vec<_>>().await?;
        assert_eq!(mine.len(), 1, "one bucket holds the mark");
        buckets.remove(&held, owner).await?;
        buckets.remove(&held, owner).await?;
        assert!(buckets.read(Lookup::Id(&name)).await?.is_none());
        Ok::<_, Failure>(())
    });
    making.await
}
