import { existsSync } from "node:fs";
import { dirname, join, resolve } from "node:path";

export const MCP_EXPOSURES = ["direct", "deferred", "codemode"] as const;
export type McpExposure = (typeof MCP_EXPOSURES)[number];

export interface AutoMemoryPiConfig {
  project?: string;
  projectId?: string;
  captureFolder: string;
  recallTimeframe: string;
  captureEvents: boolean;
  autoRecall: boolean;
  autoCapture: boolean;
  captureMinChars: number;
  useHookFlow: boolean;
  mcpEnabled: boolean;
  mcpExposure: McpExposure;
  debug: boolean;
}

const DEFAULT_CONFIG: AutoMemoryPiConfig = {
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
};

// Keys the engine and the Pi skills understand. Validation only applies to
// the fields this extension reads; the rest keep their values in the file for
// hook/skill workflows.
const ALLOWED_KEYS: Record<string, true> = {
  project: true,
  projectId: true,
  project_id: true,
  captureFolder: true,
  recallTimeframe: true,
  captureEvents: true,
  autoRecall: true,
  autoCapture: true,
  captureMinChars: true,
  useHookFlow: true,
  mcpEnabled: true,
  mcpExposure: true,
  debug: true,
  focus: true,
  placementConventions: true,
  rememberFolder: true,
  sessionProfile: true,
  repository: true,
  recallPrompt: true,
  checkpointOnCompact: true,
  secondaryProjects: true,
  teamProjects: true,
};

export function resolveConfigPath(cwd: string): string {
  let current = resolve(cwd);
  while (true) {
    const configPath = join(current, ".pi", "auto-memory.json");
    if (existsSync(configPath)) return configPath;
    const parent = dirname(current);
    if (parent === current) return resolve(cwd, ".pi", "auto-memory.json");
    current = parent;
  }
}

function optionalString(data: Record<string, unknown>, key: string, alias?: string): string | undefined {
  const value = key in data ? data[key] : alias && alias in data ? data[alias] : undefined;
  if (value === undefined) return undefined;
  if (typeof value === "string" && value.trim().length > 0) return value.trim();
  throw new Error(`auto-memory Pi config ${key} must be a non-empty string`);
}

function requiredString(
  data: Record<string, unknown>,
  key: string,
  fallback: string,
): string {
  const value = optionalString(data, key);
  return value ?? fallback;
}

function booleanValue(
  data: Record<string, unknown>,
  key: string,
  fallback: boolean,
): boolean {
  const value = data[key];
  if (value === undefined) return fallback;
  if (typeof value === "boolean") return value;
  throw new Error(`auto-memory Pi config ${key} must be a boolean`);
}

function numberValue(
  data: Record<string, unknown>,
  key: string,
  fallback: number,
): number {
  const value = data[key];
  if (value === undefined) return fallback;
  if (typeof value === "number" && Number.isFinite(value) && value >= 0) return value;
  throw new Error(`auto-memory Pi config ${key} must be a non-negative number`);
}

function exposureValue(
  data: Record<string, unknown>,
  key: string,
  fallback: McpExposure,
): McpExposure {
  const value = data[key];
  if (value === undefined) return fallback;
  if (typeof value === "string" && (MCP_EXPOSURES as readonly string[]).includes(value)) {
    return value as McpExposure;
  }
  throw new Error(
    `auto-memory Pi config ${key} must be one of: ${MCP_EXPOSURES.join(", ")}`,
  );
}

export function parseConfig(raw: unknown = {}): AutoMemoryPiConfig {
  if (raw === null || typeof raw !== "object" || Array.isArray(raw)) {
    throw new Error("auto-memory Pi config must be a JSON object");
  }
  const data = raw as Record<string, unknown>;
  if (data.transport === "mcp") {
    throw new Error(
      "Pi native MCP replaces the retired adapter transport: remove transport from "
        + ".pi/auto-memory.json and configure mcpEnabled/mcpExposure, or run "
        + "`pi mcp add auto-memory ...`",
    );
  }
  const unknown = Object.keys(data).filter((key) => !Object.hasOwn(ALLOWED_KEYS, key));
  if (unknown.length > 0) {
    throw new Error(`auto-memory Pi config has unknown keys: ${unknown.join(", ")}`);
  }

  return {
    project: optionalString(data, "project"),
    projectId: optionalString(data, "projectId", "project_id"),
    captureFolder: requiredString(data, "captureFolder", DEFAULT_CONFIG.captureFolder),
    recallTimeframe: requiredString(data, "recallTimeframe", DEFAULT_CONFIG.recallTimeframe),
    captureEvents: booleanValue(data, "captureEvents", DEFAULT_CONFIG.captureEvents),
    autoRecall: booleanValue(data, "autoRecall", DEFAULT_CONFIG.autoRecall),
    autoCapture: booleanValue(data, "autoCapture", DEFAULT_CONFIG.autoCapture),
    captureMinChars: numberValue(data, "captureMinChars", DEFAULT_CONFIG.captureMinChars),
    useHookFlow: booleanValue(data, "useHookFlow", DEFAULT_CONFIG.useHookFlow),
    mcpEnabled: booleanValue(data, "mcpEnabled", DEFAULT_CONFIG.mcpEnabled),
    mcpExposure: exposureValue(data, "mcpExposure", DEFAULT_CONFIG.mcpExposure),
    debug: booleanValue(data, "debug", DEFAULT_CONFIG.debug),
  };
}

export function projectRef(cfg: Pick<AutoMemoryPiConfig, "project" | "projectId">): string | undefined {
  return cfg.projectId ?? cfg.project;
}
