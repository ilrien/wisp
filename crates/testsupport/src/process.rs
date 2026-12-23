//! Owner for the trusted fixture child only, NOT an arbitrary plugin supervisor.
use std::io::{self, BufRead, BufReader, Read, Write};
use std::path::Path;
use std::process::{Child, ChildStdin, Command, ExitStatus, Stdio};
use std::sync::mpsc::{self, Receiver};
use std::thread::{self, JoinHandle};
use std::time::Duration;

#[derive(Debug, Clone, Copy)]
pub enum CommandStep {
    Next,
    Cancel,
    Die,
}

#[derive(Debug, PartialEq, Eq)]
pub enum Reply {
    Ready,
    Chunk(Vec<u8>),
    Finished,
    Cancelled,
    Eof,
}

/// Each receive has a real-time watchdog; test causality uses replies, not time.
/// Drop kills/reaps the child and joins its bounded stdout reader.
#[derive(Debug)]
pub struct FixtureProcess {
    child: Child,
    input: Option<ChildStdin>,
    replies: Option<Receiver<io::Result<Reply>>>,
    reader: Option<JoinHandle<()>>,
    watchdog: Duration,
    status: Option<ExitStatus>,
    eof: bool,
}

impl FixtureProcess {
    /// Caller supplies the Cargo-built fixture binary, never shell source.
    pub fn spawn(binary: &Path, watchdog: Duration) -> io::Result<Self> {
        if watchdog.is_zero() || watchdog > Duration::from_secs(30) {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "watchdog must be >0 and <=30s",
            ));
        }
        let mut child = Command::new(binary)
            .env_clear()
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()?;
        let input = child.stdin.take();
        let stdout = child.stdout.take().expect("piped stdout");
        let (tx, rx) = mpsc::sync_channel(1);
        let reader = thread::spawn(move || {
            let mut stdout = BufReader::new(stdout);
            loop {
                let mut line = Vec::new();
                let result = (&mut stdout)
                    .take(64)
                    .read_until(b'\n', &mut line)
                    .and_then(|n| parse_reply(n, &line));
                let terminal = matches!(&result, Ok(Reply::Eof) | Err(_));
                if tx.send(result).is_err() || terminal {
                    break;
                }
            }
        });
        Ok(Self {
            child,
            input,
            replies: Some(rx),
            reader: Some(reader),
            watchdog,
            status: None,
            eof: false,
        })
    }

    /// Fixed, tiny commands cannot fill the pipe when used request/reply style.
    pub fn request(&mut self, step: CommandStep) -> io::Result<Reply> {
        let input = self
            .input
            .as_mut()
            .ok_or_else(|| io::Error::new(io::ErrorKind::BrokenPipe, "fixture stopped"))?;
        input.write_all(match step {
            CommandStep::Next => b"NEXT\n",
            CommandStep::Cancel => b"CANCEL\n",
            CommandStep::Die => b"DIE\n",
        })?;
        input.flush()?;
        self.receive()
    }

    pub fn receive(&mut self) -> io::Result<Reply> {
        let receiver = self
            .replies
            .as_ref()
            .ok_or_else(|| io::Error::new(io::ErrorKind::BrokenPipe, "fixture stopped"))?;
        match receiver.recv_timeout(self.watchdog) {
            Ok(result) => {
                self.eof = matches!(result, Ok(Reply::Eof));
                result
            }
            Err(error) => {
                let kind = match error {
                    mpsc::RecvTimeoutError::Timeout => io::ErrorKind::TimedOut,
                    mpsc::RecvTimeoutError::Disconnected => io::ErrorKind::UnexpectedEof,
                };
                self.stop()?;
                Err(io::Error::new(kind, "fixture receive failed"))
            }
        }
    }

    /// Reap a known exited child after EOF, or terminate a still-live fixture.
    /// Idempotent; never waits for cooperative cancellation from the child.
    pub fn stop(&mut self) -> io::Result<ExitStatus> {
        if let Some(status) = self.status {
            return Ok(status);
        }
        self.input.take();
        self.replies.take(); // release a reader blocked on bounded send
                             // This trusted fixture never closes stdout before exiting; after EOF
                             // wait preserves its natural exit code rather than racing it with kill.
        let status = if self.eof {
            self.child.wait()?
        } else {
            match self.child.try_wait()? {
                Some(status) => status,
                None => {
                    // A concurrent exit may make kill fail; wait still reaps it.
                    let _ = self.child.kill();
                    self.child.wait()?
                }
            }
        };
        self.status = Some(status);
        if let Some(reader) = self.reader.take() {
            reader
                .join()
                .map_err(|_| io::Error::other("fixture reader panicked"))?;
        }
        Ok(status)
    }
}

impl Drop for FixtureProcess {
    fn drop(&mut self) {
        let _ = self.stop();
    }
}

fn parse_reply(n: usize, line: &[u8]) -> io::Result<Reply> {
    Ok(match (n, line) {
        (0, _) => Reply::Eof,
        (_, b"READY\n") => Reply::Ready,
        (_, b"CHUNK a\n") => Reply::Chunk(b"a".to_vec()),
        (_, b"CHUNK b\n") => Reply::Chunk(b"b".to_vec()),
        (_, b"FINISHED\n") => Reply::Finished,
        (_, b"CANCELLED\n") => Reply::Cancelled,
        _ => {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "invalid or oversized fixture reply",
            ))
        }
    })
}
