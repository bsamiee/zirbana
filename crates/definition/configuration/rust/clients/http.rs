use core::marker::PhantomData;
use core::{fmt, mem, result};
use std::io;

use reqwest::header::{ACCEPT, CONTENT_TYPE, COOKIE, HeaderMap};
use reqwest::{Certificate, RequestBuilder, Response, redirect};
use serde::{Serialize, de::DeserializeOwned};
use serde_json::Value;

use super::{Answer, CallError, Cause, Process, Result, authority};

// --- [TYPES] ---------------------------------------------------------------------------

// --- [CONNECTIONS]

#[derive(Clone)]
pub struct Connection {
    http: reqwest::Client,
    url: String,
    headers: HeaderMap,
}

impl Connection {
    pub fn new(process: &Process) -> io::Result<Self> {
        let builder = reqwest::Client::builder().redirect(redirect::Policy::none());
        let builder = match authority::read(process, Certificate::from_pem_bundle)? {
            Some(certificates) => builder.tls_certs_only(certificates),
            None => builder,
        };
        let http = builder.build().map_err(io::Error::other)?;
        Ok(Self::with_http(http, process))
    }

    pub fn with_http(http: reqwest::Client, process: &Process) -> Self {
        Self { http, url: process.url.clone(), headers: HeaderMap::new() }
    }

    pub fn with_headers(&self, headers: HeaderMap) -> Self {
        let mut connection = self.clone();
        connection.headers.extend(headers);
        connection
    }

    pub fn request(&self, method: &str, path: &str) -> result::Result<Request<'_>, Cause> {
        Ok(Request {
            headers: &self.headers,
            message: self.http.request(method.parse()?, &self.url),
            path: path.to_owned(),
            query: Vec::new(),
            cookies: Vec::new(),
        })
    }
}

impl fmt::Debug for Connection {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.debug_struct("Connection").field("url", &self.url).finish_non_exhaustive()
    }
}

// --- [ENCODING]

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Style {
    Delimited,
    Exploded,
    Verbatim,
    Json,
}

// --- [REQUESTS]

#[must_use = "`send` makes the call"]
pub struct Request<'call> {
    headers: &'call HeaderMap,
    message: RequestBuilder,
    path: String,
    query: Vec<String>,
    cookies: Vec<String>,
}

impl Request<'_> {
    pub(super) fn with(self, write: impl FnOnce(RequestBuilder) -> RequestBuilder) -> Self {
        Self { message: write(self.message), ..self }
    }

    // --- [PARAMETERS]

    pub fn path(
        self,
        name: &str,
        style: Style,
        value: &impl Serialize,
    ) -> result::Result<Self, Cause> {
        let text = joined(style, value, escaped)?.unwrap_or_default();
        let place = format!("{{{name}}}");
        let segments = self.path.split('/').map(|segment| {
            let filled = segment.replace(&place, &text);
            match filled.as_str() {
                "" | "." | ".." if filled != segment => {
                    Err(format!("`{name}` is {text:?}, which would call another address"))
                }
                _ => Ok(filled),
            }
        });
        let path = segments.collect::<result::Result<Vec<_>, _>>()?.join("/");
        Ok(Self { path, ..self })
    }

    pub fn query(
        mut self,
        name: &str,
        style: Style,
        value: &impl Serialize,
    ) -> result::Result<Self, Cause> {
        let name = escaped(name);
        match style {
            Style::Exploded => self.query.extend(members(style, value)?.iter().map(|(key, text)| {
                let key = key.as_ref().map_or_else(|| name.clone(), escaped);
                format!("{key}={}", escaped(text))
            })),
            Style::Delimited | Style::Verbatim | Style::Json => {
                let text = joined(style, value, escaped)?;
                self.query.extend(text.map(|text| format!("{name}={text}")));
            }
        }
        Ok(self)
    }

    pub fn header(
        self,
        name: &str,
        style: Style,
        value: &impl Serialize,
    ) -> result::Result<Self, Cause> {
        Ok(match joined(style, value, str::to_owned)? {
            Some(text) => self.with(|message| message.header(name, text)),
            None => self,
        })
    }

    pub fn cookie(
        mut self,
        name: &str,
        style: Style,
        value: &impl Serialize,
    ) -> result::Result<Self, Cause> {
        let text = joined(style, value, |part| match style {
            Style::Verbatim => part.to_owned(),
            Style::Delimited | Style::Exploded | Style::Json => escaped(part),
        })?;
        self.cookies.extend(text.map(|text| format!("{name}={text}")));
        Ok(self)
    }

    // --- [CONTENT]

    pub fn json(self, media_type: &str, body: &impl Serialize) -> result::Result<Self, Cause> {
        self.body(media_type, serde_json::to_vec(body)?)
    }

    pub fn form<const FIELDS: usize>(
        self,
        fields: [(&str, Vec<Vec<u8>>); FIELDS],
    ) -> result::Result<Self, Cause> {
        let pairs = fields.iter().flat_map(|(name, values)| {
            values.iter().map(move |value| format!("{}={}", escaped(*name), escaped(value)))
        });
        let pairs = pairs.collect::<Vec<_>>().join("&");
        self.body("application/x-www-form-urlencoded", pairs)
    }

    pub fn body(
        self,
        media_type: &str,
        body: impl Into<reqwest::Body>,
    ) -> result::Result<Self, Cause> {
        Ok(self.with(|message| message.header(CONTENT_TYPE, media_type).body(body)))
    }

    pub fn optional<T>(
        self,
        value: Option<T>,
        write: impl FnOnce(Self, T) -> result::Result<Self, Cause>,
    ) -> result::Result<Self, Cause> {
        match value {
            Some(value) => write(self, value),
            None => Ok(self),
        }
    }

    // --- [CALLS]

    pub fn accept(self, media_types: &str) -> Self {
        self.with(|message| message.header(ACCEPT, media_types))
    }

    pub async fn send<F>(self) -> Result<Reply<F>, F> {
        let Self { headers, message, path, query, cookies } = self;
        let message = match cookies.as_slice() {
            [] => message,
            cookies => message.header(COOKIE, cookies.join("; ")),
        };
        let (http, request) = message.headers(headers.clone()).build_split();
        let mut request = request.map_err(Cause::from)?;
        let url = request.url_mut();
        url.set_path(&format!("{}{path}", url.path().trim_end_matches('/')));
        url.set_query((!query.is_empty()).then(|| query.join("&")).as_deref());
        match http.execute(request).await {
            Ok(response) => Ok(Reply { response, failure: PhantomData }),
            Err(error) if error.is_builder() => Err(CallError::Request(error.into())),
            Err(error) => Err(CallError::Transport(error)),
        }
    }
}

