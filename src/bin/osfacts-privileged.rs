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
//! - It never creates a socket and never reads from one. Without exactly one
//!   passed listener on fd 3 it exits non-zero.
//! - One connection at a time: accept, take one fixed host-wide reading, write
//!   it, shut down. A caller cannot choose a target, send input, or ask a
//!   second question.
//! - The answer is a V2 snapshot document followed by an end marker (a socket
//!   carries no exit status, so a cut-off write must not look like a short
//!   one). Only `V`, `S`, `CWD`, `L`, `U` and `E` rows can appear.
//! - A caller that writes before reading still gets the whole answer, then
//!   `ECONNRESET` instead of EOF: that is the kernel reporting bytes nobody
//!   read. Completeness is the end marker, never a polite close.
//!
//! The privilege itself is granted by the systemd unit shipped beside this
//! binary: its own throwaway user, `CAP_SYS_PTRACE` and nothing else, and a
//! call filter that refuses tracing.

use std::process::ExitCode;
#[cfg(target_os = "linux")]
use std::{io, net::Shutdown, time::Duration};

/// systemd's first passed descriptor. Fixed by the socket-activation protocol,
/// and the only descriptor this program will ever treat as its listener.
#[cfg(target_os = "linux")]
const LISTEN_FD: i32 = 3;

/// ONE deadline for the whole answer. A caller that does not read must not
/// wedge the next one; a caller that reads a trickle must not hold the loop
/// for the length of the document either.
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
    // every answer then names the ports facet blind, with this read's own
    // errno rather than a guessed one.
    let socket_mnt = osfacts::linux::socket_mount_id(LISTEN_FD);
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
    let target = std::fs::read_link(format!("/proc/self/fd/{LISTEN_FD}"))
        .map_err(|err| format!("cannot inspect fd {LISTEN_FD}: {err}"))?;
    activation_error(pid, fds, &target.to_string_lossy(), std::process::id())?;
    // SAFETY: the checks above establish that fd 3 is an open socket this
    // process inherited, and ownership moves into `UnixListener` exactly once.
    Ok(unsafe { std::os::unix::net::UnixListener::from_raw_fd(LISTEN_FD) })
}

/// The decision `passed_listener` makes, apart from the fds it reads.
///
/// `LISTEN_PID` is the guard against inheriting an unrelated fd 3 from an
/// ancestor: systemd sets it to the pid of the service it starts, and a
/// mismatch means this is not that service. The socket check keeps a
/// misconfigured unit from turning a pipe or a file into an accept loop.
#[cfg(target_os = "linux")]
fn activation_error(
    pid: Option<u32>,
    fds: Option<u32>,
    target: &str,
    own_pid: u32,
) -> Result<(), String> {
    if pid != Some(own_pid) || fds != Some(1) {
        return Err(
            "expected systemd socket activation (LISTEN_PID must be this process, LISTEN_FDS must be 1)"
                .into(),
        );
    }
    if !target.starts_with("socket:[") {
        return Err(format!("fd {LISTEN_FD} is not a socket"));
    }
    Ok(())
}

#[cfg(target_os = "linux")]
fn serve(listener: std::os::unix::net::UnixListener, socket_mnt: Result<u64, i32>) -> ExitCode {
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
fn answer(stream: std::os::unix::net::UnixStream, socket_mnt: Result<u64, i32>) -> io::Result<()> {
    let mut snapshot = osfacts::linux::privileged_snapshot(socket_mnt);
    osfacts::linux::write_terminated_with_deadline(&mut snapshot, &stream, WRITE_TIMEOUT)?;
    stream.shutdown(Shutdown::Write)
}

#[cfg(all(test, target_os = "linux"))]
mod tests {
    use super::activation_error;

    #[test]
    fn another_process_listen_pid_is_refused() {
        assert!(activation_error(Some(2), Some(1), "socket:[1]", 1).is_err());
    }

    #[test]
    fn more_than_one_passed_descriptor_is_refused() {
        assert!(activation_error(Some(1), Some(2), "socket:[1]", 1).is_err());
    }

    #[test]
    fn a_non_socket_descriptor_is_refused() {
        assert!(activation_error(Some(1), Some(1), "/dev/null", 1).is_err());
    }

    #[test]
    fn one_passed_socket_is_accepted() {
        assert!(activation_error(Some(1), Some(1), "socket:[9]", 1).is_ok());
    }
}
