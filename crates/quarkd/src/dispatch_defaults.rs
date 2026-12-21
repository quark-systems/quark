//! The default dispatch rules: the template every new Project's rules are
//! copied from.
//!
//! They are kept in `~/.quark/dispatch.yaml`, in the layout of a Project's
//! file without its `classifier` block (the user-level classifier lives in
//! `~/.quark/config.yaml`). Until that file is saved, Quark ships four tiers
//! and a default: Trivial, Standard, Complex, Scout, and the default for a
//! task none of them matches. The shipped tiers name no candidates: which
//! agents exist differs from user to user and Project to Project. When a
//! Project is created its rules are copied from these, each rule's candidates
//! filled from the agents set up here ([`fill`]): saved candidates whose
//! agent is available are kept, and a rule left with none gets one candidate
//! per available agent, picked for its tier (stronger models for Complex and
//! Scout, cheaper ones for Trivial).

use std::path::{Path, PathBuf};

use quark_systems::{
    Account, AuthState, DispatchProfile, DispatchRuleSpec, DispatchRulesDraft, DispatchSelect,
    HarnessInfo,
};

use crate::crew_dispatch;

/// The file under Quark's home that holds the saved defaults.
pub const FILE: &str = "dispatch.yaml";

/// The default rules in effect.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Defaults {
    /// As `~/.quark/dispatch.yaml` holds them, or the shipped tiers rendered
    /// the same way. A rule may list no candidates.
    pub yaml: String,
    /// True while nothing is saved and the shipped tiers apply.
    pub shipped: bool,
    /// The rules as a Project gets them here: `yaml` with every rule's
    /// candidates filled from the agents available ([`fill`]). `None` when no
    /// agent is set up.
    pub filled: Option<String>,
}

impl Defaults {
    /// Names this version of the defaults: a hash of their text.
    pub fn revision(&self) -> String {
        // FNV-1a: stable across builds, which the std hasher is not.
        let mut h: u64 = 0xcbf2_9ce4_8422_2325;
        for b in self.yaml.as_bytes() {
            h ^= u64::from(*b);
            h = h.wrapping_mul(0x0100_0000_01b3);
        }
        format!("{h:016x}")
    }

    /// The editable rules.
    pub fn draft(&self) -> Result<DispatchRulesDraft, String> {
        crew_dispatch::as_template(&self.yaml)
            .map(|w| crew_dispatch::draft(&w))
            .map_err(|e| format!("default rules: {e}"))
    }

    /// The filled rules a Project that follows the defaults runs on, or why
    /// there are none.
    pub fn for_projects(&self) -> Result<&str, String> {
        self.filled.as_deref().ok_or_else(|| NO_AGENT.to_string())
    }
}

/// Why a Project cannot be created, or follow the defaults, with no agent.
pub const NO_AGENT: &str = "no agent is set up: install a harness and sign in to an account \
     under Settings > Accounts, then create the project";

/// `~/.quark/dispatch.yaml` under `home`.
pub fn path(home: &Path) -> PathBuf {
    home.join(FILE)
}

/// The saved defaults' text, `None` when nothing is saved.
pub fn read_saved(home: &Path) -> Result<Option<String>, String> {
    let file = path(home);
    match std::fs::read_to_string(&file) {
        Ok(text) => Ok(Some(text)),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(format!("{}: {e}", file.display())),
    }
}

/// The defaults in effect: the saved ones, else the shipped tiers; filled
/// from `harnesses` and `accounts`.
pub fn load(
    home: &Path,
    harnesses: &[HarnessInfo],
    accounts: &[Account],
) -> Result<Defaults, String> {
    let (yaml, is_shipped) = match read_saved(home)? {
        Some(yaml) => (yaml, false),
        None => (render(&shipped())?, true),
    };
    let mut d = Defaults {
        yaml,
        shipped: is_shipped,
        filled: None,
    };
    d.filled = fill(&d.draft()?, harnesses, accounts, None)
        .map(|f| render(&f))
        .transpose()?;
    Ok(d)
}

/// `draft` as `~/.quark/dispatch.yaml` holds it.
pub fn render(draft: &DispatchRulesDraft) -> Result<String, String> {
    let body = crew_dispatch::render(draft, Some(HEADER))?;
    Ok(body)
}

const HEADER: &str = "\
# Default dispatch rules: every new Project's rules are copied from these, with
# candidates filled from the agents set up then. Edit them in the app under
# Dispatch.
";

