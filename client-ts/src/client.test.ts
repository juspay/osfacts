/**
 * Contract pins for the client — fixtures only, no OS. Spawn round-trips
 * against a real binary live in the consumer (padi) live suite.
 */

import { describe, expect, it } from "vitest";
import { chmod, mkdtemp, readFile, rm, writeFile } from "node:fs/promises";
import { createServer } from "node:net";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { Effect, Fiber } from "effect";
import {
  emptySnapshotReading,
  isOsfactsClientError,
  OsfactsParseError,
  OsfactsSpawnError,
  OsfactsVersionError,
  parseHostOutput,
  parseSnapshotOutput,
  parseSocketHoldersOutput,
  OSFACTS_FORMAT_VERSION,
  privilegedSnapshot,
  snapshotHost,
  snapshotPids,
  snapshotPidsSync,
  snapshotSubtree,
  socketHolders,
  foldSocketOccupancy,
  type SocketHoldersReading,
} from "./client.ts";

const V4_MAPPED_LOOPBACK = "00000000000000000000ffff7f000001";

/**
 * Run `run` against a throwaway executable whose whole body is `body`, and
 * delete it afterwards however `run` ends.
 *
 * A REAL child, not a mock: every rule these pins are about — the exit status,
 * the stderr line, the document written before a non-zero exit — is something
 * only an actual process produces, and a stubbed `execFile` would let the
 * client agree with a fiction. One helper because the mkdtemp → write → chmod →
 * run → `finally` rm dance was written out at every such site, and a site that
 * forgot the `finally` leaks a temp dir per run.
 *
 * `body` is built from the stub's own directory, so a stub that has to report
 * something back (its pid, say) has a path to report it to.
 */
async function withStub<T>(
  body: string | ((dir: string) => string),
  run: (bin: string, dir: string) => T,
): Promise<T> {
  const dir = await mkdtemp(join(tmpdir(), "osfacts-client-"));
  const bin = join(dir, "osfacts-stub");
  try {
    await writeFile(bin, typeof body === "string" ? body : body(dir));
    await chmod(bin, 0o755);
    return await run(bin, dir);
  } finally {
    await rm(dir, { recursive: true, force: true });
  }
}

/** Run a spawning verb to a settled Promise. The verbs return Effects, so a
 *  pin on what one ANSWERS runs it; a pin on how one FAILS lets the rejection
 *  carry the tagged class, exactly as `runPromise` surfaces it. */
const run = Effect.runPromise;

/** Poll `check` until it stops throwing, or give up after a second. Used for
 *  the two facts a signal makes true asynchronously: a child has written its
 *  pid, and a killed child has actually gone. */
async function eventually(check: () => Promise<void> | void): Promise<void> {
  const deadline = Date.now() + 1_000;
  for (;;) {
    try {
      await check();
      return;
    } catch (error) {
      if (Date.now() > deadline) throw error;
      await new Promise((resolve) => setTimeout(resolve, 10));
    }
  }
}

/** Is this pid still around? Signal 0 checks for the process without sending
 *  anything; ESRCH is the kernel saying it is gone. */
function alive(pid: number): boolean {
  try {
    process.kill(pid, 0);
    return true;
  } catch {
    return false;
  }
}

const SNAPSHOT_SAMPLE = [
  "V\t2",
  "P\t1\t0\tlaunchd",
  "P\t4200\t1\tzsh",
  "P\t4242\t4200\tnode",
  "M\t4242\t12345678",
  "S\t4242\t1710000000123456",
  "C\t4242\t987654",
  "UID\t4242\t1000",
  'CWD\t4242\t"/tmp/a\\tb\\nc"',
  "STAT\t4242\tR\t-5\t12",
  'ARGV\t4242\t["node","a\\tb","c\\nd","e\\u0000f"]',
  "L\tclaimed\t4242\t1000\t5173\t7f000001",
  `L\tunclaimed\t-\t0\t8081\t${V4_MAPPED_LOOPBACK}`,
  "U\t991\tports\tEACCES",
  "E\tdarwin_tcp_pcblist\tports_unclaimed\tBLIND_OR_EMPTY",
  "",
].join("\n");

const HOLDERS_SAMPLE = [
  "V\t2",
  "H\tclaimed\t4242",
  "H\tunclaimed\t-",
  "P\t4242\t4200\tkaval",
  "U\t4243\tproc\tESRCH",
  "E\tdarwin_proc_fds\tsocket_holders\tBLIND_OR_EMPTY",
  "",
].join("\n");