// --- [ANSWERS]

pub struct Reply<F> {
    pub response: Response,
    failure: PhantomData<fn() -> F>,
}

impl<F> Reply<F> {
    async fn stating(self, is_expected: impl FnOnce(&str) -> bool) -> Result<Self, F> {
        let stated = self.response.headers().get(CONTENT_TYPE).map(|stated| stated.as_bytes());
        if is_expected(&essence(&String::from_utf8_lossy(stated.unwrap_or_default()))) {
            Ok(self)
        } else {
            Err(self.unexpected().await)
        }
    }

    pub async fn streamed(self, media_type: &str) -> Result<Response, F> {
        let reply = self.stating(|stated| stated == essence(media_type)).await?;
        Ok(reply.response)
    }

    pub async fn json<T: DeserializeOwned>(self) -> Result<T, F> {
        let is_json = |stated: &str| {
            stated.is_empty() || ["/json", "+json"].iter().any(|end| stated.ends_with(end))
        };
        let reply = self.stating(is_json).await?;
        reply.read(|body| Ok(serde_json::from_slice(body)?)).await
    }

    pub async fn text(self) -> Result<String, F> {
        self.read(|body| Ok(core::str::from_utf8(body)?.to_owned())).await
    }

    pub async fn bytes(self) -> Result<Vec<u8>, F> {
        self.whole().await.map(|answer| answer.body)
    }

    pub async fn unexpected(self) -> CallError<F> {
        match self.whole().await {
            Ok(answer) => CallError::Unexpected { answer: Box::new(answer), source: None },
            Err(error) => error,
        }
    }

    async fn read<T>(
        self,
        decode: impl FnOnce(&[u8]) -> result::Result<T, Cause>,
    ) -> Result<T, F> {
        let answer = self.whole().await?;
        decode(&answer.body).map_err(|source| CallError::Unexpected {
            answer: Box::new(answer),
            source: Some(source),
        })
    }

    async fn whole(self) -> Result<Answer, F> {
        let Self { mut response, .. } = self;
        let (status, headers) = (response.status(), mem::take(response.headers_mut()));
        let body = response.bytes().await.map_err(CallError::Transport)?;
        Ok(Answer { status, headers, body: body.into() })
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub fn contents(values: impl IntoIterator<Item: AsRef<[u8]>>) -> Vec<Vec<u8>> {
    values.into_iter().map(|value| value.as_ref().to_vec()).collect()
}

pub fn texts<Content>(
    style: Style,
    values: impl IntoIterator<Item: Serialize>,
    write: fn(String) -> Content,
) -> result::Result<Vec<Content>, Cause> {
    let texts = values.into_iter().map(serde_json::to_value);
    let texts = texts.map(|value| value.map(|value| text(style, value)));
    let texts = texts.filter_map(result::Result::transpose);
    texts.map(|text| text.map(write).map_err(Cause::from)).collect()
}

fn members(
    style: Style,
    value: &impl Serialize,
) -> serde_json::Result<Vec<(Option<String>, String)>> {
    let members = match serde_json::to_value(value)? {
        value if style == Style::Json => vec![(None, value)],
        Value::Array(items) => items.into_iter().map(|item| (None, item)).collect(),
        Value::Object(fields) => {
            fields.into_iter().map(|(key, value)| (Some(key), value)).collect()
        }
        value => vec![(None, value)],
    };
    Ok(members.into_iter().filter_map(|(key, value)| Some((key, text(style, value)?))).collect())
}

fn joined(
    style: Style,
    value: &impl Serialize,
    write: impl Fn(&str) -> String,
) -> serde_json::Result<Option<String>> {
    let separator = if style == Style::Exploded { "=" } else { "," };
    let members = members(style, value)?.into_iter().map(|(key, text)| match key {
        Some(key) => [write(&key), write(&text)].join(separator),
        None => write(&text),
    });
    Ok(members.reduce(|joined, member| format!("{joined},{member}")))
}

fn text(style: Style, value: Value) -> Option<String> {
    match value {
        Value::Null => None,
        Value::String(text) if style != Style::Json => Some(text),
        value => Some(value.to_string()),
    }
}

fn escaped<Text: AsRef<[u8]> + ?Sized>(text: &Text) -> String {
    let letters = text.as_ref().iter().map(|&byte| match byte {
        b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'.' | b'_' | b'~' => {
            char::from(byte).to_string()
        }
        _ => format!("%{byte:02X}"),
    });
    letters.collect()
}

fn essence(media_type: &str) -> String {
    media_type.split(';').next().unwrap_or_default().trim().to_ascii_lowercase()
}
