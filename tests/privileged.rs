//! The privileged helper's hermetic contract.
//!
//! Nothing here needs a capability: the helper reads its own uid's processes,
//! which is exactly what makes the wire shape, the two socket readers and the
//! systemd handshake testable as an ordinary user. Privilege itself is proven
//! in the NixOS VM check.

#![cfg(target_os = "linux")]

mod common;

use common::Listener;
use osfacts::{ProcessCwd, Snapshot};
use std::io::{BufRead, BufReader, Read, Write};
use std::os::fd::AsRawFd;
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};
use tempfile::{tempdir, TempDir};

/// How long a test waits for one answer. Generous: the helper takes a
/// host-wide snapshot between the accept and the write.
const ANSWER_TIMEOUT: Duration = Duration::from_secs(30);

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

/// A silent caller sees the whole document and then EOF.
fn ask(path: &Path) -> String {
    let mut stream = UnixStream::connect(path).expect("connect to the helper");
    stream
        .set_read_timeout(Some(ANSWER_TIMEOUT))
        .expect("read timeout");
    let mut body = String::new();
    stream.read_to_string(&mut body).expect("read the answer");
    body
}

/// Read as far as the end marker. A caller that writes first gets the complete
/// answer and then `ECONNRESET` instead of EOF — completeness is the marker,
/// never a polite close. Nothing is asserted about how the stream ends.
fn read_to_marker(stream: &mut UnixStream) -> String {
    let mut body = Vec::new();
    let mut chunk = [0u8; 8192];
    while !body.ends_with(b"\nZ\n") {
        match stream.read(&mut chunk) {
            Ok(0) => break,
            Ok(n) => body.extend_from_slice(&chunk[..n]),
            Err(err) if err.kind() == std::io::ErrorKind::ConnectionReset => break,
            Err(err) if err.kind() == std::io::ErrorKind::Interrupted => continue,
            Err(err) => panic!("read answer: {err}"),
        }
    }
    assert!(
        body.ends_with(b"\nZ\n"),
        "answer stopped before its end marker ({} bytes)",
        body.len()
    );
    String::from_utf8(body).expect("utf8 answer")
}

/// The facts the helper's document must carry about one parked listener child.
fn assert_child_document(body: &str, pid: u32, port: u16, cwd: &Path) {
    let lines: Vec<&str> = body.lines().collect();
    assert_eq!(lines.first(), Some(&"V\t2"), "version line first: {body}");
    assert_eq!(lines.last(), Some(&"Z"), "end marker last: {body}");
    let allowed = ["V", "S", "CWD", "L", "U", "E", "Z"];
    for line in &lines {
        let tag = line.split('\t').next().unwrap_or_default();
        assert!(
            allowed.contains(&tag),
            "row kind {tag:?} is outside the helper's fixed answer\n{body}"
        );
    }

    let cwd = std::fs::canonicalize(cwd).expect("canonical temp dir");
    let cwd_row = format!(
        "CWD\t{pid}\t{}",
        osfacts::encode_tsv_string(cwd.to_str().expect("utf8 cwd"))
    );
    assert!(
        lines.contains(&cwd_row.as_str()),
        "expected {cwd_row:?} in answer\n{body}"
    );

    let port = port.to_string();
    let listener = lines
        .iter()
        .find(|line| {
            let f: Vec<&str> = line.split('\t').collect();
            f.len() == 6 && f[0] == "L" && f[2] == pid.to_string() && f[4] == port
        })
        .unwrap_or_else(|| panic!("no claimed L row for pid {pid} port {port}\n{body}"));
    assert_eq!(listener.split('\t').nth(1), Some("claimed"));
}

#[test]
fn both_socket_readers_see_the_same_inodes() {
    // A socket this test holds is how the socket mount is learned; every
    // socket file lives on that one kernel mount.
    let dir = tempdir().expect("temp dir");
    let held = UnixListener::bind(dir.path().join("probe")).expect("bind probe");
    let socket_mnt =
        osfacts::linux::socket_mount_id(held.as_raw_fd()).expect("learn the socket mount");

    let child = Listener::spawn_in(dir.path(), "127.0.0.1");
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
    let helper = start_helper();
    let dir = tempdir().expect("temp dir");
    let child = Listener::spawn_in(dir.path(), "127.0.0.1");
    let body = ask(&helper.path);
    assert_child_document(&body, child.pid, child.port, dir.path());
}

