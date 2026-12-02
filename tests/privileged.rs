//! The privileged helper's hermetic contract.
//!
//! Nothing here needs a capability: the helper reads its own uid's processes,
//! which is exactly what makes the wire shape, the two socket readers and the
//! systemd handshake testable as an ordinary user. Privilege itself is proven
//! in the NixOS VM check.

#![cfg(target_os = "linux")]

use std::io::{BufRead, BufReader, Read, Write};
use std::os::fd::AsRawFd;
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::{Mutex, MutexGuard};
use std::time::Duration;
use tempfile::{tempdir, TempDir};

/// The harness runs tests as threads of one process. Several of these tests
/// read THIS process's descriptor table, and a sibling test opening a socket
/// mid-walk is a real race — not a bug in the reader. One lock serialises
/// them, which also keeps a dozen host-wide helper scans from competing.
fn serial() -> MutexGuard<'static, ()> {
    static SERIAL: Mutex<()> = Mutex::new(());
    SERIAL
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

/// The helper, served through the test's stand-in for systemd
/// (`osfacts-listener --serve`), which owns the socket path and the child.
struct Helper {
    child: Child,
    _dir: TempDir,
    path: PathBuf,
}

impl Drop for Helper {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

fn start_helper() -> Helper {
    let dir = tempdir().expect("temp dir");
    let path = dir.path().join("snapshot.sock");
    let mut child = Command::new(env!("CARGO_BIN_EXE_osfacts-listener"))
        .arg("--serve")
        .arg(env!("CARGO_BIN_EXE_osfacts-privileged"))
        .arg(&path)
        .stdout(Stdio::piped())
        .spawn()
        .expect("spawn the systemd stand-in");
    let mut ready = String::new();
    BufReader::new(child.stdout.take().expect("stand-in stdout"))
        .read_line(&mut ready)
        .expect("read the stand-in's ready line");
    assert_eq!(ready.trim(), "serving");
    Helper {
        child,
        _dir: dir,
        path,
    }
}

fn ask(path: &Path) -> String {
    let mut stream = UnixStream::connect(path).expect("connect to the helper");
    stream
        .set_read_timeout(Some(Duration::from_secs(30)))
        .expect("read timeout");
    let mut body = String::new();
    stream.read_to_string(&mut body).expect("read the answer");
    body
}

/// A parked TCP listener with a known working directory, so the helper's cwd
/// and port claims can both be pinned to it.
struct TcpChild {
    child: Child,
    pid: u32,
    port: u16,
}

impl Drop for TcpChild {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

fn spawn_tcp_in(dir: &Path) -> TcpChild {
    let mut child = Command::new(env!("CARGO_BIN_EXE_osfacts-listener"))
        .arg("127.0.0.1")
        .current_dir(dir)
        .stdout(Stdio::piped())
        .spawn()
        .expect("spawn listener");
    let pid = child.id();
    let mut line = String::new();
    BufReader::new(child.stdout.take().expect("listener stdout"))
        .read_line(&mut line)
        .expect("read listener port");
    let port = line.trim().parse().expect("listener port");
    TcpChild { child, pid, port }
}

fn row_tags(body: &str) -> Vec<&str> {
    body.lines()
        .map(|line| line.split('\t').next().unwrap())
        .collect()
}

#[test]
fn both_socket_readers_see_the_same_inodes() {
    let _serial = serial();
    // A socket this test holds is how the socket mount is learned; every
    // socket file lives on that one kernel mount.
    let dir = tempdir().expect("temp dir");
    let held = UnixListener::bind(dir.path().join("probe")).expect("bind probe");
    let socket_mnt =
        osfacts::linux::socket_mount_id(held.as_raw_fd()).expect("learn the socket mount");

    let child = spawn_tcp_in(dir.path());
    let via_fd = osfacts::linux::socket_inodes(child.pid).expect("fd links");
    let via_fdinfo =
        osfacts::linux::fdinfo_socket_inodes(child.pid, socket_mnt).expect("fdinfo entries");
    assert_eq!(
        via_fd, via_fdinfo,
        "the two readers must agree on the child's sockets"
    );
    assert!(
        !via_fd.is_empty(),
        "the parked listener's socket was missed"
    );

    let me = std::process::id();
    let self_fd = osfacts::linux::socket_inodes(me).expect("own fd links");
    let self_fdinfo =
        osfacts::linux::fdinfo_socket_inodes(me, socket_mnt).expect("own fdinfo entries");
    assert_eq!(
        self_fd, self_fdinfo,
        "the two readers must agree on this process's sockets"
    );
    assert!(
        !self_fd.is_empty(),
        "this process's probe socket was missed"
    );
}

#[test]
fn helper_answers_a_well_formed_document_about_its_child() {
    let _serial = serial();
    let helper = start_helper();
    let dir = tempdir().expect("temp dir");
    let child = spawn_tcp_in(dir.path());
    let body = ask(&helper.path);

    let lines: Vec<&str> = body.lines().collect();
    assert_eq!(lines.first(), Some(&"V\t2"), "version line first: {body}");
    assert_eq!(lines.last(), Some(&"Z"), "end marker last: {body}");
    let allowed = ["V", "S", "CWD", "L", "U", "E", "Z"];
    for tag in row_tags(&body) {
        assert!(
            allowed.contains(&tag),
            "row kind {tag:?} is outside the helper's fixed answer\n{body}"
        );
    }

    let cwd = std::fs::canonicalize(dir.path()).expect("canonical temp dir");
    let cwd_row = format!(
        "CWD\t{}\t{}",
        child.pid,
        osfacts::encode_tsv_string(cwd.to_str().expect("utf8 cwd"))
    );
    assert!(
        lines.contains(&cwd_row.as_str()),
        "expected {cwd_row:?} in answer\n{body}"
    );

    let port = child.port.to_string();
    let listener = lines
        .iter()
        .find(|line| {
            let f: Vec<&str> = line.split('\t').collect();
            f.len() == 6 && f[0] == "L" && f[2] == child.pid.to_string() && f[4] == port
        })
        .unwrap_or_else(|| panic!("no claimed L row for pid {} port {port}\n{body}", child.pid));
    assert_eq!(listener.split('\t').nth(1), Some("claimed"));
}

#[test]
fn client_bytes_change_nothing_in_the_answer() {
    let _serial = serial();
    let helper = start_helper();
    let mut stream = UnixStream::connect(&helper.path).expect("connect");
    // The helper discards its read half, so a write that loses the race to
    // that shutdown is reported as `EPIPE` — either way, no byte reaches the
    // answer.
    match stream.write_all(b"an answer is not a request\n") {
        Ok(()) => {}
        Err(err) if err.kind() == std::io::ErrorKind::BrokenPipe => {}
        Err(err) => panic!("write to the helper failed: {err}"),
    }
    let mut body = String::new();
    stream.read_to_string(&mut body).expect("read answer");
    assert!(body.starts_with("V\t2\n"), "{body}");
    assert!(body.ends_with("Z\n"), "{body}");
}

#[test]
fn a_second_connection_is_answered() {
    let _serial = serial();
    let helper = start_helper();
    let first = ask(&helper.path);
    let second = ask(&helper.path);
    assert!(first.ends_with("Z\n"), "{first}");
    assert!(second.ends_with("Z\n"), "{second}");
}

#[test]
fn a_client_that_never_reads_does_not_wedge_the_next() {
    let _serial = serial();
    let helper = start_helper();
    // Held open, never read: the server's write may block until its timeout.
    let _stalled = UnixStream::connect(&helper.path).expect("stalled connect");
    let answer = ask(&helper.path);
    assert!(answer.starts_with("V\t2\n"), "{answer}");
    assert!(answer.ends_with("Z\n"), "{answer}");
}

#[test]
fn any_argument_is_a_usage_error() {
    let _serial = serial();
    let out = Command::new(env!("CARGO_BIN_EXE_osfacts-privileged"))
        .arg("--help")
        .output()
        .expect("run with an argument");
    assert_eq!(out.status.code(), Some(2), "usage exits 2");
    assert!(out.stdout.is_empty(), "nothing is served on a usage path");
    assert!(!out.stderr.is_empty(), "the refusal says why");
}

#[test]
fn without_a_passed_listener_it_exits_non_zero() {
    let _serial = serial();
    let out = Command::new(env!("CARGO_BIN_EXE_osfacts-privileged"))
        .env_remove("LISTEN_PID")
        .env_remove("LISTEN_FDS")
        .output()
        .expect("run without socket activation");
    assert!(!out.status.success());
    assert!(
        out.stdout.is_empty(),
        "nothing is served without a listener"
    );
    assert!(!out.stderr.is_empty());
}

/// The same precondition as `tests/unreadable.rs`: pid 1 is a foreign uid on a
/// real host, and the nix sandbox may make it the builder's own process.
#[test]
fn a_foreign_pid_is_unreadable_without_the_capability() {
    let _serial = serial();
    if std::fs::read_link("/proc/1/cwd").is_ok() {
        eprintln!(
            "note: /proc/1/cwd is readable (nix sandbox topology); \
             foreign-pid fixture N/A"
        );
        return;
    }
    let helper = start_helper();
    let body = ask(&helper.path);
    for facet in ["cwd", "ports"] {
        let row = body
            .lines()
            .find(|line| line.starts_with(&format!("U\t1\t{facet}\t")))
            .unwrap_or_else(|| panic!("no U row for pid 1 {facet}\n{body}"));
        assert!(
            row.ends_with("\tEACCES") || row.ends_with("\tEPERM"),
            "expected a permission errno, got {row:?}"
        );
    }
}
