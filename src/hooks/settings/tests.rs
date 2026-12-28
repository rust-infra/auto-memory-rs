//! Tests for harness settings resolution.

use super::*;

fn write(path: &Path, contents: &str) {
    std::fs::create_dir_all(path.parent().expect("parent")).expect("mkdir");
    std::fs::write(path, contents).expect("write");
}

#[test]
fn codex_defaults_enable_capture_and_checkpointing() {
    let home = tempfile::tempdir().expect("home");
    let project = tempfile::tempdir().expect("project");
    let (settings, found) = load_codex_settings(project.path(), Some(home.path()));
    assert!(!found);
    assert!(settings.checkpoint_on_compact);
    assert!(settings.capture_events);
    assert_eq!(settings.capture_folder, "codex");
    assert_eq!(settings.recall_timeframe, "7d");
    assert_eq!(settings.primary_project, None);
}

#[test]
fn codex_project_file_overrides_user_file() {
    let home = tempfile::tempdir().expect("home");
    let project = tempfile::tempdir().expect("project");
    write(
        &home.path().join(".codex/auto-memory.json"),
        r#"{"autoMemory": {"primaryProject": "user", "checkpointOnCompact": false}}"#,
    );
    write(
        &project.path().join(".codex/auto-memory.json"),
        r#"{"autoMemory": {"primaryProject": "project"}}"#,
    );
    let (settings, found) = load_codex_settings(project.path(), Some(home.path()));
    assert!(found);
    assert_eq!(settings.primary_project.as_deref(), Some("project"));
    // The project file did not mention it, so the user value survives.
    assert!(!settings.checkpoint_on_compact);
}

#[test]
fn codex_malformed_source_fails_closed() {
    let home = tempfile::tempdir().expect("home");
    let project = tempfile::tempdir().expect("project");
    write(
        &project.path().join(".codex/auto-memory.json"),
        "{ not json",
    );
    let (settings, found) = load_codex_settings(project.path(), Some(home.path()));
    assert!(found);
    assert!(!settings.capture_events);
    assert!(!settings.checkpoint_on_compact);
}

#[test]
fn tact_defaults_enable_capture_and_checkpointing() {
    let home = tempfile::tempdir().expect("home");
    let project = tempfile::tempdir().expect("project");
    let (settings, found) = load_tact_settings(project.path(), Some(home.path()));
    assert!(!found);
    assert!(settings.checkpoint_on_compact);
    assert!(settings.capture_events);
    assert_eq!(settings.capture_folder, "tact");
    assert_eq!(settings.recall_timeframe, "7d");
    assert_eq!(settings.primary_project, None);
}

#[test]
fn tact_project_file_overrides_user_file() {
    let home = tempfile::tempdir().expect("home");
    let project = tempfile::tempdir().expect("project");
    write(
        &home.path().join(".tact/auto-memory.json"),
        r#"{"primaryProject": "user", "checkpointOnCompact": false}"#,
    );
    write(
        &project.path().join(".tact/auto-memory.json"),
        r#"{"autoMemory": {"primaryProject": "project", "captureFolder": "notes"}}"#,
    );
    let (settings, found) = load_tact_settings(project.path(), Some(home.path()));
    assert!(found);
    assert_eq!(settings.primary_project.as_deref(), Some("project"));
    assert_eq!(settings.capture_folder, "notes");
    // The project file did not mention it, so the user value survives.
    assert!(!settings.checkpoint_on_compact);
}

/// Tact's file is `auto-memory.json`; a differently named mapping file in
/// `.tact/` must not be picked up, or a foreign mapping could silently steer
/// an auto-memory session.
#[test]
fn tact_ignores_a_foreign_mapping_file() {
    let home = tempfile::tempdir().expect("home");
    let project = tempfile::tempdir().expect("project");
    write(
        &project.path().join(".tact/foreign-memory.json"),
        r#"{"autoMemory": {"primaryProject": "foreign-project"}}"#,
    );
    let (settings, found) = load_tact_settings(project.path(), Some(home.path()));
    assert!(!found);
    assert_eq!(settings.primary_project, None);
}

/// The block key is per-harness too: an unrelated block inside auto-memory's
/// own file is an unknown setting, not a fallback spelling.
#[test]
fn tact_does_not_read_a_foreign_block_key() {
    let home = tempfile::tempdir().expect("home");
    let project = tempfile::tempdir().expect("project");
    write(
        &project.path().join(".tact/auto-memory.json"),
        r#"{"foreignMemory": {"primaryProject": "wrong-key"}}"#,
    );
    let (settings, found) = load_tact_settings(project.path(), Some(home.path()));
    assert!(found);
    assert_eq!(settings.primary_project, None);
}

