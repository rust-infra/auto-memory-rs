//! Reference `format_on_save`: run the configured formatter over one saved file.

use std::collections::BTreeMap;
use std::path::Path;

use crate::config::Config;
use crate::error::{Error, Result};

/// Run the configured formatter for `path` when `format_on_save` is enabled.
///
/// A no-op when the setting is off or no formatter matches the extension. The command
/// is the reference contract: `{file}` is replaced with a shell-quoted path, and a
/// command without it gets the path appended.
pub fn format_on_save(config: &Config, path: &Path) -> Result<()> {
    format_file(
        path,
        config.format_on_save,
        config.formatter_command.as_deref(),
        &config.formatters,
    )
}

/// [`format_on_save`] over the pieces an indexer carries, so note writes can format
/// before they reindex.
pub fn format_file(
    path: &Path,
    enabled: bool,
    default: Option<&str>,
    formatters: &BTreeMap<String, String>,
) -> Result<()> {
    if !enabled {
        return Ok(());
    }
    let extension = path
        .extension()
        .and_then(|extension| extension.to_str())
        .map(str::to_ascii_lowercase);
    let formatter = extension
        .as_deref()
        .and_then(|extension| formatters.get(extension))
        .map(String::as_str)
        .or(default);
    let Some(formatter) = formatter else {
        return Ok(());
    };
    let quoted = format!("'{}'", path.to_string_lossy().replace('\'', "'\\''"));
    let command = if formatter.contains("{file}") {
        formatter.replace("{file}", &quoted)
    } else {
        format!("{formatter} {quoted}")
    };
    let output = std::process::Command::new("sh")
        .arg("-c")
        .arg(&command)
        .output()?;
    if !output.status.success() {
        return Err(Error::InvalidArgument {
            message: format!(
                "formatter failed for {}: {}",
                path.display(),
                String::from_utf8_lossy(&output.stderr).trim()
            ),
        });
    }
    Ok(())
}