/// The opening comments of a new Project's copy of the defaults.
const PROJECT_HEADER: &str = "\
# Dispatch rules for this Project, copied from the default dispatch rules when
# it was created, with candidates from the agents set up then.
# No classifier block here: the default in ~/.quark/config.yaml applies, and with
# none there (provider: none) the coordinator picks the rule for each task.
# A classifier block in this file overrides that default field by field.
";

/// Save `draft` as the defaults. It is checked as a Project's rules are,
/// except that a rule may list no candidates.
pub fn save(home: &Path, draft: &DispatchRulesDraft) -> Result<Defaults, String> {
    let yaml = render(draft)?;
    crew_dispatch::as_template(&yaml)?;
    let file = path(home);
    let tmp = file.with_extension("yaml.tmp");
    std::fs::write(&tmp, &yaml)
        .and_then(|()| std::fs::rename(&tmp, &file))
        .map_err(|e| format!("{}: {e}", file.display()))?;
    Ok(Defaults {
        yaml,
        shipped: false,
        filled: None,
    })
}

/// Forget the saved defaults, so the shipped tiers apply again.
pub fn forget(home: &Path) -> Result<(), String> {
    let file = path(home);
    match std::fs::remove_file(&file) {
        Ok(()) => Ok(()),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(e) => Err(format!("{}: {e}", file.display())),
    }
}

/// Where the daemon reads the defaults from: its home, and the harnesses and
/// accounts candidates are filled from.
#[derive(Clone)]
pub struct Source {
    pub home: PathBuf,
    pub harnesses: std::sync::Arc<crate::harness::HarnessRegistry>,
    pub accounts: std::sync::Arc<crate::accounts::Accounts>,
}

impl Source {
    async fn inputs(&self) -> Result<(Vec<HarnessInfo>, Vec<Account>), String> {
        let infos = self.harnesses.list(false).await;
        let accounts = self.accounts.list().await.map_err(|e| e.to_string())?;
        Ok((infos, accounts))
    }

    /// The defaults in effect now.
    pub async fn load(&self) -> Result<Defaults, String> {
        let (infos, accounts) = self.inputs().await?;
        let home = self.home.clone();
        tokio::task::spawn_blocking(move || load(&home, &infos, &accounts))
            .await
            .map_err(|e| e.to_string())?
    }

    /// The `dispatch.yaml` a new Project starts with: the defaults with
    /// candidates filled from the agents available now, `lead` (the
    /// Project's own agent) first. Fails with [`NO_AGENT`] when none is.
    pub async fn project_copy(&self, lead: Option<&str>) -> Result<String, String> {
        let (infos, accounts) = self.inputs().await?;
        let home = self.home.clone();
        let lead = lead.map(str::to_string);
        tokio::task::spawn_blocking(move || {
            let d = load(&home, &infos, &accounts)?;
            let filled = fill(&d.draft()?, &infos, &accounts, lead.as_deref())
                .ok_or_else(|| NO_AGENT.to_string())?;
            let yaml = crew_dispatch::render(&filled, Some(PROJECT_HEADER))?;
            crew_dispatch::compile(&yaml, None)?;
            Ok(yaml)
        })
        .await
        .map_err(|e| e.to_string())?
    }

    /// The agents set up to run work here, by harness id, `lead` first.
    pub async fn available(&self, lead: Option<&str>) -> Result<Vec<String>, String> {
        let (infos, accounts) = self.inputs().await?;
        Ok(agents(&infos, &accounts, lead)
            .into_iter()
            .map(|h| h.id.clone())
            .collect())
    }

    /// `yaml`, a Project's `dispatch.yaml` from another Quark, with its
    /// candidates refilled from the agents set up here, `lead` first: a
    /// rule keeps the candidates whose agent is here and gets this Quark's
    /// agents when none is. Returns the rules and the harnesses dropped.
    pub async fn rebuild(
        &self,
        yaml: &str,
        lead: Option<&str>,
    ) -> Result<(String, Vec<String>), String> {
        let (infos, accounts) = self.inputs().await?;
        let (yaml, lead) = (yaml.to_string(), lead.map(str::to_string));
        tokio::task::spawn_blocking(move || {
            let written = crew_dispatch::as_written(&yaml)?;
            let draft = crew_dispatch::draft(&written);
            let filled = fill(&draft, &infos, &accounts, lead.as_deref())
                .ok_or_else(|| NO_AGENT.to_string())?;
            let harnesses = |d: &DispatchRulesDraft| -> std::collections::BTreeSet<String> {
                d.rules
                    .iter()
                    .flat_map(|r| r.candidates.iter())
                    .chain(d.default.iter())
                    .map(|c| c.harness.clone())
                    .collect()
            };
            let kept = harnesses(&filled);
            let dropped = harnesses(&draft).difference(&kept).cloned().collect();
            if filled == draft {
                return Ok((yaml, dropped));
            }
            let out = crew_dispatch::render(&filled, Some(PROJECT_HEADER))?;
            crew_dispatch::compile(&out, None)?;
            Ok((out, dropped))
        })
        .await
        .map_err(|e| e.to_string())?
    }