#[test]
fn tact_malformed_source_fails_closed() {
    let home = tempfile::tempdir().expect("home");
    let project = tempfile::tempdir().expect("project");
    write(&project.path().join(".tact/auto-memory.json"), "{ not json");
    let (settings, found) = load_tact_settings(project.path(), Some(home.path()));
    assert!(found);
    assert!(!settings.capture_events);
    assert!(!settings.checkpoint_on_compact);
}

/// `.tact/` also holds `tact.db` and `hooks.json`; a mapping file is what
/// makes a directory the project root, so a bare `.tact/tact.db` must not.
#[test]
fn tact_ignores_a_tact_directory_without_a_mapping_file() {
    let home = tempfile::tempdir().expect("home");
    let project = tempfile::tempdir().expect("project");
    std::fs::create_dir_all(project.path().join(".tact")).expect("mkdir");
    std::fs::write(project.path().join(".tact/tact.db"), b"not a mapping").expect("write");
    let (settings, found) = load_tact_settings(project.path(), Some(home.path()));
    assert!(!found);
    assert_eq!(settings.primary_project, None);
}

#[test]
fn claude_reads_auto_memory_block_and_ignores_missing_it() {
    let home = tempfile::tempdir().expect("home");
    let project = tempfile::tempdir().expect("project");
    write(
        &project.path().join(".claude/settings.json"),
        r#"{"autoMemory": {"primaryProject": "demo", "recallTimeframe": "3d"}}"#,
    );
    let user_dir = home.path().join(".claude");
    let (settings, found) = load_claude_settings(project.path(), Some(home.path()), &user_dir);
    assert!(found);
    assert_eq!(settings.primary_project.as_deref(), Some("demo"));
    assert_eq!(settings.capture_folder, "sessions");
    assert_eq!(settings.recall_timeframe, "3d");

    // A settings file without an autoMemory block is "absent", not malformed.
    let other = tempfile::tempdir().expect("other");
    write(
        &other.path().join(".claude/settings.json"),
        r#"{"permissions": {}}"#,
    );
    let (settings, found) = load_claude_settings(other.path(), Some(home.path()), &user_dir);
    assert!(!found);
    assert_eq!(settings.primary_project, None);
}

#[test]
fn deepseek_defaults_enable_capture_and_checkpointing() {
    let home = tempfile::tempdir().expect("home");
    let project = tempfile::tempdir().expect("project");
    let (settings, found) = load_deepseek_settings_at(project.path(), Some(home.path()), false);
    assert!(!found);
    assert!(settings.checkpoint_on_compact);
    assert!(settings.capture_events);
    assert_eq!(settings.capture_folder, "deepseek");
    assert_eq!(settings.recall_timeframe, "7d");
    assert_eq!(settings.primary_project, None);
}

#[test]
fn deepseek_project_file_overrides_user_file() {
    let home = tempfile::tempdir().expect("home");
    let project = tempfile::tempdir().expect("project");
    write(
        &home.path().join(".dsh/auto-memory.json"),
        r#"{"primaryProject": "user", "checkpointOnCompact": false}"#,
    );
    write(
        &project.path().join(".dsh/auto-memory.json"),
        r#"{"autoMemory": {"primaryProject": "project", "captureFolder": "handoffs"}}"#,
    );
    let (settings, found) = load_deepseek_settings_at(project.path(), Some(home.path()), false);
    assert!(found);
    assert_eq!(settings.primary_project.as_deref(), Some("project"));
    assert_eq!(settings.capture_folder, "handoffs");
    // The project file did not mention it, so the user value survives.
    assert!(!settings.checkpoint_on_compact);
}

#[test]
fn deepseek_malformed_source_fails_closed() {
    let home = tempfile::tempdir().expect("home");
    let project = tempfile::tempdir().expect("project");
    write(&project.path().join(".dsh/auto-memory.json"), "{ not json");
    let (settings, found) = load_deepseek_settings_at(project.path(), Some(home.path()), false);
    assert!(found);
    assert!(!settings.capture_events);
    assert!(!settings.checkpoint_on_compact);
}