const HOST_SAMPLE = [
  "V\t2",
  "HLOAD\t0.5\t1\t1.5",
  "HMEM\t16000\t8000",
  "HSWAP\t2000\t100",
  "HUP\t123456",
  'HCPU\t0\t10\t20\t30\t40\t"Apple M1 Max"\t-',
  "HNET\ten0\t100\t200",
  "HDISK\t/\t1000\t700\t800",
  "E\tsysinfo_networks\tnet\tBLIND_OR_EMPTY",
  "",
].join("\n");

describe("parseSnapshotOutput", () => {
  it("reads the v2 P/M/S/C/UID/CWD/STAT/ARGV/L/U/E contract", () => {
    const r = parseSnapshotOutput(SNAPSHOT_SAMPLE);
    expect(r.procs).toEqual([
      { pid: 1, ppid: 0, name: "launchd" },
      { pid: 4200, ppid: 1, name: "zsh" },
      { pid: 4242, ppid: 4200, name: "node" },
    ]);
    expect(r.memory).toEqual([{ pid: 4242, rssBytes: 12345678 }]);
    expect(r.startTimes).toEqual([
      { pid: 4242, startUnixUs: 1710000000123456 },
    ]);
    expect(r.cpuTimes).toEqual([{ pid: 4242, cpuTimeUs: 987654 }]);
    expect(r.uids).toEqual([{ pid: 4242, uid: 1000 }]);
    expect(r.cwds).toEqual([{ pid: 4242, cwd: "/tmp/a\tb\nc" }]);
    expect(r.statuses).toEqual([
      { pid: 4242, state: "R", nice: -5, threads: 12 },
    ]);
    expect(r.argv).toEqual([
      { pid: 4242, argv: ["node", "a\tb", "c\nd", "e\0f"] },
    ]);
    expect(r.ports).toEqual([
      {
        status: "claimed",
        pid: 4242,
        uid: 1000,
        port: 5173,
        address: "7f000001",
      },
      {
        status: "unclaimed",
        uid: 0,
        port: 8081,
        address: V4_MAPPED_LOOPBACK,
      },
    ]);
    expect(r.unreadable).toEqual([
      { pid: 991, facet: "ports", errno: "EACCES" },
    ]);
    expect(r.errors).toEqual([
      {
        source: "darwin_tcp_pcblist",
        facet: "ports_unclaimed",
        code: "BLIND_OR_EMPTY",
      },
    ]);
  });

  it("offers a host-wide process snapshot without a fake pid scope", async () => {
    await withStub(
      '#!/bin/sh\n[ "$#" = 2 ] && [ "$1" = snapshot ] && [ "$2" = --uid ] || exit 9\nprintf "V\\t2\\nUID\\t1\\t0\\n"\n',
      (bin) =>
        expect(run(snapshotHost(bin, { uid: true }))).resolves.toMatchObject({
          uids: [{ pid: 1, uid: 0 }],
        }),
    );
  });

  it("keeps the E rows of a totally-blind probe that exited non-zero", async () => {
    // The binary's documented total-failure path is "write the V line and its
    // E rows, then exit 1". That document is the only place the answer to
    // *which source went blind* exists; discarding it for the exit status left
    // every consumer an opaque "non-zero exit".
    await withStub(
      '#!/bin/sh\nprintf "V\\t2\\nE\\tproc_readdir\\tproc\\tEACCES\\n"\nexit 1\n',
      (bin) =>
        expect(run(snapshotHost(bin, { procs: true }))).resolves.toMatchObject({
          procs: [],
          errors: [{ source: "proc_readdir", facet: "proc", code: "EACCES" }],
        }),
    );
  });

  it("still fails loudly when a non-zero exit produced no document", async () => {
    await withStub('#!/bin/sh\necho "boom" >&2\nexit 3\n', (bin) =>
      expect(run(snapshotHost(bin, { procs: true }))).rejects.toThrow(
        OsfactsSpawnError,
      ),
    );
  });

  it("refuses a version it does not speak", () => {
    expect(() => parseSnapshotOutput("V\t1\nP\t1\t0\tlaunchd\n")).toThrow(
      OsfactsVersionError,
    );
    expect(() => parseSnapshotOutput("P\t1\t0\tlaunchd\n")).toThrow(
      OsfactsVersionError,
    );
    try {
      parseSnapshotOutput("V\t1\n");
    } catch (e) {
      // The `kind` string a caller used to compare by hand is now the class
      // itself — narrowed by the guard, not by a spelling that nothing checked.
      expect(isOsfactsClientError(e)).toBe(true);
      expect(e).toBeInstanceOf(OsfactsVersionError);
      expect((e as Error).message).toContain(String(OSFACTS_FORMAT_VERSION));
    }
  });

  /** Nothing to walk is not a question for the binary. `""` is a path
   *  `assertBinPath` refuses, so a reading coming back at all proves no spawn
   *  was attempted. */
  it("answers an empty pid scope without spawning anything", async () => {
    await expect(
      run(snapshotPids("", [], { startTime: true })),
    ).resolves.toEqual(emptySnapshotReading());
    await expect(
      run(snapshotSubtree("", [], { startTime: true })),
    ).resolves.toEqual(emptySnapshotReading());
    expect(snapshotPidsSync("", [], { startTime: true })).toEqual(
      emptySnapshotReading(),
    );
  });

  it("fails loudly on every row it cannot read", () => {
    const bad = [
      "V\t2\nP\t1\t0\n",
      "V\t2\nP\tnotapid\t0\tlaunchd\n",
      "V\t2\nM\t1\t0\textra\n",
      "V\t2\nS\t1\t9999999999999999\n",
      "V\t2\nC\t1\tnot-a-time\n",
      "V\t2\nL\towned\t1\t-\t8080\t00000000\n",
      "V\t2\nL\tclaimed\t-\t-\t8080\t00000000\n",
      "V\t2\nL\tunclaimed\t1\t-\t8080\t00000000\n",
      // pid 0 is the kernel's swapper, never a userspace listener. The `H`
      // row refused it from the start; the `L` row let it through, because
      // the same rule was written twice and the copies drifted. One
      // `attribution` reader now states it once.
      "V\t2\nL\tclaimed\t0\t-\t8080\t00000000\n",
      "V\t2\nL\tclaimed\t1\t-\t70000\t00000000\n",
      "V\t2\nL\tclaimed\t1\t-\t8080\tzz000000\n",
      "V\t2\nU\tnotapid\tports\tEACCES\n",
      "V\t2\nU\t1\tunknown\tEACCES\n",
      "V\t2\nE\tproc_net_dev\tnet\tEPERM\n",
      "V\t2\nX\t1\t2\t3\n",
      // An EMPTY field, not a missing one: `Number("")` is 0, so these used to
      // parse as a plausible reading. `arity` counts fields and never looks
      // inside them, so nothing downstream caught it.
      "V\t2\nP\t\t0\tlaunchd\n",
      "V\t2\nM\t1\t\n",
      "V\t2\nSTAT\t1\tR\t\t12\n",
      "V\t2\nSTAT\t1\tR\t \t12\n",
    ];
    for (const body of bad) {
      expect(() => parseSnapshotOutput(body)).toThrow(OsfactsParseError);
    }
  });

  it("refuses a host document — the two verbs are two contracts", () => {
    expect(() => parseSnapshotOutput(HOST_SAMPLE)).toThrow(OsfactsParseError);
  });
});

