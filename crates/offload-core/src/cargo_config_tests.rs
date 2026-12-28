use std::path::Path;

use super::*;

fn outer(text: &str) -> ConfigFile<'_> {
    ConfigFile {
        dir: Path::new("/home/me"),
        in_worktree: false,
        text,
    }
}

fn inner(text: &str) -> ConfigFile<'_> {
    ConfigFile {
        dir: Path::new("/home/me/work/app"),
        in_worktree: true,
        text,
    }
}

fn vars(files: &[ConfigFile<'_>]) -> Vec<(String, String)> {
    config_settings(files).vars
}

fn pairs(expected: &[(&str, &str)]) -> Vec<(String, String)> {
    expected
        .iter()
        .map(|&(name, value)| (name.to_owned(), value.to_owned()))
        .collect()
}

#[test]
fn the_settings_that_change_fingerprints_become_variables() {
    let file = outer(
        r#"
        [build]
        jobs = 15
        incremental = false
        rustflags = ["-C", "debuginfo=1"]

        [target.x86_64-unknown-linux-gnu]
        linker = "/nix/store/abc-cc-mold/bin/cc-mold"
        rustflags = "-C  target-cpu=native"

        [profile.dev]
        opt-level = 1
        debug = "line-tables-only"
        build-override = { opt-level = 3 }
        "#,
    );
    assert_eq!(
        vars(&[file]),
        pairs(&[
            ("CARGO_BUILD_INCREMENTAL", "false"),
            ("CARGO_BUILD_RUSTFLAGS", "-C debuginfo=1"),
            ("CARGO_PROFILE_DEV_BUILD_OVERRIDE_OPT_LEVEL", "3"),
            ("CARGO_PROFILE_DEV_DEBUG", "line-tables-only"),
            ("CARGO_PROFILE_DEV_OPT_LEVEL", "1"),
            (
                "CARGO_TARGET_X86_64_UNKNOWN_LINUX_GNU_LINKER",
                "/nix/store/abc-cc-mold/bin/cc-mold"
            ),
            (
                "CARGO_TARGET_X86_64_UNKNOWN_LINUX_GNU_RUSTFLAGS",
                "-C target-cpu=native"
            ),
        ])
    );
}

/// Credentials and variables of the user never leave the machine.
#[test]
fn nothing_else_is_read() {
    let settings = config_settings(&[outer(
        r#"
        [env]
        API_TOKEN = "secret-a"
        [registry]
        token = "secret-b"
        [registries.corp]
        token = "secret-c"
        index = "https://user:secret-d@example.com"
        [http]
        proxy = "secret-e"
        [build]
        jobs = 3
        target-dir = "/tmp/t"
        "#,
    )]);
    assert_eq!(settings, ConfigSettings::default());
}

/// The host has the files of the worktree, and a variable would override
/// them, so a value of such a file stays with the file.
#[test]
fn a_value_that_the_worktree_overrides_is_not_sent() {
    let files = [
        inner("[target.x]\nlinker = 'clang'\n[profile.dev]\ndebug = 0\n"),
        outer("[target.x]\nlinker = 'mold'\n[profile.dev]\ndebug = 2\nlto = 'thin'\n"),
    ];
    assert_eq!(vars(&files), pairs(&[("CARGO_PROFILE_DEV_LTO", "thin")]));
}

/// Cargo joins the lists of all files, and a variable joins them too, so
/// only the files that the host lacks go into it.
#[test]
fn lists_hold_the_outer_files_only_lowest_precedence_first() {
    let files = [
        inner("[build]\nrustflags = ['-inner']\n"),
        outer("[build]\nrustflags = ['-near']\n"),
        outer("[build]\nrustflags = ['-far']\n"),
    ];
    assert_eq!(
        vars(&files),
        pairs(&[("CARGO_BUILD_RUSTFLAGS", "-far -near")])
    );
}

#[test]
fn a_relative_linker_is_resolved_against_its_folder() {
    assert_eq!(
        vars(&[outer("[target.x]\nlinker = 'tools/ld'\n")]),
        pairs(&[("CARGO_TARGET_X_LINKER", "/home/me/tools/ld")])
    );
}

#[test]
fn what_cannot_be_sent_is_reported_without_values() {
    for (text, part) in [
        ("[target.'cfg(unix)']\nlinker = 'secret'\n", "cfg("),
        (
            "[build]\nrustflags = ['-C', 'link-arg=a secret']\n",
            "rustflags",
        ),
        ("[profile.dev.package.serde]\nopt-level = 3\n", "package"),
        ("token = secret\n", "not valid TOML"),
    ] {
        let settings = config_settings(&[outer(text)]);
        assert_eq!(settings.vars, [], "{text}");
        let [warning] = settings.warnings.as_slice() else {
            panic!("one warning for {text}: {:?}", settings.warnings);
        };
        assert!(warning.contains(part), "{warning}");
        assert!(!warning.contains("secret"), "{warning}");
    }
}

/// A name from a file goes into a script, so it holds no other characters.
#[test]
fn a_strange_name_is_not_sent() {
    let settings = config_settings(&[outer("[target.'x;rm y']\nlinker = 'ld'\n")]);
    assert_eq!(settings.vars, []);
}
