//! Worker backends: what makes and manages the machines remote workers run
//! on (`docs/engine/remote-workers.md`).
//!
//! A [`Backend`] creates, wakes, hibernates and destroys [`Machine`]s and
//! gives the carrier command whose stdin and stdout reach a machine, which
//! quarkd runs `quark-relay` over (`docs/engine/remote-workers.md`). What a
//! backend can do differs (some keep memory across sleep, some cannot fork),
//! so each one states its [`Capabilities`] and callers branch on those, never
//! on the backend's name.
//!
//! This trait is the published contract for bring-your-own backends: a
//! driver in this crate ([`boxd`] first) or, later, an external driver
//! process speaking the same verbs.
//!
//! Errors follow `quark_runtime`: an `Err` from a call whose outcome is
//! unknown (the provider did not answer) is "try again later", never proof
//! that a machine is gone.

pub mod boxd;
pub mod ec2;

/// Wraps an `aws` argv that reads `file:///dev/stdin` so the CLI reads a
/// private temporary file instead. On Linux the AWS CLI reads a parameter
/// file twice, and a pipe on `/dev/stdin` is empty the second time
/// ("Invalid JSON received"). The input still never appears on a command
/// line: `sh` copies stdin into a `mktemp` file (0600), points the argument
/// at it, and removes it when the call ends.
pub fn aws_stdin_via_file(argv: Vec<String>) -> Vec<String> {
    const SCRIPT: &str = r#"f=$(mktemp) || exit 1
trap 'rm -f "$f"' EXIT
cat > "$f" || exit 1
for a; do
  shift
  if [ "$a" = file:///dev/stdin ]; then set -- "$@" "file://$f"; else set -- "$@" "$a"; fi
done
"$@""#;
    ["sh", "-c", SCRIPT, "aws-input"]
        .into_iter()
        .map(String::from)
        .chain(argv)
        .collect()
}

use std::collections::BTreeMap;
use std::time::Duration;

use async_trait::async_trait;
use quark_core::Result;
use quark_runtime::Cmd;
use serde::{Deserialize, Serialize};

/// What a backend's machines can do.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct Capabilities {
    /// A machine's disk survives sleep and restarts.
    pub persistent_disk: bool,
    /// A machine can sleep with its memory kept and wake where it was.
    pub hibernate: bool,
    /// A running machine can be copied, processes and all.
    pub fork: bool,
    /// A machine can be saved as a snapshot that new machines start from.
    pub snapshot: bool,
    /// Machines also take SSH (the carrier never needs it).
    pub ssh: bool,
    /// Longest a machine may live, if the provider caps it.
    pub max_lifetime: Option<Duration>,
    /// Machines dial their core instead of being reached through a
    /// carrier: [`Backend::carrier`] refuses, and quarkd waits for the
    /// machine's relay to knock (`quark_relay::dial`).
    #[serde(default)]
    pub dials_in: bool,
}

/// Where a machine is in its life.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MachineState {
    /// Being made or booting.
    Starting,
    Running,
    /// Asleep with memory kept; wakes in moments.
    Sleeping,
    /// Off with its disk kept.
    Stopped,
    Failed,
    Destroyed,
    /// A state this driver does not know.
    Unknown,
}

impl MachineState {
    /// Whether waking it makes sense: it exists and is not running.
    pub fn wakeable(self) -> bool {
        matches!(self, MachineState::Sleeping | MachineState::Stopped)
    }
}

/// One machine as a backend reports it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Machine {
    /// The provider's id, stable for the machine's life.
    pub id: String,
    /// Unique among the account's machines.
    pub name: String,
    pub state: MachineState,
    pub cpus: u32,
    pub memory_bytes: u64,
    pub disk_bytes: u64,
    /// The provider's labels, where it keeps them.
    #[serde(default)]
    pub labels: BTreeMap<String, String>,
}

