use super::*;

fn word(value: &str) -> ShellWord {
    ShellWord::quote(value).expect("test values have no NUL byte")
}

fn builder() -> ScriptBuilder {
    RemoteScript::builder(word("ws"), word("ws/src"), ScriptCommand::new(word("true")))
}

#[test]
fn stdin_prefix_is_length_newline_script() {
    let script = builder().build();
    let text = script.as_str();
    let expected = format!("{}\n{text}", text.len());
    assert_eq!(script.stdin_prefix(), expected.as_bytes());
}

#[test]
fn bootstrap_is_fish_safe() {
    assert!(is_fish_safe(BOOTSTRAP_COMMAND));
    for unsafe_command in [
        r"sh -c 'a\b'",
        r"sh -c 'it'\''s'",
        "sh -c 'a' 'b'",
        "sh -c 'open",
        "sh -c plain",
    ] {
        assert!(!is_fish_safe(unsafe_command), "{unsafe_command}");
    }
}

#[test]
fn command_always_gets_colors_and_a_progress_bar_after_the_dev_shell() {
    let prefix = ScriptCommand::new(word("nix")).arg(word("develop"));
    let width = ProgressWidth::new(NonZeroU16::new(132).expect("nonzero"));
    for (progress, setting) in [
        (None, "'CARGO_TERM_PROGRESS_WIDTH=100'"),
        (Some(width), "'CARGO_TERM_PROGRESS_WIDTH=132'"),
    ] {
        let mut script = builder().command_prefix(prefix.clone());
        if let Some(progress) = progress {
            script = script.progress_width(progress);
        }
        let expected = format!(
            "'nix' 'develop' 'env' 'MBX_SHARE_OUT_DIR=0' 'MBX_TARGET_VIEWS=0' \
             'CARGO_TERM_COLOR=always' 'CARGO_TERM_PROGRESS_WHEN=always' {setting} 'true'"
        );
        let script = script.build();
        assert!(
            script.as_str().contains(&expected),
            "{progress:?}: {}",
            script.as_str()
        );
        assert!(!script.as_str().contains("export "), "{progress:?}");
    }
}

#[test]
fn cargo_build_settings_are_cleared_and_forwarded_in_both_modes() {
    let env = CargoBuildEnv::from_env([
        ("CARGO_PROFILE_DEV_DEBUG", "0"),
        ("CI", "true"),
        ("CARGO_INCREMENTAL", "1"),
        ("UNRELATED", "not forwarded"),
    ])
    .expect("valid build settings");
    let nix = ScriptCommand::new(word("nix")).arg(word("develop"));
    for prefix in [None, Some(nix)] {
        let mut builder = builder().cargo_build_env(env.clone());
        if let Some(prefix) = prefix {
            builder = builder.command_prefix(prefix);
        }
        let script = builder.build();
        let text = script.as_str();
        assert!(text.contains("unset CI CARGO_INCREMENTAL\n"), "{text}");
        assert!(
            text.contains("CARGO_PROFILE_*=*) unset \"${cargo_offload_env%%=*}\" ;;"),
            "{text}"
        );
        assert!(
            text.contains(
                "'CARGO_TERM_PROGRESS_WIDTH=100' 'CARGO_INCREMENTAL=1' \
                 'CARGO_PROFILE_DEV_DEBUG=0' 'CI=true' 'true'"
            ),
            "{text}"
        );
        assert!(!text.contains("UNRELATED"), "{text}");
    }
}

#[test]
fn a_control_character_in_a_build_setting_is_rejected_without_its_value() {
    let error = CargoBuildEnv::from_env([("CARGO_PROFILE_DEV_DEBUG", "secret\nvalue")])
        .expect_err("control character");
    let message = error.to_string();
    assert!(message.contains("CARGO_PROFILE_DEV_DEBUG"), "{message}");
    assert!(message.contains("control character"), "{message}");
    assert!(!message.contains("secret"), "{message}");
}

#[test]
fn default_watchdog_tick_waits_the_agreed_interval() {
    let script = builder().build();
    assert!(
        script.as_str().contains("\n    'sleep' '15' &\n"),
        "D-027: one watchdog tick is 15 s"
    );
}

/// The workspace lock text from before the generator took a descriptor.
#[test]
fn workspace_lock_step_keeps_its_text() {
    let expected = r#"if command -v flock >/dev/null 2>&1; then
  flock 9
elif command -v lockf >/dev/null 2>&1; then
  lockf -s 9
elif command -v perl >/dev/null 2>&1; then
  perl -MFcntl=:flock -e 'open(my $h, ">&=", 9) or die "$!"; flock($h, LOCK_EX) or die "$!"'
else
  echo 'cargo-offload: the remote host has none of flock, lockf, and perl for the workspace lock' >&2
  exit 1
fi
"#;
    assert_eq!(lock_step(9, "workspace"), expected);
    assert!(builder().build().as_str().contains(expected));
}

/// `sccache` strips `SCCACHE_BASEDIRS` from the paths of a compile, so both
/// machines must strip the same folders (D-063).
#[test]
fn the_sccache_key_settings_of_the_client_go_to_remote_cargo() {
    for name in ["SCCACHE_BASEDIRS", "SCCACHE_BASEDIRS_VERBATIM_ENV_DEPS"] {
        assert!(CargoBuildEnv::forwards(name), "{name}");
    }
    // The cache itself belongs to the host: its bucket and login differ.
    assert!(!CargoBuildEnv::forwards("SCCACHE_GCS_BUCKET"));
}

