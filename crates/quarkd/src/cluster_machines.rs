//! A Quark Cluster's worker hosts, as a [`Backend`] (`backend: cluster`).
//!
//! On a Quark Cluster each worker host is an actor of its own beside the
//! core. The core can't reach the Quark Cluster's control API, so it asks
//! Quark Cloud (`/v1/data-planes/<dp>/machines`, with its core token), which
//! passes the call to the Quark Cluster's gateway
//! (`deploy/k8s/services/workspace-gateway/cluster_workers.go`).
//!
//! Actors can't open connections out, so a worker host can't dial the core
//! as an EC2 node does. Its relay waits on its own loopback instead, and
//! [`Backend::link`] asks the gateway to join it to the core's node
//! listener: the gateway knocks with the line given here, which carries a
//! one-time nonce from [`Enrolments`], and the core's [`Gate`] admits it as
//! any dial-in. The gateway connects on the core's loopback, so the gate
//! checks no address ([`Instances::checks_address`]); the nonce is the check.
//!
//! [`Gate`]: crate::remote_nodes::Gate

use std::sync::Arc;

use async_trait::async_trait;
use quark_backends::ec2::Instance;
use quark_backends::{Backend, Capabilities, Enrol, Machine, MachineSpec, MachineState};
use quark_core::{CoreError, Result};
use quark_relay::dial::Knock;
use quark_runtime::Cmd;
use serde::Deserialize;

use crate::remote_nodes::{Enrolments, Instances};

/// A worker host as Quark Cloud reports it.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct MachineInfo {
    pub name: String,
    #[serde(default)]
    pub id: String,
    /// Substrate's actor state, lowercased: `running`, `suspended`, ...
    pub state: String,
    /// It has no disk, and one made now would: files on a disk outlive a
    /// crash. Absent from an older gateway.
    #[serde(default)]
    pub replace: bool,
    /// Its files are on a disk, which a revert leaves as it is.
    #[serde(default)]
    pub disk: bool,
}

/// The calls a core makes about its worker hosts ([`crate::remote_core::Core`]).
#[async_trait]
pub trait ClusterApi: Send + Sync {
    async fn machines(&self) -> anyhow::Result<Vec<MachineInfo>>;
    /// `None`: no such worker host.
    async fn machine(&self, name: &str) -> anyhow::Result<Option<MachineInfo>>;
    /// Make the worker host, or wake it; returns once it runs. A host made
    /// for `project` runs that Project's workers alone, and its egress
    /// carries the Project's secrets ([`crate::project_secrets`]).
    async fn put_machine(&self, name: &str, project: Option<&str>) -> anyhow::Result<MachineInfo>;
    async fn suspend_machine(&self, name: &str) -> anyhow::Result<()>;
    /// Back to its last saved snapshot, asleep. An error when the Quark
    /// Cluster can't revert it in its state.
    async fn revert_machine(&self, name: &str) -> anyhow::Result<()>;
    /// Gone already is fine.
    async fn delete_machine(&self, name: &str) -> anyhow::Result<()>;
    /// Have the gateway join the worker host's relay to this core, knocking
    /// with `knock`. Returns once the gateway has taken it on.
    async fn link_machine(&self, name: &str, knock: &str) -> anyhow::Result<()>;
}

pub struct ClusterMachines {
    api: Arc<dyn ClusterApi>,
    enrolments: Arc<Enrolments>,
    data_plane: String,
    /// Worker hosts made for one Project's workers alone, by machine name.
    pins: std::sync::RwLock<std::collections::HashMap<String, String>>,
}

impl ClusterMachines {
    pub fn new(api: Arc<dyn ClusterApi>, enrolments: Arc<Enrolments>, data_plane: &str) -> Self {
        Self {
            api,
            enrolments,
            data_plane: data_plane.to_string(),
            pins: Default::default(),
        }
    }

    /// `machine` runs `project`'s workers alone: making or waking it says so.
    pub fn pin(&self, machine: &str, project: &str) {
        self.pins
            .write()
            .unwrap_or_else(|e| e.into_inner())
            .insert(machine.to_string(), project.to_string());
    }

    fn project_of(&self, machine: &str) -> Option<String> {
        self.pins
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .get(machine)
            .cloned()
    }
}

fn backend_err(what: &str, e: anyhow::Error) -> CoreError {
    CoreError::Backend(format!("{what}: {e:#}"))
}

/// Substrate's actor state as a machine's.
fn state(s: &str) -> MachineState {
    match s {
        "running" => MachineState::Running,
        // Going to sleep: a big host's snapshot takes minutes. Waking it is
        // fine; the gateway resumes it once the suspend is done.
        "suspended" | "suspending" => MachineState::Sleeping,
        // Made but not yet run, or being resumed.
        "unspecified" | "resuming" | "starting" | "reverting" => MachineState::Starting,
        "crashed" => MachineState::Failed,
        "deleting" => MachineState::Destroyed,
        _ => MachineState::Unknown,
    }
}

