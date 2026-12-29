//! The Quark Cluster that makes Quark Cloud's Clusters: workspace-gateway's
//! cluster API (deploy/k8s/services/workspace-gateway/clusters.go).

use std::time::Duration;

use anyhow::Context;
use sha2::{Digest, Sha256};

#[async_trait::async_trait]
pub trait Clusters: Send + Sync {
    /// Makes the Cluster of `org` (or finds it), owned by the person
    /// `owner`, and hands its core the registration code. Returns once the
    /// core is running.
    async fn provision(
        &self,
        data_plane: &str,
        org: &str,
        owner: Option<&str>,
        registration_code: &str,
    ) -> anyhow::Result<()>;
    /// Takes the Cluster away. Only the Quark Cluster confirming it is
    /// gone (204) counts: a Cluster still busy, a failed step, or no
    /// answer at all is an error, and the Cluster stays `deleting`.
    async fn delete(&self, data_plane: &str) -> anyhow::Result<()>;
    /// Whether `token` is the Quark Cluster's own (the cluster API token, which
    /// its credential provider also presents to take GitHub tokens).
    fn is_cluster(&self, token: &str) -> bool;
    /// Whether the Quark Cluster adds GitHub tokens to its Clusters' requests
    /// at its egress, so their cores are given only a placeholder.
    fn github_at_egress(&self) -> bool;
    /// Gives `org` the agent key for `kind` (`None` takes it away) at the
    /// Quark Cluster's edge, and its Clusters `clusters` the rules that use
    /// it. Quark Cloud keeps none of the key.
    async fn set_org_agent(
        &self,
        org: &str,
        kind: &str,
        key: Option<&str>,
        clusters: &[String],
    ) -> anyhow::Result<()>;
    /// Gives the person `user` their own agent sign-in for `kind` (`None`
    /// takes it away) at the Quark Cluster's edge, and the runtimes they own
    /// (`clusters`) the rules that use it. Quark Cloud keeps none of the key.
    async fn set_person_agent(
        &self,
        _user: &str,
        _kind: &str,
        _key: Option<&str>,
        _clusters: &[String],
    ) -> anyhow::Result<()> {
        anyhow::bail!("this Quark Cluster keeps no one's agents")
    }
    /// Gives the person `user` their GitHub App user token at the Quark
    /// Cluster's edge, which adds it to the GitHub requests of the runtimes
    /// they own and refreshes it. Quark Cloud keeps none of it.
    async fn set_person_github(
        &self,
        _user: &str,
        _token: &crate::idp::GitHubUserToken,
    ) -> anyhow::Result<()> {
        Ok(())
    }
    /// The AWS role orgs' roles must trust, when the Quark Cluster can
    /// assume them.
    fn aws_principal(&self) -> Option<String> {
        None
    }

    /// Whether org admins may add roles in the Quark Cluster's own AWS
    /// account (under /quark-agents/, guarded at its edge).
    fn aws_own_account_roles(&self) -> bool {
        false
    }

    /// The AWS region a Project's agents default to in `account`: the Quark
    /// Cluster's own region in its own account, the deployment's default
    /// region in any other. A Project may choose another.
    fn aws_default_region(&self, _account: &str) -> Option<String> {
        None
    }

    /// Assumes an org's AWS role with the Quark Cluster's own identity.
    async fn assume_role(
        &self,
        _role_arn: &str,
        _external_id: &str,
        _session: &str,
        _pass_roles: &[String],
    ) -> anyhow::Result<Assumed> {
        anyhow::bail!("this Quark Cluster assumes no AWS roles")
    }

