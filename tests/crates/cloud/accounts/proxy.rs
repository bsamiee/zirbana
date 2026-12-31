use core::sync::atomic::{AtomicUsize, Ordering};
use core::time::Duration;
use core::{error::Error, fmt::Debug, net::Ipv4Addr};
use std::ffi::OsString;
use std::io::{self, Write};
use std::path::PathBuf;
use std::{net::TcpListener, sync::Arc, sync::nonpoison::Mutex, thread};

use async_trait::async_trait;
use futures::{FutureExt, future::BoxFuture};
use http::header::{HOST, RETRY_AFTER};
use http::{Method, Request, Response, StatusCode};
use http_body_util::{BodyExt, Full};
use hyper::body::{Bytes, Incoming};
use hyper::{rt, server::conn::http1, service::service_fn};
use hyper_util::rt::TokioIo;
use rcgen::{BasicConstraints, CertificateParams, CertifiedIssuer, DnType, IsCa, KeyPair};
use serde_json::Value;
use tempfile::{NamedTempFile, TempDir};
use tokio::net::UnixListener;
use tokio::runtime::{Builder, Runtime};
use tokio::{task::spawn_blocking, time::advance};
use tokio_rustls::{TlsAcceptor, rustls::ServerConfig, rustls::crypto::aws_lc_rs, rustls::pki_types::PrivateKeyDer};
use zirbana_faults::{Failpoint, Fault};

// --- [VALUES] --------------------------------------------------------------------------

const CLOCK_TICK: Duration = Duration::from_millis(1);

// --- [TYPES] ---------------------------------------------------------------------------

pub type Outcome<T = ()> = Result<T, Box<dyn Error>>;

pub type Reply = Response<Bytes>;

#[async_trait]
pub trait Cloud: Debug + Send + Sync {
    async fn answer(&self, request: Request<Bytes>) -> Reply;

    async fn reset(&self) -> Outcome { Ok(()) }

    fn is_near(&self) -> bool { true }

    fn is_reached(&self) -> bool { true }

    fn refusal(&self, status: StatusCode) -> Reply { reply(status, "{}") }

    fn writes(&self, request: &Request<Bytes>) -> bool { !is_read(request) }

