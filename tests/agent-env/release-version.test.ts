import assert from "node:assert/strict";
import { test } from "node:test";
import { computeNextVersion } from "../../scripts/next-version.ts";

test("computeNextVersion handles auto conventional bumps, 0.x breaking guard, RC progression, promotion, and custom versions", () => {
  // Patch on fix/chore commits
  assert.deepEqual(
    computeNextVersion({
      latestTag: "v0.1.0",
      currentVersion: "0.1.0",
      commits: ["fix: handle symlinked cache", "docs: clarify install"],
      bump: "auto",
    }),
    {
      previousTag: "v0.1.0",
      baseVersion: "0.1.0",
      version: "0.1.1",
      tag: "v0.1.1",
      prerelease: false,
      reason: "auto: patch/maintenance commit(s)",
    },
  );

  // Minor on feat commit
  const featRes = computeNextVersion({
    latestTag: "v0.1.0",
    currentVersion: "0.1.0",
    commits: ["fix: typo", "feat(cli): add cut-release workflow"],
    bump: "auto",
  });
  assert.equal(featRes.version, "0.2.0");
  assert.equal(featRes.prerelease, false);

  // Breaking change on 0.x bumps minor (avoids accidental 1.0.0 jump)
  const break0 = computeNextVersion({
    latestTag: "v0.1.0",
    currentVersion: "0.1.0",
    commits: ["feat!: rename flag"],
    bump: "auto",
  });
  assert.equal(break0.version, "0.2.0");

  // Breaking change on >=1.0.0 bumps major
  const break1 = computeNextVersion({
    latestTag: "v1.2.3",
    currentVersion: "1.2.3",
    commits: ["refactor: change lock\n\nBREAKING CHANGE: lock v3"],
    bump: "auto",
  });
  assert.equal(break1.version, "2.0.0");

  // Starting an RC from stable v0.1.0 with feat commit -> v0.2.0-rc.1
  const rc1 = computeNextVersion({
    latestTag: "v0.1.0",
    currentVersion: "0.1.0",
    commits: ["feat: new adapter"],
    bump: "rc",
  });
  assert.equal(rc1.version, "0.2.0-rc.1");
  assert.equal(rc1.prerelease, true);

  // Incrementing RC from v0.2.0-rc.1 -> v0.2.0-rc.2
  const rc2 = computeNextVersion({
    latestTag: "v0.2.0-rc.1",
    currentVersion: "0.2.0-rc.1",
    commits: ["fix: rc bug"],
    bump: "rc",
  });
  assert.equal(rc2.version, "0.2.0-rc.2");
  assert.equal(rc2.prerelease, true);

  // Promoting RC v0.2.0-rc.2 to stable with auto + prerelease=false -> v0.2.0
  const promoted = computeNextVersion({
    latestTag: "v0.2.0-rc.2",
    currentVersion: "0.2.0-rc.2",
    commits: [],
    bump: "auto",
    prerelease: false,
  });
  assert.equal(promoted.version, "0.2.0");
  assert.equal(promoted.prerelease, false);

  // Explicit major bump (e.g. graduating to 1.0.0)
  const major1 = computeNextVersion({
    latestTag: "v0.9.2",
    currentVersion: "0.9.2",
    commits: ["chore: ready for v1"],
    bump: "major",
  });
  assert.equal(major1.version, "1.0.0");

  // Custom version (e.g. v2 branch RC)
  const custom = computeNextVersion({
    latestTag: "v1.4.0",
    currentVersion: "1.4.0",
    commits: ["feat!: v2 architecture"],
    bump: "auto",
    customVersion: "v2.0.0-rc.1",
  });
  assert.equal(custom.version, "2.0.0-rc.1");
  assert.equal(custom.tag, "v2.0.0-rc.1");
  assert.equal(custom.prerelease, true);
});