    /// Turns `org`'s issue tracker `kind` on at `host` (`None`: off) at the
    /// Quark Cluster's edge: its runtimes `clusters` add their owners' own
    /// sign-ins to requests to that host.
    async fn set_org_tracker(
        &self,
        _org: &str,
        _kind: &str,
        _host: Option<&str>,
        _clusters: &[String],
    ) -> anyhow::Result<()> {
        anyhow::bail!("this Quark Cluster keeps no trackers")
    }
    /// Stops adding `user`'s own sign-ins to `clusters`' requests: they no
    /// longer belong to the runtimes' org.
    async fn release_runtimes(&self, _user: &str, _clusters: &[String]) -> anyhow::Result<()> {
        Ok(())
    }
    /// `user` rejoined the org of `clusters`, the runtimes they kept: their
    /// sign-ins go into them again.
    async fn reclaim_runtimes(&self, _user: &str, _clusters: &[String]) -> anyhow::Result<()> {
        Ok(())
    }
    /// Passes a core's call about its Cluster's worker hosts to the Quark
    /// Cluster: `method` on `/_clusters/<dp>/machines<path>`. Returns the
    /// Quark Cluster's status and JSON body (`null` for none).
    async fn machines(
        &self,
        _data_plane: &str,
        _method: &str,
        _path: &str,
        _body: Option<serde_json::Value>,
    ) -> anyhow::Result<(u16, serde_json::Value)> {
        anyhow::bail!("this Quark Cluster runs no worker hosts")
    }
    /// Passes a call about a Cluster's custom secrets (src/secrets.rs) to the
    /// Quark Cluster: `method` on `/_clusters/<dp><path>`, where `path` is
    /// `/secret-policy` or `/projects/<project>/secrets[/<id>]`. Returns the
    /// Quark Cluster's status and JSON body (`null` for none).
    async fn secrets(
        &self,
        _data_plane: &str,
        _method: &str,
        _path: &str,
        _body: Option<serde_json::Value>,
    ) -> anyhow::Result<(u16, serde_json::Value)> {
        anyhow::bail!("this Quark Cluster keeps no project secrets")
    }
    /// The Cluster's core as the Quark Cluster sees it, or `None` when it has
    /// no such Cluster.
    async fn state(&self, _data_plane: &str) -> anyhow::Result<Option<ClusterState>> {
        anyhow::bail!("this Quark Cluster reports no state")
    }
    /// Asks the Quark Cluster to do `action` to the Cluster: `suspend` (put it
    /// to sleep) or `upgrade` (move it to the newest image).
    async fn act(&self, _data_plane: &str, _action: ClusterAction) -> anyhow::Result<()> {
        anyhow::bail!("this Quark Cluster can't do that")
    }
    /// The Quark Cluster's nodes and what runs on them, from its metrics
    /// (workspace-gateway fleet.go): GET `/_fleet` with `query` (`""` for
    /// now, `history?node=…&window=…` for a chart). Returns its status and
    /// JSON body.
    async fn fleet(&self, _query: &str) -> anyhow::Result<(u16, serde_json::Value)> {
        anyhow::bail!("this Quark Cluster reports no fleet")
    }
    /// The nodes runtimes wake on, and which take no new wakes
    /// (workspace-gateway nodes.go): `method` on `/_nodes<path>`. Returns
    /// its status and JSON body.
    async fn nodes(
        &self,
        _method: &str,
        _path: &str,
        _body: Option<serde_json::Value>,
    ) -> anyhow::Result<(u16, serde_json::Value)> {
        anyhow::bail!("this Quark Cluster can't hold nodes")
    }
    /// Gives a runtime `gib` GiB of memory, 0 for the default; one that is up
    /// restarts. Returns the Quark Cluster's status and JSON body.
    async fn set_memory(
        &self,
        _data_plane: &str,
        _gib: u32,
    ) -> anyhow::Result<(u16, serde_json::Value)> {
        anyhow::bail!("this Quark Cluster can't change a runtime's memory")
    }
}

/// A runtime's worker host as the Quark Cluster knows it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Machine {
    pub name: String,
    /// Substrate's word: `running`, `suspended` (asleep), `crashed`, …
    pub state: String,
    /// The node it runs on; none while asleep.
    pub node: Option<String>,
}

/// The runtime's worker hosts now; `None` when the Quark Cluster didn't say.
pub async fn machines_of(c: &dyn Clusters, data_plane: &str) -> Option<Vec<Machine>> {
    let Ok((200, v)) = c.machines(data_plane, "GET", "", None).await else {
        return None;
    };
    let word = |m: &serde_json::Value, k: &str| m[k].as_str().unwrap_or_default().to_string();
    Some(
        v.as_array()?
            .iter()
            .map(|m| Machine {
                name: word(m, "name"),
                state: word(m, "state"),
                node: m["node"].as_str().map(str::to_string),
            })
            .collect(),
    )
}

