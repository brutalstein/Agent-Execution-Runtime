//! Bounded retention of raw bytes, independent of character encoding.
//! Supervisors must continue draining or explicitly close streams after the
//! retention budget is exhausted; this buffer is not an I/O implementation.

use std::fmt;

use aer_protocol::MAX_OUTPUT_BYTES;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Stream {
    Stdout,
    Stderr,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct InvalidCaptureLimit;

impl fmt::Display for InvalidCaptureLimit {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("capture limit must be within 1..=MAX_OUTPUT_BYTES")
    }
}

impl std::error::Error for InvalidCaptureLimit {}

/// One combined retention budget for both streams. The order of calls to
/// push determines which bytes fit. No cross-stream order is inferred.
pub struct CaptureBuffer {
    limit: usize,
    stdout: Vec<u8>,
    stderr: Vec<u8>,
    stdout_total_bytes: u64,
    stderr_total_bytes: u64,
    discarded_bytes: u64,
    truncated: bool,
}

/// Stream completeness and budget truncation are independent. Complete
/// streams can still have truncated retained contents.
pub struct CapturedOutput {
    stdout: Vec<u8>,
    stderr: Vec<u8>,
    stdout_total_bytes: u64,
    stderr_total_bytes: u64,
    discarded_bytes: u64,
    truncated: bool,
    streams_complete: bool,
}

impl CaptureBuffer {
    pub fn new(limit: usize) -> Result<Self, InvalidCaptureLimit> {
        if !(1..=MAX_OUTPUT_BYTES).contains(&limit) {
            return Err(InvalidCaptureLimit);
        }
        Ok(Self {
            limit,
            stdout: Vec::new(),
            stderr: Vec::new(),
            stdout_total_bytes: 0,
            stderr_total_bytes: 0,
            discarded_bytes: 0,
            truncated: false,
        })
    }

    pub fn push(&mut self, stream: Stream, bytes: &[u8]) {
        let len_u64 = bytes.len() as u64;
        let remaining = self.limit - self.stdout.len() - self.stderr.len();
        let kept = remaining.min(bytes.len());
        match stream {
            Stream::Stdout => {
                self.stdout_total_bytes = self.stdout_total_bytes.saturating_add(len_u64);
                self.stdout.extend_from_slice(&bytes[..kept]);
            }
            Stream::Stderr => {
                self.stderr_total_bytes = self.stderr_total_bytes.saturating_add(len_u64);
                self.stderr.extend_from_slice(&bytes[..kept]);
            }
        }
        let dropped = bytes.len() - kept;
        if dropped > 0 {
            self.discarded_bytes = self.discarded_bytes.saturating_add(dropped as u64);
            self.truncated = true;
        }
    }

    /// Pass true only when both output streams were observed to reach EOF
    /// without a read error. This is reported evidence, not an EOF detector.
    pub fn finish(self, streams_complete: bool) -> CapturedOutput {
        CapturedOutput {
            stdout: self.stdout,
            stderr: self.stderr,
            stdout_total_bytes: self.stdout_total_bytes,
            stderr_total_bytes: self.stderr_total_bytes,
            discarded_bytes: self.discarded_bytes,
            truncated: self.truncated,
            streams_complete,
        }
    }
}

impl CapturedOutput {
    pub fn stdout(&self) -> &[u8] {
        &self.stdout
    }

    pub fn stderr(&self) -> &[u8] {
        &self.stderr
    }

    pub fn retained_bytes(&self) -> usize {
        self.stdout.len() + self.stderr.len()
    }

    pub fn stdout_total_bytes(&self) -> u64 {
        self.stdout_total_bytes
    }

    pub fn stderr_total_bytes(&self) -> u64 {
        self.stderr_total_bytes
    }

    pub fn discarded_bytes(&self) -> u64 {
        self.discarded_bytes
    }

    pub fn truncated(&self) -> bool {
        self.truncated
    }

    pub fn streams_complete(&self) -> bool {
        self.streams_complete
    }

