//! Harnesses described by `quark-harness` manifests. The built-in manifests
//! record what firstmate's verified adapters do, so a launch delegates to
//! the engine's spawn under the manifest's engine name.

use std::path::{Path, PathBuf};
use std::sync::Arc;

use async_trait::async_trait;
use quark_core::harness::HarnessManifest;
use quark_harness::ManifestRegistry;
use quark_systems::{
    AgentConfig, AgentRole, Effort, HarnessAuth, HarnessModelList, HarnessModelOption,
    HarnessModels, ModelSelection, ModelSource,
};

use super::{
    Account, Detection, Harness, HostEnv, Keys, LaunchError, LaunchPlan, ModelAccount,
    SignalSource, Signals, TranscriptFormat, TranscriptSource,
};

/// Every built-in harness, in display order.
pub fn all() -> Vec<Arc<dyn Harness>> {
    from_manifests(&ManifestRegistry::builtin())
}

/// One harness per manifest in `reg`, in its order.
pub fn from_manifests(reg: &ManifestRegistry) -> Vec<Arc<dyn Harness>> {
    reg.all()
        .iter()
        .map(|m| Arc::new(ManifestHarness::new(m.clone())) as Arc<dyn Harness>)
        .collect()
}

/// A harness read from its manifest. The enum views quarkd's API uses are
/// computed once.
#[derive(Debug, Clone)]
pub struct ManifestHarness {
    m: Arc<HarnessManifest>,
    roles: Vec<AgentRole>,
    efforts: Vec<Effort>,
    selection: ModelSelection,
    signals: Signals,
    transcript: Option<TranscriptFormat>,
}

fn signal_source(s: &str) -> SignalSource {
    match s {
        "hooks" => SignalSource::Hooks,
        "extension" => SignalSource::Extension,
        "transcript" => SignalSource::SessionLog,
        _ => SignalSource::Screen,
    }
}

impl ManifestHarness {
    pub fn new(m: Arc<HarnessManifest>) -> Self {
        let roles = m
            .roles
            .iter()
            .filter_map(|r| match r.as_str() {
                "coordinator" => Some(AgentRole::Coordinator),
                "worker" => Some(AgentRole::Worker),
                _ => None,
            })
            .collect();
        let efforts = m.efforts.iter().filter_map(|e| Effort::parse(e)).collect();
        let selection = match m.models.selection.as_str() {
            "provider_qualified" => ModelSelection::ProviderQualified,
            "automatic" | "none" => ModelSelection::Automatic,
            _ => ModelSelection::FreeForm,
        };
        let busy = signal_source(&m.turn_signals.busy);
        let turn_end = signal_source(&m.turn_signals.turn_end);
        let signals = Signals {
            busy,
            turn_end,
            summary: m.turn_signals.summary.clone().unwrap_or_else(|| {
                format!("{} / {}", m.turn_signals.busy, m.turn_signals.turn_end)
            }),
        };
        let transcript = m.transcript.as_ref().and_then(|t| match t.format.as_str() {
            "claude-jsonl" => Some(TranscriptFormat::ClaudeJsonl),
            "codex-rollout" => Some(TranscriptFormat::CodexRollout),
            "pi-session" => Some(TranscriptFormat::PiSession),
            "opencode-db" => Some(TranscriptFormat::OpencodeDb),
            _ => None,
        });
        Self {
            m,
            roles,
            efforts,
            selection,
            signals,
            transcript,
        }
    }

    pub fn manifest(&self) -> &HarnessManifest {
        &self.m
    }

    fn config_dir(&self, env: &HostEnv, account: &Account) -> Option<PathBuf> {
        quark_harness::config_dir(&self.m, env, account.config_dir.as_deref())
    }
}

#[async_trait]
impl Harness for ManifestHarness {
    fn id(&self) -> &str {
        &self.m.id
    }

    fn name(&self) -> &str {
        &self.m.name
    }

    fn engine_name(&self) -> &str {
        quark_harness::engine_name(&self.m)
    }

    fn roles(&self) -> &[AgentRole] {
        &self.roles
    }

    fn consents(&self) -> &[quark_core::harness::Consent] {
        &self.m.launch.consents
    }

    async fn detect(&self, env: &HostEnv) -> Detection {
        let Some(path) = quark_harness::resolve_bin(&self.m, env) else {
            return Detection::default();
        };
        let version = quark_harness::probe_version(&path, &self.m.detect.version_args).await;
        Detection {
            path: Some(path),
            version,
        }
    }

    fn install_hint(&self) -> &str {
        self.m.detect.install_hint.as_deref().unwrap_or("")
    }

    fn models(&self) -> HarnessModels {
        HarnessModels {
            selection: self.selection,
            discovery: self.m.models.discovery.clone(),
        }
    }

