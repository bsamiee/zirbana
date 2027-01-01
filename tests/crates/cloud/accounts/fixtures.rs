use core::net::SocketAddr;
use std::collections::VecDeque;
use std::io::{self, BufRead, BufReader, Read, Write};
use std::{net::TcpListener, sync::nonpoison::Mutex, thread};

use reqwest::{Url, redirect::Policy};
use serde_json::Value;
use zirbana_accounts::{Provider, ProviderError, http::Client};
use zirbana_accounts_tests::{Answers, Cloud, Outcome, reply};

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(crate) fn in_turn(answers: impl IntoIterator<Item = (u16, Value)>) -> impl Cloud + 'static {
    let left = Mutex::new(answers.into_iter().collect::<VecDeque<_>>());
    Answers(|_| None).answering(usize::MAX, move |_| {
        let (status, body) = left.lock().pop_front().unwrap_or((500, Value::Null));
        Some(reply(status.try_into().unwrap_or_default(), if body.is_null() { String::new() } else { body.to_string() }))
    })
}

pub(crate) fn unreachable() -> Result<Client, ProviderError> { client(SocketAddr::from(([127, 0, 0, 1], 0))) }

pub(crate) fn serve(answers: impl IntoIterator<Item = String> + Send + 'static) -> Outcome<(Client, impl FnOnce() -> Outcome)> {
    let listener = TcpListener::bind("127.0.0.1:0")?;
    let client = client(listener.local_addr()?)?;
    let server = thread::spawn(move || {
        answers.into_iter().try_for_each(|answer| {
            let (mut stream, _) = listener.accept()?;
            let mut request = BufReader::new(&stream);
            let head = request.by_ref().lines().map_while(Result::ok).take_while(|line| !line.is_empty()).collect::<Vec<_>>();
            let length = head.iter().find_map(|line| line.to_ascii_lowercase().strip_prefix("content-length: ")?.parse().ok()).unwrap_or_default();
            io::copy(&mut request.take(length), &mut io::sink())?;
            stream.write_all(answer.as_bytes())
        })
    });
    Ok((client, move || Ok(server.join().map_err(|_| "loopback server stopped")??)))
}

pub(crate) fn answer(head: &str, body: &str) -> String { format!("HTTP/1.1 {head}\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{body}", body.len()) }

fn client(address: SocketAddr) -> Result<Client, ProviderError> {
    let http = reqwest::Client::builder().redirect(Policy::none()).build().map_err(ProviderError::sdk(Provider::Digitalocean, "open a client"))?;
    let endpoint = Url::parse(&format!("http://{address}/v2/")).map_err(ProviderError::sdk(Provider::Digitalocean, "address the API"))?;
    Client::new(Provider::Digitalocean, http, endpoint)
}
