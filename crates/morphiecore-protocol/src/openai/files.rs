//! The OpenAI vision-file envelope. Raw native identifiers stay private to runtime.
use crate::CodecError;
use serde_json::{Value, json};

pub const MAX_FILE_BYTES: usize = 8 << 20;
pub const MAX_UPLOAD_BYTES: usize = MAX_FILE_BYTES + (16 << 10);
pub const DEFAULT_TTL: u64 = 86_400;
pub const MIN_TTL: u64 = 3_600;
pub const MAX_TTL: u64 = 604_800;

pub struct Metadata {
    pub id: String,
    pub name: String,
    pub bytes: u64,
    pub created: u64,
    pub expires: u64,
    pub processed: bool,
}
pub fn valid_name(name: &str) -> bool {
    name.len() <= 128
        && name.len() > 4
        && name
            .get(name.len() - 4..)
            .is_some_and(|suffix| suffix.eq_ignore_ascii_case(".png"))
        && name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b" ._-".contains(&b))
        && name.trim() == name
}
pub fn valid_id(id: &str) -> bool {
    id.strip_prefix("file-").is_some_and(|suffix| {
        (1..=123).contains(&suffix.len())
            && suffix
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b"-_".contains(&b))
    })
}
pub fn decode_metadata(bytes: &[u8]) -> Result<Metadata, CodecError> {
    let value = crate::json::decode(bytes)?;
    let invalid = CodecError::invalid;
    let id = value["id"]
        .as_str()
        .filter(|s| valid_id(s))
        .ok_or_else(invalid)?;
    let name = value["filename"]
        .as_str()
        .filter(|s| valid_name(s))
        .ok_or_else(invalid)?;
    let length = value["bytes"]
        .as_u64()
        .filter(|n| (1..=MAX_FILE_BYTES as u64).contains(n))
        .ok_or_else(invalid)?;
    let created = value["created_at"]
        .as_u64()
        .filter(|n| (1..=i64::MAX as u64).contains(n))
        .ok_or_else(invalid)?;
    let expires = value["expires_at"]
        .as_u64()
        .filter(|n| *n > created && *n <= i64::MAX as u64)
        .ok_or_else(invalid)?;
    let processed = match value["status"].as_str() {
        Some("processed") => true,
        Some("uploaded") => false,
        _ => return Err(invalid()),
    };
    if value["object"] != "file" || value["purpose"] != "vision" || !value["error"].is_null() {
        return Err(invalid());
    }
    Ok(Metadata {
        id: id.into(),
        name: name.into(),
        bytes: length,
        created,
        expires,
        processed,
    })
}
pub fn confirm_delete(bytes: &[u8], expected: &str) -> Result<(), CodecError> {
    let value = crate::json::decode(bytes)?;
    if value["id"] == expected
        && value["deleted"] == true
        && value["object"] == "file"
        && value["error"].is_null()
    {
        Ok(())
    } else {
        Err(CodecError::invalid())
    }
}
pub fn encode_metadata(
    id: &str,
    name: &str,
    bytes: u64,
    created: u64,
    expires: u64,
    processed: bool,
) -> Value {
    json!({"id":id,"object":"file","purpose":"vision","filename":name,"bytes":bytes,
        "created_at":created,"expires_at":expires,"status": if processed {"processed"} else {"uploaded"}})
}
pub fn encode_deleted(id: &str) -> Value {
    json!({"id":id,"object":"file","deleted":true})
}
pub fn multipart_head(boundary: &str, name: &str, ttl: u64) -> String {
    format!(
        "--{boundary}\r\nContent-Disposition: form-data; name=\"purpose\"\r\n\r\nvision\r\n\
        --{boundary}\r\nContent-Disposition: form-data; name=\"expires_after[anchor]\"\r\n\r\ncreated_at\r\n\
        --{boundary}\r\nContent-Disposition: form-data; name=\"expires_after[seconds]\"\r\n\r\n{ttl}\r\n\
        --{boundary}\r\nContent-Disposition: form-data; name=\"file\"; filename=\"{name}\"\r\nContent-Type: image/png\r\n\r\n"
    )
}
