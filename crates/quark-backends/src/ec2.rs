//! EC2 instances in a data plane's own account, driven through the `aws`
//! CLI (`docs/engine/remote-nodes.md`).
//!
//! A node is an instance launched from the data plane's launch template
//! (AMI with `quark-relay` and the harnesses, private subnet, the node
//! security group and instance profile). It is found by its `Name` tag and
//! the data plane's `quark:data-plane` tag; EC2's own names are not unique.
//!
//! Nodes dial in ([`Capabilities::dials_in`]): there is no carrier. Before
//! every launch or start the driver asks the core for a one-time nonce
//! ([`Enrol`]) and writes it into the instance's user data with the core's
//! address, where the node's `quark-relay dial` reads it from the metadata
//! service. User data is sent on the CLI's stdin (`--cli-input-json`), never
//! on its command line.
//!
//! EC2's states map as: pending is [`MachineState::Starting`]; stopping and
//! stopped are [`MachineState::Stopped`] (a hibernated instance is
//! `stopped` too); shutting-down and terminated are
//! [`MachineState::Destroyed`].

use std::collections::BTreeMap;
use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use base64::Engine;
use quark_core::{CoreError, Result};
use quark_runtime::{Cmd, Exec, Output};
use serde_json::{json, Value};

use crate::{Backend, Capabilities, Enrol, Machine, MachineSpec, MachineState};

/// The tag every Quark node carries with its data plane's id.
pub const DATA_PLANE_TAG: &str = "quark:data-plane";
/// Labels from a [`MachineSpec`] are kept as tags under this prefix.
pub const LABEL_PREFIX: &str = "quark:label:";
const CALL_TIMEOUT: Duration = Duration::from_secs(60);

/// Settings for [`Ec2`].
#[derive(Debug, Clone)]
pub struct Config {
    /// The `aws` CLI.
    pub cli: String,
    pub region: String,
    /// The launch template nodes start from (id `lt-…` or name).
    pub launch_template: String,
    /// The data plane these nodes belong to.
    pub data_plane: String,
    /// `host:port` of the core's node listener, written into user data.
    pub core: String,
    /// Stop with `--hibernate` (the launch template must enable it).
    pub hibernate: bool,
    /// Instance family a [`MachineSpec::cpus`] picks a size in, such as
    /// `m7g`; with `None` the template's type is used.
    pub family: Option<String>,
    /// Extra tags on every instance and volume, such as the ones an
    /// organization's policies require at launch.
    pub tags: std::collections::BTreeMap<String, String>,
}

/// What the core checks a knocking instance against.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Instance {
    pub id: String,
    /// Its `Name` tag.
    pub name: String,
    /// Its `quark:data-plane` tag.
    pub data_plane: String,
    pub private_ip: Option<String>,
    pub state: MachineState,
}

/// EC2 as a [`Backend`].
pub struct Ec2 {
    exec: Arc<dyn Exec>,
    enrol: Arc<dyn Enrol>,
    config: Config,
}

impl Ec2 {
    /// Runs the CLI through `exec`, normally this machine's
    /// `quark_runtime::LocalRuntime` (the instance role's credentials).
    pub fn new(exec: Arc<dyn Exec>, enrol: Arc<dyn Enrol>, config: Config) -> Self {
        Self {
            exec,
            enrol,
            config,
        }
    }

    async fn cli(&self, args: &[&str], stdin: Option<Vec<u8>>) -> Result<Output> {
        let mut argv: Vec<String> = std::iter::once(self.config.cli.clone())
            .chain(args.iter().map(|a| a.to_string()))
            .collect();
        argv.extend([
            "--region".into(),
            self.config.region.clone(),
            "--output".into(),
            "json".into(),
        ]);
        if stdin.is_some() {
            argv = crate::aws_stdin_via_file(argv);
        }
        let mut cmd = Cmd::new(argv).timeout(CALL_TIMEOUT);
        cmd.stdin = stdin;
        self.exec.run(&cmd).await
    }

