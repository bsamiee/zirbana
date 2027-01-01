use core::marker::PhantomData;
use std::ffi::OsString;

use crate::connections::{Queue, QueueReceiver, QueueSender};
use crate::message::Channel;
use crate::reading::{Fault, Resource, Value, record};

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Request {
    pub key: &'static str,
    pub declaration: &'static str,
    pub local: Option<&'static str>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct App {
    pub name: &'static str,
}

#[derive(Debug)]
pub struct AppProcess<T> {
    pub app: &'static str,
    pub name: &'static str,
    value: PhantomData<fn() -> T>,
}

impl<T> AppProcess<T> {
    pub const fn new(app: &'static str, name: &'static str) -> Self {
        Self {
            app,
            name,
            value: PhantomData,
        }
    }
}

impl<T> Clone for AppProcess<T> {
    fn clone(&self) -> Self {
        *self
    }
}

impl<T> Copy for AppProcess<T> {}

record! {
    pub struct Origin {
        process: String = "PROCESS",
        release: String = "RELEASE",
        replica: Option<String> = "REPLICA",
    }
}

// --- [VALUES] --------------------------------------------------------------------------

pub const ORIGIN: Resource<Origin> = Resource::new("zirbana", "ZIRBANA");

// --- [OPERATIONS] ----------------------------------------------------------------------

impl<T> Resource<T> {
    pub const fn with_request(self, request: Request) -> Resource<T, Request> {
        Resource {
            app: self.app,
            variable: self.variable,
            request,
            value: PhantomData,
        }
    }
}

macro_rules! queues {
    ($($side:ty $(, $message:ident)? => $queue:ty;)+) => {$(
        impl$(<$message>)? Resource<$side, Request> {
            pub const fn queue(self) -> Resource<$queue, Request> {
                Resource::new(self.app, self.variable).with_request(self.request)
            }
        }
    )+};
}

queues! {
    QueueSender => Queue;
    QueueReceiver => Queue;
    Channel<QueueSender, Message>, Message => Channel<Queue, Message>;
    Channel<QueueReceiver, Message>, Message => Channel<Queue, Message>;
}

impl Value for () {
    fn read(_: &mut dyn FnMut(&str) -> Option<OsString>, _: &str) -> Result<Self, Vec<Fault>> {
        Ok(())
    }
}
