//! Bounded direct child execution. Never invokes a shell or logs child data.
use std::borrow::Cow;
use std::io::{self, Read, Write};
use std::os::fd::AsFd;
use std::os::unix::process::CommandExt;
use std::process::{Child, Command, ExitStatus, Output, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

#[derive(Debug, Clone, Copy)]
pub struct Limits {
    pub deadline: Instant,
    pub stdout_bytes: usize,
    pub stderr_bytes: usize,
}
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Stream {
    Stdout,
    Stderr,
}
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Error {
    Deadline,
    OutputLimit(Stream),
    /// The child never started; retrying cannot repeat its side effects.
    Spawn(io::ErrorKind),
    Io(io::ErrorKind),
}
impl From<io::Error> for Error {
    fn from(error: io::Error) -> Self {
        Self::Io(error.kind())
    }
}
impl std::fmt::Display for Error {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Deadline => f.write_str("process deadline exceeded"),
            Self::OutputLimit(stream) => write!(f, "process {stream:?} limit exceeded"),
            Self::Spawn(kind) | Self::Io(kind) => write!(f, "process I/O failed ({kind:?})"),
        }
    }
}
impl std::error::Error for Error {}

struct OwnedChild(Child);
impl Drop for OwnedChild {
    fn drop(&mut self) {
        // Also end descendants holding pipes after their leader exited. Never
        // wait for those pipes, or for a child that cannot be reaped promptly.
        if let Some(pid) = rustix::process::Pid::from_raw(self.0.id() as i32) {
            let _ = rustix::process::kill_process_group(pid, rustix::process::Signal::KILL);
        }
        let until = Instant::now() + Duration::from_millis(250);
        loop {
            match self.0.try_wait() {
                Ok(Some(_)) | Err(_) => break,
                Ok(None) if Instant::now() >= until => break,
                Ok(None) => std::thread::sleep(Duration::from_millis(5)),
            }
        }
    }
}

fn nonblocking(fd: &impl AsFd) -> Result<(), Error> {
    let flags = rustix::fs::fcntl_getfl(fd).map_err(io::Error::from)?;
    rustix::fs::fcntl_setfl(fd, flags | rustix::fs::OFlags::NONBLOCK).map_err(io::Error::from)?;
    Ok(())
}

fn drain(
    pipe: &mut impl Read,
    bytes: &mut Vec<u8>,
    limit: usize,
    stream: Stream,
) -> Result<bool, Error> {
    let mut buffer = [0; 8192];
    match pipe.read(&mut buffer) {
        Ok(0) => Ok(true),
        Ok(n) => {
            if n > limit.saturating_sub(bytes.len()) {
                return Err(Error::OutputLimit(stream));
            }
            bytes.extend_from_slice(&buffer[..n]);
            Ok(false)
        }
        Err(e)
            if matches!(
                e.kind(),
                io::ErrorKind::WouldBlock | io::ErrorKind::Interrupted
            ) =>
        {
            Ok(false)
        }
        Err(e) => Err(e.into()),
    }
}

/// Execute exactly the configured program and argv, overriding stdio and the
/// process group. Nonzero exits are normal outputs. Errors discard output and
/// contain no child-supplied text. Cleanup may take up to 250ms beyond deadline.
pub fn run(command: &mut Command, input: Option<&[u8]>, limits: Limits) -> Result<Output, Error> {
    run_inner(command, input, limits, None)
}

/// Run a child for a background read that may be cancelled when its view closes.
pub fn run_cancellable(
    command: &mut Command,
    limits: Limits,
    cancelled: &AtomicBool,
) -> Result<Output, Error> {
    run_inner(command, None, limits, Some(cancelled))
}

fn run_inner(
    command: &mut Command,
    input: Option<&[u8]>,
    limits: Limits,
    cancelled: Option<&AtomicBool>,
) -> Result<Output, Error> {
    let captured = drive(command, input, limits, false, false, cancelled, |_| {
        Ok(Action::Continue)
    })?
    .ok_or(Error::Io(io::ErrorKind::UnexpectedEof))?;
    Ok(Output {
        status: captured.status.ok_or(Error::Deadline)?,
        stdout: captured.stdout,
        stderr: captured.stderr,
    })
}

pub struct Captured {
    /// None means the deadline expired; stdout and stderr are partial evidence.
    pub status: Option<ExitStatus>,
    pub stdout: Vec<u8>,
    pub stderr: Vec<u8>,
}
/// Preserve collected evidence on deadline, killing the same owned process group.
/// Limits still bound capture; callers choose whether full stdout is affordable.
pub fn capture(command: &mut Command, limits: Limits) -> Result<Captured, Error> {
    drive(command, None, limits, false, true, None, |_| {
        Ok(Action::Continue)
    })?
    .ok_or(Error::Io(io::ErrorKind::UnexpectedEof))
}