    /// `aws ec2 <op> --cli-input-json file:///dev/stdin` with `input`.
    async fn call_with(&self, op: &str, input: &Value) -> Result<Value> {
        let out = self
            .cli(
                &["ec2", op, "--cli-input-json", "file:///dev/stdin"],
                Some(input.to_string().into_bytes()),
            )
            .await?
            .check(&format!("aws ec2 {op}"))?;
        // Some calls, such as modify-instance-attribute, print nothing.
        if out.stdout.iter().all(u8::is_ascii_whitespace) {
            return Ok(Value::Null);
        }
        json(&out)
    }

    /// The live instances tagged with `name` in this data plane.
    async fn find(&self, name: &str) -> Result<Vec<(Instance, Machine)>> {
        check_name(name)?;
        let name_filter = format!("Name=tag:Name,Values={name}");
        let dp_filter = format!(
            "Name=tag:{DATA_PLANE_TAG},Values={}",
            self.config.data_plane
        );
        let out = self
            .cli(
                &[
                    "ec2",
                    "describe-instances",
                    "--filters",
                    &name_filter,
                    &dp_filter,
                    "Name=instance-state-name,Values=pending,running,stopping,stopped",
                ],
                None,
            )
            .await?
            .check("aws ec2 describe-instances")?;
        Ok(instances(&json(&out)?))
    }

    /// One instance by id, whatever its tags, for checking a knock.
    pub async fn instance(&self, id: &str) -> Result<Option<Instance>> {
        if !id.starts_with("i-") || !id[2..].chars().all(|c| c.is_ascii_alphanumeric()) {
            return Err(CoreError::Invalid(format!("instance id {id:?}")));
        }
        let out = self
            .cli(&["ec2", "describe-instances", "--instance-ids", id], None)
            .await?;
        if !out.success() && out.stderr_str().contains("InvalidInstanceID") {
            return Ok(None);
        }
        let out = out.check("aws ec2 describe-instances")?;
        Ok(instances(&json(&out)?).into_iter().next().map(|(i, _)| i))
    }

    /// The user data a node boots with: whom to dial, and a fresh nonce.
    /// The user data a node reads: plain text. `run-instances` takes it
    /// as is (the CLI base64-encodes it), while `modify-instance-attribute`
    /// takes a blob, which the CLI wants base64-encoded in its JSON input.
    async fn user_data(&self, name: &str) -> Result<String> {
        let nonce = self.enrol.nonce(name).await?;
        Ok(format!(
            "#quark-node\nCORE={}\nNONCE={nonce}\n",
            self.config.core
        ))
    }

    fn instance_type(&self, cpus: Option<u32>) -> Option<String> {
        let (family, cpus) = (self.config.family.as_ref()?, cpus?);
        let size = match cpus {
            0..=2 => "large",
            3..=4 => "xlarge",
            5..=8 => "2xlarge",
            _ => "4xlarge",
        };
        Some(format!("{family}.{size}"))
    }

    async fn only(&self, name: &str) -> Result<Option<(Instance, Machine)>> {
        let mut found = self.find(name).await?;
        if found.len() > 1 {
            return Err(CoreError::Backend(format!(
                "{} EC2 instances are named {name} in data plane {}",
                found.len(),
                self.config.data_plane
            )));
        }
        Ok(found.pop())
    }
}

