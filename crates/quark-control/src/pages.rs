//! Quark Cloud's own browser pages: sign-in, getting a Cluster ready,
//! invitation links and device sign-in. They follow the Quark Systems design
//! tokens and the console redesign's sign-in boards (F1 sign in, A0 name your
//! org, F3 invitations waiting, M1 invitation, F4 device): a centred card on
//! the page background, dark by default and light when the system asks for it.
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
const MARK: &str = r##"<div class="mark"><svg viewBox="0 0 100 100" width="20" height="20" aria-hidden="true"><path d="M60 12 H36 Q12 12 12 36 V64 Q12 88 36 88 H64 Q88 88 88 64 V40" fill="none" stroke="currentColor" stroke-width="15" stroke-linejoin="round"/><circle cx="40" cy="60" r="11" fill="currentColor"/><circle cx="80" cy="20" r="13" fill="currentColor"/></svg><span>Quark Cloud</span></div>"##;

const STYLE: &str = r#"
:root{--bg:#131418;--bg-nav:#18191d;--bg-field:#1a1b1f;--bg-raised:#1f2025;--line:#26272c;--line-row:#2a2b31;
--line-control:#2c2d33;--line-strong:#3a3b42;--ink:#e4e5e8;--ink-2:#d4d5d9;--ink-3:#a1a2a8;--ink-4:#8d8e95;
--on-fill:#0b1220;--action:#4a9cf6;--link:#7dd3fc;--ok:#4ade80;--ok-line:#1f4d33;
--danger:#f87171;--danger-ink:#fda4af;--danger-line:#5a2a2f;--quark:#4a9cf6;--q-r:#f06a6a;--q-g:#5fd39a;
--font-sans:system-ui,-apple-system,BlinkMacSystemFont,"Segoe UI",Roboto,Inter,Ubuntu,"Helvetica Neue",sans-serif;
--font-mono:"JetBrains Mono",ui-monospace,SFMono-Regular,Menlo,Monaco,Consolas,monospace;color-scheme:dark}
@media (prefers-color-scheme:light){:root{--bg:#f6f6f8;--bg-nav:#fff;--bg-field:#fff;--bg-raised:#f1f1f4;--line:#e1e2e7;
--line-row:#e1e2e7;--line-control:#c9cad1;--line-strong:#b4b5bd;--ink:#17181c;--ink-2:#2e2f35;--ink-3:#50515a;--ink-4:#64656e;
--on-fill:#fff;--action:#1b66c9;--link:#0b62a3;--ok:#157a3a;--ok-line:#a7dcb8;
--danger:#c8221f;--danger-ink:#b3123a;--danger-line:#f0c2c8;--quark:#1b66c9;--q-r:#c8221f;--q-g:#157a3a;color-scheme:light}}
*{box-sizing:border-box}
body{margin:0;min-height:100vh;display:flex;flex-direction:column;align-items:center;justify-content:center;gap:20px;padding:32px;
background:var(--bg);color:var(--ink);font:13px/1.55 var(--font-sans)}
a{color:var(--link)}a:hover{color:var(--ink)}
.card{width:440px;max-width:100%;background:var(--bg-nav);border:1px solid var(--line);border-radius:12px;padding:32px;
display:flex;flex-direction:column;gap:16px}
.card.center{align-items:center;text-align:center}
.mark{display:inline-flex;align-items:center;gap:9px;font-size:14px;font-weight:600;color:var(--ink)}
.mark svg{color:var(--quark);flex:none}
h1{font-size:20px;line-height:1.3;font-weight:600;margin:0;overflow-wrap:anywhere}
h2{font-size:15px;line-height:1.4;font-weight:600;margin:0;overflow-wrap:anywhere}
p{margin:0}.muted{color:var(--ink-3)}.small{font-size:12px;line-height:1.45}
.head{display:flex;flex-direction:column;gap:4px}
.label{font-size:11px;line-height:1.4;font-weight:600;letter-spacing:.04em;text-transform:uppercase;color:var(--ink-4)}
.button{display:inline-flex;align-items:center;justify-content:center;gap:8px;height:34px;padding:0 14px;border-radius:8px;
border:1px solid transparent;font:500 13px/1 var(--font-sans);cursor:pointer;text-decoration:none;white-space:nowrap;max-width:100%}
.button span{overflow:hidden;text-overflow:ellipsis}
.button:focus-visible,.linkish:focus-visible,a:focus-visible,summary:focus-visible{outline:2px solid var(--action);outline-offset:2px;border-radius:4px}
.button:focus-visible{border-radius:8px}
.primary{background:var(--action);color:var(--on-fill);font-weight:600}.primary:hover{color:var(--on-fill);filter:brightness(1.08)}
.secondary{background:var(--bg-raised);color:var(--ink);border-color:var(--line-control)}.secondary:hover{border-color:var(--line-strong)}
.full{width:100%}
.divider{width:100%;border-top:1px solid var(--line);padding-top:16px}
summary{cursor:pointer;color:var(--link)}
.pill{display:inline-flex;align-items:center;gap:6px;height:22px;padding:0 8px;border:1px solid var(--line-strong);border-radius:999px;font-size:12px;color:var(--ink-2);white-space:nowrap;align-self:flex-start}
.center .pill{align-self:center}
.pill::before{content:"";width:8px;height:8px;border-radius:50%;background:var(--ink-4)}
.pill.failed{border-color:var(--danger-line)}.pill.failed::before{border-radius:2px;background:var(--danger)}
.pill.done{border-color:var(--ok-line)}.pill.done::before{background:var(--ok)}
.box{display:flex;flex-direction:column;border:1px solid var(--line);border-radius:10px;background:var(--bg-raised)}
.box>*{padding:12px 14px}.box>*+*{border-top:1px solid var(--line-row)}
.row{display:flex;align-items:center;gap:10px;min-width:0}.row form{margin:0;width:auto}
.row .grow{flex:1;min-width:0;display:flex;flex-direction:column}
.row .grow>*{overflow:hidden;text-overflow:ellipsis;white-space:nowrap}
.row .end{margin-left:auto;flex:none}
.face{position:relative;flex:none;width:32px;height:32px;border-radius:50%;background:var(--line-strong);color:var(--ink);
display:inline-flex;align-items:center;justify-content:center;font-size:11px;font-weight:600;overflow:hidden}
.face.org{border-radius:8px}
.face.big{width:44px;height:44px;font-size:14px;border-radius:10px}
.face img{position:absolute;inset:0;width:100%;height:100%;object-fit:cover}
.gets{list-style:none;margin:0;padding:0;display:flex;flex-direction:column;gap:6px;color:var(--ink-2)}
.gets li{position:relative;padding-left:18px}
.gets li::before{content:"";position:absolute;left:2px;top:7px;width:6px;height:6px;border-radius:50%;background:var(--ok)}
form{margin:0;width:100%}
.stack{display:flex;flex-direction:column;gap:6px}
.field{width:100%;height:38px;padding:0 12px;border:1px solid var(--line-control);border-radius:8px;background:var(--bg-field);
color:var(--ink);font:500 15px/1 var(--font-mono);letter-spacing:.12em;text-align:center;text-transform:uppercase}
.field:focus{outline:2px solid var(--action);outline-offset:1px}
.field[aria-invalid]{border-color:var(--danger)}
.field.text{font:400 14px/1 var(--font-sans);letter-spacing:0;text-align:left;text-transform:none}
.code{font:600 22px/1.2 var(--font-mono);letter-spacing:.14em;text-align:center;padding:14px;border:1px solid var(--line);border-radius:10px;background:var(--bg-field)}
.error{color:var(--danger-ink)}
.linkish{background:none;border:0;padding:0;font:inherit;color:var(--link);cursor:pointer;text-decoration:underline}
.linkish:hover{color:var(--ink)}
.foot{display:flex;align-items:center;gap:6px;color:var(--ink-3);font-size:12px}.foot form{width:auto}
.actions{display:flex;gap:10px;justify-content:flex-end;flex-wrap:wrap}
.stage{position:relative;width:132px;height:132px;margin:4px auto}
.stage svg{position:absolute;inset:30px;color:var(--quark)}
.base{opacity:.22}.frame{stroke-dasharray:24 76;animation:trace 1.8s linear infinite}
.orbit{position:absolute;inset:0;animation:spin 3.2s linear infinite}
.orbit.b{animation-duration:4.4s;animation-direction:reverse;inset:10px}
.orbit.c{animation-duration:5.6s;inset:-4px}
.q{position:absolute;top:0;left:50%;width:10px;height:10px;margin-left:-5px;border-radius:50%;background:currentColor;box-shadow:0 0 12px currentColor}
.q.r{color:var(--q-r)}.q.g{color:var(--q-g)}.q.b{color:var(--quark)}
.dot{transform-box:fill-box;transform-origin:center;animation:beat 1.6s ease-in-out infinite}.dot.two{animation-delay:.8s}
.bar{width:200px;max-width:100%;height:3px;border-radius:2px;background:var(--line);overflow:hidden}
.bar i{display:block;height:100%;width:40%;background:linear-gradient(90deg,transparent,var(--quark),transparent);animation:sweep 1.4s ease-in-out infinite}
@keyframes trace{from{stroke-dashoffset:0}to{stroke-dashoffset:-100}}
@keyframes spin{to{transform:rotate(360deg)}}
@keyframes beat{50%{transform:scale(1.25)}}
@keyframes sweep{from{transform:translateX(-100%)}to{transform:translateX(250%)}}
@media (prefers-reduced-motion:reduce){*{animation:none!important}.frame{stroke-dasharray:none}}
"#;

/// A whole page: `title` for the tab, `class` for the card (" center" or
/// none), `body` the card's markup, `foot` what sits under the card (who is
/// signed in).
fn page_with(title: &str, class: &str, body: &str, foot: &str) -> Html<String> {
    Html(format!(
        r#"<!doctype html><html lang="en"><head><meta charset="utf-8"><meta name="viewport" content="width=device-width,initial-scale=1">
<title>{title} · Quark Cloud</title><link rel="icon" href="data:image/svg+xml,{icon}"><style>{STYLE}</style></head>
<body><main class="card{class}">{body}</main>{foot}</body></html>"#,
        title = escape(title),
        icon = FAVICON,
    ))
}

/// A short page that says one thing, centred.
pub fn page(title: &str, body: &str) -> Html<String> {
    page_with(title, " center", body, "")
}

const FAVICON: &str = "%3Csvg xmlns='http://www.w3.org/2000/svg' viewBox='0 0 100 100'%3E%3Cpath d='M60 12 H36 Q12 12 12 36 V64 Q12 88 36 88 H64 Q88 88 88 64 V40' fill='none' stroke='%234a9cf6' stroke-width='15'/%3E%3Ccircle cx='40' cy='60' r='11' fill='%234a9cf6'/%3E%3Ccircle cx='80' cy='20' r='13' fill='%234a9cf6'/%3E%3C/svg%3E";

const GITHUB: &str = r#"<svg viewBox="0 0 16 16" width="16" height="16" aria-hidden="true"><path fill="currentColor" d="M8 0C3.58 0 0 3.58 0 8c0 3.54 2.29 6.53 5.47 7.59.4.07.55-.17.55-.38 0-.19-.01-.82-.01-1.49-2.01.37-2.53-.49-2.69-.94-.09-.23-.48-.94-.82-1.13-.28-.15-.68-.52-.01-.53.63-.01 1.08.58 1.23.82.72 1.21 1.87.87 2.33.66.07-.52.28-.87.51-1.07-1.78-.2-3.64-.89-3.64-3.95 0-.87.31-1.59.82-2.15-.08-.2-.36-1.02.08-2.12 0 0 .67-.21 2.2.82.64-.18 1.32-.27 2-.27s1.36.09 2 .27c1.53-1.04 2.2-.82 2.2-.82.44 1.1.16 1.92.08 2.12.51.56.82 1.27.82 2.15 0 3.07-1.87 3.75-3.65 3.95.29.25.54.73.54 1.48 0 1.07-.01 1.93-.01 2.2 0 .21.15.46.55.38A8.01 8.01 0 0 0 16 8c0-4.42-3.58-8-8-8Z"/></svg>"#;

fn continue_with_github() -> String {
    format!(
        r#"<a class="button primary full" href="/auth/web/start">{GITHUB}Continue with GitHub</a>"#
    )
}

/// A person as a page names them: their GitHub picture beside their name.
#[derive(Clone, Copy)]
pub struct Person<'a> {
    pub name: &'a str,
    pub login: Option<&'a str>,
    pub avatar_url: Option<&'a str>,
}

impl<'a> From<&'a crate::db::User> for Person<'a> {
    fn from(u: &'a crate::db::User) -> Self {
        Person {
            name: &u.name,
            login: u.login.as_deref(),
            avatar_url: u.avatar_url.as_deref(),
        }
    }
}

