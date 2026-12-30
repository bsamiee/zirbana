use core::marker::PhantomData;

use crate::connections::{Queue, QueueReceiver, QueueSender};
use crate::message::Channel;
use crate::reading::{Rejection, Resource, Value, Variables, record};

// --- [TYPES] ---------------------------------------------------------------------------

// --- [RESOURCES]

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Request {
    pub key: &'static str,
    pub declaration: &'static str,
    pub local: Option<&'static str>,
}

pub trait QueueSide {
    type Queue;
}

impl QueueSide for QueueSender {
    type Queue = Queue;
}

impl QueueSide for QueueReceiver {
    type Queue = Queue;
}

impl<Connection: QueueSide, Message> QueueSide for Channel<Connection, Message> {
    type Queue = Channel<Connection::Queue, Message>;
}

// --- [APPS]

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

impl<T> Clone for AppProcess<T> {
    fn clone(&self) -> Self {
        *self
    }
}

impl<T> Copy for AppProcess<T> {}

impl<T> AppProcess<T> {
    #[must_use]
    pub const fn new(app: &'static str, name: &'static str) -> Self {
        Self {
            app,
            name,
            value: PhantomData,
        }
    }
}

// --- [ORIGIN]

record! {
    pub struct Origin {
        process: String = "PROCESS",
        release: String = "RELEASE",
        replica: Option<String> = "REPLICA",
    }
}

pub const ORIGIN: Resource<Origin> = Resource::new("zirbana", "ZIRBANA");

// --- [OPERATIONS] ----------------------------------------------------------------------

impl<T> Resource<T> {
    #[must_use]
    pub const fn with_request(self, request: Request) -> Resource<T, Request> {
        Resource {
            app: self.app,
            variable: self.variable,
            request,
            value: PhantomData,
        }
    }
}

impl<T: QueueSide> Resource<T, Request> {
    #[must_use]
    pub const fn queue(self) -> Resource<T::Queue, Request> {
        Resource {
            app: self.app,
            variable: self.variable,
            request: self.request,
            value: PhantomData,
        }
    }
}

impl Value for () {
    fn read(_: &mut Variables<'_>) -> Result<Self, Rejection> {
        Ok(())
    }
}