#[async_trait]
impl Backend for Ec2 {
    fn name(&self) -> &'static str {
        "ec2"
    }

    fn capabilities(&self) -> Capabilities {
        Capabilities {
            persistent_disk: true,
            hibernate: self.config.hibernate,
            fork: false,
            snapshot: false,
            ssh: false,
            max_lifetime: None,
            dials_in: true,
        }
    }

    async fn create(&self, spec: &MachineSpec) -> Result<Machine> {
        check_name(&spec.name)?;
        if self.only(&spec.name).await?.is_some() {
            return Err(CoreError::Invalid(format!(
                "EC2 machine {} exists",
                spec.name
            )));
        }
        let mut tags = vec![
            json!({"Key": "Name", "Value": spec.name}),
            json!({"Key": DATA_PLANE_TAG, "Value": self.config.data_plane}),
        ];
        for (k, v) in &self.config.tags {
            if k == "Name" || k.starts_with("quark:") {
                continue;
            }
            tags.push(json!({"Key": k, "Value": v}));
        }
        for (k, v) in &spec.labels {
            check_label(k)?;
            tags.push(json!({"Key": format!("{LABEL_PREFIX}{k}"), "Value": v}));
        }
        // $Latest: CloudFormation adds a version on every template change
        // and leaves the default at the first.
        let lt = if self.config.launch_template.starts_with("lt-") {
            json!({"LaunchTemplateId": self.config.launch_template, "Version": "$Latest"})
        } else {
            json!({"LaunchTemplateName": self.config.launch_template, "Version": "$Latest"})
        };
        let mut input = json!({
            "LaunchTemplate": lt,
            "MinCount": 1,
            "MaxCount": 1,
            "UserData": self.user_data(&spec.name).await?,
            "TagSpecifications": [
                {"ResourceType": "instance", "Tags": tags},
                {"ResourceType": "volume", "Tags": tags},
            ],
        });
        if let Some(t) = self.instance_type(spec.cpus) {
            input["InstanceType"] = json!(t);
        }
        if let Some(ami) = &spec.image {
            input["ImageId"] = json!(ami);
        }
        let v = self.call_with("run-instances", &input).await?;
        let made = v
            .get("Instances")
            .and_then(Value::as_array)
            .and_then(|a| a.first())
            .map(|i| machine(i).1)
            .ok_or_else(|| CoreError::Backend(format!("run-instances made no instance: {v}")))?;
        Ok(made)
    }

    async fn get(&self, name: &str) -> Result<Option<Machine>> {
        Ok(self.only(name).await?.map(|(_, m)| m))
    }

    async fn list(&self) -> Result<Vec<Machine>> {
        let dp_filter = format!(
            "Name=tag:{DATA_PLANE_TAG},Values={}",
            self.config.data_plane
        );
        let out = self
            .cli(
                &[
                    "ec2",
                    "describe-instances",
                    "--filters",
                    &dp_filter,
                    "Name=instance-state-name,Values=pending,running,stopping,stopped",
                ],
                None,
            )
            .await?
            .check("aws ec2 describe-instances")?;
        Ok(instances(&json(&out)?)
            .into_iter()
            .map(|(_, m)| m)
            .collect())
    }

    async fn wake(&self, name: &str) -> Result<()> {
        let (i, m) = self
            .only(name)
            .await?
            .ok_or_else(|| CoreError::NotFound(format!("EC2 machine {name}")))?;
        match i.state {
            MachineState::Running | MachineState::Starting => Ok(()),
            MachineState::Stopped
                if m.labels.get(STATE_LABEL).map(String::as_str) == Some("stopping") =>
            {
                Err(CoreError::Backend(format!(
                    "EC2 machine {name} is still stopping"
                )))
            }
            MachineState::Stopped => {
                // A stopped instance's user data can be changed: give it a
                // fresh nonce, since the last one was spent.
                let input = json!({
                    "InstanceId": i.id,
                    "UserData": {"Value": base64::engine::general_purpose::STANDARD
                        .encode(self.user_data(name).await?)},
                });
                self.call_with("modify-instance-attribute", &input).await?;
                self.cli(&["ec2", "start-instances", "--instance-ids", &i.id], None)
                    .await?
                    .check(&format!("aws ec2 start-instances {}", i.id))?;
                Ok(())
            }
            s => Err(CoreError::Invalid(format!(
                "EC2 machine {name} cannot be woken from {s:?}"
            ))),
        }
    }

    async fn hibernate(&self, name: &str) -> Result<()> {
        let (i, _) = self
            .only(name)
            .await?
            .ok_or_else(|| CoreError::NotFound(format!("EC2 machine {name}")))?;
        let mut args = vec!["ec2", "stop-instances", "--instance-ids", i.id.as_str()];
        if self.config.hibernate {
            args.push("--hibernate");
        }
        self.cli(&args, None)
            .await?
            .check(&format!("aws ec2 stop-instances {}", i.id))?;
        Ok(())
    }

    async fn destroy(&self, name: &str) -> Result<()> {
        let Some((i, _)) = self.only(name).await? else {
            return Ok(());
        };
        self.cli(
            &["ec2", "terminate-instances", "--instance-ids", &i.id],
            None,
        )
        .await?
        .check(&format!("aws ec2 terminate-instances {}", i.id))?;
        Ok(())
    }

    async fn carrier(&self, name: &str, _command: &[String]) -> Result<Cmd> {
        Err(CoreError::Invalid(format!(
            "EC2 machine {name} dials in; it has no carrier"
        )))
    }
}