    /// Whether at least one agent is set up to run work here.
    pub async fn any_agent(&self) -> Result<bool, String> {
        let (infos, accounts) = self.inputs().await?;
        Ok(!agents(&infos, &accounts, None).is_empty())
    }
}

/// One shipped tier.
pub struct Tier {
    pub name: &'static str,
    pub when: &'static str,
    pub why: &'static str,
}

pub const TRIVIAL: Tier = Tier {
    name: "Trivial",
    when: "The task is a trivial mechanical edit: a rote rename, formatting sweep, targeted typo fix, simple config change, or single-line bug fix with an obvious cause.",
    why: "Cheap and fast for narrow work.",
};
pub const STANDARD: Tier = Tier {
    name: "Standard",
    when: "The task is a standard single-concern feature, a well-scoped bug fix with a known root cause, adding tests, or a focused refactor within one module.",
    why: "The workhorse tier: a capable model at moderate cost.",
};
pub const COMPLEX: Tier = Tier {
    name: "Complex",
    when: "The task is a large multi-file feature, a risky refactor touching shared seams, a new subsystem, or work that requires holding many moving parts and making design decisions.",
    why: "Complex work benefits from the strongest model.",
};
pub const SCOUT: Tier = Tier {
    name: "Scout",
    when: "The task is a scout investigation, bug diagnosis, architecture research, or exploratory analysis that needs deep reading and reasoning but produces a report rather than code.",
    why: "Scouts need deep reading and strong reasoning, and write a report rather than code.",
};

/// The shipped tiers, in the order they are listed.
pub const TIERS: [Tier; 4] = [TRIVIAL, STANDARD, COMPLEX, SCOUT];

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Level {
    Trivial,
    Standard,
    Complex,
    Scout,
    /// The default: a task no tier matches.
    Fallback,
}

impl Level {
    /// The tier a rule's name says it is; a rule Quark did not ship counts as
    /// Standard.
    fn of(name: Option<&str>) -> Level {
        let n = name.unwrap_or_default().to_ascii_lowercase();
        if n.contains("trivial") || n.contains("small") {
            Level::Trivial
        } else if n.contains("complex") || n.contains("large") {
            Level::Complex
        } else if n.contains("scout") {
            Level::Scout
        } else {
            Level::Standard
        }
    }

    /// Efforts tried in order, the first the harness takes wins.
    fn efforts(self) -> &'static [&'static str] {
        match self {
            Level::Trivial => &["low", "medium"],
            Level::Standard | Level::Fallback => &["medium"],
            Level::Complex => &["high", "medium"],
            Level::Scout => &["high", "xhigh", "medium"],
        }
    }
}

/// The candidate one agent stands as for `level`. Harnesses whose model
/// families Quark knows get the model that fits the tier; any other harness
/// runs its own default model, at the effort that fits the tier when it
/// takes efforts.
fn profile(info: &HarnessInfo, level: Level) -> DispatchProfile {
    use Level::*;
    let model = match (info.id.as_str(), level) {
        ("claude-code", Trivial) => Some("haiku"),
        ("claude-code", Standard | Fallback) => Some("sonnet"),
        ("claude-code", Complex | Scout) => Some("opus"),
        ("kiro", Trivial) => Some("claude-haiku-5.5"),
        ("kiro", Standard | Fallback) => Some("claude-sonnet-5.5"),
        ("kiro", Complex | Scout) => Some("claude-opus-5.5"),
        _ => None,
    };
    let effort = level
        .efforts()
        .iter()
        .find(|e| info.efforts.iter().any(|x| x.as_str() == **e))
        .map(|e| (*e).to_string());
    DispatchProfile {
        harness: info.id.clone(),
        model: model.map(Into::into),
        effort,
        ..Default::default()
    }
}

/// Whether a worker could start with `info` here: installed, and with an
/// enabled account that is not known to lack a credential.
fn available(info: &HarnessInfo, accounts: &[Account]) -> bool {
    if !info.install.installed || !info.roles.contains(&quark_systems::AgentRole::Worker) {
        return false;
    }
    let mine: Vec<_> = accounts.iter().filter(|a| a.harness == info.id).collect();
    if mine.is_empty() {
        return info.auth.state != AuthState::NotConfigured;
    }
    mine.iter()
        .any(|a| a.enabled && !a.removing && a.health.state != AuthState::NotConfigured)
}