impl Person<'_> {
    /// "@dana-okafor", or their name without a GitHub login. Escaped.
    fn handle(&self) -> String {
        match self.login {
            Some(l) => format!("@{}", escape(l)),
            None => escape(self.name),
        }
    }
}

/// Up to two letters that stand for a name: "Acme Robotics" is "AR".
fn initials(name: &str) -> String {
    name.split(|c: char| !c.is_alphanumeric())
        .filter_map(|w| w.chars().next())
        .take(2)
        .flat_map(char::to_uppercase)
        .collect()
}

/// A person's mark: their GitHub picture over their initials, which show
/// while it loads and when it can't.
fn face(p: &Person) -> String {
    let img = match p.avatar_url {
        Some(url) if url.starts_with("https://") => format!(
            r#"<img src="{}" alt="" referrerpolicy="no-referrer" onerror="this.remove()">"#,
            escape(url)
        ),
        _ => String::new(),
    };
    format!(
        r#"<span class="face" aria-hidden="true">{}{img}</span>"#,
        escape(&initials(p.name)),
    )
}

/// An org's mark: its initials on a tile.
fn org_face(name: &str, big: bool) -> String {
    format!(
        r#"<span class="face org{}" aria-hidden="true">{}</span>"#,
        if big { " big" } else { "" },
        escape(&initials(name)),
    )
}

