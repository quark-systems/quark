//! The Quark Cluster that makes Quark Cloud's Clusters: workspace-gateway's
//! cluster API (deploy/k8s/services/workspace-gateway/clusters.go).

use std::time::Duration;

use anyhow::Context;

#[async_trait::async_trait]
pub trait Clusters: Send + Sync {
    /// Makes the Cluster (or finds it) and hands its core the registration
    /// code. Returns once the core is running.
    async fn provision(&self, data_plane: &str, registration_code: &str) -> anyhow::Result<()>;
    /// Takes the Cluster away; gone already is fine.
    async fn delete(&self, data_plane: &str) -> anyhow::Result<()>;
}

pub struct Gateway {
    url: String,
    token: String,
    http: reqwest::Client,
}

impl Gateway {
    pub fn new(url: &str, token: &str) -> anyhow::Result<Self> {
        Ok(Self {
            url: url.trim_end_matches('/').to_string(),
            token: token.to_string(),
            // A cold boot, sqlite migrations and the first resume can take minutes.
            http: reqwest::Client::builder()
                .timeout(Duration::from_secs(300))
                .build()?,
        })
    }

    fn at(&self, data_plane: &str) -> String {
        format!("{}/_clusters/{data_plane}", self.url)
    }
}

#[async_trait::async_trait]
impl Clusters for Gateway {
    async fn provision(&self, data_plane: &str, registration_code: &str) -> anyhow::Result<()> {
        let res = self
            .http
            .put(self.at(data_plane))
            .bearer_auth(&self.token)
            .json(&serde_json::json!({"registration_code": registration_code}))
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
            .context("reaching the Quark Cluster")?;
        let status = res.status();
        if !status.is_success() && status != reqwest::StatusCode::NOT_FOUND {
            anyhow::bail!("the Quark Cluster answered {status}");
        }
        Ok(())
    }
}
