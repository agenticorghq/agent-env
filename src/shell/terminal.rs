use std::borrow::Cow;
use std::io::{self, Write};

pub fn sanitize(s: &str) -> Cow<'_, str> {
    if !s.chars().any(char::is_control) {
        return Cow::Borrowed(s);
    }
    let mut clean = String::with_capacity(s.len() + 8);
    for c in s.chars() {
        if c.is_control() {
            clean.extend(c.escape_default());
        } else {
            clean.push(c);
        }
    }
    Cow::Owned(clean)
}

pub fn escape_json_controls(json: String) -> String {
    let is_raw_control = |c: char| ('\u{7f}'..='\u{9f}').contains(&c);
    if !json.chars().any(is_raw_control) {
        return json;
    }
    let mut escaped = String::with_capacity(json.len() + 16);
    for c in json.chars() {
        if is_raw_control(c) {
            escaped.push_str(&format!("\\u{:04x}", u32::from(c)));
        } else {
            escaped.push(c);
        }
    }
    escaped
}

#[derive(Debug)]
pub struct StdoutClosed;

impl std::fmt::Display for StdoutClosed {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("stdout was closed by its reader")
    }
}

impl std::error::Error for StdoutClosed {}

pub fn stdout() -> Stdout {
    Stdout(anstream::stdout())
}

pub struct Stdout(anstream::Stdout);

fn tag_closed(err: io::Error) -> io::Error {
    if err.kind() == io::ErrorKind::BrokenPipe {
        io::Error::new(io::ErrorKind::BrokenPipe, StdoutClosed)
    } else {
        err
    }
}

impl Write for Stdout {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        self.0.write(buf).map_err(tag_closed)
    }

    fn flush(&mut self) -> io::Result<()> {
        self.0.flush().map_err(tag_closed)
    }
}