describe("parseHostOutput", () => {
  it("reads the v2 HLOAD/HMEM/HSWAP/HUP/HCPU/HNET/HDISK/E contract", () => {
    const r = parseHostOutput(HOST_SAMPLE);
    expect(r.load).toEqual({ one: 0.5, five: 1, fifteen: 1.5 });
    // The field is `memory`, matching the JSON face. It could not be, while
    // one type stood for both verbs and `memory` meant per-process RSS.
    expect(r.memory).toEqual({ totalBytes: 16000, availableBytes: 8000 });
    expect(r.swap).toEqual({ totalBytes: 2000, usedBytes: 100 });
    expect(r.uptimeUs).toBe(123456);
    expect(r.cpus).toEqual([
      {
        core: 0,
        userUs: 10,
        systemUs: 20,
        idleUs: 30,
        otherUs: 40,
        model: "Apple M1 Max",
        frequencyMhz: null,
      },
    ]);
    expect(r.networks).toEqual([{ name: "en0", rxBytes: 100, txBytes: 200 }]);
    expect(r.disks).toEqual([
      { mount: "/", totalBytes: 1000, availableBytes: 700, freeBytes: 800 },
    ]);
    expect(r.errors).toEqual([
      { source: "sysinfo_networks", facet: "net", code: "BLIND_OR_EMPTY" },
    ]);
  });

  it("refuses a snapshot document — and a snapshot's facet vocabulary", () => {
    expect(() => parseHostOutput(SNAPSHOT_SAMPLE)).toThrow(OsfactsParseError);
    expect(() =>
      parseHostOutput("V\t2\nE\tdarwin_tcp_pcblist\tports_unclaimed\tX\n"),
    ).toThrow(OsfactsParseError);
  });
});

