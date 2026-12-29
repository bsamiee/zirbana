use core::marker::PhantomData;

use crate::connections::{Queue, QueueReceiver, QueueSender};
use crate::message::Channel;
use crate::reading::Resource;

// --- [TYPES] ---------------------------------------------------------------------------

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

// --- [OPERATIONS] ----------------------------------------------------------------------

impl<T: QueueSide> Resource<T> {
    #[must_use]
    pub const fn queue(self) -> Resource<T::Queue> {
        let Self {
            app,
            variable,
            request,
            ..
        } = self;
        Resource {
            app,
            variable,
            request,
            value: PhantomData,
        }
    }
}
