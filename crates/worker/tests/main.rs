use serde::Deserialize;
use serde_json::Deserializer;
use serde_path_to_error::Track;

// --- [OPERATIONS] ----------------------------------------------------------------------

fn decoded<'message, T>(message: &'message str) -> Result<T, serde_path_to_error::Error<serde_json::Error>>
where T: Deserialize<'message> {
    let (mut json, mut track) = (Deserializer::from_str(message), Track::new());
    let read = T::deserialize(serde_path_to_error::Deserializer::new(&mut json, &mut track)).and_then(|value| json.end().map(|()| value));
    read.map_err(|source| serde_path_to_error::Error::new(track.path(), source))
}

// --- [COMPOSITION] ---------------------------------------------------------------------

mod decisions;
mod memory;
mod messages;
mod task;