/// The raw EC2 state, kept so `stopping` is told from `stopped`.
const STATE_LABEL: &str = "ec2:state";

/// Names go on command lines and into tag filters.
fn check_name(name: &str) -> Result<()> {
    let ok = !name.is_empty()
        && name.len() <= 63
        && !name.starts_with('-')
        && name
            .chars()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-');
    if ok {
        Ok(())
    } else {
        Err(CoreError::Invalid(format!("EC2 machine name {name:?}")))
    }
}

fn check_label(key: &str) -> Result<()> {
    let ok = !key.is_empty()
        && key.len() <= 100
        && key
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '/' | '-'));
    if ok {
        Ok(())
    } else {
        Err(CoreError::Invalid(format!("label key {key:?}")))
    }
}

fn json(out: &Output) -> Result<Value> {
    serde_json::from_slice(&out.stdout)
        .map_err(|e| CoreError::Backend(format!("aws printed something other than JSON: {e}")))
}

fn instances(v: &Value) -> Vec<(Instance, Machine)> {
    v.get("Reservations")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(|r| r.get("Instances").and_then(Value::as_array))
        .flatten()
        .map(machine)
        .collect()
}

fn machine(i: &Value) -> (Instance, Machine) {
    let s = |v: &Value, k: &str| v.get(k).and_then(Value::as_str).unwrap_or("").to_string();
    let tags: BTreeMap<String, String> = i
        .get("Tags")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .map(|t| (s(t, "Key"), s(t, "Value")))
        .collect();
    let raw = i.get("State").map(|st| s(st, "Name")).unwrap_or_default();
    let state = match raw.as_str() {
        "pending" => MachineState::Starting,
        "running" => MachineState::Running,
        "stopping" | "stopped" => MachineState::Stopped,
        "shutting-down" | "terminated" => MachineState::Destroyed,
        _ => MachineState::Unknown,
    };
    let cpu = i.get("CpuOptions");
    let n = |k: &str| {
        cpu.and_then(|c| c.get(k))
            .and_then(Value::as_u64)
            .unwrap_or(0)
    };
    let mut labels: BTreeMap<String, String> = tags
        .iter()
        .filter_map(|(k, v)| {
            k.strip_prefix(LABEL_PREFIX)
                .map(|k| (k.to_string(), v.clone()))
        })
        .collect();
    labels.insert(STATE_LABEL.into(), raw);
    let inst = Instance {
        id: s(i, "InstanceId"),
        name: tags.get("Name").cloned().unwrap_or_default(),
        data_plane: tags.get(DATA_PLANE_TAG).cloned().unwrap_or_default(),
        private_ip: i
            .get("PrivateIpAddress")
            .and_then(Value::as_str)
            .map(str::to_string),
        state,
    };
    let m = Machine {
        id: inst.id.clone(),
        name: inst.name.clone(),
        state,
        cpus: (n("CoreCount") * n("ThreadsPerCore").max(1)) as u32,
        memory_bytes: 0,
        disk_bytes: 0,
        labels,
    };
    (inst, m)
}

#[cfg(test)]
mod tests {
    use std::sync::Mutex as StdMutex;

    use quark_core::host::{Health, Runtime, RuntimeKind};
    use quark_core::HostId;

    use super::*;

