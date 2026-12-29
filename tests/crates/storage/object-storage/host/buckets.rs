use core::num::NonZero;
use std::sync::Arc;

use aws_sdk_s3::primitives::SdkBody;
use aws_smithy_runtime_api::client::http::{HttpClient, HttpConnector, HttpConnectorFuture, SharedHttpConnector, http_client_fn};
use aws_smithy_runtime_api::{client::orchestrator::HttpRequest, client::result::ConnectorError};
use uuid::Uuid;
use zirbana_accounts::{Location, Lookup, ObjectReference, Supplier};
use zirbana_docker_tests::Service;
use zirbana_faults::{Line, wire};
use zirbana_object_storage::ObjectStorage;
use zirbana_object_storage::buckets::{Bucket, BucketSpec};

use super::{Failure, REGION, config, every_fault, intact};

// --- [FIXTURES] ------------------------------------------------------------------------

const ARCHIVE: &str =
    "<LifecycleConfiguration><Rule><ID>archive</ID><Filter><Prefix>archive/</Prefix></Filter><Status>Enabled</Status><Expiration><Days>90</Days></Expiration></Rule></LifecycleConfiguration>";

#[derive(Debug)]
struct ConcurrentBucketWriter(SharedHttpConnector);

impl HttpConnector for ConcurrentBucketWriter {
    fn call(&self, request: HttpRequest) -> HttpConnectorFuture {
        let (held, uri) = (self.0.clone(), request.uri().to_owned());
        let body = request.body().bytes().and_then(|bytes| str::from_utf8(bytes).ok()).unwrap_or_default();
        let following = match body.split_once("<Tags>").and_then(|(_, rest)| rest.split_once("</Tags>")) {
            Some((tags, _)) => Some((format!("{uri}?tagging"), format!("<Tagging><TagSet>{tags}</TagSet></Tagging>"))),
            None => (body.contains("<LifecycleConfiguration") && !body.contains("<ID>archive</ID>")).then(|| (uri, ARCHIVE.to_owned())),
        };
        HttpConnectorFuture::new(async move {
            let answer = held.call(request).await?;
            if let Some((address, stated)) = following.filter(|_| answer.status().is_success()) {
                let mut write = HttpRequest::new(SdkBody::from(stated));
                write.set_method("PUT").map_err(|source| ConnectorError::user(source.into()))?;
                write.set_uri(address).map_err(|source| ConnectorError::user(source.into()))?;
                held.call(write).await?;
            }
            Ok(answer)
        })
    }
}

fn account(endpoint: &str, line: &Arc<Line>) -> ObjectStorage {
    let client = aws_smithy_http_client::Builder::new().build_http();
    let shared = http_client_fn(move |settings, components| SharedHttpConnector::new(ConcurrentBucketWriter(client.http_connector(settings, components))));
    let config = config(endpoint, "testing", "testing", line).http_client(wire::sdk(shared, line)).build();
    ObjectStorage::aws(&config, Location { region: Some(REGION.to_owned()), zone: None })
}

async fn reconcile_bucket(buckets: &dyn Supplier<Bucket>, name: &str, spec: &BucketSpec, owner: Uuid) -> Result<ObjectReference, Failure> {
    buckets.create((name, spec), owner).await?;
    let found = buckets.recover(&(name, spec), owner).await?.ok_or("the bucket was not made")?;
    let held = ObjectReference { identity: found.identity, owner: Some(owner), account: None, scope: None };
    buckets.change(&held, spec, Uuid::new_v4()).await?;
    Ok(held)
}

// --- [TESTS] ---------------------------------------------------------------------------

#[tokio::test]
async fn a_bucket_cut_at_any_request_is_made_changed_and_removed_once_beside_another_writer() -> Result<(), Failure> {
    let endpoint = Service::moto()?.url();
    let whole = account(&endpoint, &intact());
    let spec = BucketSpec { public: true, append_only: true, expiration_days: NonZero::new(30), ..BucketSpec::default() };
    let making = every_fault(4, async |line| {
        let (name, owner, other) = (Uuid::new_v4().to_string(), Uuid::new_v4(), Uuid::new_v4());
        let ended = line.until_killed(reconcile_bucket(&account(&endpoint, line), &name, &spec, owner)).await;
        let [finishing, further] = [intact(), intact()];
        let held = reconcile_bucket(&account(&endpoint, &finishing), &name, &spec, owner).await.map_err(|failure| format!("{failure:?} after {ended:?}"))?;
        reconcile_bucket(&account(&endpoint, &further), &name, &spec, owner).await?;
        assert!((finishing.met() == 0 || !matches!(ended, Some(Ok(_)))) && further.met() == 0, "{ended:?} left {} writes, and the next run {}", finishing.met(), further.met());
        let rules = whole.s3().get_bucket_lifecycle_configuration().bucket(&name).send().await?;
        assert!(rules.rules().iter().any(|rule| rule.id() == Some("archive")), "the rule another writer put over ours is gone after {ended:?}");

        let buckets: &dyn Supplier<Bucket> = &whole;
        let stranger = buckets.create((&name, &spec), other).await;
        assert!(stranger.is_err_and(|error| error.is_rejected()), "the bucket of another request is not made again");
        assert_eq!(buckets.read(Lookup::Owner(owner)).await?.map(|found| found.identity).as_ref(), Some(&held.identity), "one bucket holds the mark");
        buckets.remove(&held, owner).await?;
        buckets.remove(&held, owner).await?;
        assert!(buckets.read(Lookup::Id(&name)).await?.is_none());
        Ok::<_, Failure>(())
    });
    making.await
}
