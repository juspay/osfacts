# The one place privilege is exercised for osfacts-privileged: a NixOS VM
# where root exists and the shipping unit files are the ones under test.
#
# Three users keep the facts separable: `worker` owns the process and the
# directory under its home, `member` is in the access group, `outsider` is
# not. The listener is a plain Python process, not a fixture, so its cwd and
# its socket are whatever the kernel says about an ordinary service.
{ pkgs, osfacts }:
let
  inherit (pkgs) lib;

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
    s.connect(sys.argv[1])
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
in
pkgs.testers.runNixOSTest {
  name = "osfacts-privileged";

  nodes.machine = {
    imports = [ (import ./module.nix { defaultPackage = osfacts; }) ];

    services.osfacts-privileged = {
      enable = true;
      package = osfacts;
    };

    users.users.worker = {
      isNormalUser = true;
      home = "/home/worker";
    };
    users.users.member = {
      isNormalUser = true;
      extraGroups = [ "osfacts-privileged" ];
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
    imports = [ (import ./module.nix { defaultPackage = osfacts; }) ];
    # Imported but not enabled: the default.
  };

  testScript =
    let
      bin = "${osfacts}/bin/osfacts-privileged";
      ask = "${python} ${askScript}";
      socket = "/run/osfacts-privileged/snapshot.sock";
      f = lib.escapeShellArg;
    in
    ''
      import re

      def capture(pattern, text):
          match = re.search(pattern, text, re.M)
          assert match is not None, (pattern, text)
          return match.group(1)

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

      # The serving process: a throwaway user, exactly the one capability,
      # no new privileges, seccomp filtering on.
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

      # A user outside the group cannot connect.
      machine.fail("runuser -u outsider -- ${ask} ${socket}")

      # The same binary by hand as a group member, with no service granting
      # anything: the foreign process stays unreadable.
      machine.succeed(
          "setsid runuser -u member -- ${python} ${serveScript} ${f bin} /tmp/manual.sock "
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

      # Module imported but not enabled: no socket, no unit, no group.
      off.succeed("test ! -e /run/osfacts-privileged/snapshot.sock")
      off.fail("systemctl status osfacts-privileged.socket")
      off.fail("grep -q '^osfacts-privileged:' /etc/group")
    '';
}
