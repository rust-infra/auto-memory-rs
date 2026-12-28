import assert from "node:assert/strict";
import { mkdirSync, mkdtempSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import test from "node:test";

import { parseConfig, projectRef, resolveConfigPath } from "../extensions/config.ts";

test("parseConfig defaults and accepts the documented omp keys", () => {
  assert.deepEqual(parseConfig(), {
    project: undefined,
    projectId: undefined,
    captureFolder: "omp/sessions",
    recallTimeframe: "7d",
    captureEvents: false,
    autoRecall: true,
    autoCapture: true,
    captureMinChars: 80,
    useHookFlow: true,
    debug: false,
  });

  const parsed = parseConfig({
    project: "notes",
    projectId: "project-id",
    captureFolder: "omp/handoffs",
    recallTimeframe: "3d",
    captureEvents: true,
    autoRecall: false,
    autoCapture: false,
    captureMinChars: 12,
    useHookFlow: false,
    debug: true,
    teamProjects: { team: { promoteFolder: "shared" } },
  });
  assert.equal(parsed.project, "notes");
  assert.equal(parsed.projectId, "project-id");
  assert.equal(projectRef(parsed), "project-id");
  assert.equal(parsed.captureFolder, "omp/handoffs");
  assert.equal(parsed.captureEvents, true);
  assert.equal(parsed.autoRecall, false);
  assert.equal(parsed.autoCapture, false);
  assert.equal(parsed.captureMinChars, 12);
  assert.equal(parsed.useHookFlow, false);
});

test("parseConfig fails closed on malformed shapes and unknown keys", () => {
  assert.throws(() => parseConfig({ autoRecall: "yes" }), /must be a boolean/);
  assert.throws(() => parseConfig({ captureMinChars: -1 }), /non-negative number/);
  assert.throws(() => parseConfig({ captureFolder: "" }), /non-empty string/);
  assert.throws(() => parseConfig({ typo: true }), /unknown keys: typo/);
});

test("resolveConfigPath walks up from the workspace to .omp/auto-memory.json", () => {
  const root = mkdtempSync(join(tmpdir(), "am-omp-config-"));
  const workspace = join(root, "packages", "demo");
  mkdirSync(join(root, ".omp"), { recursive: true });
  mkdirSync(workspace, { recursive: true });
  writeFileSync(join(root, ".omp", "auto-memory.json"), "{}");

  assert.equal(resolveConfigPath(workspace), join(root, ".omp", "auto-memory.json"));
});