/// What a new machine should be.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct MachineSpec {
    /// Unique among the account's machines.
    pub name: String,
    /// The snapshot or image to start from; the provider's default when
    /// `None`.
    pub image: Option<String>,
    pub cpus: Option<u32>,
    /// Labels to find it by later, such as the Project and task it serves.
    pub labels: BTreeMap<String, String>,
}

/// Hands out the one-time nonce a dial-in machine knocks with on its first
/// boot, or after a stop. The core records it before the backend puts it in
/// the machine's user data.
#[async_trait]
pub trait Enrol: Send + Sync {
    async fn nonce(&self, machine: &str) -> Result<String>;
}

/// Makes and manages worker machines.
#[async_trait]
pub trait Backend: Send + Sync {
    /// Short name such as `boxd`.
    fn name(&self) -> &'static str;

    fn capabilities(&self) -> Capabilities;

    async fn create(&self, spec: &MachineSpec) -> Result<Machine>;

    /// `None` when the provider says it has no such machine.
    async fn get(&self, name: &str) -> Result<Option<Machine>>;

    async fn list(&self) -> Result<Vec<Machine>>;

    /// Wake a sleeping or stopped machine; running is fine.
    async fn wake(&self, name: &str) -> Result<()>;

    /// Put a machine to sleep, keeping memory where the backend can
    /// ([`Capabilities::hibernate`]), else stopping it.
    async fn hibernate(&self, name: &str) -> Result<()>;

    /// Delete a machine and its disk. Callers check its work has landed
    /// first; absent is fine.
    async fn destroy(&self, name: &str) -> Result<()>;

    /// Throw away a machine's broken run (crashed, or stuck between states)
    /// and leave it asleep at its last saved state, to wake again. The
    /// first step of quarkd's repair of a worker host that won't come up.
    async fn revert(&self, name: &str) -> Result<()> {
        Err(quark_core::CoreError::Unsupported(format!(
            "reverting machine {name} on {}",
            self.name()
        )))
    }

    /// For a backend whose machines dial in ([`Capabilities::dials_in`]) but
    /// can't dial on their own: have the machine's relay connected to the
    /// core now. quarkd asks each time it waits for a machine's link. Others
    /// need nothing.
    async fn link(&self, _name: &str) -> Result<()> {
        Ok(())
    }

    /// A command that runs `command` on machine `name` with its stdin and
    /// stdout joined to the caller's, for as long as it runs: the carrier
    /// `quark-relay` is started over.
    async fn carrier(&self, name: &str, command: &[String]) -> Result<Cmd>;
}

#[cfg(test)]
mod aws_stdin_tests {
    use std::io::Write;
    use std::process::{Command, Stdio};

    #[test]
    fn stdin_reaches_the_command_as_a_file_that_is_then_removed() {
        // Stands in for the AWS CLI: reads the file it was pointed at twice,
        // which a pipe on /dev/stdin could not survive, and prints its path.
        let fake = r#"p="${1#file://}"; cat "$p" >/dev/null; cat "$p"; echo; echo "$p""#;
        let argv = super::aws_stdin_via_file(
            ["sh", "-c", fake, "fake-aws", "file:///dev/stdin"]
                .into_iter()
                .map(String::from)
                .collect(),
        );
        let mut child = Command::new(&argv[0])
            .args(&argv[1..])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .unwrap();
        child
            .stdin
            .take()
            .unwrap()
            .write_all(br#"{"SecretString":"s"}"#)
            .unwrap();
        let out = child.wait_with_output().unwrap();
        assert!(out.status.success());
        let text = String::from_utf8(out.stdout).unwrap();
        let mut lines = text.lines();
        assert_eq!(lines.next(), Some(r#"{"SecretString":"s"}"#));
        let path = lines.next().unwrap();
        assert!(!path.contains("/dev/stdin"));
        assert!(!std::path::Path::new(path).exists(), "{path} left behind");
    }
}