/// The isolation contract, from the DeepSeek side: a repo that carries a
/// Codex or Tact mapping but no `.dsh/auto-memory.json` is **unconfigured**
/// for this harness. Installing the DeepSeek package must not make a session
/// inherit a neighbouring host's project, capture folder, or phrasing.
#[test]
fn deepseek_ignores_the_codex_and_tact_mapping_files() {
    let home = tempfile::tempdir().expect("home");
    let project = tempfile::tempdir().expect("project");
    write(
        &project.path().join(".codex/auto-memory.json"),
        r#"{"autoMemory": {"primaryProject": "codex-project"}}"#,
    );
    write(
        &project.path().join(".tact/auto-memory.json"),
        r#"{"autoMemory": {"primaryProject": "tact-project"}}"#,
    );
    let (settings, found) = load_deepseek_settings_at(project.path(), Some(home.path()), false);
    assert!(
        !found,
        "a foreign mapping file must not count as configured"
    );
    assert_eq!(settings.primary_project, None);
    assert_eq!(settings.capture_folder, "deepseek");
}

/// The same contract from the other side: a `.dsh/auto-memory.json` is
/// invisible to the Codex and Tact loaders, so adding the DeepSeek package
/// cannot change what those hosts recall.
#[test]
fn codex_and_tact_ignore_the_deepseek_mapping_file() {
    let home = tempfile::tempdir().expect("home");
    let project = tempfile::tempdir().expect("project");
    write(
        &project.path().join(".dsh/auto-memory.json"),
        r#"{"autoMemory": {"primaryProject": "deepseek-project"}}"#,
    );
    for (label, (settings, found)) in [
        (
            "codex",
            load_codex_settings(project.path(), Some(home.path())),
        ),
        (
            "tact",
            load_tact_settings(project.path(), Some(home.path())),
        ),
    ] {
        assert!(!found, "{label} treated .dsh/ as configured");
        assert_eq!(settings.primary_project, None, "{label} read .dsh/");
    }
}

/// `$DSH_HOME` replaces the user-level root, matching where the harness
/// itself looks. `HOME` is the fallback when it is unset or empty.
///
/// The two roots are not the same shape: `$DSH_HOME` already **is** the
/// `.dsh` directory (`~/.dsh`), while `HOME` contains it. Regression: the
/// first cut appended `.dsh` to both, so a real `$DSH_HOME` was looked up as
/// `~/.dsh/.dsh/auto-memory.json` and silently found nothing.
#[test]
fn deepseek_user_root_prefers_dsh_home() {
    let home = tempfile::tempdir().expect("home");
    let dsh_home = tempfile::tempdir().expect("dsh home");
    let project = tempfile::tempdir().expect("project");
    write(
        &home.path().join(".dsh/auto-memory.json"),
        r#"{"autoMemory": {"primaryProject": "from-home"}}"#,
    );
    write(
        &dsh_home.path().join("auto-memory.json"),
        r#"{"autoMemory": {"primaryProject": "from-dsh-home"}}"#,
    );
    // `$DSH_HOME` set: it is the `.dsh` directory itself.
    let (settings, _) = load_deepseek_settings_at(project.path(), Some(dsh_home.path()), true);
    assert_eq!(
        settings.primary_project.as_deref(),
        Some("from-dsh-home"),
        "the DSH home wins over HOME, without a second `.dsh` segment"
    );
    // `$DSH_HOME` unset: fall back to HOME, which does contain `.dsh`.
    let (settings, _) = load_deepseek_settings_at(project.path(), Some(home.path()), false);
    assert_eq!(settings.primary_project.as_deref(), Some("from-home"));
}

/// The project-level file is `.dsh/auto-memory.json` under the checkout, for
/// both root shapes — only the user level differs.
#[test]
fn deepseek_project_file_is_found_under_either_root_shape() {
    for dsh_home_set in [false, true] {
        let home = tempfile::tempdir().expect("home");
        let project = tempfile::tempdir().expect("project");
        write(
            &project.path().join(".dsh/auto-memory.json"),
            r#"{"autoMemory": {"primaryProject": "from-project"}}"#,
        );
        let (settings, found) =
            load_deepseek_settings_at(project.path(), Some(home.path()), dsh_home_set);
        assert!(found, "dsh_home_set={dsh_home_set}");
        assert_eq!(
            settings.primary_project.as_deref(),
            Some("from-project"),
            "dsh_home_set={dsh_home_set}"
        );
    }
}

