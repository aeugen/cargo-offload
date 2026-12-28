use std::{cell::RefCell, fs};

use tempfile::TempDir;

use super::*;

fn put(path: &Path, text: &str) {
    fs::create_dir_all(path.parent().expect("a folder")).expect("folder");
    fs::write(path, text).expect("file");
}

fn pairs(expected: &[(&str, &str)]) -> Vec<(String, String)> {
    expected
        .iter()
        .map(|&(name, value)| (name.to_owned(), value.to_owned()))
        .collect()
}

#[test]
fn the_files_of_the_folders_above_and_of_cargo_home_are_read() {
    let temp = TempDir::new().expect("temp dir");
    let root = temp.path();
    let worktree = root.join("work/app");
    let current = worktree.join("crates/one");
    fs::create_dir_all(&current).expect("folders");
    // The worktree file wins over the outer files.
    put(
        &worktree.join(".cargo/config.toml"),
        "[profile.dev]\ndebug = 0\n",
    );
    // `config` wins over `config.toml`.
    put(
        &root.join("work/.cargo/config"),
        "[profile.dev]\nlto = 'thin'\n",
    );
    put(
        &root.join("work/.cargo/config.toml"),
        "[profile.dev]\nlto = 'fat'\n",
    );
    put(
        &root.join("home/.cargo/config.toml"),
        "[profile.dev]\ndebug = 2\nlto = 'off'\nstrip = true\n",
    );

    let settings = discover(&current, &root.join("home/.cargo"), &worktree);

    assert_eq!(
        settings.vars,
        pairs(&[
            ("CARGO_PROFILE_DEV_LTO", "thin"),
            ("CARGO_PROFILE_DEV_STRIP", "true"),
        ])
    );
}

fn linkers() -> Vec<(String, String)> {
    pairs(&[
        ("CARGO_PROFILE_DEV_LTO", "thin"),
        ("CARGO_TARGET_A_LINKER", "clang"),
        ("CARGO_TARGET_B_LINKER", "/nix/store/hash-there/bin/ld"),
        ("CARGO_TARGET_C_LINKER", "/nix/store/hash-built/bin/ld"),
        ("CARGO_TARGET_D_LINKER", "/nix/store/hash-fails/bin/ld"),
        ("CARGO_TARGET_E_LINKER", "/opt/ld"),
    ])
}

/// A linker path that the host lacks would fail every build, so the host
/// gets the store path, or keeps its own linker.
#[test]
fn a_linker_that_the_host_lacks_is_provided_or_left_out() {
    let built = RefCell::new(Vec::new());
    let (vars, warnings) = available_linkers(
        linkers(),
        |path| {
            Some(path.contains("there") || built.borrow().iter().any(|done: &String| done == path))
        },
        |path| {
            if path.contains("fails") {
                return Err("no derivation".to_owned());
            }
            built.borrow_mut().push(path.to_owned());
            Ok(())
        },
    );

    let names: Vec<&str> = vars.iter().map(|(name, _)| name.as_str()).collect();
    assert_eq!(
        names,
        [
            "CARGO_PROFILE_DEV_LTO",
            "CARGO_TARGET_A_LINKER",
            "CARGO_TARGET_B_LINKER",
            "CARGO_TARGET_C_LINKER",
        ]
    );
    assert_eq!(built.into_inner(), ["/nix/store/hash-built/bin/ld"]);
    assert_eq!(warnings.len(), 2, "{warnings:?}");
    assert!(warnings[0].contains("no derivation"), "{warnings:?}");
    assert!(warnings[1].contains("/opt/ld"), "{warnings:?}");
}

/// A broken connection says nothing about the linker; the call reports it.
#[test]
fn an_unanswered_check_keeps_the_linker() {
    let (vars, warnings) = available_linkers(linkers(), |_| None, |_| Ok(()));
    assert_eq!(vars, linkers());
    assert!(warnings.is_empty(), "{warnings:?}");
}