describe("parseSocketHoldersOutput", () => {
  it("reads the v2 H/P/U/E contract", () => {
    const r = parseSocketHoldersOutput(HOLDERS_SAMPLE);
    expect(r.holders).toEqual([
      { status: "claimed", pid: 4242 },
      { status: "unclaimed" },
    ]);
    expect(r.procs).toEqual([{ pid: 4242, ppid: 4200, name: "kaval" }]);
    expect(r.unreadable).toEqual([
      { pid: 4243, facet: "proc", errno: "ESRCH" },
    ]);
    expect(r.errors).toEqual([
      {
        source: "darwin_proc_fds",
        facet: "socket_holders",
        code: "BLIND_OR_EMPTY",
      },
    ]);
  });

  /** The three answers a consumer must never collapse into one another. */
  it("keeps nobody-holds-it, cannot-name-it, and could-not-look apart", () => {
    expect(parseSocketHoldersOutput("V\t2\n")).toEqual({
      holders: [],
      procs: [],
      unreadable: [],
      errors: [],
    });
    expect(parseSocketHoldersOutput("V\t2\nH\tunclaimed\t-\n").holders).toEqual(
      [{ status: "unclaimed" }],
    );
    expect(
      parseSocketHoldersOutput(
        "V\t2\nE\tproc_net_unix\tsocket_holders\tEACCES\n",
      ),
    ).toMatchObject({ holders: [], errors: [{ facet: "socket_holders" }] });
  });

  it("fails loudly on every row it cannot read", () => {
    const bad = [
      "V\t2\nH\tclaimed\t-\n",
      "V\t2\nH\tunclaimed\t4242\n",
      "V\t2\nH\theld\t4242\n",
      "V\t2\nH\tclaimed\t0\n",
      "V\t2\nH\tclaimed\tnotapid\n",
      "V\t2\nH\tclaimed\n",
      "V\t2\nH\tclaimed\t4242\textra\n",
      "V\t2\nU\t1\tunknown\tEACCES\n",
      // A snapshot's own facet vocabulary — the verbs are separate contracts.
      "V\t2\nE\tproc_net_tcp\tports\tEACCES\n",
    ];
    for (const body of bad) {
      expect(() => parseSocketHoldersOutput(body)).toThrow(OsfactsParseError);
    }
  });

  it("refuses the other verbs' documents", () => {
    expect(() => parseSocketHoldersOutput(SNAPSHOT_SAMPLE)).toThrow(
      OsfactsParseError,
    );
    expect(() => parseSocketHoldersOutput(HOST_SAMPLE)).toThrow(
      OsfactsParseError,
    );
  });
});

describe("socketHolders", () => {
  it("spawns the verb with the path, and pays for --procs only when asked", async () => {
    // The stub echoes its own argv back as the holder's NAME, so the
    // assertions below are about the real command line, not a mock's idea of it.
    await withStub(
      '#!/bin/sh\nprintf "V\\t2\\nH\\tclaimed\\t7\\nP\\t7\\t1\\t%s\\n" "$*"\n',
      async (bin) => {
        await expect(
          run(socketHolders(bin, "/run/user/1000/kaval.sock")),
        ).resolves.toMatchObject({
          holders: [{ status: "claimed", pid: 7 }],
          procs: [{ name: "socket-holders /run/user/1000/kaval.sock" }],
        });
        await expect(
          run(socketHolders(bin, "/run/user/1000/kaval.sock", { procs: true })),
        ).resolves.toMatchObject({
          procs: [{ name: "socket-holders /run/user/1000/kaval.sock --procs" }],
        });
      },
    );
  });

  /** A typed FAILURE of the Effect, not a synchronous throw: the guard is in
   *  the error channel with every other spawn refusal, so a caller that runs
   *  the verb sees one shape rather than two. */
  it("refuses an empty path rather than asking about some other socket", async () => {
    await expect(run(socketHolders("/bin/true", ""))).rejects.toThrow(
      OsfactsSpawnError,
    );
    expect(() => socketHolders("/bin/true", "")).not.toThrow();
  });

  it("keeps the E rows of a blind walk that exited non-zero", async () => {
    await withStub(
      '#!/bin/sh\nprintf "V\\t2\\nE\\tdarwin_proc_fds\\tsocket_holders\\tBLIND_OR_EMPTY\\n"\nexit 1\n',
      (bin) =>
        expect(run(socketHolders(bin, "/run/a.sock"))).resolves.toMatchObject({
          holders: [],
          errors: [{ facet: "socket_holders", code: "BLIND_OR_EMPTY" }],
        }),
    );
  });
});