/// A `.dsh/` directory without a mapping file is not a project root. The
/// harness writes sessions, logs, and storages under `~/.dsh`, so a project
/// `.dsh/` holding anything else must not re-anchor the search.
#[test]
fn deepseek_ignores_a_dsh_directory_without_a_mapping_file() {
    let home = tempfile::tempdir().expect("home");
    let project = tempfile::tempdir().expect("project");
    std::fs::create_dir_all(project.path().join(".dsh")).expect("mkdir");
    std::fs::write(project.path().join(".dsh/sessions.json"), b"{}").expect("write");
    let (settings, found) = load_deepseek_settings_at(project.path(), Some(home.path()), false);
    assert!(!found);
    assert_eq!(settings.primary_project, None);
}

#[test]
fn antigravity_defaults_read_the_expected_profile() {
    let home = tempfile::tempdir().expect("home");
    let project = tempfile::tempdir().expect("project");
    let (settings, found) = load_antigravity_settings(project.path(), Some(home.path()));
    assert!(!found);
    assert!(settings.checkpoint_on_compact);
    assert!(settings.capture_events);
    assert_eq!(settings.capture_folder, "antigravity");
    assert_eq!(settings.recall_timeframe, "7d");
    assert_eq!(settings.primary_project, None);
}

/// The two roots are deliberately different directories: Antigravity's user
/// customizations live under `~/.gemini/config/`, while a workspace's live
/// under `.agents/`.
#[test]
fn antigravity_project_file_overrides_the_user_file_under_the_gemini_root() {
    let home = tempfile::tempdir().expect("home");
    let project = tempfile::tempdir().expect("project");
    write(
        &home.path().join(".gemini/config/auto-memory.json"),
        r#"{"autoMemory": {"primaryProject": "user", "checkpointOnCompact": false}}"#,
    );
    write(
        &project.path().join(".agents/auto-memory.json"),
        r#"{"autoMemory": {"primaryProject": "project", "captureFolder": "handoffs"}}"#,
    );
    let (settings, found) = load_antigravity_settings(project.path(), Some(home.path()));
    assert!(found);
    assert_eq!(settings.primary_project.as_deref(), Some("project"));
    assert_eq!(settings.capture_folder, "handoffs");
    // The project file did not mention it, so the user value survives.
    assert!(!settings.checkpoint_on_compact);
}

#[test]
fn antigravity_malformed_source_fails_closed() {
    let home = tempfile::tempdir().expect("home");
    let project = tempfile::tempdir().expect("project");
    write(
        &project.path().join(".agents/auto-memory.json"),
        "{ not json",
    );
    let (settings, found) = load_antigravity_settings(project.path(), Some(home.path()));
    assert!(found);
    assert!(!settings.capture_events);
    assert!(!settings.checkpoint_on_compact);
}

/// `.agents/` is a shared customization root (this repo keeps a Tact
/// marketplace under it), so only auto-memory's own mapping file may count
/// as configuration.
#[test]
fn antigravity_ignores_an_agents_directory_without_a_mapping_file() {
    let home = tempfile::tempdir().expect("home");
    let project = tempfile::tempdir().expect("project");
    write(
        &project.path().join(".agents/plugins/marketplace.json"),
        r#"{"name": "auto-memory", "plugins": []}"#,
    );
    let (settings, found) = load_antigravity_settings(project.path(), Some(home.path()));
    assert!(!found);
    assert_eq!(settings.primary_project, None);
}

/// The isolation contract in both directions: a neighbouring host's mapping
/// must not configure an Antigravity session, and `.agents/auto-memory.json`
/// must not leak into Codex, Tact, or DeepSeek.
#[test]
fn antigravity_and_the_other_harnesses_keep_their_mappings_apart() {
    let home = tempfile::tempdir().expect("home");
    let project = tempfile::tempdir().expect("project");
    for path in [
        ".codex/auto-memory.json",
        ".tact/auto-memory.json",
        ".dsh/auto-memory.json",
    ] {
        write(
            &project.path().join(path),
            r#"{"autoMemory": {"primaryProject": "foreign"}}"#,
        );
    }
    let (settings, found) = load_antigravity_settings(project.path(), Some(home.path()));
    assert!(
        !found,
        "a foreign mapping file must not configure Antigravity"
    );
    assert_eq!(settings.primary_project, None);

    let isolated = tempfile::tempdir().expect("isolated");
    write(
        &isolated.path().join(".agents/auto-memory.json"),
        r#"{"autoMemory": {"primaryProject": "antigravity-only"}}"#,
    );
    for (label, (settings, found)) in [
        (
            "codex",
            load_codex_settings(isolated.path(), Some(home.path())),
        ),
        (
            "tact",
            load_tact_settings(isolated.path(), Some(home.path())),
        ),
        (
            "deepseek",
            load_deepseek_settings_at(isolated.path(), Some(home.path()), false),
        ),
    ] {
        assert!(!found, "{label} treated .agents/ as configured");
        assert_eq!(settings.primary_project, None, "{label} read .agents/");
    }
}