#[test]
fn client_bytes_change_nothing_in_the_answer() {
    let helper = start_helper();
    let dir = tempdir().expect("temp dir");
    let child = Listener::spawn_in(dir.path(), "127.0.0.1");

    let mut attempts = 0;
    loop {
        attempts += 1;
        let mut stream = UnixStream::connect(&helper.path).expect("connect");
        stream
            .set_read_timeout(Some(ANSWER_TIMEOUT))
            .expect("read timeout");
        // The helper never reads, so a write that loses the race to its close
        // is reported as `EPIPE`. That attempt proves nothing about caller
        // bytes, so retry the whole exchange until one lands.
        match stream.write_all(b"an answer is not a request\n") {
            Ok(()) => {
                let body = read_to_marker(&mut stream);
                assert_child_document(&body, child.pid, child.port, dir.path());
                break;
            }
            Err(err)
                if err.kind() == std::io::ErrorKind::BrokenPipe
                    || err.kind() == std::io::ErrorKind::ConnectionReset =>
            {
                assert!(
                    attempts < 10,
                    "no write landed before the helper closed (last: {err})"
                );
            }
            Err(err) => panic!("write to the helper failed: {err}"),
        }
    }
}

#[test]
fn a_second_connection_is_answered() {
    let helper = start_helper();
    let first = ask(&helper.path);
    let second = ask(&helper.path);
    assert!(first.ends_with("Z\n"), "{first}");
    assert!(second.ends_with("Z\n"), "{second}");
}

/// An open connection nobody is reading does not block the next caller. The
/// answer fits the socket buffer, so this says nothing about the deadline —
/// `an_answer_that_does_not_fit_the_socket_buffer_times_out` does.
#[test]
fn an_idle_connection_does_not_block_the_next() {
    let helper = start_helper();
    let _idle = UnixStream::connect(&helper.path).expect("idle connect");
    let answer = ask(&helper.path);
    assert!(answer.starts_with("V\t2\n"), "{answer}");
    assert!(answer.ends_with("Z\n"), "{answer}");
}

#[test]
fn the_terminated_writer_normalizes_row_order() {
    let mut snapshot = Snapshot::new();
    snapshot.push_unreadable(9, osfacts::Facet::Ports, libc::EACCES);
    snapshot.push_unreadable(3, osfacts::Facet::Cwd, libc::EACCES);
    snapshot.push_unreadable(9, osfacts::Facet::Cwd, libc::EACCES);
    let mut out = Vec::new();
    snapshot
        .write_tsv_terminated(&mut out)
        .expect("write terminated document");
    let body = String::from_utf8(out).expect("utf8");
    let unreadable: Vec<&str> = body
        .lines()
        .filter(|line| line.starts_with("U\t"))
        .collect();
    assert_eq!(
        unreadable,
        [
            "U\t3\tcwd\tEACCES",
            "U\t9\tports\tEACCES",
            "U\t9\tcwd\tEACCES",
        ],
        "the helper must write the schema's order, not the reader's\n{body}"
    );
}

/// The whole answer gets one deadline. The far end never reads, and the
/// document does not fit the socket buffer, so the write must time out inside
/// the deadline instead of holding the one-at-a-time loop.
#[test]
fn an_answer_that_does_not_fit_the_socket_buffer_times_out() {
    let (server, _unread_client) = UnixStream::pair().expect("socket pair");
    let mut snapshot = Snapshot::new();
    for pid in 1..=3_000u32 {
        snapshot.cwds.push(ProcessCwd {
            pid,
            cwd: "x".repeat(300),
        });
    }
    let deadline = Duration::from_millis(250);
    let started = Instant::now();
    let err = osfacts::linux::write_terminated_with_deadline(&mut snapshot, &server, deadline)
        .expect_err("an unread answer must time out");
    assert_eq!(err.kind(), std::io::ErrorKind::TimedOut, "{err}");
    assert!(
        started.elapsed() < deadline + Duration::from_secs(1),
        "timed out after {:?}, past the deadline",
        started.elapsed()
    );
}

#[test]
fn any_argument_is_a_usage_error() {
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
