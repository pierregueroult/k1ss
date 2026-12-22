//! Build logs, masked before they reach the disk.
//!
//! Masking works line by line: every secret value of at least
//! [`MIN_SECRET_BYTES`] is replaced by `****` wherever it appears whole in a
//! line, overlapping values included. A value printed across two lines is not
//! recognized; a multi-line value is masked through each of its lines.
#![cfg_attr(
    not(test),
    expect(dead_code, reason = "the build queue writes the build logs")
)]

use std::{
    cmp::Reverse,
    collections::VecDeque,
    fs::{File, OpenOptions},
    io::{self, Write},
    os::unix::fs::OpenOptionsExt,
    path::Path,
};

const MASK: &str = "****";
/// Shorter values would mask ordinary words of the output.
const MIN_SECRET_BYTES: usize = 4;
/// Lines kept for the error message and written after the truncation marker.
const TAIL_LINES: usize = 200;
/// The longest line written, so that the kept tail stays small.
const MAX_LINE_BYTES: usize = 16 * 1024;
const LOG_TRUNCATED: &str = "… log truncated …";
const LINE_TRUNCATED: &str = "… line truncated …";

pub(crate) struct LogSink {
    file: File,
    secrets: Vec<String>,
    cap: u64,
    written: u64,
    /// Lines left out of the file once it reached the cap.
    dropped: usize,
    tail: VecDeque<String>,
    finished: bool,
}

impl LogSink {
    /// Creates or truncates the log at `path`, readable by the controller only.
    /// The file stops growing at `cap` bytes; [`Self::finish`] then appends the
    /// last lines behind a marker.
    pub(crate) fn new(path: &Path, secrets: Vec<String>, cap: u64) -> io::Result<Self> {
        let file = OpenOptions::new()
            .create(true)
            .write(true)
            .truncate(true)
            .mode(0o600)
            .open(path)?;
        let mut sink = Self {
            file,
            secrets: Vec::new(),
            cap,
            written: 0,
            dropped: 0,
            tail: VecDeque::with_capacity(TAIL_LINES),
            finished: false,
        };
        for secret in &secrets {
            sink.mask(secret);
        }
        Ok(sink)
    }

    /// Masks `value` in every line written from now on.
    pub(crate) fn mask(&mut self, value: &str) {
        for part in value.split(['\n', '\r']) {
            if part.len() >= MIN_SECRET_BYTES && !self.secrets.iter().any(|known| known == part) {
                self.secrets.push(part.to_owned());
            }
        }
        // Longest first, as the occurrences found are merged into masked ranges
        // the order does not change the result, only keeps it predictable.
        self.secrets.sort_by_key(|secret| Reverse(secret.len()));
    }

    pub(crate) fn write_line(&mut self, text: &str) -> io::Result<()> {
        let masked = self.masked(text);
        self.record(masked)
    }

    /// Writes a line whose end was cut by the reader. A secret may have been cut
    /// in the middle: its visible beginning is dropped with the rest.
    pub(crate) fn write_cut_line(&mut self, text: &str) -> io::Result<()> {
        let masked = self.masked(text);
        let kept = masked.len() - self.partial_secret_suffix(&masked);
        let mut line = masked[..kept].to_owned();
        line.push_str(LINE_TRUNCATED);
        self.record(line)
    }

    /// Appends the lines left out after the cap, once. Later lines are then
    /// only kept for [`Self::tail`]. Without truncation, nothing changes and
    /// later lines are still written.
    pub(crate) fn finish(&mut self) -> io::Result<()> {
        if self.finished || self.dropped == 0 {
            return Ok(());
        }
        self.finished = true;
        let skip = self.tail.len().saturating_sub(self.dropped);
        let mut text = format!("{LOG_TRUNCATED}\n");
        for line in self.tail.iter().skip(skip) {
            text.push_str(line);
            text.push('\n');
        }
        self.file.write_all(text.as_bytes())
    }

    /// The last `lines` lines, masked, for an error message.
    pub(crate) fn tail(&self, lines: usize) -> String {
        let skip = self.tail.len().saturating_sub(lines);
        self.tail
            .iter()
            .skip(skip)
            .map(String::as_str)
            .collect::<Vec<_>>()
            .join("\n")
    }

    fn record(&mut self, mut line: String) -> io::Result<()> {
        if line.len() > MAX_LINE_BYTES {
            let mut end = MAX_LINE_BYTES;
            while !line.is_char_boundary(end) {
                end -= 1;
            }
            line.truncate(end);
            line.push_str(LINE_TRUNCATED);
        }
        let size = line.len() as u64 + 1;
        if self.finished {
            // Nothing is written after the truncated tail.
        } else if self.dropped == 0 && self.written + size <= self.cap {
            let mut text = String::with_capacity(line.len() + 1);
            text.push_str(&line);
            text.push('\n');
            self.file.write_all(text.as_bytes())?;
            self.written += size;
        } else {
            self.dropped += 1;
        }
        if self.tail.len() == TAIL_LINES {
            self.tail.pop_front();
        }
        self.tail.push_back(line);
        Ok(())
    }

