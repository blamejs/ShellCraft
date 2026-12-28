//! Uploading and deleting files through the Files API.
//!
//! The requests and replies follow https://platform.claude.com/docs/en/build-with-claude/files,
//! https://platform.claude.com/docs/en/api/files/upload and
//! https://platform.claude.com/docs/en/api/files/delete:
//!
//! - An upload is `POST /v1/files` with a `multipart/form-data` body: the file in the part named
//!   `file`, with its file name and, when the caller gives one, its media type, and
//!   `expires_in_seconds` when the caller sets an expiry. [`AnthropicWire::upload_file`] returns
//!   the head and the [`Form`]; `craft-chat`'s transport sends it with the file read from the
//!   caller's reader.
//! - A delete is `DELETE /v1/files/{file_id}` with no body ([`AnthropicWire::delete_file`]).
//! - Both carry the `anthropic-version` header. The Files API is out of beta, so no
//!   `anthropic-beta` header is sent.
//!
//! [`AnthropicWire::upload_file`] fails with [`CallError::Invalid`] before anything is sent when the
//! upload breaks a limit the pages state: a file larger than [`MAX_FILE_BYTES`] (500 MB, read
//! here as 500,000,000 bytes), a file name that is empty, longer than [`MAX_FILENAME`] characters
//! or holds one of [`FORBIDDEN_IN_FILENAME`] or a character from U+0000 to U+001F, and an expiry
//! outside [`EXPIRES_IN`] seconds.
//!
//! [`uploaded`] reads the file object of a 2xx reply: `type` must be `file` and `id` a non-empty
//! string without control characters, and `expires_at`, when present, an RFC 3339 date and time.
//! [`deleted`] reads `{"id": ..., "type": "file_deleted"}`,
//! where `type` may be left out, and checks that the id is the one deleted. A reply that does not
//! read fails with [`Fault::Malformed`]. A reply that is not 2xx goes through
//! [`classify`](crate::refusal::classify): a 404 that names the file is [`CallError::FileGone`],
//! which for a delete means the file is already gone, and a 413 for a file over the limit is
//! [`CallError::Invalid`] with that status.
//!
//! A malformed success reply or a transport failure can leave an upload's outcome unknown.
//! The provider may have stored the file before the caller received its ID. Keep that attempt
//! pending and require reconciliation before a replay. Check the provider's file list before
//! offering another upload and recover the ID only when the existing file can be identified.
//! A file name can match more than one entry. See the [List Files API](https://platform.claude.com/docs/en/api/files/list).
//!
//! The uploaded file's id is used in a message through [`Uploaded::file_ref`], which gives an
//! image or document [`FileRef`] with [`FileSource::Uploaded`] for the media types the page maps
//! to those blocks.

use std::ops::RangeInclusive;

use craft_chat::{CallError, Fault, FileKind, FileRef, FileSource, Form, Head, Response, ServerTime};
use serde::Deserialize;

use crate::AnthropicWire;
use crate::refusal::{classify, rfc3339, server_time};

/// The path of the Files API.
pub const FILES_PATH: &str = "/v1/files";

/// The name of the form part that holds the file.
pub const FILE_FIELD: &str = "file";

/// The name of the form field that sets the expiry.
pub const EXPIRES_FIELD: &str = "expires_in_seconds";

/// The largest file the API takes: 500 MB, read as 500,000,000 bytes.
pub const MAX_FILE_BYTES: u64 = 500_000_000;

/// The most characters in a file name.
pub const MAX_FILENAME: usize = 255;

/// The characters a file name may not hold, besides U+0000 to U+001F.
pub const FORBIDDEN_IN_FILENAME: [char; 9] = ['<', '>', ':', '"', '|', '?', '*', '\\', '/'];

/// The seconds an expiry may be set to: from one hour to ninety days.
pub const EXPIRES_IN: RangeInclusive<u64> = 3_600..=7_776_000;

/// A file to upload, described without its bytes.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Upload {
    /// The file name the API keeps.
    pub filename: String,
    /// The media type, such as `application/pdf`. Without one, the API detects it.
    pub media_type: Option<String>,
    /// The file's length in bytes. The reader given to the transport must yield exactly this
    /// many.
    pub len: u64,
    /// The seconds until the API deletes the file's bytes, when the caller sets an expiry.
    pub expires_in: Option<u64>,
}

/// The file object of an upload's reply.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Uploaded {
    /// The provider's id for the file.
    pub id: String,
    /// The file name the API kept.
    pub filename: String,
    /// The media type the API stored.
    pub mime_type: String,
    /// The file's length in bytes.
    pub size_bytes: u64,
    /// When the file expires, when it was uploaded with an expiry.
    pub expires_at: Option<ServerTime>,
}

