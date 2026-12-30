use core::{fmt, marker::PhantomData, ops::Deref};

use crate::reading::{Rejection, Value, Variables};

// --- [TYPES] ---------------------------------------------------------------------------

pub trait Message {
    const SCHEMA: &'static str;
}

pub struct Channel<Connection, Message> {
    connection: Connection,
    message: PhantomData<fn(Message) -> Message>,
}

impl<Connection, Message> From<Connection> for Channel<Connection, Message> {
    fn from(connection: Connection) -> Self {
        Self {
            connection,
            message: PhantomData,
        }
    }
}

impl<Connection, Message> Deref for Channel<Connection, Message> {
    type Target = Connection;

    fn deref(&self) -> &Connection {
        &self.connection
    }
}

impl<Connection: Value, Message> Value for Channel<Connection, Message> {
    fn read(variables: &mut Variables<'_>) -> Result<Self, Rejection> {
        Connection::read(variables).map(Self::from)
    }
}

impl<Connection: Clone, Message> Clone for Channel<Connection, Message> {
    fn clone(&self) -> Self {
        Self::from(self.connection.clone())
    }
}

impl<Connection: PartialEq, Message> PartialEq for Channel<Connection, Message> {
    fn eq(&self, other: &Self) -> bool {
        self.connection == other.connection
    }
}

impl<Connection: Eq, Message> Eq for Channel<Connection, Message> {}

impl<Connection: fmt::Debug, Message> fmt::Debug for Channel<Connection, Message> {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.connection.fmt(formatter)
    }
}
