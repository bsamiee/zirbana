#![feature(default_field_values, nonpoison_mutex, sync_nonpoison)]

use core::error::Error;

mod alerts;
mod objectives;
mod probes;
mod storage;

type Failure = Box<dyn Error + Send + Sync>;
