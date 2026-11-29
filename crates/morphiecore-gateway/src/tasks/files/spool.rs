//! Bounded streaming multipart intake. Only the file part is spooled.
use crate::{ApiError, error::ErrorKind, protocol::openai::files as wire};
use axum::{extract::Request, http::StatusCode};
use futures_util::StreamExt;
use std::{
    path::Path,
    sync::{Arc, Mutex},
};
use tokio::{
    fs::File,
    io::{AsyncSeekExt, AsyncWriteExt},
};

pub(super) struct Upload {
    pub file: File,
    pub name: String,
    pub bytes: u64,
    pub ttl: u64,
}
#[derive(Debug, thiserror::Error)]
enum StreamError {
    #[error("invalid upload stream")]
    Read,
    #[error("upload size exceeded")]
    Limit,
}
pub(super) fn too_large() -> ApiError {
    ApiError::new(StatusCode::PAYLOAD_TOO_LARGE, ErrorKind::RequestTooLarge)
}
fn parse_error(error: multer::Error) -> ApiError {
    match error {
        multer::Error::StreamSizeExceeded { .. } | multer::Error::FieldSizeExceeded { .. } => {
            too_large()
        }
        multer::Error::StreamReadFailed(error)
            if error
                .downcast_ref::<StreamError>()
                .is_some_and(|e| matches!(e, StreamError::Limit)) =>
        {
            too_large()
        }
        _ => ApiError::invalid(),
    }
}

pub(super) async fn collect(
    request: Request,
    directory: &Path,
    limit: usize,
) -> Result<Upload, ApiError> {
    use crate::tasks::images::edit_upload_head;
    let (media, declared) = edit_upload_head(request.headers(), limit)?;
    let media_type: mime::Mime = media.parse().map_err(|_| ApiError::invalid())?;
    let boundary = multer::parse_boundary(&media).map_err(|_| ApiError::invalid())?;
    if media_type.params().count() != 1
        || !(1..=70).contains(&boundary.len())
        || !boundary
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"'()+_,-./:=?".contains(&b))
    {
        return Err(ApiError::invalid());
    }
    let opening = format!("--{boundary}\r\n");
    let closing = format!("\r\n--{boundary}--");
    let audit = Arc::new(Mutex::new(Envelope::default()));
    let measured = audit.clone();
    let mut stream = request.into_body().into_data_stream().map(|next| {
        let bytes = next.map_err(|_| StreamError::Read)?;
        measured.lock().expect("upload envelope").feed(
            &bytes,
            opening.as_bytes(),
            closing.as_bytes(),
            limit,
        )?;
        Ok::<_, StreamError>(bytes)
    });
    let constraints = multer::Constraints::new()
        .allowed_fields(vec![
            "file",
            "purpose",
            "expires_after[anchor]",
            "expires_after[seconds]",
        ])
        .size_limit(
            multer::SizeLimit::new()
                .whole_stream(limit as u64)
                .per_field(64)
                .for_field("file", wire::MAX_FILE_BYTES as u64),
        );
    let mut form = multer::Multipart::with_constraints(&mut stream, boundary, constraints);
    let mut file = None;
    let mut purpose = None;
    let mut anchor = None;
    let mut seconds = None;
    while let Some(mut field) = form.next_field().await.map_err(parse_error)? {
        if field
            .headers()
            .keys()
            .any(|h| !matches!(h.as_str(), "content-disposition" | "content-type"))
            || field
                .headers()
                .get_all("content-disposition")
                .iter()
                .count()
                != 1
            || field.headers().get_all("content-type").iter().count() > 1
        {
            return Err(ApiError::invalid());
        }
        if field.name() == Some("file") {
            if file.is_some()
                || field.content_type().is_some_and(|m| {
                    m.params().next().is_some()
                        || !matches!(m.essence_str(), "image/png" | "application/octet-stream")
                })
            {
                return Err(ApiError::invalid());
            }
            let name = field
                .file_name()
                .filter(|name| wire::valid_name(name))
                .ok_or_else(ApiError::invalid)?
                .to_owned();
            let dir = directory.to_owned();
            let mut output = File::from_std(
                tokio::task::spawn_blocking(move || tempfile::tempfile_in(dir))
                    .await
                    .map_err(|_| storage())?
                    .map_err(|_| storage())?,
            );
            let mut length = 0u64;
            let mut prefix = Vec::with_capacity(33);
            while let Some(chunk) = field.chunk().await.map_err(parse_error)? {
                length = length
                    .checked_add(chunk.len() as u64)
                    .filter(|n| *n <= wire::MAX_FILE_BYTES as u64)
                    .ok_or_else(too_large)?;
                prefix.extend_from_slice(&chunk[..chunk.len().min(33 - prefix.len())]);
                output.write_all(&chunk).await.map_err(|_| storage())?;
            }
            if prefix.len() != 33
                || &prefix[..16] != b"\x89PNG\r\n\x1a\n\0\0\0\rIHDR"
                || prefix[16..20] == [0; 4]
                || prefix[20..24] == [0; 4]
            {
                return Err(ApiError::invalid());
            }
            output.flush().await.map_err(|_| storage())?;
            output.rewind().await.map_err(|_| storage())?;
            file = Some((output, name, length));
        } else {
            if field.file_name().is_some()
                || field.content_type().is_some_and(|m| {
                    m.essence_str() != "text/plain"
                        || m.params()
                            .any(|(k, v)| k != mime::CHARSET || v != mime::UTF_8)
                })
            {
                return Err(ApiError::invalid());
            }
            let slot = match field.name() {
                Some("purpose") => &mut purpose,
                Some("expires_after[anchor]") => &mut anchor,
                Some("expires_after[seconds]") => &mut seconds,
                _ => return Err(ApiError::invalid()),
            };
            if slot.is_some() {
                return Err(ApiError::invalid());
            }
            let bytes = field.bytes().await.map_err(parse_error)?;
            *slot = Some(
                std::str::from_utf8(&bytes)
                    .map_err(|_| ApiError::invalid())?
                    .to_owned(),
            );
        }
    }
    drop(form);
    // Multer can finish before the actual request body. Verify EOF and the
    // exact closing delimiter before any upstream object can be created.
    while let Some(next) = stream.next().await {
        next.map_err(|e| {
            if matches!(e, StreamError::Limit) {
                too_large()
            } else {
                ApiError::invalid()
            }
        })?;
    }
    let audit = audit.lock().expect("upload envelope");
    if audit.prefix != opening.as_bytes()
        || declared.is_some_and(|n| n != audit.bytes as u64)
        || !audit.is_closed()
        || purpose.as_deref() != Some("vision")
    {
        return Err(ApiError::invalid());
    }
    let ttl = match (anchor.as_deref(), seconds.as_deref()) {
        (None, None) => wire::DEFAULT_TTL,
        (Some("created_at"), Some(value)) if value.bytes().all(|b| b.is_ascii_digit()) => value
            .parse()
            .ok()
            .filter(|n| (wire::MIN_TTL..=wire::MAX_TTL).contains(n))
            .ok_or_else(ApiError::invalid)?,
        _ => return Err(ApiError::invalid()),
    };
    let (file, name, bytes) = file.ok_or_else(ApiError::invalid)?;
    Ok(Upload {
        file,
        name,
        bytes,
        ttl,
    })
}