pub enum Action {
    Continue,
    Send(Vec<u8>),
    Complete,
}

/// Exchange bounded protocol messages without closing stdin after each request.
/// The callback sees new stdout bytes only. Completion kills/reaps the group;
/// this does not claim that the child exited successfully.
pub fn exchange(
    command: &mut Command,
    initial: &[u8],
    limits: Limits,
    advance: impl FnMut(&[u8]) -> Result<Action, Error>,
) -> Result<(), Error> {
    drive(command, Some(initial), limits, true, false, None, advance).map(|_| ())
}

fn drive(
    command: &mut Command,
    input: Option<&[u8]>,
    limits: Limits,
    interactive: bool,
    capture_timeout: bool,
    cancelled: Option<&AtomicBool>,
    mut advance: impl FnMut(&[u8]) -> Result<Action, Error>,
) -> Result<Option<Captured>, Error> {
    let cancelled = || cancelled.is_some_and(|flag| flag.load(Ordering::Relaxed));
    if cancelled() {
        return Err(Error::Io(io::ErrorKind::Interrupted));
    }
    if Instant::now() >= limits.deadline {
        return Err(Error::Deadline);
    }
    let mut child = OwnedChild(
        command
            .process_group(0)
            .stdin(if input.is_some() {
                Stdio::piped()
            } else {
                Stdio::null()
            })
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .map_err(|e| Error::Spawn(e.kind()))?,
    );
    let mut stdin = child.0.stdin.take();
    let mut stdout = child.0.stdout.take().expect("piped stdout");
    let mut stderr = child.0.stderr.take().expect("piped stderr");
    if let Some(pipe) = &stdin {
        nonblocking(pipe)?;
    }
    nonblocking(&stdout)?;
    nonblocking(&stderr)?;
    let mut pending: Cow<'_, [u8]> = Cow::Borrowed(input.unwrap_or_default());
    let mut written = 0;
    let (mut out, mut err) = (Vec::new(), Vec::new());
    let (mut out_eof, mut err_eof) = (false, false);
    loop {
        if cancelled() {
            return Err(Error::Io(io::ErrorKind::Interrupted));
        }
        if Instant::now() >= limits.deadline {
            if capture_timeout {
                return Ok(Some(Captured {
                    status: None,
                    stdout: out,
                    stderr: err,
                }));
            }
            return Err(Error::Deadline);
        }
        if written == pending.len() && !interactive {
            stdin.take();
        }
        let written_before = written;
        if let Some(pipe) = &mut stdin
            && written < pending.len()
        {
            match pipe.write(&pending[written..]) {
                Ok(0) => {
                    return Err(Error::Io(io::ErrorKind::WriteZero));
                }
                Ok(n) => written += n,
                Err(e) if e.kind() == io::ErrorKind::BrokenPipe => {
                    if interactive {
                        return Err(e.into());
                    }
                    stdin.take();
                }
                Err(e)
                    if matches!(
                        e.kind(),
                        io::ErrorKind::WouldBlock | io::ErrorKind::Interrupted
                    ) => {}
                Err(e) => return Err(e.into()),
            }
        }
        let wrote = written > written_before;
        let before = out.len();
        let err_before = err.len();
        if !out_eof {
            out_eof = drain(&mut stdout, &mut out, limits.stdout_bytes, Stream::Stdout)?;
        }
        if !err_eof {
            err_eof = drain(&mut stderr, &mut err, limits.stderr_bytes, Stream::Stderr)?;
        }
        if interactive && out.len() > before {
            match advance(&out[before..])? {
                Action::Continue => {}
                Action::Send(next) if written == pending.len() && stdin.is_some() => {
                    pending = Cow::Owned(next);
                    written = 0;
                }
                Action::Send(_) => return Err(Error::Io(io::ErrorKind::InvalidData)),
                Action::Complete => {
                    if written != pending.len() {
                        return Err(Error::Io(io::ErrorKind::InvalidData));
                    }
                    if Instant::now() >= limits.deadline {
                        return Err(Error::Deadline);
                    }
                    return Ok(None);
                }
            }
        }
        if interactive && out_eof {
            return Err(Error::Io(io::ErrorKind::UnexpectedEof));
        }
        if let Some(status) = child.0.try_wait()?
            && out_eof
            && err_eof
        {
            return Ok(Some(Captured {
                status: Some(status),
                stdout: out,
                stderr: err,
            }));
        }
        // Drain ready streams without timer pacing. Keep one read per stream
        // per iteration so neither stream nor deadline checks can be starved.
        if !wrote && out.len() == before && err.len() == err_before {
            std::thread::sleep(
                Duration::from_millis(2)
                    .min(limits.deadline.saturating_duration_since(Instant::now())),
            );
        }
    }
}