/// The agents set up to run work here, `lead` first when it is one.
fn agents<'a>(
    harnesses: &'a [HarnessInfo],
    accounts: &[Account],
    lead: Option<&str>,
) -> Vec<&'a HarnessInfo> {
    let mut list: Vec<_> = harnesses
        .iter()
        .filter(|h| available(h, accounts))
        .collect();
    if let Some(i) = lead.and_then(|l| list.iter().position(|h| h.id == l)) {
        let first = list.remove(i);
        list.insert(0, first);
    }
    list
}

/// `template` with its candidates filled from the agents available here:
/// each rule keeps the candidates whose agent is available, and a rule (or
/// the default) left with none gets one candidate per available agent, `lead`
/// first, picked for its tier. `None` when no agent is available.
pub fn fill(
    template: &DispatchRulesDraft,
    harnesses: &[HarnessInfo],
    accounts: &[Account],
    lead: Option<&str>,
) -> Option<DispatchRulesDraft> {
    let here = agents(harnesses, accounts, lead);
    if here.is_empty() {
        return None;
    }
    let candidates = |kept: &[DispatchProfile], level: Level| -> Vec<DispatchProfile> {
        let kept: Vec<_> = kept
            .iter()
            .filter(|c| here.iter().any(|h| h.id == c.harness))
            .cloned()
            .collect();
        if kept.is_empty() {
            here.iter().map(|h| profile(h, level)).collect()
        } else {
            kept
        }
    };
    let mut out = template.clone();
    for r in &mut out.rules {
        r.candidates = candidates(&r.candidates, Level::of(r.name.as_deref()));
    }
    out.default = candidates(&template.default, Level::Fallback);
    Some(out)
}

