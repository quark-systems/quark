//! A runtime whose commands run through a relay link.

use std::sync::Arc;

use async_trait::async_trait;
use quark_core::host::{Health, Runtime, RuntimeKind};
use quark_core::{HostId, Result};
use quark_runtime::{Cmd, Exec, Output};

use crate::Link;

/// A remote machine reached through a [`Link`].
pub struct RelayRuntime {
    host: HostId,
    kind: RuntimeKind,
    link: Arc<Link>,
}

impl RelayRuntime {
    /// `kind` is how the host registered: `Hosted` for a backend's machine,
    /// `Ssh` for one reached with `ssh` as the carrier.
    pub fn new(host: HostId, kind: RuntimeKind, link: Arc<Link>) -> Self {
        Self { host, kind, link }
    }

    pub fn link(&self) -> &Arc<Link> {
        &self.link
    }
}

#[async_trait]
impl Runtime for RelayRuntime {
    fn kind(&self) -> RuntimeKind {
        self.kind
    }

    fn host(&self) -> &HostId {
        &self.host
    }

    async fn health(&self) -> Result<Health> {
        Ok(if self.link.is_closed() {
            Health::Unreachable {
                reason: "the relay link is down".into(),
            }
        } else {
            Health::Healthy
        })
    }
}

#[async_trait]
impl Exec for RelayRuntime {
    async fn run(&self, cmd: &Cmd) -> Result<Output> {
        self.link.exec(cmd).await
    }
}