/**
 * The capability the Effect actually buys, and the reason the spawn is an
 * `Effect.callback` around `execFile` rather than a Promise: a caller that
 * stops waiting KILLS the child.
 *
 * A Promise-shaped spawn had no way to say this. An abandoned
 * `snapshotHost(...)` left a real process running out its five-second deadline
 * against a host nobody was reading — invisible, and multiplied by every
 * abandoned probe.
 */
describe("an interrupted fiber kills the child it started", () => {
  it("leaves no process behind", async () => {
    await withStub(
      // `exec`, so the sleeping process IS the pid the stub reported — a
      // shell that forked would report a pid whose death proves nothing about
      // the sleep it left behind.
      (dir) =>
        `#!/bin/sh\necho $$ > ${join(dir, "child.pid")}\nexec sleep 30\n`,
      async (bin, dir) => {
        const pidFile = join(dir, "child.pid");
        const fiber = Effect.runFork(snapshotHost(bin, { procs: true }));
        let childPid = 0;
        await eventually(async () => {
          childPid = Number((await readFile(pidFile, "utf8")).trim());
          expect(childPid).toBeGreaterThan(0);
        });
        expect(alive(childPid)).toBe(true);

        await run(Fiber.interrupt(fiber));

        await eventually(() => {
          expect(alive(childPid)).toBe(false);
        });
      },
    );
  });
});

describe("a refused ask is never an empty answer", () => {
  /**
   * The binary writes its version line on the USAGE path too, so a document
   * shape alone cannot tell an answer from a refusal. An older binary that
   * does not have the verb the caller asked for exits 2 after that version
   * line — and reading it as a well-formed "nothing found" is how a supervisor
   * would conclude a live socket is free.
   */
  it("refuses a usage-error document (exit 2) rather than parsing it as nothing-found", async () => {
    await withStub(
      '#!/bin/sh\nprintf "V\\t2\\n"\necho "osfacts: unknown command \'socket-holders\'" >&2\nexit 2\n',
      async (bin) => {
        await expect(run(socketHolders(bin, "/run/a.sock"))).rejects.toThrow(
          /unknown command/,
        );
        await expect(run(snapshotHost(bin, { procs: true }))).rejects.toThrow(
          OsfactsSpawnError,
        );
      },
    );
  });
});

/**
 * The sync twin must obey the SAME exit-status rule as the async one.
 *
 * It nearly did not: `promisify(execFile)` reports the exit status on `.code`,
 * but `execFileSync` throws the raw spawnSync result, whose status is
 * `.status` and which carries no `.code` at all. A guard reading only `.code`
 * is therefore silently inert here — it discards the binary's documented
 * exit-1 document (losing the `E` rows that name which source went blind) and
 * would equally have failed to refuse an exit-2 usage document. These pins
 * exist so the twins cannot drift apart again.
 */
