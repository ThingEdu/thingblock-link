//! The log writer. Logging must never be able to take the helper down.
//!
//! The desktop shell reads our stdout through a pipe. When the shell dies abruptly (killed,
//! crashed) that pipe has no reader and every write fails; `tracing`'s default writer then reports
//! the failure on stderr — also that pipe — and panics. The panic landed in the task that waits for
//! the shell's shutdown signal (stdin closing), so the helper never quit and stayed behind with the
//! port and the arduino-cli daemon. A log line that cannot be delivered is simply dropped.

use std::io::{self, Write};

/// `Write` for the log that reports success even when the destination is gone.
pub struct Lossy<W>(pub W);

impl<W: Write> Write for Lossy<W> {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        Ok(self.0.write(buf).unwrap_or(buf.len()))
    }

    fn flush(&mut self) -> io::Result<()> {
        let _ = self.0.flush();
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// What a writer to a pipe nobody reads returns.
    struct Broken;

    impl Write for Broken {
        fn write(&mut self, _: &[u8]) -> io::Result<usize> {
            Err(io::ErrorKind::BrokenPipe.into())
        }
        fn flush(&mut self) -> io::Result<()> {
            Err(io::ErrorKind::BrokenPipe.into())
        }
    }

    #[test]
    fn a_broken_pipe_is_not_an_error_for_the_log() {
        let mut out = Lossy(Broken);
        assert_eq!(out.write(b"line\n").unwrap(), 5);
        out.flush().unwrap();
    }
}
