//! Streaming line framer (JLD.SPEC.MD §3 "Framing").
//!
//! Splits a byte stream into physical lines on `LF`, accepting `CRLF` and stripping the
//! delimiter. The framer:
//!
//! - reads with a bounded budget (`limit` = the file size observed at stat time, so an
//!   append during the read cannot be pulled in),
//! - keeps only one chunk buffer plus the bytes of the (rare) line that spans chunks,
//! - counts blank lines in the 1-based line number without materialising them as records,
//!   (they are returned with empty `bytes` so the caller can skip and count them),
//! - **drains oversized lines** without retaining them: once a line exceeds the maximum,
//!   its bytes are discarded and only the error is reported when its `LF` finally arrives,
//!   so a corrupt multi-gigabyte line costs bounded memory,
//! - returns the final line without `LF` (`has_lf == false`) so the caller can apply the
//!   mode-specific rule (mutable: accepted; append-only: retained on disk as a pending tail).
//!
//! Offsets are zero-based byte offsets of the line's first byte.

use std::io::Read;

use memchr::memchr;

/// Read chunk size.
pub const CHUNK_BYTES: usize = 1 << 20;

/// One physical line borrowed from the framer's buffer.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Line<'a> {
    /// 1-based physical line number (blank lines counted).
    pub no: u64,
    /// Zero-based byte offset of the first byte of the line.
    pub offset: u64,
    /// Line bytes without the delimiter (a trailing `CR` of a `CRLF` is removed).
    pub bytes: &'a [u8],
    /// Whether the line was terminated by `LF`.
    pub has_lf: bool,
    /// Exclusive byte offset just past the delimiter: where the next line begins.
    /// Equals `offset + bytes.len()` (+1 for a stripped `CR`, +1 for the `LF`) when known.
    pub end: u64,
    /// The line exceeded the maximum length and was drained; `bytes` is empty.
    pub oversized: bool,
}

impl<'a> Line<'a> {
    /// Blank: empty or whitespace only (counted in line numbers, never indexed).
    pub fn is_blank(&self) -> bool {
        !self.oversized && self.bytes.iter().all(u8::is_ascii_whitespace)
    }
}

/// Streaming framer over a reader.
pub struct LineFramer<R: Read> {
    reader: R,
    buf: Vec<u8>,
    /// Start of unconsumed data in `buf`.
    pos: usize,
    /// End of data in `buf`.
    len: usize,
    /// File offset of `buf[0]`.
    buf_offset: u64,
    /// Bytes of the line being assembled that came from earlier chunks.
    carry: Vec<u8>,
    /// Offset of the line that starts at `pos` (or of the line in `carry`).
    line_offset: u64,
    line_no: u64,
    remaining: u64,
    max_line: usize,
    oversized: bool,
    /// Set once the final (unterminated) line has been returned.
    finished: bool,
    /// The previous returned line borrowed `carry`; clear it on the next call.
    carry_used: bool,
    /// Set once a read returned 0 and all data has been consumed.
    eof: bool,
    /// Number of `read` calls and bytes read (for `--explain`).
    pub reads: u64,
    pub bytes_read: u64,
}

impl<R: Read> LineFramer<R> {
    pub fn new(reader: R, limit: u64, max_line: usize) -> LineFramer<R> {
        LineFramer::new_at(reader, limit, max_line, 0, 0)
    }

    /// A framer whose reader is positioned at byte `offset`, where the next physical line
    /// has number `line_no + 1`. Used to resume an append-only file at its checkpoint.
    pub fn new_at(
        reader: R,
        limit: u64,
        max_line: usize,
        offset: u64,
        line_no: u64,
    ) -> LineFramer<R> {
        LineFramer {
            reader,
            buf: vec![0u8; CHUNK_BYTES],
            pos: 0,
            len: 0,
            buf_offset: offset,
            carry: Vec::new(),
            line_offset: offset,
            line_no,
            remaining: limit,
            max_line,
            oversized: false,
            finished: false,
            carry_used: false,
            eof: false,
            reads: 0,
            bytes_read: 0,
        }
    }

