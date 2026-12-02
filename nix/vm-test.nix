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

  listenerScript = pkgs.writeText "worker-listener.py" ''
    import socket
    import time

    s = socket.socket()
    s.setsockopt(socket.SOL_SOCKET, socket.SO_REUSEADDR, 1)
    s.bind(("127.0.0.1", 45678))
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
      group = "osfacts-test";
    };

    users.users.worker = {
      isNormalUser = true;
      home = "/home/worker";
    };
    users.users.member = {
      isNormalUser = true;
      extraGroups = [ "osfacts-test" ];
    };
    users.users.outsider = {
      isNormalUser = true;
    };

    systemd.tmpfiles.rules = [
      "d /home/worker 0700 worker users -"
      "d /home/worker/work 0700 worker users -"
    ];

    systemd.services.worker-listener = {
      wantedBy = [ "multi-user.target" ];
      serviceConfig = {
        User = "worker";
        WorkingDirectory = "/home/worker/work";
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

    def probe_service(mode, keep_filter):
        """Run the probe under the shipped unit, or the same unit without its
        filter lines. Returns the probe's exit status: 0 = EPERM (denied)."""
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
        if code == 1:
            # The probe exited: 0 = EPERM (filtered), 1 = the call was reached.
            return main_status
        if code in (2, 3) and main_status == 31:
            # SIGSYS, killed or killed-and-dumped: the filter stopped the
            # syscall before it ran.
            return 0
        return 99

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
    assert f'CWD\t{worker_pid}\t"/home/worker/work"' in lines, answer
    claimed = [l for l in lines if l.startswith(f"L\tclaimed\t{worker_pid}\t")]
    assert any(l.split("\t")[4] == "45678" for l in claimed), claimed

    # The socket itself carries the card: mode 0660, group from the module.
    mode = machine.succeed("stat -c %a ${socket}").strip()
    assert mode == "660", mode
    socket_group = machine.succeed("stat -c %G ${socket}").strip()
    assert socket_group == "osfacts-test", socket_group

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
        "setsid runuser -u member -- ${python} ${serveScript} ${osfacts}/bin/osfacts-privileged /tmp/manual.sock "
        "> /tmp/manual.log 2>&1 < /dev/null &"
    )
    machine.wait_until_succeeds("test -S /tmp/manual.sock")
    manual = machine.succeed("runuser -u member -- ${ask} /tmp/manual.sock")
    manual_lines = manual.splitlines()
    assert manual_lines[-1] == "Z", manual
    assert not any(
        l.startswith(f"CWD\t{worker_pid}\t") for l in manual_lines
    ), manual
    for facet in ("cwd", "ports"):
        row = [l for l in manual_lines if l.startswith(f"U\t{worker_pid}\t{facet}\t")]
        assert row, manual
        assert row[0].endswith(("EACCES", "EPERM")), row

    # The call filter is the load-bearing lock-down: prove every named call is
    # denied under the shipped unit, and that the same probe reaches each call
    # under the same unit without its filter lines. One service start per
    # attempt because a filtered call may kill its process.
    machine.succeed("systemctl stop osfacts-privileged.service")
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
        denied = probe_service(mode, True)
        assert denied == 0, (mode, "not denied by the filter", denied)
    for mode in modes:
        allowed = probe_service(mode, False)
        assert allowed == 1, (mode, "not reached without a filter", allowed)

    # Removing the socket on stop is what makes "absent" (ENOENT) different
    # from "present but refusing" for a consumer that later disables it.
    machine.succeed("systemctl stop osfacts-privileged.socket")
    machine.succeed("test ! -e /run/osfacts-privileged/snapshot.sock")

    # Module imported but not enabled: no socket, no unit, no group.
    off.succeed("test ! -e /run/osfacts-privileged/snapshot.sock")
    off.fail("systemctl status osfacts-privileged.socket")
    off.fail("grep -q '^osfacts-privileged:' /etc/group")
    off.fail("grep -q '^osfacts-test:' /etc/group")
  '';
}
