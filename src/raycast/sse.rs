//! Incremental Server-Sent-Events decoder.
//!
//! The Raycast stream arrives as arbitrary byte chunks that don't align to line
//! or event boundaries. This decoder buffers bytes and only emits the payload
//! of complete `data:` lines, so multi-byte UTF-8 characters are never split
//! mid-decode (each full line is itself valid UTF-8).

pub(super) fn data_payload(line: &str) -> Option<&str> {
    line.trim().strip_prefix("data:").map(str::trim)
}

/// Buffers stream bytes and yields completed `data:` payloads.
#[derive(Default)]
pub struct SseDecoder {
    buf: Vec<u8>,
}

impl SseDecoder {
    pub fn new() -> Self {
        Self::default()
    }

    /// Feed a chunk of raw bytes; returns the `data:` payloads (with the
    /// `data:` prefix stripped and trimmed) completed by this chunk. Non-`data:`
    /// lines (`id:`, `event:`, blank keep-alives) are skipped.
    pub fn push_bytes(&mut self, chunk: &[u8]) -> Vec<String> {
        let mut out = Vec::new();
        let mut remaining = chunk;
        while let Some(end) = remaining.iter().position(|&b| b == b'\n') {
            self.buf.extend_from_slice(&remaining[..end]);
            let line = String::from_utf8_lossy(&self.buf);
            if let Some(data) = data_payload(&line) {
                out.push(data.to_owned());
            }
            self.buf.clear();
            remaining = &remaining[end + 1..];
        }
        self.buf.extend_from_slice(remaining);
        out
    }
}

#[cfg(test)]
#[path = "../../tests/unit/raycast/sse.rs"]
mod tests;