describe("the sync twin obeys the same exit-status rule", () => {
  it("keeps the E rows of a totally-blind probe that exited non-zero", async () => {
    await withStub(
      '#!/bin/sh\nprintf "V\\t2\\nE\\tproc_readdir\\tproc\\tEACCES\\n"\nexit 1\n',
      (bin) =>
        expect(snapshotPidsSync(bin, [1], { startTime: true })).toMatchObject({
          startTimes: [],
          errors: [{ source: "proc_readdir", facet: "proc", code: "EACCES" }],
        }),
    );
  });

  it("refuses a usage-error document (exit 2) rather than parsing it as nothing-found", async () => {
    await withStub(
      '#!/bin/sh\nprintf "V\\t2\\n"\necho "osfacts: unknown command" >&2\nexit 2\n',
      (bin) =>
        expect(() => snapshotPidsSync(bin, [1], { startTime: true })).toThrow(
          /unknown command/,
        ),
    );
  });

  it("names the exit status when the failure is not a spawn errno", async () => {
    await withStub("#!/bin/sh\nexit 2\n", (bin) =>
      expect(() => snapshotPidsSync(bin, [1], { startTime: true })).toThrow(
        /exit 2/,
      ),
    );
  });

  it("still fails loudly when a non-zero exit produced no document", async () => {
    await withStub("#!/bin/sh\necho boom >&2\nexit 3\n", (bin) =>
      expect(() => snapshotPidsSync(bin, [1], { startTime: true })).toThrow(
        OsfactsSpawnError,
      ),
    );
  });
});

/** A wire-faithful `socket-holders` document, one field at a time. */
function reading(over: Partial<SocketHoldersReading>): SocketHoldersReading {
  return { holders: [], procs: [], unreadable: [], errors: [], ...over };
}

describe("foldSocketOccupancy — three answers, never one", () => {
  it("names every claimed holder, with its command", () => {
    expect(
      foldSocketOccupancy(
        reading({
          holders: [
            { status: "claimed", pid: 4242 },
            { status: "claimed", pid: 4243 },
          ],
          procs: [{ pid: 4242, ppid: 1, name: "kaval" }],
        }),
      ),
    ).toEqual({
      kind: "held",
      holders: [
        { pid: 4242, command: "kaval" },
        // Named by the OS, but its identity read lost the race — still a
        // holder, and still a kill candidate the handshake may confirm. The
        // name is ABSENT, not `"?"`: a sentinel inside the value would be
        // indistinguishable from a process whose name really is `?`.
        { pid: 4243, command: undefined },
      ],
    });
  });

  it("reports a proven-empty document as `none`, the ONLY proof of freedom", () => {
    expect(foldSocketOccupancy(reading({}))).toEqual({ kind: "none" });
  });

  /** The linux shape: the socket IS bound, and no pid we may inspect holds it. */
  it("keeps a bound-but-unnameable holder out of `none`", () => {
    const folded = foldSocketOccupancy(
      reading({ holders: [{ status: "unclaimed" }] }),
    );

    expect(folded.kind).toBe("unattributed");
    expect(folded).not.toEqual({ kind: "none" });
  });

  /** The darwin shape: the search itself could not complete. */
  it("keeps a blind search out of `none`", () => {
    const folded = foldSocketOccupancy(
      reading({
        errors: [
          {
            source: "darwin_proc_fds",
            facet: "socket_holders",
            code: "BLIND_OR_EMPTY",
          },
        ],
      }),
    );

    expect(folded.kind).toBe("unattributed");
    expect(folded).toMatchObject({
      detail: expect.stringContaining("darwin_proc_fds"),
    });
  });

  /** A named holder is an answer even when its NAME could not be read. That
   *  loss is the shape the verb really emits — a per-pid `U` row, not an
   *  `E … proc …` source error (which `SOCKET_HOLDERS_SOURCE_FACETS` no
   *  longer promises, because no reader can write one). */
  it("still names holders when the identity read lost one pid", () => {
    expect(
      foldSocketOccupancy(
        reading({
          holders: [{ status: "claimed", pid: 7 }],
          unreadable: [{ pid: 7, facet: "proc", errno: "EACCES" }],
        }),
      ),
    ).toEqual({ kind: "held", holders: [{ pid: 7, command: undefined }] });
  });

  /** An unclaimed row beside a claimed one does not weaken the claim: the
   *  recovery has a pid to handshake, which is what it needs. */
  it("prefers a named holder over an unattributed sibling row", () => {
    expect(
      foldSocketOccupancy(
        reading({
          holders: [{ status: "unclaimed" }, { status: "claimed", pid: 9 }],
          procs: [{ pid: 9, ppid: 1, name: "kaval" }],
        }),
      ),
    ).toEqual({ kind: "held", holders: [{ pid: 9, command: "kaval" }] });
  });
});

