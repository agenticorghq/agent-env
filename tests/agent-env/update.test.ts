import { test } from "node:test";
import assert from "node:assert/strict";
import fs from "node:fs";
import path from "node:path";
import {
  activateCandidate,
  activateCandidateFile,
  hashFile,
  probeExecutable,
  restorePrevious,
} from "../../src/agent-env/update.ts";
import { hash } from "../../src/agent-env/model.ts";
import { file, privateJson, replace } from "../../src/agent-env/fs.ts";
import { fixture } from "./fixtures.ts";

const working = Buffer.from(
  '#!/bin/sh\nif [ "$1" = version ]; then echo "agent-env 0.1.1"; else echo "agent-env apply help"; fi\n',
);

test("F08 checksum-correct failing candidate never replaces working binary", () =>
  fixture((root) => {
    replace(root, ".local/bin/agent-env", file(working, 0o755));
    const bad = Buffer.from("#!/bin/sh\nexit 37\n");
    assert.throws(() => activateCandidate(root, bad, hash(bad)), /failed/);
    assert.deepEqual(fs.readFileSync(path.join(root, ".local/bin/agent-env")), working);
  }));

test("F08 successful activation preserves previous executable", () =>
  fixture((root) => {
    replace(root, ".local/bin/agent-env", file(working, 0o755));
    const next = Buffer.from(working.toString().replace("0.1.1", "0.1.2"));
    assert.equal(activateCandidate(root, next, hash(next)), true);
    assert.deepEqual(fs.readFileSync(path.join(root, ".local/bin/agent-env.previous")), working);
    assert.deepEqual(fs.readFileSync(path.join(root, ".local/bin/agent-env")), next);
  }));

test("F08 startup failure after activation restores previous binary", () =>
  fixture((root) => {
    replace(root, ".local/bin/agent-env", file(working, 0o755));
    const next = Buffer.from(working.toString().replace("0.1.1", "0.1.2"));
    assert.throws(
      () =>
        activateCandidate(root, next, hash(next), (p, r) => {
          if (path.basename(p) === "agent-env") throw new Error("post-activation startup failed");
          probeExecutable(p, r);
        }),
      /post-activation/,
    );
    assert.deepEqual(fs.readFileSync(path.join(root, ".local/bin/agent-env")), working);
  }));

test("F08 interrupted bad activation rolls back before another update", () =>
  fixture((root) => {
    const bad = Buffer.from("#!/bin/sh\nexit 37\n");
    replace(root, ".local/bin/agent-env.previous", file(working, 0o755));
    replace(root, ".local/bin/agent-env", file(bad, 0o755));
    privateJson(root, ".agent-env/.state/updater/pending.json", {
      schema: 1,
      candidateHash: hash(bad),
      previousHash: hash(working),
    });
    assert.throws(() => activateCandidate(root, working, hash(working)), /failed/);
    assert.deepEqual(fs.readFileSync(path.join(root, ".local/bin/agent-env")), working);
  }));

test("F08 checksum failure has no filesystem effects", () =>
  fixture((root) => {
    assert.throws(() => activateCandidate(root, working, "a".repeat(64)), /checksum/);
    assert.equal(fs.existsSync(path.join(root, ".agent-env")), false);
  }));

test("Same-version reinstall repairs missing executable permissions", () =>
  fixture((root) => {
    replace(root, ".local/bin/agent-env", file(working, 0o644));
    assert.equal(activateCandidate(root, working, hash(working)), true);
    assert.ok(fs.statSync(path.join(root, ".local/bin/agent-env")).mode & 0o100);
    probeExecutable(path.join(root, ".local/bin/agent-env"), root);
  }));

