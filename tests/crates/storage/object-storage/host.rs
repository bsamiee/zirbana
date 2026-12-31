use core::{error::Error, num::NonZero};
use std::io;
use std::sync::Arc;

use aws_sdk_s3::config::retry::RetryConfig;
use aws_types::sdk_config;
use uuid::Uuid;
use zirbana_accounts::aws_sdk::AccessKey;
use zirbana_docker_tests::Service;
use zirbana_faults::{Failpoint, Fault, sweep, wire};
use zirbana_object_storage::REGION;
use zirbana_object_storage::servers::{Engine, Server};

// --- [MODULES] -------------------------------------------------------------------------

mod archives;
mod buckets;
mod container;
mod retention;
mod servers;

// --- [VALUES] --------------------------------------------------------------------------

const MULTIPART: usize = 20 * 1024 * 1024;

// --- [TYPES] ---------------------------------------------------------------------------

type Failure = Box<dyn Error + Send + Sync>;

struct Key {
    id: String,
    secret: String,
}

impl Key {
    fn new() -> Self { Self { id: Uuid::new_v4().simple().to_string(), secret: Uuid::new_v4().simple().to_string() } }

    fn access(&self) -> AccessKey<'_> { AccessKey { id: &self.id, secret: &self.secret, session_token: None } }

    fn server(&self, engine: Engine, endpoint: &str, point: &Arc<Failpoint>) -> Server { Server::new(engine, &config(self.access(), endpoint, point).build()).with_concurrency(NonZero::<usize>::MIN) }
}

struct Started {
    engine: Engine,
    endpoint: String,
    administrator: Key,
    server: Server,
}

impl Started {
    fn on(engine: Engine) -> io::Result<Self> {
        let administrator = Key::new();
        let service = match engine {
            Engine::Seaweedfs => Service::seaweedfs(&administrator.id, &administrator.secret),
            Engine::Rustfs => Service::rustfs(&administrator.id, &administrator.secret),
        };
        let endpoint = service?.url();
        let server = administrator.server(engine, &endpoint, &Failpoint::off());
        Ok(Self { engine, endpoint, administrator, server })
    }

    fn behind(&self, point: &Arc<Failpoint>) -> Server { self.administrator.server(self.engine, &self.endpoint, point) }

    const fn s3(&self) -> &aws_sdk_s3::Client { self.server.storage().s3() }

    fn by(&self, key: &Key) -> aws_sdk_s3::Client { key.server(self.engine, &self.endpoint, &Failpoint::off()).storage().s3().clone() }

    async fn bucket(&self, has_object_lock: bool) -> Result<String, Failure> {
        let name = Uuid::new_v4().simple().to_string();
        self.s3().create_bucket().bucket(&name).set_object_lock_enabled_for_bucket(has_object_lock.then_some(true)).send().await?;
        Ok(name)
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

fn config(key: AccessKey<'_>, endpoint: &str, point: &Arc<Failpoint>) -> sdk_config::Builder {
    let client = wire::sdk(aws_smithy_http_client::Builder::new().build_http(), point);
    key.config(endpoint, REGION).http_client(client).retry_config(RetryConfig::disabled())
}

async fn swept(fault: Fault, width: usize, run: impl AsyncFn(&Arc<Failpoint>) -> Result<(), Failure>) -> Result<(), Failure> {
    sweep(fault, width, run).await.map_err(|broken| format!("{}: {:?}", broken.point, broken.source).into())
}

async fn every_fault(width: usize, run: impl AsyncFn(&Arc<Failpoint>) -> Result<(), Failure>) -> Result<(), Failure> {
    for fault in [Fault::LostRequest, Fault::LostReply, Fault::CrashBefore, Fault::CrashAfter] {
        swept(fault, width, &run).await?;
    }
    Ok(())
}
