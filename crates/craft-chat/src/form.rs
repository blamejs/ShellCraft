//! [`Form`]: a `multipart/form-data` body of text fields and one file, with no I/O.
//!
//! The body follows RFC 7578 (https://www.rfc-editor.org/rfc/rfc7578). A [`Form`] holds the
//! fields and describes the file part by its name, file name, media type and length; it never
//! holds the file's bytes. [`Form::frame`] writes the bytes that go before and after the file
//! for one boundary, so a transport can send the file from a reader as it reads it.
//!
//! The text fields come first and the file part last. In a field name or the file name, `"`, CR
//! and LF are written as `%22`, `%0D` and `%0A`, as the HTML form encoding does
//! (https://html.spec.whatwg.org/multipart-form-data). A media type with a control character, a
//! boundary that RFC 2046 does not allow, and a boundary found in the written fields fail with
//! [`CallError::Invalid`].

use crate::error::CallError;

/// The longest boundary RFC 2046 allows (https://www.rfc-editor.org/rfc/rfc2046#section-5.1.1).
pub const MAX_BOUNDARY: usize = 70;

/// A `multipart/form-data` body: text fields, then one file part.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Form {
    fields: Vec<(String, String)>,
    file: FilePart,
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct FilePart {
    name: String,
    filename: String,
    media_type: Option<String>,
    len: u64,
}

/// The bytes written around the file's bytes for one boundary.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Framed {
    /// The text fields and the file part's headers, written before the file.
    pub head: Vec<u8>,
    /// The end of the file part and the closing boundary, written after the file.
    pub tail: Vec<u8>,
}

impl Framed {
    /// The length of the whole body for a file of `file_len` bytes, when it fits in a `u64`.
    pub fn body_len(&self, file_len: u64) -> Option<u64> {
        let around = u64::try_from(self.head.len().checked_add(self.tail.len())?).ok()?;
        around.checked_add(file_len)
    }
}

impl Form {
    /// A form whose file part is named `name`, has the file name `filename`, the media type
    /// `media_type` when given, and `len` bytes.
    pub fn new(name: impl Into<String>, filename: impl Into<String>, media_type: Option<String>, len: u64) -> Self {
        Self { fields: Vec::new(), file: FilePart { name: name.into(), filename: filename.into(), media_type, len } }
    }

    /// The same form with the text field `name` holding `value`, after the fields added before it.
    #[must_use]
    pub fn field(mut self, name: impl Into<String>, value: impl Into<String>) -> Self {
        self.fields.push((name.into(), value.into()));
        self
    }

    /// The text fields, as name and value, in order.
    pub fn fields(&self) -> &[(String, String)] {
        &self.fields
    }

    /// The length of the file, in bytes.
    pub fn file_len(&self) -> u64 {
        self.file.len
    }

    /// The `content-type` header value for `boundary`. The boundary is always quoted, since some
    /// characters RFC 2046 allows in it, such as `:` and `?`, may not appear unquoted in a header
    /// parameter (https://www.rfc-editor.org/rfc/rfc2045#section-5.1).
    pub fn content_type(boundary: &str) -> String {
        format!("multipart/form-data; boundary=\"{boundary}\"")
    }

    /// The bytes before and after the file for `boundary`.
    ///
    /// Fails when `boundary` is empty, longer than [`MAX_BOUNDARY`] or holds a character RFC 2046
    /// does not allow in one (this crate also refuses a space), when the media type holds a
    /// control character, or when `--` followed by the boundary appears in a field.
    pub fn frame(&self, boundary: &str) -> Result<Framed, CallError> {
        if boundary.is_empty() || boundary.len() > MAX_BOUNDARY || !boundary.bytes().all(boundary_char) {
            return Err(invalid("the form boundary is not one RFC 2046 allows"));
        }
        let mut head = Vec::new();
        for (name, value) in &self.fields {
            delimiter(&mut head, boundary);
            head.extend_from_slice(b"Content-Disposition: form-data; name=\"");
            quoted(&mut head, name);
            head.extend_from_slice(b"\"\r\n\r\n");
            head.extend_from_slice(value.as_bytes());
            head.extend_from_slice(b"\r\n");
        }
        delimiter(&mut head, boundary);
        head.extend_from_slice(b"Content-Disposition: form-data; name=\"");
        quoted(&mut head, &self.file.name);
        head.extend_from_slice(b"\"; filename=\"");
        quoted(&mut head, &self.file.filename);
        head.extend_from_slice(b"\"\r\n");
        if let Some(media_type) = &self.file.media_type {
            if media_type.chars().any(char::is_control) {
                return Err(invalid("the file's media type holds a control character"));
            }
            head.extend_from_slice(b"Content-Type: ");
            head.extend_from_slice(media_type.as_bytes());
            head.extend_from_slice(b"\r\n");
        }
        head.extend_from_slice(b"\r\n");

        let mut marker = [0; MAX_BOUNDARY + 2];
        let marker = &mut marker[..boundary.len() + 2];
        marker[..2].copy_from_slice(b"--");
        marker[2..].copy_from_slice(boundary.as_bytes());
        // Each serialized part contributes one delimiter. Count all matches, even overlapping
        // ones, so every extra occurrence in the serialized header is rejected.
        let finder = memchr::memmem::Finder::new(marker);
        let mut remaining = head.as_slice();
        let matches = std::iter::from_fn(|| {
            let start = finder.find(remaining)?;
            remaining = &remaining[start + 1..];
            Some(())
        });
        let expected = self.fields.len() + 1;
        if matches.take(expected + 1).count() != expected {
            return Err(invalid("the form boundary appears in a field"));
        }

        let mut tail = Vec::with_capacity(boundary.len() + 8);
        tail.extend_from_slice(b"\r\n--");
        tail.extend_from_slice(boundary.as_bytes());
        tail.extend_from_slice(b"--\r\n");
        Ok(Framed { head, tail })
    }
}

fn delimiter(out: &mut Vec<u8>, boundary: &str) {
    out.extend_from_slice(b"--");
    out.extend_from_slice(boundary.as_bytes());
    out.extend_from_slice(b"\r\n");
}

/// Writes `text` inside a quoted parameter, with `"`, CR and LF percent-encoded.
fn quoted(out: &mut Vec<u8>, text: &str) {
    for byte in text.bytes() {
        match byte {
            b'"' => out.extend_from_slice(b"%22"),
            b'\r' => out.extend_from_slice(b"%0D"),
            b'\n' => out.extend_from_slice(b"%0A"),
            other => out.push(other),
        }
    }
}

/// The boundary characters of RFC 2046 (`bcharsnospace`).
fn boundary_char(byte: u8) -> bool {
    byte.is_ascii_alphanumeric() || b"'()+_,-./:=?".contains(&byte)
}

fn invalid(message: &str) -> CallError {
    CallError::Invalid { status: None, message: message.to_owned() }
}
