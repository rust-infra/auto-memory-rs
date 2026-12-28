import { spawn } from "node:child_process";

export interface AutoMemoryCommandResult {
  stdout: string;
  stderr: string;
  code: number | null;
}

export class AutoMemoryCommandError extends Error {
  readonly result: AutoMemoryCommandResult;

  constructor(message: string, result: AutoMemoryCommandResult) {
    super(message);
    this.name = "AutoMemoryCommandError";
    this.result = result;
  }
}

export function binaryPath(): string {
  const configured = process.env.AUTO_MEMORY_BIN?.trim();
  return configured || "auto-memory";
}

export function projectArgs(
  cfg: { project?: string; projectId?: string },
): string[] {
  const project = cfg.projectId ?? cfg.project;
  return project ? ["--project", project] : [];
}

export async function runAutoMemory(
  args: string[],
  options: { stdin?: string; signal?: AbortSignal; timeoutMs?: number } = {},
): Promise<AutoMemoryCommandResult> {
  const controller = new AbortController();
  const signals = [controller.signal, options.signal].filter(Boolean) as AbortSignal[];
  const signal = signals.length === 1 ? signals[0] : AbortSignal.any(signals);
  const timeout = setTimeout(() => controller.abort(), options.timeoutMs ?? 30_000);
  timeout.unref?.();

  const { promise, resolve, reject } = Promise.withResolvers<AutoMemoryCommandResult>();
  const child = spawn(binaryPath(), args, {
    stdio: ["pipe", "pipe", "pipe"],
    signal,
  });
  const stdout: Buffer[] = [];
  const stderr: Buffer[] = [];
  let settled = false;

  function finish(result: AutoMemoryCommandResult): void {
    if (settled) return;
    settled = true;
    clearTimeout(timeout);
    resolve(result);
  }

  function fail(error: Error): void {
    if (settled) return;
    settled = true;
    clearTimeout(timeout);
    reject(error);
  }

  child.stdout.on("data", (chunk: Buffer) => stdout.push(chunk));
  child.stderr.on("data", (chunk: Buffer) => stderr.push(chunk));
  child.stdin.on("error", (error: Error) => {
    stderr.push(Buffer.from(error.message));
  });
  child.on("error", fail);
  child.on("close", (code) => {
    finish({
      stdout: Buffer.concat(stdout).toString("utf8"),
      stderr: Buffer.concat(stderr).toString("utf8"),
      code,
    });
  });

  child.stdin.end(options.stdin ?? "");
  return await promise;
}

export async function runAutoMemoryJson<T>(
  args: string[],
  options: { stdin?: string; signal?: AbortSignal; timeoutMs?: number } = {},
): Promise<T> {
  const result = await runAutoMemory(args, options);
  if (result.code !== 0) {
    throw new AutoMemoryCommandError(
      result.stderr.trim() || result.stdout.trim() || "auto-memory command failed",
      result,
    );
  }
  try {
    return JSON.parse(result.stdout) as T;
  } catch (error) {
    throw new AutoMemoryCommandError(
      `auto-memory command returned invalid JSON: ${
        error instanceof Error ? error.message : String(error)
      }`,
      result,
    );
  }
}