test("restorePrevious restores verified prior binary and refuses tampered backup", () =>
  fixture((root) => {
    replace(root, ".local/bin/agent-env", file(working, 0o755));
    const next = Buffer.from(working.toString().replace("0.1.1", "0.1.2"));
    assert.equal(activateCandidate(root, next, hash(next)), true);
    restorePrevious(root);
    assert.deepEqual(fs.readFileSync(path.join(root, ".local/bin/agent-env")), working);

    // Tampered backup refuses restore.
    assert.equal(activateCandidate(root, next, hash(next)), true);
    replace(root, ".local/bin/agent-env.previous", file(Buffer.from("tampered"), 0o755));
    assert.throws(() => restorePrevious(root), /Cannot safely restore/);
    assert.deepEqual(fs.readFileSync(path.join(root, ".local/bin/agent-env")), next);
  }));

test("activateCandidateFile streams file activation, handles 0o555 read-only binaries, and preserves rollback metadata", () =>
  fixture((root, base) => {
    const srcPath = path.join(base, "candidate-bin");
    fs.writeFileSync(srcPath, working, { mode: 0o555 });
    assert.equal(hashFile(srcPath), hash(working));
    // Initial install via streaming file path (previousHash is null).
    assert.equal(activateCandidateFile(root, srcPath, hash(working)), true);
    assert.deepEqual(fs.readFileSync(path.join(root, ".local/bin/agent-env")), working);
    // No previous backup on first install gives a clear distinct error.
    assert.throws(() => restorePrevious(root), /No previous executable backup exists/);

    // Upgrading over a read-only (0o555) active binary succeeds without EACCES during backup fsync.
    fs.chmodSync(path.join(root, ".local/bin/agent-env"), 0o555);
    const next = Buffer.from(working.toString().replace("0.1.1", "0.1.2"));
    const nextPath = path.join(base, "next-bin");
    fs.writeFileSync(nextPath, next, { mode: 0o555 });
    assert.equal(activateCandidateFile(root, nextPath, hash(next)), true);
    assert.deepEqual(fs.readFileSync(path.join(root, ".local/bin/agent-env")), next);
    assert.equal(fs.statSync(path.join(root, ".local/bin/agent-env.previous")).mode & 0o777, 0o555);

    // Simulate an interrupted commit where the new candidate is already in place and valid (preserving channel/tag).
    replace(root, ".local/bin/agent-env.previous", file(working, 0o755));
    replace(root, ".local/bin/agent-env", file(next, 0o755));
    privateJson(root, ".agent-env/.state/updater/pending.json", {
      schema: 1,
      candidateHash: hash(next),
      previousHash: hash(working),
      channel: "preview",
      tag: "agent-env-" + "d".repeat(40),
    });
    // Running activateCandidate on the already-active hash resolves pending.json and preserves channel/tag in last.json.
    assert.equal(activateCandidate(root, next, hash(next)), false);
    const recoveredLast = JSON.parse(fs.readFileSync(path.join(root, ".agent-env/.state/updater/last.json"), "utf8"));
    assert.equal(recoveredLast.channel, "preview");
    assert.equal(recoveredLast.tag, "agent-env-" + "d".repeat(40));
    // Running restorePrevious restores previous cleanly.
    restorePrevious(root);
    assert.deepEqual(fs.readFileSync(path.join(root, ".local/bin/agent-env")), working);
    assert.equal(fs.existsSync(path.join(root, ".agent-env/.state/updater/pending.json")), false);
    // Repeating rollback reports no further backup cleanly instead of a misleading hash mismatch.
    assert.throws(() => restorePrevious(root), /No previous executable backup exists/);

    // If the backup itself fails the startup probe, restorePrevious leaves the active executable intact.
    assert.equal(activateCandidateFile(root, nextPath, hash(next)), true);
    assert.throws(
      () =>
        restorePrevious(root, (p) => {
          if (p.endsWith(".previous")) throw new Error("backup probe failed");
        }),
      /backup probe failed/,
    );
    assert.deepEqual(fs.readFileSync(path.join(root, ".local/bin/agent-env")), next);
  }));