    async fn model_list(&self, accounts: &[ModelAccount]) -> HarnessModelList {
        let mut models: Vec<HarnessModelOption> = Vec::new();
        let mut error = None;
        let mut default = self.m.models.default.clone();
        if self.selection != ModelSelection::Automatic {
            let this_computer = [ModelAccount {
                label: String::new(),
                env: Vec::new(),
            }];
            let readers = if accounts.is_empty() {
                &this_computer[..]
            } else {
                accounts
            };
            // Each account's catalog at once; one that hangs holds up only its own.
            let reads = futures_util::future::join_all(readers.iter().map(|a| {
                quark_harness::catalog::offered(&self.m, &a.env, quark_harness::catalog::TIMEOUT)
            }))
            .await;
            let mut answered = 0usize;
            for (a, read) in readers.iter().zip(reads) {
                match read {
                    None => break,
                    Some(Ok(offered)) => {
                        answered += 1;
                        default = default.or(offered.default);
                        for id in offered.ids {
                            match models.iter_mut().find(|o| o.id == id) {
                                Some(o) => o.accounts.push(a.label.clone()),
                                None => models.push(HarnessModelOption {
                                    id,
                                    source: ModelSource::Catalog,
                                    default: false,
                                    accounts: vec![a.label.clone()],
                                }),
                            }
                        }
                    }
                    Some(Err(why)) if error.is_none() => {
                        error = Some(if a.label.is_empty() {
                            why
                        } else {
                            format!("{}: {why}", a.label)
                        })
                    }
                    Some(Err(_)) => {}
                }
            }
            // Name the accounts only where they differ.
            for o in &mut models {
                if o.accounts.len() == answered || o.accounts.iter().all(String::is_empty) {
                    o.accounts.clear();
                }
            }
            for id in &self.m.models.known {
                if !models.iter().any(|o| &o.id == id) {
                    models.push(HarnessModelOption {
                        id: id.clone(),
                        source: ModelSource::Known,
                        default: false,
                        accounts: Vec::new(),
                    });
                }
            }
            if let Some(d) = &default {
                for o in &mut models {
                    o.default = &o.id == d;
                }
            }
        }
        HarnessModelList {
            harness: self.m.id.clone(),
            selection: self.selection,
            models,
            error,
        }
    }

    fn efforts(&self) -> &[Effort] {
        &self.efforts
    }

    fn auth_status(&self, env: &HostEnv, account: &Account) -> HarnessAuth {
        quark_harness::auth_status(&self.m, env, account.config_dir.as_deref())
    }

    fn account_env(&self) -> Option<&str> {
        self.m.account.as_ref()?.env.as_deref()
    }

    fn key_env(&self) -> Option<&str> {
        self.m.account.as_ref()?.key_env.as_deref()
    }

    fn other_key_envs(&self) -> Vec<&str> {
        let Some(a) = self.m.account.as_ref() else {
            return Vec::new();
        };
        let Some(key) = a.key_env.as_deref() else {
            return Vec::new();
        };
        a.auth_env
            .iter()
            .map(String::as_str)
            .filter(|v| *v != key)
            .collect()
    }

    fn team_env(&self) -> Option<&str> {
        self.m.account.as_ref()?.team_env.as_deref()
    }

    fn host_token_env(&self) -> Option<&str> {
        self.m.account.as_ref()?.host_token_env.as_deref()
    }

    fn host_token_command(&self) -> Option<&str> {
        self.m.account.as_ref()?.host_token_command.as_deref()
    }

    fn default_config_dir(&self, env: &HostEnv) -> Option<PathBuf> {
        self.config_dir(env, &Account::default())
    }

    fn quota_provider(&self) -> Option<&str> {
        let q = self.m.quota.as_ref()?;
        if q.logins {
            return Some(self.m.id.as_str());
        }
        Some(q.provider.as_str()).filter(|p| *p != "none")
    }

    fn launch(
        &self,
        config: &AgentConfig,
        account: &Account,
        worktree: &Path,
    ) -> Result<LaunchPlan, LaunchError> {
        if config.harness != self.m.id {
            return Err(LaunchError::Invalid(format!(
                "config names `{}`, not `{}`",
                config.harness, self.m.id
            )));
        }
        let (errors, _) = self.validate(config);
        if let Some(e) = errors.first() {
            return Err(LaunchError::Invalid(e.message.clone()));
        }
        let mut env = Vec::new();
        if let Some(dir) = &account.config_dir {
            let var = self
                .account_env()
                .ok_or_else(|| LaunchError::SingleAccount(self.m.name.clone()))?;
            env.push((var.to_string(), dir.display().to_string()));
        }
        let model = match self.selection {
            ModelSelection::Automatic => None,
            _ => config.model.clone(),
        };
        Ok(LaunchPlan {
            engine_harness: self.engine_name().to_string(),
            model,
            effort: config
                .effort
                .as_deref()
                .and_then(Effort::parse)
                .filter(|e| self.efforts.contains(e)),
            env,
            worktree: worktree.to_path_buf(),
        })
    }

    fn signals(&self) -> Signals {
        self.signals.clone()
    }

    fn transcript(&self, env: &HostEnv, account: &Account) -> Option<TranscriptSource> {
        let format = self.transcript?;
        let dir = &self.m.transcript.as_ref()?.dir;
        Some(TranscriptSource {
            format,
            root: self.config_dir(env, account)?.join(dir),
        })
    }