describe("foldSocketOccupancy refuses a contradictory document", () => {
  /**
   * `none` is the most dangerous answer this fold can give, so it is given
   * only for a document that says nothing at all. A `P` or `U` row names the
   * identity of a holder — both exist only for a pid an `H` row already
   * claimed — so a document carrying one while carrying neither an `H` row nor
   * a blind source is a contradiction, and reading it as an unheld socket
   * would assert absence out of a shape the binary cannot emit.
   */
  it("throws rather than folding a holder-identity-without-a-holder to `none`", () => {
    for (const body of [
      "V\t2\nP\t7\t1\tkaval\n",
      "V\t2\nU\t7\tproc\tEACCES\n",
    ]) {
      const reading = parseSocketHoldersOutput(body);
      expect(() => foldSocketOccupancy(reading)).toThrow(OsfactsParseError);
    }
  });

  it("still folds a genuinely empty document to `none`", () => {
    expect(foldSocketOccupancy(parseSocketHoldersOutput("V\t2\n"))).toEqual({
      kind: "none",
    });
  });
});

/**
 * Serve one body on a real unix socket at a temp path. The helper's contract
 * starts at the connect(2), so a mocked client would miss the errno and EOF
 * rules this verb exists to pin.
 */
async function served<T>(
  body: string,
  runAgainst: (path: string) => Promise<T>,
): Promise<T> {
  const dir = await mkdtemp(join(tmpdir(), "osfacts-privileged-"));
  const path = join(dir, "snapshot.sock");
  const server = createServer((socket) => {
    socket.end(body);
  });
  await new Promise<void>((resolve, reject) => {
    server.once("error", reject);
    server.listen(path, resolve);
  });
  try {
    return await runAgainst(path);
  } finally {
    await new Promise<void>((resolve) => server.close(() => resolve()));
    await rm(dir, { recursive: true, force: true });
  }
}

describe("privilegedSnapshot", () => {
  it("reads the helper's terminated document with the ordinary parser", async () => {
    const body = [
      "V\t2",
      "S\t42\t1700000000000000",
      'CWD\t42\t"/home/worker"',
      "L\tclaimed\t42\t1000\t4242\t0100007f",
      "Z",
      "",
    ].join("\n");
    await served(body, async (path) => {
      const reading = await run(privilegedSnapshot(path));
      expect(reading.startTimes).toEqual([
        { pid: 42, startUnixUs: 1_700_000_000_000_000 },
      ]);
      expect(reading.cwds).toEqual([{ pid: 42, cwd: "/home/worker" }]);
      expect(reading.ports).toEqual([
        {
          status: "claimed",
          pid: 42,
          uid: 1000,
          port: 4242,
          address: "0100007f",
        },
      ]);
    });
  });

  /** A socket has no exit status. Without the marker a write that stopped
   *  halfway is indistinguishable from a short, healthy answer. */
  it("refuses a document that lost its end marker", async () => {
    await served('V\t2\nCWD\t42\t"/home/worker"\n', async (path) => {
      await expect(run(privilegedSnapshot(path))).rejects.toBeInstanceOf(
        OsfactsParseError,
      );
    });
  });

  it("still applies the version gate before the marker is checked", async () => {
    await served("V\t3\n", async (path) => {
      await expect(run(privilegedSnapshot(path))).rejects.toBeInstanceOf(
        OsfactsVersionError,
      );
    });
  });

  /** A row whose last field happens to be `Z` is not an end marker. */
  it("requires the marker as its own line", async () => {
    await served("V\t2\nP\t42\t1\tZ\n", async (path) => {
      await expect(run(privilegedSnapshot(path))).rejects.toBeInstanceOf(
        OsfactsParseError,
      );
    });
  });

  /** `ENOENT` is how a consumer tells "this host has no helper" from
   *  "the helper is present but failing". It rides in the cause, not in the
   *  message text. */
  it("surfaces a missing socket as ENOENT in the spawn error's cause", async () => {
    const dir = await mkdtemp(join(tmpdir(), "osfacts-privileged-"));
    const path = join(dir, "absent.sock");
    try {
      const error = await run(privilegedSnapshot(path)).then(
        () => undefined,
        (cause: unknown) => cause,
      );
      expect(error).toBeInstanceOf(OsfactsSpawnError);
      if (!(error instanceof OsfactsSpawnError)) throw error;
      expect(error.cause).toMatchObject({ code: "ENOENT" });
    } finally {
      await rm(dir, { recursive: true, force: true });
    }
  });
});
