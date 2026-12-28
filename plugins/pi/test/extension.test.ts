import assert from "node:assert/strict";
import { chmodSync, mkdirSync, mkdtempSync, readFileSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import test from "node:test";

import autoMemoryPi, { formatStatus } from "../extensions/index.ts";
import { parseConfig } from "../extensions/config.ts";

interface LoggedCall {
  args: string[];
  stdin: string;
}

function makeFakePi() {
  const handlers = new Map<string, (event: unknown, ctx: unknown) => Promise<unknown>>();
  const commands = new Map<string, { handler: (args: string, ctx: unknown) => Promise<void> }>();
  const tools = new Map<string, { execute: (...args: unknown[]) => Promise<unknown> }>();
  const messages: unknown[] = [];
  const appended: unknown[] = [];
  const mcpRegistrations: Array<{ name: string; config: unknown }> = [];
  const mcpUnregistrations: string[] = [];
  const pi = {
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
    registerMcpServer(name: string, config: unknown) {
      mcpRegistrations.push({ name, config });
    },
    unregisterMcpServer(name: string) {
      mcpUnregistrations.push(name);
    },
  };
  return {
    pi,
    handlers,
    commands,
    tools,
    messages,
    appended,
    mcpRegistrations,
    mcpUnregistrations,
  };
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
  process.stdout.write("Captured checkpoint: Pi session test\\n");
} else if (args[0] === "tool" && args[1] === "write-note") {
  process.stdout.write(JSON.stringify({
    title: "Pi captured",
    permalink: "pi-proj/pi/sessions/pi-captured",
    action: "created",
  }) + "\\n");
} else if (args[0] === "tool" && args[1] === "search-notes") {
  process.stdout.write(JSON.stringify({
    results: [{ title: "Prior", permalink: "pi-proj/pi/prior", matched_chunk: "prior context" }],
  }) + "\\n");
} else {
  process.stdout.write("{}\\n");
}
`,
  );
  chmodSync(script, 0o755);
  return script;
}

test("Pi extension bridges lifecycle events, commands, and manual capture", async () => {
  const root = mkdtempSync(join(tmpdir(), "am-pi-extension-"));
  const logPath = join(root, "calls.jsonl");
  const binary = makeFakeBinary(root);
  const workspace = join(root, "workspace");
  mkdirSync(join(workspace, ".pi"), { recursive: true });
  writeFileSync(
    join(workspace, ".pi", "auto-memory.json"),
    JSON.stringify({ project: "pi-proj", captureMinChars: 5 }),
  );

  const previous = {
    bin: process.env.AUTO_MEMORY_BIN,
    log: process.env.FAKE_AM_LOG,
    trust: process.env.AUTO_MEMORY_PI_TRUST_WORKSPACE,
  };
  process.env.AUTO_MEMORY_BIN = binary;
  process.env.FAKE_AM_LOG = logPath;
  process.env.AUTO_MEMORY_PI_TRUST_WORKSPACE = "1";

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
    const ctx = {
      cwd: workspace,
      hasUI: true,
      signal: new AbortController().signal,
      isProjectTrusted: () => true,
      model: { provider: "test", id: "model-x" },
      sessionManager: {
        getSessionId: () => "session-1",
        getSessionFile: () => "/tmp/pi-session.jsonl",
        getBranch: () => branch,
        getEntries: () => branch,
        getLeafId: () => "e2",
      },
      ui: {
        notify(message: string, level: string) {
          notifications.push([message, level]);
        },
      },
    };
    const fake = makeFakePi();
    autoMemoryPi(fake.pi as never);
    const calls = (): LoggedCall[] =>
      readFileSync(logPath, "utf8")
        .trim()
        .split("\n")
        .filter(Boolean)
        .map((line) => JSON.parse(line) as LoggedCall);

    await fake.handlers.get("session_start")!({}, ctx);
    assert.equal(fake.mcpRegistrations.length, 1);
    assert.equal(fake.mcpRegistrations[0].name, "auto-memory");
    assert.deepEqual(fake.mcpRegistrations[0].config, {
      command: binary,
      args: ["mcp", "--project", "pi-proj"],
      exposure: "deferred",
      description:
        "Search, read, write, and validate notes in the configured Auto Memory project",
    });
    const injected = await fake.handlers.get("before_agent_start")!(
      { prompt: "orient this repo" },
      ctx,
    ) as { message: { customType: string; content: string } };
    assert.equal(injected.message.customType, "auto-memory-pi");
    assert.match(injected.message.content, /Session brief/);
    const recallCall = calls()[0];
    assert.deepEqual(
      recallCall.args,
      ["hook", "session-start", "--harness", "pi", "--project-dir", workspace],
    );
    const payload = JSON.parse(recallCall.stdin) as {
      session_id: string;
      branch_id: string;
      transcript_path: string;
      turns: Array<{ role: string; text: string }>;
    };
    assert.equal(payload.session_id, "session-1");
    assert.equal(payload.branch_id, "e1");
    assert.equal(payload.transcript_path, "/tmp/pi-session.jsonl");
    assert.deepEqual(payload.turns, [
      { role: "user", text: "/am-orient orient this repo" },
      { role: "assistant", text: "Short answer" },
    ]);

    await fake.handlers.get("session_before_compact")!(
      { reason: "threshold", branchEntries: branch, signal: ctx.signal },
      ctx,
    );
    const compactCall = calls()[1];
    assert.deepEqual(
      compactCall.args,
      ["hook", "pre-compact", "--harness", "pi", "--project-dir", workspace],
    );
    assert.equal((JSON.parse(compactCall.stdin) as { trigger: string }).trigger, "threshold");
    assert.ok(notifications.some(([message]) => message.includes("Captured checkpoint")));

    await fake.handlers.get("agent_settled")!({}, ctx);
    const settledCall = calls()[2];
    assert.equal((JSON.parse(settledCall.stdin) as { trigger: string }).trigger, "settled");

    await fake.commands.get("am-recall")!.handler("prior topic", ctx);
    const searchCall = calls()[3];
    assert.deepEqual(searchCall.args.slice(0, 2), ["tool", "search-notes"]);
    assert.ok(searchCall.args.includes("--project"));
    assert.ok(searchCall.args.includes("pi-proj"));
    assert.ok(searchCall.args.includes("prior topic"));
    assert.match(
      (fake.messages[0] as { content: string }).content,
      /Prior — pi-proj\/pi\/prior/,
    );

    await fake.commands.get("am-status")!.handler("", ctx);
    assert.ok(notifications.some(([message]) => message.includes("project: pi-proj")));
    assert.ok(notifications.some(([message]) => message.includes("workspace trust: on")));
    assert.ok(
      notifications.some(([message]) =>
        message.includes("mcp server: on (registered, exposure: deferred)")
      ),
    );

    await fake.commands.get("am-capture")!.handler("Handoff title", ctx);
    const writeCall = calls()[4];
    assert.deepEqual(writeCall.args.slice(0, 2), ["tool", "write-note"]);
    assert.ok(writeCall.args.includes("--overwrite") === false);
    assert.match(writeCall.stdin, /type: "pi_session"/);
    assert.ok(notifications.some(([message]) => message.includes("Pi captured")));

    const captureTool = await fake.tools.get("am_capture")!.execute(
      "call-1",
      { title: "Tool title" },
      ctx.signal,
      undefined,
      ctx,
    ) as { content: Array<{ text: string }> };
    assert.match(captureTool.content[0].text, /Pi captured/);

    // Native Pi project trust is enough for automatic triggers; the env flag
    // remains an explicit override for older Pi or non-trusted contexts.
    delete process.env.AUTO_MEMORY_PI_TRUST_WORKSPACE;
    const beforeProjectTrust = calls().length;
    await fake.handlers.get("session_start")!({}, ctx);
    const autoTriggered = await fake.handlers.get("before_agent_start")!(
      { prompt: "project trusted" },
      ctx,
    ) as { message: { customType: string; content: string } };
    assert.equal(autoTriggered.message.customType, "auto-memory-pi");
    assert.match(autoTriggered.message.content, /Session brief/);
    assert.equal(calls().length, beforeProjectTrust + 1);
    assert.equal(
      formatStatus(parseConfig({ project: "pi-proj" }), false).includes(
        "auto recall: blocked (workspace not trusted)",
      ),
      true,
    );
    assert.equal(
      formatStatus(parseConfig({ project: "pi-proj" }), false).includes(
        "mcp server: on (registered, exposure: deferred)",
      ),
      true,
    );

    // Disabling MCP unregisters the extension-owned server; changing exposure
    // re-registers with the new config; untrusted projects never register.
    writeFileSync(
      join(workspace, ".pi", "auto-memory.json"),
      JSON.stringify({ project: "pi-proj", captureMinChars: 5, mcpEnabled: false }),
    );
    await fake.handlers.get("session_start")!({}, ctx);
    assert.deepEqual(fake.mcpUnregistrations, ["auto-memory"]);

    writeFileSync(
      join(workspace, ".pi", "auto-memory.json"),
      JSON.stringify({ project: "pi-proj", captureMinChars: 5, mcpExposure: "direct" }),
    );
    await fake.handlers.get("session_start")!({}, ctx);
    assert.equal(fake.mcpRegistrations.length, 2);
    assert.equal(
      (fake.mcpRegistrations[1].config as { exposure: string }).exposure,
      "direct",
    );

    ctx.isProjectTrusted = () => false;
    await fake.handlers.get("session_start")!({}, ctx);
    assert.deepEqual(fake.mcpUnregistrations, ["auto-memory", "auto-memory"]);

    const blockedBefore = calls().length;
    const blocked = await fake.handlers.get("before_agent_start")!(
      { prompt: "untrusted project" },
      ctx,
    );
    assert.equal(blocked, undefined);
    assert.equal(calls().length, blockedBefore);
  } finally {
    if (previous.bin === undefined) delete process.env.AUTO_MEMORY_BIN;
    else process.env.AUTO_MEMORY_BIN = previous.bin;
    if (previous.log === undefined) delete process.env.FAKE_AM_LOG;
    else process.env.FAKE_AM_LOG = previous.log;
    if (previous.trust === undefined) delete process.env.AUTO_MEMORY_PI_TRUST_WORKSPACE;
    else process.env.AUTO_MEMORY_PI_TRUST_WORKSPACE = previous.trust;
  }
});
