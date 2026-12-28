//! Harness lifecycle hooks (`auto-memory hook ...`).
//!
//! Agents (Codex, Claude Code, Pi, Tact, the DeepSeek Harness, Antigravity, and
//! omp) call a hook command at session boundaries: `SessionStart` on
//! startup/resume/after-compaction, `PreCompact` before the transcript is
//! summarized. The hook is *advisory*: it reads the index and prints context, and
//! **every failure path is fail-open** — a hook must never disrupt a session, so
//! a missing index, malformed stdin, or unknown project degrades to "no brief"
//! rather than a non-zero exit.
//!
//! This is a scoped port of the reference hook front door
//! (`basic_memory.cli.commands.hook` + `basic_memory.hooks.adapters`). The first
//! slice implements the two verbs Codex needs — `session-start` (brief, plus the
//! post-compaction checkpoint prompt) and `pre-compact` — for the Codex harness.
//! Tact was added on top of the reference (its hook contract is Codex-shaped, so
//! it reuses the same engine and differs only in identity, config path, and
//! phrasing). The lifecycle WAL, the `stop`/`flush`/`status` verbs, transcript
//! extraction, and auto-capture checkpoint notes are ported here as well; the
//! plugin packages themselves remain separate from the binary. See
//! `docs/hooks.md`.
//!
//! Contract (identical for Claude Code, Codex, Pi, Tact, DeepSeek, and omp plugins):
//!
//! ```text
//! stdin : one JSON object  (hook_event_name, session_id, cwd, transcript_path, …)
//! stdout: the brief (plain text, or {"hookSpecificOutput": {…}}); nothing else
//! exit  : always 0
//! ```
//!
//! Antigravity is the exception on stdout: it parses the hook payload as strict
//! protojson and reads the brief from `injectSteps[].systemMessage`, which
//! [`profiles::SessionStartOutput`] renders.

pub mod archive;
pub mod brief;
pub mod capture;
pub mod checkpoint;
pub mod checkpoint_note;
pub mod envelope;
pub mod event;
pub mod inbox;
pub mod install;
pub mod profiles;
pub mod settings;

pub use event::{HookEvent, NormalizedHookEvent};
pub use profiles::{Harness, HarnessProfile};
pub use settings::{Settings, load_harness_settings, mapping_dir};

pub use brief::build_session_brief;
pub use checkpoint::checkpoint_prompt;
pub use event::normalize;