/// Under the card: who is signed in, and signing out.
fn signed_in_foot(me: &Person) -> String {
    format!(
        r#"<div class="foot" data-testid="signed-in"><span>Signed in as {}</span><span aria-hidden="true">·</span>
<form method="post" action="/auth/web/logout"><button class="linkish" type="submit">Sign out</button></form></div>"#,
        me.handle()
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
    page_with(
        "Sign in",
        "",
        &format!(
            r#"{MARK}<div class="head"><h1>Sign in to Quark Cloud</h1>
<p class="muted">Quark uses your GitHub account to know who you are.</p></div>
{button}
<div class="box" data-testid="what-quark-gets"><div class="stack"><span class="label">What Quark gets from GitHub</span>
<ul class="gets"><li>Your name, username and picture.</li><li>Nothing else. No access to your repositories or organizations.</li></ul>
<p class="small muted">Repository access is granted later and separately, by an admin, for the repositories they choose.</p></div></div>
<div class="divider small"><a href="/device">Signing in another device? Enter its code</a></div>{test}"#,
            button = continue_with_github()
        ),
        "",
    )
}

/// Signing in as a made-up test person (a Quark Cloud on this machine);
/// `login` fills the name in, such as the login an invitation is for.
fn test_person_form(login: Option<&str>) -> String {
    format!(
        r#"<form class="divider stack" method="get" action="/auth/web/test" data-testid="test-person">
<p class="small muted">Testing on this machine: sign in as a made-up person, such as someone you invited.</p>
<div class="row"><input class="field text" name="login" placeholder="dana" value="{}" pattern="[A-Za-z0-9\-]{{1,39}}" spellcheck="false" aria-label="Test person's name" required>
<button class="button secondary" type="submit">Sign in as a test person</button></div></form>"#,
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
            continue_with_github()
        ),
    )
}