#[derive(Default)]
struct Envelope {
    bytes: usize,
    prefix: Vec<u8>,
    tail: Vec<u8>,
    end: Option<usize>,
}
impl Envelope {
    fn feed(
        &mut self,
        bytes: &[u8],
        opening: &[u8],
        closing: &[u8],
        limit: usize,
    ) -> Result<(), StreamError> {
        let total = self
            .bytes
            .checked_add(bytes.len())
            .filter(|n| *n <= limit)
            .ok_or(StreamError::Limit)?;
        self.prefix
            .extend_from_slice(&bytes[..bytes.len().min(opening.len() - self.prefix.len())]);
        if self.end.is_none() {
            let mut boundary = self.tail.clone();
            boundary.extend_from_slice(&bytes[..bytes.len().min(closing.len() - 1)]);
            self.end = boundary
                .windows(closing.len())
                .position(|window| window == closing)
                .map(|start| self.bytes - self.tail.len() + start + closing.len())
                .or_else(|| {
                    bytes
                        .windows(closing.len())
                        .position(|window| window == closing)
                        .map(|start| self.bytes + start + closing.len())
                });
        }
        let keep = closing.len() - 1;
        if bytes.len() >= keep {
            self.tail.clear();
            self.tail.extend_from_slice(&bytes[bytes.len() - keep..]);
        } else {
            let remove = (self.tail.len() + bytes.len()).saturating_sub(keep);
            self.tail.drain(..remove);
            self.tail.extend_from_slice(bytes);
        }
        self.bytes = total;
        Ok(())
    }
    fn is_closed(&self) -> bool {
        self.end.is_some_and(|end| {
            end == self.bytes || end + 2 == self.bytes && self.tail.ends_with(b"\r\n")
        })
    }
}

fn storage() -> ApiError {
    ApiError::new(StatusCode::SERVICE_UNAVAILABLE, ErrorKind::Unavailable)
}
