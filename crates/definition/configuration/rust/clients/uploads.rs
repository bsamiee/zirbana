use core::result;

use reqwest::multipart::{Form, Part};
use serde::Serialize;

use super::Cause;
use super::http::{Request, texts};

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Default)]
pub struct Upload(Form);

impl Upload {
    pub fn field(
        self,
        name: &str,
        media_type: Option<&str>,
        values: impl IntoIterator<Item: Serialize>,
    ) -> result::Result<Self, Cause> {
        self.file(name, media_type, texts(values)?.into_iter().map(Part::text))
    }

    pub fn file(
        self,
        name: &str,
        media_type: Option<&str>,
        parts: impl IntoIterator<Item = Part>,
    ) -> result::Result<Self, Cause> {
        let name = name.replace('"', "%22").replace('\r', "%0D").replace('\n', "%0A");
        parts.into_iter().try_fold(self, |Self(form), part| -> result::Result<_, Cause> {
            let part = match media_type {
                Some(media_type) => part.mime_str(media_type)?,
                None => part,
            };
            Ok(Self(form.part(name.clone(), part)))
        })
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

impl Request<'_> {
    pub fn multipart(
        self,
        write: impl FnOnce(Upload) -> result::Result<Upload, Cause>,
    ) -> result::Result<Self, Cause> {
        let Upload(form) = write(Upload::default())?;
        Ok(self.with(|message| message.multipart(form.percent_encode_noop())))
    }
}