/// What the Quark Cluster says about a Cluster's core.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize)]
pub struct ClusterState {
    /// `running`, `suspended` (asleep), …
    pub state: String,
    /// Whether it runs the newest image; `None` when that can't be told.
    pub current: Option<bool>,
    /// Why its last wake failed, within the last minute (a full Quark Cluster).
    #[serde(default)]
    pub wake_error: Option<String>,
    /// When the wakes that keep failing began (RFC 3339).
    #[serde(default)]
    pub wake_error_since: Option<String>,
    /// The node it runs on; none while asleep.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub node: Option<String>,
    /// How much memory it is given; none from a Quark Cluster that can't
    /// change it for one runtime.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub memory: Option<CoreMemory>,
}

/// A runtime's memory, in GiB (workspace-gateway core_memory.go).
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct CoreMemory {
    pub gib: u32,
    /// What a runtime nobody changed has.
    pub default_gib: u32,
    pub max_gib: u32,
}

/// The Quark Cluster has no room to wake a runtime: others are awake.
#[derive(Debug)]
pub struct NoRoom;

impl std::fmt::Display for NoRoom {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("the Quark Cluster has no room for it")
    }
}

impl std::error::Error for NoRoom {}

/// Why the Quark Cluster did not confirm a Cluster is gone. The Cluster
/// stays `deleting` and Quark Cloud asks again; the reason is for the
/// logs, never for the person.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DeleteError {
    /// An upgrade or a memory change is running (409 `busy`): ask again
    /// later; the gateway goes on by itself once it has marked the Cluster.
    Busy,
    /// A step failed (502 `delete_failed`): ask again.
    Failed,
    /// No answer, or an answer that is none of the above: ask again.
    Unreachable,
}

impl std::fmt::Display for DeleteError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            DeleteError::Busy => "the Quark Cluster is busy",
            DeleteError::Failed => "deleting the Cluster failed",
            DeleteError::Unreachable => "the Quark Cluster didn't answer",
        })
    }
}

impl std::error::Error for DeleteError {}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ClusterAction {
    Suspend,
    Upgrade,
    /// Start waking it now, without waiting for it.
    Wake,
}

impl ClusterAction {
    fn path(self) -> &'static str {
        match self {
            ClusterAction::Suspend => "suspend",
            ClusterAction::Upgrade => "upgrade",
            ClusterAction::Wake => "wake",
        }
    }
}

pub struct Gateway {
    url: String,
    token: String,
    github_egress: bool,
    http: reqwest::Client,
    /// The AWS role orgs' roles trust: the one the Quark Cluster's edge
    /// runs as. None: orgs can't add AWS accounts.
    aws_principal: Option<String>,
    /// Org admins may add roles under /quark-agents/ in the Quark
    /// Cluster's own AWS account; its edge guards every such session.
    aws_own_account_roles: bool,
    /// The region the Quark Cluster runs in, agents' default in its own
    /// account.
    aws_region: Option<String>,
    /// Agents' default region in other accounts; the Cluster's own when
    /// unset.
    aws_other_region: Option<String>,
}

impl Gateway {
    /// `method` on `/_clusters/<dp><path>`: the Quark Cluster's status and JSON body (`null` for none).
    async fn call(
        &self,
        data_plane: &str,
        method: &str,
        path: &str,
        body: Option<serde_json::Value>,
    ) -> anyhow::Result<(u16, serde_json::Value)> {
        self.send(method, format!("{}{path}", self.at(data_plane)), body)
            .await
    }

    async fn send(
        &self,
        method: &str,
        url: String,
        body: Option<serde_json::Value>,
    ) -> anyhow::Result<(u16, serde_json::Value)> {
        let method = reqwest::Method::from_bytes(method.as_bytes())?;
        let mut req = self.http.request(method, url).bearer_auth(&self.token);
        if let Some(b) = body {
            req = req.json(&b);
        }
        let res = req.send().await.context("reaching the Quark Cluster")?;
        let status = res.status().as_u16();
        let text = res.text().await.unwrap_or_default();
        let body = if text.trim().is_empty() {
            serde_json::Value::Null
        } else {
            serde_json::from_str(&text).unwrap_or(serde_json::Value::String(text))
        };
        Ok((status, body))
    }

