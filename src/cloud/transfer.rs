//! Transport-agnostic vocabulary for directional transfers (`push` / `pull`).
//!
//! `auto-memory cloud push` / `auto-memory cloud pull` present one contract to
//! the user — additive transfers that never delete on the destination, with files
//! that differ on both sides surfaced rather than silently resolved. Mirrors
//! the reference `basic_memory.cli.commands.cloud.transfer` module.

/// Direction of a directional transfer: push = local → cloud, pull = cloud → local.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TransferDirection {
    /// Local → cloud.
    Push,
    /// Cloud → local.
    Pull,
}

impl TransferDirection {
    /// Lowercase name used in output and on the CLI.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Push => "push",
            Self::Pull => "pull",
        }
    }

    /// `Push`/`Pull` capitalized for abort messages.
    pub fn capitalized(self) -> &'static str {
        match self {
            Self::Push => "Push",
            Self::Pull => "Pull",
        }
    }
}

/// How a directional transfer treats files that differ on both sides.
///
/// `fail` is the safe default: the caller aborts before any transfer runs.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum ConflictStrategy {
    /// Abort and list conflicts.
    #[default]
    Fail,
    /// Keep the local version on conflict.
    KeepLocal,
    /// Keep the cloud version on conflict.
    KeepCloud,
    /// Keep both versions, writing the incoming one as `<name>.conflict-<suffix>`.
    KeepBoth,
}

impl ConflictStrategy {
    /// Parse from the CLI spelling (`keep-local`, `keep_cloud`, …).
    pub fn parse(value: &str) -> Option<Self> {
        match value.to_ascii_lowercase().replace('_', "-").as_str() {
            "fail" => Some(Self::Fail),
            "keep-local" => Some(Self::KeepLocal),
            "keep-cloud" => Some(Self::KeepCloud),
            "keep-both" => Some(Self::KeepBoth),
            _ => None,
        }
    }

    /// The CLI spelling.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Fail => "fail",
            Self::KeepLocal => "keep-local",
            Self::KeepCloud => "keep-cloud",
            Self::KeepBoth => "keep-both",
        }
    }
}

/// Classification of how local and cloud differ for a directional transfer.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct TransferPlan {
    /// Only on source → safe to bring over.
    pub new: Vec<String>,
    /// Present on both sides with differing content.
    pub conflicts: Vec<String>,
    /// Only on destination → left untouched.
    pub dest_only: Vec<String>,
    /// Files that could not be compared at all.
    pub errors: Vec<String>,
}

/// Insert a `.conflict-<suffix>` marker before the extension of a relative path.
pub fn conflict_copy_name(rel_path: &str, suffix: &str) -> String {
    let (parent, file_name) = match rel_path.rsplit_once('/') {
        Some((parent, file_name)) => (Some(parent), file_name),
        None => (None, rel_path),
    };
    let (stem, extension) = match file_name.rsplit_once('.') {
        Some((stem, extension)) if !stem.is_empty() => (stem, format!(".{extension}")),
        _ => (file_name, String::new()),
    };
    let shaped = format!("{stem}.conflict-{suffix}{extension}");
    match parent {
        Some(parent) => format!("{parent}/{shaped}"),
        None => shaped,
    }
}

/// Whether the strategy lets the source side overwrite the destination.
pub fn strategy_overwrites_dest(direction: TransferDirection, strategy: ConflictStrategy) -> bool {
    match strategy {
        ConflictStrategy::KeepCloud => matches!(direction, TransferDirection::Pull),
        ConflictStrategy::KeepLocal => matches!(direction, TransferDirection::Push),
        ConflictStrategy::Fail | ConflictStrategy::KeepBoth => false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn conflict_copy_inserts_marker_before_the_extension() {
        assert_eq!(
            conflict_copy_name("notes/a.md", "20260101-000000"),
            "notes/a.conflict-20260101-000000.md"
        );
        assert_eq!(conflict_copy_name("README", "x"), "README.conflict-x");
        assert_eq!(
            conflict_copy_name("a/b.tar.gz", "x"),
            "a/b.tar.conflict-x.gz"
        );
    }

    #[test]
    fn keep_cloud_wins_on_pull_and_keep_local_wins_on_push() {
        assert!(strategy_overwrites_dest(
            TransferDirection::Pull,
            ConflictStrategy::KeepCloud
        ));
        assert!(!strategy_overwrites_dest(
            TransferDirection::Push,
            ConflictStrategy::KeepCloud
        ));
        assert!(strategy_overwrites_dest(
            TransferDirection::Push,
            ConflictStrategy::KeepLocal
        ));
        assert!(!strategy_overwrites_dest(
            TransferDirection::Pull,
            ConflictStrategy::KeepLocal
        ));
        assert!(!strategy_overwrites_dest(
            TransferDirection::Push,
            ConflictStrategy::Fail
        ));
        assert!(!strategy_overwrites_dest(
            TransferDirection::Pull,
            ConflictStrategy::KeepBoth
        ));
    }
}