    pub fn is_lossless(&self) -> bool {
        self.streams_complete && !self.truncated
    }
}

/// Debug formatting intentionally excludes raw output (which may be secret).
impl fmt::Debug for CapturedOutput {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("CapturedOutput")
            .field("stdout_bytes", &self.stdout.len())
            .field("stderr_bytes", &self.stderr.len())
            .field("stdout_total_bytes", &self.stdout_total_bytes)
            .field("stderr_total_bytes", &self.stderr_total_bytes)
            .field("discarded_bytes", &self.discarded_bytes)
            .field("truncated", &self.truncated)
            .field("streams_complete", &self.streams_complete)
            .finish()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn invalid_limits_are_refused() {
        for limit in [0, MAX_OUTPUT_BYTES + 1, usize::MAX] {
            assert!(CaptureBuffer::new(limit).is_err());
        }
        assert!(CaptureBuffer::new(MAX_OUTPUT_BYTES).is_ok());
    }

    #[test]
    fn shared_budget_preserves_binary_prefixes() {
        let mut buffer = CaptureBuffer::new(5).unwrap();
        buffer.push(Stream::Stdout, &[0, 255]);
        buffer.push(Stream::Stderr, b"abcd");
        buffer.push(Stream::Stdout, b"ignored");
        let output = buffer.finish(true);
        assert_eq!(output.stdout(), &[0, 255]);
        assert_eq!(output.stderr(), b"abc");
        assert_eq!(output.retained_bytes(), 5);
        assert_eq!(output.stdout_total_bytes(), 9);
        assert_eq!(output.stderr_total_bytes(), 4);
        assert_eq!(output.discarded_bytes(), 8);
        assert!(output.truncated());
        assert!(output.streams_complete());
        assert!(!output.is_lossless());
    }

    #[test]
    fn exact_budget_and_empty_chunks_do_not_truncate() {
        let mut buffer = CaptureBuffer::new(3).unwrap();
        buffer.push(Stream::Stderr, b"abc");
        buffer.push(Stream::Stdout, b"");
        let output = buffer.finish(true);
        assert_eq!(output.retained_bytes(), 3);
        assert!(output.is_lossless());
    }

    #[test]
    fn incomplete_streams_are_not_lossless_even_without_truncation() {
        let mut buffer = CaptureBuffer::new(5).unwrap();
        buffer.push(Stream::Stdout, b"ok");
        let output = buffer.finish(false);
        assert!(!output.truncated());
        assert!(!output.streams_complete());
        assert!(!output.is_lossless());
    }

    #[test]
    fn complete_empty_streams_are_lossless() {
        assert!(CaptureBuffer::new(1).unwrap().finish(true).is_lossless());
    }

    #[test]
    fn many_chunk_partitions_respect_combined_budget() {
        let data = [0, 1, 2, 3, 4, 5, 6, 255];
        for limit in 1..=data.len() + 1 {
            for split in 0..=data.len() {
                let mut buffer = CaptureBuffer::new(limit).unwrap();
                buffer.push(Stream::Stdout, &data[..split]);
                buffer.push(Stream::Stderr, &data[split..]);
                let output = buffer.finish(true);
                let joined = [output.stdout(), output.stderr()].concat();
                assert_eq!(joined, data[..limit.min(data.len())]);
                assert_eq!(output.truncated(), limit < data.len());
                assert_eq!(output.stdout_total_bytes(), split as u64);
                assert_eq!(output.stderr_total_bytes(), (data.len() - split) as u64);
                assert_eq!(
                    output.retained_bytes() as u64 + output.discarded_bytes(),
                    data.len() as u64
                );
            }
        }
    }

    #[test]
    fn debug_does_not_disclose_payload() {
        let mut buffer = CaptureBuffer::new(64).unwrap();
        buffer.push(Stream::Stdout, b"private-sentinel");
        assert!(!format!("{:?}", buffer.finish(true)).contains("private-sentinel"));
    }
}
