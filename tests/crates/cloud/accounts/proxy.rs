use core::sync::atomic::{AtomicUsize, Ordering};
use core::time::Duration;
use core::{error::Error, fmt::Debug, future::ready, net::Ipv4Addr};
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
use tokio::net::{TcpStream, UnixListener};
use tokio::runtime::{Builder, Runtime};
use tokio::{task::spawn_blocking, time::advance};
use tokio_rustls::{TlsAcceptor, rustls::ServerConfig, rustls::crypto::aws_lc_rs, rustls::pki_types::PrivateKeyDer};
use zirbana_faults::{Failpoint, Fault, sweep, wire};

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

    fn refusal(&self, status: StatusCode) -> Reply { reply(status, "{}") }

    fn writes(&self, request: &Request<Bytes>) -> bool { !is_read(request) }

    fn interposed(self, times: usize, step: impl for<'call> Fn(&'call Self, &'call Request<Bytes>) -> Option<BoxFuture<'call, Reply>> + Send + Sync + 'static) -> Interposed<Self>
    where Self: Sized {
        Interposed { is_near: self.is_near(), cloud: self, times, left: AtomicUsize::new(times), step: Box::new(step) }
    }

    fn answering(self, times: usize, answer: impl Fn(&Request<Bytes>) -> Option<Reply> + Send + Sync + 'static) -> Interposed<Self>
    where Self: Sized {
        self.interposed(times, move |_, request| Some(ready(answer(request)?).boxed()))
    }

    fn preceded(self, times: usize, rival: impl Fn(&Request<Bytes>) -> Option<Request<Bytes>> + Send + Sync + 'static) -> Interposed<Self>
    where Self: Sized {
        self.interposed(times, move |cloud, request| {
            let rival = rival(request)?;
            let answered = async move {
                cloud.answer(rival).await;
                cloud.answer(request.clone()).await
            };
            Some(answered.boxed())
        })
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, derive_more::Display)]
pub enum Loss {
    Closed,
    Garbled,
    Throttled,
    Denied,
}

// --- [PROXY]

struct Interposition {
    point: Arc<Failpoint>,
    loss: Loss,
    selects: Box<dyn Fn(&dyn Cloud, &Request<Bytes>) -> bool + Send + Sync>,
}

#[derive(derive_more::Debug)]
pub struct Internet {
    cloud: Box<dyn Cloud>,
    #[debug(skip)]
    authority: CertifiedIssuer<'static, KeyPair>,
    #[debug(skip)]
    fault: Mutex<Option<Interposition>>,
    connections: AtomicUsize,
    written: AtomicUsize,
    #[debug(skip)]
    standing: Mutex<Vec<Bytes>>,
    pub address: String,
    pub socket: PathBuf,
}

impl Internet {
    pub async fn losing<T>(&self, point: &Arc<Failpoint>, loss: Loss, work: impl Future<Output = T>) -> T { self.inject(point, loss, |_, _| true, work).await }

    pub async fn losing_writes<T>(&self, point: &Arc<Failpoint>, loss: Loss, work: impl Future<Output = T>) -> T { self.inject(point, loss, |cloud, request| cloud.writes(request), work).await }

    pub async fn losing_those<T>(&self, is_selected: impl Fn(&Request<Bytes>) -> bool + Send + Sync + 'static, point: &Arc<Failpoint>, loss: Loss, work: impl Future<Output = T>) -> T {
        self.inject(point, loss, move |_, request| is_selected(request), work).await
    }

    pub async fn sweep(&self, trial: impl AsyncFn(&Injection<'_>) -> Outcome) -> Outcome {
        let losses: &[_] = if self.cloud.is_near() {
            &[(Fault::LostReply, Loss::Closed), (Fault::LostReply, Loss::Garbled), (Fault::LostRequest, Loss::Closed), (Fault::LostRequest, Loss::Throttled), (Fault::LostRequest, Loss::Denied)]
        } else {
            &[(Fault::LostReply, Loss::Closed), (Fault::LostRequest, Loss::Denied)]
        };
        for &(fault, loss) in losses {
            swept(fault, async |point| trial(&Injection { internet: self, point, loss }).await).await?;
        }
        Ok(())
    }

    async fn inject<T>(&self, point: &Arc<Failpoint>, loss: Loss, selects: impl Fn(&dyn Cloud, &Request<Bytes>) -> bool + Send + Sync + 'static, work: impl Future<Output = T>) -> T {
        *self.fault.lock() = Some(Interposition { point: Arc::clone(point), loss, selects: Box::new(selects) });
        let answer = work.await;
        *self.fault.lock() = None;
        answer
    }

    pub fn connections(&self) -> usize { self.connections.load(Ordering::Relaxed) }

    pub fn written(&self) -> usize {
        self.standing.lock().clear();
        self.written.swap(0, Ordering::Relaxed)
    }

    pub fn standing(&self) -> usize { self.standing.lock().len() }

    fn note(&self, removed: Option<&str>, answer: &Reply) {
        let mut standing = self.standing.lock();
        let made = removed.filter(|_| answer.status().is_success()).and_then(|id| standing.iter().position(|made| String::from_utf8_lossy(made).contains(id)));
        if made.and_then(|made| standing.try_remove(made)).is_none() {
            standing.push(answer.body().clone());
        }
    }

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
        let (is_write, removed) = (self.cloud.writes(&whole), removal(&whole));
        let fault = self.fault.lock().as_ref().filter(|fault| (fault.selects)(&*self.cloud, &whole)).map(|fault| (Arc::clone(&fault.point), fault.loss));
        let answering = async {
            self.written.fetch_add(usize::from(is_write), Ordering::Relaxed);
            let answer = self.cloud.answer(whole).await;
            if is_write {
                self.note(removed.as_deref(), &answer);
            }
            Ok::<_, Option<Reply>>(answer)
        };
        let answer = match fault {
            None => answering.await,
            Some((point, loss)) => point.call(answering, || self.fault_response(loss)).await,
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

#[derive(Debug, derive_more::Display)]
#[display("{point} {loss}")]
pub struct Injection<'internet> {
    internet: &'internet Internet,
    point: &'internet Arc<Failpoint>,
    pub loss: Loss,
}

impl Injection<'_> {
    pub async fn during<T>(&self, work: impl Future<Output = T>) -> T { self.internet.losing(self.point, self.loss, work).await }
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

    fn is_near(&self) -> bool { self.0.iter().all(|(_, cloud)| cloud.is_near()) }
}

#[derive(derive_more::Debug)]
pub struct Interposed<Under> {
    is_near: bool,
    cloud: Under,
    times: usize,
    left: AtomicUsize,
    #[debug(skip)]
    step: Box<dyn for<'call> Fn(&'call Under, &'call Request<Bytes>) -> Option<BoxFuture<'call, Reply>> + Send + Sync>,
}

impl<Under> Interposed<Under> {
    pub fn in_real_time(self) -> Self { Self { is_near: false, ..self } }
}

#[async_trait]
impl<Under: Cloud> Cloud for Interposed<Under> {
    async fn answer(&self, request: Request<Bytes>) -> Reply {
        let is_due = || self.left.try_update(Ordering::Relaxed, Ordering::Relaxed, |left| left.checked_sub(1)).is_ok();
        let interposed = (self.step)(&self.cloud, &request).filter(|_| is_due());
        interposed.unwrap_or_else(|| self.cloud.answer(request.clone())).await
    }

    async fn reset(&self) -> Outcome {
        self.left.store(self.times, Ordering::Relaxed);
        self.cloud.reset().await
    }

    fn is_near(&self) -> bool { self.is_near }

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
    let path = request.uri().path();
    let is_action = ["/providers/", "/locations/"].iter().all(|part| path.contains(part)) || path.ends_with("/validate");
    let operation = request.headers().get("x-amz-target").and_then(|target| Some(target.to_str().ok()?.split_once('.')?.1));
    request.method() == Method::GET || request.method() == Method::POST && is_action || is_query || operation.is_some_and(|operation| ["Get", "List"].iter().any(|verb| operation.starts_with(verb)))
}

fn removal(request: &Request<Bytes>) -> Option<String> {
    let body = String::from_utf8_lossy(request.body());
    let is_query = ["Action=Delete", "Action=Release"].iter().any(|action| body.starts_with(action));
    let named = || body.split('&').filter_map(|field| field.split_once('=')).find_map(|(name, id)| name.ends_with("Id").then_some(id));
    let target = if is_query { named() } else { request.uri().path().rsplit('/').next().filter(|_| *request.method() == Method::DELETE) };
    target.filter(|id| !id.is_empty()).map(str::to_owned)
}

pub async fn swept(fault: Fault, run: impl AsyncFn(&Arc<Failpoint>) -> Outcome) -> Outcome { sweep(fault, 1, run).await.map_err(|broken| broken.to_string().into()) }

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
    let internet =
        Arc::new(Internet { cloud: Box::new(cloud), authority, fault: Mutex::default(), connections: AtomicUsize::new(0), written: AtomicUsize::new(0), standing: Mutex::default(), address, socket });
    temp_env::with_vars(variables, || {
        let runtime = Builder::new_current_thread().enable_all().start_paused(is_near).build()?;
        runtime.block_on(async {
            let (listener, local) = (tokio::net::TcpListener::from_std(listener)?, UnixListener::bind(&internet.socket)?);
            let [server, neighbor] = [&internet; 2].map(Arc::clone);
            let accept = move |stream: TcpStream| {
                drop(stream.set_nodelay(true));
                Arc::clone(&server).serve(TokioIo::new(stream))
            };
            drop(tokio::spawn(wire::serve(listener, accept)));
            drop(tokio::spawn(wire::serve(local, move |stream| Arc::clone(&neighbor).serve(TokioIo::new(stream)))));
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