/// GitHub sent the person back, but then wouldn't say who they are.
pub fn sign_in_refused() -> Html<String> {
    page(
        "Sign-in didn't finish",
        &format!(
            r#"{MARK}<span class="pill failed">Sign-in didn't finish</span>
<h2>GitHub didn't confirm your account</h2>
<p class="muted">Nothing was changed. Try again. If it keeps happening, ask someone who runs this Quark Cloud to look at its log, which has GitHub's reason.</p>
{}"#,
            continue_with_github()
        ),
    )
}

/// GitHub signed the person in, but this Quark Cloud doesn't know them.
pub fn invite_only() -> Html<String> {
    page(
        "This Quark Cloud is invite-only",
        &format!(
            r#"{MARK}<span class="pill failed">Invite-only</span>
<h2>This Quark Cloud is invite-only</h2>
<p class="muted">Your GitHub account isn't on its list. Ask someone who runs it to add you, or to invite you to their org, then sign in again.</p>
{}"#,
            continue_with_github()
        ),
    )
}

/// The Quark loading animation (the app's `QuarkLoader`): the mark with its
/// quarks in orbit.
const LOADER: &str = r##"<div class="stage" aria-hidden="true"><div class="orbit"><span class="q r"></span></div><div class="orbit b"><span class="q g"></span></div><div class="orbit c"><span class="q b"></span></div>
<svg viewBox="0 0 100 100"><path class="base" d="M60 12 H36 Q12 12 12 36 V64 Q12 88 36 88 H64 Q88 88 88 64 V40" fill="none" stroke="currentColor" stroke-width="15" stroke-linejoin="round"/><path class="frame" pathLength="100" d="M60 12 H36 Q12 12 12 36 V64 Q12 88 36 88 H64 Q88 88 88 64 V40" fill="none" stroke="currentColor" stroke-width="15" stroke-linejoin="round"/><circle class="dot" cx="40" cy="60" r="11" fill="currentColor"/><circle class="dot two" cx="80" cy="20" r="13" fill="currentColor"/></svg></div>"##;