/// Label with Substrate's own state, where [`state`] folds it into a
/// broader one (`suspending` reads as asleep).
pub const SUBSTRATE_STATE: &str = "substrate-state";

/// Label (`true`) of a worker host to make anew once nothing on it is only
/// there ([`MachineInfo::replace`]).
pub const REPLACE: &str = "replace";

/// Label (`true`) of a worker host whose files outlive it going back
/// ([`MachineInfo::disk`]).
pub const DISK: &str = "disk";

fn machine(m: MachineInfo) -> Machine {
    let mut labels: std::collections::BTreeMap<_, _> =
        [(SUBSTRATE_STATE.to_string(), m.state.clone())].into();
    for (label, is) in [(REPLACE, m.replace), (DISK, m.disk)] {
        if is {
            labels.insert(label.to_string(), "true".to_string());
        }
    }
    Machine {
        id: if m.id.is_empty() {
            m.name.clone()
        } else {
            m.id
        },
        state: state(&m.state),
        name: m.name,
        cpus: 0,
        memory_bytes: 0,
        disk_bytes: 0,
        labels,
    }
}

#[async_trait]
impl Backend for ClusterMachines {
    fn name(&self) -> &'static str {
        "cluster"
    }

    fn capabilities(&self) -> Capabilities {
        Capabilities {
            persistent_disk: true,
            hibernate: true,
            fork: false,
            snapshot: false,
            ssh: false,
            max_lifetime: None,
            dials_in: true,
        }
    }

    async fn create(&self, spec: &MachineSpec) -> Result<Machine> {
        let m = self
            .api
            .put_machine(&spec.name, self.project_of(&spec.name).as_deref())
            .await
            .map_err(|e| backend_err("making the worker host", e))?;
        Ok(machine(m))
    }

    async fn get(&self, name: &str) -> Result<Option<Machine>> {
        Ok(self
            .api
            .machine(name)
            .await
            .map_err(|e| backend_err("looking the worker host up", e))?
            .map(machine))
    }

    async fn list(&self) -> Result<Vec<Machine>> {
        Ok(self
            .api
            .machines()
            .await
            .map_err(|e| backend_err("listing worker hosts", e))?
            .into_iter()
            .map(machine)
            .collect())
    }

    async fn wake(&self, name: &str) -> Result<()> {
        self.api
            .put_machine(name, self.project_of(name).as_deref())
            .await
            .map(|_| ())
            .map_err(|e| backend_err("waking the worker host", e))
    }

    async fn hibernate(&self, name: &str) -> Result<()> {
        self.api
            .suspend_machine(name)
            .await
            .map_err(|e| backend_err("putting the worker host to sleep", e))
    }

    async fn revert(&self, name: &str) -> Result<()> {
        self.api
            .revert_machine(name)
            .await
            .map_err(|e| backend_err("reverting the worker host", e))
    }

    async fn destroy(&self, name: &str) -> Result<()> {
        self.api
            .delete_machine(name)
            .await
            .map_err(|e| backend_err("deleting the worker host", e))
    }

    async fn carrier(&self, name: &str, _command: &[String]) -> Result<Cmd> {
        Err(CoreError::Backend(format!(
            "worker host {name} is joined to the core by its Quark Cluster; it has no carrier"
        )))
    }

    async fn link(&self, name: &str) -> Result<()> {
        let nonce = self.enrolments.nonce(name).await?;
        let knock = Knock {
            protocol: quark_relay::frame::PROTOCOL,
            instance: name.to_string(),
            token: None,
            nonce: Some(nonce),
        };
        let line = serde_json::to_string(&knock).map_err(|e| CoreError::Invalid(e.to_string()))?;
        self.api
            .link_machine(name, &line)
            .await
            .map_err(|e| backend_err("linking the worker host", e))
    }
}

#[async_trait]
impl Instances for ClusterMachines {
    /// A worker host knocks with its machine name as its instance.
    async fn instance(&self, id: &str) -> Result<Option<Instance>> {
        Ok(self
            .api
            .machine(id)
            .await
            .map_err(|e| backend_err("looking the worker host up", e))?
            .map(|m| Instance {
                id: id.to_string(),
                name: m.name,
                data_plane: self.data_plane.clone(),
                private_ip: None,
                state: state(&m.state),
            }))
    }