#[test]
fn pi_defaults_disable_event_capture_until_the_mapping_opts_in() {
    let project = tempfile::tempdir().expect("project");
    let (settings, found) = load_pi_settings(project.path());
    assert!(!found);
    assert_eq!(settings.primary_project, None);
    assert_eq!(settings.capture_folder, "pi/sessions");
    assert_eq!(settings.recall_timeframe, "7d");
    assert!(!settings.capture_events);

    write(
        &project.path().join(".pi/auto-memory.json"),
        r#"{"project":"project-name","projectId":"project-id","captureFolder":"handoffs","recallTimeframe":"3d","captureEvents":true}"#,
    );
    let (settings, found) = load_pi_settings(project.path());
    assert!(found);
    assert_eq!(settings.primary_project.as_deref(), Some("project-id"));
    assert_eq!(settings.capture_folder, "handoffs");
    assert_eq!(settings.recall_timeframe, "3d");
    assert!(settings.capture_events);
}

#[test]
fn pi_ignores_other_hosts_mapping_files() {
    let project = tempfile::tempdir().expect("project");
    write(
        &project.path().join(".codex/auto-memory.json"),
        r#"{"autoMemory": {"primaryProject": "codex-only"}}"#,
    );
    write(
        &project.path().join(".pi/basic-memory.json"),
        r#"{"project": "reference-only"}"#,
    );
    let (settings, found) = load_pi_settings(project.path());
    assert!(!found, "only .pi/auto-memory.json configures Pi");
    assert_eq!(settings.primary_project, None);
}

#[test]
fn omp_defaults_disable_event_capture_until_the_mapping_opts_in() {
    let project = tempfile::tempdir().expect("project");
    let (settings, found) = load_omp_settings(project.path());
    assert!(!found);
    assert_eq!(settings.primary_project, None);
    assert_eq!(settings.capture_folder, "omp/sessions");
    assert_eq!(settings.recall_timeframe, "7d");
    assert!(!settings.capture_events);

    write(
        &project.path().join(".omp/auto-memory.json"),
        r#"{"project":"project-name","projectId":"project-id","captureFolder":"handoffs","recallTimeframe":"3d","captureEvents":true}"#,
    );
    let (settings, found) = load_omp_settings(project.path());
    assert!(found);
    assert_eq!(settings.primary_project.as_deref(), Some("project-id"));
    assert_eq!(settings.capture_folder, "handoffs");
    assert_eq!(settings.recall_timeframe, "3d");
    assert!(settings.capture_events);
}

#[test]
fn omp_and_pi_keep_their_mapping_files_apart() {
    let project = tempfile::tempdir().expect("project");
    write(
        &project.path().join(".pi/auto-memory.json"),
        r#"{"project": "pi-only"}"#,
    );
    let (settings, found) = load_omp_settings(project.path());
    assert!(!found, "a Pi mapping must not configure omp");
    assert_eq!(settings.primary_project, None);

    write(
        &project.path().join(".omp/auto-memory.json"),
        r#"{"project": "omp-only"}"#,
    );
    let (settings, found) = load_pi_settings(project.path());
    assert!(found);
    assert_eq!(settings.primary_project.as_deref(), Some("pi-only"));
    let (settings, found) = load_omp_settings(project.path());
    assert!(found);
    assert_eq!(settings.primary_project.as_deref(), Some("omp-only"));
}

#[test]
fn mapping_dir_prefers_override_then_event_cwd() {
    let override_dir = PathBuf::from("/override");
    assert_eq!(
        mapping_dir(Some(&override_dir), "/event"),
        PathBuf::from("/override")
    );
    assert_eq!(mapping_dir(None, "/event"), PathBuf::from("/event"));
    assert!(!mapping_dir(None, "").as_os_str().is_empty());
}
