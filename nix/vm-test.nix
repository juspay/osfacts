# The one place privilege is exercised for osfacts-privileged: a NixOS VM
# where root exists and the shipping unit files are the ones under test.
#
# Three users keep the facts separable: `worker` owns the process and the
# directory under its home, `member` is in the access group, `outsider` is
# not. The listener is a plain Python process, not a fixture, so its cwd and
# its socket are whatever the kernel says about an ordinary service.
#
# `module` is the flake's EXPORTED nixosModules.default, so the entry point a
# consumer imports is the one the check configures.
{ pkgs, osfacts, module }:
let
  python = "${pkgs.python3}/bin/python3";

  # One value per test fact: the module option, the member's group and the
  # assertions all read the same binding.
  accessGroup = "osfacts-test";
  workerHome = "/home/worker";
  workerWork = "${workerHome}/work";
  listenerPort = 45678;
  manualSocket = "/tmp/manual.sock";

  listenerScript = pkgs.writeText "worker-listener.py" ''
    import socket
    import time

    s = socket.socket()
    s.setsockopt(socket.SOL_SOCKET, socket.SO_REUSEADDR, 1)
    s.bind(("127.0.0.1", ${toString listenerPort}))
    s.listen()
    time.sleep(3600)
  '';

  askScript = pkgs.writeText "ask.py" ''
    import socket
    import sys

    s = socket.socket(socket.AF_UNIX, socket.SOCK_STREAM)
    try:
        s.connect(sys.argv[1])
    except OSError as error:
        print(f"connect-error {error.errno}")
        sys.exit(3)
    out = []
    while True:
        chunk = s.recv(65536)
        if not chunk:
            break
        out.append(chunk)
    sys.stdout.write(b"".join(out).decode())
  '';

  # A stand-in for systemd outside systemd: bind the path, hand it over on fd
  # 3, and exec with the activation pair set to this pid.
  serveScript = pkgs.writeText "serve.py" ''
    import os
    import socket
    import sys

    binary, path = sys.argv[1], sys.argv[2]
    s = socket.socket(socket.AF_UNIX, socket.SOCK_STREAM)
    s.bind(path)
    s.listen(4)
    if s.fileno() != 3:
        os.dup2(s.fileno(), 3)
    os.set_inheritable(3, True)
    os.environ["LISTEN_PID"] = str(os.getpid())
    os.environ["LISTEN_FDS"] = "1"
    os.execv(binary, [binary])
  '';

  # The syscall probe. Its unit is the installed service file with only
  # ExecStart replaced (and, for the control, the filter lines removed), so
  # the filter under test is the shipped one.
  probe = pkgs.runCommandCC "osfacts-probe" { } ''
    $CC -O2 -Wall -Wextra -o $out ${./probe.c}
  '';

  ask = "${python} ${askScript}";
  socket = "/run/osfacts-privileged/snapshot.sock";