    pub fn new(url: &str, token: &str, github_egress: bool) -> anyhow::Result<Self> {
        Ok(Self {
            url: url.trim_end_matches('/').to_string(),
            token: token.to_string(),
            github_egress,
            // A cold boot, sqlite migrations and the first resume can take minutes.
            http: reqwest::Client::builder()
                .timeout(Duration::from_secs(300))
                .build()?,
            aws_principal: None,
            aws_own_account_roles: false,
            aws_region: None,
            aws_other_region: None,
        })
    }

    /// The Quark Cluster's own AWS region, and the default region for
    /// agents in other accounts (the Cluster's own when unset).
    pub fn with_aws_regions(mut self, region: Option<String>, others: Option<String>) -> Self {
        let set = |r: Option<String>| r.map(|r| r.trim().to_string()).filter(|r| !r.is_empty());
        self.aws_region = set(region);
        self.aws_other_region = set(others);
        self
    }

    /// Roles in the Quark Cluster's own AWS account (its edge has the guard).
    pub fn with_aws_own_account_roles(mut self, on: bool) -> Self {
        self.aws_own_account_roles = on;
        self
    }

    /// The AWS role the Quark Cluster's edge assumes orgs' roles as.
    pub fn with_aws_principal(mut self, arn: Option<String>) -> Self {
        self.aws_principal = arn.filter(|a| !a.is_empty());
        self
    }

    fn at(&self, data_plane: &str) -> String {
        format!("{}/_clusters/{data_plane}", self.url)
    }

    /// Tells the Quark Cluster which of `user`'s runtimes their sign-ins go
    /// into: PUT gives `clusters` back to them, DELETE releases them.
    async fn person_clusters(
        &self,
        method: reqwest::Method,
        user: &str,
        clusters: &[String],
    ) -> anyhow::Result<()> {
        let res = self
            .http
            .request(method, format!("{}/_people/{user}/clusters", self.url))
            .json(&serde_json::json!({"clusters": clusters}))
            .bearer_auth(&self.token)
            .send()
            .await
            .context("reaching the Quark Cluster")?;
        let status = res.status();
        if !status.is_success() {
            anyhow::bail!("the Quark Cluster answered {status}");
        }
        Ok(())
    }
}

#[async_trait::async_trait]
impl Clusters for Gateway {
    async fn provision(
        &self,
        data_plane: &str,
        org: &str,
        owner: Option<&str>,
        registration_code: &str,
    ) -> anyhow::Result<()> {
        let res = self
            .http
            .put(self.at(data_plane))
            .bearer_auth(&self.token)
            .json(&serde_json::json!({"registration_code": registration_code, "org": org, "owner": owner.unwrap_or_default()}))
            .send()
            .await
            .context("reaching the Quark Cluster")?;
        let status = res.status();
        if !status.is_success() {
            anyhow::bail!(
                "the Quark Cluster answered {status}: {}",
                res.text().await.unwrap_or_default()
            );
        }
        Ok(())
    }

    async fn delete(&self, data_plane: &str) -> anyhow::Result<()> {
        let res = self
            .http
            .delete(self.at(data_plane))
            .bearer_auth(&self.token)
            .send()
            .await
            .map_err(|_| anyhow::Error::new(DeleteError::Unreachable))?;
        match res.status() {
            reqwest::StatusCode::NO_CONTENT => Ok(()),
            reqwest::StatusCode::CONFLICT => Err(anyhow::Error::new(DeleteError::Busy)),
            reqwest::StatusCode::BAD_GATEWAY => Err(anyhow::Error::new(DeleteError::Failed)),
            _ => Err(anyhow::Error::new(DeleteError::Unreachable)),
        }
    }

