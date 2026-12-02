<!--
  House style: 90s OSS README — short lines, lists, tables, code.
  No essay prose. Headers + `code spans` for scanning; sparingly bold.
-->

```
  ___  ___  __            _
 / _ \/ __|/ _| __ _  ___| |_ ___
| | | \__ \ |_ / _` |/ __| __/ __|
| |_| |__/ /  _| (_| | (__| |_\__ \
 \___/|___/|_|  \__,_|\___|\__|___/

  Scoped. Honest. Fast enough to poll.
  Process + socket facts from the OS, nothing more.
```

# osfacts

**One question:** what does the OS say about these processes and their sockets?

Every tool we measured answered a *different* question. We wrote this one.

```sh
osfacts snapshot --roots 4242 --procs --ports      # subtree: procs + listeners
osfacts snapshot --pids 991 --mem --start-time --cpu-time
osfacts snapshot --uid --cwd --status --argv       # host-wide identity facets
osfacts socket-holders /run/user/1000/kaval.sock --procs   # who holds this socket
osfacts host --load --mem --cpu --net --disk       # machine gauges + counters
osfacts snapshot --procs --json | jq               # same facts, readable
```

Composable facets. You pay for the ask, not the host. Three verbs, because
three questions: a **pid set** (`snapshot`), a **socket path**
(`socket-holders`), the **machine** (`host`).

| shape (Linux ~450 procs) | cost |
| --- | ---: |
| one-process `--procs --ports` | 6.5 ms |
| host-wide, every process facet | 24.3 ms |

---

## Why another tool

We measured seven candidates. Contract failures, not packaging:

| tool | disqualifier |
| --- | --- |
| `osquery` | fleet agent + SQL · ~378 ms/query · ~158 MB |
| `procs` | drops bind address (loopback ≡ wildcard) |
| `portls` | no PPID · no process table · no root walk |
| `rustnet` | interactive TUI · needs packet-capture privs |
| `portview` | listeners only · "scoped" = full scan + filter |
| `sysinfo` + `listeners` | double process enum · slower than us |
| `lsof` / `netstat` | 93 ms (`lsof`) · macOS `netstat` lies about empty |

---

## Scoping (`--roots`)

The whole trick.

```
  cost(ask)  ∝  size(subtree)
  cost(host) ∝  size(host)     ← everyone else does this always
```

- Other tools: full scan, then grep. "Scoped" 25.1 ms vs host-wide 26.0 ms = not scoping.
- Snapshot carries full pid→ppid. Grandchild listener walks home.
- Typical stack: `shell → npm → node`. Listener-only tools show you `node` and shrug about whose port it is.

---

## Performance

Numbers from 31 interleaved warm runs on a Lenovo Linux box (AMD Ryzen 7 PRO
8840HS, 8c/16t, 64 GB RAM; 450–466 live procs). Stdout captured as a real
client would.

| shape | before Linux pass | now |
| --- | ---: | ---: |
| host-wide `--procs` | 10.93 ms | 9.43 ms |
| host-wide `--procs --ports` | 27.59 ms | 17.80 ms |
| host-wide, every process facet | 52.56 ms | 24.33 ms |
| `host --load --mem --cpu --net --disk` | 2.61 ms | 2.61 ms |
| drishti two calls, serial | 55.41 ms | 26.48 ms |
| one-process `--roots` + `--procs --ports` | 7.58 ms | 6.49 ms |
| 83-proc subtree `--procs --ports` | 19.85 ms | 17.27 ms |

**Wins were boring:** open shared proc files once, page-sized reads, reuse `stat` RSS, buffer stdout, parallel only large fd walks. Small scopes stay simple.

### Live CPU budget (smoke, not wall-clock)

Two drivers → two terms:

| term | budget | measured (idle ~407 procs / 2725 fds) |
| --- | ---: | ---: |
| per process (7 facets) | 75 µs | ~15 µs |
| per readable fd (`--ports`) | 20 µs | ~6.0 µs |

~3× headroom each — enough for a contended CI box.

A single process-scaled budget **failed every CI host** it met: containers run few processes + thousands of fds. Calibrate against reality, not your laptop.

---

## Honesty

Blindness is **output**, not absence.

```
U <pid> <facet> <errno>     # per-pid unreadable
E <source> <facet> <code>   # source-level blindness
L ... unclaimed ...         # socket seen; owner out of scope / unreadable
H unclaimed -               # unix socket bound; holder out of scope / unreadable
```

- `unreadable` section cannot be disabled.
- Schema version is the **first** thing on stdout. Mismatch → loud fail, not zero rows.
- Addresses = raw bytes. No cooked "wildcard" flag. One classifier, your side.
- `--cpu-time` emits cumulative user+system µs. **Never** CPU%. Diff two snaps on *your* clock. We don't sleep 30 ms to invent a rate you didn't ask for.

### Process facets

| flag | emits | notes |
| --- | --- | --- |
| `--uid` | real uid | name lookup is your problem |
| `--cwd` | cwd | JSON-encoded field |
| `--status` | state, nice, threads? | darwin threads may `U … status_threads` alone |
| `--argv` | full argv | ≠ short name; JSON-encoded |
| `--mem` / `--start-time` / `--cpu-time` | as named | unreadable → `U`, not empty |

Failed facet ≠ erase sibling facets. Unreadable cwd never nukes a good uid.

### Socket holders

`socket-holders PATH [--procs]` — who holds one unix socket. A **path**, not a
pid set, so it is its own verb. `--procs` is the one facet: it costs holder
*names*, never the holder set.

```
H claimed 991               # this pid holds it
H unclaimed -               # bound; no readable pid claims it
P 991 1 kaval               # --procs
```

Three answers, kept apart — a reader that spells all three `[]` is the defect
this verb exists to delete:

| answer | rows | exit |
| --- | --- | ---: |
| nobody holds it | none | 0 |
| held, unnameable | `H unclaimed -` | 0 |
| could not look | `E … socket_holders …` | 1 |

Linux proves absence (`/proc/net/unix` lists every bound unix socket).
**Darwin cannot** — no such table, and Apple gates another user's descriptors —
so a walk that named nobody says `E darwin_proc_fds socket_holders
BLIND_OR_EMPTY` rather than claiming linux's proof.

Path match is **exact bytes**. No canonicalization, no symlink resolution: the
kernel bound what `bind(2)` was handed, and a path may contain spaces.

### Host facets

- CPU model nonempty; MHz nullable (Apple Silicon: `null` / `-`, never fake 0).
- Disk: total, `bfree`, `bavail` — both free meanings the kernel exposes.
- Failed uptime → `E … uptime`, omit `HUP`. Never fabricate boot-age 0.

### Partial success

| result | exit |
| --- | --- |
| some facts + some `E`/`U` | 0 (policy is the consumer's) |
| no facts, no `E` (an honest empty answer) | 0 |
| `E`-only / I/O fail | 1 |
| usage — unknown verb, bad flag, missing arg | 2 |

The version line is written on the **usage** path too, so exit status is what
separates a refusal from an answer: **only exit 1 carries a document.** A
consumer that parsed an exit-2 document would read *"this binary has no such
verb"* as *"nothing found"* — which is what an older binary on a caller's PATH
produces every time.

`facet` vocabulary lives once: `Facet` in `src/schema.rs` + `facets.json` → TS client. Both sides pinned by tests.

`BLIND_OR_EMPTY` = gated **or** genuinely empty; platform cannot tell them apart. Same code both OSes.

---

## The opt-in privileged helper

Two facts the kernel withholds from an ordinary user about other users'
processes:

- their working directory
- which process holds each listening TCP port

`osfacts` keeps reporting what it can read. On a Linux host whose admin opts
in, `osfacts-privileged` answers those two for members of one group.

- One fixed ask: host-wide start time, cwd, listening-port claims.
- Ordinary V2 document plus a final `Z` line. A socket has no exit status, so a
  cut-off write must not parse as a short answer.
- No arguments. No settings. No target choice. No second question.
- Started only by systemd's passed socket on fd 3. It never creates one.
- It never reads from a connection. A caller that writes first still gets the
  whole answer, then `ECONNRESET` instead of EOF — the kernel reporting bytes
  nobody read. Completeness is the end marker, never a polite close.

### One capability, not two

`CAP_SYS_PTRACE` is the whole grant.

| read | route | needs |
| --- | --- | --- |
| cwd | `readlink /proc/<pid>/cwd` | ptrace read |
| port owner | `/proc/<pid>/fdinfo` → `mnt_id` + `ino` | ptrace read |
| port owner, faster | `/proc/<pid>/fd` links | ptrace read + `CAP_DAC_READ_SEARCH` |

The `fd` route is cheaper per descriptor but also needs search on the target's
`fd` directory (`CAP_DAC_READ_SEARCH`, "read any file") — a second, much wider
privilege. Measured in Rust release on one process holding 804 descriptors:

| route | cost |
| --- | ---: |
| `fd` links | 4.8 µs/descriptor |
| `fdinfo` | 11.1 µs/descriptor |

About 2.3× more, for one capability instead of two.

### Kernel floor: 5.14

- Added in 5.14: the `ino:` line and the world-searchable `fdinfo` directory.
- Older kernel, another user's process: `EACCES` (the directory is owner-only).
- Older kernel, same-uid process: `EINVAL` (the entry has no `ino:`).
- Never a shorter, plausible set.

### What a group member learns

- Every process's working directory.
- Which pid holds each listening TCP port.
- Not files, memory or environment. No choice of target.
- A group member can make it scan back to back, one scan at a time.

Enabling the helper widens what any consumer that can reach it shows.
drishti's dashboard has no login, so anyone who can reach the dashboard sees
these facts for that host.

### What you are trusting

The filter is what bounds a broken helper:

- seccomp stops `ptrace`, `process_vm_readv`, `process_vm_writev`,
  `pidfd_getfd`, `kcmp`, `@privileged` and `@resources`. Under the shipped
  filter each is killed with `SIGSYS`; the VM proves each, with a no-filter
  control.
- the process is a throwaway non-root user with exactly `CAP_SYS_PTRACE`
  (effective and bounding) and `NoNewPrivileges`.
- it can still read every process's memory map and follow `/proc/<pid>/root`
  with its own unprivileged file permissions. The mount sandbox is not the
  boundary; the filter and the missing capabilities are.

### Enabling it (NixOS)

The package ships the unit files. The flake exports `nixosModules.default`. Off
by default: no unit, no socket, no group.

```nix
services.osfacts-privileged = {
  enable = true;
  # package = osfacts;
  # group = "osfacts-privileged";
};
users.users.you.extraGroups = [ "osfacts-privileged" ];
```

- `ProtectHome=yes` still returns the target's cwd; the VM proves it under a
  `0700` home.
- `PrivateNetwork` stays unset: `/proc/net/tcp` is per network namespace, so
  the table would be empty. The VM's port claim proves the table is not.
- `PrivateUsers` stays unset: the capability would not reach host processes.
- `ProcSubset=pid` stays unset: it hides `/proc/net`.
- `ProtectProc` is not set: `hidepid` does not hide a `CAP_SYS_PTRACE` holder,
  so it would change nothing for this service.
- `RemoveOnStop=yes`: a disabled helper leaves no socket path, so a consumer
  sees `ENOENT` (absent), not `ECONNREFUSED` (present but refusing). The VM
  stops the socket and checks the path is gone.

The socket is `/run/osfacts-privileged/snapshot.sock`, mode `0660`, owned by
the access group. The client verb is `privilegedSnapshot(path)`; it returns an
ordinary `SnapshotReading` and requires the end marker.

### Not NixOS

1. `groupadd --system osfacts-privileged`
2. `systemctl link /path/to/osfacts/lib/systemd/system/osfacts-privileged.socket /path/to/osfacts/lib/systemd/system/osfacts-privileged.service`
3. `systemctl enable --now osfacts-privileged.socket`

Then add the users who may ask to the group. The units carry the capability
and the filter; nothing else to configure.

---

## Known limitations (OS policy, not bugs)

Same binary. Same questions. Kernel draws different lines.

| | Linux | Darwin |
| --- | --- | --- |
| always visible | name, real uid, RSS, CPU time, start (`/proc`) | pid/ppid/uid/state/nice/start/cmd (`kern.proc`); path via `proc_pidpath` |
| needs same-uid or root | cwd, fd targets (port + socket-holder attribution); the opt-in helper above recovers cwd and port owners for one group | full view: RSS, CPU, cwd, argv, fd attribution |
| bound unix sockets | `/proc/net/unix`, world-readable → absence is proof | no table at all → `BLIND_OR_EMPTY`, never a claim of absence |
| listeners if owner hidden | TCP table world-readable → unclaimed `L` | same-uid fd walk still claims; macOS 27+ gates host-wide PCB list without Apple platform signing |

**Darwin extras we refuse to paper over:**

- `ps` is setuid + Apple-signed + `com.apple.system-task-ports.read`. We are none of those. ([reader](https://github.com/apple-oss-distributions/adv_cmds/blob/main/ps/tasks.c), [entitlement](https://github.com/apple-oss-distributions/adv_cmds/blob/main/ps/entitlements.plist))
- macOS 27: ad-hoc binary gets 48-byte empty PCB list; platform-signed `netstat` sees 29 listeners. We report `E darwin_tcp_pcblist ports_unclaimed BLIND_OR_EMPTY`, keep same-uid claimed listeners, union both sources.
- Layout drift → `E … EINVAL` (loud), not a silently short healthy table.
- No socket-owning uid on either Darwin source → always `E darwin_listeners ports_uid ENOTSUP`; uid column `-`.

One source can cost several facets; it says so **once per facet** (e.g. dead `kern.proc.all` → separate `E` for uid and status). Host-global constants that fail (`CLK_TCK`, page size, mach timebase) cost one `E`, never N per-pid `U`s.

---

## Who uses it

| consumer | shipped use |
| --- | --- |
| [kolu](https://github.com/juspay/kolu) | terminal-subtree port sensor, padi/kaval memory sampler, start-qualified daemon identity, daemon socket-holder lookup |
| [drishti](https://github.com/srid/drishti) | host process inspection + host telemetry (its own native readers retired) |
| you | `--json` or the TS client |

What remains is stated as remaining, not as present-tense: this directory has
not yet graduated to its own repo.

TS client: `client-ts/` → package `osfacts-client` (no `@kolu` scope, zero npm runtime deps). Path in: `KOLU_OSFACTS_BIN` (kolu store).

Former `@kolu/port-scan` is dead: protocol here, policy in padi, `PortInfo` fold in `@kolu/terminal-vocab`.

---

## Testing

Four lanes. Four questions. Every push and pull request
(`.github/workflows/ci.yml`). Lanes 1–3 run on linux **and** darwin; lane 4 is
Linux only, because it is the one place a capability is granted.

### Lane 1 — did *we* break osfacts?

- Hermetic `nix build` + tests, both platforms, sandbox.
- Park a child (`osfacts-listener`) on port 0; assert *that* pid + *that* socket under scoped snap.
- Self-referential fixtures only. No "host table is empty".
- No `unshare`/netns dependency (broke ubuntu-latest; contradicted hermetic claim).
- Redact pid/uid/port → placeholders; rest byte-exact.
- Unreadable path: pid 1 (always there, always forbidden).

### Lane 2 — did the *OS* break osfacts?

- Real noisy host · nix-built binary · oracles: `ss` (Linux); `lsof` +
  `listeners` crate plus a `ps` process snapshot (Darwin). Darwin takes a
  second `ps` snapshot after the probe and accepts a missing PID only when
  that process retired or was reused, confirmed by `proc` returning `ESRCH`.
- Its own CI job (`scripts/live-oracle.sh`) — **not** a phase of `nix build`. Sandbox shuts the world out; this lane *is* the world.
- Gherkin scenarios (`cucumber`).
- Reads the oracle's spelling, not a tidied one: `ss` writes a device-bound listener as `127.0.0.53%lo`, and a row this lane cannot parse is a row it silently does not have.
- Live reds block merge on purpose. Advisory reds train people to skip them. OS drift under the tool is exactly when you stop shipping.

### Lane 3 — did the reader drift from the writer?

- `client-ts/` (`osfacts-client`): `tsc --noEmit` + 46 vitest tests, both platforms.
- Not only a parser: the client spawns a child, so the suite writes a real
  executable, `chmod`s it, and pins the errno the OS returns. Same reason as
  lanes 1 and 2 — the kernels disagree, so both get asked.
- `facets.test.ts` reads the repo-root `facets.json`, the same document
  `tests/v2_contract.rs` pins to the `Facet` enum. Add a facet in Rust without
  adding it here and this lane goes red — not a consumer's runtime parse.
- Node + pnpm from the repo's npins pin. `pnpm install --frozen-lockfile`
  against `client-ts/pnpm-lock.yaml`.

```sh
nix shell --impure --expr 'let pkgs = import ./nix/nixpkgs.nix {}; in [ pkgs.nodejs pkgs.pnpm ]' \
  -c bash -c 'cd client-ts && pnpm install && pnpm run typecheck && pnpm run test:unit'
```

### Lane 4 — did the *grant* break?

- `nix build .#checks.x86_64-linux.osfacts-privileged`: a NixOS VM. Root exists
  only inside it.
- Imports `nixosModules.default` — the exported module, not the file behind it.
- Three users: one runs a listener under a private home, one is in the access
  group, one is not. The group is a non-default name, so the module's override
  is what the socket uses.
- Proves: the member sees the other user's cwd and claimed port; the outsider
  gets `EACCES`; the serving uid is not 0; `CapEff`/`CapBnd` are exactly
  `CAP_SYS_PTRACE`; `NoNewPrivs` is 1; seccomp is filtering.
- Derives a probe unit from the installed service file (only `ExecStart`
  replaced). First, a probe that makes no forbidden call runs to completion
  under the shipped filter. Then every named filtered call must be stopped —
  the filter kills the process with `SIGSYS` (`ptrace`, `process_vm_readv`,
  `process_vm_writev`, `pidfd_getfd`, `kcmp`, `@privileged`, `@resources`);
  an exit 0 (`EPERM`) is accepted only as the shape a filter configured to
  return an error instead of killing would produce. Finally, the same probe
  under the same unit minus its `SystemCallFilter` lines must reach each call:
  succeed, or fail with `EFAULT` (exit 5) for the two memory calls. A probe
  that cannot fail proves nothing.
- Stops the socket and checks the path is gone (`RemoveOnStop`).
- Imports the module with `enable = false` on a second node: no socket, no
  unit, no group.

---

## Status

| in | out (later) |
| --- | --- |
| OSF1–4, OSF6–8: procs, listeners, socket holders, RSS, start, CPU µs, uid, cwd, status, argv, host telemetry | extraction to its own repo (OSF5's remaining half) |
| every kolu consumer: port sensor, memory sampler, start-qualified daemon identity, socket-holder lookup | |
| drishti adoption: process inspection + host telemetry | |
| TSV + `--json`; mandatory `U`/`E` rows | |
| incubates in kolu monorepo (this dir = future repo root) | |

Plan of record (every claim + number measured):  
[os-facts-tool](https://kolu.dev/atlas/os-facts-tool.html)

---

```
License: MIT OR Apache-2.0
Bug reports: don't lie to us and we won't lie to you.
```