    struct Fake {
        host: HostId,
        rules: Vec<(&'static str, Output)>,
        seen: StdMutex<Vec<Cmd>>,
    }

    fn ok(stdout: &str) -> Output {
        Output {
            code: Some(0),
            stdout: stdout.as_bytes().to_vec(),
            stderr: Vec::new(),
        }
    }

    #[async_trait]
    impl Runtime for Fake {
        fn kind(&self) -> RuntimeKind {
            RuntimeKind::Local
        }
        fn host(&self) -> &HostId {
            &self.host
        }
        async fn health(&self) -> Result<Health> {
            Ok(Health::Healthy)
        }
    }

    #[async_trait]
    impl Exec for Fake {
        async fn run(&self, cmd: &Cmd) -> Result<Output> {
            self.seen.lock().unwrap().push(cmd.clone());
            let line = cmd.argv.join(" ");
            self.rules
                .iter()
                .find(|(p, _)| line.contains(p))
                .map(|(_, o)| Ok(o.clone()))
                .unwrap_or_else(|| Err(CoreError::Backend(format!("unexpected: {line}"))))
        }
    }

    struct Nonces(StdMutex<Vec<String>>);

    #[async_trait]
    impl Enrol for Nonces {
        async fn nonce(&self, machine: &str) -> Result<String> {
            self.0.lock().unwrap().push(machine.into());
            Ok("secret-nonce".into())
        }
    }