in
pkgs.testers.runNixOSTest {
  name = "osfacts-privileged";

  nodes.machine = {
    imports = [ module ];

    services.osfacts-privileged = {
      enable = true;
      # A non-default name proves the socket's SocketGroup really comes from
      # the module's drop-in, not the group hard-coded in the shipped unit.
      group = accessGroup;
    };

    users.users.worker = {
      isNormalUser = true;
      home = workerHome;
    };
    users.users.member = {
      isNormalUser = true;
      extraGroups = [ accessGroup ];
    };
    users.users.outsider = {
      isNormalUser = true;
    };

    systemd.tmpfiles.rules = [
      "d ${workerHome} 0700 worker users -"
      "d ${workerWork} 0700 worker users -"
    ];

    systemd.services.worker-listener = {
      wantedBy = [ "multi-user.target" ];
      serviceConfig = {
        User = "worker";
        WorkingDirectory = workerWork;
        ExecStart = "${python} ${listenerScript}";
      };
    };
  };

  nodes.off = {
    imports = [ module ];
    # Imported but not enabled: the default.
  };

  testScript = ''
    import re

    def capture(pattern, text):
        match = re.search(pattern, text, re.M)
        assert match is not None, (pattern, text)
        return match.group(1)

    def run_probe(mode, keep_filter):
        """Run the probe under the shipped unit, or the same unit without its
        filter lines. Returns (ExecMainCode, ExecMainStatus)."""
        name = "osfacts-probe-" + mode.replace("_", "-") + (
            "-filtered" if keep_filter else "-control"
        )
        base = machine.succeed(
            "cat /etc/systemd/system/osfacts-privileged.service"
        )
        lines = []
        for line in base.splitlines():
            if line.startswith("ExecStart="):
                lines.append(f"ExecStart=${probe} {mode} {worker_pid}")
            elif line.startswith("Requires="):
                continue
            elif line.startswith("SystemCallFilter=") and not keep_filter:
                continue
            else:
                lines.append(line)
        machine.succeed("mkdir -p /run/systemd/system")
        machine.succeed(
            "cat > /run/systemd/system/" + name + ".service <<'UNIT'\n"
            + "\n".join(lines)
            + "\nUNIT"
        )
        machine.succeed("systemctl daemon-reload")
        machine.succeed(f"systemctl start {name}.service || true")
        machine.wait_until_succeeds(
            f"systemctl show -p ActiveState --value {name}.service "
            "| grep -qE '^(inactive|failed)$'",
            timeout=30,
        )
        code = int(
            machine.succeed(
                f"systemctl show -p ExecMainCode --value {name}.service"
            ).strip()
        )
        main_status = int(
            machine.succeed(
                f"systemctl show -p ExecMainStatus --value {name}.service"
            ).strip()
        )
        return code, main_status

    def probe_exit(mode, keep_filter):
        """The probe ran to completion; return its own exit status."""
        code, main_status = run_probe(mode, keep_filter)
        assert code == 1, (mode, keep_filter, code, main_status)
        return main_status

    def filtered_outcome(mode):
        """How the shipped filter stopped the tested call.

        The shipped filter kills with SIGSYS, so no errno is returned. An exit
        0 (EPERM) is accepted too: that is what a filter configured to return
        an error instead of killing would produce."""
        code, main_status = run_probe(mode, True)
        if code == 1 and main_status == 0:
            return "eperm"
        if code in (2, 3) and main_status == 31:
            return "sigsys"
        return f"unexpected {code}/{main_status}"

    start_all()

    machine.wait_for_unit("worker-listener.service")
    worker_pid = int(
        machine.succeed(
            "systemctl show -p MainPID --value worker-listener.service"
        ).strip()
    )
    assert worker_pid != 0

    # A group member gets the other user's cwd and the claim on its port.
    answer = machine.succeed("runuser -u member -- ${ask} ${socket}")
    lines = answer.splitlines()
    assert lines[0] == "V\t2", lines[0]
    assert lines[-1] == "Z", lines[-1]
    assert f'CWD\t{worker_pid}\t"${workerWork}"' in lines, answer
    claimed = [l for l in lines if l.startswith(f"L\tclaimed\t{worker_pid}\t")]
    assert any(l.split("\t")[4] == "${toString listenerPort}" for l in claimed), claimed

    # The socket itself carries the card: mode 0660, group from the module.
    mode = machine.succeed("stat -c %a ${socket}").strip()
    assert mode == "660", mode
    socket_group = machine.succeed("stat -c %G ${socket}").strip()
    assert socket_group == "${accessGroup}", socket_group

    # The serving process: a throwaway non-root user, exactly the one
    # capability, no new privileges, seccomp filtering on.
    serving = int(
        machine.succeed(
            "systemctl show -p MainPID --value osfacts-privileged.service"
        ).strip()
    )
    status = machine.succeed(f"cat /proc/{serving}/status")
    uid = int(capture(r"^Uid:\s+(\d+)", status))
    assert uid != 0, status
    for field in ("CapEff", "CapBnd"):
        bits = int(capture(rf"^{field}:\s+([0-9a-f]+)", status), 16)
        assert bits == 0x80000, (field, hex(bits))
    assert re.search(r"^NoNewPrivs:\s+1", status, re.M), status
    assert re.search(r"^Seccomp:\s+2", status, re.M), status

    # A user outside the group is refused by the socket, not by anything else.
    status, output = machine.execute(
        "runuser -u outsider -- ${ask} ${socket}"
    )
    assert status != 0, output
    assert "connect-error 13" in output, (status, output)

    # The same binary by hand as a group member, with no service granting
    # anything: the foreign process stays unreadable.
    machine.succeed(
        "setsid runuser -u member -- ${python} ${serveScript} ${osfacts}/bin/osfacts-privileged ${manualSocket} "
        "> /tmp/manual.log 2>&1 < /dev/null &"
    )
    machine.wait_until_succeeds("test -S ${manualSocket}")
    manual = machine.succeed("runuser -u member -- ${ask} ${manualSocket}")
    manual_lines = manual.splitlines()
    assert manual_lines[-1] == "Z", manual
    assert not any(
        l.startswith(f"CWD\t{worker_pid}\t") for l in manual_lines
    ), manual
    for facet in ("cwd", "ports"):
        row = [l for l in manual_lines if l.startswith(f"U\t{worker_pid}\t{facet}\t")]
        assert row, manual
        assert row[0].endswith(("EACCES", "EPERM")), row

    # The call filter is the load-bearing lock-down. A probe that makes no
    # forbidden call must run to completion under the shipped filter first, so
    # a SIGSYS below is the tested call and not start-up. Then every named call
    # must be stopped, and under the same unit minus its filter lines it must
    # reach the call: succeed (exit 1), or EFAULT (exit 5) for the two memory
    # calls.
    machine.succeed("systemctl stop osfacts-privileged.service")
    assert probe_exit("none", True) == 4
    modes = [
        "ptrace",
        "vm_read",
        "vm_write",
        "pidfd",
        "kcmp",
        "privileged",
        "resources",
    ]
    for mode in modes:
        outcome = filtered_outcome(mode)
        assert outcome in ("sigsys", "eperm"), (mode, outcome)
    for mode in modes:
        got = probe_exit(mode, False)
        want = 5 if mode in ("vm_read", "vm_write") else 1
        assert got == want, (mode, want, got)

    # Removing the socket on stop is what makes "absent" (ENOENT) different
    # from "present but refusing" for a consumer that later disables it.
    machine.succeed("systemctl stop osfacts-privileged.socket")
    machine.succeed("test ! -e /run/osfacts-privileged/snapshot.sock")

    # Module imported but not enabled: no socket, no unit, no group.
    off.succeed("test ! -e /run/osfacts-privileged/snapshot.sock")
    off.fail("systemctl status osfacts-privileged.socket")
    off.fail("grep -q '^osfacts-privileged:' /etc/group")
    off.fail("grep -q '^${accessGroup}:' /etc/group")
  '';
}
