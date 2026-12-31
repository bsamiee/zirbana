use core::net::SocketAddr;
use std::collections::VecDeque;
use std::io::{self, BufRead, BufReader, Read, Write};
use std::{net::TcpListener, thread};

use async_trait::async_trait;
use reqwest::{Url, redirect::Policy};
use serde_json::Value;
use tokio::sync::Mutex;
use zirbana_accounts::{Provider, http::Client};
use zirbana_accounts_tests::{Bytes, Cloud, Outcome, Reply, Request, reply};

// --- [FIXTURES] ------------------------------------------------------------------------

#[derive(Debug)]
pub(crate) struct InTurn(Mutex<VecDeque<(u16, Value)>>);

impl InTurn {
    pub(crate) fn new(answers: impl IntoIterator<Item = (u16, Value)>) -> Self { Self(Mutex::new(answers.into_iter().collect())) }
}

#[async_trait]
impl Cloud for InTurn {
    async fn answer(&self, _: Request<Bytes>) -> Reply {
        let (status, body) = self.0.lock().await.pop_front().unwrap_or((500, Value::Null));
        reply(status.try_into().unwrap_or_default(), if body.is_null() { String::new() } else { body.to_string() })
    }
}

pub(crate) fn client(address: SocketAddr) -> Outcome<Client> {
    let http = reqwest::Client::builder().redirect(Policy::none()).build()?;
    Ok(Client::new(Provider::Digitalocean, http, Url::parse(&format!("http://{address}/v2/"))?)?)
}

pub(crate) fn unreachable() -> Outcome<Client> { client(SocketAddr::from(([127, 0, 0, 1], 0))) }

pub(crate) fn serve(answers: impl IntoIterator<Item = String> + Send + 'static) -> Outcome<(Client, impl FnOnce() -> Outcome<usize>)> {
    let listener = TcpListener::bind("127.0.0.1:0")?;
    let client = client(listener.local_addr()?)?;
    let server = thread::spawn(move || -> io::Result<usize> {
        answers.into_iter().try_fold(0, |count, answer| {
            let (mut stream, _) = listener.accept()?;
            let mut request = BufReader::new(&stream);
            let head = request.by_ref().lines().map_while(Result::ok).take_while(|line| !line.is_empty()).collect::<Vec<_>>();
            let length = head.iter().find_map(|line| line.to_ascii_lowercase().strip_prefix("content-length: ")?.parse().ok()).unwrap_or_default();
            io::copy(&mut request.take(length), &mut io::sink())?;
            stream.write_all(answer.as_bytes())?;
            Ok(count + 1)
        })
    });
    Ok((client, move || -> Outcome<usize> { Ok(server.join().map_err(|_| "loopback server stopped")??) }))
}

pub(crate) fn answer(status: &str, body: &str) -> String { format!("HTTP/1.1 {status}\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{body}", body.len()) }