    fn keys(&self) -> Keys {
        Keys {
            interrupt: self.m.keys.interrupt.clone(),
            exit_command: self.m.keys.exit.clone(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn model_lists_join_catalog_and_manifest() {
        let find = |id: &str| {
            quark_harness::builtin()
                .iter()
                .find(|m| m.id == id)
                .unwrap()
                .clone()
        };
        // Claude Code has no catalog command: its manifest's aliases.
        let claude = ManifestHarness::new(find("claude-code"))
            .model_list(&[])
            .await;
        let ids: Vec<_> = claude.models.iter().map(|m| m.id.as_str()).collect();
        assert_eq!(ids, ["opus", "sonnet", "haiku", "opusplan"]);
        assert!(claude.models.iter().all(|m| m.source == ModelSource::Known));
        assert_eq!(claude.error, None);
        // Kiro's catalog command, read as JSON; a known model already listed is not repeated.
        let mut kiro = (*find("kiro")).clone();
        kiro.models.list = vec![
            "sh".into(),
            "-c".into(),
            r#"echo '{"models":[{"model_id":"auto"},{"model_id":"claude-haiku-5.5"}]}'"#.into(),
        ];
        kiro.models.known = vec!["auto".into(), "custom-x".into()];
        kiro.models.default = Some("auto".into());
        let list = ManifestHarness::new(Arc::new(kiro.clone()))
            .model_list(&[])
            .await;
        let got: Vec<_> = list
            .models
            .iter()
            .map(|m| (m.id.as_str(), m.source, m.default))
            .collect();
        assert_eq!(
            got,
            [
                ("auto", ModelSource::Catalog, true),
                ("claude-haiku-5.5", ModelSource::Catalog, false),
                ("custom-x", ModelSource::Known, false)
            ]
        );
        // A catalog that fails says why and still offers the known models.
        kiro.models.list = vec!["/no/such/kiro-cli".into()];
        let broken = ManifestHarness::new(Arc::new(kiro)).model_list(&[]).await;
        assert!(broken.error.is_some());
        assert_eq!(broken.models.len(), 2);
        // A harness that picks its own model offers none.
        let bob = ManifestHarness::new(find("bob")).model_list(&[]).await;
        assert!(bob.models.is_empty());
    }

    #[tokio::test]
    async fn model_lists_read_each_account() {
        let mut pi = (*quark_harness::builtin()
            .iter()
            .find(|m| m.id == "pi")
            .unwrap()
            .clone())
        .clone();
        // Each account's credentials decide what its catalog lists.
        pi.models.catalog = vec![
            "sh".into(),
            "-c".into(),
            r#"echo shared; echo "$ONLY""#.into(),
        ];
        pi.models.catalog_format = Some("lines".into());
        let acct = |label: &str, only: &str| ModelAccount {
            label: label.into(),
            env: vec![("ONLY".into(), only.into())],
        };
        let list = ManifestHarness::new(Arc::new(pi.clone()))
            .model_list(&[acct("Work", "work-model"), acct("Home", "home-model")])
            .await;
        let got: Vec<_> = list
            .models
            .iter()
            .map(|m| (m.id.as_str(), m.accounts.clone()))
            .collect();
        assert_eq!(
            got,
            [
                ("shared", vec![]),
                ("work-model", vec!["Work".to_string()]),
                ("home-model", vec!["Home".to_string()]),
            ]
        );
        // One account failing names it, and the others' models still come back.
        pi.models.catalog = vec![
            "sh".into(),
            "-c".into(),
            r#"[ -n "$ONLY" ] && echo "$ONLY" || { echo 'Authentication required' >&2; exit 1; }"#
                .into(),
        ];
        let list = ManifestHarness::new(Arc::new(pi))
            .model_list(&[acct("Work", "work-model"), acct("Lapsed", "")])
            .await;
        assert_eq!(
            list.models
                .iter()
                .map(|m| m.id.as_str())
                .collect::<Vec<_>>(),
            ["work-model"]
        );
        assert!(
            list.error.as_deref().unwrap().starts_with("Lapsed: "),
            "{:?}",
            list.error
        );
    }

    #[test]
    fn every_builtin_maps_cleanly() {
        for m in quark_harness::builtin() {
            let h = ManifestHarness::new(m.clone());
            assert_eq!(h.roles.len(), m.roles.len(), "{}", m.id);
            assert_eq!(h.efforts.len(), m.efforts.len(), "{}", m.id);
            assert_eq!(h.transcript.is_some(), m.transcript.is_some(), "{}", m.id);
            assert!(!h.install_hint().is_empty(), "{}", m.id);
        }
    }

    #[test]
    fn engine_names_are_firstmate_adapters() {
        let names: Vec<_> = all().iter().map(|h| h.engine_name().to_string()).collect();
        assert_eq!(
            names,
            [
                "claude",
                "codex",
                "pi",
                "pi-signed",
                "opencode",
                "cursor",
                "bob",
                "omp",
                "gemini",
                "grok",
                "kimi",
                "rovo",
                "agy",
                "muse",
                "kiro"
            ]
        );
    }
}