    fn masked(&self, text: &str) -> String {
        let mut hidden = Vec::<(usize, usize)>::new();
        for secret in &self.secrets {
            let mut from = 0;
            while let Some(found) = text[from..].find(secret.as_str()) {
                let start = from + found;
                hidden.push((start, start + secret.len()));
                // Overlapping occurrences: resume after the first character.
                from = start + text[start..].chars().next().map_or(1, char::len_utf8);
            }
        }
        if hidden.is_empty() {
            return text.to_owned();
        }
        hidden.sort_unstable();
        let mut masked = String::with_capacity(text.len());
        let mut copied = 0;
        let mut index = 0;
        while index < hidden.len() {
            let (start, mut end) = hidden[index];
            index += 1;
            while index < hidden.len() && hidden[index].0 <= end {
                end = end.max(hidden[index].1);
                index += 1;
            }
            masked.push_str(&text[copied..start]);
            masked.push_str(MASK);
            copied = end;
        }
        masked.push_str(&text[copied..]);
        masked
    }

    /// The length of the longest end of `line` that begins a secret.
    fn partial_secret_suffix(&self, line: &str) -> usize {
        self.secrets
            .iter()
            .flat_map(|secret| {
                (1..secret.len())
                    .rev()
                    .filter(|&length| secret.is_char_boundary(length))
                    .find(|&length| line.ends_with(&secret[..length]))
            })
            .max()
            .unwrap_or(0)
    }
}

#[cfg(test)]
mod tests {
    use std::fs;

    use super::*;

    const MIB: u64 = 1024 * 1024;

    #[test]
    fn log_masks_every_secret_occurrence() -> io::Result<()> {
        let directory = tempfile::tempdir()?;
        let path = directory.path().join("build.log");
        let mut sink = LogSink::new(&path, vec!["s3cr3t-value".into(), "abc".into()], MIB)?;
        sink.write_line("token=s3cr3t-value and s3cr3t-value")?;
        sink.write_line("abc is too short to mask")?;
        sink.finish()?;
        assert_eq!(
            fs::read_to_string(&path)?,
            "token=**** and ****\nabc is too short to mask\n"
        );
        assert_eq!(
            sink.tail(1),
            "abc is too short to mask",
            "the tail is masked too"
        );
        assert_eq!(
            sink.tail(5),
            "token=**** and ****\nabc is too short to mask"
        );
        sink.write_line("after finish")?;
        assert!(fs::read_to_string(&path)?.ends_with("mask\nafter finish\n"));
        Ok(())
    }

    #[test]
    fn log_masks_overlapping_and_multiline_secrets() -> io::Result<()> {
        let directory = tempfile::tempdir()?;
        let path = directory.path().join("build.log");
        let mut sink = LogSink::new(&path, vec!["abcdef".into()], MIB)?;
        sink.mask("efghij");
        sink.mask("-----BEGIN KEY-----\nbG9uZy1rZXktYm9keQ==\n-----END KEY-----\n");
        sink.write_line("x abcdefghij y")?;
        sink.write_line("#7 0.21 bG9uZy1rZXktYm9keQ==")?;
        sink.finish()?;
        assert_eq!(fs::read_to_string(&path)?, "x **** y\n#7 0.21 ****\n");
        Ok(())
    }

    #[test]
    fn log_drops_a_partial_secret_at_the_end_of_a_cut_line() -> io::Result<()> {
        let directory = tempfile::tempdir()?;
        let path = directory.path().join("build.log");
        let mut sink = LogSink::new(&path, vec!["s3cr3t-value".into()], MIB)?;
        sink.write_cut_line("output s3cr3t-value then s3cr3t")?;
        sink.finish()?;
        assert_eq!(
            fs::read_to_string(&path)?,
            "output **** then … line truncated …\n"
        );
        Ok(())
    }

    #[test]
    fn log_stops_at_cap_and_keeps_the_tail() -> io::Result<()> {
        let directory = tempfile::tempdir()?;
        let path = directory.path().join("build.log");
        let cap = 8 * MIB;
        let mut sink = LogSink::new(&path, Vec::new(), cap)?;
        // 1 KiB lines, 9 MiB in all.
        let lines = 9 * 1024;
        for index in 0..lines {
            sink.write_line(&format!("{index:08} {}", "x".repeat(1014)))?;
        }
        sink.finish()?;
        let log = fs::read_to_string(&path)?;
        let (head, tail) = log
            .split_once("… log truncated …\n")
            .expect("truncation marker");
        assert!(head.len() as u64 <= cap);
        assert!(head.ends_with('\n'));
        let kept = tail.lines().collect::<Vec<_>>();
        assert_eq!(kept.len(), 200);
        assert!(kept[0].starts_with(&format!("{:08} ", lines - 200)));
        assert!(kept[199].starts_with(&format!("{:08} ", lines - 1)));
        assert!(log.ends_with('\n'));
        sink.write_line("after finish")?;
        sink.finish()?;
        assert_eq!(fs::read_to_string(&path)?, log);
        Ok(())
    }
}
