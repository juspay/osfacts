//! Helper binary for hermetic CLI tests: bind an address, print a line, park
//! until killed.
//!
//! Three modes, because the binary answers three questions about sockets:
//! `osfacts-listener <IP> [--spin]` binds a TCP port and prints it (the
//! `snapshot --ports` fixtures), `osfacts-listener --unix <PATH>` binds a
//! unix socket and prints `bound` (the `socket-holders` fixtures), and
//! `osfacts-listener --serve <BINARY> <PATH>` becomes systemd for one test:
//! it binds the path, moves it to fd 3, and `exec`s `<BINARY>` with
//! `LISTEN_PID`/`LISTEN_FDS` set, which is the socket-activation contract
//! `osfacts-privileged` refuses anything else in place of.
//!
//! Located by tests via `CARGO_BIN_EXE_osfacts-listener`. Keep the Child handle
//! alive and kill+wait on drop — a zombie still sits in the pid table and
//! corrupts snapshots.

use std::env;
use std::io::{self, Write};
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr, TcpListener};
use std::os::fd::AsRawFd;
use std::os::unix::net::UnixListener;
use std::os::unix::process::CommandExt;
use std::thread;
use std::time::Duration;

fn main() {
    let mut args = env::args().skip(1);
    let bind = args.next().unwrap_or_else(|| "127.0.0.1".into());
    if bind == "--serve" {
        serve(&mut args);
    }
    if bind == "--unix" {
        let path = args.next().unwrap_or_else(|| {
            eprintln!("osfacts-listener: --unix needs a PATH");
            std::process::exit(2);
        });
        // Held for the process's whole life: dropping it would close the
        // socket and unbind the path the test is about to ask about.
        let _bound = match UnixListener::bind(&path) {
            Ok(l) => l,
            Err(e) => {
                eprintln!("osfacts-listener: bind {path}: {e}");
                std::process::exit(1);
            }
        };
        announce("bound");
        park(false);
    }
    let spin = args.next().as_deref() == Some("--spin");
    let addr: SocketAddr = match bind.as_str() {
        "127.0.0.1" => SocketAddr::from((Ipv4Addr::LOCALHOST, 0)),
        "0.0.0.0" => SocketAddr::from((Ipv4Addr::UNSPECIFIED, 0)),
        "::1" => SocketAddr::from((Ipv6Addr::LOCALHOST, 0)),
        "::" => SocketAddr::from((Ipv6Addr::UNSPECIFIED, 0)),
        "::ffff:127.0.0.1" => {
            let mapped = Ipv6Addr::new(0, 0, 0, 0, 0, 0xffff, 0x7f00, 0x0001);
            SocketAddr::new(IpAddr::V6(mapped), 0)
        }
        other => {
            eprintln!("osfacts-listener: unknown bind '{other}'");
            std::process::exit(2);
        }
    };

    let listener = match TcpListener::bind(addr) {
        Ok(l) => l,
        Err(e) => {
            eprintln!("osfacts-listener: bind {addr}: {e}");
            std::process::exit(1);
        }
    };
    let port = listener.local_addr().expect("local_addr").port();
    announce(&port.to_string());
    park(spin);
}

/// One line, flushed: the parent reads it as proof the bind completed before
/// it snapshots.
fn announce(line: &str) {
    let mut out = io::stdout().lock();
    writeln!(out, "{line}").expect("write announce line");
    out.flush().expect("flush announce line");
}

/// Become systemd for one helper under test: bind `PATH`, put the listener on
/// fd 3, announce, and `exec` `BINARY` with `LISTEN_PID` set to this process's
/// pid (which `exec` keeps) and `LISTEN_FDS=1`.
fn serve(args: &mut impl Iterator<Item = String>) -> ! {
    let binary = args.next().unwrap_or_else(|| {
        eprintln!("osfacts-listener: --serve needs a BINARY");
        std::process::exit(2)
    });
    let path = args.next().unwrap_or_else(|| {
        eprintln!("osfacts-listener: --serve needs a PATH");
        std::process::exit(2)
    });
    let listener = match UnixListener::bind(&path) {
        Ok(listener) => listener,
        Err(e) => {
            eprintln!("osfacts-listener: bind {path}: {e}");
            std::process::exit(1);
        }
    };
    if listener.as_raw_fd() != 3 {
        // SAFETY: dup2 only installs this listener on the fixed descriptor the
        // socket-activation protocol reserves; a failure ends the helper.
        if unsafe { libc::dup2(listener.as_raw_fd(), 3) } < 0 {
            eprintln!("osfacts-listener: dup2 to fd 3 failed");
            std::process::exit(1);
        }
    }
    // SAFETY: clear close-on-exec only on the descriptor just installed. The
    // exec below must inherit it, and nothing else here touches fd flags.
    if unsafe { libc::fcntl(3, libc::F_SETFD, 0) } < 0 {
        eprintln!("osfacts-listener: cannot clear close-on-exec on fd 3");
        std::process::exit(1);
    }
    announce("serving");
    let err = std::process::Command::new(&binary)
        .env("LISTEN_PID", std::process::id().to_string())
        .env("LISTEN_FDS", "1")
        .exec();
    eprintln!("osfacts-listener: exec {binary}: {err}");
    std::process::exit(1);
}

/// Park (or burn CPU for the cumulative CPU-time fixture). The parent kills
/// us; we must not exit on our own.
fn park(spin: bool) -> ! {
    loop {
        if spin {
            std::hint::spin_loop();
        } else {
            thread::sleep(Duration::from_secs(3600));
        }
    }
}