    fn checks_address(&self) -> bool {
        false
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Mutex;

    use super::*;

    #[test]
    fn a_host_going_to_sleep_can_be_woken() {
        // Not Unknown: the core waits for a known state and would never
        // wake a host whose snapshot is still being written.
        assert_eq!(state("suspending"), MachineState::Sleeping);
        assert!(state("suspending").wakeable());
        assert_eq!(state("reverting"), MachineState::Starting);
        assert_eq!(state("crashed"), MachineState::Failed);
    }

    #[derive(Default)]
    struct FakeApi {
        calls: Mutex<Vec<String>>,
        knocks: Mutex<Vec<String>>,
    }

    #[async_trait]
    impl ClusterApi for FakeApi {
        async fn machines(&self) -> anyhow::Result<Vec<MachineInfo>> {
            Ok(vec![])
        }
        async fn machine(&self, name: &str) -> anyhow::Result<Option<MachineInfo>> {
            self.calls.lock().unwrap().push(format!("get {name}"));
            Ok((name == "w1").then(|| MachineInfo {
                name: "w1".into(),
                id: "uid-1".into(),
                state: "suspended".into(),
                replace: true,
                disk: false,
            }))
        }
        async fn put_machine(
            &self,
            name: &str,
            project: Option<&str>,
        ) -> anyhow::Result<MachineInfo> {
            let for_project = project.map(|p| format!(" for {p}")).unwrap_or_default();
            self.calls
                .lock()
                .unwrap()
                .push(format!("put {name}{for_project}"));
            Ok(MachineInfo {
                name: name.into(),
                id: "uid-1".into(),
                state: "running".into(),
                replace: false,
                disk: true,
            })
        }
        async fn suspend_machine(&self, name: &str) -> anyhow::Result<()> {
            self.calls.lock().unwrap().push(format!("suspend {name}"));
            Ok(())
        }
        async fn revert_machine(&self, name: &str) -> anyhow::Result<()> {
            self.calls.lock().unwrap().push(format!("revert {name}"));
            Ok(())
        }
        async fn delete_machine(&self, name: &str) -> anyhow::Result<()> {
            self.calls.lock().unwrap().push(format!("delete {name}"));
            Ok(())
        }
        async fn link_machine(&self, name: &str, knock: &str) -> anyhow::Result<()> {
            self.calls.lock().unwrap().push(format!("link {name}"));
            self.knocks.lock().unwrap().push(knock.to_string());
            Ok(())
        }
    }

    #[tokio::test]
    async fn a_worker_host_is_made_woken_slept_and_linked_through_quark_cloud() {
        let dir = tempfile::tempdir().unwrap();
        let api = Arc::new(FakeApi::default());
        let enrolments = Arc::new(Enrolments::open(dir.path()).unwrap());
        let b = ClusterMachines::new(api.clone(), enrolments.clone(), "dp_1");
        assert!(b.capabilities().dials_in);

        let m = b.get("w1").await.unwrap().unwrap();
        assert_eq!(m.state, MachineState::Sleeping);
        assert!(m.labels.contains_key(REPLACE));
        assert!(b.get("w2").await.unwrap().is_none());
        b.wake("w1").await.unwrap();
        b.hibernate("w1").await.unwrap();
        b.revert("w1").await.unwrap();
        assert!(b.carrier("w1", &[]).await.is_err());

        b.link("w1").await.unwrap();
        let knock: Knock = serde_json::from_str(&api.knocks.lock().unwrap()[0]).unwrap();
        assert_eq!(knock.instance, "w1");
        assert_eq!(knock.protocol, quark_relay::frame::PROTOCOL);
        // The nonce is the core's own, good for that machine once.
        let nonce = knock.nonce.unwrap();
        assert_eq!(enrolments.peek(&nonce).as_deref(), Some("w1"));
        assert!(knock.token.is_none());
        assert!(!api.knocks.lock().unwrap()[0].contains('\n'));

        let i = b.instance("w1").await.unwrap().unwrap();
        assert_eq!((i.name.as_str(), i.data_plane.as_str()), ("w1", "dp_1"));
        assert!(!b.checks_address());
        assert_eq!(
            *api.calls.lock().unwrap(),
            [
                "get w1",
                "get w2",
                "put w1",
                "suspend w1",
                "revert w1",
                "link w1",
                "get w1"
            ]
        );
        // A worker host made for one Project says so every time it is made or woken.
        b.pin("p1", "prj_1");
        b.create(&MachineSpec {
            name: "p1".into(),
            image: None,
            cpus: None,
            labels: Default::default(),
        })
        .await
        .unwrap();
        b.wake("p1").await.unwrap();
        let calls = api.calls.lock().unwrap();
        assert_eq!(
            calls[calls.len() - 2..],
            ["put p1 for prj_1", "put p1 for prj_1"]
        );
    }
}
