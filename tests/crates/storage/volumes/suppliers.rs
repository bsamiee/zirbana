use core::{assert_matches, num::NonZero, time::Duration};

use rstest::rstest;
use uuid::Uuid;
use zirbana_accounts::{Location, Observation, Provider, Refusal, Supplier};
use zirbana_accounts_tests::{Internet, Outcome, Shelf, Suppliers, accounts, bought, keeps_the_contract, online};
use zirbana_volumes::filesystems::{ConnectMode, Connection, MountTarget, MountTargetRequest, Redundancy, Request, SharedFilesystem, Snapshot, Throughput};
use zirbana_volumes::offers::Offers;

// --- [MODULES] -------------------------------------------------------------------------

mod aws;
mod azure;
mod google;
mod offers;

use azure::SUBNET;

// --- [FIXTURES] ------------------------------------------------------------------------

const TEBIBYTE: NonZero<u64> = NonZero::new(1 << 40).unwrap();

const EFS: Request<'static> = Request { redundancy: Redundancy::Regional, throughput: Some(Throughput::Elastic), .. };
const AZURE_FILES: Request<'static> = Request { redundancy: Redundancy::Regional, capacity: Some(TEBIBYTE), .. };
const FILESTORE: Request<'static> = Request { redundancy: Redundancy::Zonal, connection: Some(peered("projects/shop/global/networks/default")), capacity: Some(TEBIBYTE), .. };

const fn peered(network: &str) -> Connection<'_> { Connection { network, mode: ConnectMode::DirectPeering, .. } }

async fn account(provider: Provider, internet: &Internet) -> Outcome<Box<dyn Offers>> {
    let account: Box<dyn Offers> = match provider {
        Provider::Aws => Box::new(accounts::aws(internet, "eu-central-1").await),
        Provider::Azure => Box::new(accounts::azure(Some("shop"), Some("westus"))?),
        Provider::Google => Box::new(accounts::google("shop", Location { region: None, zone: Some("us-west1-a".to_owned()) })?),
        provider => return Err(format!("{provider} sells no filesystems").into()),
    };
    Ok(account)
}

fn supplied(provider: Provider, run: impl AsyncFnOnce(&Internet, &dyn Offers) -> Outcome) -> Outcome {
    let suppliers = Suppliers([("azure.com", Box::new(Shelf::azure(azure::shares))), ("googleapis.com", Box::new(Shelf::google(google::instances))), ("", Box::new(Shelf::aws(aws::filesystems)))]);
    online(suppliers, async |internet| run(internet, &*account(provider, internet).await?).await)
}

async fn ordered(filesystems: &dyn Supplier<SharedFilesystem>, request: Request<'_>) -> Outcome<Observation<SharedFilesystem>> {
    let owner = Uuid::new_v4();
    let made = bought(filesystems, request, owner).await?;
    let reference = filesystems.record(&made, Some(owner)).await?;
    Ok(filesystems.settle(&reference, &request, Uuid::new_v4(), Duration::from_mins(10)).await?)
}

// --- [TESTS] ---------------------------------------------------------------------------

#[rstest]
#[case::efs(Provider::Aws, EFS)]
#[case::azure_files(Provider::Azure, AZURE_FILES)]
#[case::filestore(Provider::Google, FILESTORE)]
fn a_filesystem_keeps_the_contract(#[case] provider: Provider, #[case] request: Request<'static>) -> Outcome {
    supplied(provider, async |internet, files| keeps_the_contract::<SharedFilesystem, _>(internet, files, async || Ok(()), |()| request).await)
}

#[rstest]
#[case::efs(Provider::Aws, EFS, "subnet-a")]
#[case::azure_files(Provider::Azure, AZURE_FILES, SUBNET)]
fn a_mount_target_keeps_the_contract(#[case] provider: Provider, #[case] request: Request<'static>, #[case] subnet: &'static str) -> Outcome {
    supplied(provider, async |internet, files| {
        let filesystem = async || ordered(files, request).await;
        keeps_the_contract::<MountTarget, _>(internet, files, filesystem, |filesystem| MountTargetRequest { filesystem, subnet, security_groups: None }).await
    })
}

#[rstest]
#[case::azure_files(Provider::Azure, AZURE_FILES)]
#[case::filestore(Provider::Google, FILESTORE)]
fn a_snapshot_keeps_the_contract(#[case] provider: Provider, #[case] request: Request<'static>) -> Outcome {
    supplied(provider, async |internet, files| keeps_the_contract::<Snapshot, _>(internet, files, async || ordered(files, request).await, |filesystem| filesystem).await)
}

#[rstest]
#[case::azure_files(Provider::Azure, AZURE_FILES, ".snapshots")]
#[case::filestore(Provider::Google, FILESTORE, ".snapshot")]
fn a_snapshot_is_read_below_the_mount_of_its_own_filesystem(#[case] provider: Provider, #[case] request: Request<'static>, #[case] folder: &str) -> Outcome {
    supplied(provider, async |_, files| {
        let snapshots: &dyn Supplier<Snapshot> = files;
        let (filesystem, other) = (ordered(files, request).await?, ordered(files, request).await?);
        let snapshot = bought(snapshots, &filesystem, Uuid::from_u128(1)).await?;
        bought(snapshots, &other, Uuid::from_u128(2)).await?;
        assert_eq!((snapshot.is_ready(), snapshot.observed.path.as_str()), (true, format!("{folder}/snapshot-00000000000000000000000000000001").as_str()));
        assert_eq!(files.snapshots(&filesystem).await?, [snapshot], "those of the other filesystem are not its own");
        Ok(())
    })
}

#[rstest]
#[case::zone_of_efs(Provider::Aws, EFS, Request { redundancy: Redundancy::Zonal, ..EFS }, "redundancy")]
#[case::region_of_filestore(Provider::Google, FILESTORE, Request { redundancy: Redundancy::Regional, ..FILESTORE }, "redundancy")]
#[case::tier_of_filestore(Provider::Google, FILESTORE, Request { tier: Some("ENTERPRISE"), ..FILESTORE }, "tier")]
#[case::network_of_filestore(Provider::Google, FILESTORE, Request { connection: Some(peered("projects/shop/global/networks/media")), ..FILESTORE }, "network")]
fn a_change_that_needs_another_filesystem_is_named_and_not_sent(#[case] provider: Provider, #[case] request: Request<'static>, #[case] desired: Request<'static>, #[case] field: &str) -> Outcome {
    supplied(provider, async |internet, files| {
        let filesystems: &dyn Supplier<SharedFilesystem> = files;
        let filesystem = ordered(filesystems, request).await?;
        let reference = filesystems.record(&filesystem, filesystem.owning_request()).await?;
        internet.written();
        let differences = filesystems.compare(&filesystem, &desired).differences;
        let refused = filesystems.change(&reference, &desired, Uuid::new_v4()).await.err().and_then(|error| error.refusal());
        assert_matches!(refused, Some(Refusal::Unsupported(_)));
        assert_eq!((differences.iter().map(|difference| &*difference.field).collect::<Vec<_>>(), internet.written()), (vec![field], 0));
        Ok(())
    })
}
