use core::result;

use reqwest::multipart::{Form, Part};

use super::Cause;
use super::http::Request;

// --- [OPERATIONS] ----------------------------------------------------------------------

impl Request<'_> {
    pub fn multipart<const FIELDS: usize>(
        self,
        fields: [(&str, Option<&str>, Vec<Part>); FIELDS],
    ) -> result::Result<Self, Cause> {
        let mut parts = fields.into_iter().flat_map(|(name, media_type, parts)| {
            let name = name.replace('"', "%22").replace('\r', "%0D").replace('\n', "%0A");
            parts.into_iter().map(move |part| (name.clone(), media_type, part))
        });
        let form = Form::new().percent_encode_noop();
        let form = parts.try_fold(form, |form, (name, media_type, part)| {
            let part = match media_type {
                Some(media_type) => part.mime_str(media_type)?,
                None => part,
            };
            Ok::<_, Cause>(form.part(name, part))
        })?;
        Ok(self.with(|message| message.multipart(form)))
    }
}
