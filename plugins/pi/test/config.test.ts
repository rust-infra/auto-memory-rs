import assert from "node:assert/strict";
import { mkdirSync, mkdtempSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import test from "node:test";

import { parseConfig, projectRef, resolveConfigPath } from "../extensions/config.ts";

test("parseConfig defaults and accepts the documented Pi keys", () => {
  assert.deepEqual(parseConfig(), {
    project: undefined,
    projectId: undefined,
    captureFolder: "pi/sessions",
    recallTimeframe: "7d",
    captureEvents: false,
    autoRecall: true,
    autoCapture: true,
    captureMinChars: 80,
    useHookFlow: true,
    mcpEnabled: true,
    mcpExposure: "deferred",
    debug: false,
  });

  const parsed = parseConfig({
    project: "notes",
    projectId: "project-id",
    captureFolder: "pi/handoffs",
    recallTimeframe: "3d",
    captureEvents: true,
    autoRecall: false,
    autoCapture: false,
    captureMinChars: 12,
    useHookFlow: false,
    mcpEnabled: false,
    mcpExposure: "direct",
    debug: true,
    teamProjects: { team: { promoteFolder: "shared" } },
  });
  assert.equal(parsed.project, "notes");
  assert.equal(parsed.projectId, "project-id");
  assert.equal(projectRef(parsed), "project-id");
  assert.equal(parsed.captureFolder, "pi/handoffs");
  assert.equal(parsed.captureEvents, true);
  assert.equal(parsed.autoRecall, false);
  assert.equal(parsed.autoCapture, false);
  assert.equal(parsed.captureMinChars, 12);
  assert.equal(parsed.useHookFlow, false);
  assert.equal(parsed.mcpEnabled, false);
  assert.equal(parsed.mcpExposure, "direct");
});

test("parseConfig fails closed on malformed shapes and retired MCP transport", () => {
  assert.throws(() => parseConfig({ autoRecall: "yes" }), /must be a boolean/);
  assert.throws(() => parseConfig({ captureMinChars: -1 }), /non-negative number/);
  assert.throws(() => parseConfig({ captureFolder: "" }), /non-empty string/);
  assert.throws(() => parseConfig({ mcpEnabled: "yes" }), /must be a boolean/);
  assert.throws(() => parseConfig({ mcpExposure: "sse" }), /must be one of: direct, deferred, codemode/);
  assert.throws(() => parseConfig({ typo: true }), /unknown keys: typo/);
  assert.throws(
    () => parseConfig({ transport: "mcp" }),
    /Pi native MCP replaces the retired adapter transport/,
  );
});

test("resolveConfigPath walks up from the workspace to .pi/auto-memory.json", () => {
  const root = mkdtempSync(join(tmpdir(), "am-pi-config-"));
  const workspace = join(root, "packages", "demo");
  mkdirSync(join(root, ".pi"), { recursive: true });
  mkdirSync(workspace, { recursive: true });
  writeFileSync(join(root, ".pi", "auto-memory.json"), "{}");

  assert.equal(resolveConfigPath(workspace), join(root, ".pi", "auto-memory.json"));
});