    async fn state(&self, data_plane: &str) -> anyhow::Result<Option<ClusterState>> {
        let res = self
            .http
            .get(self.at(data_plane))
            .bearer_auth(&self.token)
            .timeout(Duration::from_secs(5))
            .send()
            .await
            .context("reaching the Quark Cluster")?;
        let status = res.status();
        if status == reqwest::StatusCode::NOT_FOUND {
            return Ok(None);
        }
        if !status.is_success() {
            anyhow::bail!("the Quark Cluster answered {status}");
        }
        let v: serde_json::Value = res.json().await.context("reading the Cluster's state")?;
        Ok(v["state"].as_str().map(|s| ClusterState {
            state: s.to_string(),
            current: v["current"].as_bool(),
            wake_error: v["wake_error"].as_str().map(str::to_string),
            wake_error_since: v["wake_error_since"].as_str().map(str::to_string),
            node: v["node"].as_str().map(str::to_string),
            memory: serde_json::from_value(v["memory"].clone()).ok(),
        }))
    }

    async fn act(&self, data_plane: &str, action: ClusterAction) -> anyhow::Result<()> {
        let res = self
            .http
            .post(format!("{}/{}", self.at(data_plane), action.path()))
            .bearer_auth(&self.token)
            .send()
            .await
            .context("reaching the Quark Cluster")?;
        let status = res.status();
        if !status.is_success() {
            let v: serde_json::Value = res.json().await.unwrap_or_default();
            if v["error"]["code"] == "no_room" {
                return Err(NoRoom.into());
            }
            let why = v["error"]["message"].as_str().unwrap_or("");
            anyhow::bail!("the Quark Cluster answered {status}: {why}");
        }
        Ok(())
    }

    fn is_cluster(&self, token: &str) -> bool {
        // Compared as digests, so the time taken says nothing about the token.
        Sha256::digest(token.as_bytes()) == Sha256::digest(self.token.as_bytes())
    }

    fn github_at_egress(&self) -> bool {
        self.github_egress
    }

    async fn set_org_agent(
        &self,
        org: &str,
        kind: &str,
        key: Option<&str>,
        clusters: &[String],
    ) -> anyhow::Result<()> {
        let url = format!("{}/_orgs/{org}/agents/{kind}", self.url);
        let req = match key {
            Some(key) => self
                .http
                .put(url)
                .json(&serde_json::json!({"key": key, "clusters": clusters})),
            None => self
                .http
                .delete(url)
                .json(&serde_json::json!({"clusters": clusters})),
        };
        let res = req
            .bearer_auth(&self.token)
            .send()
            .await
            .context("reaching the Quark Cluster")?;
        let status = res.status();
        if !status.is_success() {
            // Never the body: the request carried the key.
            anyhow::bail!("the Quark Cluster answered {status}");
        }
        Ok(())
    }

    async fn set_person_agent(
        &self,
        user: &str,
        kind: &str,
        key: Option<&str>,
        clusters: &[String],
    ) -> anyhow::Result<()> {
        let url = format!("{}/_people/{user}/agents/{kind}", self.url);
        let req = match key {
            Some(key) => self
                .http
                .put(url)
                .json(&serde_json::json!({"key": key, "clusters": clusters})),
            None => self
                .http
                .delete(url)
                .json(&serde_json::json!({"clusters": clusters})),
        };
        let res = req
            .bearer_auth(&self.token)
            .send()
            .await
            .context("reaching the Quark Cluster")?;
        let status = res.status();
        if !status.is_success() {
            // Never the body: the request carried the key.
            anyhow::bail!("the Quark Cluster answered {status}");
        }
        Ok(())
    }

    async fn set_person_github(
        &self,
        user: &str,
        t: &crate::idp::GitHubUserToken,
    ) -> anyhow::Result<()> {
        let res = self
            .http
            .put(format!("{}/_people/{user}/github", self.url))
            .bearer_auth(&self.token)
            .json(&serde_json::json!({
                "login": t.login, "id": t.id,
                "access_token": t.access_token, "refresh_token": t.refresh_token,
                "expires_in": t.expires_in, "refresh_token_expires_in": t.refresh_token_expires_in,
            }))
            .send()
            .await
            .context("reaching the Quark Cluster")?;
        let status = res.status();
        if !status.is_success() {
            // Never the body: the request carried the tokens.
            anyhow::bail!("the Quark Cluster answered {status}");
        }
        Ok(())
    }