    /// Next physical line, or `None` at end of input.
    pub fn next_line(&mut self) -> std::io::Result<Option<Line<'_>>> {
        if self.finished {
            return Ok(None);
        }
        if self.carry_used {
            // The line we returned last time borrowed `carry`; that borrow ended with this call.
            self.carry.clear();
            self.carry_used = false;
        }
        loop {
            if self.pos < self.len {
                if let Some(i) = memchr(b'\n', &self.buf[self.pos..self.len]) {
                    let abs_end = self.pos + i;
                    self.line_no += 1;
                    let offset = self.line_offset;
                    // A line that fits in the buffer must still respect the length limit.
                    if !self.oversized && self.carry.len() + (abs_end - self.pos) > self.max_line {
                        self.oversized = true;
                        self.carry.clear();
                    }
                    let oversized = self.oversized;
                    let (raw_len, line): (usize, &[u8]) = if oversized {
                        self.oversized = false;
                        self.carry.clear();
                        (0, &self.buf[abs_end..abs_end])
                    } else if self.carry.is_empty() {
                        let raw = &self.buf[self.pos..abs_end];
                        (raw.len(), strip_cr(raw))
                    } else {
                        self.carry.extend_from_slice(&self.buf[self.pos..abs_end]);
                        let n = self.carry.len();
                        self.carry_used = true;
                        (n, strip_cr(&self.carry))
                    };
                    self.pos = abs_end + 1;
                    self.line_offset = self.buf_offset + self.pos as u64;
                    let end = self.line_offset;
                    let _ = raw_len;
                    return Ok(Some(Line {
                        no: self.line_no,
                        offset,
                        bytes: line,
                        has_lf: true,
                        end,
                        oversized,
                    }));
                }
                // No LF in the remaining data: stash it.
                if !self.oversized {
                    self.carry.extend_from_slice(&self.buf[self.pos..self.len]);
                    if self.carry.len() > self.max_line {
                        self.oversized = true;
                        self.carry.clear();
                        self.carry.shrink_to_fit();
                    }
                }
                self.pos = self.len;
            }
            if self.eof {
                self.finished = true;
                if self.oversized {
                    self.oversized = false;
                    self.carry.clear();
                    self.line_no += 1;
                    return Ok(Some(Line {
                        no: self.line_no,
                        offset: self.line_offset,
                        bytes: &[],
                        has_lf: false,
                        end: self.line_offset,
                        oversized: true,
                    }));
                }
                if self.carry.is_empty() {
                    return Ok(None);
                }
                self.line_no += 1;
                let offset = self.line_offset;
                let raw_len = self.carry.len();
                let line = strip_cr(&self.carry);
                self.carry_used = true;
                let end = offset + raw_len as u64;
                return Ok(Some(Line {
                    no: self.line_no,
                    offset,
                    bytes: line,
                    has_lf: false,
                    end,
                    oversized: false,
                }));
            }
            self.refill()?;
        }
    }

    fn refill(&mut self) -> std::io::Result<()> {
        let want = if self.remaining == 0 {
            0
        } else {
            (self.buf.len() as u64).min(self.remaining) as usize
        };
        if want == 0 {
            self.eof = true;
            return Ok(());
        }
        // All data was consumed (pos == len): the next chunk starts right after it.
        self.buf_offset += self.len as u64;
        self.pos = 0;
        self.len = 0;
        let n = self.reader.read(&mut self.buf[..want])?;
        self.reads += 1;
        if n == 0 {
            self.eof = true;
            return Ok(());
        }
        self.bytes_read += n as u64;
        self.remaining -= n as u64;
        self.len = n;
        Ok(())
    }
}

fn strip_cr(b: &[u8]) -> &[u8] {
    if let Some((&last, rest)) = b.split_last()
        && last == b'\r'
    {
        return rest;
    }
    b
}

