#![feature(default_field_values)]

use core::error::Error;

mod alerts;
mod objectives;
mod probes;
mod storage;

type Failure = Box<dyn Error + Send + Sync>;