    fn aws_principal(&self) -> Option<String> {
        self.aws_principal.clone()
    }

    fn aws_own_account_roles(&self) -> bool {
        self.aws_principal.is_some() && self.aws_own_account_roles
    }

    fn aws_default_region(&self, account: &str) -> Option<String> {
        let own = self
            .aws_principal
            .as_deref()
            .and_then(|p| p.split(':').nth(4))
            .is_some_and(|a| a == account);
        if own {
            self.aws_region.clone()
        } else {
            self.aws_other_region
                .clone()
                .or_else(|| self.aws_region.clone())
        }
    }

    async fn assume_role(
        &self,
        role_arn: &str,
        external_id: &str,
        session: &str,
        pass_roles: &[String],
    ) -> anyhow::Result<Assumed> {
        let res = self
            .http
            .post(format!("{}/_aws/assume", self.url))
            .bearer_auth(&self.token)
            .json(
                &serde_json::json!({"role_arn": role_arn, "external_id": external_id,
                "session": session, "seconds": 3600, "pass_roles": pass_roles}),
            )
            .send()
            .await
            .context("reaching the Quark Cluster")?;
        match res.status() {
            s if s.is_success() => Ok(Assumed::Credentials(res.json().await?)),
            reqwest::StatusCode::UNPROCESSABLE_ENTITY => Ok(Assumed::Refused),
            s => anyhow::bail!("the Quark Cluster answered {s}"),
        }
    }

    async fn set_org_tracker(
        &self,
        org: &str,
        kind: &str,
        host: Option<&str>,
        clusters: &[String],
    ) -> anyhow::Result<()> {
        let url = format!("{}/_orgs/{org}/trackers/{kind}", self.url);
        let req = match host {
            Some(host) => self
                .http
                .put(url)
                .json(&serde_json::json!({"host": host, "clusters": clusters})),
            None => self
                .http
                .delete(url)
                .json(&serde_json::json!({"clusters": clusters})),
        };
        let res = req
            .bearer_auth(&self.token)
            .send()
            .await
            .context("reaching the Quark Cluster")?;
        let status = res.status();
        if !status.is_success() {
            anyhow::bail!("the Quark Cluster answered {status}");
        }
        Ok(())
    }

    async fn release_runtimes(&self, user: &str, clusters: &[String]) -> anyhow::Result<()> {
        self.person_clusters(reqwest::Method::DELETE, user, clusters)
            .await
    }

    async fn reclaim_runtimes(&self, user: &str, clusters: &[String]) -> anyhow::Result<()> {
        self.person_clusters(reqwest::Method::PUT, user, clusters)
            .await
    }

    async fn machines(
        &self,
        data_plane: &str,
        method: &str,
        path: &str,
        body: Option<serde_json::Value>,
    ) -> anyhow::Result<(u16, serde_json::Value)> {
        self.call(data_plane, method, &format!("/machines{path}"), body)
            .await
    }

    async fn secrets(
        &self,
        data_plane: &str,
        method: &str,
        path: &str,
        body: Option<serde_json::Value>,
    ) -> anyhow::Result<(u16, serde_json::Value)> {
        self.call(data_plane, method, path, body).await
    }

    async fn fleet(&self, query: &str) -> anyhow::Result<(u16, serde_json::Value)> {
        let url = if query.is_empty() {
            format!("{}/_fleet", self.url)
        } else {
            format!("{}/_fleet/{query}", self.url)
        };
        let res = self
            .http
            .get(url)
            .bearer_auth(&self.token)
            .timeout(Duration::from_secs(12))
            .send()
            .await
            .context("reaching the Quark Cluster")?;
        let status = res.status().as_u16();
        let body = res.json().await.unwrap_or(serde_json::Value::Null);
        Ok((status, body))
    }

