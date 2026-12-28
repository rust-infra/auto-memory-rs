import assert from "node:assert/strict";
import test from "node:test";

import {
  buildCaptureDraft,
  captureTurns,
  extractSessionTurns,
} from "../extensions/session.ts";
import { captureUserText, deriveUserRequest } from "../extensions/skill-prompt.ts";

test("extractSessionTurns reads omp message entries and ignores non-message entries", () => {
  const turns = extractSessionTurns([
    { id: "e1", parentId: null, message: { role: "user", content: "Implement omp support" } },
    { id: "e2", parentId: "e1", message: { role: "assistant", content: [{ type: "text", text: "Added plugin" }] } },
    { id: "e3", parentId: "e2", message: { role: "toolResult", content: "ignored" } },
  ]);
  assert.deepEqual(turns, [
    { role: "user", text: "Implement omp support" },
    { role: "assistant", text: "Added plugin" },
  ]);
});

test("skill envelopes are captured as the user's request", () => {
  const expanded = `<skill name="am-orient" location="/repo/skills/am-orient/SKILL.md">\n# Huge skill\n</skill>\n\norient this repo`;
  assert.equal(captureUserText(expanded), "/am-orient orient this repo");
  assert.equal(deriveUserRequest(expanded), "/am-orient orient this repo");
  assert.equal(
    captureTurns([
      { role: "user", text: expanded },
      { role: "assistant", text: "Working" },
    ])[0].text,
    "/am-orient orient this repo",
  );
});

test("buildCaptureDraft uses a stable omp session/branch identity", () => {
  const base = {
    turns: [{ role: "user" as const, text: "Plan the migration" }],
    cwd: "/tmp/repo",
    project: "notes",
    sessionId: "session-1",
    branchId: "branch-1",
    model: "test/model",
  };
  const first = buildCaptureDraft(base);
  const second = buildCaptureDraft({ ...base });
  const otherBranch = buildCaptureDraft({ ...base, branchId: "branch-2" });
  assert.ok(first);
  assert.ok(second);
  assert.ok(otherBranch);
  assert.match(first.title, /^OMP session [a-f0-9]{64}$/);
  assert.equal(second.title, first.title);
  assert.notEqual(otherBranch.title, first.title);
  assert.match(first.content, /type: "omp_session"/);
  assert.match(first.content, /agent: "omp"/);
  assert.match(first.content, /session_id: "session-1"/);
  assert.match(first.content, /omp_branch_id: "branch-1"/);
  assert.match(first.content, /- \*\*user:\*\* Plan the migration/);
  assert.match(first.content, /- \[next_step\] Review this checkpoint/);
});
