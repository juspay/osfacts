//! osfacts-privileged — the opt-in helper for facts the kernel withholds from
//! an ordinary user about other users' processes.
//!
//! Two facts, one capability: another user's working directory
//! (`CAP_SYS_PTRACE` on `readlink /proc/<pid>/cwd`) and which process holds
//! each listening TCP port (the same capability, read from
//! `/proc/<pid>/fdinfo` instead of the `fd` links that would also need
//! `CAP_DAC_READ_SEARCH`).
//!
//! The interface is deliberately tiny, because this process holds a
//! privilege that can read memory:
//!
//! - No arguments, no environment beyond systemd's `LISTEN_PID`/`LISTEN_FDS`.
//! - It never creates a socket. Without exactly one passed listener on fd 3 it
//!   exits non-zero.
//! - One connection at a time: accept, take one fixed host-wide reading, write
//!   it, shut down. A caller cannot choose a target, influence the answer, or
//!   ask a second question. Bytes a caller sends are discarded unread — not
//!   parsed, not logged — because closing a socket with unread bytes queued
//!   turns the answer into a reset on the caller's side.
//! - The answer is a V2 snapshot document followed by an end marker (a socket
//!   carries no exit status, so a cut-off write must not look like a short
//!   one). Only `V`, `S`, `CWD`, `L`, `U` and `E` rows can appear.
//!
//! The privilege itself is granted by the systemd unit shipped beside this
//! binary: its own throwaway user, `CAP_SYS_PTRACE` and nothing else, and a
//! call filter that refuses tracing.

use std::process::ExitCode;
#[cfg(target_os = "linux")]
use std::{
    io::{self, Read, Write},
    net::Shutdown,
    time::Duration,
};

/// systemd's first passed descriptor. Fixed by the socket-activation protocol,
/// and the only descriptor this program will ever treat as its listener.
#[cfg(target_os = "linux")]
const LISTEN_FD: i32 = 3;

/// A caller that does not read must not wedge the next one. Long enough for a
/// host-wide answer over a slow reader, short enough that the queue moves.
#[cfg(target_os = "linux")]
const WRITE_TIMEOUT: Duration = Duration::from_secs(3);

fn main() -> ExitCode {
    if let Some(arg) = std::env::args_os().nth(1) {
        eprintln!(
            "osfacts-privileged: accepts no arguments (got {:?})",
            arg.to_string_lossy()
        );
        return ExitCode::from(2);
    }
    #[cfg(target_os = "linux")]
    {
        linux_main()
    }
    #[cfg(not(target_os = "linux"))]
    {
        eprintln!("osfacts-privileged: unsupported on this platform");
        ExitCode::from(1)
    }
}

#[cfg(target_os = "linux")]
fn linux_main() -> ExitCode {
    let listener = match passed_listener() {
        Ok(listener) => listener,
        Err(message) => {
            eprintln!("osfacts-privileged: {message}");
            return ExitCode::from(1);
        }
    };
    // Learned once: the socket mount is a property of the kernel, and the
    // program's own passed listener is the descriptor every deployment is
    // guaranteed to have. Failure is not fatal — cwd is still answerable — but
    // every answer then names the ports facet blind rather than guessing.
    let socket_mnt = osfacts::linux::socket_mount_id(LISTEN_FD).ok();
    serve(listener, socket_mnt)
}

/// fd 3, and only when systemd really passed it to THIS process.
///
/// `LISTEN_PID` is the guard against inheriting an unrelated fd 3 from an
/// ancestor: systemd sets it to the pid of the service it starts, and a
/// mismatch means this is not that service. The socket check keeps a
/// misconfigured unit from turning a pipe or a file into an accept loop.
#[cfg(target_os = "linux")]
fn passed_listener() -> Result<std::os::unix::net::UnixListener, String> {
    use std::os::fd::FromRawFd;

    let pid = std::env::var("LISTEN_PID")
        .ok()
        .and_then(|value| value.parse::<u32>().ok());
    let fds = std::env::var("LISTEN_FDS")
        .ok()
        .and_then(|value| value.parse::<u32>().ok());
    if pid != Some(std::process::id()) || fds != Some(1) {
        return Err(
            "expected systemd socket activation (LISTEN_PID must be this process, LISTEN_FDS must be 1)"
                .into(),
        );
    }
    let target = std::fs::read_link(format!("/proc/self/fd/{LISTEN_FD}"))
        .map_err(|err| format!("cannot inspect fd {LISTEN_FD}: {err}"))?;
    if !target.to_string_lossy().starts_with("socket:[") {
        return Err(format!("fd {LISTEN_FD} is not a socket"));
    }
    // SAFETY: the checks above establish that fd 3 is an open socket this
    // process inherited, and ownership moves into `UnixListener` exactly once.
    Ok(unsafe { std::os::unix::net::UnixListener::from_raw_fd(LISTEN_FD) })
}

#[cfg(target_os = "linux")]
fn serve(listener: std::os::unix::net::UnixListener, socket_mnt: Option<u64>) -> ExitCode {
    loop {
        let stream = match listener.accept() {
            Ok((stream, _)) => stream,
            Err(err) if err.kind() == io::ErrorKind::Interrupted => continue,
            Err(err) => {
                eprintln!("osfacts-privileged: accept failed: {err}");
                return ExitCode::from(1);
            }
        };
        // A write failure costs this caller its answer and nothing else: the
        // next connection is still served.
        if let Err(err) = answer(stream, socket_mnt) {
            eprintln!("osfacts-privileged: write failed: {err}");
        }
    }
}

#[cfg(target_os = "linux")]
fn answer(stream: std::os::unix::net::UnixStream, socket_mnt: Option<u64>) -> io::Result<()> {
    stream.set_write_timeout(Some(WRITE_TIMEOUT))?;
    let snapshot = osfacts::linux::privileged_snapshot(socket_mnt);
    discard_pending(&stream);
    {
        let mut out = io::BufWriter::new(&stream);
        snapshot.write_tsv_terminated(&mut out)?;
        out.flush()?;
    }
    discard_pending(&stream);
    stream.shutdown(Shutdown::Write)
}

/// Throw away whatever a caller sent, without interpreting a byte of it.
///
/// The program has no use for input, and closes the connection as soon as the
/// answer is written. Linux turns "close with unread bytes queued" into a
/// reset that can discard the answer before the caller reads it, so the queue
/// has to be empty. Bounded and non-blocking: a caller that floods must not
/// hold the one-at-a-time loop, and a closed write half (`Ok(0)`) ends it.
#[cfg(target_os = "linux")]
fn discard_pending(stream: &std::os::unix::net::UnixStream) {
    const CHUNKS: usize = 16;
    let mut sink = [0u8; 4096];
    if stream.set_nonblocking(true).is_err() {
        return;
    }
    for _ in 0..CHUNKS {
        match (&*stream).read(&mut sink) {
            Ok(0) => break,
            Ok(_) => {}
            Err(_) => break,
        }
    }
    let _ = stream.set_nonblocking(false);
}
