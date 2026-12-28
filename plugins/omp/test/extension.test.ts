import assert from "node:assert/strict";
import { chmodSync, mkdirSync, mkdtempSync, readFileSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import test from "node:test";

import autoMemoryOmp, { formatStatus } from "../extensions/index.ts";
import { parseConfig } from "../extensions/config.ts";

interface LoggedCall {
  args: string[];
  stdin: string;
}

function fakeZodSchema(): Record<string, unknown> {
  const schema: Record<string, unknown> = {};
  schema.describe = () => schema;
  schema.optional = () => schema;
  return schema;
}

function makeFakeZod() {
  return {
    string: () => fakeZodSchema(),
    object: (shape: unknown) => ({ type: "object", shape }),
  };
}

function makeFakePi() {
  const handlers = new Map<string, (event: unknown, ctx: unknown) => Promise<unknown>>();
  const commands = new Map<string, { handler: (args: string, ctx: unknown) => Promise<void> }>();
  const tools = new Map<string, { execute: (...args: unknown[]) => Promise<unknown> }>();
  const messages: unknown[] = [];
  const appended: unknown[] = [];
  const pi = {
    zod: makeFakeZod(),
    on(name: string, handler: (event: unknown, ctx: unknown) => Promise<unknown>) {
      handlers.set(name, handler);
    },
    registerCommand(name: string, def: { handler: (args: string, ctx: unknown) => Promise<void> }) {
      commands.set(name, def);
    },
    registerTool(def: { name: string; execute: (...args: unknown[]) => Promise<unknown> }) {
      tools.set(def.name, def);
    },
    sendMessage(message: unknown) {
      messages.push(message);
    },
    appendEntry(...args: unknown[]) {
      appended.push(args);
    },
  };
  return { pi, handlers, commands, tools, messages, appended };
}

function makeFakeBinary(dir: string): string {
  const script = join(dir, "fake-auto-memory.mjs");
  writeFileSync(
    script,
    `#!/usr/bin/env node
import { appendFileSync, readFileSync } from "node:fs";
const args = process.argv.slice(2);
const stdin = readFileSync(0, "utf8");
appendFileSync(process.env.FAKE_AM_LOG, JSON.stringify({ args, stdin }) + "\\n");
if (args[0] === "hook" && args[1] === "session-start") {
  process.stdout.write("# Auto Memory\\n\\nSession brief\\n");
} else if (args[0] === "hook" && args[1] === "pre-compact") {
  process.stdout.write("Captured checkpoint: OMP session test\\n");
} else if (args[0] === "tool" && args[1] === "write-note") {
  process.stdout.write(JSON.stringify({
    title: "omp captured",
    permalink: "omp-proj/omp/sessions/omp-captured",
    action: "updated",
  }) + "\\n");
} else if (args[0] === "tool" && args[1] === "search-notes") {
  process.stdout.write(JSON.stringify({
    results: [{ title: "Prior", permalink: "omp-proj/omp/prior", matched_chunk: "prior context" }],
  }) + "\\n");
} else {
  process.stdout.write("{}\\n");
}
`,
  );
  chmodSync(script, 0o755);
  return script;
}

test("omp extension bridges lifecycle events, commands, tools, and capture", async () => {
  const root = mkdtempSync(join(tmpdir(), "am-omp-extension-"));
  const logPath = join(root, "calls.jsonl");
  const binary = makeFakeBinary(root);
  const workspace = join(root, "workspace");
  mkdirSync(join(workspace, ".omp"), { recursive: true });
  writeFileSync(
    join(workspace, ".omp", "auto-memory.json"),
    JSON.stringify({ project: "omp-proj", captureMinChars: 5 }),
  );

  const previous = {
    bin: process.env.AUTO_MEMORY_BIN,
    log: process.env.FAKE_AM_LOG,
    trust: process.env.AUTO_MEMORY_OMP_TRUST_WORKSPACE,
  };
  process.env.AUTO_MEMORY_BIN = binary;
  process.env.FAKE_AM_LOG = logPath;
  process.env.AUTO_MEMORY_OMP_TRUST_WORKSPACE = "1";

  try {
    const branch = [
      {
        id: "e1",
        parentId: null,
        message: {
          role: "user",
          content: `<skill name="am-orient" location="/tmp/skill/SKILL.md">body</skill> orient this repo`,
        },
      },
      {
        id: "e2",
        parentId: "e1",
        message: { role: "assistant", content: [{ type: "text", text: "Short answer" }] },
      },
    ];
    const notifications: Array<[string, string]> = [];
    const makeContext = (kind = "main") => ({
      cwd: workspace,
      hasUI: true,
      agent: { kind },
      model: { provider: "test", id: "model-x" },
      sessionManager: {
        getSessionId: () => "session-1",
        getSessionFile: () => "/tmp/omp-session.jsonl",
        getBranch: () => branch,
        getEntries: () => branch,
        getLeafId: () => "e2",
      },
      ui: {
        notify(message: string, level: string) {
          notifications.push([message, level]);
        },
      },
    });
    const ctx = makeContext();
    const fake = makeFakePi();
    autoMemoryOmp(fake.pi as never);
    const calls = (): LoggedCall[] =>
      readFileSync(logPath, "utf8")
        .trim()
        .split("\n")
        .filter(Boolean)
        .map((line) => JSON.parse(line) as LoggedCall);

    await fake.handlers.get("session_start")!({}, ctx);
    const injected = await fake.handlers.get("before_agent_start")!(
      { reason: "prompt", prompt: "orient this repo" },
      ctx,
    ) as { message: { customType: string; content: string } };
    assert.equal(injected.message.customType, "auto-memory-omp");
    assert.match(injected.message.content, /Session brief/);
    const recallCall = calls()[0];
    assert.deepEqual(
      recallCall.args,
      ["hook", "session-start", "--harness", "omp", "--project-dir", workspace],
    );
    const payload = JSON.parse(recallCall.stdin) as {
      session_id: string;
      branch_id: string;
      transcript_path: string;
      turns: Array<{ role: string; text: string }>;
    };
    assert.equal(payload.session_id, "session-1");
    assert.equal(payload.branch_id, "e1");
    assert.equal(payload.transcript_path, "/tmp/omp-session.jsonl");
    assert.deepEqual(payload.turns, [
      { role: "user", text: "/am-orient orient this repo" },
      { role: "assistant", text: "Short answer" },
    ]);

    await fake.handlers.get("session_before_compact")!(
      { branchEntries: branch, signal: new AbortController().signal },
      ctx,
    );
    const compactCall = calls()[1];
    assert.deepEqual(
      compactCall.args,
      ["hook", "pre-compact", "--harness", "omp", "--project-dir", workspace],
    );
    assert.equal((JSON.parse(compactCall.stdin) as { trigger: string }).trigger, "auto");
    assert.ok(notifications.some(([message]) => message.includes("Captured checkpoint")));

    // Non-terminal agent_end runs are skipped; a settled run captures.
    await fake.handlers.get("agent_end")!({ messages: [], willContinue: true }, ctx);
    assert.equal(calls().length, 2);
    await fake.handlers.get("agent_end")!({ messages: [] }, ctx);
    const settledCall = calls()[2];
    assert.equal((JSON.parse(settledCall.stdin) as { trigger: string }).trigger, "settled");

    // Subagents never receive automatic recall or capture.
    const subagent = makeContext("sub");
    await fake.handlers.get("session_start")!({}, subagent);
    assert.equal(
      await fake.handlers.get("before_agent_start")!(
        { reason: "prompt", prompt: "subagent work" },
        subagent,
      ),
      undefined,
    );
    assert.equal(calls().length, 3);

    await fake.commands.get("am-recall")!.handler("prior topic", ctx);
    const searchCall = calls()[3];
    assert.deepEqual(searchCall.args.slice(0, 2), ["tool", "search-notes"]);
    assert.ok(searchCall.args.includes("omp-proj"));
    assert.ok(searchCall.args.includes("omp_session"));
    assert.ok(searchCall.args.includes("prior topic"));
    assert.match(
      (fake.messages[0] as { content: string }).content,
      /Prior — omp-proj\/omp\/prior/,
    );

    await fake.commands.get("am-status")!.handler("", ctx);
    assert.ok(notifications.some(([message]) => message.includes("project: omp-proj")));
    assert.ok(notifications.some(([message]) => message.includes("workspace trust: on")));

    await fake.commands.get("am-capture")!.handler("Handoff title", ctx);
    const writeCall = calls()[4];
    assert.deepEqual(writeCall.args.slice(0, 2), ["tool", "write-note"]);
    assert.ok(writeCall.args.includes("--overwrite") === false);
    assert.match(writeCall.stdin, /type: "omp_session"/);
    assert.ok(notifications.some(([message]) => message.includes("omp captured")));

    const captureTool = await fake.tools.get("am_capture")!.execute(
      "call-1",
      { title: "Tool title" },
      new AbortController().signal,
      undefined,
      ctx,
    ) as { content: Array<{ text: string }> };
    assert.match(captureTool.content[0].text, /omp captured/);

    delete process.env.AUTO_MEMORY_OMP_TRUST_WORKSPACE;
    const before = calls().length;
    await fake.handlers.get("session_start")!({}, ctx);
    assert.equal(
      await fake.handlers.get("before_agent_start")!({ reason: "prompt", prompt: "again" }, ctx),
      undefined,
    );
    assert.equal(calls().length, before);
    assert.ok(
      formatStatus(parseConfig({ project: "omp-proj" }), false).includes(
        "auto recall: blocked (workspace not trusted)",
      ),
    );
  } finally {
    if (previous.bin === undefined) delete process.env.AUTO_MEMORY_BIN;
    else process.env.AUTO_MEMORY_BIN = previous.bin;
    if (previous.log === undefined) delete process.env.FAKE_AM_LOG;
    else process.env.FAKE_AM_LOG = previous.log;
    if (previous.trust === undefined) delete process.env.AUTO_MEMORY_OMP_TRUST_WORKSPACE;
    else process.env.AUTO_MEMORY_OMP_TRUST_WORKSPACE = previous.trust;
  }
});
