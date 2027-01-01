#![feature(nonpoison_mutex, sync_nonpoison)]

use core::error::Error;
use std::io::Read;

use serde_json::Value;
use zirbana_registry::{Client, PinnedImage, RegistryError};

// --- [MODULES] -------------------------------------------------------------------------

mod client;
mod credentials;
mod host;
mod platforms;

// --- [TYPES] ---------------------------------------------------------------------------

type Outcome<T> = Result<T, Box<dyn Error>>;

// --- [OPERATIONS] ----------------------------------------------------------------------

async fn program(client: &Client, image: &PinnedImage) -> Result<String, RegistryError> {
    let read = client.unpack(image, |_: &Value, mut layers| {
        let mut text = String::new();
        layers.iter_mut().try_for_each(|files| files.entries()?.try_for_each(|entry| entry?.read_to_string(&mut text).map(drop))).map(|()| text)
    });
    Ok(read.await?.1)
}
