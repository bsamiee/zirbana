use google_cloud_auth::credentials::Credentials;
use google_cloud_billing_v1::client::{CloudBilling, CloudCatalog};
use google_cloud_compute_v1::client::{
    Addresses, Disks, GlobalOperations, Images, Instances, MachineTypes, Networks, Projects, RegionOperations, Regions, Reservations, Routes, Snapshots, Subnetworks, ZoneOperations, Zones,
};
use google_cloud_dns_v1::client::{Changes, ManagedZones, ResourceRecordSets};
use google_cloud_monitoring_v3::client::MetricService;
use google_cloud_sql_v1::client::{SqlFlagsService, SqlInstancesService, SqlTiersService};
use tokio::sync::OnceCell;

use crate::account::Provider;
use crate::errors::{VendorsError, sdk};

macro_rules! clients {
    ($($name:ident: $client:ty),+ $(,)?) => {
        #[derive(Debug)]
        pub(crate) struct Session {
            credentials: Credentials,
            $($name: OnceCell<$client>,)+
        }

        impl Session {
            pub(crate) fn new(credentials: Credentials) -> Self {
                Self { credentials, $($name: OnceCell::new(),)+ }
            }

            $(pub(crate) async fn $name(&self) -> Result<$client, VendorsError> {
                self.$name.get_or_try_init(async || {
                    <$client>::builder()
                        .with_credentials(self.credentials.clone())
                        .build()
                        .await
                        .map_err(sdk(Provider::Google, concat!("open ", stringify!($client), " client")))
                }).await.cloned()
            })+
        }
    };
}

clients!(
    instances: Instances,
    disks: Disks,
    images: Images,
    snapshots: Snapshots,
    addresses: Addresses,
    zones: Zones,
    regions: Regions,
    projects: Projects,
    machine_types: MachineTypes,
    reservations: Reservations,
    networks: Networks,
    subnetworks: Subnetworks,
    routes: Routes,
    zone_operations: ZoneOperations,
    region_operations: RegionOperations,
    global_operations: GlobalOperations,
    monitoring: MetricService,
    dns_zones: ManagedZones,
    dns_records: ResourceRecordSets,
    dns_changes: Changes,
    sql_tiers: SqlTiersService,
    sql_flags: SqlFlagsService,
    sql_instances: SqlInstancesService,
    cloud_billing: CloudBilling,
    billing_catalog: CloudCatalog,
);