    fn ec2(rules: Vec<(&'static str, Output)>) -> (Ec2, Arc<Fake>, Arc<Nonces>) {
        let fake = Arc::new(Fake {
            host: HostId::from("core"),
            rules,
            seen: StdMutex::default(),
        });
        let nonces = Arc::new(Nonces(StdMutex::default()));
        let e = Ec2::new(
            fake.clone(),
            nonces.clone(),
            Config {
                cli: "aws".into(),
                region: "us-west-2".into(),
                launch_template: "quark-node".into(),
                data_plane: "dp1".into(),
                core: "core.quark.internal:8444".into(),
                hibernate: false,
                family: Some("m7g".into()),
                tags: [
                    ("Service".into(), "quark".into()),
                    ("quark:x".into(), "no".into()),
                ]
                .into(),
            },
        );
        (e, fake, nonces)
    }

    fn described(state: &str) -> String {
        json!({"Reservations": [{"Instances": [{
            "InstanceId": "i-0abc",
            "State": {"Name": state},
            "PrivateIpAddress": "10.0.1.5",
            "CpuOptions": {"CoreCount": 2, "ThreadsPerCore": 1},
            "Tags": [
                {"Key": "Name", "Value": "w1"},
                {"Key": "quark:data-plane", "Value": "dp1"},
                {"Key": "quark:label:quark-host", "Value": "h1"},
            ],
        }]}]})
        .to_string()
    }

    #[tokio::test]
    async fn create_sends_user_data_on_stdin_with_tags() {
        let (e, fake, nonces) = ec2(vec![
            ("describe-instances", ok(r#"{"Reservations": []}"#)),
            (
                "run-instances",
                ok(r#"{"Instances": [{"InstanceId": "i-0abc", "State": {"Name": "pending"}}]}"#),
            ),
        ]);
        let mut labels = BTreeMap::new();
        labels.insert("quark-host".into(), "h1".into());
        let m = e
            .create(&MachineSpec {
                name: "w1".into(),
                image: None,
                cpus: Some(4),
                labels,
            })
            .await
            .unwrap();
        assert_eq!(m.id, "i-0abc");
        assert_eq!(m.state, MachineState::Starting);
        assert_eq!(*nonces.0.lock().unwrap(), vec!["w1".to_string()]);
        let seen = fake.seen.lock().unwrap();
        let run = seen
            .iter()
            .find(|c| c.argv.contains(&"run-instances".to_string()))
            .unwrap();
        let line = run.argv.join(" ");
        assert!(
            !line.contains("secret-nonce"),
            "the nonce must not be on the command line"
        );
        assert!(line.contains("--region us-west-2"));
        let input: Value = serde_json::from_slice(run.stdin.as_ref().unwrap()).unwrap();
        assert_eq!(input["InstanceType"], "m7g.xlarge");
        assert_eq!(input["LaunchTemplate"]["LaunchTemplateName"], "quark-node");
        // Plain text: the CLI encodes it once (sent encoded, a node would
        // read base64 back from the metadata service).
        let ud = input["UserData"].as_str().unwrap().as_bytes().to_vec();
        assert_eq!(
            String::from_utf8(ud).unwrap(),
            "#quark-node\nCORE=core.quark.internal:8444\nNONCE=secret-nonce\n"
        );
        let tags = input["TagSpecifications"][0]["Tags"].to_string();
        assert!(tags.contains(r#""Key":"quark:data-plane","Value":"dp1""#));
        assert!(tags.contains(r#""Key":"quark:label:quark-host","Value":"h1""#));
        assert!(tags.contains(r#""Key":"Service","Value":"quark""#));
        assert!(
            !tags.contains("quark:x"),
            "extra tags can't use quark's own keys"
        );
        let volume = input["TagSpecifications"][1]["Tags"].to_string();
        assert!(volume.contains(r#""Key":"Service","Value":"quark""#));
    }

    #[tokio::test]
    async fn get_reads_tags_state_and_size() {
        let (e, _, _) = ec2(vec![("describe-instances", ok(&described("running")))]);
        let m = e.get("w1").await.unwrap().unwrap();
        assert_eq!(m.state, MachineState::Running);
        assert_eq!(m.cpus, 2);
        assert_eq!(m.labels.get("quark-host").map(String::as_str), Some("h1"));
        let i = e.instance("i-0abc").await.unwrap().unwrap();
        assert_eq!(i.private_ip.as_deref(), Some("10.0.1.5"));
        assert_eq!(i.data_plane, "dp1");
        assert!(e.instance("i-0abc --foo").await.is_err());
    }

    #[tokio::test]
    async fn waking_a_stopped_node_gives_it_a_fresh_nonce_first() {
        let (e, fake, nonces) = ec2(vec![
            ("describe-instances", ok(&described("stopped"))),
            // The real CLI prints nothing for it.
            ("modify-instance-attribute", ok("")),
            ("start-instances", ok("{}")),
        ]);
        e.wake("w1").await.unwrap();
        assert_eq!(nonces.0.lock().unwrap().len(), 1);
        let lines: Vec<String> = fake
            .seen
            .lock()
            .unwrap()
            .iter()
            .map(|c| c.argv.join(" "))
            .collect();
        let modify = lines
            .iter()
            .position(|l| l.contains("modify-instance-attribute"))
            .unwrap();
        let start = lines
            .iter()
            .position(|l| l.contains("start-instances"))
            .unwrap();
        assert!(modify < start);
        let modify = fake
            .seen
            .lock()
            .unwrap()
            .iter()
            .find(|c| c.argv.contains(&"modify-instance-attribute".to_string()))
            .cloned()
            .unwrap();
        let input: Value = serde_json::from_slice(modify.stdin.as_ref().unwrap()).unwrap();
        let ud = base64::engine::general_purpose::STANDARD
            .decode(input["UserData"]["Value"].as_str().unwrap())
            .unwrap();
        assert!(String::from_utf8(ud)
            .unwrap()
            .starts_with("#quark-node\nCORE="));
    }

    #[tokio::test]
    async fn a_stopping_node_is_not_woken_yet_and_missing_destroy_is_fine() {
        let (e, _, _) = ec2(vec![("describe-instances", ok(&described("stopping")))]);
        assert!(matches!(e.wake("w1").await, Err(CoreError::Backend(_))));
        let (e, _, _) = ec2(vec![("describe-instances", ok(r#"{"Reservations": []}"#))]);
        e.destroy("w1").await.unwrap();
        assert!(e.get("w1").await.unwrap().is_none());
        assert!(e.carrier("w1", &["x".into()]).await.is_err());
        assert!(e.capabilities().dials_in);
    }
}
