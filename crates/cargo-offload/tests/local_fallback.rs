//! The binary against a fake `ssh` and a fake local Cargo: what runs when
//! the remote host cannot be reached (D-067).

use std::{
    fs,
    os::unix::fs::PermissionsExt,
    path::{Path, PathBuf},
    process::{Command, Output},
};

use tempfile::TempDir;

struct Machine {
    temp: TempDir,
}

impl Machine {
    /// A project and a fake `ssh` that runs `ssh_body`.
    fn new(ssh_body: &str) -> Self {
        let machine = Self {
            temp: TempDir::new().expect("temp dir"),
        };
        for dir in ["bin", "home", "run", "state", "project"] {
            fs::create_dir(machine.path(dir)).expect("folder");
        }
        machine.script("bin/ssh", &format!("echo ssh >>\"$LOG\"\n{ssh_body}"));
        // The tool also asks the local Cargo for the metadata of the project.
        let cargo = env!("CARGO");
        machine.script(
            "bin/local-cargo",
            &format!(
                "[ \"$1\" != metadata ] || exec '{cargo}' \"$@\"\n\
                 echo \"local cargo $*\" >>\"$LOG\"\nexit 7\n"
            ),
        );
        fs::create_dir(machine.path("project/src")).expect("folder");
        fs::write(machine.path("project/src/lib.rs"), "").expect("library");
        let status = Command::new("git")
            .args(["init", "--quiet"])
            .current_dir(machine.path("project"))
            .status()
            .expect("git runs");
        assert!(status.success());
        fs::write(
            machine.path("project/Cargo.toml"),
            "[package]\nname = \"app\"\nversion = \"0.0.0\"\n",
        )
        .expect("manifest");
        machine
    }

    fn path(&self, name: &str) -> PathBuf {
        self.temp.path().join(name)
    }

    fn script(&self, name: &str, body: &str) {
        let path: &Path = &self.path(name);
        fs::write(path, format!("#!/bin/sh\n{body}")).expect("write fake");
        fs::set_permissions(path, fs::Permissions::from_mode(0o755)).expect("chmod fake");
    }

    fn run(&self, args: &[&str], env: &[(&str, &str)]) -> (Output, String) {
        let path = std::env::var("PATH").expect("PATH");
        let output = Command::new(env!("CARGO_BIN_EXE_cargo-offload"))
            .args(["offload", "--host", "box"])
            .args(args)
            .current_dir(self.path("project"))
            .env_clear()
            .env("PATH", format!("{}:{path}", self.path("bin").display()))
            .env("HOME", self.path("home"))
            .env("XDG_RUNTIME_DIR", self.path("run"))
            .env("XDG_STATE_HOME", self.path("state"))
            .env("CARGO", self.path("bin/local-cargo"))
            .env("LOG", self.path("log"))
            .envs(env.iter().copied())
            .output()
            .expect("the binary runs");
        let log = fs::read_to_string(self.path("log")).unwrap_or_default();
        (output, log)
    }
}

fn assert_fell_back(machine: &Machine, env: &[(&str, &str)]) -> String {
    let (output, log) = machine.run(&["test", "--", "--exact", "a b"], env);
    let stderr = String::from_utf8_lossy(&output.stderr).into_owned();
    // The exit code of the local Cargo, with the arguments unchanged.
    assert_eq!(output.status.code(), Some(7), "{stderr}\n{log}");
    assert!(log.ends_with("local cargo test -- --exact a b\n"), "{log}");
    assert!(
        stderr.contains("cargo-offload: cannot use box, running Cargo on this machine"),
        "{stderr}"
    );
    log
}

#[test]
fn a_host_that_does_not_answer_means_a_local_build() {
    assert_fell_back(&Machine::new("exit 255\n"), &[]);
}

/// A running master connection, and then no answer: the first use of the
/// host, and a later call.
#[test]
fn a_connection_that_breaks_means_a_local_build() {
    let check_only = "case \"$*\" in *'-O check'*) exit 0 ;; esac\nexit 255\n";
    assert_fell_back(&Machine::new(check_only), &[]);
    let system_known = "case \"$*\" in\n*'-O check'*) exit 0 ;;\n\
                        *uname*) echo \"$(uname -s) $(uname -m)\"; exit 0 ;;\nesac\n\
                        read -r _\nexit 255\n";
    assert_fell_back(&Machine::new(system_known), &[]);
}

#[test]
fn the_command_before_the_connection_runs_first() {
    let machine = Machine::new("exit 255\n");
    let log = assert_fell_back(
        &machine,
        &[(
            "CARGO_OFFLOAD_PRE_CONNECT",
            "echo \"hook $CARGO_OFFLOAD_HOST\" >>\"$LOG\"; echo noise",
        )],
    );
    assert!(log.starts_with("hook box\nssh\n"), "{log}");
}

#[test]
fn a_failed_command_before_the_connection_means_a_local_build() {
    let machine = Machine::new("exit 0\n");
    let log = assert_fell_back(&machine, &[("CARGO_OFFLOAD_PRE_CONNECT", "exit 3")]);
    assert!(!log.contains("ssh"), "{log}");
}
