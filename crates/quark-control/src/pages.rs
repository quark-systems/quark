//! Quark Cloud's own browser pages: sign-in, getting a Cluster ready,
//! invitation links and device sign-in. They follow the Quark Systems design
//! tokens (the "Quark Cloud user journeys" boards): a centred card on the
//! page background, dark by default and light when the system asks for it.
//! Every value put into a page goes through [`escape`].

use axum::response::Html;

/// Text for an HTML page.
pub fn escape(s: &str) -> String {
    s.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
        .replace('\'', "&#39;")
}

/// The Quark mark and word, as the app's favicon draws it.
const MARK: &str = r##"<div class="mark"><span class="tile"><svg viewBox="0 0 100 100" width="15" height="15" aria-hidden="true"><path d="M60 12 H36 Q12 12 12 36 V64 Q12 88 36 88 H64 Q88 88 88 64 V40" fill="none" stroke="currentColor" stroke-width="15" stroke-linejoin="round"/><circle cx="40" cy="60" r="11" fill="currentColor"/><circle cx="80" cy="20" r="13" fill="currentColor"/></svg></span><span>Quark</span></div>"##;

const STYLE: &str = r#"
:root{--bg:#131418;--bg-nav:#18191d;--bg-field:#1a1b1f;--bg-raised:#1f2025;--line:#26272c;--line-row:#222328;
--line-control:#2c2d33;--line-strong:#3a3b42;--ink:#e4e5e8;--ink-2:#d4d5d9;--ink-3:#a1a2a8;--ink-4:#8d8e95;
--on-fill:#0b1220;--action:#4a9cf6;--link:#7dd3fc;--ok:#4ade80;--ok-line:#1f4d33;--busy:#60a5fa;--busy-line:#2a4566;
--danger:#f87171;--danger-ink:#fda4af;--danger-line:#5a2a2f;--quark:#4a9cf6;
--font-sans:system-ui,-apple-system,BlinkMacSystemFont,"Segoe UI",Roboto,Inter,Ubuntu,"Helvetica Neue",sans-serif;
--font-mono:"JetBrains Mono",ui-monospace,SFMono-Regular,Menlo,Monaco,Consolas,monospace;color-scheme:dark}
@media (prefers-color-scheme:light){:root{--bg:#f6f6f8;--bg-nav:#fff;--bg-field:#fff;--bg-raised:#f1f1f4;--line:#e1e2e7;
--line-row:#ebebef;--line-control:#c9cad1;--line-strong:#b4b5bd;--ink:#17181c;--ink-2:#2e2f35;--ink-3:#50515a;--ink-4:#64656e;
--on-fill:#fff;--action:#1b66c9;--link:#0b62a3;--ok:#157a3a;--ok-line:#a7dcb8;--busy:#2459d6;--busy-line:#b9d3f3;
--danger:#c8221f;--danger-ink:#b3123a;--danger-line:#f0c2c8;--quark:#1b66c9;color-scheme:light}}
*{box-sizing:border-box}
body{margin:0;min-height:100vh;display:flex;align-items:center;justify-content:center;padding:32px;background:var(--bg);
color:var(--ink);font:13px/1.55 var(--font-sans)}
a{color:var(--link)}a:hover{color:var(--ink)}
.card{width:420px;max-width:100%;background:var(--bg-nav);border:1px solid var(--line);border-radius:12px;padding:36px 32px;
display:flex;flex-direction:column;gap:14px;align-items:center;text-align:center}
.card.wide{width:560px;padding:32px;align-items:stretch;text-align:left}
.mark{display:inline-flex;align-items:center;gap:8px;font-size:14px;font-weight:600;color:var(--ink)}
.tile{width:22px;height:22px;border-radius:6px;display:inline-flex;align-items:center;justify-content:center;background:var(--quark);color:var(--on-fill)}
h1{font-size:20px;line-height:1.3;font-weight:600;margin:0}
h2{font-size:15px;line-height:1.4;font-weight:600;margin:0}
p{margin:0}.muted{color:var(--ink-3)}.soft{color:var(--ink-2)}.small{font-size:12px;line-height:1.45}
.label{font-size:11px;line-height:1.4;font-weight:600;letter-spacing:.04em;text-transform:uppercase;color:var(--ink-4)}
.button{display:inline-flex;align-items:center;justify-content:center;gap:8px;height:34px;padding:0 14px;border-radius:8px;
border:1px solid transparent;font:500 13px/1 var(--font-sans);cursor:pointer;text-decoration:none;white-space:nowrap}
.button:focus-visible{outline:2px solid var(--action);outline-offset:2px}
.primary{background:var(--action);color:var(--on-fill);font-weight:600}.primary:hover{color:var(--on-fill);filter:brightness(1.08)}
.ghost{background:transparent;color:var(--ink-3);border-color:transparent}.ghost:hover{background:var(--bg-raised)}
.secondary{background:var(--bg-raised);color:var(--ink);border-color:var(--line-control)}
.full{width:100%}
.divider{width:100%;border-top:1px solid var(--line);padding-top:14px}
.pill{display:inline-flex;align-items:center;gap:6px;height:22px;padding:0 8px;border:1px solid var(--line-strong);border-radius:999px;font-size:12px;color:var(--ink-2);white-space:nowrap}
.pill::before{content:"";width:8px;height:8px;border-radius:50%;background:var(--ink-4)}
.pill.failed{border-color:var(--danger-line)}.pill.failed::before{border-radius:2px;background:var(--danger)}
.pill.busy{border-color:var(--busy-line)}.pill.busy::before{background:var(--busy);animation:pulse 1.6s infinite}
.pill.done{border-color:var(--ok-line)}.pill.done::before{background:var(--ok)}
@keyframes pulse{0%{box-shadow:0 0 0 0 color-mix(in srgb,var(--busy) 55%,transparent)}70%{box-shadow:0 0 0 6px transparent}100%{box-shadow:0 0 0 0 transparent}}
@media (prefers-reduced-motion:reduce){.pill.busy::before{animation:none}}
.steps{list-style:none;margin:0;padding:0;display:flex;flex-direction:column;gap:14px}
.steps li{position:relative;padding-left:22px;display:flex;flex-direction:column;gap:2px;color:var(--ink-3)}
.steps li::before{content:"";position:absolute;left:0;top:5px;width:8px;height:8px;border-radius:50%;border:2px solid var(--idle,#3f4046)}
.steps li.done{color:var(--ink)}.steps li.done::before{border-color:var(--ok)}
.steps li.busy{color:var(--ink)}.steps li.busy::before{border-color:var(--busy);background:var(--busy);animation:pulse 1.6s infinite}
@media (prefers-reduced-motion:reduce){.steps li.busy::before{animation:none}}
.offer{display:flex;flex-direction:column;gap:10px;padding:14px;border-radius:10px;background:var(--bg-raised)}
.row{display:flex;align-items:center;gap:10px;min-width:0}.row form{margin:0}
.row .end{margin-left:auto}
.icon{width:14px;height:14px;flex:none;color:var(--ink-3)}
form{margin:0;width:100%}
.field{width:100%;height:38px;padding:0 12px;border:1px solid var(--line-control);border-radius:8px;background:var(--bg-field);
color:var(--ink);font:500 15px/1 var(--font-mono);letter-spacing:.12em;text-align:center;text-transform:uppercase}
.field:focus{outline:2px solid var(--action);outline-offset:1px}
.field.text{font:400 14px/1 var(--font-sans);letter-spacing:0;text-align:left;text-transform:none}
.linkish{background:none;border:0;padding:0;font:inherit;color:var(--link);cursor:pointer;text-decoration:underline}
"#;

/// A whole page: `title` for the tab, `body` the card's markup.
pub fn page(title: &str, body: &str) -> Html<String> {
    Html(format!(
        r#"<!doctype html><html lang="en"><head><meta charset="utf-8"><meta name="viewport" content="width=device-width,initial-scale=1">
<title>{title} · Quark Cloud</title><link rel="icon" href="data:image/svg+xml,{icon}"><style>{STYLE}</style></head>
<body><main class="card{wide}">{body}</main></body></html>"#,
        title = escape(title),
        icon = FAVICON,
        wide = if body.contains("data-wide") {
            " wide"
        } else {
            ""
        },
    ))
}

const FAVICON: &str = "%3Csvg xmlns='http://www.w3.org/2000/svg' viewBox='0 0 100 100'%3E%3Cpath d='M60 12 H36 Q12 12 12 36 V64 Q12 88 36 88 H64 Q88 88 88 64 V40' fill='none' stroke='%234a9cf6' stroke-width='15'/%3E%3Ccircle cx='40' cy='60' r='11' fill='%234a9cf6'/%3E%3Ccircle cx='80' cy='20' r='13' fill='%234a9cf6'/%3E%3C/svg%3E";

fn continue_with_github(full: bool) -> String {
    format!(
        r#"<a class="button primary{}" href="/auth/web/start">Continue with GitHub</a>"#,
        if full { " full" } else { "" }
    )
}

/// `/` signed out. `test_people`: also offer signing in as a made-up test
/// person (a Quark Cloud on this machine).
pub fn sign_in(test_people: bool) -> Html<String> {
    let test = if test_people {
        test_person_form(None)
    } else {
        String::new()
    };
    page(
        "Sign in",
        &format!(
            r#"{MARK}<h1>Sign in to Quark Cloud</h1>
<p class="muted">Agents for your projects, in the cloud. Your GitHub account is your Quark account.</p>
{}
<p class="small muted">New here? Continuing creates your account. Quark sees the repositories you choose to share with it, and nothing else.</p>
<div class="divider"><a class="small" href="/device">Signing in another device? Enter its code</a></div>{test}"#,
            continue_with_github(false)
        ),
    )
}

/// Signing in as a made-up test person (a Quark Cloud on this machine);
/// `login` fills the name in, such as the login an invitation is for.
fn test_person_form(login: Option<&str>) -> String {
    format!(
        r#"<form class="divider" method="get" action="/auth/web/test" data-testid="test-person">
<p class="small muted">Testing on this machine: sign in as a made-up person, such as someone you invited.</p>
<div class="row"><input class="field text" name="login" placeholder="dana" value="{}" pattern="[A-Za-z0-9\-]{{1,39}}" spellcheck="false" aria-label="Test person's name" required>
<button class="button" type="submit">Sign in as a test person</button></div></form>"#,
        escape(login.unwrap_or(""))
    )
}

/// GitHub didn't come back with a code (cancelled, or the ten minutes ran out).
pub fn sign_in_unfinished() -> Html<String> {
    page(
        "Sign-in didn't finish",
        &format!(
            r#"{MARK}<span class="pill failed">Sign-in didn't finish</span>
<h2>GitHub didn't send you back</h2>
<p class="muted">The sign-in was cancelled or took longer than ten minutes. Nothing was changed. Try again.</p>
{}"#,
            continue_with_github(false)
        ),
    )
}

/// The person's first Cluster is being made; the page reloads itself.
/// Laid out as the setup steps of the getting-ready board.
pub fn getting_ready(login: &str) -> Html<String> {
    page(
        "Getting Quark ready",
        &format!(
            r#"<span data-wide hidden></span>{MARK}<div><h1>Getting Quark ready</h1>
<p class="muted">You can close this tab now: this keeps going in Quark Cloud.</p></div>
<ol class="steps">
<li class="done"><span>Signed in as {who}</span></li>
<li class="busy"><span>Making your space in Quark Cloud</span><span class="small muted">Made once, for all your cloud projects. Usually a minute or two.</span></li>
<li><span>Open Quark</span><span class="small muted">This page moves on by itself when it's ready</span></li>
</ol>"#,
            who = escape(login),
        ),
    )
}

/// The Quark Cluster couldn't make the org's Cluster.
pub fn could_not_start(org: &str) -> Html<String> {
    page(
        "Quark couldn't start",
        &format!(
            r#"{MARK}<span class="pill failed">Couldn't start</span>
<h2>Something went wrong while getting Quark ready</h2>
<p class="muted">Nothing of yours was lost. Try again; if it keeps happening, tell whoever runs this Quark Cloud.</p>
<form method="post" action="/start-again?org={}"><button class="button primary" type="submit">Try again</button></form>"#,
            escape(org)
        ),
    )
}

/// Invitations that name the person, each joined with one press.
fn waiting_list(waiting: &[crate::db::Waiting], heading: &str) -> String {
    if waiting.is_empty() {
        return String::new();
    }
    let rows: String = waiting
        .iter()
        .map(|w| {
            format!(
                r#"<div class="row"><span class="soft"><strong>{org}</strong>: {by} invited you as {role}</span>
<form method="post" action="/invitations/{id}/join" class="end" style="width:auto"><button class="button secondary" type="submit">Join {org}</button></form></div>"#,
                org = escape(&w.org_name),
                by = escape(&w.invited_by),
                role = match w.role {
                    quark_auth::Role::Admin => "an admin",
                    quark_auth::Role::Member => "a member",
                    quark_auth::Role::Viewer => "a viewer",
                },
                id = escape(&w.id),
            )
        })
        .collect();
    format!(
        r#"<div class="offer" data-testid="waiting"><span class="label">{heading}</span>{rows}</div>"#
    )
}

fn new_org_form(name: &str, button: &str) -> String {
    format!(
        r#"<form method="post" action="/orgs" data-testid="new-org"><div class="row"><input class="field text" name="name" value="{}" maxlength="100" placeholder="Acme" aria-label="Org name" required>
<button class="button primary" type="submit">{button}</button></div></form>"#,
        escape(name)
    )
}

/// `/` for someone in no org yet: set one up, or join one that invited them.
pub fn set_up(login: &str, waiting: &[crate::db::Waiting]) -> Html<String> {
    let invited = waiting_list(waiting, "You've been invited");
    page(
        "Set up your org",
        &format!(
            r#"<span data-wide hidden></span>{MARK}<h1>Set up your org</h1>
<p class="muted">An org holds your team's projects, people and tools. You'll be its owner, and you can invite people as soon as it's made.</p>
{invited}{form}
<p class="small muted">Joining a team that uses Quark? Open the invitation link they sent you instead.</p>"#,
            form = new_org_form(login, "Create org"),
        ),
    )
}

/// One of the person's orgs, for choosing.
pub struct OrgChoice<'a> {
    pub id: &'a str,
    pub name: &'a str,
    /// "an owner", "an admin", …
    pub role: &'a str,
}

/// `/` for someone in more than one org: which one to open.
pub fn choose_org(orgs: &[OrgChoice], waiting: &[crate::db::Waiting]) -> Html<String> {
    let rows: String = orgs
        .iter()
        .map(|o| {
            format!(
                r#"<div class="row"><a class="soft" href="/?org={id}"><strong>{name}</strong></a><span class="small muted">You're {role}</span><a class="button secondary end" href="/?org={id}">Open</a></div>"#,
                id = escape(o.id),
                name = escape(o.name),
                role = escape(o.role),
            )
        })
        .collect();
    page(
        "Choose an org",
        &format!(
            r#"<span data-wide hidden></span>{MARK}<h1>Choose an org</h1>
<div class="offer" data-testid="orgs"><span class="label">Your orgs</span>{rows}</div>
{invited}<details><summary class="small">Create another org</summary>{form}</details>"#,
            invited = waiting_list(waiting, "Also invited"),
            form = new_org_form("", "Create org"),
        ),
    )
}

/// `/` for a member of an org with no Cluster yet: an admin makes the first.
pub fn nothing_yet(org: &str) -> Html<String> {
    let org = escape(org);
    page(
        "Nothing here yet",
        &format!(
            r#"{MARK}<h2>{org} has no projects yet</h2>
<p class="muted">An admin of {org} starts its first one. You can see the org's people and tools in the console meanwhile.</p>
<a class="button secondary" href="/console/">Open the console</a>"#
        ),
    )
}

/// This Quark Cloud has no Quark Cluster to make Clusters in.
pub fn not_ready() -> Html<String> {
    page(
        "Quark isn't ready yet",
        &format!(
            r#"{MARK}<h2>Quark isn't ready yet</h2>
<p class="muted">This Quark Cloud has nowhere to run your projects yet. Ask whoever runs it to finish setting it up.</p>"#
        ),
    )
}

/// What an invitation brings, for its page.
pub struct InviteView<'a> {
    pub code: &'a str,
    pub org: &'a str,
    pub invited_by: &'a str,
    pub role: &'a str,
    /// The GitHub login the invitation is for, when it names one.
    pub for_login: Option<&'a str>,
    /// The signed-in person's login; `None` when nobody is signed in.
    pub signed_in_as: Option<&'a str>,
    pub people: usize,
    pub github: bool,
    pub agents: &'a [String],
    /// Signed out, also offer signing in as a test person (this machine only).
    pub test_people: bool,
}

pub fn invitation(v: &InviteView) -> Html<String> {
    let org = escape(v.org);
    let who = v
        .signed_in_as
        .or(v.for_login)
        .map(|l| format!("<strong>{}</strong>", escape(l)))
        .unwrap_or_else(|| "you".into());
    let mut offers = Vec::new();
    if !v.agents.is_empty() {
        offers.push(format!(
            r#"<div class="row">{}<span class="soft">{org}'s agents, already signed in: {} on {org}'s account</span></div>"#,
            ICON_AGENT,
            escape(&v.agents.join(", "))
        ));
    }
    if v.github {
        offers.push(format!(
            r#"<div class="row">{}<span class="soft">{org}'s repositories on GitHub, through the Quark GitHub App</span></div>"#,
            ICON_REPO
        ));
    }
    let people = match v.people {
        0 | 1 => "just you so far".to_string(),
        n => format!("shared with {n} people"),
    };
    offers.push(format!(
        r#"<div class="row">{ICON_CLOUD}<span class="soft">The {org} team space, {people}</span></div>"#
    ));
    let actions = match v.signed_in_as {
        None => format!(
            r#"<div class="row">{}<span class="small muted end">Sign in first; you come back here to join.</span></div>{}"#,
            continue_with_github(false),
            if v.test_people {
                test_person_form(v.for_login)
            } else {
                String::new()
            }
        ),
        Some(login) => format!(
            r#"<div class="row"><form method="post" action="/invite/{code}" style="width:auto"><button class="button primary" type="submit">Join {org}</button></form>
<a class="button ghost" href="/">Decline</a>
<form method="post" action="/auth/web/logout?next=/invite/{code}" class="end" style="width:auto"><span class="small muted">Not {login}? <button class="linkish small" type="submit">Switch account</button></span></form></div>"#,
            code = escape(v.code),
            login = escape(login),
        ),
    };
    let for_note = match (v.for_login, v.signed_in_as) {
        (Some(f), Some(s)) if !f.eq_ignore_ascii_case(s) => format!(
            r#"<p class="small" style="color:var(--danger-ink)">This invitation is for GitHub user {}. Switch to that account to join.</p>"#,
            escape(f)
        ),
        _ => String::new(),
    };
    page(
        &format!("Join {} on Quark Cloud", v.org),
        &format!(
            r#"<span data-wide hidden></span>{MARK}<h1>Join {org} on Quark Cloud</h1>
<p class="soft">{inviter} invited {who} to {org} as {role}.</p>
<div class="offer"><span class="label">With {org} you get</span>{offers}</div>
<p class="small muted">Your own projects stay yours. {org}'s admins see {org}'s projects and usage, not your personal ones.</p>
{for_note}{actions}"#,
            inviter = escape(v.invited_by),
            role = escape(v.role),
            offers = offers.join(""),
        ),
    )
}

/// `/console/` on a Quark Cloud built without the console's files.
pub fn console_missing() -> Html<String> {
    page(
        "Console",
        &format!(
            r#"{MARK}<h2>The console isn't installed here</h2>
<p class="muted">This Quark Cloud was built without its console. Build it with <code>npm run build:console</code> in <code>app/</code> and point <code>QUARK_CONTROL_CONSOLE_DIR</code> at the result.</p>
<a class="button secondary" href="/">Go to Quark Cloud</a>"#
        ),
    )
}

pub fn invitation_unusable() -> Html<String> {
    page(
        "This invitation can't be used",
        &format!(
            r#"{MARK}<span class="pill failed">Can't be used</span>
<h2>This invitation can't be used</h2>
<p class="muted">It has expired, was withdrawn, or someone already used it. Ask whoever sent it for a new one.</p>
<a class="button secondary" href="/">Go to Quark Cloud</a>"#
        ),
    )
}

pub fn invitation_not_for_you() -> Html<String> {
    page(
        "This invitation is for someone else",
        &format!(
            r#"{MARK}<h2>This invitation is for someone else</h2>
<p class="muted">It names a different GitHub account. Sign in as that account, or ask for an invitation of your own.</p>
<form method="post" action="/auth/web/logout"><button class="button secondary" type="submit">Switch account</button></form>"#
        ),
    )
}

/// `/device`: approve another device's sign-in by the code it shows.
pub fn device(code: &str, error: Option<&str>, signed_in: bool) -> Html<String> {
    let err = error
        .map(|e| {
            format!(
                r#"<p class="small" style="color:var(--danger-ink)">{}</p>"#,
                escape(e)
            )
        })
        .unwrap_or_default();
    let form = if signed_in {
        format!(
            r#"<form method="post" action="/device" style="display:flex;flex-direction:column;gap:12px">
<input class="field" name="code" value="{}" placeholder="BCDF-GHJK" autocomplete="one-time-code" autocapitalize="characters" spellcheck="false" aria-label="Code from your other device" autofocus required>
<button class="button primary full" type="submit">Sign in that device</button></form>"#,
            escape(code)
        )
    } else {
        continue_with_github(true)
    };
    page(
        "Sign in another device",
        &format!(
            r#"{MARK}<h1>Sign in another device</h1>
<p class="muted">Enter the eight-letter code your other device shows. It signs in as you.</p>
{err}{form}
<p class="small muted">Only enter a code from a device of your own, one you just asked to sign in.</p>"#
        ),
    )
}

pub fn device_done(device: &str) -> Html<String> {
    page(
        "Device signed in",
        &format!(
            r#"{MARK}<span class="pill done">Signed in</span>
<h2>{} is signed in</h2>
<p class="muted">You can go back to it now. Sign it out from that device whenever you like.</p>"#,
            escape(device)
        ),
    )
}

const ICON_AGENT: &str = r#"<svg class="icon" viewBox="0 0 16 16" aria-hidden="true"><circle cx="8" cy="5.5" r="2.75" fill="none" stroke="currentColor" stroke-width="1.4"/><path d="M2.75 14c.6-2.6 2.7-4 5.25-4s4.65 1.4 5.25 4" fill="none" stroke="currentColor" stroke-width="1.4" stroke-linecap="round"/></svg>"#;
const ICON_REPO: &str = r#"<svg class="icon" viewBox="0 0 16 16" aria-hidden="true"><path d="M3.5 2.5h8a1 1 0 0 1 1 1v9a1 1 0 0 1-1 1h-8a1 1 0 0 1-1-1v-9a1 1 0 0 1 1-1Zm0 8h9M5.5 2.5v8" fill="none" stroke="currentColor" stroke-width="1.4" stroke-linejoin="round"/></svg>"#;
const ICON_CLOUD: &str = r#"<svg class="icon" viewBox="0 0 16 16" aria-hidden="true"><path d="M4.5 12.5h7a3 3 0 0 0 .4-5.97A4 4 0 0 0 4.2 7.6 2.5 2.5 0 0 0 4.5 12.5Z" fill="none" stroke="currentColor" stroke-width="1.4" stroke-linejoin="round"/></svg>"#;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn invitation_text_is_escaped() {
        let agents = vec!["<b>x</b>".to_string()];
        let html = invitation(&InviteView {
            code: "inv_abc",
            org: "A&B <Co>",
            invited_by: "\"Eve\"",
            role: "a member",
            for_login: None,
            signed_in_as: Some("matt"),
            people: 3,
            github: true,
            agents: &agents,
            test_people: false,
        })
        .0;
        assert!(html.contains("A&amp;B &lt;Co&gt;"));
        assert!(html.contains("&quot;Eve&quot;"));
        assert!(!html.contains("<b>x</b>"));
        assert!(html.contains("shared with 3 people"));
    }

    #[test]
    fn device_page_asks_for_sign_in_first() {
        assert!(device("", None, false).0.contains("Continue with GitHub"));
        let signed = device("bcdf-ghjk", Some("No <code>"), true).0;
        assert!(signed.contains(r#"value="bcdf-ghjk""#));
        assert!(signed.contains("No &lt;code&gt;"));
    }
}