/// Local Cargo reads these from the environment too, so remote Cargo must
/// see them (D-066).
#[test]
fn the_local_compiler_flags_and_linkers_go_to_remote_cargo() {
    for name in [
        "RUSTFLAGS",
        "CARGO_BUILD_RUSTFLAGS",
        "CARGO_TARGET_X86_64_UNKNOWN_LINUX_GNU_LINKER",
        "CARGO_TARGET_X86_64_UNKNOWN_LINUX_GNU_RUSTFLAGS",
    ] {
        assert!(CargoBuildEnv::forwards(name), "{name}");
    }
    for name in [
        "CARGO_TARGET_DIR",
        "CARGO_TARGET_X_RUNNER",
        "CARGO_BUILD_JOBS",
        "CARGO_REGISTRY_TOKEN",
    ] {
        assert!(!CargoBuildEnv::forwards(name), "{name}");
    }
}

#[test]
fn configuration_settings_go_behind_the_local_environment() {
    let env = CargoBuildEnv::from_env([
        ("CARGO_PROFILE_DEV_LTO", "fat"),
        ("CARGO_BUILD_RUSTFLAGS", "-local"),
    ])
    .expect("local settings")
    .with_config([
        ("CARGO_PROFILE_DEV_LTO", "thin"),
        ("CARGO_PROFILE_DEV_DEBUG", "1"),
        ("CARGO_BUILD_RUSTFLAGS", "-file"),
    ])
    .expect("file settings");
    let text = builder().cargo_build_env(env).build();
    let text = text.as_str();
    // Cargo adds the list of the environment after the list of the files.
    assert!(
        text.contains("'CARGO_BUILD_RUSTFLAGS=-file -local'"),
        "{text}"
    );
    assert!(text.contains("'CARGO_PROFILE_DEV_LTO=fat'"), "{text}");
    assert!(!text.contains("thin"), "{text}");
    assert!(text.contains("'CARGO_PROFILE_DEV_DEBUG=1'"), "{text}");
}

fn script_with(env: &[(&str, &str)]) -> String {
    let env = CargoBuildEnv::from_env(env.iter().copied()).expect("valid settings");
    let script = builder().cargo_build_env(env).build();
    script.as_str().to_owned()
}

/// D-068: the variables of tests go to the remote command.
#[test]
fn the_test_variables_of_the_client_go_to_the_remote_command() {
    let text = script_with(&[
        ("JJ_USER", "a b"),
        ("NEXTEST_PROFILE", "ci"),
        ("INSTA_UPDATE", "no"),
        ("RUST_LOG", "debug"),
        ("RUST_BACKTRACE", "1"),
        ("RUST_LOG_STYLE", "other"),
        ("JJX", "other"),
        ("HOME", "other"),
    ]);
    for word in [
        "'JJ_USER=a b'",
        "'NEXTEST_PROFILE=ci'",
        "'INSTA_UPDATE=no'",
        "'RUST_LOG=debug'",
        "'RUST_BACKTRACE=1'",
    ] {
        assert!(text.contains(word), "{word}: {text}");
    }
    assert!(!text.contains("other"), "{text}");
}

/// D-068: a variable that the client lacks keeps the value of the host.
#[test]
fn the_test_variables_of_the_host_are_never_cleared() {
    let text = script_with(&[("JJ_USER", "someone")]);
    for name in ["JJ_", "NEXTEST_", "INSTA_", "RUST_LOG", "RUST_BACKTRACE"] {
        assert!(
            !text
                .lines()
                .any(|line| line.contains("unset") && line.contains(name)),
            "{name}: {text}"
        );
    }
}

#[test]
fn a_project_adds_names_and_prefixes_to_the_forwarded_variables() {
    let text = script_with(&[
        (
            "CARGO_OFFLOAD_FORWARD_ENV",
            "SPANNER_EMULATOR_HOST, MY_*\nCARGO_*",
        ),
        ("SPANNER_EMULATOR_HOST", "localhost:9010"),
        ("SPANNER_EMULATOR_HOST_2", "other"),
        ("MY_FLAG", "yes"),
        ("CARGO_BUILD_JOBS", "3"),
        // The tool gives these to remote Cargo itself.
        ("CARGO_HOME", "other"),
        ("CARGO_TERM_COLOR", "other"),
        ("UNRELATED", "other"),
    ]);
    for word in [
        "'SPANNER_EMULATOR_HOST=localhost:9010'",
        "'MY_FLAG=yes'",
        "'CARGO_BUILD_JOBS=3'",
    ] {
        assert!(text.contains(word), "{word}: {text}");
    }
    assert!(!text.contains("other"), "{text}");
    assert!(!text.contains("CARGO_OFFLOAD_FORWARD_ENV"), "{text}");
}

#[test]
fn a_bad_forwarding_pattern_is_rejected() {
    for pattern in ["*", "A*B", "A=b", "MY_**"] {
        let error =
            CargoBuildEnv::from_env([("CARGO_OFFLOAD_FORWARD_ENV", pattern)]).expect_err(pattern);
        let message = error.to_string();
        assert!(message.contains("CARGO_OFFLOAD_FORWARD_ENV"), "{message}");
    }
}
