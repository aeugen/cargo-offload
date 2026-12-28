//! The compiler cache of one call (D-062, `docs/environment.md`, section
//! "Compiler cache").
//!
//! An `sccache` server inherits the `TMPDIR` and the mount namespace of the
//! call that starts it, and both end with that call. A server that outlived
//! its call therefore failed the next build. So each call has its own
//! server on its own socket, and stops it after the call.

use super::{remote_script::ScriptCommand, shell_word::ShellWord};
use crate::limits::SCCACHE_STOP_GRACE;

/// Run as `sh -c <wrapper> sh <command...>` inside the dev shell and the
/// namespace. Without `sccache` as `RUSTC_WRAPPER` it becomes the command.
///
/// The stop runs detached, in its own session, so the signals that end the
/// call do not reach it, and after `GRACE` seconds: `sccache` reports a
/// compile as done before the writes to its remote cache levels end, and a
/// server that stops then loses them. It closes the workspace lock and the
/// standard streams, so neither the lock nor the SSH session waits for it.
const WRAPPER: &str = r#"w=${RUSTC_WRAPPER:-}
case ${w##*/} in
sccache) ;;
*) exec "$@" ;;
esac
if ! d=$(mktemp -d /var/tmp/cargo-offload-sccache.XXXXXXXX); then
  echo 'cargo-offload: cannot create a folder in /var/tmp; this build runs without sccache' >&2
  unset RUSTC_WRAPPER
  exec "$@"
fi
SCCACHE_SERVER_UDS=$d/s
export SCCACHE_SERVER_UDS
stop_server() {
  detach=nohup
  if command -v setsid >/dev/null 2>&1; then detach=setsid; fi
  $detach sh -c 'if [ -e "$2/s" ]; then
  sleep "$3"
  SCCACHE_SERVER_UDS="$2/s" "$1" --stop-server
fi
rm -rf -- "$2"' sh "$w" "$d" GRACE </dev/null >/dev/null 2>&1 3<&- 9>&- &
}
trap stop_server EXIT
trap 'exit 129' HUP
trap 'exit 130' INT
trap 'exit 143' TERM
"$@" 3<&-
"#;

/// `command` with a compiler cache of its own: see [`WRAPPER`].
#[must_use]
pub fn with_compiler_cache(command: ScriptCommand) -> ScriptCommand {
    let word = |text: &str| ShellWord::quote(text).expect("fixed text holds no NUL byte");
    let wrapper = WRAPPER.replace("GRACE", &SCCACHE_STOP_GRACE.as_secs().to_string());
    ScriptCommand::new(word("sh"))
        .arg(word("-c"))
        .arg(word(&wrapper))
        .arg(word("sh"))
        .args(command.words().iter().cloned())
}