impl Uploaded {
    /// The message block this file goes in, by its media type: an image for `image/jpeg`,
    /// `image/png`, `image/gif` and `image/webp`, a document for `application/pdf` and
    /// `text/plain`. `None` for other types, which the Messages API takes only for the code
    /// execution tool.
    pub fn kind(&self) -> Option<FileKind> {
        let essence = self.mime_type.split(';').next().unwrap_or_default().trim().to_ascii_lowercase();
        match essence.as_str() {
            "image/jpeg" | "image/png" | "image/gif" | "image/webp" => Some(FileKind::Image),
            "application/pdf" | "text/plain" => Some(FileKind::Document),
            _ => None,
        }
    }

    /// The file as a message part's file, sent by its id.
    pub fn file_ref(&self) -> Option<FileRef> {
        Some(FileRef { kind: self.kind()?, media_type: self.mime_type.clone(), source: FileSource::Uploaded(self.id.clone()) })
    }
}

impl AnthropicWire {
    /// The head and form of an upload of `upload`. Fails with [`CallError::Invalid`] when the
    /// upload breaks one of the limits in the module docs. See the module's recovery guidance
    /// when sending the form returns an error without a usable file ID.
    pub fn upload_file(&self, upload: &Upload) -> Result<(Head, Form), CallError> {
        if upload.len > MAX_FILE_BYTES {
            return Err(invalid("the file is larger than the 500 MB the Files API takes"));
        }
        let chars = upload.filename.chars().count();
        if chars == 0 || chars > MAX_FILENAME {
            return Err(invalid("the file name must have 1 to 255 characters"));
        }
        if upload.filename.chars().any(|c| FORBIDDEN_IN_FILENAME.contains(&c) || c <= '\u{1f}') {
            return Err(invalid("the file name holds a character the Files API does not allow"));
        }
        let mut form = Form::new(FILE_FIELD, upload.filename.clone(), upload.media_type.clone(), upload.len);
        if let Some(seconds) = upload.expires_in {
            if !EXPIRES_IN.contains(&seconds) {
                return Err(invalid("the expiry must be from 3,600 to 7,776,000 seconds"));
            }
            form = form.field(EXPIRES_FIELD, seconds.to_string());
        }
        Ok((self.files_head(FILES_PATH.to_owned()), form))
    }

    /// The head of a delete of the file `id`. The id is percent-encoded into the path, every byte
    /// but ASCII letters, digits, `_` and `-`, so no id can name another path. Fails with
    /// [`CallError::Invalid`] for an empty id.
    pub fn delete_file(&self, id: &str) -> Result<Head, CallError> {
        if id.is_empty() {
            return Err(invalid("the file id is empty"));
        }
        let mut path = String::with_capacity(FILES_PATH.len() + 1 + id.len());
        path.push_str(FILES_PATH);
        path.push('/');
        for byte in id.bytes() {
            if byte.is_ascii_alphanumeric() || byte == b'_' || byte == b'-' {
                path.push(char::from(byte));
            } else {
                path.push_str(&format!("%{byte:02X}"));
            }
        }
        Ok(self.files_head(path))
    }

    fn files_head(&self, path: String) -> Head {
        Head { path, headers: vec![("anthropic-version".into(), self.version().to_owned()), ("accept".into(), "application/json".into())] }
    }
}

/// The file object of an upload's reply.
pub fn uploaded(response: &Response<'_>) -> Result<Uploaded, CallError> {
    if !(200..300).contains(&response.status) {
        return Err(classify(response));
    }
    let object: FileObject = serde_json::from_slice(response.body).map_err(|_| malformed())?;
    if object.kind != "file" || object.id.is_empty() || object.id.chars().any(char::is_control) {
        return Err(malformed());
    }
    let expires_at = match object.expires_at {
        None => None,
        Some(at) => Some(rfc3339(&at).and_then(server_time).ok_or_else(malformed)?),
    };
    Ok(Uploaded { id: object.id, filename: object.filename, mime_type: object.mime_type, size_bytes: object.size_bytes, expires_at })
}

/// Checks a delete's reply for the file `id`.
pub fn deleted(response: &Response<'_>, id: &str) -> Result<(), CallError> {
    if !(200..300).contains(&response.status) {
        return Err(classify(response));
    }
    let object: Deleted = serde_json::from_slice(response.body).map_err(|_| malformed())?;
    if object.id != id || object.kind.is_some_and(|kind| kind != "file_deleted") {
        return Err(malformed());
    }
    Ok(())
}

#[derive(Deserialize)]
struct FileObject {
    #[serde(rename = "type")]
    kind: String,
    id: String,
    filename: String,
    mime_type: String,
    size_bytes: u64,
    expires_at: Option<String>,
}

#[derive(Deserialize)]
struct Deleted {
    #[serde(rename = "type")]
    kind: Option<String>,
    id: String,
}

fn malformed() -> CallError {
    CallError::Transport(Fault::Malformed)
}

fn invalid(message: &str) -> CallError {
    CallError::Invalid { status: None, message: message.to_owned() }
}