    async fn nodes(
        &self,
        method: &str,
        path: &str,
        body: Option<serde_json::Value>,
    ) -> anyhow::Result<(u16, serde_json::Value)> {
        let url = format!("{}/_nodes{path}", self.url);
        tokio::time::timeout(Duration::from_secs(12), self.send(method, url, body))
            .await
            .context("the Quark Cluster took too long")?
    }

    async fn set_memory(
        &self,
        data_plane: &str,
        gib: u32,
    ) -> anyhow::Result<(u16, serde_json::Value)> {
        let url = format!("{}/memory", self.at(data_plane));
        let body = serde_json::json!({ "gib": gib });
        tokio::time::timeout(Duration::from_secs(12), self.send("PUT", url, Some(body)))
            .await
            .context("the Quark Cluster took too long")?
    }
}

/// What AWS said when the Quark Cluster assumed an org's role.
#[derive(Debug, Clone, PartialEq)]
pub enum Assumed {
    /// The container-credentials answer: `AccessKeyId`, `SecretAccessKey`,
    /// `Token`, `Expiration`.
    Credentials(serde_json::Value),
    /// AWS refused: the role doesn't trust Quark, or not with the org's
    /// external id.
    Refused,
}

#[cfg(test)]
mod delete_tests {
    use super::*;
    use std::net::SocketAddr;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    /// A gateway that answers once with `status`, then hangs up.
    async fn stub(status: u16) -> SocketAddr {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move {
            let (mut sock, _) = listener.accept().await.unwrap();
            let mut buf = [0u8; 1024];
            let _ = sock.read(&mut buf).await;
            let body = "";
            let resp = format!(
                "HTTP/1.1 {status} X\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{body}",
                body.len()
            );
            let _ = sock.write_all(resp.as_bytes()).await;
        });
        addr
    }

    async fn delete_against(status: u16) -> Result<(), DeleteError> {
        let addr = stub(status).await;
        let gw = Gateway::new(&format!("http://{addr}"), "t", false).unwrap();
        gw.delete("dp_1")
            .await
            .map_err(|e| *e.downcast_ref::<DeleteError>().expect("a DeleteError"))
    }

    #[tokio::test]
    async fn only_204_counts_as_gone() {
        assert!(delete_against(204).await.is_ok());
        assert_eq!(delete_against(409).await, Err(DeleteError::Busy));
        assert_eq!(delete_against(502).await, Err(DeleteError::Failed));
        // A 404 is no longer "gone already": the Cluster stays deleting.
        assert_eq!(delete_against(404).await, Err(DeleteError::Unreachable));
        assert_eq!(delete_against(500).await, Err(DeleteError::Unreachable));
    }

    #[tokio::test]
    async fn no_answer_is_unreachable() {
        // Nothing listening: the connect itself fails.
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        drop(listener);
        let gw = Gateway::new(&format!("http://{addr}"), "t", false).unwrap();
        let e = gw.delete("dp_1").await.unwrap_err();
        assert_eq!(
            e.downcast_ref::<DeleteError>(),
            Some(&DeleteError::Unreachable)
        );
    }
}

#[cfg(test)]
mod region_tests {
    use super::*;

    #[test]
    fn agents_default_to_the_clusters_region_in_its_account_and_the_deployments_elsewhere() {
        let g = Gateway::new("http://gw", "t", false)
            .unwrap()
            .with_aws_principal(Some("arn:aws:iam::210987654321:role/gw".into()))
            .with_aws_regions(Some("us-west-2".into()), Some("us-east-1".into()));
        assert_eq!(
            g.aws_default_region("210987654321").as_deref(),
            Some("us-west-2")
        );
        assert_eq!(
            g.aws_default_region("302010090807").as_deref(),
            Some("us-east-1")
        );
        let g = Gateway::new("http://gw", "t", false)
            .unwrap()
            .with_aws_principal(Some("arn:aws:iam::210987654321:role/gw".into()))
            .with_aws_regions(Some("us-west-2".into()), Some(" ".into()));
        assert_eq!(
            g.aws_default_region("302010090807").as_deref(),
            Some("us-west-2")
        );
        let none = Gateway::new("http://gw", "t", false).unwrap();
        assert_eq!(none.aws_default_region("302010090807"), None);
    }
}