/// The person's first Cluster is being made; the page reloads itself.
pub fn getting_ready(login: &str) -> Html<String> {
    page(
        "Getting Quark ready",
        &format!(
            r#"{LOADER}<h1>Getting Quark ready</h1>
<p class="muted" role="status">Making a place for your projects to run. This happens once and usually takes a minute or two.</p>
<div class="bar" aria-hidden="true"><i></i></div>
<p class="small muted">Signed in as {who}. Quark opens by itself when it's ready, and this keeps going if you close the tab.</p>"#,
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

/// "a member", "an admin". A viewer joins as a member does.
fn role_phrase(role: quark_auth::Role) -> &'static str {
    match role {
        quark_auth::Role::Admin => "an admin",
        quark_auth::Role::Member | quark_auth::Role::Viewer => "a member",
    }
}

/// Invitations that name the person, each joined with one press.
fn waiting_list(waiting: &[crate::db::Waiting]) -> String {
    let rows: String = waiting
        .iter()
        .map(|w| {
            format!(
                r#"<div class="row">{face}<span class="grow"><strong>{org}</strong><span class="small muted">{by} invited you as {role}</span></span>
<form method="post" action="/invitations/{id}/join" class="end"><button class="button secondary" type="submit" aria-label="Join {org}">Join</button></form></div>"#,
                face = org_face(&w.org_name, false),
                org = escape(&w.org_name),
                by = escape(&w.invited_by),
                role = role_phrase(w.role),
                id = escape(&w.id),
            )
        })
        .collect();
    format!(r#"<div class="box" data-testid="waiting">{rows}</div>"#)
}

fn new_org_form() -> &'static str {
    r#"<form class="stack" method="post" action="/orgs" data-testid="new-org"><label class="stack"><strong>Org name</strong>
<input class="field text" name="name" maxlength="100" placeholder="Acme Robotics" autocomplete="organization" required></label>
<p class="small muted">Use your company or team name. You can change it later.</p>
<button class="button primary full" type="submit" style="margin-top:8px">Create org</button></form>"#
}

/// `/` for someone in no org yet: join one that invited them, or name
/// their own.
pub fn set_up(me: &Person, waiting: &[crate::db::Waiting]) -> Html<String> {
    let foot = signed_in_foot(me);
    let form = new_org_form();
    if waiting.is_empty() {
        return page_with(
            "Name your org",
            "",
            &format!(
                r#"{MARK}<div class="head"><h1>Name your org</h1>
<p class="muted">An org holds your projects, the people you invite and the agents you allow. You will be its owner.</p></div>
{form}
<p class="divider small muted">Were you invited to an org? Open the link in your invitation instead, or ask an admin for a new one.</p>"#
            ),
            &foot,
        );
    }
    page_with(
        "You have been invited",
        "",
        &format!(
            r#"{MARK}<div class="head"><h1>You have been invited</h1>
<p class="muted">Join an org you were invited to, or start your own.</p></div>
{invited}
<details class="divider"><summary class="small">Not what you are here for? Create an org instead</summary><div style="padding-top:14px">{form}</div></details>"#,
            invited = waiting_list(waiting),
        ),
        &foot,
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
pub fn choose_org(me: &Person, orgs: &[OrgChoice], waiting: &[crate::db::Waiting]) -> Html<String> {
    let rows: String = orgs
        .iter()
        .map(|o| {
            format!(
                r#"<div class="row">{face}<span class="grow"><strong>{name}</strong><span class="small muted">You're {role}</span></span><a class="button secondary end" href="/?org={id}" aria-label="Open {name}">Open</a></div>"#,
                face = org_face(o.name, false),
                id = escape(o.id),
                name = escape(o.name),
                role = escape(o.role),
            )
        })
        .collect();
    let invited = if waiting.is_empty() {
        String::new()
    } else {
        format!(
            r#"<div class="stack"><span class="label">You have also been invited to</span>{}</div>"#,
            waiting_list(waiting)
        )
    };
    page_with(
        "Choose an org",
        "",
        &format!(
            r#"{MARK}<h1>Choose an org</h1>
<div class="box" data-testid="orgs">{rows}</div>
{invited}<details class="divider"><summary class="small">Create another org</summary><div style="padding-top:14px">{form}</div></details>"#,
            form = new_org_form(),
        ),
        &signed_in_foot(me),
    )
}

/// `/` for a viewer of an org with no projects yet: they start none.
pub fn nothing_yet(org: &str) -> Html<String> {
    let org = escape(org);
    page(
        "Nothing here yet",
        &format!(
            r#"{MARK}<h2>{org} has no projects yet</h2>
<p class="muted">You can see {org}'s projects once its people start them.</p>
<a class="button primary" href="/console/">Open the console</a>"#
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
    pub role: quark_auth::Role,
    /// The GitHub login the invitation is for, when it names one.
    pub for_login: Option<&'a str>,
    /// The signed-in person; `None` when nobody is signed in.
    pub me: Option<Person<'a>>,
    /// When the invitation stops working.
    pub expires: Option<time::OffsetDateTime>,
    /// Signed out, also offer signing in as a test person (this machine only).
    pub test_people: bool,
}

/// "Dec 20".
fn day(t: time::OffsetDateTime) -> String {
    let month = match t.month() {
        time::Month::January => "Jan",
        time::Month::February => "Feb",
        time::Month::March => "Mar",
        time::Month::April => "Apr",
        time::Month::May => "May",
        time::Month::June => "Jun",
        time::Month::July => "Jul",
        time::Month::August => "Aug",
        time::Month::September => "Sep",
        time::Month::October => "Oct",
        time::Month::November => "Nov",
        time::Month::December => "Dec",
    };
    format!("{month} {}", t.day())
}

pub fn invitation(v: &InviteView) -> Html<String> {
    let org = escape(v.org);
    let code = escape(v.code);
    let gets = match v.role {
        quark_auth::Role::Admin => [
            "Create and run your own projects in Quark.".to_string(),
            format!("Invite people, and choose the agents and connections {org} allows."),
            format!("See {org}'s projects and usage."),
        ],
        _ => [
            "Create and run your own projects in Quark.".to_string(),
            format!("Use the agents {org} allows, signed in with your own accounts."),
            "Your projects are private to you.".to_string(),
        ],
    };
    let gets: String = gets.iter().map(|g| format!("<li>{g}</li>")).collect();
    // An invitation that names a GitHub account is only for that account.
    let for_other = match (v.for_login, &v.me) {
        (Some(f), Some(me)) => !me.login.is_some_and(|l| l.eq_ignore_ascii_case(f)),
        _ => false,
    };
    let (who, action) = match &v.me {
        None => (
            String::new(),
            format!(
                r#"{}<p class="small muted">Sign in to join. You come back here afterwards.</p>{}"#,
                continue_with_github(),
                if v.test_people {
                    test_person_form(v.for_login)
                } else {
                    String::new()
                }
            ),
        ),
        Some(me) => {
            let row = format!(
                r#"<div class="box" data-testid="invitee"><div class="row">{face}<span class="grow"><strong>{name}</strong><span class="small muted">{on}</span></span>
<form method="post" action="/auth/web/logout?next=/invite/{code}" class="end"><button class="linkish small" type="submit">Not you?</button></form></div></div>"#,
                face = face(me),
                name = escape(me.name),
                on = match me.login {
                    Some(l) => format!("@{} on GitHub", escape(l)),
                    None => "Signed in".to_string(),
                },
            );
            let action = if for_other {
                format!(
                    r#"<p class="small error" role="alert">This invitation is for @{} on GitHub. Switch to that account to join.</p>
<form method="post" action="/auth/web/logout?next=/invite/{code}"><button class="button primary full" type="submit">Switch account</button></form>"#,
                    escape(v.for_login.unwrap_or_default()),
                )
            } else {
                format!(
                    r#"<form method="post" action="/invite/{code}"><button class="button primary full" type="submit"><span>Join {org}</span></button></form>"#
                )
            };
            (row, action)
        }
    };
    let note = match (v.for_login.is_some(), v.expires.map(day)) {
        (true, Some(d)) => format!("This invitation is for you only and expires on {d}."),
        (true, None) => "This invitation is for you only.".to_string(),
        (false, Some(d)) => format!("This invitation works once and expires on {d}."),
        (false, None) => "This invitation works once.".to_string(),
    };
    page_with(
        &format!("Join {}", v.org),
        "",
        &format!(
            r#"{MARK}<div class="row">{tile}<span class="grow"><span class="muted">{inviter} invited you to</span><h1 style="white-space:normal">{org}</h1></span></div>
{who}
<div class="stack"><strong>You will join as {role}</strong><ul class="gets">{gets}</ul></div>
{action}
<p class="small muted">{note}</p>"#,
            tile = org_face(v.org, true),
            inviter = escape(v.invited_by),
            role = role_phrase(v.role),
        ),
        "",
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

/// What `/device` shows.
pub enum DeviceView<'a> {
    /// Nobody is signed in: sign in first, then come back.
    SignedOut,
    /// Asking for the code the other device shows; `error` says why the
    /// last one didn't work.
    Enter {
        code: &'a str,
        error: Option<&'a str>,
    },
    /// A device is waiting on this code: who it would sign in as, and where.
    Confirm {
        /// The code as the device shows it, "BCDF-GHJK".
        code: &'a str,
        /// The device's own name, "Quark for Mac".
        device: &'a str,
        me: Person<'a>,
        /// The org the person works in, when they are in one.
        org: Option<&'a str>,
    },
}

/// `/device`: approve another device's sign-in by the code it shows.
pub fn device(view: &DeviceView) -> Html<String> {
    match view {
        DeviceView::SignedOut => page_with(
            "Sign in another device",
            "",
            &format!(
                r#"{MARK}<div class="head"><h1>Sign in another device</h1>
<p class="muted">Sign in here first. Then you check the code your other device shows and connect it.</p></div>
{}"#,
                continue_with_github()
            ),
            "",
        ),
        DeviceView::Enter { code, error } => page_with(
            "Sign in another device",
            "",
            &format!(
                r#"{MARK}<div class="head"><h1>Sign in another device</h1>
<p class="muted">Enter the eight-letter code your other device shows.</p></div>
<form class="stack" method="get" action="/device">
<input class="field" name="code" value="{code}" placeholder="BCDF-GHJK" autocomplete="one-time-code" autocapitalize="characters" spellcheck="false" aria-label="Code from your other device"{invalid} autofocus required>
{err}<button class="button primary full" type="submit" style="margin-top:8px">Continue</button></form>
<p class="small muted">Only enter a code from a device of your own, one you just asked to sign in.</p>"#,
                code = escape(code),
                invalid = if error.is_some() {
                    r#" aria-invalid="true" aria-describedby="code-error""#
                } else {
                    ""
                },
                err = error
                    .map(|e| format!(
                        r#"<p class="small error" id="code-error" role="alert">{}</p>"#,
                        escape(e)
                    ))
                    .unwrap_or_default(),
            ),
            "",
        ),
        DeviceView::Confirm {
            code,
            device,
            me,
            org,
        } => {
            let device = escape(device);
            let code = escape(code);
            let on = match (me.login, org) {
                (Some(l), Some(o)) => format!("@{} · {}", escape(l), escape(o)),
                (Some(l), None) => format!("@{}", escape(l)),
                (None, Some(o)) => escape(o),
                (None, None) => "Signed in".to_string(),
            };
            page_with(
                "Connect a device",
                "",
                &format!(
                    r#"{MARK}<div class="head"><span class="label">A device wants to sign in as you</span><h1>Connect {device}?</h1></div>
<div class="stack"><span class="small muted">Check this code matches the one on your device</span><div class="code" data-testid="device-code">{code}</div></div>
<div class="box"><div class="row">{face}<span class="grow"><strong>{name}</strong><span class="small muted">{on}</span></span>
<form method="post" action="/auth/web/logout" class="end"><button class="linkish small" type="submit">Not you?</button></form></div></div>
<ul class="gets"><li>It can open your projects and act as you in Quark Cloud.</li><li>You can sign it out any time from Your account, under Devices.</li></ul>
<form method="post" action="/device" class="actions"><input type="hidden" name="code" value="{code}">
<a class="button secondary" href="/">Don't connect</a><button class="button primary" type="submit"><span>Connect {device}</span></button></form>
<p class="small muted">Only approve if you started this yourself, just now. The code stops working ten minutes after your device showed it.</p>"#,
                    face = face(me),
                    name = escape(me.name),
                ),
                "",
            )
        }
    }
}

pub fn device_done(device: &str) -> Html<String> {
    page(
        "Device connected",
        &format!(
            r#"{MARK}<span class="pill done">Connected</span>
<h2>{} is connected</h2>
<p class="muted">You can go back to it now. Sign it out any time from <a href="/console/account">Your account</a>, under Devices.</p>"#,
            escape(device)
        ),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn dana() -> Person<'static> {
        Person {
            name: "Dana <Okafor>",
            login: Some("dana-okafor"),
            avatar_url: Some("https://avatars.githubusercontent.com/u/1?v=4&s=64"),
        }
    }

    fn invite<'a>(me: Option<Person<'a>>, for_login: Option<&'a str>) -> InviteView<'a> {
        let expires = time::Date::from_calendar_date(2026, time::Month::December, 20)
            .expect("a date")
            .midnight()
            .assume_utc();
        InviteView {
            code: "inv_abc",
            org: "A&B <Co>",
            invited_by: "\"Eve\"",
            role: quark_auth::Role::Member,
            for_login,
            me,
            expires: Some(expires),
            test_people: false,
        }
    }

    #[test]
    fn invitation_text_is_escaped() {
        let html = invitation(&invite(Some(dana()), Some("dana-okafor"))).0;
        assert!(html.contains("A&amp;B &lt;Co&gt;"));
        assert!(html.contains("&quot;Eve&quot; invited you to"));
        assert!(html.contains("Dana &lt;Okafor&gt;"));
        assert!(!html.contains("<Okafor>"));
        assert!(html.contains("u/1?v=4&amp;s=64"));
    }

    #[test]
    fn invitation_says_who_joins_as_what_and_until_when() {
        let html = invitation(&invite(Some(dana()), Some("Dana-Okafor"))).0;
        assert!(html.contains("@dana-okafor on GitHub"));
        assert!(html.contains("You will join as a member"));
        assert!(html.contains(r#"action="/invite/inv_abc""#));
        assert!(html.contains("for you only and expires on Dec 20."));
        let open = invitation(&invite(Some(dana()), None)).0;
        assert!(open.contains("works once and expires on Dec 20."));
    }

    #[test]
    fn invitation_for_another_account_offers_switching_not_joining() {
        let html = invitation(&invite(Some(dana()), Some("priya-nair"))).0;
        assert!(html.contains("This invitation is for @priya-nair on GitHub"));
        assert!(html.contains("Switch account"));
        assert!(!html.contains(r#"action="/invite/inv_abc""#));
    }

    #[test]
    fn invitation_signed_out_asks_for_sign_in() {
        let html = invitation(&invite(None, None)).0;
        assert!(html.contains("Continue with GitHub"));
        assert!(!html.contains(r#"action="/invite/inv_abc""#));
    }

    #[test]
    fn device_page_asks_for_sign_in_first() {
        assert!(device(&DeviceView::SignedOut)
            .0
            .contains("Continue with GitHub"));
        let signed = device(&DeviceView::Enter {
            code: "bcdf-ghjk",
            error: Some("No <code>"),
        })
        .0;
        assert!(signed.contains(r#"value="bcdf-ghjk""#));
        assert!(signed.contains("No &lt;code&gt;"));
    }

    #[test]
    fn device_page_names_the_device_before_connecting_it() {
        let html = device(&DeviceView::Confirm {
            code: "BCDF-GHJK",
            device: "Quark <Mac>",
            me: dana(),
            org: Some("Acme"),
        })
        .0;
        assert!(html.contains("Connect Quark &lt;Mac&gt;?"));
        assert!(html.contains(r#"name="code" value="BCDF-GHJK""#));
        assert!(html.contains("@dana-okafor · Acme"));
    }

    #[test]
    fn first_visit_names_an_org_or_shows_who_invited() {
        let me = dana();
        assert!(set_up(&me, &[]).0.contains("Name your org"));
        let waiting = [crate::db::Waiting {
            id: "inv_1".into(),
            org_id: "org_1".into(),
            org_name: "Acme Robotics".into(),
            role: quark_auth::Role::Viewer,
            invited_by: "Dana".into(),
        }];
        let html = set_up(&me, &waiting).0;
        assert!(html.contains("You have been invited"));
        assert!(html.contains(">AR<"));
        assert!(html.contains("Dana invited you as a member"));
        assert!(html.contains("Signed in as @dana-okafor"));
    }

    #[test]
    fn initials_are_two_letters_at_most() {
        assert_eq!(initials("Acme Robotics Ltd"), "AR");
        assert_eq!(initials("mattsanchez"), "M");
        assert_eq!(initials("  "), "");
    }
}