/// The shipped tiers and default, with no candidates: a Project's copy gets
/// them from the agents set up when it is created.
pub fn shipped() -> DispatchRulesDraft {
    let rule = |t: &Tier| DispatchRuleSpec {
        name: Some(t.name.into()),
        when: t.when.into(),
        candidates: Vec::new(),
        select: Some(DispatchSelect::Ordered),
        why: Some(t.why.into()),
        approval: None,
        floor: None,
    };
    DispatchRulesDraft {
        default_select: Some(DispatchSelect::Ordered),
        rules: TIERS.iter().map(rule).collect(),
        default: Vec::new(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use quark_systems::{
        AccountAvailability, AccountQuota, AgentRole, HarnessAuth, HarnessInstall, HarnessModels,
        HarnessSupervision, ModelSelection, QuotaState, SupervisionConfidence,
    };

    fn info(id: &str, installed: bool) -> HarnessInfo {
        HarnessInfo {
            consents: Vec::new(),
            id: id.into(),
            name: id.into(),
            roles: vec![AgentRole::Worker],
            install: HarnessInstall {
                installed,
                version: None,
                path: None,
                install_hint: String::new(),
            },
            models: HarnessModels {
                selection: ModelSelection::FreeForm,
                discovery: None,
            },
            efforts: vec![],
            auth: HarnessAuth {
                state: AuthState::Configured,
                detail: String::new(),
            },
            supervision: HarnessSupervision {
                confidence: SupervisionConfidence::High,
                source: String::new(),
            },
            transcript: false,
            account_env: None,
            key_env: None,
            host_token_env: None,
            host_token_command: None,
        }
    }

    fn account(harness: &str, enabled: bool) -> Account {
        serde_json::from_value(serde_json::json!({
            "id": format!("default-{harness}"),
            "harness": harness,
            "label": harness,
            "config_dir": null,
            "default": true,
            "pools": [],
            "health": {"state": "configured", "detail": ""},
            "quota": serde_json::to_value(AccountQuota::empty(QuotaState::Pending, None)).unwrap(),
            "active_tasks": 0,
            "launchable": true,
            "created_at": null,
            "enabled": enabled,
            "availability": serde_json::to_value(if enabled { AccountAvailability::Enabled } else { AccountAvailability::Disabled }).unwrap(),
            "removing": false,
        }))
        .unwrap()
    }

    fn harnesses(d: &DispatchRulesDraft, rule: usize) -> Vec<String> {
        d.rules[rule]
            .candidates
            .iter()
            .map(|c| c.harness.clone())
            .collect()
    }

    fn with_efforts(mut h: HarnessInfo, efforts: &[quark_systems::Effort]) -> HarnessInfo {
        h.efforts = efforts.to_vec();
        h
    }

    #[test]
    fn ships_four_tiers_and_a_default_without_candidates() {
        let d = shipped();
        let names: Vec<_> = d.rules.iter().map(|r| r.name.clone().unwrap()).collect();
        assert_eq!(names, ["Trivial", "Standard", "Complex", "Scout"]);
        assert!(d.rules.iter().all(|r| r.candidates.is_empty()));
        assert!(d.default.is_empty());
        // It renders and reads back as a template.
        let yaml = render(&d).unwrap();
        let back = Defaults {
            yaml,
            shipped: true,
            filled: None,
        }
        .draft()
        .unwrap();
        assert_eq!(back, d);
    }

    #[test]
    fn fills_each_tier_from_the_agents_set_up() {
        use quark_systems::Effort::*;
        let infos = [
            info("claude-code", true),
            with_efforts(info("codex", true), &[Low, Medium, High]),
            info("kiro", false),
            info("gemini", true),
        ];
        let d = fill(&shipped(), &infos, &[], None).unwrap();
        assert_eq!(harnesses(&d, 0), ["claude-code", "codex", "gemini"]);
        assert_eq!(d.rules[0].candidates[0].model.as_deref(), Some("haiku"));
        assert_eq!(d.rules[2].candidates[0].model.as_deref(), Some("opus"));
        assert_eq!(d.default[0].model.as_deref(), Some("sonnet"));
        // Efforts follow the tier where the harness takes them.
        assert_eq!(d.rules[0].candidates[1].effort.as_deref(), Some("low"));
        assert_eq!(d.rules[2].candidates[1].effort.as_deref(), Some("high"));
        assert_eq!(d.rules[2].candidates[2].effort, None);
        // A harness Quark knows no models for runs its own default.
        assert_eq!(d.rules[2].candidates[2].model, None);
        let yaml = render(&d).unwrap();
        crew_dispatch::compile(&yaml, None).unwrap();
        // The Project's own agent leads.
        let led = fill(&shipped(), &infos, &[], Some("gemini")).unwrap();
        assert_eq!(harnesses(&led, 1), ["gemini", "claude-code", "codex"]);
    }

    #[test]
    fn disabled_accounts_drop_their_harness() {
        let infos = [info("bob", true), info("kiro", true)];
        let all = fill(
            &shipped(),
            &infos,
            &[account("bob", true), account("kiro", true)],
            None,
        )
        .unwrap();
        assert_eq!(harnesses(&all, 0), ["bob", "kiro"]);
        let d = fill(
            &shipped(),
            &infos,
            &[account("bob", false), account("kiro", true)],
            None,
        )
        .unwrap();
        assert_eq!(harnesses(&d, 0), ["kiro"]);
    }

    #[test]
    fn no_agent_fills_nothing() {
        assert!(fill(&shipped(), &[], &[], None).is_none());
        let d = load(tempfile::tempdir().unwrap().path(), &[], &[]).unwrap();
        assert!(d.filled.is_none());
        assert!(d.for_projects().unwrap_err().contains("no agent"));
    }

    #[test]
    fn saved_candidates_are_kept_while_their_agent_is_available() {
        let mut t = shipped();
        t.rules[0].candidates = vec![DispatchProfile {
            harness: "codex".into(),
            model: Some("gpt-x".into()),
            ..Default::default()
        }];
        let infos = [info("claude-code", true), info("codex", true)];
        let d = fill(&t, &infos, &[], None).unwrap();
        assert_eq!(harnesses(&d, 0), ["codex"]);
        assert_eq!(d.rules[0].candidates[0].model.as_deref(), Some("gpt-x"));
        assert_eq!(harnesses(&d, 1), ["claude-code", "codex"]);
        // Without codex the rule is filled afresh.
        let d = fill(&t, &infos[..1], &[], None).unwrap();
        assert_eq!(harnesses(&d, 0), ["claude-code"]);
    }

    #[test]
    fn saved_defaults_replace_the_shipped_tiers() {
        let home = tempfile::tempdir().unwrap();
        let shipped_now = load(home.path(), &[], &[]).unwrap();
        assert!(shipped_now.shipped);
        let mut d = shipped_now.draft().unwrap();
        d.rules.truncate(1);
        let saved = save(home.path(), &d).unwrap();
        let loaded = load(home.path(), &[], &[]).unwrap();
        assert_eq!(loaded.yaml, saved.yaml);
        assert!(!loaded.shipped);
        assert_ne!(loaded.revision(), shipped_now.revision());
        forget(home.path()).unwrap();
        assert!(load(home.path(), &[], &[]).unwrap().shipped);
    }
}
