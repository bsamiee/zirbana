use core::error::Error;
use core::net::{Ipv4Addr, SocketAddr};
use core::time::Duration;
use std::io;
use std::sync::Arc;

use http::{Method, Uri};
use tokio::io::copy_bidirectional;
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::watch;
use tokio_util::task::AbortOnDropHandle;
use zirbana_accounts::aws_sdk::AccessKey;
use zirbana_accounts::aws_sdk::policies::{Policy, Statement};
use zirbana_backup::{Extent, Repository, Store};
use zirbana_docker_tests::{Network, Service};
use zirbana_faults::{Failpoint, wire};
use zirbana_object_storage::servers::{Access, Desired, Engine, Grant, Server};
use zirbana_object_storage::{Endpoint, ObjectStorage, REGION};

// --- [TYPES] ---------------------------------------------------------------------------

// --- [STORE]

#[derive(Debug, Clone)]
pub struct ArchiveStore {
    address: SocketAddr,
    engine: Engine,
    service: Arc<Service>,
    _joined: Option<Arc<zirbana_docker_tests::Endpoint>>,
}

impl ArchiveStore {
    const ADMINISTRATOR: AccessKey<'static> = AccessKey { id: "administrator", secret: "administrator-secret", session_token: None };
    pub const BUCKET: &str = "archives";
    pub const REMOVER: AccessKey<'static> = AccessKey { id: "remover", secret: "remove-trial", session_token: None };
    pub const WRITER: AccessKey<'static> = AccessKey { id: "writer", secret: "write-trial", session_token: None };

    pub async fn start(engine: Engine) -> Result<Self, Box<dyn Error>> { Self::open(engine, false).await }

    pub async fn with_object_lock(engine: Engine) -> Result<Self, Box<dyn Error>> { Self::open(engine, true).await }

    async fn open(engine: Engine, has_object_lock: bool) -> Result<Self, Box<dyn Error>> {
        const READ: &[&str] = &["s3:GetObject", "s3:GetObjectLegalHold", "s3:GetObjectRetention", "s3:GetObjectVersion", "s3:ListBucket", "s3:ListBucketVersions"];
        const WRITE: &[&str] = &["s3:PutObject"];
        const REMOVE: &[&str] = &["s3:AbortMultipartUpload", "s3:DeleteObject", "s3:DeleteObjectVersion", "s3:ListBucketMultipartUploads", "s3:ListMultipartUploadParts"];
        let AccessKey { id, secret, .. } = Self::ADMINISTRATOR;
        let service = match engine {
            Engine::Seaweedfs => Service::seaweedfs(id, secret),
            Engine::Rustfs => Service::rustfs(id, secret),
        }?;
        let store = Self { address: service.address.parse()?, engine, service: Arc::new(service), _joined: None };
        let server = Server::connect(engine, &Endpoint::new(&store.endpoint(), REGION), Self::ADMINISTRATOR, Duration::from_secs(30))?;
        server.storage().s3().create_bucket().bucket(Self::BUCKET).set_object_lock_enabled_for_bucket(has_object_lock.then_some(true)).send().await?;

        let policy = |actions: &[&[&str]]| {
            let resource = format!("arn:aws:s3:::{}", Self::BUCKET);
            Policy::from(vec![Statement { action: actions.concat().into_iter().map(str::to_owned).collect(), resource: vec![format!("{resource}/*"), resource], ..Statement::default() }])
        };
        let policies = [("backups", Self::WRITER, policy(&[READ, WRITE])), ("pruning", Self::REMOVER, policy(&[READ, WRITE, REMOVE]))];
        let users = policies.iter().map(|(name, key, policy)| (*name, Some(Grant { bucket: Self::BUCKET, access: Access::Policy(policy), key: *key, .. }))).collect();
        server.converge(&Desired { users, ..Desired::default() }).await?;
        Ok(store)
    }

    pub fn on(self, network: &Network) -> io::Result<Self> {
        let joined = network.join(&self.service.container)?;
        Ok(Self { address: (joined.address, self.service.port).into(), _joined: Some(Arc::new(joined)), ..self })
    }

    pub async fn proxy(&self) -> io::Result<StoreProxy> {
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await?;
        let store = Self { address: listener.local_addr()?, ..self.clone() };
        let target = watch::Sender::new(self.address);
        let targets = target.clone();
        let relay = wire::serve(listener, move |mut client| {
            let mut target = targets.subscribe();
            async move {
                let address = *target.borrow_and_update();
                let mut server = TcpStream::connect(address).await?;
                tokio::select! {
                    _ = target.changed() => Ok(()),
                    copied = copy_bidirectional(&mut client, &mut server) => copied.map(drop),
                }
            }
        });
        Ok(StoreProxy { store, upstream: self.address, target, _relay: Arc::new(AbortOnDropHandle::new(tokio::spawn(relay))) })
    }

    // --- [CLIENTS]

    pub fn endpoint(&self) -> String { format!("http://{}", self.address) }

    pub fn storage(&self) -> ObjectStorage { ObjectStorage::open(self.engine.into(), &Self::ADMINISTRATOR.config(&self.endpoint(), REGION).build()) }

    pub fn archives(&self) -> Store { Store::s3(self.storage(), Self::BUCKET.to_owned()) }

    pub fn repository(&self, prefix: &str) -> Repository { Repository::new(self.archives(), prefix) }
}

// --- [INTERCEPTION]

#[derive(Debug, Clone, PartialEq, Eq, derive_more::IsVariant)]
pub enum StoreCall {
    Read,
    Upload,
    Reservation(Extent),
    Entry,
    Deletion,
}

impl StoreCall {
    fn new(method: &Method, uri: &Uri) -> Self {
        let entry = uri.path().split_once("/.journal/").and_then(|(_, entry)| entry.split_once('/')).map(|(_, event)| event);
        let extent = |event: &str| event.strip_prefix("reservation/")?.split_once('/')?.0.parse().ok();
        match (method, entry) {
            (&(Method::GET | Method::HEAD), _) => Self::Read,
            (&Method::DELETE, _) => Self::Deletion,
            (&Method::POST, _) if uri.query().is_some_and(|query| query.split('&').any(|field| matches!(field, "delete" | "delete="))) => Self::Deletion,
            (_, Some(event)) => extent(event).map_or(Self::Entry, Self::Reservation),
            (_, None) => Self::Upload,
        }
    }

    pub const fn is_write(&self) -> bool { !self.is_read() }
}

#[derive(Debug, Clone)]
pub struct StoreProxy {
    pub store: ArchiveStore,
    upstream: SocketAddr,
    target: watch::Sender<SocketAddr>,
    _relay: Arc<AbortOnDropHandle<io::Result<()>>>,
}

impl StoreProxy {
    pub async fn intercept(&self, point: &Arc<Failpoint>, is_effect: impl Fn(&StoreCall) -> bool + Clone + Send + Sync + 'static) -> io::Result<Interception> {
        let (address, serving) = wire::http_over_tcp(self.upstream, point, move |method, uri| is_effect(&StoreCall::new(method, uri))).await?;
        self.target.send_replace(address);
        Ok(Interception { proxy: self.clone(), _serving: serving })
    }
}

#[derive(Debug)]
#[must_use = "the proxy passes everything on again once this is dropped"]
pub struct Interception {
    proxy: StoreProxy,
    _serving: AbortOnDropHandle<io::Result<()>>,
}

impl Drop for Interception {
    fn drop(&mut self) { self.proxy.target.send_replace(self.proxy.upstream); }
}