#[cfg(test)]
#[test]
fn dbg_offsets() {
    use std::io::Cursor;
    let mut d = Vec::new();
    let mut expected = Vec::new();
    let mut off = 0u64;
    for i in 0..12 {
        let len = 1000 + (i % 3) * 600_000;
        let line: Vec<u8> = std::iter::repeat_n(b'x', len).collect();
        d.extend_from_slice(&line);
        d.push(b'\n');
        expected.push((i as u64 + 1, off, len));
        off += len as u64 + 1;
    }
    let n = d.len() as u64;
    let mut f = LineFramer::new(Cursor::new(d), n, 1 << 30);
    let mut i = 0;
    while let Some(l) = f.next_line().unwrap() {
        if (l.no, l.offset, l.bytes.len()) != expected[i] {
            panic!(
                "line {} got {:?} expected {:?} (buf_offset={} reads={})",
                i,
                (l.no, l.offset, l.bytes.len()),
                expected[i],
                f.buf_offset,
                f.reads
            );
        }
        i += 1;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Cursor;

    fn frame(data: &[u8], max_line: usize) -> Vec<(u64, u64, Vec<u8>, bool, bool)> {
        let mut f = LineFramer::new(Cursor::new(data.to_vec()), data.len() as u64, max_line);
        let mut out = Vec::new();
        while let Some(l) = f.next_line().unwrap() {
            out.push((l.no, l.offset, l.bytes.to_vec(), l.has_lf, l.oversized));
        }
        out.push((f.line_no, f.line_offset, Vec::new(), false, false)); // sentinel: final state
        out
    }

    #[test]
    fn basic_lf_and_crlf() {
        let d = b"a\nbb\r\n\nccc";
        let l = frame(d, 1024);
        assert_eq!(l[0], (1, 0, b"a".to_vec(), true, false));
        assert_eq!(l[1], (2, 2, b"bb".to_vec(), true, false));
        assert_eq!(l[2], (3, 6, Vec::new(), true, false));
        assert_eq!(l[3], (4, 7, b"ccc".to_vec(), false, false));
        assert_eq!(l[4], (4, 7, Vec::new(), false, false));
    }

    #[test]
    fn empty_input() {
        assert_eq!(frame(b"", 10)[0], (0, 0, Vec::new(), false, false));
    }

    #[test]
    fn lines_spanning_chunks() {
        // Build data with many long lines so several chunk boundaries are crossed.
        let mut d = Vec::new();
        let mut expected = Vec::new();
        let mut off = 0u64;
        for i in 0..5000 {
            let len = 1000 + (i % 7) * 100_000;
            let line: Vec<u8> = std::iter::repeat_n(b'x', len).collect();
            d.extend_from_slice(&line);
            d.push(b'\n');
            expected.push((i as u64 + 1, off, line, true));
            off += len as u64 + 1;
        }
        let n = d.len() as u64;
        let mut f = LineFramer::new(Cursor::new(d), n, 1 << 30);
        let mut i = 0;
        while let Some(l) = f.next_line().unwrap() {
            assert_eq!((l.no, l.offset, l.bytes.to_vec(), l.has_lf), expected[i]);
            i += 1;
        }
        assert_eq!(i, expected.len());
        assert!(f.reads > 1);
    }

    #[test]
    fn oversized_lines_are_drained() {
        let mut d = b"ok\n".to_vec();
        d.extend(std::iter::repeat_n(b'y', 5000));
        d.extend_from_slice(b"\nalso ok\n");
        let l = frame(&d, 1000);
        assert_eq!(l[0], (1, 0, b"ok".to_vec(), true, false));
        assert_eq!(l[1], (2, 3, Vec::new(), true, true));
        assert_eq!(l[2], (3, 5004, b"also ok".to_vec(), true, false));
        // oversized at EOF without LF
        let mut d = b"z\n".to_vec();
        d.extend(std::iter::repeat_n(b'y', 5000));
        let l = frame(&d, 1000);
        assert_eq!(l[1], (2, 2, Vec::new(), false, true));
    }

    #[test]
    fn limit_bounds_reads() {
        let d = b"one\ntwo\nthree\n";
        let l = frame_with_limit(d, 8);
        assert_eq!(l.len(), 2);
        assert_eq!(l[1], (2, 4, b"two".to_vec(), true, false));
    }

    fn frame_with_limit(data: &[u8], limit: u64) -> Vec<(u64, u64, Vec<u8>, bool, bool)> {
        let mut f = LineFramer::new(Cursor::new(data.to_vec()), limit, 1024);
        let mut out = Vec::new();
        while let Some(l) = f.next_line().unwrap() {
            out.push((l.no, l.offset, l.bytes.to_vec(), l.has_lf, l.oversized));
        }
        out
    }

    #[test]
    fn cr_only_at_end_of_line_is_stripped_not_inside() {
        let l = frame(b"a\rb\rc\r\n", 100);
        assert_eq!(l[0].2, b"a\rb\rc".to_vec());
    }
}