    fn answering(self, times: usize, answer: impl Fn(&Request<Bytes>) -> Option<Reply> + Send + Sync + 'static) -> Interposed<Self>
    where Self: Sized {
        Interposed { cloud: self, times, left: AtomicUsize::new(times), step: Step::Answer(Box::new(answer)) }
    }

    fn preceded(self, times: usize, rival: impl Fn(&Request<Bytes>) -> Option<Request<Bytes>> + Send + Sync + 'static) -> Interposed<Self>
    where Self: Sized {
        Interposed { cloud: self, times, left: AtomicUsize::new(times), step: Step::Rival(Box::new(rival)) }
    }

    fn altered(self, alter: impl Fn(&Request<Bytes>, Reply) -> Reply + Send + Sync + 'static) -> Interposed<Self>
    where Self: Sized {
        Interposed { cloud: self, times: usize::MAX, left: AtomicUsize::new(usize::MAX), step: Step::Alteration(Box::new(alter)) }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, derive_more::Display)]
pub enum Loss {
    Closed,
    Garbled,
    Throttled,
    Denied,
}

impl Loss {
    pub const EVERY: [(Fault, Self); 5] =
        [(Fault::LostReply, Self::Closed), (Fault::LostReply, Self::Garbled), (Fault::LostRequest, Self::Closed), (Fault::LostRequest, Self::Throttled), (Fault::LostRequest, Self::Denied)];
}

// --- [PROXY]

#[derive(derive_more::Debug)]
pub struct Internet {
    cloud: Box<dyn Cloud>,
    #[debug(skip)]
    authority: CertifiedIssuer<'static, KeyPair>,
    fault: Mutex<Option<(Arc<Failpoint>, Loss, bool)>>,
    connections: AtomicUsize,
    written: AtomicUsize,
    pub address: String,
    pub socket: PathBuf,
}

impl Internet {
    pub async fn losing<T>(&self, point: &Arc<Failpoint>, loss: Loss, work: impl Future<Output = T>) -> T { self.inject(point, loss, false, work).await }

    pub async fn losing_writes<T>(&self, point: &Arc<Failpoint>, loss: Loss, work: impl Future<Output = T>) -> T { self.inject(point, loss, true, work).await }

    async fn inject<T>(&self, point: &Arc<Failpoint>, loss: Loss, writes_only: bool, work: impl Future<Output = T>) -> T {
        *self.fault.lock() = Some((Arc::clone(point), loss, writes_only));
        let answer = work.await;
        *self.fault.lock() = None;
        answer
    }

    pub fn losses(&self) -> &'static [(Fault, Loss)] { if self.cloud.is_near() { &Loss::EVERY } else { &[(Fault::LostReply, Loss::Closed), (Fault::LostRequest, Loss::Throttled)] } }

    pub fn misreads(&self) -> &'static [(Fault, Loss)] {
        const MISREADS: [(Fault, Loss); 3] = [(Fault::LostRequest, Loss::Closed), (Fault::LostRequest, Loss::Denied), (Fault::LostReply, Loss::Garbled)];
        if self.cloud.is_near() { &MISREADS } else { MISREADS.split_at(2).0 }
    }

    pub fn connections(&self) -> usize { self.connections.load(Ordering::Relaxed) }

    pub fn written(&self) -> usize { self.written.swap(0, Ordering::Relaxed) }

    pub async fn reset(&self) -> Outcome {
        self.cloud.reset().await?;
        self.written();
        Ok(())
    }

    fn serve(self: Arc<Self>, stream: impl rt::Read + rt::Write + Send + Unpin + 'static) -> BoxFuture<'static, ()> {
        let service = service_fn(move |request| Arc::clone(&self).respond(request));
        http1::Builder::new().serve_connection(stream, service).with_upgrades().map(drop).boxed()
    }

    async fn respond(self: Arc<Self>, request: Request<Incoming>) -> io::Result<Response<Full<Bytes>>> {
        if request.method() == Method::CONNECT {
            self.connections.fetch_add(1, Ordering::Relaxed);
            if !self.cloud.is_reached() {
                return Ok(reply(StatusCode::BAD_GATEWAY, "").map(Full::new));
            }
            let acceptor = self.acceptor(request.uri().host().unwrap_or_default().to_owned()).map_err(io::Error::other)?;
            drop(tokio::spawn(async move {
                if let Ok(tunnel) = hyper::upgrade::on(request).await
                    && let Ok(stream) = acceptor.accept(TokioIo::new(tunnel)).await
                {
                    self.serve(TokioIo::new(stream)).await;
                }
            }));
            return Ok(Response::default());
        }
        let (head, body) = request.into_parts();
        let whole = Request::from_parts(head, body.collect().await.map_err(io::Error::other)?.to_bytes());
        let is_write = self.cloud.writes(&whole);
        let fault = self.fault.lock().as_ref().filter(|(.., writes_only)| is_write || !writes_only).cloned();
        let answering = async {
            self.written.fetch_add(usize::from(is_write), Ordering::Relaxed);
            Ok::<_, Option<Reply>>(self.cloud.answer(whole).await)
        };
        let answer = match fault {
            None => answering.await,
            Some((point, loss, _)) => point.call(answering, || self.fault_response(loss)).await,
        };
        answer.or_else(|lost| lost.ok_or_else(|| io::ErrorKind::ConnectionAborted.into())).map(|answer| answer.map(Full::new))
    }

    fn fault_response(&self, loss: Loss) -> Option<Reply> {
        match loss {
            Loss::Closed => None,
            Loss::Garbled => Some(reply(StatusCode::OK, "<html>")),
            Loss::Denied => Some(self.cloud.refusal(StatusCode::FORBIDDEN)),
            Loss::Throttled => {
                let mut answer = self.cloud.refusal(StatusCode::TOO_MANY_REQUESTS);
                answer.headers_mut().insert(RETRY_AFTER, 0.into());
                Some(answer)
            }
        }
    }

    fn acceptor(&self, host: String) -> Result<TlsAcceptor, Box<dyn Error + Send + Sync>> {
        let key = KeyPair::generate()?;
        let mut leaf = CertificateParams::new([host.clone()])?;
        leaf.distinguished_name.push(DnType::CommonName, host);
        let certificate = leaf.signed_by(&key, &self.authority)?;
        let config = ServerConfig::builder_with_provider(Arc::new(aws_lc_rs::default_provider()))
            .with_safe_default_protocol_versions()?
            .with_no_client_auth()
            .with_single_cert(vec![certificate.der().clone()], PrivateKeyDer::try_from(key.serialize_der())?)?;
        Ok(TlsAcceptor::from(Arc::new(config)))
    }
}

// --- [RESPONSES]

#[derive(Debug)]
pub struct Answers(pub fn(&Request<Bytes>) -> Option<Value>);

#[async_trait]
impl Cloud for Answers {
    async fn answer(&self, request: Request<Bytes>) -> Reply {
        match (self.0)(&request) {
            None => reply(StatusCode::NOT_FOUND, "{}"),
            Some(Value::String(text)) => reply(StatusCode::OK, text),
            Some(body) => reply(StatusCode::OK, body.to_string()),
        }
    }
}

#[derive(Debug)]
pub struct Suppliers<const COUNT: usize>(pub [(&'static str, Box<dyn Cloud>); COUNT]);

#[async_trait]
impl<const COUNT: usize> Cloud for Suppliers<COUNT> {
    async fn answer(&self, request: Request<Bytes>) -> Reply {
        let host = request.headers().get(HOST).and_then(|host| host.to_str().ok()).unwrap_or_default();
        match self.0.iter().find(|(domain, _)| host.ends_with(domain)) {
            Some((_, cloud)) => cloud.answer(request).await,
            None => reply(StatusCode::NOT_FOUND, "{}"),
        }
    }

    async fn reset(&self) -> Outcome {
        for (_, cloud) in &self.0 {
            cloud.reset().await?;
        }
        Ok(())
    }
}

#[derive(Debug)]
pub struct Unplugged;

#[async_trait]
impl Cloud for Unplugged {
    async fn answer(&self, _: Request<Bytes>) -> Reply { reply(StatusCode::NOT_FOUND, "") }

    fn is_reached(&self) -> bool { false }
}

#[derive(derive_more::Debug)]
pub struct Interposed<Under> {
    cloud: Under,
    times: usize,
    left: AtomicUsize,
    #[debug(skip)]
    step: Step,
}

enum Step {
    Answer(Box<dyn Fn(&Request<Bytes>) -> Option<Reply> + Send + Sync>),
    Rival(Box<dyn Fn(&Request<Bytes>) -> Option<Request<Bytes>> + Send + Sync>),
    Alteration(Box<dyn Fn(&Request<Bytes>, Reply) -> Reply + Send + Sync>),
}

#[async_trait]
impl<Under: Cloud> Cloud for Interposed<Under> {
    async fn answer(&self, request: Request<Bytes>) -> Reply {
        let is_due = || self.left.try_update(Ordering::Relaxed, Ordering::Relaxed, |left| left.checked_sub(1)).is_ok();
        match &self.step {
            Step::Answer(answer) => match answer(&request).filter(|_| is_due()) {
                Some(answer) => answer,
                None => self.cloud.answer(request).await,
            },
            Step::Rival(rival) => {
                if let Some(rival) = rival(&request).filter(|_| is_due()) {
                    self.cloud.answer(rival).await;
                }
                self.cloud.answer(request).await
            }
            Step::Alteration(alter) => alter(&request, self.cloud.answer(request.clone()).await),
        }
    }

    async fn reset(&self) -> Outcome {
        self.left.store(self.times, Ordering::Relaxed);
        self.cloud.reset().await
    }

    fn is_near(&self) -> bool { self.cloud.is_near() }

    fn is_reached(&self) -> bool { self.cloud.is_reached() }

    fn refusal(&self, status: StatusCode) -> Reply { self.cloud.refusal(status) }

    fn writes(&self, request: &Request<Bytes>) -> bool { self.cloud.writes(request) }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub fn reply(status: StatusCode, body: impl Into<Bytes>) -> Reply {
    let mut answer = Response::new(body.into());
    *answer.status_mut() = status;
    answer
}

pub(crate) fn is_read(request: &Request<Bytes>) -> bool {
    let is_query = ["Action=Describe", "Action=Get"].iter().any(|action| request.body().starts_with(action.as_bytes()));
    let is_action = ["/providers/", "/locations/"].iter().all(|part| request.uri().path().contains(part));
    let operation = request.headers().get("x-amz-target").and_then(|target| Some(target.to_str().ok()?.split_once('.')?.1));
    request.method() == Method::GET || request.method() == Method::POST && is_action || is_query || operation.is_some_and(|operation| ["Get", "List"].iter().any(|verb| operation.starts_with(verb)))
}

pub fn online(cloud: impl Cloud + 'static, run: impl AsyncFnOnce(&Internet) -> Outcome) -> Outcome { connected(cloud, |internet, runtime| runtime.block_on(run(internet))) }

pub fn connected(cloud: impl Cloud + 'static, run: impl FnOnce(&Internet, &Runtime) -> Outcome) -> Outcome {
    let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0))?;
    listener.set_nonblocking(true)?;
    let mut issuer = CertificateParams::default();
    issuer.is_ca = IsCa::Ca(BasicConstraints::Unconstrained);
    let authority = CertifiedIssuer::self_signed(issuer, KeyPair::generate()?)?;
    let mut trusted = NamedTempFile::new()?;
    trusted.write_all(authority.pem().as_bytes())?;
    let (address, sockets) = (format!("http://{}", listener.local_addr()?), TempDir::new_in("/tmp")?);
    let socket = sockets.path().join("supplier.sock");
    let variables =
        [("https_proxy", Some(OsString::from(&address))), ("HTTPS_PROXY", Some(OsString::from(&address))), ("SSL_CERT_FILE", Some(trusted.path().into())), ("NO_PROXY", None), ("no_proxy", None)];
    let is_near = cloud.is_near();
    let internet = Arc::new(Internet { cloud: Box::new(cloud), authority, fault: Mutex::default(), connections: AtomicUsize::new(0), written: AtomicUsize::new(0), address, socket });
    temp_env::with_vars(variables, || {
        let runtime = Builder::new_current_thread().enable_all().start_paused(is_near).build()?;
        runtime.block_on(async {
            let (listener, local) = (tokio::net::TcpListener::from_std(listener)?, UnixListener::bind(&internet.socket)?);
            let [server, neighbor] = [&internet; 2].map(Arc::clone);
            drop(tokio::spawn(async move {
                while let Ok((stream, _)) = listener.accept().await
                    && stream.set_nodelay(true).is_ok()
                {
                    drop(tokio::spawn(Arc::clone(&server).serve(TokioIo::new(stream))));
                }
            }));
            drop(tokio::spawn(async move {
                while let Ok((stream, _)) = local.accept().await {
                    drop(tokio::spawn(Arc::clone(&neighbor).serve(TokioIo::new(stream))));
                }
            }));
            drop(tokio::spawn(async move {
                while is_near && spawn_blocking(|| thread::sleep(CLOCK_TICK)).await.is_ok() {
                    advance(CLOCK_TICK * 1_000).await;
                }
            }));
            internet.reset().await
        })?;
        run(&internet, &runtime)
    })
}
