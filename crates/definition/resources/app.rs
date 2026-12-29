use core::marker::PhantomData;

use crate::reading::{Value, Variables};

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct App {
    pub name: &'static str,
}

#[derive(Debug)]
pub struct AppProcess<T> {
    app: &'static str,
    name: &'static str,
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

    #[must_use]
    pub const fn app(self) -> &'static str {
        self.app
    }

    #[must_use]
    pub const fn name(self) -> &'static str {
        self.name
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

impl Value for () {
    fn read(_: &mut Variables<'_>) -> Option<Self> {
        Some(())
    }
}
