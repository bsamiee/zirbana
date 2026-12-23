use core::error::Error;
use std::error::Report;

use serde::ser::SerializeMap;
use serde::{Serialize, Serializer};
use serde_with::SerializeAs;

// --- [TYPES] ---------------------------------------------------------------------------

pub(crate) struct ErrorReport;

impl<E: Error> SerializeAs<E> for ErrorReport {
    fn serialize_as<S: Serializer>(error: &E, serializer: S) -> Result<S::Ok, S::Error> { serializer.collect_str(&Report::new(error)) }
}

pub(crate) struct Outcome;

impl<T: Serialize, E: Error> SerializeAs<Result<T, E>> for Outcome {
    fn serialize_as<S: Serializer>(outcome: &Result<T, E>, serializer: S) -> Result<S::Ok, S::Error> {
        match outcome {
            Ok(value) => value.serialize(serializer),
            Err(error) => {
                let mut failure = serializer.serialize_map(Some(1))?;
                failure.serialize_entry("error", &format_args!("{}", Report::new(error)))?;
                failure.end()
            }
        }
    }
}
