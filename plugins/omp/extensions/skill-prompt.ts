/**
 * omp expands a `/skill:<name>` command into an envelope before extensions see
 * it: a `<skill name="…" location="…">` block holding the whole SKILL.md,
 * followed by the user's arguments. Recall and capture act on the request, not
 * the skill body.
 */
export const MAX_REQUEST_CHARS = 4_000;

const SKILL_ENVELOPE = /^\s*<skill\b([^>]*)>([\s\S]*)<\/skill>\s*([\s\S]*)$/u;
const SKILL_NAME = /\bname\s*=\s*"([^"]*)"/u;

function clip(value: string, limit: number): string {
  if (value.length <= limit) return value;
  const ellipsis = "…";
  return `${value.slice(0, Math.max(0, limit - ellipsis.length)).trimEnd()}${ellipsis}`;
}

/** The text to store for one user turn, replacing a skill envelope with its request. */
export function captureUserText(prompt: string | undefined): string {
  const raw = typeof prompt === "string" ? prompt.trim() : "";
  if (!raw) return raw;

  const envelope = SKILL_ENVELOPE.exec(raw);
  if (!envelope) return raw;

  const name = SKILL_NAME.exec(envelope[1])?.[1].trim();
  const args = envelope[3].trim();
  return [name ? `/${name}` : "", args].filter(Boolean).join(" ") || raw;
}

/** The bounded user request used as the recall query. */
export function deriveUserRequest(
  prompt: string | undefined,
  limit: number = MAX_REQUEST_CHARS,
): string {
  const raw = typeof prompt === "string" ? prompt.trim() : "";
  if (!raw) return "omp session";
  return clip(captureUserText(raw), limit);
}
