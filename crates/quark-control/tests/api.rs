//! The control plane's API end to end against a real Postgres.
//!
//! Runs when `QUARK_CONTROL_TEST_DATABASE_URL` is set (CI starts a Postgres
//! service; locally `docker run -e POSTGRES_PASSWORD=pw -p 5432:5432
//! postgres:17` and `postgres://postgres:pw@127.0.0.1/postgres`), and is
//! skipped otherwise.

use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use axum::body::Body;
use axum::http::{Request, StatusCode};
use base64::engine::general_purpose::STANDARD as B64STD;
use base64::engine::general_purpose::URL_SAFE_NO_PAD as B64;
use base64::Engine;
use http_body_util::BodyExt;
use quark_auth::{Issuer, Jwks, KeyPair, Role, TokenKind, Verifier};
use quark_control::db::{Db, DbConfig};
use quark_control::github::{GitHubApp, GitHubPerson, Installation, InstallationToken};
use quark_control::idp::{Identity, IdentityProvider};
use quark_control::App;
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use time::OffsetDateTime;
use tower::ServiceExt;

const URL: &str = "https://cp.test";

/// Signs in whoever the code names: `code` is `<subject>:<login>`.
struct FakeIdp;

#[async_trait]
impl IdentityProvider for FakeIdp {
    fn name(&self) -> &'static str {
        "github"
    }
    fn authorize_url(&self, state: &str, callback: &str) -> String {
        format!("https://idp.test/authorize?state={state}&redirect_uri={callback}")
    }
    async fn identify(&self, code: &str, _callback: &str) -> anyhow::Result<Identity> {
        anyhow::ensure!(code != "refused", "GitHub answered 403 Forbidden");
        let (subject, login) = code.split_once(':').expect("subject:login");
        Ok(Identity {
            subject: subject.into(),
            login: Some(login.into()),
            name: format!("Person {login}"),
            // GitHub App sign-in: an expiring user token pair.
            github: Some(quark_control::idp::GitHubUserToken {
                id: subject.parse().unwrap_or(1),
                login: login.into(),
                access_token: format!("ghu_{login}"),
                refresh_token: format!("ghr_{login}"),
                expires_in: 28800,
                refresh_token_expires_in: 15897600,
            }),
        })
    }
}

/// The App is installed on each person's own account, as installation
/// `<their numeric id>`; tokens name the installation.
struct FakeGitHub;

#[async_trait]
impl GitHubApp for FakeGitHub {
    fn ready(&self) -> bool {
        true
    }
    async fn install_url(&self) -> anyhow::Result<Option<String>> {
        Ok(Some(
            "https://github.com/apps/quark-test/installations/new".into(),
        ))
    }
    async fn linkable(&self, p: &GitHubPerson) -> anyhow::Result<Vec<Installation>> {
        Ok(vec![Installation {
            id: (p.id.parse::<u128>().unwrap() % 1_000_000_000_000) as i64,
            account: p.login.clone(),
            kind: "User".into(),
        }])
    }
    async fn token(&self, installation: i64) -> anyhow::Result<InstallationToken> {
        Ok(InstallationToken {
            token: format!("ghs_{installation}"),
            expires_at: OffsetDateTime::now_utc() + Duration::from_secs(3600),
        })
    }
}

async fn app() -> Option<axum::Router> {
    app_with(Arc::new(FakeIdp)).await
}

async fn app_with(idp: Arc<dyn quark_control::idp::IdentityProvider>) -> Option<axum::Router> {
    let url = std::env::var("QUARK_CONTROL_TEST_DATABASE_URL").ok()?;
    let db = Db::connect(&DbConfig {
        url,
        tls: false,
        ca_pem: None,
    })
    .await
    .expect("test database");
    let app = Arc::new(App {
        db,
        issuer: Issuer::new(URL, KeyPair::generate().unwrap()),
        idp,
        github: Arc::new(FakeGitHub),
        clusters: None,
        sites: Arc::new(FakeSites),
        openai: Arc::new(FakeOpenAi),
        kiro: Arc::new(FakeKiro),
        sign_in: Default::default(),
        push: Arc::new(quark_control::push::NotConfigured),
    });
    Some(quark_control::router(app))
}

/// An org's tracker turned on or off at the edge: org, kind, host, runtimes.
type TrackerCall = (String, String, Option<String>, Vec<String>);

/// OpenAI's device sign-in: code `ready` finishes as Jane's Pro account,
/// `noaccount` as tokens naming no ChatGPT account, any other is pending.
#[derive(Default)]
struct FakeOpenAi;

#[async_trait]
impl quark_control::chatgpt::OpenAiAuth for FakeOpenAi {
    async fn start(&self) -> anyhow::Result<quark_control::chatgpt::DeviceCode> {
        Ok(quark_control::chatgpt::DeviceCode {
            device_auth_id: "dev_1".into(),
            user_code: "ABCD-1234".into(),
            verification_uri: "https://auth.openai.com/codex/device".into(),
            interval: 5,
        })
    }
    async fn finish(
        &self,
        _device_auth_id: &str,
        user_code: &str,
    ) -> anyhow::Result<Option<quark_control::chatgpt::Tokens>> {
        use base64::Engine as _;
        let b = |v: serde_json::Value| {
            base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(v.to_string())
        };
        let id = |claims: serde_json::Value| format!("{}.{}.sig", b(json!({})), b(claims));
        let id_token = match user_code {
            "ready" => id(json!({"email": "jane@example.com",
                "https://api.openai.com/auth": {"chatgpt_account_id": "acc-1", "chatgpt_plan_type": "pro"}})),
            "noaccount" => id(json!({"email": "jane@example.com"})),
            _ => return Ok(None),
        };
        Ok(Some(quark_control::chatgpt::Tokens {
            access_token: "at-secret".into(),
            refresh_token: "rt-secret".into(),
            id_token,
            expires_in: Some(864000),
        }))
    }
}

/// AWS's device sign-in for Kiro: the device code "ready" is approved,
/// "refused" was denied, any other is still waiting.
struct FakeKiro;

#[async_trait]
impl quark_control::kiro_sso::KiroAuth for FakeKiro {
    async fn start(&self) -> anyhow::Result<quark_control::kiro_sso::DeviceCode> {
        let pending = |code: &str| {
            quark_control::kiro_sso::Pending {
                region: "us-east-1".into(),
                start_url: quark_control::kiro_sso::BUILDER_ID_START_URL.into(),
                client_id: "cid".into(),
                client_secret: "csecret".into(),
                device_code: code.into(),
            }
            .encode()
        };
        Ok(quark_control::kiro_sso::DeviceCode {
            user_code: "WXYZ-1234".into(),
            verification_uri: "https://device.sso.us-east-1.amazonaws.com/?user_code=WXYZ-1234"
                .into(),
            interval: 5,
            pending: pending("waiting"),
        })
    }
    async fn finish(
        &self,
        p: &quark_control::kiro_sso::Pending,
    ) -> anyhow::Result<Option<quark_control::kiro_sso::Tokens>> {
        match p.device_code.as_str() {
            "ready" => Ok(Some(quark_control::kiro_sso::Tokens {
                access_token: "aoa-secret".into(),
                refresh_token: "aor-secret".into(),
                expires_in: Some(3600),
            })),
            "refused" => anyhow::bail!("AWS refused the sign-in (access_denied)"),
            _ => Ok(None),
        }
    }
}

/// Jira sites: acme is one, down can't be reached, any other is no site.
struct FakeSites;

#[async_trait]
impl quark_control::trackers::Sites for FakeSites {
    async fn jira_site(&self, host: &str) -> anyhow::Result<bool> {
        match host {
            "acme.atlassian.net" => Ok(true),
            "down.atlassian.net" => anyhow::bail!("timed out"),
            _ => Ok(false),
        }
    }
    async fn signs_in(
        &self,
        _kind: &str,
        host: &str,
        _email: Option<&str>,
        token: &str,
    ) -> anyhow::Result<bool> {
        anyhow::ensure!(
            host == "acme.atlassian.net" || host == "api.linear.app",
            "asked {host}"
        );
        Ok(!token.starts_with("refused"))
    }
}

async fn call(
    r: &axum::Router,
    method: &str,
    path: &str,
    token: Option<&str>,
    body: Option<Value>,
) -> (StatusCode, Value, Option<String>) {
    let mut b = Request::builder().method(method).uri(path);
    if let Some(t) = token {
        b = b.header("authorization", format!("Bearer {t}"));
    }
    let req = match body {
        Some(v) => b
            .header("content-type", "application/json")
            .body(Body::from(v.to_string())),
        None => b.body(Body::empty()),
    }
    .unwrap();
    let res = r.clone().oneshot(req).await.unwrap();
    let status = res.status();
    let location = res
        .headers()
        .get("location")
        .map(|l| l.to_str().unwrap().to_string());
    let bytes = res.into_body().collect().await.unwrap().to_bytes();
    let v = serde_json::from_slice(&bytes).unwrap_or(Value::Null);
    (status, v, location)
}

fn query(url: &str, key: &str) -> Option<String> {
    url::Url::parse(url)
        .unwrap()
        .query_pairs()
        .find(|(k, _)| k == key)
        .map(|(_, v)| v.into_owned())
}

static N: AtomicU64 = AtomicU64::new(0);

/// Held for the whole length of every test that marks an organisation
/// as being deleted or runs a deletion round: those work on every
/// organisation in the shared database, so they must not run beside
/// another such test.
static ORG_DELETION: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

/// A unique person for this run.
fn person() -> String {
    let n = N.fetch_add(1, Ordering::SeqCst);
    let t = OffsetDateTime::now_utc().unix_timestamp_nanos();
    format!("{t}{n}:user{t}{n}")
}

/// Sign `who` (`subject:login`) in the way the app does; returns the
/// token pair.
async fn sign_in(r: &axum::Router, who: &str) -> Value {
    sign_in_via(
        r,
        who,
        "redirect_uri=http%3A%2F%2F127.0.0.1%3A4444%2Fcb",
        "http://127.0.0.1:4444/cb?",
    )
    .await
}

async fn sign_in_via(r: &axum::Router, who: &str, redirect: &str, comes_back: &str) -> Value {
    // The tests share one database: the allowlist test stores a rule
    // that refuses fresh people for a while. Retry until it is back
    // to open.
    for attempt in 0..20 {
        if let Some(v) = sign_in_once(r, who, redirect, comes_back).await {
            return v;
        }
        assert!(attempt < 19, "sign-in refused for {who}");
        tokio::time::sleep(Duration::from_millis(200)).await;
    }
    unreachable!()
}

async fn sign_in_once(
    r: &axum::Router,
    who: &str,
    redirect: &str,
    comes_back: &str,
) -> Option<Value> {
    let verifier = "v".repeat(20) + &B64.encode(who.as_bytes()) + &"x".repeat(20);
    let challenge = B64.encode(Sha256::digest(verifier.as_bytes()));
    let (s, _, loc) = call(
        r,
        "GET",
        &format!(
            "/v1/auth/github/start?{redirect}&code_challenge={challenge}&state=app1&device=test"
        ),
        None,
        None,
    )
    .await;
    assert_eq!(s, StatusCode::SEE_OTHER);
    let state = query(&loc.unwrap(), "state").unwrap();
    let (s, _, loc) = call(
        r,
        "GET",
        &format!("/v1/auth/github/callback?code={who}&state={state}"),
        None,
        None,
    )
    .await;
    assert_eq!(s, StatusCode::SEE_OTHER);
    let back = loc.unwrap();
    if !back.starts_with(comes_back) {
        return None;
    }
    assert_eq!(query(&back, "state").as_deref(), Some("app1"));
    let code = query(&back, "code").unwrap();

    // The right verifier trades the code once.
    let (s, v, _) = call(
        r,
        "POST",
        "/v1/auth/token",
        None,
        Some(json!({"code": code, "code_verifier": verifier})),
    )
    .await;
    assert_eq!(s, StatusCode::OK, "{v}");
    let (s, _, _) = call(
        r,
        "POST",
        "/v1/auth/token",
        None,
        Some(json!({"code": code, "code_verifier": verifier})),
    )
    .await;
    assert_eq!(s, StatusCode::UNAUTHORIZED, "a code works once");
    Some(v)
}

#[tokio::test]
async fn sign_in_org_data_plane_and_tokens() {
    let Some(r) = app().await else {
        eprintln!("skipped: QUARK_CONTROL_TEST_DATABASE_URL not set");
        return;
    };
    let ada = sign_in(&r, &person()).await;
    let at = ada["access_token"].as_str().unwrap();

    let (s, me, _) = call(&r, "GET", "/v1/me", Some(at), None).await;
    assert_eq!(s, StatusCode::OK);
    assert_eq!(me["orgs"], json!([]));
    assert_eq!(
        call(&r, "GET", "/v1/me", None, None).await.0,
        StatusCode::UNAUTHORIZED
    );

    let (s, org, _) = call(
        &r,
        "POST",
        "/v1/orgs",
        Some(at),
        Some(json!({"name": "Team A"})),
    )
    .await;
    assert_eq!(s, StatusCode::CREATED);
    let org = org["id"].as_str().unwrap().to_string();

    // A data plane, registered by its core.
    let (s, made, _) = call(
        &r,
        "POST",
        &format!("/v1/orgs/{org}/data-planes"),
        Some(at),
        Some(json!({"name": "team-a", "region": "us-west-2"})),
    )
    .await;
    assert_eq!(s, StatusCode::CREATED, "{made}");
    let dp = made["data_plane"]["id"].as_str().unwrap().to_string();
    let code = made["registration_code"].as_str().unwrap();
    assert_eq!(made["data_plane"]["status"], "pending");

    // No user token for a data plane that hasn't registered.
    let (s, _, _) = call(
        &r,
        "POST",
        "/v1/tokens",
        Some(at),
        Some(json!({"data_plane": dp})),
    )
    .await;
    assert_eq!(s, StatusCode::NOT_FOUND);

    let core_key = KeyPair::generate().unwrap();
    let reg = json!({"code": code, "jwk": core_key.public(),
                     "address": "https://core.test/dp", "version": "0.4.1"});
    let (s, v, _) = call(
        &r,
        "POST",
        &format!("/v1/data-planes/{dp}/register"),
        None,
        Some(reg.clone()),
    )
    .await;
    assert_eq!(s, StatusCode::OK, "{v}");
    assert_eq!(v["org"], org.as_str());
    let core_iss = v["core_issuer"].as_str().unwrap().to_string();
    let (s, _, _) = call(
        &r,
        "POST",
        &format!("/v1/data-planes/{dp}/register"),
        None,
        Some(reg),
    )
    .await;
    assert_eq!(
        s,
        StatusCode::UNAUTHORIZED,
        "a registration code works once"
    );

    // Heartbeat with the core's own token.
    let core = Issuer::new(core_iss, core_key);
    let ct = core
        .core(
            &dp,
            URL,
            &org,
            Duration::from_secs(300),
            OffsetDateTime::now_utc(),
        )
        .unwrap();
    let beat =
        json!({"address": "https://core.test/dp", "version": "0.4.2", "epoch": 3, "nodes": 1});
    let (s, _, _) = call(
        &r,
        "POST",
        &format!("/v1/data-planes/{dp}/heartbeat"),
        Some(&ct),
        Some(beat.clone()),
    )
    .await;
    assert_eq!(s, StatusCode::NO_CONTENT);
    // Each heartbeat adds the time since the last one to the Cluster's awake
    // time, but a beat after a long sleep adds no more than 90 s.
    let (pg, conn) = tokio_postgres::connect(
        &std::env::var("QUARK_CONTROL_TEST_DATABASE_URL").unwrap(),
        tokio_postgres::NoTls,
    )
    .await
    .unwrap();
    tokio::spawn(conn);
    for back in ["45 seconds", "2 hours"] {
        pg.execute(
            &format!("UPDATE data_planes SET last_seen = now() - interval '{back}' WHERE id = $1"),
            &[&dp],
        )
        .await
        .unwrap();
        let (s, _, _) = call(
            &r,
            "POST",
            &format!("/v1/data-planes/{dp}/heartbeat"),
            Some(&ct),
            Some(beat.clone()),
        )
        .await;
        assert_eq!(s, StatusCode::NO_CONTENT);
    }
    let (s, usage, _) = call(&r, "GET", &format!("/v1/orgs/{org}/usage"), Some(at), None).await;
    assert_eq!(s, StatusCode::OK, "{usage}");
    let hours = usage["clusters"][&dp]["awake_hours"].as_f64().unwrap();
    assert!((hours * 3600.0 - 135.0).abs() < 2.0, "{usage}");
    assert_eq!(
        usage["clusters"][&dp]["days"].as_array().unwrap().len(),
        1,
        "{usage}"
    );
    assert!(usage["clusters"][&dp]["last_awake"].is_string(), "{usage}");
    assert_eq!(usage["previous_awake_hours_to_date"], 0.0);
    let month = usage["month"].as_str().unwrap().to_string();
    let (_, again, _) = call(
        &r,
        "GET",
        &format!("/v1/orgs/{org}/usage?month={month}"),
        Some(at),
        None,
    )
    .await;
    assert_eq!(again["clusters"], usage["clusters"]);
    let (_, old, _) = call(
        &r,
        "GET",
        &format!("/v1/orgs/{org}/usage?month=2001-02"),
        Some(at),
        None,
    )
    .await;
    assert_eq!(
        (old["from"].as_str(), old["to"].as_str()),
        (Some("2001-02-01"), Some("2001-02-28"))
    );
    assert_eq!(old["clusters"], json!({}));
    let (s, _, _) = call(
        &r,
        "GET",
        &format!("/v1/orgs/{org}/usage?month=2001-13"),
        Some(at),
        None,
    )
    .await;
    assert_eq!(s, StatusCode::BAD_REQUEST);
    // Another core's key is refused.
    let rogue = Issuer::new(App::core_issuer(&dp), KeyPair::generate().unwrap())
        .core(
            &dp,
            URL,
            &org,
            Duration::from_secs(300),
            OffsetDateTime::now_utc(),
        )
        .unwrap();
    let (s, _, _) = call(
        &r,
        "POST",
        &format!("/v1/data-planes/{dp}/heartbeat"),
        Some(&rogue),
        Some(beat.clone()),
    )
    .await;
    assert_eq!(s, StatusCode::UNAUTHORIZED);
    // A session token is not a core token.
    let (s, _, _) = call(
        &r,
        "POST",
        &format!("/v1/data-planes/{dp}/heartbeat"),
        Some(at),
        Some(beat),
    )
    .await;
    assert_eq!(s, StatusCode::UNAUTHORIZED);

    let (s, list, _) = call(
        &r,
        "GET",
        &format!("/v1/orgs/{org}/data-planes"),
        Some(at),
        None,
    )
    .await;
    assert_eq!(s, StatusCode::OK);
    assert_eq!(list["data_planes"][0]["version"], "0.4.2");
    assert_eq!(list["data_planes"][0]["status"], "active");

    // A user token for the data plane, verifiable by its core.
    let (s, tok, _) = call(
        &r,
        "POST",
        "/v1/tokens",
        Some(at),
        Some(json!({"data_plane": dp})),
    )
    .await;
    assert_eq!(s, StatusCode::OK, "{tok}");
    assert_eq!(tok["address"], "https://core.test/dp");
    let (_, jwks, _) = call(&r, "GET", "/.well-known/jwks.json", None, None).await;
    let claims = Verifier {
        issuer: URL.into(),
        audience: dp.clone(),
        kind: TokenKind::User,
        jwks: serde_json::from_value::<Jwks>(jwks).unwrap(),
    }
    .verify(tok["token"].as_str().unwrap(), OffsetDateTime::now_utc())
    .unwrap();
    assert_eq!(claims.role, Some(Role::Admin));
    assert_eq!(claims.org.as_deref(), Some(org.as_str()));

    // A second person, invited as a viewer.
    let who = person();
    let login = who.split_once(':').unwrap().1.to_string();
    let (s, inv, _) = call(
        &r,
        "POST",
        &format!("/v1/orgs/{org}/invitations"),
        Some(at),
        Some(json!({"role": "viewer", "login": login})),
    )
    .await;
    assert_eq!(s, StatusCode::CREATED);
    let bob = sign_in(&r, &who).await;
    let bt = bob["access_token"].as_str().unwrap();
    // Not a member yet: the org doesn't exist for them.
    let (s, _, _) = call(
        &r,
        "GET",
        &format!("/v1/orgs/{org}/members"),
        Some(bt),
        None,
    )
    .await;
    assert_eq!(s, StatusCode::NOT_FOUND);
    // Someone else can't use Bob's invitation.
    let eve = sign_in(&r, &person()).await;
    let (s, _, _) = call(
        &r,
        "POST",
        "/v1/invitations/accept",
        eve["access_token"].as_str(),
        Some(json!({"code": inv["code"]})),
    )
    .await;
    assert_eq!(s, StatusCode::FORBIDDEN);
    let (s, _, _) = call(
        &r,
        "POST",
        "/v1/invitations/accept",
        Some(bt),
        Some(json!({"code": inv["code"]})),
    )
    .await;
    assert_eq!(s, StatusCode::OK);

    // A viewer sees but can't change.
    let (s, m, _) = call(
        &r,
        "GET",
        &format!("/v1/orgs/{org}/members"),
        Some(bt),
        None,
    )
    .await;
    assert_eq!(s, StatusCode::OK);
    assert_eq!(m["members"].as_array().unwrap().len(), 2);
    let (s, _, _) = call(
        &r,
        "POST",
        &format!("/v1/orgs/{org}/data-planes"),
        Some(bt),
        Some(json!({"name": "x", "region": "us-west-2"})),
    )
    .await;
    assert_eq!(s, StatusCode::FORBIDDEN);
    // A project's runtime is its owner's alone: someone else in the org gets
    // no token for it, and its owner runs it as its admin.
    let (s, _, _) = call(
        &r,
        "POST",
        "/v1/tokens",
        Some(bt),
        Some(json!({"data_plane": dp})),
    )
    .await;
    assert_eq!(s, StatusCode::NOT_FOUND);
    let (_, tok, _) = call(
        &r,
        "POST",
        "/v1/tokens",
        Some(at),
        Some(json!({"data_plane": dp})),
    )
    .await;
    assert_eq!(tok["role"], "admin");

    // The last admin can't step down or leave.
    let ada_id = ada["user"]["id"].as_str().unwrap();
    let (s, _, _) = call(
        &r,
        "PATCH",
        &format!("/v1/orgs/{org}/members/{ada_id}"),
        Some(at),
        Some(json!({"role": "member"})),
    )
    .await;
    assert_eq!(s, StatusCode::CONFLICT);
    let (s, _, _) = call(
        &r,
        "DELETE",
        &format!("/v1/orgs/{org}/members/{ada_id}"),
        Some(at),
        None,
    )
    .await;
    assert_eq!(s, StatusCode::CONFLICT);

    // Deleting the data plane stops its tokens.
    let (s, _, _) = call(
        &r,
        "DELETE",
        &format!("/v1/orgs/{org}/data-planes/{dp}"),
        Some(at),
        None,
    )
    .await;
    assert_eq!(s, StatusCode::NO_CONTENT);
    let (s, _, _) = call(
        &r,
        "POST",
        "/v1/tokens",
        Some(at),
        Some(json!({"data_plane": dp})),
    )
    .await;
    assert_eq!(s, StatusCode::NOT_FOUND);
}

/// Trades in a refresh token: the new one, or `None` when it is refused.
async fn refresh(r: &axum::Router, token: &str) -> Option<String> {
    let (s, t, _) = call(
        r,
        "POST",
        "/v1/auth/refresh",
        None,
        Some(json!({"refresh_token": token})),
    )
    .await;
    if s == StatusCode::OK {
        return Some(t["refresh_token"].as_str().unwrap().to_owned());
    }
    assert_eq!(s, StatusCode::UNAUTHORIZED, "{t}");
    None
}

#[tokio::test]
async fn a_lost_refresh_answer_keeps_the_device_signed_in() {
    let Some(r) = app().await else {
        eprintln!("skipped: QUARK_CONTROL_TEST_DATABASE_URL not set");
        return;
    };
    let t = sign_in(&r, &person()).await;
    let rt0 = t["refresh_token"].as_str().unwrap();
    // The answers holding `lost` and `lost_again` never reached the device.
    let lost = refresh(&r, rt0).await.unwrap();
    let lost_again = refresh(&r, rt0).await.unwrap();
    let rt1 = refresh(&r, rt0).await.unwrap();
    assert!(lost != lost_again && lost_again != rt1);
    // It is still one sign-in, and it goes on from the answer that arrived.
    let at = t["access_token"].as_str().unwrap();
    let (s, me, _) = call(&r, "GET", "/v1/me/sessions", Some(at), None).await;
    assert_eq!(s, StatusCode::OK, "{me}");
    assert_eq!(me["sessions"].as_array().unwrap().len(), 1, "{me}");
    let rt2 = refresh(&r, &rt1).await.unwrap();
    // A replacement given up for lost was held by someone else: both go.
    assert_eq!(refresh(&r, &lost).await, None);
    assert_eq!(refresh(&r, &rt2).await, None);

    // Repeats at the same moment leave one working token.
    let t = sign_in(&r, &person()).await;
    let rt0 = t["refresh_token"].as_str().unwrap();
    let (a, b, c) = tokio::join!(refresh(&r, rt0), refresh(&r, rt0), refresh(&r, rt0));
    let (pg, conn) = tokio_postgres::connect(
        &std::env::var("QUARK_CONTROL_TEST_DATABASE_URL").unwrap(),
        tokio_postgres::NoTls,
    )
    .await
    .unwrap();
    tokio::spawn(conn);
    let hashes: Vec<String> = [a, b, c]
        .into_iter()
        .map(|t| quark_control::secret::hash(&t.unwrap()))
        .collect();
    let live: i64 = pg
        .query_one(
            "SELECT count(*) FROM refresh_tokens
              WHERE token_hash = ANY($1) AND spent_at IS NULL AND revoked_at IS NULL",
            &[&hashes],
        )
        .await
        .unwrap()
        .get(0);
    assert_eq!(live, 1);

    // A day later the spent token is no longer good, and signs out.
    let t = sign_in(&r, &person()).await;
    let rt0 = t["refresh_token"].as_str().unwrap();
    let rt1 = refresh(&r, rt0).await.unwrap();
    pg.execute(
        "UPDATE refresh_tokens SET spent_at = now() - interval '25 hours' WHERE token_hash = $1",
        &[&quark_control::secret::hash(rt0)],
    )
    .await
    .unwrap();
    assert_eq!(refresh(&r, rt0).await, None);
    assert_eq!(refresh(&r, &rt1).await, None);
}

#[tokio::test]
async fn refresh_tokens_rotate_and_a_replay_signs_out() {
    let Some(r) = app().await else {
        eprintln!("skipped: QUARK_CONTROL_TEST_DATABASE_URL not set");
        return;
    };
    let t0 = sign_in(&r, &person()).await;
    let rt0 = t0["refresh_token"].as_str().unwrap();
    let rt1 = refresh(&r, rt0).await.unwrap();
    assert_ne!(rt0, rt1);
    let rt2 = refresh(&r, &rt1).await.unwrap();
    // The device had rt1, so whoever replays rt0 is not it. That revokes the
    // family, so the newest one dies too.
    assert_eq!(refresh(&r, rt0).await, None);
    assert_eq!(refresh(&r, &rt2).await, None);

    // Logout revokes.
    let t = sign_in(&r, &person()).await;
    let rt = t["refresh_token"].as_str().unwrap();
    let (s, _, _) = call(
        &r,
        "POST",
        "/v1/auth/logout",
        None,
        Some(json!({"refresh_token": rt})),
    )
    .await;
    assert_eq!(s, StatusCode::NO_CONTENT);
    let (s, _, _) = call(
        &r,
        "POST",
        "/v1/auth/refresh",
        None,
        Some(json!({"refresh_token": rt})),
    )
    .await;
    assert_eq!(s, StatusCode::UNAUTHORIZED);
}

/// The desktop app sends only its loopback port: AWS WAF in front of Quark
/// Cloud refuses a query holding a loopback URL.
#[tokio::test]
async fn sign_in_with_a_loopback_port() {
    let Some(r) = app().await else {
        eprintln!("skipped: QUARK_CONTROL_TEST_DATABASE_URL not set");
        return;
    };
    let t = sign_in_via(
        &r,
        &person(),
        "redirect_port=4545",
        "http://127.0.0.1:4545/signed-in?",
    )
    .await;
    assert!(t["access_token"].is_string(), "{t}");
    let c = "E9Melhoa2OwvFrEMTJguCHaoeK1t8URWbuGJSstw-cM";
    for q in [
        "redirect_port=0".to_string(),
        "redirect_port=4545&redirect_uri=quark%3A%2F%2Fcb".to_string(),
        String::new(),
    ] {
        let (s, _, _) = call(
            &r,
            "GET",
            &format!("/v1/auth/github/start?{q}&code_challenge={c}"),
            None,
            None,
        )
        .await;
        assert_eq!(s, StatusCode::BAD_REQUEST, "{q}");
    }
}

#[tokio::test]
async fn sign_in_refuses_network_redirects_and_plain_challenges() {
    let Some(r) = app().await else {
        eprintln!("skipped: QUARK_CONTROL_TEST_DATABASE_URL not set");
        return;
    };
    let c = "E9Melhoa2OwvFrEMTJguCHaoeK1t8URWbuGJSstw-cM";
    let (s, _, _) = call(
        &r,
        "GET",
        &format!(
            "/v1/auth/github/start?redirect_uri=https%3A%2F%2Fevil.test%2Fcb&code_challenge={c}"
        ),
        None,
        None,
    )
    .await;
    assert_eq!(s, StatusCode::BAD_REQUEST);
    let (s, _, _) = call(
        &r,
        "GET",
        &format!("/v1/auth/github/start?redirect_uri=quark%3A%2F%2Fcb&code_challenge={c}&code_challenge_method=plain"),
        None,
        None,
    )
    .await;
    assert_eq!(s, StatusCode::BAD_REQUEST);
    let (s, _, _) = call(
        &r,
        "GET",
        "/v1/auth/github/callback?code=1:x&state=st_forged",
        None,
        None,
    )
    .await;
    assert_eq!(s, StatusCode::BAD_REQUEST);
    let (s, _, _) = call(
        &r,
        "GET",
        &format!("/v1/auth/w3id/start?redirect_uri=quark%3A%2F%2Fcb&code_challenge={c}"),
        None,
        None,
    )
    .await;
    assert_eq!(s, StatusCode::NOT_FOUND);
}

/// A raw GET, keeping the headers and the exact body: `call` keeps only
/// the location.
async fn raw_get(r: &axum::Router, path: &str) -> (StatusCode, axum::http::HeaderMap, Vec<u8>) {
    let res = r
        .clone()
        .oneshot(Request::get(path).body(Body::empty()).unwrap())
        .await
        .unwrap();
    let status = res.status();
    let headers = res.headers().clone();
    let bytes = res.into_body().collect().await.unwrap().to_bytes();
    (status, headers, bytes.to_vec())
}

const QUARK_CLOUD_JSON: &str = r#"{"schema":1,"sign_in":{"start_parameters":["redirect_port","redirect_uri"],"code_challenge_methods":["S256"]}}"#;

/// The well-known answer says what sign-in takes, and the start route
/// takes what it lists: every listed start parameter with a valid value
/// redirects, every listed challenge method redirects, and a method
/// outside the list is refused.
#[tokio::test]
async fn well_known_quark_cloud_matches_the_start_route() {
    let Some(r) = app().await else {
        eprintln!("skipped: QUARK_CONTROL_TEST_DATABASE_URL not set");
        return;
    };
    let (s, h, body) = raw_get(&r, "/.well-known/quark-cloud.json").await;
    assert_eq!(s, StatusCode::OK);
    assert_eq!(
        h.get("content-type").and_then(|v| v.to_str().ok()),
        Some("application/json")
    );
    assert_eq!(
        h.get("cache-control").and_then(|v| v.to_str().ok()),
        Some("no-store")
    );
    assert_eq!(h.get("access-control-allow-origin"), None);
    assert_eq!(String::from_utf8(body).unwrap(), QUARK_CLOUD_JSON);

    let listed: Value = serde_json::from_str(QUARK_CLOUD_JSON).unwrap();
    let params: Vec<&str> = listed["sign_in"]["start_parameters"]
        .as_array()
        .unwrap()
        .iter()
        .map(|v| v.as_str().unwrap())
        .collect();
    assert!(!params.is_empty());
    let challenge = "E9Melhoa2OwvFrEMTJguCHaoeK1t8URWbuGJSstw-cM";
    for param in &params {
        let q = match *param {
            "redirect_port" => "redirect_port=4545".to_string(),
            "redirect_uri" => "redirect_uri=quark%3A%2F%2Fcb".to_string(),
            other => panic!("listed start parameter the test does not know: {other}"),
        };
        let (s, _, _) = call(
            &r,
            "GET",
            &format!("/v1/auth/github/start?{q}&code_challenge={challenge}"),
            None,
            None,
        )
        .await;
        assert_eq!(s, StatusCode::SEE_OTHER, "listed start parameter {param}");
    }
    let methods: Vec<&str> = listed["sign_in"]["code_challenge_methods"]
        .as_array()
        .unwrap()
        .iter()
        .map(|v| v.as_str().unwrap())
        .collect();
    assert!(!methods.is_empty());
    for method in &methods {
        let (s, _, _) = call(
            &r,
            "GET",
            &format!(
                "/v1/auth/github/start?redirect_port=4545&code_challenge={challenge}&code_challenge_method={method}"
            ),
            None,
            None,
        )
        .await;
        assert_eq!(s, StatusCode::SEE_OTHER, "listed challenge method {method}");
    }
    let outside = if methods.contains(&"plain") {
        "S512"
    } else {
        "plain"
    };
    let (s, _, _) = call(
        &r,
        "GET",
        &format!(
            "/v1/auth/github/start?redirect_port=4545&code_challenge={challenge}&code_challenge_method={outside}"
        ),
        None,
        None,
    )
    .await;
    assert_eq!(
        s,
        StatusCode::BAD_REQUEST,
        "challenge method {outside} outside the list"
    );
}

/// The well-known answer is the same while no identity provider is
/// configured: it needs no sign-in and reads no configuration.
#[tokio::test]
async fn well_known_quark_cloud_needs_no_identity_provider() {
    let Ok(url) = std::env::var("QUARK_CONTROL_TEST_DATABASE_URL") else {
        eprintln!("skipped: QUARK_CONTROL_TEST_DATABASE_URL not set");
        return;
    };
    let db = Db::connect(&DbConfig {
        url,
        tls: false,
        ca_pem: None,
    })
    .await
    .unwrap();
    let app = quark_control::router(Arc::new(App {
        github: Arc::new(quark_control::github::NotConfigured),
        db,
        issuer: Issuer::new(URL, KeyPair::generate().unwrap()),
        idp: Arc::new(quark_control::idp::NotConfigured("github")),
        clusters: None,
        sites: Arc::new(FakeSites),
        openai: Arc::new(FakeOpenAi),
        kiro: Arc::new(FakeKiro),
        sign_in: Default::default(),
        push: Arc::new(quark_control::push::NotConfigured),
    }));
    let (s, h, body) = raw_get(&app, "/.well-known/quark-cloud.json").await;
    assert_eq!(s, StatusCode::OK);
    assert_eq!(
        h.get("cache-control").and_then(|v| v.to_str().ok()),
        Some("no-store")
    );
    assert_eq!(String::from_utf8(body).unwrap(), QUARK_CLOUD_JSON);
}

/// What `quark-control bootstrap` does: an admin who has never signed in,
/// their org and a pending data plane, then a fresh code for it until it
/// registers.
#[tokio::test]
async fn bootstrap_makes_an_admin_and_renews_a_pending_code() {
    let Ok(url) = std::env::var("QUARK_CONTROL_TEST_DATABASE_URL") else {
        return;
    };
    let db = Db::connect(&DbConfig {
        url,
        tls: false,
        ca_pem: None,
    })
    .await
    .unwrap();
    let subject = format!("boot-{}", std::process::id());
    let user = db
        .upsert_identity("github", &subject, Some("boot"), "boot")
        .await
        .unwrap();
    let org = db.create_org("boot-org", &user.id).await.unwrap();
    assert_eq!(org.role, Role::Admin);
    let hash = |c: &str| {
        Sha256::digest(c.as_bytes())
            .iter()
            .map(|b| format!("{b:02x}"))
            .collect::<String>()
    };
    let dp = match db
        .create_data_plane(&org.id, "pilot", "us-west-2", &hash("first"), None)
        .await
        .unwrap()
    {
        quark_control::db::CreateDataPlane::Created(dp) => *dp,
        _ => panic!("pilot Cluster was not created"),
    };
    assert!(db
        .renew_registration(&dp.id, &hash("second"))
        .await
        .unwrap());
    let key = KeyPair::generate().unwrap();
    let jwks = Jwks::of(&[&key]);
    assert!(!db
        .register_data_plane(&dp.id, &hash("first"), &jwks, None, None)
        .await
        .unwrap());
    assert!(db
        .register_data_plane(&dp.id, &hash("second"), &jwks, None, None)
        .await
        .unwrap());
    assert!(!db.renew_registration(&dp.id, &hash("third")).await.unwrap());
}

/// Sign-in before the OAuth app exists is a clear 503, not a broken
/// redirect.
#[tokio::test]
async fn sign_in_without_a_provider_app_is_unavailable() {
    let Ok(url) = std::env::var("QUARK_CONTROL_TEST_DATABASE_URL") else {
        return;
    };
    let db = Db::connect(&DbConfig {
        url,
        tls: false,
        ca_pem: None,
    })
    .await
    .unwrap();
    let app = quark_control::router(Arc::new(App {
        github: Arc::new(quark_control::github::NotConfigured),
        db,
        issuer: Issuer::new(URL, KeyPair::generate().unwrap()),
        idp: Arc::new(quark_control::idp::NotConfigured("github")),
        clusters: None,
        sites: Arc::new(FakeSites),
        openai: Arc::new(FakeOpenAi),
        kiro: Arc::new(FakeKiro),
        sign_in: Default::default(),
        push: Arc::new(quark_control::push::NotConfigured),
    }));
    let challenge = B64.encode(Sha256::digest(b"v".repeat(43)));
    let res = app
        .oneshot(
            Request::get(format!(
                "/v1/auth/github/start?redirect_uri=http://127.0.0.1:9/cb&code_challenge={challenge}&code_challenge_method=S256&state=s"
            ))
            .body(Body::empty())
            .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(res.status(), StatusCode::SERVICE_UNAVAILABLE);
}

#[tokio::test]
async fn an_org_links_its_github_installation_and_its_core_takes_tokens() {
    let Some(r) = app().await else {
        eprintln!("skipped: QUARK_CONTROL_TEST_DATABASE_URL not set");
        return;
    };
    let who = person();
    let mine = (who.split(':').next().unwrap().parse::<u128>().unwrap() % 1_000_000_000_000) as i64;
    let ada = sign_in(&r, &who).await;
    let at = ada["access_token"].as_str().unwrap();
    let (_, org, _) = call(
        &r,
        "POST",
        "/v1/orgs",
        Some(at),
        Some(json!({"name": "Gh"})),
    )
    .await;
    let org = org["id"].as_str().unwrap().to_string();
    let (_, made, _) = call(
        &r,
        "POST",
        &format!("/v1/orgs/{org}/data-planes"),
        Some(at),
        Some(json!({"name": "gh", "region": "us-west-2"})),
    )
    .await;
    let dp = made["data_plane"]["id"].as_str().unwrap().to_string();
    let core_key = KeyPair::generate().unwrap();
    let (_, v, _) = call(
        &r,
        "POST",
        &format!("/v1/data-planes/{dp}/register"),
        None,
        Some(
            json!({"code": made["registration_code"], "jwk": core_key.public(),
                    "address": "https://core.test/gh", "version": "0.4.1"}),
        ),
    )
    .await;
    let core = Issuer::new(v["core_issuer"].as_str().unwrap(), core_key);
    let ct = core
        .core(
            &dp,
            URL,
            &org,
            Duration::from_secs(300),
            OffsetDateTime::now_utc(),
        )
        .unwrap();
    let mint = format!("/v1/data-planes/{dp}/github-token");

    // Nothing linked yet: the admin sees what they may link, the core gets no token.
    let (s, g, _) = call(&r, "GET", &format!("/v1/orgs/{org}/github"), Some(at), None).await;
    assert_eq!(s, StatusCode::OK, "{g}");
    assert!(g["installation"].is_null());
    assert_eq!(g["linkable"][0]["id"], mine);
    assert!(g["install_url"]
        .as_str()
        .unwrap()
        .starts_with("https://github.com/apps/"));
    assert_eq!(
        call(&r, "POST", &mint, Some(&ct), None).await.0,
        StatusCode::CONFLICT
    );

    // Only an installation they may link.
    let (s, _, _) = call(
        &r,
        "PUT",
        &format!("/v1/orgs/{org}/github"),
        Some(at),
        Some(json!({"installation_id": mine + 1})),
    )
    .await;
    assert_eq!(s, StatusCode::FORBIDDEN);
    let (s, l, _) = call(
        &r,
        "PUT",
        &format!("/v1/orgs/{org}/github"),
        Some(at),
        Some(json!({"installation_id": mine})),
    )
    .await;
    assert_eq!(s, StatusCode::OK, "{l}");
    // The org's GitHub says who linked it, when, and where to manage it.
    let (_, g, _) = call(&r, "GET", &format!("/v1/orgs/{org}/github"), Some(at), None).await;
    let i = &g["installation"];
    assert!(
        i["installed_by"]["id"].is_string() && i["installed_at"].is_string(),
        "{g}"
    );
    assert_eq!(i["account_kind"], "User");
    assert_eq!(
        i["manage_url"],
        format!("https://github.com/settings/installations/{mine}")
    );
    assert_eq!(i["repositories"], Value::Null, "the fake App doesn't say");

    // The core takes a token for it; a person's token can't.
    let (s, t, _) = call(&r, "POST", &mint, Some(&ct), None).await;
    assert_eq!(s, StatusCode::OK, "{t}");
    assert_eq!(t["token"], format!("ghs_{mine}"));
    assert!(t["expires_at"].as_str().is_some());
    assert_eq!(
        call(&r, "POST", &mint, Some(at), None).await.0,
        StatusCode::UNAUTHORIZED
    );

    // One installation serves one org.
    let (_, org2, _) = call(
        &r,
        "POST",
        "/v1/orgs",
        Some(at),
        Some(json!({"name": "Gh2"})),
    )
    .await;
    let org2 = org2["id"].as_str().unwrap();
    let (s, _, _) = call(
        &r,
        "PUT",
        &format!("/v1/orgs/{org2}/github"),
        Some(at),
        Some(json!({"installation_id": mine})),
    )
    .await;
    assert_eq!(s, StatusCode::CONFLICT);

    // Unlinked, the core gets none again.
    let (s, _, _) = call(
        &r,
        "DELETE",
        &format!("/v1/orgs/{org}/github"),
        Some(at),
        None,
    )
    .await;
    assert_eq!(s, StatusCode::NO_CONTENT);
    assert_eq!(
        call(&r, "POST", &mint, Some(&ct), None).await.0,
        StatusCode::CONFLICT
    );
}

#[tokio::test]
async fn a_device_signs_in_when_someone_signed_in_approves_its_code() {
    let Some(r) = app().await else {
        eprintln!("skipped: QUARK_CONTROL_TEST_DATABASE_URL not set");
        return;
    };
    let me = sign_in(&r, &person()).await;
    let session = me["access_token"].as_str().unwrap();

    // The CLI asks; it shows the user code and polls with the device code.
    let (s, start, _) = call(
        &r,
        "POST",
        "/v1/auth/device",
        None,
        Some(json!({"device": "Quark CLI on build-box"})),
    )
    .await;
    assert_eq!(s, StatusCode::OK, "{start}");
    let device_code = start["device_code"].as_str().unwrap().to_string();
    let user_code = start["user_code"].as_str().unwrap().to_string();
    assert_eq!(user_code.len(), 9);
    assert_eq!(start["interval"], 5);
    assert!(start["verification_uri_complete"]
        .as_str()
        .unwrap()
        .starts_with("quark://device?control=https%3A%2F%2Fcp.test&code="));
    let poll = || {
        call(
            &r,
            "POST",
            "/v1/auth/device/token",
            None,
            Some(json!({"device_code": device_code})),
        )
    };
    let (s, v, _) = poll().await;
    assert_eq!(s, StatusCode::BAD_REQUEST);
    assert_eq!(v["error"]["code"], "authorization_pending");

    // Looking up and approving need a signed-in person.
    let (s, _, _) = call(
        &r,
        "POST",
        "/v1/auth/device/approve",
        None,
        Some(json!({"user_code": user_code})),
    )
    .await;
    assert_eq!(s, StatusCode::UNAUTHORIZED);
    // The person sees which device they are signing in, however they typed the code.
    let typed = user_code.to_lowercase().replace('-', " ");
    let (s, v, _) = call(
        &r,
        "POST",
        "/v1/auth/device/lookup",
        Some(session),
        Some(json!({"user_code": typed})),
    )
    .await;
    assert_eq!(s, StatusCode::OK, "{v}");
    assert_eq!(v["device"], "Quark CLI on build-box");
    let (s, v, _) = call(
        &r,
        "POST",
        "/v1/auth/device/approve",
        Some(session),
        Some(json!({"user_code": user_code})),
    )
    .await;
    assert_eq!(s, StatusCode::OK, "{v}");
    // A code is approved once.
    let (s, _, _) = call(
        &r,
        "POST",
        "/v1/auth/device/approve",
        Some(session),
        Some(json!({"user_code": user_code})),
    )
    .await;
    assert_eq!(s, StatusCode::NOT_FOUND);

    // The device gets its own sign-in, as the approver, once.
    let (s, t, _) = poll().await;
    assert_eq!(s, StatusCode::OK, "{t}");
    assert_eq!(t["user"]["id"], me["user"]["id"]);
    assert_ne!(t["refresh_token"], me["refresh_token"]);
    let (s, v, _) = poll().await;
    assert_eq!(s, StatusCode::BAD_REQUEST);
    assert_eq!(v["error"]["code"], "expired_token");

    // Its sign-in is separate: signing it out leaves the approver's working.
    let (s, _, _) = call(
        &r,
        "POST",
        "/v1/auth/logout",
        None,
        Some(json!({"refresh_token": t["refresh_token"]})),
    )
    .await;
    assert_eq!(s, StatusCode::NO_CONTENT);
    let (s, _, _) = call(
        &r,
        "POST",
        "/v1/auth/refresh",
        None,
        Some(json!({"refresh_token": me["refresh_token"]})),
    )
    .await;
    assert_eq!(s, StatusCode::OK);

    // A bad code is refused plainly.
    let (s, v, _) = call(
        &r,
        "POST",
        "/v1/auth/device/lookup",
        Some(session),
        Some(json!({"user_code": "nope"})),
    )
    .await;
    assert_eq!(s, StatusCode::BAD_REQUEST, "{v}");
}

/// A raw request with cookies; returns the status, the Set-Cookie values, the
/// Location and the body text.
async fn browse(
    r: &axum::Router,
    path: &str,
    cookies: &[String],
) -> (StatusCode, Vec<String>, Option<String>, String) {
    let mut b = Request::builder().method("GET").uri(path);
    if !cookies.is_empty() {
        b = b.header("cookie", cookies.join("; "));
    }
    let res = r
        .clone()
        .oneshot(b.body(Body::empty()).unwrap())
        .await
        .unwrap();
    let status = res.status();
    let set = res
        .headers()
        .get_all("set-cookie")
        .iter()
        .map(|v| v.to_str().unwrap().split(';').next().unwrap().to_string())
        .collect();
    let location = res
        .headers()
        .get("location")
        .map(|l| l.to_str().unwrap().to_string());
    let bytes = res.into_body().collect().await.unwrap().to_bytes();
    (
        status,
        set,
        location,
        String::from_utf8_lossy(&bytes).into_owned(),
    )
}

#[tokio::test]
async fn a_refused_sign_in_gives_a_browser_a_page_and_an_app_an_error() {
    let Some(r) = app().await else {
        eprintln!("skipped: QUARK_CONTROL_TEST_DATABASE_URL not set");
        return;
    };
    let (_, _, loc, _) = browse(&r, "/auth/web/start", &[]).await;
    let state = query(&loc.unwrap(), "state").unwrap();
    let callback = format!("/v1/auth/github/callback?code=refused&state={state}");
    let (_, _, back, _) = browse(&r, &callback, &[]).await;
    assert_eq!(back.unwrap(), format!("{URL}/auth/web/done?error=idp"));
    let (s, _, _, body) = browse(&r, "/auth/web/done?error=idp", &[]).await;
    assert_eq!(s, StatusCode::OK);
    assert!(
        body.contains("GitHub didn't confirm your account")
            && body.contains("Continue with GitHub"),
        "{body}"
    );

    let start = format!(
        "/v1/auth/github/start?redirect_port=4999&code_challenge={}",
        "a".repeat(43)
    );
    let (_, _, loc, _) = browse(&r, &start, &[]).await;
    let state = query(&loc.unwrap(), "state").unwrap();
    let callback = format!("/v1/auth/github/callback?code=refused&state={state}");
    let (s, _, _, body) = browse(&r, &callback, &[]).await;
    assert_eq!(s, StatusCode::BAD_GATEWAY);
    assert!(body.contains("the identity provider refused the sign-in"));
}

#[tokio::test]
async fn a_browser_signs_in_and_its_first_visit_links_their_github() {
    let Some(r) = app().await else {
        eprintln!("skipped: QUARK_CONTROL_TEST_DATABASE_URL not set");
        return;
    };
    let (s, _, _, body) = browse(&r, "/", &[]).await;
    assert_eq!(s, StatusCode::OK);
    assert!(body.contains("Continue with GitHub"), "{body}");

    let who = person();
    let (s, set, loc, _) = browse(&r, "/auth/web/start", &[]).await;
    assert_eq!(s, StatusCode::SEE_OTHER);
    let pkce = set
        .iter()
        .find(|c| c.starts_with("quark_cloud_pkce="))
        .unwrap()
        .clone();
    let state = query(&loc.unwrap(), "state").unwrap();
    let (_, _, back, _) = browse(
        &r,
        &format!("/v1/auth/github/callback?code={who}&state={state}"),
        &[],
    )
    .await;
    let back = back.unwrap();
    assert!(back.starts_with(&format!("{URL}/auth/web/done?")), "{back}");
    let code = query(&back, "code").unwrap();

    // Without the browser's verifier the code is no use.
    let (s, set, _, body) = browse(&r, &format!("/auth/web/done?code={code}"), &[]).await;
    assert_eq!(s, StatusCode::OK);
    assert!(body.contains("Sign-in didn't finish"), "{body}");
    assert!(!set
        .iter()
        .any(|c| c.starts_with("quark_cloud_session=") && c.len() > 20));

    let (s, set, loc, _) = browse(
        &r,
        &format!("/auth/web/done?code={code}"),
        std::slice::from_ref(&pkce),
    )
    .await;
    assert_eq!(s, StatusCode::SEE_OTHER);
    assert_eq!(loc.as_deref(), Some("/"));
    let session = set
        .iter()
        .find(|c| c.starts_with("quark_cloud_session=") && c.len() > 20)
        .unwrap()
        .clone();

    // The first visit makes nothing: it asks them to set up an org.
    let (s, _, _, body) = browse(&r, "/", std::slice::from_ref(&session)).await;
    assert_eq!(s, StatusCode::OK);
    assert!(body.contains("Name your org"), "{body}");
    let t = sign_in(&r, &who).await;
    let at = t["access_token"].as_str().unwrap();
    let (_, me, _) = call(&r, "GET", "/v1/me", Some(at), None).await;
    assert_eq!(me["orgs"], json!([]), "{me}");

    // Making it (from the page's own origin) makes them its owner and links
    // the App on their own account; with no Quark Cluster to make Clusters
    // in, the org's page says Quark isn't ready.
    let (s, to) = browser_form(
        &r,
        "/orgs",
        std::slice::from_ref(&session),
        "name=Ada%27s+team",
    )
    .await;
    assert_eq!(s, StatusCode::SEE_OTHER);
    let (_, me, _) = call(&r, "GET", "/v1/me", Some(at), None).await;
    let org = me["orgs"][0]["id"].as_str().unwrap().to_string();
    assert_eq!(
        (
            me["orgs"][0]["name"].as_str(),
            me["orgs"][0]["owner"].as_bool()
        ),
        (Some("Ada's team"), Some(true))
    );
    assert_eq!(to, Some(format!("/?org={org}")));
    // Its owner goes to the console to set it up.
    let (s, _, loc, _) = browse(&r, &format!("/?org={org}"), std::slice::from_ref(&session)).await;
    assert_eq!(
        (s, loc),
        (StatusCode::SEE_OTHER, Some(format!("/console/?org={org}")))
    );
    let (s, gh, _) = call(&r, "GET", &format!("/v1/orgs/{org}/github"), Some(at), None).await;
    assert_eq!(s, StatusCode::OK, "{gh}");
    let mine = (who.split(':').next().unwrap().parse::<u128>().unwrap() % 1_000_000_000_000) as i64;
    assert_eq!(gh["installation"]["id"], json!(mine), "{gh}");

    // The session cookie works again (it isn't spent), until sign-out.
    let (s, _, _, _) = browse(&r, "/", std::slice::from_ref(&session)).await;
    assert_eq!(s, StatusCode::SEE_OTHER);
    let res = r
        .clone()
        .oneshot(
            Request::post("/auth/web/logout")
                .header("cookie", session.clone())
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(res.status(), StatusCode::SEE_OTHER);
    let (_, _, _, after) = browse(&r, "/", &[session]).await;
    assert!(after.contains("Continue with GitHub"), "{after}");
}

/// A browser's form `POST` from Quark Cloud's own pages; returns the status
/// and the Location.
async fn browser_form(
    r: &axum::Router,
    path: &str,
    cookies: &[String],
    form: &str,
) -> (StatusCode, Option<String>) {
    let res = r
        .clone()
        .oneshot(
            Request::post(path)
                .header("cookie", cookies.join("; "))
                .header("origin", URL)
                .header("content-type", "application/x-www-form-urlencoded")
                .body(Body::from(form.to_string()))
                .unwrap(),
        )
        .await
        .unwrap();
    let to = res
        .headers()
        .get("location")
        .map(|v| v.to_str().unwrap().to_string());
    (res.status(), to)
}

/// A browser's `POST` with cookies and an `Origin`; returns the status, the
/// Location and the body as JSON (null when it isn't).
async fn browser_post(
    r: &axum::Router,
    path: &str,
    cookies: &[String],
    origin: Option<&str>,
) -> (StatusCode, Option<String>, Value) {
    let mut b = Request::post(path);
    if !cookies.is_empty() {
        b = b.header("cookie", cookies.join("; "));
    }
    if let Some(o) = origin {
        b = b.header("origin", o);
    }
    let res = r
        .clone()
        .oneshot(b.body(Body::empty()).unwrap())
        .await
        .unwrap();
    let status = res.status();
    let location = res
        .headers()
        .get("location")
        .map(|l| l.to_str().unwrap().to_string());
    let bytes = res.into_body().collect().await.unwrap().to_bytes();
    (
        status,
        location,
        serde_json::from_slice(&bytes).unwrap_or(Value::Null),
    )
}

/// Sign `who` in through the browser pages; returns the session cookie and
/// where sign-in sent the browser.
async fn browser_sign_in(
    r: &axum::Router,
    who: &str,
    cookies: &[String],
) -> (String, Option<String>) {
    let (_, set, loc, _) = browse(r, "/auth/web/start", &[]).await;
    let pkce = set
        .iter()
        .find(|c| c.starts_with("quark_cloud_pkce="))
        .unwrap()
        .clone();
    let state = query(&loc.unwrap(), "state").unwrap();
    let (_, _, back, _) = browse(
        r,
        &format!("/v1/auth/github/callback?code={who}&state={state}"),
        &[],
    )
    .await;
    let code = query(&back.unwrap(), "code").unwrap();
    let mut with = cookies.to_vec();
    with.push(pkce);
    let (s, set, loc, _) = browse(r, &format!("/auth/web/done?code={code}"), &with).await;
    assert_eq!(s, StatusCode::SEE_OTHER);
    let session = set
        .iter()
        .find(|c| c.starts_with("quark_cloud_session=") && c.len() > 20)
        .unwrap()
        .clone();
    (session, loc)
}

#[tokio::test]
async fn the_console_works_from_a_browser_and_an_invitation_link_joins_the_org() {
    let Some(r) = app().await else {
        eprintln!("skipped: QUARK_CONTROL_TEST_DATABASE_URL not set");
        return;
    };
    let admin = sign_in(&r, &person()).await;
    let at = admin["access_token"].as_str().unwrap();
    let (s, o, _) = call(
        &r,
        "POST",
        "/v1/orgs",
        Some(at),
        Some(json!({"name": "Console"})),
    )
    .await;
    assert_eq!(s, StatusCode::CREATED, "{o}");
    let org = o["id"].as_str().unwrap().to_string();

    // Invitations are listed until used, and one can be withdrawn.
    let bob = person();
    let login = bob.split_once(':').unwrap().1.to_string();
    let (_, inv, _) = call(
        &r,
        "POST",
        &format!("/v1/orgs/{org}/invitations"),
        Some(at),
        Some(json!({"role": "member", "login": login})),
    )
    .await;
    let code = inv["code"].as_str().unwrap().to_string();
    let (_, spare, _) = call(
        &r,
        "POST",
        &format!("/v1/orgs/{org}/invitations"),
        Some(at),
        Some(json!({"role": "viewer"})),
    )
    .await;
    let spare_id = spare["id"].as_str().unwrap();
    let (s, l, _) = call(
        &r,
        "GET",
        &format!("/v1/orgs/{org}/invitations"),
        Some(at),
        None,
    )
    .await;
    assert_eq!(s, StatusCode::OK, "{l}");
    assert_eq!(l["invitations"].as_array().unwrap().len(), 2, "{l}");
    assert!(
        l.to_string().find(&code).is_none(),
        "codes are never listed: {l}"
    );
    let (s, _, _) = call(
        &r,
        "DELETE",
        &format!("/v1/orgs/{org}/invitations/{spare_id}"),
        Some(at),
        None,
    )
    .await;
    assert_eq!(s, StatusCode::NO_CONTENT);
    let (s, _, _) = call(
        &r,
        "DELETE",
        &format!("/v1/orgs/{org}/invitations/{spare_id}"),
        Some(at),
        None,
    )
    .await;
    assert_eq!(s, StatusCode::NOT_FOUND);
    let (_, l, _) = call(
        &r,
        "GET",
        &format!("/v1/orgs/{org}/invitations"),
        Some(at),
        None,
    )
    .await;
    assert_eq!(l["invitations"].as_array().unwrap().len(), 1, "{l}");
    assert_eq!(l["invitations"][0]["login"], json!(login));

    // Bob opens the link before signing in: it says what it offers, and
    // sign-in comes back to it.
    let (s, set, _, body) = browse(&r, &format!("/invite/{code}"), &[]).await;
    assert_eq!(s, StatusCode::OK);
    assert!(
        body.contains("invited you to")
            && body.contains(">Console</h1>")
            && body.contains("as a member"),
        "{body}"
    );
    let pending = set
        .iter()
        .find(|c| c.starts_with("quark_cloud_next="))
        .unwrap()
        .clone();
    let (session, to) = browser_sign_in(&r, &bob, std::slice::from_ref(&pending)).await;
    assert_eq!(to.as_deref(), Some(format!("/invite/{code}").as_str()));
    let (_, _, _, body) = browse(
        &r,
        &format!("/invite/{code}"),
        std::slice::from_ref(&session),
    )
    .await;
    assert!(body.contains("<form method=\"post\""), "{body}");

    // Joining takes a same-origin POST.
    let (s, _, _) = browser_post(
        &r,
        &format!("/invite/{code}"),
        std::slice::from_ref(&session),
        None,
    )
    .await;
    assert_eq!(s, StatusCode::FORBIDDEN);
    let (s, to, _) = browser_post(
        &r,
        &format!("/invite/{code}"),
        std::slice::from_ref(&session),
        Some(URL),
    )
    .await;
    assert_eq!(s, StatusCode::SEE_OTHER);
    assert_eq!(to, Some(format!("/?org={org}")));
    let (_, _, _, body) = browse(&r, &format!("/invite/{code}"), &[]).await;
    assert!(body.contains("can't be used"), "a used invitation: {body}");

    // The browser's console token: only for Quark Cloud's own origin.
    let (s, _, _) = browser_post(
        &r,
        "/v1/auth/web/session",
        std::slice::from_ref(&session),
        None,
    )
    .await;
    assert_eq!(s, StatusCode::FORBIDDEN);
    let (s, _, _) = browser_post(
        &r,
        "/v1/auth/web/session",
        std::slice::from_ref(&session),
        Some("https://evil.example"),
    )
    .await;
    assert_eq!(s, StatusCode::FORBIDDEN);
    let (s, _, _) = browser_post(&r, "/v1/auth/web/session", &[], Some(URL)).await;
    assert_eq!(s, StatusCode::UNAUTHORIZED);
    let (s, _, t) = browser_post(
        &r,
        "/v1/auth/web/session",
        std::slice::from_ref(&session),
        Some(URL),
    )
    .await;
    assert_eq!(s, StatusCode::OK, "{t}");
    let bt = t["access_token"].as_str().unwrap();
    let (s, m, _) = call(
        &r,
        "GET",
        &format!("/v1/orgs/{org}/members"),
        Some(bt),
        None,
    )
    .await;
    assert_eq!(s, StatusCode::OK, "{m}");
    assert!(
        m["members"]
            .as_array()
            .unwrap()
            .iter()
            .any(|x| x["role"] == "member" && x["user"]["login"] == json!(login)),
        "{m}"
    );
    // A member can't see the org's invitations.
    let (s, _, _) = call(
        &r,
        "GET",
        &format!("/v1/orgs/{org}/invitations"),
        Some(bt),
        None,
    )
    .await;
    assert_eq!(s, StatusCode::FORBIDDEN);
}

/// One set_org_agent call: (org, kind, key, clusters).
type AgentCall = (String, String, Option<String>, Vec<String>);

/// A Quark Cluster that adds GitHub tokens at its egress: it records the
/// registration codes it is handed and answers to its own token.
/// (data plane, method, path, body) of a core's worker host call.
type MachineCall = (String, String, String, Option<serde_json::Value>);

#[derive(Default)]
struct EgressCluster {
    codes: std::sync::Mutex<Vec<(String, String)>>,
    orgs: std::sync::Mutex<Vec<(String, String)>>, // (data plane, org)
    agents: std::sync::Mutex<Vec<AgentCall>>,
    machines: std::sync::Mutex<Vec<MachineCall>>,
    secrets: std::sync::Mutex<Vec<MachineCall>>,
    owners: std::sync::Mutex<Vec<(String, String)>>, // (data plane, owner)
    people: std::sync::Mutex<Vec<AgentCall>>,        // (user, kind, key, clusters)
    released: std::sync::Mutex<Vec<(String, Vec<String>)>>,
    reclaimed: std::sync::Mutex<Vec<(String, Vec<String>)>>,
    trackers: std::sync::Mutex<Vec<TrackerCall>>,
    assumed: std::sync::Mutex<Vec<(String, String, String)>>,
    passed: std::sync::Mutex<Vec<Vec<String>>>, // roles agents may pass, per assume
    github: std::sync::Mutex<Vec<(String, String, String)>>, // (user, login, access token)
}

#[async_trait]
impl quark_control::clusters::Clusters for EgressCluster {
    async fn set_person_github(
        &self,
        user: &str,
        t: &quark_control::idp::GitHubUserToken,
    ) -> anyhow::Result<()> {
        self.github
            .lock()
            .unwrap()
            .push((user.into(), t.login.clone(), t.access_token.clone()));
        Ok(())
    }
    async fn provision(
        &self,
        data_plane: &str,
        org: &str,
        owner: Option<&str>,
        code: &str,
    ) -> anyhow::Result<()> {
        self.owners
            .lock()
            .unwrap()
            .push((data_plane.into(), owner.unwrap_or_default().into()));
        self.orgs
            .lock()
            .unwrap()
            .push((data_plane.into(), org.into()));
        self.codes
            .lock()
            .unwrap()
            .push((data_plane.into(), code.into()));
        Ok(())
    }
    async fn set_org_agent(
        &self,
        org: &str,
        kind: &str,
        key: Option<&str>,
        clusters: &[String],
    ) -> anyhow::Result<()> {
        self.agents.lock().unwrap().push((
            org.into(),
            kind.into(),
            key.map(Into::into),
            clusters.to_vec(),
        ));
        Ok(())
    }
    async fn set_person_agent(
        &self,
        user: &str,
        kind: &str,
        key: Option<&str>,
        clusters: &[String],
    ) -> anyhow::Result<()> {
        self.people.lock().unwrap().push((
            user.into(),
            kind.into(),
            key.map(Into::into),
            clusters.to_vec(),
        ));
        Ok(())
    }
    async fn release_runtimes(&self, user: &str, clusters: &[String]) -> anyhow::Result<()> {
        self.released
            .lock()
            .unwrap()
            .push((user.into(), clusters.to_vec()));
        Ok(())
    }
    fn aws_principal(&self) -> Option<String> {
        Some("arn:aws:iam::111122223333:role/quark-edge".into())
    }
    async fn assume_role(
        &self,
        role_arn: &str,
        external_id: &str,
        session: &str,
        pass_roles: &[String],
    ) -> anyhow::Result<quark_control::clusters::Assumed> {
        self.assumed
            .lock()
            .unwrap()
            .push((role_arn.into(), external_id.into(), session.into()));
        self.passed.lock().unwrap().push(pass_roles.to_vec());
        Ok(if role_arn.contains("Refused") {
            quark_control::clusters::Assumed::Refused
        } else {
            quark_control::clusters::Assumed::Credentials(json!({"AccessKeyId": "ASIA1",
                "SecretAccessKey": "s", "Token": "t", "Expiration": "2026-12-15T04:00:00Z"}))
        })
    }
    async fn set_org_tracker(
        &self,
        org: &str,
        kind: &str,
        host: Option<&str>,
        clusters: &[String],
    ) -> anyhow::Result<()> {
        self.trackers.lock().unwrap().push((
            org.into(),
            kind.into(),
            host.map(Into::into),
            clusters.to_vec(),
        ));
        Ok(())
    }
    async fn reclaim_runtimes(&self, user: &str, clusters: &[String]) -> anyhow::Result<()> {
        self.reclaimed
            .lock()
            .unwrap()
            .push((user.into(), clusters.to_vec()));
        Ok(())
    }
    async fn delete(&self, _: &str) -> anyhow::Result<()> {
        Ok(())
    }
    fn is_cluster(&self, token: &str) -> bool {
        token == "cluster-api-token"
    }
    fn github_at_egress(&self) -> bool {
        true
    }
    async fn machines(
        &self,
        data_plane: &str,
        method: &str,
        path: &str,
        body: Option<serde_json::Value>,
    ) -> anyhow::Result<(u16, serde_json::Value)> {
        self.machines
            .lock()
            .unwrap()
            .push((data_plane.into(), method.into(), path.into(), body));
        Ok(match (method, path) {
            (_, "/gone") => (404, json!({"error": {"message": "no such machine"}})),
            ("GET", "") => (200, json!([{"name": "w1", "id": "u", "state": "running"}])),
            ("POST", p) if p.ends_with("/link") => (202, serde_json::Value::Null),
            ("POST", _) | ("DELETE", _) => (204, serde_json::Value::Null),
            _ => (200, json!({"name": "w1", "id": "u", "state": "running"})),
        })
    }
    async fn secrets(
        &self,
        data_plane: &str,
        method: &str,
        path: &str,
        body: Option<serde_json::Value>,
    ) -> anyhow::Result<(u16, serde_json::Value)> {
        self.secrets
            .lock()
            .unwrap()
            .push((data_plane.into(), method.into(), path.into(), body));
        Ok(if path.contains("sec_bad") {
            (
                422,
                json!({"error": {"message": "Quark already signs in to github.com"}}),
            )
        } else {
            (204, serde_json::Value::Null)
        })
    }
}

#[tokio::test]
async fn a_clusters_core_gets_a_placeholder_and_its_quark_cluster_the_token() {
    let Ok(url) = std::env::var("QUARK_CONTROL_TEST_DATABASE_URL") else {
        eprintln!("skipped: QUARK_CONTROL_TEST_DATABASE_URL not set");
        return;
    };
    let db = Db::connect(&DbConfig {
        url,
        tls: false,
        ca_pem: None,
    })
    .await
    .unwrap();
    let cluster = Arc::new(EgressCluster::default());
    let r = quark_control::router(Arc::new(App {
        db,
        issuer: Issuer::new(URL, KeyPair::generate().unwrap()),
        idp: Arc::new(FakeIdp),
        github: Arc::new(FakeGitHub),
        clusters: Some(cluster.clone()),
        sites: Arc::new(FakeSites),
        openai: Arc::new(FakeOpenAi),
        kiro: Arc::new(FakeKiro),
        sign_in: Default::default(),
        push: Arc::new(quark_control::push::NotConfigured),
    }));
    let who = person();
    let mine = (who.split(':').next().unwrap().parse::<u128>().unwrap() % 1_000_000_000_000) as i64;
    let ada = sign_in(&r, &who).await;
    let at = ada["access_token"].as_str().unwrap();
    let (_, org, _) = call(
        &r,
        "POST",
        "/v1/orgs",
        Some(at),
        Some(json!({"name": "Eg"})),
    )
    .await;
    let org = org["id"].as_str().unwrap().to_string();
    let (s, _, _) = call(
        &r,
        "PUT",
        &format!("/v1/orgs/{org}/github"),
        Some(at),
        Some(json!({"installation_id": mine})),
    )
    .await;
    assert_eq!(s, StatusCode::OK);
    let (s, made, _) = call(
        &r,
        "POST",
        &format!("/v1/orgs/{org}/data-planes"),
        Some(at),
        Some(json!({"name": "Personal", "region": "cluster"})),
    )
    .await;
    assert_eq!(s, StatusCode::CREATED, "{made}");
    let dp = made["data_plane"]["id"].as_str().unwrap().to_string();
    let mut code = None;
    for _ in 0..100 {
        code = cluster
            .codes
            .lock()
            .unwrap()
            .iter()
            .find(|(d, _)| *d == dp)
            .map(|(_, c)| c.clone());
        if code.is_some() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    let core_key = KeyPair::generate().unwrap();
    let (s, v, _) = call(
        &r,
        "POST",
        &format!("/v1/data-planes/{dp}/register"),
        None,
        Some(
            json!({"code": code.expect("the Cluster was made"), "jwk": core_key.public(),
                    "address": "https://core.test/eg", "version": "0.4.1"}),
        ),
    )
    .await;
    assert_eq!(s, StatusCode::OK, "{v}");
    let ct = Issuer::new(v["core_issuer"].as_str().unwrap(), core_key)
        .core(
            &dp,
            URL,
            &org,
            Duration::from_secs(300),
            OffsetDateTime::now_utc(),
        )
        .unwrap();
    let mint = format!("/v1/data-planes/{dp}/github-token");

    // The core: a placeholder, with the account it stands for.
    let (s, t, _) = call(&r, "POST", &mint, Some(&ct), None).await;
    assert_eq!(s, StatusCode::OK, "{t}");
    assert_eq!(t["token"], quark_control::api::EGRESS_GITHUB_TOKEN);
    assert_eq!(t["account"], who.split(':').nth(1).unwrap());

    // The Quark Cluster: the real one.
    let (s, t, _) = call(&r, "POST", &mint, Some("cluster-api-token"), None).await;
    assert_eq!(s, StatusCode::OK, "{t}");
    assert_eq!(t["token"], format!("ghs_{mine}"));

    // Not for a data plane it didn't make, and not for anyone else.
    let (_, other, _) = call(
        &r,
        "POST",
        &format!("/v1/orgs/{org}/data-planes"),
        Some(at),
        Some(json!({"name": "aws", "region": "us-west-2"})),
    )
    .await;
    let other = other["data_plane"]["id"].as_str().unwrap();
    let (s, _, _) = call(
        &r,
        "POST",
        &format!("/v1/data-planes/{other}/github-token"),
        Some("cluster-api-token"),
        None,
    )
    .await;
    assert_ne!(s, StatusCode::OK);
    let (s, _, _) = call(&r, "POST", &mint, Some("not-the-token"), None).await;
    assert_eq!(s, StatusCode::UNAUTHORIZED);

    // Signing in handed the person's GitHub user token to the Quark
    // Cluster's edge.
    let login = who.split(':').nth(1).unwrap().to_string();
    assert!(cluster
        .github
        .lock()
        .unwrap()
        .iter()
        .any(|(u, l, t)| u == ada["user"]["id"].as_str().unwrap()
            && *l == login
            && *t == format!("ghu_{login}")));
    // With no installation linked, the core still gets the placeholder: the
    // egress adds the owner's own sign-in. The Quark Cluster gets none.
    let (s, _, _) = call(
        &r,
        "DELETE",
        &format!("/v1/orgs/{org}/github"),
        Some(at),
        None,
    )
    .await;
    assert_eq!(s, StatusCode::NO_CONTENT);
    let (s, t, _) = call(&r, "POST", &mint, Some(&ct), None).await;
    assert_eq!(s, StatusCode::OK, "{t}");
    assert_eq!(t["token"], quark_control::api::EGRESS_GITHUB_TOKEN);
    assert_eq!(t["account"], "");
    let (s, _, _) = call(&r, "POST", &mint, Some("cluster-api-token"), None).await;
    assert_eq!(s, StatusCode::CONFLICT);

    // The Cluster was made for its org.
    assert!(cluster
        .orgs
        .lock()
        .unwrap()
        .contains(&(dp.clone(), org.clone())));

    // Org agents: the key goes to the Quark Cluster with the org's Clusters
    // (not its other data planes); Quark Cloud keeps the kind and a hint.
    let agents = format!("/v1/orgs/{org}/agents");
    let core_agents = format!("/v1/data-planes/{dp}/org-agents");
    let (s, v, _) = call(&r, "GET", &core_agents, Some(&ct), None).await;
    assert_eq!((s, v), (StatusCode::OK, json!({"agents": []})));
    // The org's agent policies reach its core, and no other core.
    let (s, _, _) = call(
        &r,
        "PUT",
        &format!("/v1/orgs/{org}/agent-policies/codex"),
        Some(at),
        Some(json!({"allowed": false, "subscription": false, "api_key": false})),
    )
    .await;
    assert_eq!(s, StatusCode::OK);
    let (s, v, _) = call(
        &r,
        "GET",
        &format!("/v1/data-planes/{dp}/agent-policies"),
        Some(&ct),
        None,
    )
    .await;
    assert_eq!(s, StatusCode::OK, "{v}");
    assert_eq!(
        v["policies"],
        json!([{"harness": "codex", "allowed": false, "subscription": false, "api_key": false}])
    );
    assert_eq!(v["consents"], json!([]));
    // An admin accepts Bob's license once for the org; its cores get it with
    // the policies. Only agreements Quark knows of.
    let (s, _, _) = call(
        &r,
        "PUT",
        &format!("/v1/orgs/{org}/agent-consents/bob/terms"),
        Some(at),
        None,
    )
    .await;
    assert_eq!(s, StatusCode::NOT_FOUND);
    for _ in 0..2 {
        let (s, v, _) = call(
            &r,
            "PUT",
            &format!("/v1/orgs/{org}/agent-consents/bob/license"),
            Some(at),
            None,
        )
        .await;
        assert_eq!(s, StatusCode::OK, "{v}");
        assert_eq!(v["consents"].as_array().unwrap().len(), 1, "{v}");
        assert_eq!(v["consents"][0]["harness"], "bob");
    }
    let (_, v, _) = call(
        &r,
        "GET",
        &format!("/v1/data-planes/{dp}/agent-policies"),
        Some(&ct),
        None,
    )
    .await;
    assert_eq!(v["consents"][0]["harness"], "bob", "{v}");
    assert_eq!(v["consents"][0]["consent"], "license");
    assert!(v["consents"][0]["by"].as_str().unwrap().starts_with("usr_"));
    assert!(v["consents"][0]["at"].as_str().unwrap().contains('T'));
    let (s, _, _) = call(
        &r,
        "GET",
        &format!("/v1/data-planes/{dp}/agent-policies"),
        Some("not-the-token"),
        None,
    )
    .await;
    assert_eq!(s, StatusCode::UNAUTHORIZED);
    for (kind, key, want) in [
        ("openai", "sk-long-enough", StatusCode::NOT_FOUND),
        ("anthropic", "short", StatusCode::BAD_REQUEST),
        ("anthropic", "two words here", StatusCode::BAD_REQUEST),
    ] {
        let (s, _, _) = call(
            &r,
            "PUT",
            &format!("{agents}/{kind}"),
            Some(at),
            Some(json!({"key": key})),
        )
        .await;
        assert_eq!(s, want, "{kind} {key}");
    }
    let (s, v, _) = call(
        &r,
        "PUT",
        &format!("{agents}/anthropic"),
        Some(at),
        Some(json!({"key": " sk-ant-api03-wxyz "})),
    )
    .await;
    assert_eq!(s, StatusCode::NO_CONTENT, "{v}");
    assert_eq!(
        cluster.agents.lock().unwrap().last().unwrap(),
        &(
            org.clone(),
            "anthropic".to_string(),
            Some("sk-ant-api03-wxyz".to_string()),
            vec![dp.clone()]
        )
    );
    let (s, v, _) = call(&r, "GET", &agents, Some(at), None).await;
    assert_eq!(s, StatusCode::OK);
    assert_eq!(
        v,
        json!({"agents": [{"kind": "anthropic", "hint": "wxyz"}]})
    );
    assert!(!v.to_string().contains("sk-ant"), "{v}");
    let (s, v, _) = call(&r, "GET", &core_agents, Some(&ct), None).await;
    assert_eq!(s, StatusCode::OK);
    assert_eq!(
        v,
        json!({"agents": [{"kind": "anthropic", "hint": "wxyz"}]})
    );
    // Only a core of that Cluster.
    let (s, _, _) = call(&r, "GET", &core_agents, Some(at), None).await;
    assert_eq!(s, StatusCode::UNAUTHORIZED);
    let (s, _, _) = call(&r, "DELETE", &format!("{agents}/anthropic"), Some(at), None).await;
    assert_eq!(s, StatusCode::NO_CONTENT);
    assert_eq!(cluster.agents.lock().unwrap().last().unwrap().2, None);
    let (_, v, _) = call(&r, "GET", &agents, Some(at), None).await;
    assert_eq!(v, json!({"agents": []}));

    // Worker hosts: the core's calls go to the Quark Cluster for its own data
    // plane only, and only with its core token.
    let machines = format!("/v1/data-planes/{dp}/machines");
    let (s, v, _) = call(&r, "GET", &machines, Some(&ct), None).await;
    assert_eq!(s, StatusCode::OK, "{v}");
    assert_eq!(v[0]["name"], "w1");
    let (s, _, _) = call(&r, "GET", &machines, Some(at), None).await;
    assert_eq!(s, StatusCode::UNAUTHORIZED);
    let (s, v, _) = call(&r, "PUT", &format!("{machines}/w1"), Some(&ct), None).await;
    assert_eq!((s, v["state"].as_str()), (StatusCode::OK, Some("running")));
    let (s, _, _) = call(&r, "GET", &format!("{machines}/gone"), Some(&ct), None).await;
    assert_eq!(s, StatusCode::NOT_FOUND);
    let (s, _, _) = call(&r, "GET", &format!("{machines}/Bad_Name"), Some(&ct), None).await;
    assert_eq!(s, StatusCode::BAD_REQUEST);
    let (s, _, _) = call(
        &r,
        "POST",
        &format!("{machines}/w1/link"),
        Some(&ct),
        Some(json!({"knock": "{\"nonce\":\"n\"}"})),
    )
    .await;
    assert_eq!(s, StatusCode::ACCEPTED);
    let (s, _, _) = call(
        &r,
        "POST",
        &format!("{machines}/w1/link"),
        Some(&ct),
        Some(json!({"knock": "two\nlines"})),
    )
    .await;
    assert_eq!(s, StatusCode::BAD_REQUEST);
    let (s, _, _) = call(
        &r,
        "POST",
        &format!("{machines}/w1/suspend"),
        Some(&ct),
        None,
    )
    .await;
    assert_eq!(s, StatusCode::NO_CONTENT);
    let (s, _, _) = call(
        &r,
        "POST",
        &format!("{machines}/w1/explode"),
        Some(&ct),
        None,
    )
    .await;
    assert_eq!(s, StatusCode::NOT_FOUND);
    let calls = cluster.machines.lock().unwrap().clone();
    assert!(calls.iter().all(|(d, ..)| *d == dp), "{calls:?}");
    assert!(calls.contains(&(
        dp.clone(),
        "POST".into(),
        "/w1/link".into(),
        Some(json!({"knock": "{\"nonce\":\"n\"}"}))
    )));
    assert_eq!(calls.len(), 5, "{calls:?}");

    // A worker host made for one project carries its name to the Quark Cluster.
    let (s, _, _) = call(
        &r,
        "PUT",
        &format!("{machines}/p1"),
        Some(&ct),
        Some(json!({"project": "prj_1"})),
    )
    .await;
    assert_eq!(s, StatusCode::OK);
    assert_eq!(
        cluster.machines.lock().unwrap().last().unwrap(),
        &(
            dp.clone(),
            "PUT".into(),
            "/p1".into(),
            Some(json!({"project": "prj_1"}))
        )
    );
    let (s, _, _) = call(
        &r,
        "PUT",
        &format!("{machines}/p1"),
        Some(&ct),
        Some(json!({"project": "../x"})),
    )
    .await;
    assert_eq!(s, StatusCode::BAD_REQUEST);

    // Custom secrets: the default policy allows them as variables and at the edge.
    let policy = format!("/v1/orgs/{org}/secret-policy");
    let (s, v, _) = call(&r, "GET", &policy, Some(at), None).await;
    assert_eq!(s, StatusCode::OK, "{v}");
    assert_eq!(
        (
            v["allowed"].as_bool(),
            v["value_mode"].as_bool(),
            v["hosts"].is_null()
        ),
        (Some(true), Some(true), true)
    );
    let secret = format!("/v1/data-planes/{dp}/projects/prj_1/secrets/sec_hf0001");
    let hf = json!({"mode": "edge", "hosts": ["huggingface.co", "*.huggingface.co"], "header": "Authorization", "prefix": "Bearer ", "value": "hf_abc"});
    let (s, _, _) = call(&r, "PUT", &secret, Some(at), Some(hf.clone())).await;
    assert_eq!(s, StatusCode::UNAUTHORIZED, "only the core");
    let (s, v, _) = call(&r, "PUT", &secret, Some(&ct), Some(hf.clone())).await;
    assert_eq!(s, StatusCode::NO_CONTENT, "{v}");
    {
        let sent = cluster.secrets.lock().unwrap().clone();
        assert_eq!(sent.len(), 2, "{sent:?}");
        assert_eq!(sent[0].2, "/secret-policy");
        assert_eq!(sent[1].2, "/projects/prj_1/secrets/sec_hf0001");
        assert_eq!(sent[1].3.as_ref().unwrap()["value"], "hf_abc");
    }
    // An admin who allows only the edge refuses variables.
    let (s, _, _) = call(
        &r,
        "PUT",
        &policy,
        Some(at),
        Some(json!({"allowed": true, "value_mode": false, "hosts": null, "blocked": []})),
    )
    .await;
    assert_eq!(s, StatusCode::OK);
    let real = json!({"mode": "value", "hosts": ["api.groq.com"]});
    let (s, v, _) = call(
        &r,
        "PUT",
        &format!("/v1/data-planes/{dp}/projects/prj_1/secrets/sec_gq0001"),
        Some(&ct),
        Some(real.clone()),
    )
    .await;
    assert_eq!(s, StatusCode::FORBIDDEN, "{v}");
    let (s, v, _) = call(&r, "PUT", &format!("/v1/data-planes/{dp}/projects/prj_1/secrets/sec_bad0001"), Some(&ct),
        Some(json!({"mode": "edge", "hosts": ["github.com"], "header": "Authorization", "value": "x"}))).await;
    assert_eq!(s, StatusCode::UNPROCESSABLE_ENTITY, "{v}");

    // The admin allows the real value, for listed hosts only.
    let (s, v, _) = call(&r, "PUT", &policy, Some(at),
        Some(json!({"allowed": true, "value_mode": true, "hosts": ["Huggingface.co", "api.groq.com"], "blocked": []}))).await;
    assert_eq!(s, StatusCode::OK, "{v}");
    assert_eq!(v["hosts"], json!(["huggingface.co", "api.groq.com"]));
    let n = cluster.secrets.lock().unwrap().len();
    let (s, v, _) = call(
        &r,
        "PUT",
        &format!("/v1/data-planes/{dp}/projects/prj_1/secrets/sec_gq0001"),
        Some(&ct),
        Some(real),
    )
    .await;
    assert_eq!(s, StatusCode::NO_CONTENT, "{v}");
    assert_eq!(
        cluster.secrets.lock().unwrap().len(),
        n,
        "a real value never reaches the edge"
    );
    let (s, _, _) = call(
        &r,
        "PUT",
        &format!("/v1/data-planes/{dp}/projects/prj_1/secrets/sec_gq0002"),
        Some(&ct),
        Some(json!({"mode": "value", "hosts": ["api.groq.com"], "value": "gsk"})),
    )
    .await;
    assert_eq!(s, StatusCode::BAD_REQUEST);
    let (s, _, _) = call(&r, "PUT", &format!("/v1/data-planes/{dp}/projects/prj_1/secrets/sec_rp0001"), Some(&ct),
        Some(json!({"mode": "edge", "hosts": ["api.replicate.com"], "header": "Authorization", "value": "r8"}))).await;
    assert_eq!(s, StatusCode::FORBIDDEN, "a host the org doesn't list");
    let (_, v, _) = call(&r, "GET", &policy, Some(at), None).await;
    assert_eq!(
        (
            v["secrets"].as_i64(),
            v["projects"].as_i64(),
            v["value_secrets"].as_i64()
        ),
        (Some(2), Some(1), Some(1)),
        "{v}"
    );
    let (s, v, _) = call(
        &r,
        "GET",
        &format!("/v1/data-planes/{dp}/secret-policy"),
        Some(&ct),
        None,
    )
    .await;
    assert_eq!(
        (s, v["value_mode"].as_bool(), v["edge"].as_bool()),
        (StatusCode::OK, Some(true), Some(true)),
        "{v}"
    );
    assert!(!v.to_string().contains("hf_abc"));

    // Off: kept here and pushed to the edge.
    let (s, _, _) = call(
        &r,
        "PUT",
        &policy,
        Some(at),
        Some(json!({"allowed": false, "value_mode": false, "hosts": null})),
    )
    .await;
    assert_eq!(s, StatusCode::OK);
    assert_eq!(
        cluster.secrets.lock().unwrap().last().unwrap(),
        &(
            dp.clone(),
            "PUT".into(),
            "/secret-policy".into(),
            Some(json!({"allowed": false, "hosts": null, "blocked": []}))
        )
    );
    let (s, _, _) = call(&r, "PUT", &secret, Some(&ct), Some(hf)).await;
    assert_eq!(s, StatusCode::FORBIDDEN);
    let (s, _, _) = call(&r, "DELETE", &secret, Some(&ct), None).await;
    assert_eq!(s, StatusCode::NO_CONTENT, "removing is always allowed");
    assert_eq!(cluster.secrets.lock().unwrap().last().unwrap().1, "DELETE");
    let (_, v, _) = call(&r, "GET", &policy, Some(at), None).await;
    assert_eq!(v["secrets"].as_i64(), Some(1));
}

/// A Quark Cluster that can't make Clusters (its own database is down, say):
/// every provision fails, and it records what it was asked to take away.
#[derive(Default)]
struct BrokenCluster {
    provisions: AtomicU64,
    deleted: std::sync::Mutex<Vec<String>>,
}

#[async_trait]
impl quark_control::clusters::Clusters for BrokenCluster {
    async fn provision(&self, _: &str, _: &str, _: Option<&str>, _: &str) -> anyhow::Result<()> {
        self.provisions.fetch_add(1, Ordering::SeqCst);
        anyhow::bail!("the Quark Cluster's database is down")
    }
    async fn set_org_agent(
        &self,
        _: &str,
        _: &str,
        _: Option<&str>,
        _: &[String],
    ) -> anyhow::Result<()> {
        Ok(())
    }
    async fn delete(&self, data_plane: &str) -> anyhow::Result<()> {
        self.deleted.lock().unwrap().push(data_plane.into());
        Ok(())
    }
    fn is_cluster(&self, _: &str) -> bool {
        false
    }
    fn github_at_egress(&self) -> bool {
        false
    }
}

#[tokio::test]
async fn a_cluster_that_cant_be_made_waits_for_try_again_instead_of_piling_up() {
    let Ok(url) = std::env::var("QUARK_CONTROL_TEST_DATABASE_URL") else {
        eprintln!("skipped: QUARK_CONTROL_TEST_DATABASE_URL not set");
        return;
    };
    let db = Db::connect(&DbConfig {
        url,
        tls: false,
        ca_pem: None,
    })
    .await
    .unwrap();
    let cluster = Arc::new(BrokenCluster::default());
    let r = quark_control::router(Arc::new(App {
        db,
        issuer: Issuer::new(URL, KeyPair::generate().unwrap()),
        idp: Arc::new(FakeIdp),
        github: Arc::new(FakeGitHub),
        clusters: Some(cluster.clone()),
        sites: Arc::new(FakeSites),
        openai: Arc::new(FakeOpenAi),
        kiro: Arc::new(FakeKiro),
        sign_in: Default::default(),
        push: Arc::new(quark_control::push::NotConfigured),
    }));
    let who = person();
    let (session, _) = browser_sign_in(&r, &who, &[]).await;
    let cookies = [session];

    // Their runtime starts from the console (New project); the make fails in the background.
    let (_, to) = browser_form(&r, "/orgs", &cookies, "name=Broken").await;
    assert!(to.unwrap().starts_with("/?org="));
    let ada = sign_in(&r, &who).await;
    let at = ada["access_token"].as_str().unwrap();
    let (_, me, _) = call(&r, "GET", "/v1/me", Some(at), None).await;
    let org = me["orgs"][0]["id"].as_str().unwrap().to_string();
    let planes = format!("/v1/orgs/{org}/data-planes");
    let (s, v, _) = call(
        &r,
        "POST",
        &planes,
        Some(at),
        Some(json!({"name": "Ada's runtime", "region": "cluster"})),
    )
    .await;
    assert_eq!(s, StatusCode::CREATED, "{v}");
    let mut failed = false;
    for _ in 0..100 {
        let (_, list, _) = call(&r, "GET", &planes, Some(at), None).await;
        if list["data_planes"][0]["status"] == "failed" {
            failed = true;
            break;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    assert!(failed, "the failure is recorded");
    assert_eq!(cluster.provisions.load(Ordering::SeqCst), 1);
    // Undone right after it is marked failed, in the same background task.
    for _ in 0..100 {
        if !cluster.deleted.lock().unwrap().is_empty() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    assert_eq!(
        cluster.deleted.lock().unwrap().len(),
        1,
        "what was made is undone"
    );

    // Opening Quark Cloud makes no more: the console shows it.
    for _ in 0..3 {
        let (s, _, loc, _) = browse(&r, "/", &cookies).await;
        assert_eq!(s, StatusCode::SEE_OTHER);
        assert!(loc.unwrap().starts_with("/console/"));
    }
    assert_eq!(cluster.provisions.load(Ordering::SeqCst), 1);

    // Try again needs the page's own origin, then makes exactly one more.
    let (s, _, _) = browser_post(&r, "/start-again", &cookies, Some("https://evil.example")).await;
    assert_eq!(s, StatusCode::FORBIDDEN);
    assert_eq!(cluster.provisions.load(Ordering::SeqCst), 1);
    let (s, to, _) = browser_post(&r, "/start-again", &cookies, Some(URL)).await;
    assert_eq!(s, StatusCode::SEE_OTHER);
    assert!(to.unwrap().starts_with("/?org="));
    for _ in 0..200 {
        if cluster.provisions.load(Ordering::SeqCst) == 2 {
            break;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    assert_eq!(cluster.provisions.load(Ordering::SeqCst), 2);
    // The second make fails and stays `failed`; the first one is gone.
    for _ in 0..200 {
        let (_, list, _) = call(&r, "GET", &planes, Some(at), None).await;
        if list["data_planes"]
            .as_array()
            .is_some_and(|rows| rows.len() == 1 && rows[0]["status"] == "failed")
        {
            break;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }

    // The failed ones don't show as the person's Clusters any more, beyond the latest.
    let (_, list, _) = call(
        &r,
        "GET",
        &format!("/v1/orgs/{org}/data-planes"),
        Some(at),
        None,
    )
    .await;
    let statuses: Vec<_> = list["data_planes"]
        .as_array()
        .unwrap()
        .iter()
        .map(|d| d["status"].as_str().unwrap().to_string())
        .collect();
    assert_eq!(statuses, ["failed"]);
}

async fn form_post(
    r: &axum::Router,
    path: &str,
    cookies: &[String],
    origin: &str,
    form: &str,
) -> (StatusCode, String) {
    let req = Request::post(path)
        .header("cookie", cookies.join("; "))
        .header("origin", origin)
        .header("content-type", "application/x-www-form-urlencoded")
        .body(Body::from(form.to_string()))
        .unwrap();
    let res = r.clone().oneshot(req).await.unwrap();
    let status = res.status();
    let bytes = res.into_body().collect().await.unwrap().to_bytes();
    (status, String::from_utf8_lossy(&bytes).into_owned())
}

#[tokio::test]
async fn the_device_page_signs_another_device_in_from_a_browser() {
    let Some(r) = app().await else {
        eprintln!("skipped: QUARK_CONTROL_TEST_DATABASE_URL not set");
        return;
    };
    let (_, start, _) = call(
        &r,
        "POST",
        "/v1/auth/device",
        None,
        Some(json!({"device": "Quark CLI on box"})),
    )
    .await;
    let device_code = start["device_code"].as_str().unwrap().to_string();
    let user_code = start["user_code"].as_str().unwrap().to_string();
    assert_eq!(start["verification_uri"], format!("{URL}/device"));

    // Signed out, the page asks for sign-in and remembers to come back.
    let (s, set, _, body) = browse(&r, "/device", &[]).await;
    assert_eq!(s, StatusCode::OK);
    assert!(body.contains("Continue with GitHub"), "{body}");
    let next = set
        .iter()
        .find(|c| c.starts_with("quark_cloud_next="))
        .unwrap()
        .clone();
    let (session, to) = browser_sign_in(&r, &person(), std::slice::from_ref(&next)).await;
    assert_eq!(to.as_deref(), Some("/device"));
    let cookies = [session];
    let (_, _, _, body) = browse(&r, &format!("/device?code={user_code}"), &cookies).await;
    // The code is waiting: the page names the device before it is connected.
    assert!(body.contains(&format!("value=\"{user_code}\"")), "{body}");
    assert!(body.contains("Connect Quark CLI on box?"), "{body}");

    // Another origin can't approve; a wrong code says so; the right one signs it in.
    let (s, _) = form_post(
        &r,
        "/device",
        &cookies,
        "https://evil.example",
        &format!("code={user_code}"),
    )
    .await;
    assert_eq!(s, StatusCode::FORBIDDEN);
    let (s, body) = form_post(&r, "/device", &cookies, URL, "code=BCDF-GHJB").await;
    assert_eq!(s, StatusCode::OK);
    assert!(
        body.contains("isn&#39;t waiting") || body.contains("isn't waiting"),
        "{body}"
    );
    let (_, body) = form_post(&r, "/device", &cookies, URL, &format!("code={user_code}")).await;
    assert!(body.contains("Quark CLI on box is connected"), "{body}");
    let (s, v, _) = call(
        &r,
        "POST",
        "/v1/auth/device/token",
        None,
        Some(json!({"device_code": device_code})),
    )
    .await;
    assert_eq!(s, StatusCode::OK, "{v}");
    assert!(v["refresh_token"].is_string());
}

#[tokio::test]
async fn the_console_is_served_at_slash_console_after_signing_in() {
    let Some(r) = app().await else {
        eprintln!("skipped: QUARK_CONTROL_TEST_DATABASE_URL not set");
        return;
    };
    // The only test that serves the console, so setting its directory here races with no other.
    let dir = std::env::temp_dir().join(format!("quark-console-{}", std::process::id()));
    std::fs::create_dir_all(dir.join("assets")).unwrap();
    std::fs::write(
        dir.join("console.html"),
        "<!doctype html><title>Console</title>",
    )
    .unwrap();
    std::fs::write(dir.join("assets/app.js"), "console.log(1)").unwrap();
    std::env::set_var("QUARK_CONTROL_CONSOLE_DIR", &dir);

    let (s, _, loc, _) = browse(&r, "/console", &[]).await;
    assert_eq!(s, StatusCode::PERMANENT_REDIRECT);
    assert_eq!(loc.as_deref(), Some("/console/"));

    // Its files need no sign-in; its pages do, and sign-in comes back to them.
    let (s, _, _, body) = browse(&r, "/console/assets/app.js", &[]).await;
    assert_eq!((s, body.as_str()), (StatusCode::OK, "console.log(1)"));
    let (s, _, _, _) = browse(&r, "/console/assets/missing.js", &[]).await;
    assert_eq!(s, StatusCode::NOT_FOUND);
    let (_, _, _, body) = browse(&r, "/console/../Cargo.toml", &[]).await;
    assert!(!body.contains("[package]"), "{body}");
    let (s, set, _, body) = browse(&r, "/console/people", &[]).await;
    assert_eq!(s, StatusCode::OK);
    assert!(body.contains("Continue with GitHub"), "{body}");
    let next = set
        .iter()
        .find(|c| c.starts_with("quark_cloud_next="))
        .unwrap()
        .clone();
    let (session, to) = browser_sign_in(&r, &person(), std::slice::from_ref(&next)).await;
    assert_eq!(to.as_deref(), Some("/console/people"));

    let cookies = [session];
    let (s, _, _, body) = browse(&r, "/console/people", &cookies).await;
    assert_eq!(s, StatusCode::OK);
    assert!(body.contains("<title>Console</title>"), "{body}");

    // A Quark Cloud built without the console says so.
    std::env::set_var("QUARK_CONTROL_CONSOLE_DIR", dir.join("nowhere"));
    let (_, _, _, body) = browse(&r, "/console/", &cookies).await;
    assert!(
        body.contains("isn&#39;t installed") || body.contains("isn't installed"),
        "{body}"
    );
    std::fs::remove_dir_all(&dir).ok();
}

#[tokio::test]
async fn the_fleet_says_which_clusters_are_awake() {
    let Some(r) = app().await else {
        eprintln!("skipped: QUARK_CONTROL_TEST_DATABASE_URL not set");
        return;
    };
    let me = sign_in(&r, &person()).await;
    let token = me["access_token"].as_str().unwrap();
    let (s, o, _) = call(
        &r,
        "POST",
        "/v1/orgs",
        Some(token),
        Some(json!({"name": "Fleet"})),
    )
    .await;
    assert_eq!(s, StatusCode::CREATED, "{o}");
    let org = o["id"].as_str().unwrap().to_string();
    // This Quark Cloud has no Quark Cluster: nothing to ask, and it says so.
    let (s, v, _) = call(
        &r,
        "GET",
        &format!("/v1/orgs/{org}/fleet"),
        Some(token),
        None,
    )
    .await;
    assert_eq!(s, StatusCode::OK, "{v}");
    assert_eq!(v["reachable"], false);
    // A Cluster records who made it.
    let (s, made, _) = call(
        &r,
        "POST",
        &format!("/v1/orgs/{org}/data-planes"),
        Some(token),
        Some(json!({"name": "team", "region": "us-east-1"})),
    )
    .await;
    assert_eq!(s, StatusCode::CREATED, "{made}");
    assert_eq!(made["data_plane"]["created_by"], me["user"]["id"]);
}

#[tokio::test]
async fn admins_choose_which_agents_people_sign_in_to_and_how() {
    let Some(r) = app().await else {
        eprintln!("skipped: QUARK_CONTROL_TEST_DATABASE_URL not set");
        return;
    };
    let me = sign_in(&r, &person()).await;
    let token = me["access_token"].as_str().unwrap();
    let (_, o, _) = call(
        &r,
        "POST",
        "/v1/orgs",
        Some(token),
        Some(json!({"name": "Policies"})),
    )
    .await;
    let org = o["id"].as_str().unwrap().to_string();
    let path = format!("/v1/orgs/{org}/agent-policies");
    // Nothing set: every agent is allowed, either way.
    let (s, v, _) = call(&r, "GET", &path, Some(token), None).await;
    assert_eq!(s, StatusCode::OK, "{v}");
    assert_eq!(v["policies"], json!([]));
    // Subscription only for Claude Code; Codex not allowed.
    let (s, v, _) = call(
        &r,
        "PUT",
        &format!("{path}/claude-code"),
        Some(token),
        Some(json!({"allowed": true, "subscription": true, "api_key": false})),
    )
    .await;
    assert_eq!(s, StatusCode::OK, "{v}");
    let (s, _, _) = call(
        &r,
        "PUT",
        &format!("{path}/codex"),
        Some(token),
        Some(json!({"allowed": false, "subscription": false, "api_key": false})),
    )
    .await;
    assert_eq!(s, StatusCode::OK);
    // Allowed with no way to sign in is refused, as is a name that isn't an agent's.
    let (s, _, _) = call(
        &r,
        "PUT",
        &format!("{path}/kiro"),
        Some(token),
        Some(json!({"allowed": true, "subscription": false, "api_key": false})),
    )
    .await;
    assert_eq!(s, StatusCode::BAD_REQUEST);
    let (s, _, _) = call(
        &r,
        "PUT",
        &format!("{path}/Not%20One"),
        Some(token),
        Some(json!({"allowed": false, "subscription": false, "api_key": false})),
    )
    .await;
    assert_eq!(s, StatusCode::NOT_FOUND);
    let (_, v, _) = call(&r, "GET", &path, Some(token), None).await;
    assert_eq!(
        v["policies"],
        json!([
            {"harness": "claude-code", "allowed": true, "subscription": true, "api_key": false},
            {"harness": "codex", "allowed": false, "subscription": false, "api_key": false},
        ])
    );
    // Someone outside the org sees nothing.
    let other = sign_in(&r, &person()).await;
    let (s, _, _) = call(&r, "GET", &path, other["access_token"].as_str(), None).await;
    assert_eq!(s, StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn a_test_person_signs_in_beside_github_on_this_machine() {
    let Some(r) = app_with(Arc::new(quark_control::idp::TestPeople(Arc::new(FakeIdp)))).await
    else {
        eprintln!("skipped: QUARK_CONTROL_TEST_DATABASE_URL not set");
        return;
    };
    let (_, _, _, page) = browse(&r, "/", &[]).await;
    assert!(
        page.contains("Continue with GitHub") && page.contains("Sign in as a test person"),
        "{page}"
    );
    let login = format!("dana-{}", N.fetch_add(1, Ordering::SeqCst));
    let (s, set, loc, _) = browse(&r, &format!("/auth/web/test?login={login}"), &[]).await;
    assert_eq!(s, StatusCode::SEE_OTHER);
    let pkce = set
        .iter()
        .find(|c| c.starts_with("quark_cloud_pkce="))
        .unwrap()
        .clone();
    let to = loc.unwrap();
    assert!(
        to.starts_with(&format!("{URL}/v1/auth/github/callback?")),
        "{to}"
    );
    let path = to.strip_prefix(URL).unwrap().to_string();
    let (_, _, back, _) = browse(&r, &path, &[]).await;
    let code = query(&back.unwrap(), "code").unwrap();
    let (s, set, _, _) = browse(&r, &format!("/auth/web/done?code={code}"), &[pkce]).await;
    assert_eq!(s, StatusCode::SEE_OTHER);
    assert!(set
        .iter()
        .any(|c| c.starts_with("quark_cloud_session=") && c.len() > 20));
    // A name that can't be a login is refused; without test people there is no such page.
    let (s, _, _, _) = browse(&r, "/auth/web/test?login=a%20b", &[]).await;
    assert_eq!(s, StatusCode::BAD_REQUEST);
    let plain = app().await.unwrap();
    let (s, _, _, page) = browse(&plain, "/auth/web/test?login=dana", &[]).await;
    assert_eq!(s, StatusCode::NOT_FOUND);
    let (_, _, _, page2) = browse(&plain, "/", &[]).await;
    assert!(!page2.contains("test person"), "{page} {page2}");
}

#[tokio::test]
async fn only_a_clusters_owner_or_an_admin_puts_it_to_sleep_or_upgrades_it() {
    let Some(r) = app().await else {
        eprintln!("skipped: QUARK_CONTROL_TEST_DATABASE_URL not set");
        return;
    };
    let me = sign_in(&r, &person()).await;
    let token = me["access_token"].as_str().unwrap();
    let (_, o, _) = call(
        &r,
        "POST",
        "/v1/orgs",
        Some(token),
        Some(json!({"name": "Sleepers"})),
    )
    .await;
    let org = o["id"].as_str().unwrap().to_string();
    let (_, made, _) = call(
        &r,
        "POST",
        &format!("/v1/orgs/{org}/data-planes"),
        Some(token),
        Some(json!({"name": "team", "region": "us-east-1"})),
    )
    .await;
    let dp = made["data_plane"]["id"].as_str().unwrap().to_string();
    let base = format!("/v1/orgs/{org}/data-planes/{dp}");
    let (s, _, _) = call(&r, "POST", &format!("{base}/explode"), Some(token), None).await;
    assert_eq!(s, StatusCode::NOT_FOUND);
    // Deployed by hand, not on a Quark Cluster Quark Cloud runs: nothing to ask.
    let (s, v, _) = call(&r, "POST", &format!("{base}/upgrade"), Some(token), None).await;
    assert_eq!(s, StatusCode::BAD_REQUEST, "{v}");
    // A member who doesn't own it may not.
    let (_, inv, _) = call(
        &r,
        "POST",
        &format!("/v1/orgs/{org}/invitations"),
        Some(token),
        Some(json!({"role": "member"})),
    )
    .await;
    let other = sign_in(&r, &person()).await;
    let ot = other["access_token"].as_str().unwrap();
    let (s, _, _) = call(
        &r,
        "POST",
        "/v1/invitations/accept",
        Some(ot),
        Some(json!({"code": inv["code"]})),
    )
    .await;
    assert_eq!(s, StatusCode::OK);
    let (s, _, _) = call(&r, "POST", &format!("{base}/suspend"), Some(ot), None).await;
    assert_eq!(s, StatusCode::FORBIDDEN);
}

#[tokio::test]
async fn an_org_keeps_an_owner_who_alone_renames_or_deletes_it() {
    let Some(r) = app().await else {
        eprintln!("skipped: QUARK_CONTROL_TEST_DATABASE_URL not set");
        return;
    };
    let _guard = ORG_DELETION.lock().await;
    let ann = sign_in(&r, &person()).await;
    let at = ann["access_token"].as_str().unwrap();
    let ann_id = call(&r, "GET", "/v1/me", Some(at), None).await.1["user"]["id"]
        .as_str()
        .unwrap()
        .to_string();
    let (s, o, _) = call(
        &r,
        "POST",
        "/v1/orgs",
        Some(at),
        Some(json!({"name": "Owners & Co"})),
    )
    .await;
    assert_eq!(s, StatusCode::CREATED, "{o}");
    assert_eq!(o["owner"], true);
    assert!(o["slug"].as_str().unwrap().starts_with("owners-co"), "{o}");
    let org = o["id"].as_str().unwrap().to_string();

    // Bob joins as an admin.
    let (_, inv, _) = call(
        &r,
        "POST",
        &format!("/v1/orgs/{org}/invitations"),
        Some(at),
        Some(json!({"role": "admin"})),
    )
    .await;
    let bob = sign_in(&r, &person()).await;
    let bt = bob["access_token"].as_str().unwrap();
    let (s, v, _) = call(
        &r,
        "POST",
        "/v1/invitations/accept",
        Some(bt),
        Some(json!({"code": inv["code"]})),
    )
    .await;
    assert!(s.is_success(), "{v}");
    let bob_id = call(&r, "GET", "/v1/me", Some(bt), None).await.1["user"]["id"]
        .as_str()
        .unwrap()
        .to_string();

    // An admin who isn't an owner can't rename the org, demote or remove the owner.
    let rename = json!({"name": "Renamed", "slug": "renamed-org"});
    assert_eq!(
        call(
            &r,
            "PATCH",
            &format!("/v1/orgs/{org}"),
            Some(bt),
            Some(rename.clone())
        )
        .await
        .0,
        StatusCode::FORBIDDEN
    );
    assert_eq!(
        call(
            &r,
            "PATCH",
            &format!("/v1/orgs/{org}/members/{ann_id}"),
            Some(bt),
            Some(json!({"role": "member"}))
        )
        .await
        .0,
        StatusCode::FORBIDDEN
    );
    assert_eq!(
        call(
            &r,
            "DELETE",
            &format!("/v1/orgs/{org}/members/{ann_id}"),
            Some(bt),
            None
        )
        .await
        .0,
        StatusCode::FORBIDDEN
    );

    // The only owner can't leave or step down.
    let (s, v, _) = call(
        &r,
        "DELETE",
        &format!("/v1/orgs/{org}/members/{ann_id}"),
        Some(at),
        None,
    )
    .await;
    assert_eq!(
        (s, v["error"]["code"].as_str()),
        (StatusCode::CONFLICT, Some("last_owner")),
        "{v}"
    );
    assert_eq!(
        call(
            &r,
            "PUT",
            &format!("/v1/orgs/{org}/members/{ann_id}/owner"),
            Some(at),
            Some(json!({"owner": false}))
        )
        .await
        .0,
        StatusCode::CONFLICT
    );

    // The owner renames it; a bad slug is refused.
    assert_eq!(
        call(
            &r,
            "PATCH",
            &format!("/v1/orgs/{org}"),
            Some(at),
            Some(rename)
        )
        .await
        .0,
        StatusCode::NO_CONTENT
    );
    assert_eq!(
        call(
            &r,
            "PATCH",
            &format!("/v1/orgs/{org}"),
            Some(at),
            Some(json!({"slug": "Bad Slug"}))
        )
        .await
        .0,
        StatusCode::BAD_REQUEST
    );
    let (_, me, _) = call(&r, "GET", "/v1/me", Some(at), None).await;
    let mine = me["orgs"]
        .as_array()
        .unwrap()
        .iter()
        .find(|x| x["id"] == org.as_str())
        .unwrap();
    assert_eq!(
        (mine["name"].as_str(), mine["slug"].as_str()),
        (Some("Renamed"), Some("renamed-org"))
    );

    // Bob becomes an owner; then Ann may leave, and Bob is the owner left.
    assert_eq!(
        call(
            &r,
            "PUT",
            &format!("/v1/orgs/{org}/members/{bob_id}/owner"),
            Some(at),
            Some(json!({"owner": true}))
        )
        .await
        .0,
        StatusCode::NO_CONTENT
    );
    let (_, m, _) = call(
        &r,
        "GET",
        &format!("/v1/orgs/{org}/members"),
        Some(at),
        None,
    )
    .await;
    assert!(
        m["members"]
            .as_array()
            .unwrap()
            .iter()
            .all(|x| x["owner"] == true),
        "{m}"
    );
    assert_eq!(
        call(
            &r,
            "DELETE",
            &format!("/v1/orgs/{org}/members/{ann_id}"),
            Some(at),
            None
        )
        .await
        .0,
        StatusCode::NO_CONTENT
    );

    // An org with a Cluster isn't deleted; without one it is.
    let (s, made, _) = call(
        &r,
        "POST",
        &format!("/v1/orgs/{org}/data-planes"),
        Some(bt),
        Some(json!({"name": "c1", "region": "us-west-2"})),
    )
    .await;
    assert_eq!(s, StatusCode::CREATED, "{made}");
    let dp = made["data_plane"]["id"].as_str().unwrap().to_string();
    let (s, v, _) = call(&r, "DELETE", &format!("/v1/orgs/{org}"), Some(bt), None).await;
    assert_eq!(
        (s, v["error"]["code"].as_str()),
        (StatusCode::CONFLICT, Some("has_clusters")),
        "{v}"
    );
    let _ = &dp;
    let (_, v, _) = call(
        &r,
        "GET",
        &format!("/v1/orgs/{org}/summary"),
        Some(bt),
        None,
    )
    .await;
    assert_eq!(v["runtimes"], 1, "{v}");
    let (_, v, _) = call(
        &r,
        "GET",
        "/v1/orgs/slug-available?slug=Bad--Slug",
        Some(bt),
        None,
    )
    .await;
    assert_eq!(
        (v["valid"].as_bool(), v["available"].as_bool()),
        (Some(false), Some(false)),
        "{v}"
    );
    // A taken slug comes back with one that's free.
    let (_, other, _) = call(
        &r,
        "POST",
        "/v1/orgs",
        Some(bt),
        Some(json!({"name": "Other"})),
    )
    .await;
    let other = other["id"].as_str().unwrap().to_string();
    let taken = format!("t{}", &other[other.len() - 8..]);
    let (s, _, _) = call(
        &r,
        "PATCH",
        &format!("/v1/orgs/{org}"),
        Some(bt),
        Some(json!({"slug": taken})),
    )
    .await;
    assert_eq!(s, StatusCode::NO_CONTENT);
    let (s, v, _) = call(
        &r,
        "PATCH",
        &format!("/v1/orgs/{other}"),
        Some(bt),
        Some(json!({"slug": taken})),
    )
    .await;
    assert_eq!(
        (s, v["error"]["code"].as_str()),
        (StatusCode::CONFLICT, Some("slug_taken")),
        "{v}"
    );
    assert_eq!(v["error"]["suggestion"], format!("{taken}-2"));
    let (_, v, _) = call(
        &r,
        "GET",
        &format!("/v1/orgs/slug-available?slug={taken}"),
        Some(bt),
        None,
    )
    .await;
    assert_eq!(
        (v["available"].as_bool(), v["suggestion"].clone()),
        (Some(false), json!(format!("{taken}-2"))),
        "{v}"
    );
    let (s, _, _) = call(
        &r,
        "GET",
        &format!("/v1/orgs/slug-available?slug={taken}"),
        None,
        None,
    )
    .await;
    assert_eq!(s, StatusCode::UNAUTHORIZED);
    // Typing its name deletes it, runtimes and all, in one step.
    let (s, v, _) = call(
        &r,
        "DELETE",
        &format!("/v1/orgs/{org}"),
        Some(bt),
        Some(json!({"confirm_name": "nope"})),
    )
    .await;
    assert_eq!(
        (s, v["error"]["code"].as_str()),
        (StatusCode::BAD_REQUEST, Some("confirm_mismatch")),
        "{v}"
    );
    let (_, me, _) = call(&r, "GET", "/v1/me", Some(bt), None).await;
    let name = me["orgs"]
        .as_array()
        .unwrap()
        .iter()
        .find(|o| o["id"] == org.as_str())
        .unwrap()["name"]
        .clone();
    assert_eq!(
        call(
            &r,
            "DELETE",
            &format!("/v1/orgs/{org}"),
            Some(bt),
            Some(json!({"confirm_name": name}))
        )
        .await
        .0,
        StatusCode::NO_CONTENT
    );
    assert_eq!(
        call(
            &r,
            "GET",
            &format!("/v1/orgs/{org}/members"),
            Some(bt),
            None
        )
        .await
        .0,
        StatusCode::NOT_FOUND
    );
}

#[tokio::test]
async fn an_invited_person_joins_from_set_up_and_picks_between_orgs() {
    let Some(r) = app().await else {
        eprintln!("skipped: QUARK_CONTROL_TEST_DATABASE_URL not set");
        return;
    };
    let ann = sign_in(&r, &person()).await;
    let at = ann["access_token"].as_str().unwrap();
    let (_, o, _) = call(
        &r,
        "POST",
        "/v1/orgs",
        Some(at),
        Some(json!({"name": "Inviters"})),
    )
    .await;
    let org = o["id"].as_str().unwrap().to_string();
    let bob = person();
    let login = bob.split_once(':').unwrap().1.to_string();
    let (_, inv, _) = call(
        &r,
        "POST",
        &format!("/v1/orgs/{org}/invitations"),
        Some(at),
        Some(json!({"role": "member", "login": login})),
    )
    .await;
    let id = inv["id"].as_str().unwrap().to_string();
    // A link invitation for anyone isn't listed: only the link joins with it.
    call(
        &r,
        "POST",
        &format!("/v1/orgs/{org}/invitations"),
        Some(at),
        Some(json!({"role": "viewer"})),
    )
    .await;

    let (session, _) = browser_sign_in(&r, &bob, &[]).await;
    let cookies = [session];
    let (_, _, _, body) = browse(&r, "/", &cookies).await;
    assert!(
        body.contains("You have been invited") && body.contains("Join Inviters"),
        "{body}"
    );
    assert_eq!(body.matches("/join\"").count(), 1, "{body}");

    // Someone else can't use Bob's invitation by its id.
    let (eve, _) = browser_sign_in(&r, &person(), &[]).await;
    let (_, _, _, refused) = browse(&r, "/", std::slice::from_ref(&eve)).await;
    assert!(!refused.contains("Join Inviters"), "{refused}");
    let (s, _) = browser_form(&r, &format!("/invitations/{id}/join"), &[eve], "").await;
    assert_eq!(s, StatusCode::OK, "the not-for-you page");

    let (s, to) = browser_form(&r, &format!("/invitations/{id}/join"), &cookies, "").await;
    assert_eq!(
        (s, to),
        (StatusCode::SEE_OTHER, Some(format!("/?org={org}")))
    );

    // With an org of his own too, `/` asks which to open.
    let (s, _) = browser_form(&r, "/orgs", &cookies, "name=Bob+solo").await;
    assert_eq!(s, StatusCode::SEE_OTHER);
    let (_, _, _, body) = browse(&r, "/", &cookies).await;
    assert!(
        body.contains("Choose an org") && body.contains("Inviters") && body.contains("Bob solo"),
        "{body}"
    );
    assert!(
        body.contains("You're a member") && body.contains("You're an owner"),
        "{body}"
    );

    // Opening one is remembered: the next `/` opens it without asking.
    let (_, set, _, _) = browse(&r, &format!("/?org={org}"), &cookies).await;
    let last = set
        .iter()
        .find(|c| c.starts_with("quark_cloud_org="))
        .expect("remembered")
        .clone();
    let (_, _, _, body) = browse(&r, "/", &[cookies[0].clone(), last]).await;
    assert!(!body.contains("Choose an org"), "{body}");
}

#[tokio::test]
async fn a_person_sees_how_and_where_they_sign_in_and_signs_out_of_one_place() {
    let Some(r) = app().await else {
        eprintln!("skipped: QUARK_CONTROL_TEST_DATABASE_URL not set");
        return;
    };
    let who = person();
    let one = sign_in(&r, &who).await;
    let two = sign_in(&r, &who).await;
    // Renewing the second makes it the most recently used.
    tokio::time::sleep(Duration::from_millis(20)).await;
    let (s, two, _) = call(
        &r,
        "POST",
        "/v1/auth/refresh",
        None,
        Some(json!({"refresh_token": two["refresh_token"]})),
    )
    .await;
    assert_eq!(s, StatusCode::OK);
    let at = two["access_token"].as_str().unwrap();

    let (s, ids, _) = call(&r, "GET", "/v1/me/identities", Some(at), None).await;
    assert_eq!(s, StatusCode::OK, "{ids}");
    assert_eq!(ids["identities"][0]["provider"], json!("github"), "{ids}");
    assert_eq!(ids["identities"].as_array().unwrap().len(), 1);

    let (_, list, _) = call(&r, "GET", "/v1/me/sessions", Some(at), None).await;
    let sessions = list["sessions"].as_array().unwrap();
    assert_eq!(sessions.len(), 2, "{list}");
    assert!(
        sessions.iter().all(|s| s["device"] == json!("test")),
        "{list}"
    );

    // Someone else can't end it.
    let eve = sign_in(&r, &person()).await;
    let first = sessions[1]["id"].as_str().unwrap().to_string();
    let (s, _, _) = call(
        &r,
        "DELETE",
        &format!("/v1/me/sessions/{first}"),
        eve["access_token"].as_str(),
        None,
    )
    .await;
    assert_eq!(s, StatusCode::NOT_FOUND);

    // Ending the first sign-in leaves one, and its refresh token no longer works.
    let (s, _, _) = call(
        &r,
        "DELETE",
        &format!("/v1/me/sessions/{first}"),
        Some(at),
        None,
    )
    .await;
    assert_eq!(s, StatusCode::NO_CONTENT);
    let (_, list, _) = call(&r, "GET", "/v1/me/sessions", Some(at), None).await;
    assert_eq!(list["sessions"].as_array().unwrap().len(), 1, "{list}");
    let (s, _, _) = call(
        &r,
        "POST",
        "/v1/auth/refresh",
        None,
        Some(json!({"refresh_token": one["refresh_token"]})),
    )
    .await;
    assert_eq!(s, StatusCode::UNAUTHORIZED);
}

#[tokio::test]
async fn any_member_starts_a_project_and_only_its_owner_or_an_admin_deletes_it() {
    let Ok(url) = std::env::var("QUARK_CONTROL_TEST_DATABASE_URL") else {
        eprintln!("skipped: QUARK_CONTROL_TEST_DATABASE_URL not set");
        return;
    };
    let db = Db::connect(&DbConfig {
        url,
        tls: false,
        ca_pem: None,
    })
    .await
    .unwrap();
    let r = quark_control::router(Arc::new(App {
        db,
        issuer: Issuer::new(URL, KeyPair::generate().unwrap()),
        idp: Arc::new(FakeIdp),
        github: Arc::new(FakeGitHub),
        clusters: Some(Arc::new(EgressCluster::default())),
        sites: Arc::new(FakeSites),
        openai: Arc::new(FakeOpenAi),
        kiro: Arc::new(FakeKiro),
        sign_in: Default::default(),
        push: Arc::new(quark_control::push::NotConfigured),
    }));
    let ann = sign_in(&r, &person()).await;
    let at = ann["access_token"].as_str().unwrap();
    let (_, o, _) = call(
        &r,
        "POST",
        "/v1/orgs",
        Some(at),
        Some(json!({"name": "Team"})),
    )
    .await;
    let org = o["id"].as_str().unwrap().to_string();
    let join = |role: &'static str| {
        let r = r.clone();
        let org = org.clone();
        let at = at.to_string();
        async move {
            let p = sign_in(&r, &person()).await;
            let (_, inv, _) = call(
                &r,
                "POST",
                &format!("/v1/orgs/{org}/invitations"),
                Some(&at),
                Some(json!({"role": role})),
            )
            .await;
            let (s, _, _) = call(
                &r,
                "POST",
                "/v1/invitations/accept",
                p["access_token"].as_str(),
                Some(json!({"code": inv["code"]})),
            )
            .await;
            assert_eq!(s, StatusCode::OK);
            p["access_token"].as_str().unwrap().to_string()
        }
    };
    let bob = join("member").await;
    let cy = join("member").await;
    let vi = join("viewer").await;
    let start = |t: String, region: &'static str| {
        let r = r.clone();
        let org = org.clone();
        async move {
            call(
                &r,
                "POST",
                &format!("/v1/orgs/{org}/data-planes"),
                Some(&t),
                Some(json!({"name": "checkout", "region": region})),
            )
            .await
        }
    };

    let (s, made, _) = start(bob.clone(), "cluster").await;
    assert_eq!(s, StatusCode::CREATED, "a member starts a project: {made}");
    let dp = made["data_plane"]["id"].as_str().unwrap().to_string();
    assert_eq!(
        start(bob.clone(), "eu-west-1").await.0,
        StatusCode::FORBIDDEN,
        "a core elsewhere is an admin's"
    );
    assert_eq!(
        start(vi.clone(), "cluster").await.0,
        StatusCode::FORBIDDEN,
        "a viewer doesn't start one"
    );
    let (s, again, _) = start(bob.clone(), "cluster").await;
    assert_eq!(
        (s, again["error"]["code"].as_str()),
        (StatusCode::CONFLICT, Some("has_runtime")),
        "one runtime per person per org: {again}"
    );

    let del = format!("/v1/orgs/{org}/data-planes/{dp}");
    assert_eq!(
        call(&r, "DELETE", &del, Some(&cy), None).await.0,
        StatusCode::FORBIDDEN,
        "another member's"
    );
    assert_eq!(
        call(&r, "DELETE", &del, Some(&bob), None).await.0,
        StatusCode::NO_CONTENT,
        "its owner"
    );
    let (s, anew, _) = start(bob.clone(), "cluster").await;
    assert_eq!(
        s,
        StatusCode::CREATED,
        "a deleted runtime doesn't count: its owner starts a new one: {anew}"
    );
    let (s, again, _) = start(cy.clone(), "cluster").await;
    assert_eq!(s, StatusCode::CREATED);
    let theirs = format!(
        "/v1/orgs/{org}/data-planes/{}",
        again["data_plane"]["id"].as_str().unwrap()
    );
    assert_eq!(
        call(&r, "DELETE", &theirs, Some(at), None).await.0,
        StatusCode::NO_CONTENT,
        "an admin"
    );
}

#[tokio::test]
async fn orgs_made_at_once_with_one_name_get_their_own_slugs() {
    let Some(r) = app().await else {
        eprintln!("skipped: QUARK_CONTROL_TEST_DATABASE_URL not set");
        return;
    };
    let ada = sign_in(&r, &person()).await;
    let at = ada["access_token"].as_str().unwrap();
    // A name no other run used, so none finds its slug already taken.
    let name = format!("Rush {}", OffsetDateTime::now_utc().unix_timestamp_nanos());
    let mut calls = tokio::task::JoinSet::new();
    for _ in 0..8 {
        let (r, at, name) = (r.clone(), at.to_string(), name.clone());
        calls.spawn(async move {
            call(
                &r,
                "POST",
                "/v1/orgs",
                Some(&at),
                Some(json!({ "name": name })),
            )
            .await
        });
    }
    let mut slugs = std::collections::HashSet::new();
    while let Some(done) = calls.join_next().await {
        let (s, org, _) = done.unwrap();
        assert!(s.is_success(), "{s} {org}");
        slugs.insert(org["slug"].as_str().unwrap().to_string());
    }
    assert_eq!(slugs.len(), 8);
}

/// Waits for the Quark Cluster to be handed `dp`'s registration code.
async fn code_for(cluster: &EgressCluster, dp: &str) -> String {
    for _ in 0..200 {
        if let Some((_, c)) = cluster.codes.lock().unwrap().iter().find(|(d, _)| d == dp) {
            return c.clone();
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    panic!("{dp} was never made")
}

#[tokio::test]
async fn a_persons_own_sign_ins_reach_only_the_runtimes_they_own() {
    let Ok(url) = std::env::var("QUARK_CONTROL_TEST_DATABASE_URL") else {
        eprintln!("skipped: QUARK_CONTROL_TEST_DATABASE_URL not set");
        return;
    };
    let db = Db::connect(&DbConfig {
        url,
        tls: false,
        ca_pem: None,
    })
    .await
    .unwrap();
    let cluster = Arc::new(EgressCluster::default());
    let r = quark_control::router(Arc::new(App {
        db,
        issuer: Issuer::new(URL, KeyPair::generate().unwrap()),
        idp: Arc::new(FakeIdp),
        github: Arc::new(FakeGitHub),
        clusters: Some(cluster.clone()),
        sites: Arc::new(FakeSites),
        openai: Arc::new(FakeOpenAi),
        kiro: Arc::new(FakeKiro),
        sign_in: Default::default(),
        push: Arc::new(quark_control::push::NotConfigured),
    }));
    let ada = sign_in(&r, &person()).await;
    let at = ada["access_token"].as_str().unwrap();
    let ada_id = ada["user"]["id"].as_str().unwrap().to_string();
    let (_, org, _) = call(
        &r,
        "POST",
        "/v1/orgs",
        Some(at),
        Some(json!({"name": "Mine"})),
    )
    .await;
    let org = org["id"].as_str().unwrap().to_string();
    // A member, Bob, with a project of his own.
    let who = person();
    let login = who.split_once(':').unwrap().1.to_string();
    let (_, inv, _) = call(
        &r,
        "POST",
        &format!("/v1/orgs/{org}/invitations"),
        Some(at),
        Some(json!({"role": "member", "login": login})),
    )
    .await;
    let bob = sign_in(&r, &who).await;
    let bt = bob["access_token"].as_str().unwrap();
    let bob_id = bob["user"]["id"].as_str().unwrap().to_string();
    let (s, _, _) = call(
        &r,
        "POST",
        "/v1/invitations/accept",
        Some(bt),
        Some(json!({"code": inv["code"]})),
    )
    .await;
    assert_eq!(s, StatusCode::OK);
    let make = |t: String| {
        let (r, org) = (r.clone(), org.clone());
        async move {
            let (s, made, _) = call(
                &r,
                "POST",
                &format!("/v1/orgs/{org}/data-planes"),
                Some(&t),
                Some(json!({"name": "p", "region": "cluster"})),
            )
            .await;
            assert_eq!(s, StatusCode::CREATED, "{made}");
            made["data_plane"]["id"].as_str().unwrap().to_string()
        }
    };
    let adas = make(at.to_string()).await;
    let bobs = make(bt.to_string()).await;
    code_for(&cluster, &bobs).await;
    // Each runtime is made for its owner, so a sign-in saved earlier reaches it at once.
    assert!(cluster
        .owners
        .lock()
        .unwrap()
        .contains(&(bobs.clone(), bob_id.clone())));
    assert!(cluster
        .owners
        .lock()
        .unwrap()
        .contains(&(adas.clone(), ada_id.clone())));

    // Bob keeps a Claude token: it goes to the edge with his runtime only, and
    // Quark Cloud keeps the kind and a hint.
    let (s, v, _) = call(&r, "GET", "/v1/me/agents", Some(bt), None).await;
    assert_eq!(
        (s, v),
        (StatusCode::OK, json!({"agents": [], "ready": true}))
    );
    for (kind, key, want) in [
        ("anthropic", "sk-ant-oat01-abcdwxyz", StatusCode::NOT_FOUND),
        ("claude", "short", StatusCode::BAD_REQUEST),
        ("claude", "two words here", StatusCode::BAD_REQUEST),
    ] {
        let (s, _, _) = call(
            &r,
            "PUT",
            &format!("/v1/me/agents/{kind}"),
            Some(bt),
            Some(json!({"key": key})),
        )
        .await;
        assert_eq!(s, want, "{kind} {key}");
    }
    let (s, _, _) = call(
        &r,
        "PUT",
        "/v1/me/agents/claude",
        Some(bt),
        Some(json!({"key": " sk-ant-oat01-abcdwxyz "})),
    )
    .await;
    assert_eq!(s, StatusCode::NO_CONTENT);
    assert_eq!(
        cluster.people.lock().unwrap().last().unwrap(),
        &(
            bob_id.clone(),
            "claude".to_string(),
            Some("sk-ant-oat01-abcdwxyz".to_string()),
            vec![bobs.clone()]
        )
    );
    let (_, v, _) = call(&r, "GET", "/v1/me/agents", Some(bt), None).await;
    assert_eq!(v["agents"][0]["kind"], "claude");
    // The org sees who connected each agent: the count for anyone, the people for admins.
    let policies = format!("/v1/orgs/{org}/agent-policies");
    let (_, v, _) = call(&r, "GET", &policies, Some(at), None).await;
    let c = &v["connections"]["claude-code"];
    assert_eq!(c["connected"], 1, "{v}");
    assert_eq!(
        (
            c["people"][0]["user"]["id"].as_str(),
            c["people"][0]["method"].as_str()
        ),
        (Some(bob_id.as_str()), Some("subscription"))
    );
    let (_, v, _) = call(&r, "GET", &policies, Some(bt), None).await;
    assert_eq!(
        v["connections"]["claude-code"],
        json!({"connected": 1}),
        "{v}"
    );
    let (_, v, _) = call(&r, "GET", "/v1/me/agents", Some(bt), None).await;
    assert_eq!(v["agents"][0]["hint"], "wxyz");
    assert_eq!(
        (
            v["agents"][0]["method"].as_str(),
            v["agents"][0]["harness"].as_str()
        ),
        (Some("subscription"), Some("claude-code"))
    );
    assert!(
        v["agents"][0]["projects"].is_i64() && v["agents"][0]["state"] == "ok",
        "{v}"
    );
    assert!(!v.to_string().contains("abcd"), "{v}");
    let (_, v, _) = call(&r, "GET", "/v1/me/agents", Some(at), None).await;
    assert_eq!(v["agents"], json!([]));

    // Bob's core learns its owner's kinds; Ada's core doesn't get them.
    let core = |dp: String| {
        let (r, cluster, org) = (r.clone(), cluster.clone(), org.clone());
        async move {
            let key = KeyPair::generate().unwrap();
            let (s, v, _) = call(
                &r,
                "POST",
                &format!("/v1/data-planes/{dp}/register"),
                None,
                Some(
                    json!({"code": code_for(&cluster, &dp).await, "jwk": key.public(),
                            "address": "https://core.test/x", "version": "0.4.1"}),
                ),
            )
            .await;
            assert_eq!(s, StatusCode::OK, "{v}");
            Issuer::new(v["core_issuer"].as_str().unwrap(), key)
                .core(
                    &dp,
                    URL,
                    &org,
                    Duration::from_secs(300),
                    OffsetDateTime::now_utc(),
                )
                .unwrap()
        }
    };
    let bob_core = core(bobs.clone()).await;
    let ada_core = core(adas.clone()).await;
    let (s, v, _) = call(
        &r,
        "GET",
        &format!("/v1/data-planes/{bobs}/owner-agents"),
        Some(&bob_core),
        None,
    )
    .await;
    assert_eq!(s, StatusCode::OK, "{v}");
    assert_eq!(v["owner"]["id"], bob_id.as_str());
    assert_eq!(v["agents"], json!(["claude"]));
    let (_, v, _) = call(
        &r,
        "GET",
        &format!("/v1/data-planes/{adas}/owner-agents"),
        Some(&ada_core),
        None,
    )
    .await;
    assert_eq!(v["agents"], json!([]));
    let (s, _, _) = call(
        &r,
        "GET",
        &format!("/v1/data-planes/{bobs}/owner-agents"),
        Some(&ada_core),
        None,
    )
    .await;
    assert_ne!(s, StatusCode::OK);

    // A runtime hands over a sign-in its owner kept in it: it becomes the
    // owner's, as if they had saved it. One they keep already is never
    // replaced, and no runtime hands one to another's owner.
    let hand = |core: String, dp: String, kind: &'static str, key: &'static str| {
        let r = r.clone();
        async move {
            let (s, v, _) = call(
                &r,
                "POST",
                &format!("/v1/data-planes/{dp}/owner-agents/{kind}"),
                Some(&core),
                Some(json!({"key": key})),
            )
            .await;
            (s, v["error"]["code"].as_str().map(str::to_string))
        }
    };
    assert_eq!(
        hand(
            bob_core.clone(),
            bobs.clone(),
            "claude",
            "sk-ant-oat01-fromruntime"
        )
        .await,
        (StatusCode::CONFLICT, Some("exists".into()))
    );
    let (_, v, _) = call(&r, "GET", "/v1/me/agents", Some(bt), None).await;
    assert_eq!(v["agents"][0]["hint"], "wxyz");
    assert_eq!(
        hand(
            ada_core.clone(),
            bobs.clone(),
            "kiro",
            "ksk_fromruntime1234"
        )
        .await
        .0,
        StatusCode::UNAUTHORIZED
    );
    assert_eq!(
        hand(
            ada_core.clone(),
            adas.clone(),
            "anthropic",
            "ksk_fromruntime1234"
        )
        .await
        .0,
        StatusCode::NOT_FOUND
    );
    assert_eq!(
        hand(ada_core.clone(), adas.clone(), "kiro", "short")
            .await
            .0,
        StatusCode::BAD_REQUEST
    );
    assert_eq!(
        hand(
            ada_core.clone(),
            adas.clone(),
            "kiro",
            "ksk_fromruntime1234"
        )
        .await,
        (StatusCode::NO_CONTENT, None)
    );
    assert_eq!(
        cluster.people.lock().unwrap().last().unwrap(),
        &(
            ada_id.clone(),
            "kiro".to_string(),
            Some("ksk_fromruntime1234".to_string()),
            vec![adas.clone()]
        )
    );
    let (_, v, _) = call(&r, "GET", "/v1/me/agents", Some(at), None).await;
    assert_eq!(
        (
            v["agents"][0]["kind"].as_str(),
            v["agents"][0]["hint"].as_str()
        ),
        (Some("kiro"), Some("1234")),
        "{v}"
    );
    assert!(!v.to_string().contains("fromruntime"), "{v}");
    let (s, _, _) = call(&r, "DELETE", "/v1/me/agents/kiro", Some(at), None).await;
    assert_eq!(s, StatusCode::NO_CONTENT);

    // Each runtime reports its Quark projects; the org lists them by name,
    // each with its runtime and owner. A later beat replaces the list.
    let beat = |projects: Value| json!({"address": "https://core.test/x", "version": "0.4.1", "epoch": 1, "nodes": 0, "projects": projects});
    let selah = json!({"id": "prj_s", "name": "Selah", "status": "ready", "repos": 2, "updated_at": "2026-12-14T00:00:00Z",
        "created_at": "2026-12-01T00:00:00Z", "activity": "working", "last_active": "2026-12-14T01:00:00Z",
        "agents": ["claude-code", "kiro"], "repositories": ["acme/app", "tool"]});
    let alpha = json!({"id": "prj_a", "name": "alpha", "status": "provisioning", "repos": 0, "updated_at": "2026-12-14T00:00:00Z"});
    for (core, dp, ps) in [
        (
            &bob_core,
            &bobs,
            json!([selah, {"id": "prj_old", "name": "Old", "status": "ready", "updated_at": "x"}]),
        ),
        (&bob_core, &bobs, json!([selah])),
        (&ada_core, &adas, json!([alpha])),
    ] {
        let (s, v, _) = call(
            &r,
            "POST",
            &format!("/v1/data-planes/{dp}/heartbeat"),
            Some(core),
            Some(beat(ps)),
        )
        .await;
        assert_eq!(s, StatusCode::NO_CONTENT, "{v}");
    }
    let (s, v, _) = call(
        &r,
        "GET",
        &format!("/v1/orgs/{org}/projects"),
        Some(bt),
        None,
    )
    .await;
    assert_eq!(s, StatusCode::OK, "{v}");
    let names: Vec<_> = v["projects"]
        .as_array()
        .unwrap()
        .iter()
        .map(|p| p["name"].as_str().unwrap())
        .collect();
    // A member sees the projects in their own runtime; an admin sees all.
    assert_eq!(names, ["Selah"]);
    assert_eq!(v["projects"][0]["runtime"], bobs.as_str());
    assert_eq!(v["projects"][0]["owner"]["id"], bob_id.as_str());
    assert!(v["projects"][0]["owner"]["name"].is_string(), "{v}");
    assert!(v["projects"][0]["owner"].get("avatar_url").is_some(), "{v}");
    assert_eq!(v["projects"][0]["repos"], 2);
    let p = &v["projects"][0];
    assert_eq!(p["activity"], "working", "{v}");
    assert_eq!(p["agents"], json!(["claude-code", "kiro"]));
    assert_eq!(p["repositories"], json!(["acme/app", "tool"]));
    assert_eq!(p["created_at"], "2026-12-01T00:00:00Z");
    assert_eq!(p["last_active"], "2026-12-14T01:00:00Z");
    assert_eq!(p["kept_until"], Value::Null);
    let (_, v, _) = call(
        &r,
        "GET",
        &format!("/v1/orgs/{org}/projects"),
        Some(at),
        None,
    )
    .await;
    let names: Vec<_> = v["projects"]
        .as_array()
        .unwrap()
        .iter()
        .map(|p| p["name"].as_str().unwrap())
        .collect();
    assert_eq!(names, ["alpha", "Selah"]);
    // A core too old to say reports no activity.
    assert_eq!(v["projects"][0]["activity"], Value::Null, "{v}");
    assert_eq!(v["projects"][0]["agents"], json!([]));

    // People: what each uses is for admins and the person themself.
    let members = format!("/v1/orgs/{org}/members");
    let (_, v, _) = call(&r, "GET", &members, Some(at), None).await;
    let bob_row = v["members"]
        .as_array()
        .unwrap()
        .iter()
        .find(|m| m["user"]["id"] == bob_id.as_str())
        .unwrap()
        .clone();
    assert_eq!(bob_row["projects"], 1, "{v}");
    assert!(
        bob_row["agents"].is_array() && bob_row["last_active"].is_string(),
        "{bob_row}"
    );
    let (_, v, _) = call(&r, "GET", &members, Some(bt), None).await;
    for m in v["members"].as_array().unwrap() {
        let mine = m["user"]["id"] == bob_id.as_str();
        assert_eq!(m.get("projects").is_some(), mine, "{m}");
    }

    // Invitations for several people at once; an email is only a label.
    let invitations = format!("/v1/orgs/{org}/invitations");
    let (s, v, _) = call(
        &r,
        "POST",
        &invitations,
        Some(at),
        Some(
            json!({"role": "member", "logins": ["@cy", "cy", " "], "emails": ["dee@example.com"]}),
        ),
    )
    .await;
    assert_eq!(s, StatusCode::CREATED, "{v}");
    let made = v["invitations"].as_array().unwrap().clone();
    assert_eq!(made.len(), 2, "duplicates and blanks are dropped: {v}");
    assert_eq!(
        (made[0]["login"].as_str(), made[1]["email"].as_str()),
        (Some("cy"), Some("dee@example.com"))
    );
    assert!(made.iter().all(|m| m["code"].is_string()));
    let (s, _, _) = call(
        &r,
        "POST",
        &invitations,
        Some(at),
        Some(json!({"role": "member", "emails": ["nope"]})),
    )
    .await;
    assert_eq!(s, StatusCode::BAD_REQUEST);
    let (_, v, _) = call(&r, "GET", &invitations, Some(at), None).await;
    let dee = v["invitations"]
        .as_array()
        .unwrap()
        .iter()
        .find(|i| i["email"] == "dee@example.com")
        .unwrap()
        .clone();
    assert_eq!(dee["state"], "invited", "{v}");
    // A new link for it: the old code stops working.
    let old = made[1]["code"].as_str().unwrap().to_string();
    let (s, v, _) = call(
        &r,
        "POST",
        &format!("{invitations}/{}/link", dee["id"].as_str().unwrap()),
        Some(at),
        None,
    )
    .await;
    assert_eq!(s, StatusCode::OK, "{v}");
    assert_ne!(v["code"].as_str().unwrap(), old);
    let (s, _, _) = call(
        &r,
        "POST",
        &format!("{invitations}/{}/link", dee["id"].as_str().unwrap()),
        Some(bt),
        None,
    )
    .await;
    assert_eq!(s, StatusCode::FORBIDDEN);
    let (s, _, _) = call(
        &r,
        "POST",
        &format!("{invitations}/inv_nope/link"),
        Some(at),
        None,
    )
    .await;
    assert_eq!(s, StatusCode::NOT_FOUND);
    let (s, _, _) = call(
        &r,
        "POST",
        &format!("/v1/data-planes/{bobs}/heartbeat"),
        Some(&bob_core),
        Some(beat(
            json!([{"id": "", "name": "x", "status": "ready", "updated_at": "x"}]),
        )),
    )
    .await;
    assert_eq!(s, StatusCode::BAD_REQUEST);
    let (s, _, _) = call(
        &r,
        "GET",
        &format!("/v1/orgs/{org}/projects"),
        Some(eve_token(&r).await.as_str()),
        None,
    )
    .await;
    assert_eq!(s, StatusCode::NOT_FOUND);

    // Home: the org's setup (admins) and summary (admins whom members ask).
    let setup = format!("/v1/orgs/{org}/setup");
    let (s, v, _) = call(&r, "GET", &setup, Some(at), None).await;
    assert_eq!(s, StatusCode::OK, "{v}");
    assert_eq!(v["invited"], true, "{v}");
    assert_eq!(v["invite_skipped"], false);
    assert_eq!(v["agents_chosen"], false);
    assert!(v["projects"].as_i64().unwrap() >= 1, "{v}");
    let (s, _, _) = call(&r, "GET", &setup, Some(bt), None).await;
    assert_eq!(s, StatusCode::FORBIDDEN, "a member has no setup to see");
    for step in ["agents_chosen", "invite_skipped"] {
        let (s, _, _) = call(&r, "PUT", &format!("{setup}/{step}"), Some(at), None).await;
        assert_eq!(s, StatusCode::NO_CONTENT);
    }
    let (s, _, _) = call(&r, "PUT", &format!("{setup}/nonsense"), Some(at), None).await;
    assert_eq!(s, StatusCode::NOT_FOUND);
    let (_, v, _) = call(&r, "GET", &setup, Some(at), None).await;
    assert_eq!(
        (v["agents_chosen"].clone(), v["invite_skipped"].clone()),
        (json!(true), json!(true))
    );
    let summary = format!("/v1/orgs/{org}/summary");
    let (_, v, _) = call(&r, "GET", &summary, Some(at), None).await;
    assert_eq!(v["admins"][0]["id"], ada_id.as_str(), "{v}");
    assert!(
        v["people"].as_i64().is_some() && v["projects"].as_i64().is_some(),
        "{v}"
    );
    let (_, v, _) = call(&r, "GET", &summary, Some(bt), None).await;
    assert_eq!(v["admins"][0]["id"], ada_id.as_str(), "{v}");
    assert!(
        v.get("people").is_none(),
        "a member sees only the admins: {v}"
    );
    // An agent the org doesn't allow can't be signed in to.
    let (s, _, _) = call(
        &r,
        "PUT",
        &format!("/v1/orgs/{org}/agent-policies/kiro"),
        Some(at),
        Some(json!({"allowed": false, "subscription": false, "api_key": false})),
    )
    .await;
    assert_eq!(s, StatusCode::OK);
    let (s, v, _) = call(
        &r,
        "PUT",
        "/v1/me/agents/kiro",
        Some(bt),
        Some(json!({"key": "kiro-key-long-enough"})),
    )
    .await;
    assert_eq!(s, StatusCode::FORBIDDEN, "{v}");
    assert_eq!(v["error"]["code"], "agent_not_allowed", "{v}");
    let (s, _, _) = call(
        &r,
        "GET",
        &format!("/v1/orgs/{org}/agent-policies"),
        Some(bt),
        None,
    )
    .await;
    assert_eq!(s, StatusCode::OK, "members read the org's agent policies");

    // Issue trackers: the org turns Jira on at its own site, Bob signs in to it
    // as himself, and his runtime's core is told so.
    let trackers = format!("/v1/orgs/{org}/trackers");
    let (_, v, _) = call(&r, "GET", &trackers, Some(bt), None).await;
    assert_eq!(
        (
            v["trackers"][0]["kind"].as_str(),
            v["trackers"][0]["on"].as_bool()
        ),
        (Some("jira"), Some(false)),
        "{v}"
    );
    let jira = format!("{trackers}/jira");
    let (s, v, _) = call(
        &r,
        "PUT",
        "/v1/me/trackers/jira",
        Some(bt),
        Some(json!({"email": "bob@acme.test", "token": "ATATT3xFfGF0abcd"})),
    )
    .await;
    assert_eq!(
        (s, v["error"]["code"].as_str()),
        (StatusCode::FORBIDDEN, Some("tracker_off"))
    );
    let (s, _, _) = call(&r, "PUT", &jira, Some(bt), Some(json!({"site": "acme"}))).await;
    assert_eq!(s, StatusCode::FORBIDDEN, "members don't turn trackers on");
    for (site, want, code) in [
        ("nope", StatusCode::UNPROCESSABLE_ENTITY, "site_not_found"),
        ("down", StatusCode::BAD_GATEWAY, "check_failed"),
        ("acme.example.com", StatusCode::BAD_REQUEST, "bad_request"),
    ] {
        let (s, v, _) = call(&r, "PUT", &jira, Some(at), Some(json!({"site": site}))).await;
        assert_eq!(
            (s, v["error"]["code"].as_str()),
            (want, Some(code)),
            "{site}"
        );
    }
    let (_, v, _) = call(
        &r,
        "GET",
        &format!("{jira}/check?site=nope.atlassian.net"),
        Some(at),
        None,
    )
    .await;
    assert_eq!(
        v,
        json!({"site": "nope.atlassian.net", "valid": true, "found": false})
    );
    let (_, v, _) = call(
        &r,
        "GET",
        &format!("{jira}/check?site=https://evil.com"),
        Some(at),
        None,
    )
    .await;
    assert_eq!(v["valid"], false);
    let (s, v, _) = call(
        &r,
        "PUT",
        &jira,
        Some(at),
        Some(json!({"site": "https://Acme.atlassian.net/jira/software"})),
    )
    .await;
    assert_eq!(
        (s, v["site"].as_str()),
        (StatusCode::OK, Some("acme.atlassian.net")),
        "{v}"
    );
    let (s, v, _) = call(
        &r,
        "PUT",
        &format!("{trackers}/linear"),
        Some(at),
        Some(json!({"workspace": "https://linear.app/acme/team/QRK"})),
    )
    .await;
    assert_eq!(
        (s, v["workspace"].as_str()),
        (StatusCode::OK, Some("acme")),
        "{v}"
    );
    {
        let sent = cluster.trackers.lock().unwrap();
        assert_eq!(sent.len(), 2);
        assert_eq!(
            (
                sent[0].1.as_str(),
                sent[0].2.as_deref(),
                sent[1].2.as_deref()
            ),
            ("jira", Some("acme.atlassian.net"), Some("api.linear.app"))
        );
        assert!(
            sent[0].3.contains(&bobs) && sent[0].3.contains(&adas),
            "{sent:?}"
        );
    }
    let (s, _, _) = call(
        &r,
        "PUT",
        "/v1/me/trackers/jira",
        Some(bt),
        Some(json!({"token": "ATATT3xFfGF0abcd"})),
    )
    .await;
    assert_eq!(s, StatusCode::BAD_REQUEST, "Jira needs the account's email");
    let sent = cluster.people.lock().unwrap().len();
    let (s, v, _) = call(
        &r,
        "PUT",
        "/v1/me/trackers/jira",
        Some(bt),
        Some(json!({"email": "bob@acme.test", "token": "refused-token"})),
    )
    .await;
    assert_eq!(
        (s, v["error"]["code"].as_str()),
        (StatusCode::UNPROCESSABLE_ENTITY, Some("refused"))
    );
    assert_eq!(
        cluster.people.lock().unwrap().len(),
        sent,
        "a refused token never reaches the edge"
    );
    let (s, _, _) = call(
        &r,
        "PUT",
        "/v1/me/trackers/jira",
        Some(bt),
        Some(json!({"email": "bob@acme.test", "token": "ATATT3xFfGF0abcd"})),
    )
    .await;
    assert_eq!(s, StatusCode::NO_CONTENT);
    assert_eq!(
        cluster.people.lock().unwrap().last().unwrap(),
        &(
            bob_id.clone(),
            "jira".to_string(),
            Some(B64STD.encode("bob@acme.test:ATATT3xFfGF0abcd")),
            vec![bobs.clone()]
        )
    );
    let (_, v, _) = call(&r, "GET", "/v1/me/trackers", Some(bt), None).await;
    assert_eq!(
        (
            v["trackers"][0]["kind"].as_str(),
            v["trackers"][0]["hint"].as_str(),
            v["trackers"][0]["email"].as_str()
        ),
        (Some("jira"), Some("abcd"), Some("bob@acme.test")),
        "{v}"
    );
    assert_eq!(
        v["trackers"][0]["orgs"][0]["site"], "acme.atlassian.net",
        "{v}"
    );
    assert!(!v.to_string().contains("ATATT"), "{v}");
    // His agents' list is his agents only.
    let (_, v, _) = call(&r, "GET", "/v1/me/agents", Some(bt), None).await;
    assert!(
        v["agents"]
            .as_array()
            .unwrap()
            .iter()
            .all(|a| a["kind"] != "jira"),
        "{v}"
    );
    let (_, v, _) = call(
        &r,
        "GET",
        &format!("/v1/data-planes/{bobs}/owner-agents"),
        Some(&bob_core),
        None,
    )
    .await;
    assert_eq!(
        v["trackers"],
        json!([{"kind": "jira", "site": "acme.atlassian.net", "email": "bob@acme.test"}]),
        "{v}"
    );
    let (_, v, _) = call(
        &r,
        "GET",
        &format!("/v1/data-planes/{adas}/owner-agents"),
        Some(&ada_core),
        None,
    )
    .await;
    assert_eq!(v["trackers"], json!([]), "{v}");
    let (_, v, _) = call(&r, "GET", &trackers, Some(at), None).await;
    assert_eq!(
        (
            v["trackers"][0]["on"].as_bool(),
            v["trackers"][0]["connected"].as_i64(),
            v["trackers"][0]["members"].as_i64()
        ),
        (Some(true), Some(1), Some(2)),
        "{v}"
    );
    assert_eq!(
        v["trackers"][0]["people"][0]["user"],
        bob_id.as_str(),
        "{v}"
    );
    let (_, v, _) = call(&r, "GET", &trackers, Some(bt), None).await;
    assert!(
        v["trackers"][0].get("people").is_none(),
        "only admins see who: {v}"
    );
    // Off: the edge stops adding sign-ins, and his core is told.
    let (s, _, _) = call(&r, "DELETE", &jira, Some(at), None).await;
    assert_eq!(s, StatusCode::NO_CONTENT);
    assert_eq!(cluster.trackers.lock().unwrap().last().unwrap().2, None);
    let (_, v, _) = call(
        &r,
        "GET",
        &format!("/v1/data-planes/{bobs}/owner-agents"),
        Some(&bob_core),
        None,
    )
    .await;
    assert_eq!(v["trackers"], json!([]), "{v}");
    let (s, _, _) = call(&r, "DELETE", "/v1/me/trackers/jira", Some(bt), None).await;
    assert_eq!(s, StatusCode::NO_CONTENT);
    assert_eq!(cluster.people.lock().unwrap().last().unwrap().2, None);

    // An AWS account: the org's role trusts Quark's edge with the org's
    // external id; only the people allowed get credentials, for their own
    // runtimes' workers.
    let cloud = format!("/v1/orgs/{org}/cloud-accounts");
    let (s, _, _) = call(
        &r,
        "GET",
        &format!("/v1/orgs/{org}/aws/setup"),
        Some(bt),
        None,
    )
    .await;
    assert_eq!(s, StatusCode::FORBIDDEN);
    let (_, setup, _) = call(
        &r,
        "GET",
        &format!("/v1/orgs/{org}/aws/setup"),
        Some(at),
        None,
    )
    .await;
    let ext = setup["external_id"].as_str().unwrap().to_string();
    // Roles in Quark's own account are a deployment's choice, off by default.
    assert!(setup["own_account"].is_null(), "{setup}");
    assert!(ext.starts_with(&format!("quark-{org}-")), "{setup}");
    assert_eq!(
        setup["trust_policy"]["Statement"][0]["Condition"]["StringEquals"]["sts:ExternalId"],
        ext.as_str()
    );
    // Pod Identity sessions carry session tags, so the role allows them in a
    // statement of their own, without the external id.
    assert_eq!(
        setup["trust_policy"]["Statement"][0]["Action"],
        "sts:AssumeRole"
    );
    assert_eq!(
        setup["trust_policy"]["Statement"][1]["Action"],
        "sts:TagSession"
    );
    assert!(setup["trust_policy"]["Statement"][1]
        .get("Condition")
        .is_none());
    let (_, again, _) = call(
        &r,
        "GET",
        &format!("/v1/orgs/{org}/aws/setup"),
        Some(at),
        None,
    )
    .await;
    assert_eq!(
        again["external_id"],
        ext.as_str(),
        "one external id per org"
    );
    let (_, v, _) = call(
        &r,
        "POST",
        &format!("{cloud}/check"),
        Some(at),
        Some(json!({"role_arn": "arn:aws:iam::404040404040:role/Refused"})),
    )
    .await;
    assert_eq!(v["state"], "refused");
    // A role in Quark's own AWS account may trust it with no external id.
    let (s, v, _) = call(
        &r,
        "POST",
        &format!("{cloud}/check"),
        Some(at),
        Some(json!({"role_arn": "arn:aws:iam::111122223333:role/Admin"})),
    )
    .await;
    assert_eq!(
        (s, v["error"]["code"].as_str()),
        (StatusCode::BAD_REQUEST, Some("own_account")),
        "{v}"
    );
    for (body, want) in [
        (
            json!({"name": "Ours", "account": "111122223333",
            "role_arn": "arn:aws:iam::111122223333:role/Admin"}),
            StatusCode::BAD_REQUEST,
        ),
        // Roles to pass are only for Quark's own account, where its guard
        // refuses the rest; elsewhere the org's role decides.
        (
            json!({"name": "Acme dev", "account": "404040404040",
            "role_arn": "arn:aws:iam::404040404040:role/QuarkAgents",
            "pass_roles": ["arn:aws:iam::404040404040:role/cfn"]}),
            StatusCode::BAD_REQUEST,
        ),
        (
            json!({"name": "Acme dev", "account": "4040 4040 4040",
            "role_arn": "arn:aws:iam::999999999999:role/QuarkAgents"}),
            StatusCode::BAD_REQUEST,
        ),
        (
            json!({"name": "Acme dev", "account": "4040 4040 4040",
            "role_arn": "arn:aws:iam::404040404040:role/Refused"}),
            StatusCode::UNPROCESSABLE_ENTITY,
        ),
    ] {
        let (s, v, _) = call(&r, "POST", &cloud, Some(at), Some(body)).await;
        assert_eq!(s, want, "{v}");
    }
    let (s, dev, _) = call(
        &r,
        "POST",
        &cloud,
        Some(at),
        Some(json!({"name": "Acme dev",
        "account": "4040 4040 4040", "role_arn": "arn:aws:iam::404040404040:role/QuarkAgents"})),
    )
    .await;
    assert_eq!(
        (s, dev["state"].as_str()),
        (StatusCode::CREATED, Some("working")),
        "{dev}"
    );
    let (s, prod, _) = call(
        &r,
        "POST",
        &cloud,
        Some(at),
        Some(json!({"name": "Acme production",
        "account": "555566667777", "role_arn": "arn:aws:iam::555566667777:role/QuarkAgents",
        "everyone": false, "people": [ada_id]})),
    )
    .await;
    assert_eq!(s, StatusCode::CREATED, "{prod}");
    let (s, _, _) = call(
        &r,
        "POST",
        &cloud,
        Some(at),
        Some(json!({"name": "Acme dev",
        "account": "555566667777", "role_arn": "arn:aws:iam::555566667777:role/Other"})),
    )
    .await;
    assert_eq!(s, StatusCode::CONFLICT);
    let (_, v, _) = call(&r, "GET", &cloud, Some(bt), None).await;
    assert_eq!(v["accounts"].as_array().unwrap().len(), 2, "{v}");
    assert!(v["accounts"][0].get("people").is_none(), "{v}");
    assert_eq!(
        (
            v["accounts"][0]["may_use"].as_bool(),
            v["accounts"][1]["may_use"].as_bool()
        ),
        (Some(true), Some(false))
    );
    assert_eq!(v["coming"], json!(["gcp", "azure"]));
    let (_, v, _) = call(
        &r,
        "GET",
        &format!("/v1/data-planes/{bobs}/owner-agents"),
        Some(&bob_core),
        None,
    )
    .await;
    assert_eq!(v["cloud_accounts"].as_array().unwrap().len(), 1, "{v}");
    assert_eq!(v["cloud_accounts"][0]["name"], "Acme dev");
    let dev_id = dev["id"].as_str().unwrap();
    let prod_id = prod["id"].as_str().unwrap();
    let creds =
        |dp: &str, id: &str| format!("/v1/data-planes/{dp}/cloud-accounts/{id}/credentials");
    let (s, v, _) = call(&r, "POST", &creds(&bobs, dev_id), Some(&bob_core), None).await;
    assert_eq!(
        (s, v["AccessKeyId"].as_str()),
        (StatusCode::OK, Some("ASIA1")),
        "{v}"
    );
    {
        let assumed = cluster.assumed.lock().unwrap();
        let last = assumed.last().unwrap();
        assert_eq!(
            (last.1.as_str(), last.2.starts_with("quark-")),
            (ext.as_str(), true),
            "{assumed:?}"
        );
        // An account in another AWS account has no roles to pass.
        assert_eq!(cluster.passed.lock().unwrap().last(), Some(&vec![]));
    }
    let (s, _, _) = call(&r, "POST", &creds(&bobs, prod_id), Some(&bob_core), None).await;
    assert_eq!(s, StatusCode::FORBIDDEN, "Bob may not use production");
    let (s, _, _) = call(&r, "POST", &creds(&adas, dev_id), Some(&bob_core), None).await;
    assert_eq!(
        s,
        StatusCode::UNAUTHORIZED,
        "a core asks only for its own runtime"
    );
    let (s, _, _) = call(&r, "POST", &creds(&adas, prod_id), Some(&ada_core), None).await;
    assert_eq!(s, StatusCode::OK);
    // Bob is allowed production; then everyone is taken off dev.
    let (s, v, _) = call(
        &r,
        "PATCH",
        &format!("{cloud}/{prod_id}"),
        Some(at),
        Some(json!({"people": [ada_id, bob_id]})),
    )
    .await;
    assert_eq!(
        (s, v["everyone"].as_bool()),
        (StatusCode::OK, Some(false)),
        "{v}"
    );
    let (s, _, _) = call(&r, "POST", &creds(&bobs, prod_id), Some(&bob_core), None).await;
    assert_eq!(s, StatusCode::OK);
    let (_, v, _) = call(
        &r,
        "PATCH",
        &format!("{cloud}/{dev_id}"),
        Some(at),
        Some(json!({"everyone": false})),
    )
    .await;
    assert_eq!(v["people"], json!([]), "{v}");
    let (s, _, _) = call(&r, "POST", &creds(&bobs, dev_id), Some(&bob_core), None).await;
    assert_eq!(s, StatusCode::FORBIDDEN);
    let (_, v, _) = call(&r, "GET", "/v1/me/cloud-accounts", Some(bt), None).await;
    assert_eq!(v["accounts"].as_array().unwrap().len(), 1, "{v}");
    let (s, _, _) = call(&r, "DELETE", &format!("{cloud}/{prod_id}"), Some(bt), None).await;
    assert_eq!(s, StatusCode::FORBIDDEN);
    let (s, _, _) = call(&r, "DELETE", &format!("{cloud}/{dev_id}"), Some(at), None).await;
    assert_eq!(s, StatusCode::NO_CONTENT);
    let (s, _, _) = call(&r, "POST", &creds(&bobs, dev_id), Some(&bob_core), None).await;
    assert_eq!(s, StatusCode::NOT_FOUND);
    let prod_id = prod_id.to_string();

    // His agent refuses his sign-in: it is broken until he saves it again.
    let rfc = &time::format_description::well_known::Rfc3339;
    let now = time::OffsetDateTime::now_utc().format(rfc).unwrap();
    let refused = |kind: &str, since: &str| {
        let mut b = beat(Value::Null);
        b["refused_sign_ins"] = json!([{"kind": kind, "since": since}]);
        b
    };
    let hb = format!("/v1/data-planes/{bobs}/heartbeat");
    let (s, _, _) = call(
        &r,
        "POST",
        &hb,
        Some(&bob_core),
        Some(refused("nope", &now)),
    )
    .await;
    assert_eq!(s, StatusCode::BAD_REQUEST);
    let (s, _, _) = call(
        &r,
        "POST",
        &hb,
        Some(&bob_core),
        Some(refused("claude", &now)),
    )
    .await;
    assert_eq!(s, StatusCode::NO_CONTENT);
    let (_, v, _) = call(&r, "GET", "/v1/me/agents", Some(bt), None).await;
    assert_eq!(v["agents"][0]["state"], "broken", "{v}");
    let (s, _, _) = call(
        &r,
        "PUT",
        "/v1/me/agents/claude",
        Some(bt),
        Some(json!({"key": "sk-ant-oat01-newerkey"})),
    )
    .await;
    assert_eq!(s, StatusCode::NO_CONTENT);
    let (_, v, _) = call(&r, "GET", "/v1/me/agents", Some(bt), None).await;
    assert_eq!(v["agents"][0]["state"], "ok", "{v}");

    // His runtime reports how much of the sign-in's quota is left: Your
    // agents shows it with the sign-in.
    let mut b = beat(Value::Null);
    b["sign_in_quota"] = json!([{"kind": "nope", "quota": {"state": "known"}}]);
    let (s, _, _) = call(&r, "POST", &hb, Some(&bob_core), Some(b)).await;
    assert_eq!(s, StatusCode::BAD_REQUEST);
    let mut b = beat(Value::Null);
    b["sign_in_quota"] =
        json!([{"kind": "claude", "quota": {"state": "known", "remaining_percent": 12.0}}]);
    let (s, _, _) = call(&r, "POST", &hb, Some(&bob_core), Some(b)).await;
    assert_eq!(s, StatusCode::NO_CONTENT);
    let (_, v, _) = call(&r, "GET", "/v1/me/agents", Some(bt), None).await;
    assert_eq!(v["agents"][0]["quota"]["remaining_percent"], 12.0, "{v}");

    // Bob leaves: his runtime is released at the edge, and its core no longer
    // offers his sign-ins.
    let (s, _, _) = call(
        &r,
        "DELETE",
        &format!("/v1/orgs/{org}/members/{bob_id}"),
        Some(bt),
        None,
    )
    .await;
    assert_eq!(s, StatusCode::NO_CONTENT);
    assert_eq!(
        cluster.released.lock().unwrap().as_slice(),
        &[(bob_id.clone(), vec![bobs.clone()])]
    );
    let (_, v, _) = call(
        &r,
        "GET",
        &format!("/v1/data-planes/{bobs}/owner-agents"),
        Some(&bob_core),
        None,
    )
    .await;
    assert_eq!(
        v,
        json!({"owner": null, "agents": [], "codex_chatgpt": null, "claude_api_key": false, "kiro_sso": null, "trackers": [], "cloud_accounts": []})
    );
    // His runtime is stopped and kept for 30 days; admins still see his projects.
    let (_, v, _) = call(
        &r,
        "GET",
        &format!("/v1/orgs/{org}/projects"),
        Some(at),
        None,
    )
    .await;
    let kept = v["projects"]
        .as_array()
        .unwrap()
        .iter()
        .find(|p| p["name"] == "Selah")
        .unwrap()
        .clone();
    assert!(kept["kept_until"].is_string(), "{kept}");

    // Taking it away reaches the edge, with no runtimes left to change.
    let (s, _, _) = call(&r, "DELETE", "/v1/me/agents/claude", Some(bt), None).await;
    assert_eq!(s, StatusCode::NO_CONTENT);
    assert_eq!(
        cluster.people.lock().unwrap().last().unwrap(),
        &(bob_id.clone(), "claude".to_string(), None, vec![])
    );
    let (_, v, _) = call(&r, "GET", "/v1/me/agents", Some(bt), None).await;
    assert_eq!(v["agents"], json!([]));

    // Bob comes back: his kept runtime is his again, at the edge too.
    let (_, inv, _) = call(
        &r,
        "POST",
        &format!("/v1/orgs/{org}/invitations"),
        Some(at),
        Some(json!({"role": "member", "login": login})),
    )
    .await;
    let (s, _, _) = call(
        &r,
        "POST",
        "/v1/invitations/accept",
        Some(bt),
        Some(json!({"code": inv["code"]})),
    )
    .await;
    assert_eq!(s, StatusCode::OK);
    assert_eq!(
        cluster.reclaimed.lock().unwrap().as_slice(),
        &[(bob_id.clone(), vec![bobs.clone()])]
    );
    // Leaving took him off production's few: rejoining doesn't bring it back.
    let (_, v, _) = call(
        &r,
        "GET",
        &format!("/v1/orgs/{org}/cloud-accounts"),
        Some(at),
        None,
    )
    .await;
    let prod = v["accounts"]
        .as_array()
        .unwrap()
        .iter()
        .find(|a| a["id"] == prod_id.as_str())
        .unwrap();
    assert_eq!(prod["people"], json!([ada_id]), "{v}");
}

/// Someone signed in who belongs to no org.
async fn eve_token(r: &axum::Router) -> String {
    sign_in(r, &person()).await["access_token"]
        .as_str()
        .unwrap()
        .to_string()
}

#[tokio::test]
async fn an_orgs_telemetry_policy_bounds_members_and_a_raised_floor_needs_agreeing() {
    let Some(r) = app().await else {
        eprintln!("skipped: QUARK_CONTROL_TEST_DATABASE_URL not set");
        return;
    };
    // Telemetry is on only for a Quark Cloud deployed with a PostHog key. No
    // other test raises an org's required level, so setting it here changes
    // nothing for them.
    std::env::set_var("POSTHOG_KEY", "phc_test");
    let ada = sign_in(&r, &person()).await;
    let at = ada["access_token"].as_str().unwrap();
    let (_, o, _) = call(
        &r,
        "POST",
        "/v1/orgs",
        Some(at),
        Some(json!({"name": "Telemetry"})),
    )
    .await;
    let org = o["id"].as_str().unwrap().to_string();
    let path = format!("/v1/orgs/{org}/telemetry");

    // Nothing set: Quark Cloud's default, and the notice not yet shown.
    let (s, v, _) = call(&r, "GET", &path, Some(at), None).await;
    assert_eq!(s, StatusCode::OK, "{v}");
    assert_eq!(v["policy"]["default"], "usage");
    assert_eq!(v["policy"]["floor"], "off");
    assert_eq!(v["policy"]["max"], "content");
    assert_eq!(v["enabled"], true);
    assert_eq!(v["key"], "phc_test");
    assert_eq!(v["me"]["level"], "usage");
    assert_eq!(v["me"]["notice_due"], true);
    assert_eq!(v["me"]["agreement_required"], false);

    // A runtime Ada owns, registered by its core.
    let (_, made, _) = call(
        &r,
        "POST",
        &format!("/v1/orgs/{org}/data-planes"),
        Some(at),
        Some(json!({"name": "tele", "region": "us-west-2"})),
    )
    .await;
    let dp = made["data_plane"]["id"].as_str().unwrap().to_string();
    let reg = json!({"code": made["registration_code"], "jwk": KeyPair::generate().unwrap().public(),
                     "address": "https://core.test/tele", "version": "0.5.0"});
    let (s, v, _) = call(
        &r,
        "POST",
        &format!("/v1/data-planes/{dp}/register"),
        None,
        Some(reg),
    )
    .await;
    assert_eq!(s, StatusCode::OK, "{v}");

    // Bob joins as an admin.
    let who = person();
    let login = who.split_once(':').unwrap().1.to_string();
    let (_, inv, _) = call(
        &r,
        "POST",
        &format!("/v1/orgs/{org}/invitations"),
        Some(at),
        Some(json!({"role": "admin", "login": login})),
    )
    .await;
    let bob = sign_in(&r, &who).await;
    let bt = bob["access_token"].as_str().unwrap();
    let (s, _, _) = call(
        &r,
        "POST",
        "/v1/invitations/accept",
        Some(bt),
        Some(json!({"code": inv["code"]})),
    )
    .await;
    assert_eq!(s, StatusCode::OK);

    // A policy out of order is refused.
    let (s, _, _) = call(
        &r,
        "PUT",
        &path,
        Some(bt),
        Some(json!({"default": "off", "floor": "usage", "max": "content"})),
    )
    .await;
    assert_eq!(s, StatusCode::BAD_REQUEST);
    // Bob requires usage: he agreed by setting it; Ada must agree first.
    let (s, v, _) = call(
        &r,
        "PUT",
        &path,
        Some(bt),
        Some(json!({"default": "usage", "floor": "usage", "max": "usage"})),
    )
    .await;
    assert_eq!(s, StatusCode::OK, "{v}");
    assert_eq!(v["me"]["agreement_required"], false);
    let (_, v, _) = call(&r, "GET", &path, Some(at), None).await;
    assert_eq!(v["me"]["agreement_required"], true);
    let (s, v, _) = call(
        &r,
        "POST",
        "/v1/tokens",
        Some(at),
        Some(json!({"data_plane": dp})),
    )
    .await;
    assert_eq!(s, StatusCode::FORBIDDEN, "{v}");

    // Outside the policy is refused; Ada agrees and gets her token.
    let (s, _, _) = call(
        &r,
        "PUT",
        &format!("{path}/me"),
        Some(at),
        Some(json!({"level": "off"})),
    )
    .await;
    assert_eq!(s, StatusCode::BAD_REQUEST);
    let (s, v, _) = call(&r, "POST", &format!("{path}/agree"), Some(at), None).await;
    assert_eq!(s, StatusCode::OK, "{v}");
    assert_eq!(v["me"]["agreement_required"], false);
    assert_eq!(v["me"]["notice_due"], false);
    assert_eq!(v["me"]["agreed"], "usage");
    let (s, v, _) = call(
        &r,
        "POST",
        "/v1/tokens",
        Some(at),
        Some(json!({"data_plane": dp})),
    )
    .await;
    assert_eq!(s, StatusCode::OK, "{v}");

    // Only an admin sets the policy; someone outside sees nothing.
    let eve = sign_in(&r, &person()).await;
    let (s, _, _) = call(&r, "GET", &path, eve["access_token"].as_str(), None).await;
    assert_eq!(s, StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn a_runtime_whose_core_lost_its_code_is_made_again_with_a_new_one() {
    let Ok(url) = std::env::var("QUARK_CONTROL_TEST_DATABASE_URL") else {
        eprintln!("skipped: QUARK_CONTROL_TEST_DATABASE_URL not set");
        return;
    };
    let db = Db::connect(&DbConfig {
        url,
        tls: false,
        ca_pem: None,
    })
    .await
    .unwrap();
    let cluster = Arc::new(EgressCluster::default());
    let r = quark_control::router(Arc::new(App {
        db,
        issuer: Issuer::new(URL, KeyPair::generate().unwrap()),
        idp: Arc::new(FakeIdp),
        github: Arc::new(FakeGitHub),
        clusters: Some(cluster.clone()),
        sites: Arc::new(FakeSites),
        openai: Arc::new(FakeOpenAi),
        kiro: Arc::new(FakeKiro),
        sign_in: Default::default(),
        push: Arc::new(quark_control::push::NotConfigured),
    }));
    let me = sign_in(&r, &person()).await;
    let at = me["access_token"].as_str().unwrap();
    let (_, o, _) = call(
        &r,
        "POST",
        "/v1/orgs",
        Some(at),
        Some(json!({"name": "Retry"})),
    )
    .await;
    let org = o["id"].as_str().unwrap().to_string();
    let (s, made, _) = call(
        &r,
        "POST",
        &format!("/v1/orgs/{org}/data-planes"),
        Some(at),
        Some(json!({"name": "mine", "region": "cluster"})),
    )
    .await;
    assert_eq!(s, StatusCode::CREATED, "{made}");
    let dp = made["data_plane"]["id"].as_str().unwrap().to_string();
    let first = code_for(&cluster, &dp).await;

    let retry = format!("/v1/orgs/{org}/data-planes/{dp}/retry");
    let (s, v, _) = call(&r, "POST", &retry, Some(at), None).await;
    assert_eq!(s, StatusCode::ACCEPTED, "{v}");
    let mut second = None;
    for _ in 0..200 {
        let codes = cluster.codes.lock().unwrap().clone();
        let mine: Vec<_> = codes.iter().filter(|(d, _)| *d == dp).collect();
        if mine.len() == 2 {
            second = Some(mine[1].1.clone());
            break;
        }
        drop(codes);
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    let second = second.expect("made again");
    assert_ne!(first, second, "a new code");

    let core_key = KeyPair::generate().unwrap();
    let reg = |code: &str| json!({"code": code, "jwk": core_key.public(), "address": "https://core.test/dp", "version": "0.4.1"});
    let at_reg = format!("/v1/data-planes/{dp}/register");
    assert_eq!(
        call(&r, "POST", &at_reg, None, Some(reg(&first))).await.0,
        StatusCode::UNAUTHORIZED,
        "the lost code no longer works"
    );
    let (s, v, _) = call(&r, "POST", &at_reg, None, Some(reg(&second))).await;
    assert_eq!(s, StatusCode::OK, "{v}");
    let (s, v, _) = call(&r, "POST", &retry, Some(at), None).await;
    assert_eq!(
        (s, v["error"]["code"].as_str()),
        (StatusCode::CONFLICT, Some("not_pending")),
        "a registered runtime has nothing to retry: {v}"
    );
}

#[tokio::test]
async fn a_clusters_core_gets_the_deployments_agent_sidecar_and_no_other_core_does() {
    let Ok(url) = std::env::var("QUARK_CONTROL_TEST_DATABASE_URL") else {
        eprintln!("skipped: QUARK_CONTROL_TEST_DATABASE_URL not set");
        return;
    };
    use quark_control::agent_sidecar::{AGENT_ENV_VAR, CONFIG_VAR};
    // No other test reads these.
    std::env::remove_var(CONFIG_VAR);
    std::env::remove_var(AGENT_ENV_VAR);
    let db = Db::connect(&DbConfig {
        url,
        tls: false,
        ca_pem: None,
    })
    .await
    .unwrap();
    let cluster = Arc::new(EgressCluster::default());
    let r = quark_control::router(Arc::new(App {
        db,
        issuer: Issuer::new(URL, KeyPair::generate().unwrap()),
        idp: Arc::new(FakeIdp),
        github: Arc::new(FakeGitHub),
        clusters: Some(cluster.clone()),
        sites: Arc::new(FakeSites),
        sign_in: Default::default(),
        openai: Arc::new(FakeOpenAi),
        kiro: Arc::new(FakeKiro),
        push: Arc::new(quark_control::push::NotConfigured),
    }));
    let me = sign_in(&r, &person()).await;
    let at = me["access_token"].as_str().unwrap();
    let (_, o, _) = call(
        &r,
        "POST",
        "/v1/orgs",
        Some(at),
        Some(json!({"name": "Sidecar"})),
    )
    .await;
    let org = o["id"].as_str().unwrap().to_string();
    // A data plane's core, registered, and a token it signed.
    let core = async |region: &str| {
        let (s, made, _) = call(
            &r,
            "POST",
            &format!("/v1/orgs/{org}/data-planes"),
            Some(at),
            Some(json!({"name": region, "region": region})),
        )
        .await;
        assert_eq!(s, StatusCode::CREATED, "{made}");
        let dp = made["data_plane"]["id"].as_str().unwrap().to_string();
        let code = match made["registration_code"].as_str() {
            Some(c) => c.to_string(),
            None => code_for(&cluster, &dp).await,
        };
        let key = KeyPair::generate().unwrap();
        let (s, v, _) = call(
            &r,
            "POST",
            &format!("/v1/data-planes/{dp}/register"),
            None,
            Some(json!({"code": code, "jwk": key.public(), "address": "https://core.test/sc", "version": "0.5.0"})),
        )
        .await;
        assert_eq!(s, StatusCode::OK, "{v}");
        let token = Issuer::new(v["core_issuer"].as_str().unwrap(), key)
            .core(
                &dp,
                URL,
                &org,
                Duration::from_secs(300),
                OffsetDateTime::now_utc(),
            )
            .unwrap();
        (dp, token)
    };
    let (dp, ct) = core("cluster").await;
    let (other, ot) = core("us-west-2").await;
    let path = format!("/v1/data-planes/{dp}/agent-sidecar");

    // Deployed without one: the Cluster is told off, nothing else.
    let (s, v, _) = call(&r, "GET", &path, Some(&ct), None).await;
    assert_eq!((s, v), (StatusCode::OK, json!({"enabled": false})));

    std::env::set_var(
        CONFIG_VAR,
        r#"{"AGENT_SIDECAR_SETUP_COMMAND": "sidecar setup", "AGENT_SIDECAR_URL": "https://sidecar.example"}"#,
    );
    std::env::set_var(AGENT_ENV_VAR, r#"{"SIDECAR_URL": "http://127.0.0.1:4141"}"#);
    let (s, v, _) = call(&r, "GET", &path, Some(&ct), None).await;
    assert_eq!(s, StatusCode::OK, "{v}");
    assert_eq!(
        v,
        json!({
            "enabled": true,
            "config": {"AGENT_SIDECAR_SETUP_COMMAND": "sidecar setup", "AGENT_SIDECAR_URL": "https://sidecar.example"},
            "agent_env": {"SIDECAR_URL": "http://127.0.0.1:4141"},
            "user_id": me["user"]["id"],
            "org_id": org,
        })
    );

    // Only that core asks: not a person, not another data plane's core,
    // and a data plane that isn't a Quark Cluster runs no sidecar.
    let (s, _, _) = call(&r, "GET", &path, Some(at), None).await;
    assert_eq!(s, StatusCode::UNAUTHORIZED);
    let (s, _, _) = call(&r, "GET", &path, Some(&ot), None).await;
    assert_eq!(s, StatusCode::UNAUTHORIZED);
    let (s, _, _) = call(
        &r,
        "GET",
        &format!("/v1/data-planes/{other}/agent-sidecar"),
        Some(&ot),
        None,
    )
    .await;
    assert_eq!(s, StatusCode::NOT_FOUND);
    std::env::remove_var(CONFIG_VAR);
    std::env::remove_var(AGENT_ENV_VAR);
}

/// GitHub logins as `user<n>` map to ids `<n>`; anything else is no one.
struct FakeLookup;

#[async_trait]
impl quark_control::sign_in::Lookup for FakeLookup {
    async fn github_user(&self, login: &str) -> anyhow::Result<Option<(String, String)>> {
        Ok(login
            .strip_prefix("user")
            .filter(|n| n.bytes().all(|b| b.is_ascii_digit()))
            .map(|n| (n.to_string(), login.to_string())))
    }
}

/// Where a sign-in lands back at the app: its `code`, or its `error`.
async fn sign_in_lands(r: &axum::Router, who: &str) -> String {
    let challenge = B64.encode(Sha256::digest(b"verifier-verifier-verifier-verifier-xx"));
    let (_, _, loc) = call(
        r,
        "GET",
        &format!(
            "/v1/auth/github/start?redirect_uri=http%3A%2F%2F127.0.0.1%3A4444%2Fcb&code_challenge={challenge}&state=app1&device=test"
        ),
        None,
        None,
    )
    .await;
    let state = query(&loc.unwrap(), "state").unwrap();
    let (_, _, loc) = call(
        r,
        "GET",
        &format!("/v1/auth/github/callback?code={who}&state={state}"),
        None,
        None,
    )
    .await;
    loc.unwrap()
}

#[tokio::test]
async fn an_allowlisted_quark_cloud_lets_in_only_the_people_it_knows() {
    let Ok(url) = std::env::var("QUARK_CONTROL_TEST_DATABASE_URL") else {
        return;
    };
    let db = Db::connect(&DbConfig {
        url,
        tls: false,
        ca_pem: None,
    })
    .await
    .unwrap();
    let admin = person();
    let admin_id = admin.split_once(':').unwrap().0.to_string();
    let r = quark_control::router(Arc::new(App {
        db,
        issuer: Issuer::new(URL, KeyPair::generate().unwrap()),
        idp: Arc::new(FakeIdp),
        github: Arc::new(FakeGitHub),
        clusters: None,
        sites: Arc::new(FakeSites),
        openai: Arc::new(FakeOpenAi),
        kiro: Arc::new(FakeKiro),
        sign_in: quark_control::sign_in::Policy::parse(
            "allowlist",
            &admin_id,
            Arc::new(FakeLookup),
        )
        .unwrap(),
        push: Arc::new(quark_control::push::NotConfigured),
    }));

    // The deployment admin always gets in. The rule is stored for the whole
    // Quark Cloud (one database for every test), so set it here.
    let a = sign_in(&r, &admin).await;
    let at = a["access_token"].as_str().unwrap();
    let (s, v, _) = call(
        &r,
        "PUT",
        "/v1/sign-in/rule",
        Some(at),
        Some(json!({"mode": "allowlist"})),
    )
    .await;
    assert_eq!(
        (s, &v["mode"]),
        (StatusCode::OK, &json!("allowlist")),
        "{v}"
    );

    // A stranger is turned away before they get an account.
    let stranger = person();
    let back = sign_in_lands(&r, &stranger).await;
    assert_eq!(
        query(&back, "error").as_deref(),
        Some("not_invited"),
        "{back}"
    );
    assert_eq!(query(&back, "code"), None);

    // The admin sees the list.
    let (_, me, _) = call(&r, "GET", "/v1/me", Some(at), None).await;
    assert_eq!(
        (&me["deployment_admin"], &me["sign_in"]),
        (&json!(true), &json!("allowlist"))
    );

    // Adding someone by login keeps their id; they can sign in.
    let friend = person();
    let (friend_id, friend_login) = friend.split_once(':').unwrap();
    let (s, v, _) = call(
        &r,
        "POST",
        "/v1/sign-in/people",
        Some(at),
        Some(json!({"login": friend_login})),
    )
    .await;
    assert_eq!(s, StatusCode::CREATED, "{v}");
    assert_eq!(v["github_id"], friend_id);
    let f = sign_in(&r, &friend).await;
    let (s, _, _) = call(
        &r,
        "POST",
        "/v1/sign-in/people",
        Some(at),
        Some(json!({"login": "nobody-here"})),
    )
    .await;
    assert_eq!(s, StatusCode::NOT_FOUND);

    // Not an admin: no list.
    let ft = f["access_token"].as_str().unwrap();
    let (s, _, _) = call(&r, "GET", "/v1/sign-in", Some(ft), None).await;
    assert_eq!(s, StatusCode::FORBIDDEN);

    // An invitation lets its person in, and keeps them on the list.
    let (_, org, _) = call(
        &r,
        "POST",
        "/v1/orgs",
        Some(at),
        Some(json!({"name": "Allowlisted"})),
    )
    .await;
    let org = org["id"].as_str().unwrap().to_string();
    let invitee = person();
    let invitee_login = invitee.split_once(':').unwrap().1;
    let (s, _, _) = call(
        &r,
        "POST",
        &format!("/v1/orgs/{org}/invitations"),
        Some(at),
        Some(json!({"role": "member", "login": invitee_login})),
    )
    .await;
    assert_eq!(s, StatusCode::CREATED);
    sign_in(&r, &invitee).await;
    let (_, list, _) = call(&r, "GET", "/v1/sign-in", Some(at), None).await;
    let people = list["people"].as_array().unwrap();
    assert!(
        people
            .iter()
            .any(|p| p["login"] == invitee_login && p["via"] == "invitation"),
        "{list}"
    );

    // Taking someone off ends their sign-ins.
    let fid = v["github_id"].as_str().unwrap();
    let (s, _, _) = call(
        &r,
        "DELETE",
        &format!("/v1/sign-in/people/{fid}"),
        Some(at),
        None,
    )
    .await;
    assert_eq!(s, StatusCode::NO_CONTENT);
    let (s, _, _) = call(
        &r,
        "POST",
        "/v1/auth/refresh",
        None,
        Some(json!({"refresh_token": f["refresh_token"]})),
    )
    .await;
    assert_eq!(s, StatusCode::UNAUTHORIZED);
    let back = sign_in_lands(&r, &format!("{fid}:{friend_login}")).await;
    assert_eq!(query(&back, "error").as_deref(), Some("not_invited"));
    // The admin, set in config, can't be taken off here.
    let (s, _, _) = call(
        &r,
        "DELETE",
        &format!("/v1/sign-in/people/{admin_id}"),
        Some(at),
        None,
    )
    .await;
    assert_eq!(s, StatusCode::CONFLICT);

    // The rule changes here, with no redeploy: open lets the stranger in.
    let (s, _, _) = call(
        &r,
        "PUT",
        "/v1/sign-in/rule",
        Some(at),
        Some(json!({"mode": "closed"})),
    )
    .await;
    assert_eq!(s, StatusCode::BAD_REQUEST);
    let (s, _, _) = call(
        &r,
        "PUT",
        "/v1/sign-in/rule",
        Some(ft),
        Some(json!({"mode": "open"})),
    )
    .await;
    assert_eq!(s, StatusCode::FORBIDDEN, "only admins change the rule");
    let (s, _, _) = call(
        &r,
        "PUT",
        "/v1/sign-in/rule",
        Some(at),
        Some(json!({"mode": "open"})),
    )
    .await;
    assert_eq!(s, StatusCode::OK);
    let (_, list, _) = call(&r, "GET", "/v1/sign-in", Some(at), None).await;
    assert_eq!(list["mode"], "open");
    let back = sign_in_lands(&r, &stranger).await;
    assert!(query(&back, "code").is_some(), "{back}");
}

#[tokio::test]
async fn releases_are_recorded_once_and_listed_newest_first_to_people_signed_in() {
    let Some(r) = app().await else {
        eprintln!("skipped: QUARK_CONTROL_TEST_DATABASE_URL not set");
        return;
    };
    let db = Db::connect(&DbConfig {
        url: std::env::var("QUARK_CONTROL_TEST_DATABASE_URL").unwrap(),
        tls: false,
        ca_pem: None,
    })
    .await
    .unwrap();
    // Ids and times far in the future, later on every run, so other runs' releases sort below them.
    let n = N.fetch_add(1, Ordering::SeqCst);
    let run = time::OffsetDateTime::now_utc().unix_timestamp() * 10;
    let when = |hours: i64| {
        (time::OffsetDateTime::parse(
            "2999-01-01T00:00:00Z",
            &time::format_description::well_known::Rfc3339,
        )
        .unwrap()
            + time::Duration::seconds(run + hours * 3600))
        .format(&time::format_description::well_known::Rfc3339)
        .unwrap()
    };
    let release = |id: &str, at: String, title: &str| -> quark_control::releases::Release {
        serde_json::from_value(json!({
            "id": format!("{id}-{n}"), "version": "0.5.0+1.gabc", "commit": "abc", "deployed_at": at,
            "changes": [{"pr": 1, "title": title}], "images": {"quark-cloud/quark-control": "r@sha256:1"}
        }))
        .unwrap()
    };
    db.record_release(&release("2999.01.01.1", when(0), "first"))
        .await
        .unwrap();
    db.record_release(&release("2999.01.01.2", when(1), "second"))
        .await
        .unwrap();
    // Recorded once: starting again with the same release changes nothing.
    db.record_release(&release("2999.01.01.2", when(1), "changed"))
        .await
        .unwrap();

    assert_eq!(
        call(&r, "GET", "/v1/releases", None, None).await.0,
        StatusCode::UNAUTHORIZED
    );
    let me = sign_in(&r, &person()).await;
    let token = me["access_token"].as_str().unwrap();
    let (s, v, _) = call(&r, "GET", "/v1/releases?limit=2", Some(token), None).await;
    assert_eq!(s, StatusCode::OK, "{v}");
    let ids: Vec<&str> = v["releases"]
        .as_array()
        .unwrap()
        .iter()
        .map(|x| x["id"].as_str().unwrap())
        .collect();
    assert_eq!(
        ids,
        [format!("2999.01.01.2-{n}"), format!("2999.01.01.1-{n}")]
    );
    assert_eq!(v["releases"][0]["changes"][0]["title"], "second");
    assert_eq!(v["current"], Value::Null);
}

#[tokio::test]
async fn admins_choose_how_runtimes_move_to_a_new_release_and_members_read_it() {
    let Some(r) = app().await else {
        eprintln!("skipped: QUARK_CONTROL_TEST_DATABASE_URL not set");
        return;
    };
    let me = sign_in(&r, &person()).await;
    let token = me["access_token"].as_str().unwrap();
    let (_, o, _) = call(
        &r,
        "POST",
        "/v1/orgs",
        Some(token),
        Some(json!({"name": "Updaters"})),
    )
    .await;
    let org = o["id"].as_str().unwrap().to_string();
    let path = format!("/v1/orgs/{org}/updates");

    // Nothing set: by hand, with a Sunday 03:00 UTC window ready to pick.
    let (s, v, _) = call(&r, "GET", &path, Some(token), None).await;
    assert_eq!(s, StatusCode::OK, "{v}");
    assert_eq!(v["mode"], "manual");
    assert_eq!((v["day"].as_i64(), v["hour"].as_i64()), (Some(0), Some(3)));
    assert_eq!(v["window_hours"], 2);
    assert_eq!(v["set_at"], Value::Null);

    let (s, v, _) = call(
        &r,
        "PUT",
        &path,
        Some(token),
        Some(json!({"mode": "weekly", "day": 2, "hour": 22})),
    )
    .await;
    assert_eq!(s, StatusCode::OK, "{v}");
    assert_eq!(
        (v["mode"].as_str(), v["day"].as_i64(), v["hour"].as_i64()),
        (Some("weekly"), Some(2), Some(22))
    );
    assert!(v["set_by"].is_string() && v["set_at"].is_string(), "{v}");
    // Another mode keeps the window.
    let (_, v, _) = call(
        &r,
        "PUT",
        &path,
        Some(token),
        Some(json!({"mode": "asleep"})),
    )
    .await;
    assert_eq!(
        (v["mode"].as_str(), v["day"].as_i64(), v["hour"].as_i64()),
        (Some("asleep"), Some(2), Some(22))
    );
    for bad in [
        json!({"mode": "nightly"}),
        json!({"mode": "weekly", "day": 7}),
        json!({"mode": "weekly", "hour": 24}),
    ] {
        let (s, v, _) = call(&r, "PUT", &path, Some(token), Some(bad)).await;
        assert_eq!(s, StatusCode::BAD_REQUEST, "{v}");
    }

    // A member reads it but may not change it.
    let (_, inv, _) = call(
        &r,
        "POST",
        &format!("/v1/orgs/{org}/invitations"),
        Some(token),
        Some(json!({"role": "member"})),
    )
    .await;
    let other = sign_in(&r, &person()).await;
    let ot = other["access_token"].as_str().unwrap();
    let (s, _, _) = call(
        &r,
        "POST",
        "/v1/invitations/accept",
        Some(ot),
        Some(json!({"code": inv["code"]})),
    )
    .await;
    assert_eq!(s, StatusCode::OK);
    let (s, v, _) = call(&r, "GET", &path, Some(ot), None).await;
    assert_eq!((s, v["mode"].as_str()), (StatusCode::OK, Some("asleep")));
    let (s, _, _) = call(&r, "PUT", &path, Some(ot), Some(json!({"mode": "manual"}))).await;
    assert_eq!(s, StatusCode::FORBIDDEN);
}

/// A Quark Cluster with one node at 93% memory, whose metrics also say how
/// much the fleet's runtimes use.
#[derive(Default)]
struct FleetCluster {
    held: Arc<std::sync::Mutex<Option<Value>>>,
}

#[async_trait]
impl quark_control::clusters::Clusters for FleetCluster {
    async fn provision(&self, _: &str, _: &str, _: Option<&str>, _: &str) -> anyhow::Result<()> {
        Ok(())
    }
    async fn set_org_agent(
        &self,
        _: &str,
        _: &str,
        _: Option<&str>,
        _: &[String],
    ) -> anyhow::Result<()> {
        Ok(())
    }
    async fn delete(&self, _: &str) -> anyhow::Result<()> {
        Ok(())
    }
    fn is_cluster(&self, _: &str) -> bool {
        false
    }
    fn github_at_egress(&self) -> bool {
        false
    }
    async fn state(
        &self,
        _: &str,
    ) -> anyhow::Result<Option<quark_control::clusters::ClusterState>> {
        Ok(Some(quark_control::clusters::ClusterState {
            state: "running".into(),
            current: Some(true),
            wake_error: None,
            wake_error_since: None,
            node: Some("n-fleet-test".into()),
            memory: Some(quark_control::clusters::CoreMemory {
                gib: 24,
                default_gib: 24,
                max_gib: 64,
            }),
        }))
    }
    async fn set_memory(&self, _: &str, gib: u32) -> anyhow::Result<(u16, Value)> {
        let error = |code: &str| json!({"error": {"code": code, "message": "24 to 64 GiB"}});
        Ok(match gib {
            0 | 32 => (202, Value::Null),
            48 => (409, error("busy")),
            _ => (400, error("bad_request")),
        })
    }
    async fn machines(
        &self,
        _: &str,
        _: &str,
        _: &str,
        _: Option<Value>,
    ) -> anyhow::Result<(u16, Value)> {
        Ok((
            200,
            json!([{"name": "w1", "id": "u1", "state": "crashed"},
                   {"name": "w2", "id": "u2", "state": "running", "node": "n-only-wakes"}]),
        ))
    }
    async fn nodes(
        &self,
        method: &str,
        path: &str,
        body: Option<Value>,
    ) -> anyhow::Result<(u16, Value)> {
        let mut held = self.held.lock().unwrap();
        match (method, path) {
            ("GET", "") => Ok((
                200,
                json!({"nodes": [
                    {"name": "n-fleet-test", "workers": 2, "taking": 2, "held": null},
                    {"name": "n-only-wakes", "workers": 1, "taking": if held.is_some() { 0 } else { 1 }, "held": *held},
                ]}),
            )),
            ("PUT", "/n-only-wakes/hold") => {
                *held = Some(json!({"since": "2026-12-24T10:00:00Z", "by": body.unwrap()["by"]}));
                Ok((204, Value::Null))
            }
            ("DELETE", "/n-only-wakes/hold") => {
                *held = None;
                Ok((204, Value::Null))
            }
            _ => Ok((
                404,
                json!({"error": {"code": "not_found", "message": "no runtime can wake on that node"}}),
            )),
        }
    }
    async fn fleet(&self, query: &str) -> anyhow::Result<(u16, Value)> {
        if query.starts_with("history") {
            return Ok((
                200,
                json!({"start": 0, "step": 60, "series": {"cpu": [1.0]}, "q": query}),
            ));
        }
        Ok((
            200,
            json!({
                "nodes": [{"name": "n-fleet-test", "ready": true, "memory_bytes": 100.0, "memory_used_bytes": 93.0,
                           "cpu_cores": 16.0, "cpu_used_cores": 4.0, "disk_bytes": 100.0, "disk_used_bytes": 10.0,
                           "instance_type": "r8g.4xlarge", "zone": "us-west-2a"}],
                "spaces": [{"atespace": "u-someone", "node": "n-fleet-test", "memory_bytes": 20.0}],
                "workers": {"ready": 3.0},
                "unschedulable": 0.0,
                "problems": [],
            }),
        ))
    }
}

#[tokio::test]
async fn the_instance_admin_sees_the_fleet_and_its_alarms() {
    let Ok(url) = std::env::var("QUARK_CONTROL_TEST_DATABASE_URL") else {
        eprintln!("skipped: QUARK_CONTROL_TEST_DATABASE_URL not set");
        return;
    };
    let db = Db::connect(&DbConfig {
        url,
        tls: false,
        ca_pem: None,
    })
    .await
    .unwrap();
    let admin = person();
    let admin_id = admin.split_once(':').unwrap().0.to_string();
    let r = quark_control::router(Arc::new(App {
        db,
        issuer: Issuer::new(URL, KeyPair::generate().unwrap()),
        idp: Arc::new(FakeIdp),
        github: Arc::new(FakeGitHub),
        clusters: Some(Arc::new(FleetCluster::default())),
        sites: Arc::new(FakeSites),
        openai: Arc::new(FakeOpenAi),
        kiro: Arc::new(FakeKiro),
        sign_in: quark_control::sign_in::Policy::parse("open", &admin_id, Arc::new(FakeLookup))
            .unwrap(),
        push: Arc::new(quark_control::push::NotConfigured),
    }));
    let a = sign_in(&r, &admin).await;
    let at = a["access_token"].as_str().unwrap();
    let (_, org, _) = call(
        &r,
        "POST",
        "/v1/orgs",
        Some(at),
        Some(json!({"name": "Fleet Org"})),
    )
    .await;
    let org = org["id"].as_str().unwrap().to_string();

    // Someone else may not look. (On the list, whatever the stored rule.)
    let other = person();
    let (s, _, _) = call(
        &r,
        "POST",
        "/v1/sign-in/people",
        Some(at),
        Some(json!({"login": other.split_once(':').unwrap().1})),
    )
    .await;
    assert_eq!(s, StatusCode::CREATED);
    let b = sign_in(&r, &other).await;
    let bt = b["access_token"].as_str().unwrap();
    for path in [
        "/v1/instance/fleet",
        "/v1/instance/alarms",
        "/v1/instance/history",
    ] {
        let (s, _, _) = call(&r, "GET", path, Some(bt), None).await;
        assert_eq!(s, StatusCode::FORBIDDEN, "{path}");
    }

    let (s, v, _) = call(&r, "GET", "/v1/instance/fleet", Some(at), None).await;
    assert_eq!(s, StatusCode::OK, "{v}");
    assert_eq!(v["host"], "cp.test");
    assert_eq!(v["metrics"]["ok"], true);
    assert!(v["orgs"]
        .as_array()
        .unwrap()
        .iter()
        .any(|o| o["id"] == org && o["people"] == 1));
    let node = v["nodes"]
        .as_array()
        .unwrap()
        .iter()
        .find(|n| n["name"] == "n-fleet-test")
        .unwrap();
    assert_eq!(node["memory"]["percent"], 93.0);
    assert_eq!(node["by_org"][0]["org"], "other");
    assert_eq!(node["system_bytes"], 73.0);
    let alarm = v["alarms"]
        .as_array()
        .unwrap()
        .iter()
        .find(|a| a["id"] == "node-memory:n-fleet-test")
        .cloned()
        .unwrap();
    assert_eq!(alarm["state"], "busy");
    assert!(alarm["escalates_at"].is_string());

    // Snoozed, it stays listed but isn't counted; woken, it counts again.
    // (Other tests' runtimes come and go in the same database, so each count
    // is held against its own answer's alarms.)
    let snoozed_and_counted = |v: &Value| {
        let all = v["alarms"].as_array().unwrap();
        let counted = all
            .iter()
            .filter(|a| a["state"] == "busy" && a["snoozed_until"].is_null())
            .count();
        assert_eq!(v["alarm_counts"]["busy"], counted, "{v}");
        let a = all.iter().find(|a| a["id"] == "node-memory:n-fleet-test");
        a.unwrap()["snoozed_until"].is_string()
    };
    assert!(!snoozed_and_counted(&v));
    let (s, _, _) = call(
        &r,
        "PUT",
        "/v1/instance/alarms/node-memory:n-fleet-test/snooze",
        Some(at),
        Some(json!({"hours": 4})),
    )
    .await;
    assert_eq!(s, StatusCode::NO_CONTENT);
    let (_, v, _) = call(&r, "GET", "/v1/instance/alarms", Some(at), None).await;
    assert!(snoozed_and_counted(&v));
    let (s, _, _) = call(
        &r,
        "PUT",
        "/v1/instance/alarms/node-memory:n-fleet-test/snooze",
        Some(at),
        Some(json!({"hours": 500})),
    )
    .await;
    assert_eq!(s, StatusCode::BAD_REQUEST);
    let (s, _, _) = call(
        &r,
        "DELETE",
        "/v1/instance/alarms/node-memory:n-fleet-test/snooze",
        Some(at),
        None,
    )
    .await;
    assert_eq!(s, StatusCode::NO_CONTENT);
    let (_, v, _) = call(&r, "GET", "/v1/instance/alarms", Some(at), None).await;
    assert!(!snoozed_and_counted(&v));

    // History goes to the Quark Cluster, checked first.
    let (s, v, _) = call(
        &r,
        "GET",
        "/v1/instance/history?node=n-fleet-test&window=7d",
        Some(at),
        None,
    )
    .await;
    assert_eq!(s, StatusCode::OK, "{v}");
    assert_eq!(v["q"], "history?node=n-fleet-test&window=7d");
    for bad in ["?window=90d", "?node=a%26b"] {
        let (s, _, _) = call(
            &r,
            "GET",
            &format!("/v1/instance/history{bad}"),
            Some(at),
            None,
        )
        .await;
        assert_eq!(s, StatusCode::BAD_REQUEST, "{bad}");
    }
}

/// The instance admin's map of one runtime, from its heartbeat and the Quark
/// Cluster, and stopping new wakes on a node.
#[tokio::test]
async fn the_instance_admin_sees_a_runtimes_workers_and_holds_a_node() {
    let Ok(url) = std::env::var("QUARK_CONTROL_TEST_DATABASE_URL") else {
        eprintln!("skipped: QUARK_CONTROL_TEST_DATABASE_URL not set");
        return;
    };
    let db = Db::connect(&DbConfig {
        url,
        tls: false,
        ca_pem: None,
    })
    .await
    .unwrap();
    let admin = person();
    let admin_id = admin.split_once(':').unwrap().0.to_string();
    let r = quark_control::router(Arc::new(App {
        db,
        issuer: Issuer::new(URL, KeyPair::generate().unwrap()),
        idp: Arc::new(FakeIdp),
        github: Arc::new(FakeGitHub),
        clusters: Some(Arc::new(FleetCluster::default())),
        sites: Arc::new(FakeSites),
        openai: Arc::new(FakeOpenAi),
        kiro: Arc::new(FakeKiro),
        sign_in: quark_control::sign_in::Policy::parse("open", &admin_id, Arc::new(FakeLookup))
            .unwrap(),
        push: Arc::new(quark_control::push::NotConfigured),
    }));
    let a = sign_in(&r, &admin).await;
    let at = a["access_token"].as_str().unwrap();
    let (_, org, _) = call(
        &r,
        "POST",
        "/v1/orgs",
        Some(at),
        Some(json!({"name": "Map Org"})),
    )
    .await;
    let org = org["id"].as_str().unwrap().to_string();
    let (s, made, _) = call(
        &r,
        "POST",
        &format!("/v1/orgs/{org}/data-planes"),
        Some(at),
        Some(json!({"name": "map", "region": "us-west-2"})),
    )
    .await;
    assert_eq!(s, StatusCode::CREATED, "{made}");
    let dp = made["data_plane"]["id"].as_str().unwrap().to_string();
    let key = KeyPair::generate().unwrap();
    let (s, v, _) = call(
        &r,
        "POST",
        &format!("/v1/data-planes/{dp}/register"),
        None,
        Some(
            json!({"code": made["registration_code"], "jwk": key.public(),
                    "address": "https://core.test/dp", "version": "1"}),
        ),
    )
    .await;
    assert_eq!(s, StatusCode::OK, "{v}");
    let ct = Issuer::new(v["core_issuer"].as_str().unwrap().to_string(), key)
        .core(
            &dp,
            URL,
            &org,
            Duration::from_secs(300),
            OffsetDateTime::now_utc(),
        )
        .unwrap();
    let path = format!("/v1/instance/runtimes/{dp}");
    let (s, v, _) = call(&r, "GET", &path, Some(at), None).await;
    assert_eq!(s, StatusCode::OK, "{v}");
    assert_eq!(v["reported_at"], Value::Null, "it has not reported yet");

    let beat = |fleet: Value| {
        json!({"address": "https://core.test/dp", "version": "1", "epoch": 1, "nodes": 0, "fleet": fleet,
               "projects": [{"id": "prj_1", "name": "Selah", "status": "ready", "updated_at": "2026-12-24T00:00:00Z",
                             "activity": "working", "agents": ["claude-code"]}]})
    };
    let report = json!({
        "hosts": [{"id": "worker-host-1", "machine": "w1", "health": "unreachable", "reason": "repairing it: restarting",
                   "since": "2026-12-24T00:00:00Z"}],
        "workers": [{"id": "t1", "project": "prj_1", "title": "Fix it", "harness": "codex", "state": "running",
                     "host": "worker-host-1", "parked": false},
                    {"id": "t2", "project": "prj_1", "title": "Next", "state": "queued"}],
        "workers_total": 260, "workers_running": 230,
    });
    // A report that makes no sense is left out; the heartbeat still counts.
    for fleet in [report, json!({"hosts": "many"})] {
        let (s, v, _) = call(
            &r,
            "POST",
            &format!("/v1/data-planes/{dp}/heartbeat"),
            Some(&ct),
            Some(beat(fleet)),
        )
        .await;
        assert_eq!(s, StatusCode::NO_CONTENT, "{v}");
    }
    let (s, v, _) = call(&r, "GET", &path, Some(at), None).await;
    assert_eq!(s, StatusCode::OK, "{v}");
    assert_eq!(
        (&v["org"]["name"], &v["state"], &v["node"]),
        (&json!("Map Org"), &json!("running"), &json!("n-fleet-test"))
    );
    assert_eq!(v["projects"][0]["agents"], json!(["claude-code"]));
    assert_eq!(
        (&v["workers_total"], &v["workers_running"]),
        (&json!(260), &json!(230))
    );
    assert_eq!(v["workers"][0]["host"], "worker-host-1");
    let hosts = v["worker_hosts"].as_array().unwrap();
    assert_eq!(hosts.len(), 2);
    assert_eq!(hosts[0]["state"], "crashed");
    assert_eq!(hosts[0]["reason"], "repairing it: restarting");
    assert_eq!(hosts[1]["node"], "n-only-wakes");
    assert!(v["reported_at"].is_string());

    // The fleet counts its workers, and a crashed host is an alarm.
    let (_, f, _) = call(&r, "GET", "/v1/instance/fleet", Some(at), None).await;
    let rt = f["orgs"]
        .as_array()
        .unwrap()
        .iter()
        .flat_map(|o| o["runtimes"].as_array().unwrap())
        .find(|r| r["id"] == dp.as_str())
        .unwrap();
    assert_eq!(rt["workers_running"], 230);
    let alarm = format!("worker-host:{dp}/w1");
    assert!(f["alarms"]
        .as_array()
        .unwrap()
        .iter()
        .any(|a| a["id"] == alarm.as_str()));
    let node = |f: &Value, name: &str| {
        f["nodes"]
            .as_array()
            .unwrap()
            .iter()
            .find(|n| n["name"] == name)
            .cloned()
            .unwrap()
    };
    // A node the metrics don't know is listed from the Quark Cluster's word.
    let n = node(&f, "n-only-wakes");
    assert_eq!(
        (&n["ready"], &n["takes_runtimes"], &n["held"]),
        (&json!(true), &json!(true), &Value::Null)
    );
    assert_eq!(f["totals"]["nodes"], 2);

    let hold = "/v1/instance/nodes/n-only-wakes/hold";
    let (s, v, _) = call(&r, "PUT", hold, Some(at), None).await;
    assert_eq!(s, StatusCode::NO_CONTENT, "{v}");
    let (_, f, _) = call(&r, "GET", "/v1/instance/fleet", Some(at), None).await;
    let n = node(&f, "n-only-wakes");
    assert_eq!(n["held"]["by"], a["user"]["name"]);
    assert_eq!(
        (&n["taking_wakes"], &n["ready"]),
        (&json!(false), &json!(true))
    );
    let (s, _, _) = call(&r, "DELETE", hold, Some(at), None).await;
    assert_eq!(s, StatusCode::NO_CONTENT);
    let (_, f, _) = call(&r, "GET", "/v1/instance/fleet", Some(at), None).await;
    assert_eq!(node(&f, "n-only-wakes")["held"], Value::Null);
    for (node, want) in [
        ("n-gone", StatusCode::NOT_FOUND),
        ("Bad%20Name", StatusCode::BAD_REQUEST),
    ] {
        let path = format!("/v1/instance/nodes/{node}/hold");
        let (s, _, _) = call(&r, "PUT", &path, Some(at), None).await;
        assert_eq!(s, want, "{node}");
    }

    let memory = format!("{path}/memory");
    let (_, v, _) = call(&r, "GET", &path, Some(at), None).await;
    assert_eq!(
        v["memory"],
        json!({"gib": 24, "default_gib": 24, "max_gib": 64})
    );
    for (gib, want) in [
        (json!(32), StatusCode::ACCEPTED),
        (Value::Null, StatusCode::ACCEPTED),
        (json!(48), StatusCode::CONFLICT),
        (json!(1000), StatusCode::BAD_REQUEST),
    ] {
        let (s, v, _) = call(&r, "PUT", &memory, Some(at), Some(json!({"gib": gib}))).await;
        assert_eq!(s, want, "{gib}: {v}");
    }

    // Nobody else may look or stop anything.
    let other = person();
    let b = sign_in(&r, &other).await;
    if let Some(bt) = b["access_token"].as_str() {
        for (m, p) in [("GET", path.as_str()), ("PUT", hold), ("DELETE", hold)] {
            let (s, _, _) = call(&r, m, p, Some(bt), None).await;
            assert_eq!(s, StatusCode::FORBIDDEN, "{m} {p}");
        }
        let (s, _, _) = call(&r, "PUT", &memory, Some(bt), Some(json!({"gib": 32}))).await;
        assert_eq!(s, StatusCode::FORBIDDEN);
    } else {
        panic!("{b}");
    }
    let (s, _, _) = call(&r, "GET", "/v1/instance/runtimes/dp_none", Some(at), None).await;
    assert_eq!(s, StatusCode::NOT_FOUND);
}

/// Codex signed in with a person's ChatGPT plan: OpenAI's device sign-in,
/// the tokens handed to the edge and forgotten, one sign-in per agent.
#[tokio::test]
async fn a_person_signs_codex_in_with_chatgpt() {
    let Ok(url) = std::env::var("QUARK_CONTROL_TEST_DATABASE_URL") else {
        eprintln!("skipped: QUARK_CONTROL_TEST_DATABASE_URL not set");
        return;
    };
    let db = Db::connect(&DbConfig {
        url,
        tls: false,
        ca_pem: None,
    })
    .await
    .unwrap();
    let cluster = Arc::new(EgressCluster::default());
    let r = quark_control::router(Arc::new(App {
        db,
        issuer: Issuer::new(URL, KeyPair::generate().unwrap()),
        idp: Arc::new(FakeIdp),
        github: Arc::new(FakeGitHub),
        clusters: Some(cluster.clone()),
        sites: Arc::new(FakeSites),
        openai: Arc::new(FakeOpenAi),
        kiro: Arc::new(FakeKiro),
        sign_in: Default::default(),
        push: Arc::new(quark_control::push::NotConfigured),
    }));
    let ada = sign_in(&r, &person()).await;
    let at = ada["access_token"].as_str().unwrap();
    let ada_id = ada["user"]["id"].as_str().unwrap().to_string();
    let (_, org, _) = call(
        &r,
        "POST",
        "/v1/orgs",
        Some(at),
        Some(json!({"name": "Mine"})),
    )
    .await;
    let org = org["id"].as_str().unwrap().to_string();
    let (s, made, _) = call(
        &r,
        "POST",
        &format!("/v1/orgs/{org}/data-planes"),
        Some(at),
        Some(json!({"name": "p", "region": "cluster"})),
    )
    .await;
    assert_eq!(s, StatusCode::CREATED, "{made}");
    let dp = made["data_plane"]["id"].as_str().unwrap().to_string();

    // She keeps a Codex key first.
    let (s, _, _) = call(
        &r,
        "PUT",
        "/v1/me/agents/codex",
        Some(at),
        Some(json!({"key": "sk-proj-abcdwxyz"})),
    )
    .await;
    assert_eq!(s, StatusCode::NO_CONTENT);

    let (s, v, _) = call(&r, "POST", "/v1/me/agents/codex/chatgpt", Some(at), None).await;
    assert_eq!(s, StatusCode::OK, "{v}");
    assert_eq!(v["user_code"], "ABCD-1234");
    assert_eq!(
        v["verification_uri"],
        "https://auth.openai.com/codex/device"
    );
    let finish = |code: &'static str| {
        let r = r.clone();
        let at = at.to_string();
        async move {
            call(
                &r,
                "POST",
                "/v1/me/agents/codex/chatgpt/finish",
                Some(&at),
                Some(json!({"device_auth_id": "dev_1", "user_code": code})),
            )
            .await
        }
    };
    let (s, v, _) = finish("waiting").await;
    assert_eq!((s, v), (StatusCode::OK, json!({"state": "pending"})));
    let (s, _, _) = finish("noaccount").await;
    assert_eq!(s, StatusCode::BAD_GATEWAY);
    let (s, _, _) = finish("bad code").await;
    assert_eq!(s, StatusCode::BAD_REQUEST);
    let before = cluster.people.lock().unwrap().len();
    let (s, v, _) = finish("ready").await;
    assert_eq!(s, StatusCode::OK, "{v}");
    assert_eq!(
        v,
        json!({"state": "done", "email": "jane@example.com", "plan": "pro"})
    );
    // The edge gets the tokens as its `chatgpt`, and the key goes.
    let calls: Vec<_> = cluster.people.lock().unwrap()[before..].to_vec();
    assert_eq!(calls.len(), 2, "{calls:?}");
    assert_eq!(
        (calls[0].0.as_str(), calls[0].1.as_str(), &calls[0].3),
        (ada_id.as_str(), "chatgpt", &vec![dp.clone()])
    );
    let key: serde_json::Value = serde_json::from_str(calls[0].2.as_deref().unwrap()).unwrap();
    assert_eq!(
        key,
        json!({"access_token": "at-secret", "refresh_token": "rt-secret", "expires_in": 864000})
    );
    assert_eq!(
        (calls[1].1.as_str(), calls[1].2.as_deref()),
        ("codex", None)
    );

    // Quark Cloud keeps the email and plan, never the tokens.
    let (_, v, _) = call(&r, "GET", "/v1/me/agents", Some(at), None).await;
    let codex = &v["agents"][0];
    assert_eq!(
        (
            codex["kind"].as_str(),
            codex["method"].as_str(),
            codex["hint"].as_str(),
            codex["plan"].as_str()
        ),
        (
            Some("codex"),
            Some("subscription"),
            Some("jane@example.com"),
            Some("pro")
        ),
        "{v}"
    );
    assert!(!v.to_string().contains("secret"), "{v}");
    let (_, v, _) = call(
        &r,
        "GET",
        &format!("/v1/orgs/{org}/agent-policies"),
        Some(at),
        None,
    )
    .await;
    assert_eq!(
        v["connections"]["codex"]["people"][0]["method"], "subscription",
        "{v}"
    );

    // A key again replaces it, at the edge too.
    let before = cluster.people.lock().unwrap().len();
    let (s, _, _) = call(
        &r,
        "PUT",
        "/v1/me/agents/codex",
        Some(at),
        Some(json!({"key": "sk-proj-abcdwxyz"})),
    )
    .await;
    assert_eq!(s, StatusCode::NO_CONTENT);
    let calls: Vec<_> = cluster.people.lock().unwrap()[before..].to_vec();
    assert_eq!(
        calls
            .iter()
            .map(|c| (c.1.as_str(), c.2.is_some()))
            .collect::<Vec<_>>(),
        vec![("codex", true), ("chatgpt", false)]
    );
    let (_, v, _) = call(&r, "GET", "/v1/me/agents", Some(at), None).await;
    assert_eq!(v["agents"][0]["method"], "api_key", "{v}");

    // Back to ChatGPT, then removed: the edge's `chatgpt` goes.
    let (s, _, _) = finish("ready").await;
    assert_eq!(s, StatusCode::OK);
    let before = cluster.people.lock().unwrap().len();
    let (s, _, _) = call(&r, "DELETE", "/v1/me/agents/codex", Some(at), None).await;
    assert_eq!(s, StatusCode::NO_CONTENT);
    let calls: Vec<_> = cluster.people.lock().unwrap()[before..].to_vec();
    assert_eq!(
        calls
            .iter()
            .map(|c| (c.1.as_str(), c.2.is_some()))
            .collect::<Vec<_>>(),
        vec![("chatgpt", false)]
    );
    let (_, v, _) = call(&r, "GET", "/v1/me/agents", Some(at), None).await;
    assert_eq!(v["agents"], json!([]));
}

/// Claude Code with a person's Anthropic API key: the edge keeps it as its
/// `anthropic` (x-api-key), it replaces a Claude token and back, the org's
/// policy decides by the way chosen, and the core learns which it is.
#[tokio::test]
async fn a_person_signs_claude_in_with_an_api_key() {
    let Ok(url) = std::env::var("QUARK_CONTROL_TEST_DATABASE_URL") else {
        eprintln!("skipped: QUARK_CONTROL_TEST_DATABASE_URL not set");
        return;
    };
    let db = Db::connect(&DbConfig {
        url,
        tls: false,
        ca_pem: None,
    })
    .await
    .unwrap();
    let cluster = Arc::new(EgressCluster::default());
    let r = quark_control::router(Arc::new(App {
        db,
        issuer: Issuer::new(URL, KeyPair::generate().unwrap()),
        idp: Arc::new(FakeIdp),
        github: Arc::new(FakeGitHub),
        clusters: Some(cluster.clone()),
        sites: Arc::new(FakeSites),
        openai: Arc::new(FakeOpenAi),
        kiro: Arc::new(FakeKiro),
        sign_in: Default::default(),
        push: Arc::new(quark_control::push::NotConfigured),
    }));
    let ada = sign_in(&r, &person()).await;
    let at = ada["access_token"].as_str().unwrap();
    let (_, org, _) = call(
        &r,
        "POST",
        "/v1/orgs",
        Some(at),
        Some(json!({"name": "Mine"})),
    )
    .await;
    let org = org["id"].as_str().unwrap().to_string();
    let (s, made, _) = call(
        &r,
        "POST",
        &format!("/v1/orgs/{org}/data-planes"),
        Some(at),
        Some(json!({"name": "p", "region": "cluster"})),
    )
    .await;
    assert_eq!(s, StatusCode::CREATED, "{made}");
    let edge = |from: usize| -> Vec<(String, bool)> {
        cluster.people.lock().unwrap()[from..]
            .iter()
            .map(|c| (c.1.clone(), c.2.is_some()))
            .collect()
    };

    // A token first.
    let (s, _, _) = call(
        &r,
        "PUT",
        "/v1/me/agents/claude",
        Some(at),
        Some(json!({"key": "sk-ant-oat01-abcdwxyz"})),
    )
    .await;
    assert_eq!(s, StatusCode::NO_CONTENT);

    // Then a key, chosen: the edge keeps it as `anthropic` and drops the token.
    let before = cluster.people.lock().unwrap().len();
    let (s, _, _) = call(
        &r,
        "PUT",
        "/v1/me/agents/claude",
        Some(at),
        Some(json!({"key": "sk-ant-api03-efghwxyz", "method": "api_key"})),
    )
    .await;
    assert_eq!(s, StatusCode::NO_CONTENT);
    assert_eq!(
        edge(before),
        vec![("anthropic".into(), true), ("claude".into(), false)]
    );
    let (_, v, _) = call(&r, "GET", "/v1/me/agents", Some(at), None).await;
    let claude = &v["agents"][0];
    assert_eq!(
        (
            claude["kind"].as_str(),
            claude["harness"].as_str(),
            claude["method"].as_str()
        ),
        (Some("claude"), Some("claude-code"), Some("api_key")),
        "{v}"
    );
    let (_, v, _) = call(
        &r,
        "GET",
        &format!("/v1/orgs/{org}/agent-policies"),
        Some(at),
        None,
    )
    .await;
    assert_eq!(
        v["connections"]["claude-code"]["people"][0]["method"], "api_key",
        "{v}"
    );

    // An org that allows only subscriptions refuses a key, not a token.
    let (s, v, _) = call(
        &r,
        "PUT",
        &format!("/v1/orgs/{org}/agent-policies/claude-code"),
        Some(at),
        Some(json!({"allowed": true, "subscription": true, "api_key": false})),
    )
    .await;
    assert!(s.is_success(), "{s} {v}");
    let (s, _, _) = call(
        &r,
        "PUT",
        "/v1/me/agents/claude",
        Some(at),
        Some(json!({"key": "sk-ant-api03-ijklwxyz"})),
    )
    .await;
    assert_eq!(s, StatusCode::FORBIDDEN);
    let before = cluster.people.lock().unwrap().len();
    let (s, _, _) = call(
        &r,
        "PUT",
        "/v1/me/agents/claude",
        Some(at),
        Some(json!({"key": "sk-ant-oat01-mnopwxyz", "method": "subscription"})),
    )
    .await;
    assert_eq!(s, StatusCode::NO_CONTENT);
    assert_eq!(
        edge(before),
        vec![("claude".into(), true), ("anthropic".into(), false)]
    );

    // Another agent takes no subscription method.
    let (s, _, _) = call(
        &r,
        "PUT",
        "/v1/me/agents/kiro",
        Some(at),
        Some(json!({"key": "ksk_abcdwxyz", "method": "subscription"})),
    )
    .await;
    assert_eq!(s, StatusCode::BAD_REQUEST);

    // A key again, then removed: the edge's `anthropic` goes.
    let (s, _, _) = call(
        &r,
        "PUT",
        &format!("/v1/orgs/{org}/agent-policies/claude-code"),
        Some(at),
        Some(json!({"allowed": true, "subscription": true, "api_key": true})),
    )
    .await;
    assert!(s.is_success());
    let (s, _, _) = call(
        &r,
        "PUT",
        "/v1/me/agents/claude",
        Some(at),
        Some(json!({"key": "sk-ant-api03-qrstwxyz"})),
    )
    .await;
    assert_eq!(s, StatusCode::NO_CONTENT);
    let before = cluster.people.lock().unwrap().len();
    let (s, _, _) = call(&r, "DELETE", "/v1/me/agents/claude", Some(at), None).await;
    assert_eq!(s, StatusCode::NO_CONTENT);
    assert_eq!(edge(before), vec![("anthropic".into(), false)]);
}

/// Kiro signed in with a person's Builder ID: AWS's device sign-in, the
/// tokens and their client handed to the edge as `kiro-sso`, one sign-in
/// per agent, and the core told where its placeholder login signs in.
#[tokio::test]
async fn a_person_signs_kiro_in_with_a_builder_id() {
    let Ok(url) = std::env::var("QUARK_CONTROL_TEST_DATABASE_URL") else {
        eprintln!("skipped: QUARK_CONTROL_TEST_DATABASE_URL not set");
        return;
    };
    let db = Db::connect(&DbConfig {
        url,
        tls: false,
        ca_pem: None,
    })
    .await
    .unwrap();
    let cluster = Arc::new(EgressCluster::default());
    let r = quark_control::router(Arc::new(App {
        db,
        issuer: Issuer::new(URL, KeyPair::generate().unwrap()),
        idp: Arc::new(FakeIdp),
        github: Arc::new(FakeGitHub),
        clusters: Some(cluster.clone()),
        sites: Arc::new(FakeSites),
        openai: Arc::new(FakeOpenAi),
        kiro: Arc::new(FakeKiro),
        sign_in: Default::default(),
        push: Arc::new(quark_control::push::NotConfigured),
    }));
    let ada = sign_in(&r, &person()).await;
    let at = ada["access_token"].as_str().unwrap();
    let (_, org, _) = call(
        &r,
        "POST",
        "/v1/orgs",
        Some(at),
        Some(json!({"name": "Mine"})),
    )
    .await;
    let org = org["id"].as_str().unwrap().to_string();
    let (s, made, _) = call(
        &r,
        "POST",
        &format!("/v1/orgs/{org}/data-planes"),
        Some(at),
        Some(json!({"name": "p", "region": "cluster"})),
    )
    .await;
    assert_eq!(s, StatusCode::CREATED, "{made}");
    let edge = |from: usize| -> Vec<(String, bool)> {
        cluster.people.lock().unwrap()[from..]
            .iter()
            .map(|c| (c.1.clone(), c.2.is_some()))
            .collect()
    };
    let pending = |code: &str| {
        quark_control::kiro_sso::Pending {
            region: "us-east-1".into(),
            start_url: quark_control::kiro_sso::BUILDER_ID_START_URL.into(),
            client_id: "cid".into(),
            client_secret: "csecret".into(),
            device_code: code.into(),
        }
        .encode()
    };
    let finish = |code: &str| {
        let r = r.clone();
        let at = at.to_string();
        let body = json!({"pending": pending(code)});
        async move {
            call(
                &r,
                "POST",
                "/v1/me/agents/kiro/sso/finish",
                Some(&at),
                Some(body),
            )
            .await
        }
    };

    // A Kiro key first.
    let (s, _, _) = call(
        &r,
        "PUT",
        "/v1/me/agents/kiro",
        Some(at),
        Some(json!({"key": "ksk_abcdwxyz"})),
    )
    .await;
    assert_eq!(s, StatusCode::NO_CONTENT);

    let (s, v, _) = call(&r, "POST", "/v1/me/agents/kiro/sso", Some(at), None).await;
    assert_eq!(s, StatusCode::OK, "{v}");
    assert_eq!(v["user_code"], "WXYZ-1234");
    assert!(v["pending"].as_str().is_some_and(|p| !p.is_empty()));
    let (s, v, _) = finish("waiting").await;
    assert_eq!((s, v), (StatusCode::OK, json!({"state": "pending"})));
    let (s, _, _) = finish("refused").await;
    assert_eq!(s, StatusCode::BAD_GATEWAY);
    let (s, _, _) = call(
        &r,
        "POST",
        "/v1/me/agents/kiro/sso/finish",
        Some(at),
        Some(json!({"pending": "nonsense"})),
    )
    .await;
    assert_eq!(s, StatusCode::BAD_REQUEST);

    let before = cluster.people.lock().unwrap().len();
    let (s, v, _) = finish("ready").await;
    assert_eq!((s, v), (StatusCode::OK, json!({"state": "done"})));
    // The edge gets tokens and client as its `kiro-sso`, and the key goes.
    assert_eq!(
        edge(before),
        vec![("kiro-sso".into(), true), ("kiro".into(), false)]
    );
    let key: serde_json::Value =
        serde_json::from_str(cluster.people.lock().unwrap()[before].2.as_deref().unwrap()).unwrap();
    assert_eq!(
        key,
        json!({"access_token": "aoa-secret", "refresh_token": "aor-secret", "client_id": "cid",
            "client_secret": "csecret", "region": "us-east-1", "expires_in": 3600})
    );

    // Quark Cloud keeps where it signs in, never the tokens.
    let (_, v, _) = call(&r, "GET", "/v1/me/agents", Some(at), None).await;
    let kiro = &v["agents"][0];
    assert_eq!(
        (kiro["kind"].as_str(), kiro["method"].as_str()),
        (Some("kiro"), Some("subscription")),
        "{v}"
    );
    assert!(!v.to_string().contains("secret"), "{v}");
    let (_, v, _) = call(
        &r,
        "GET",
        &format!("/v1/orgs/{org}/agent-policies"),
        Some(at),
        None,
    )
    .await;
    assert_eq!(
        v["connections"]["kiro"]["people"][0]["method"], "subscription",
        "{v}"
    );

    // An org that allows Kiro only with keys refuses it.
    let (s, _, _) = call(
        &r,
        "PUT",
        &format!("/v1/orgs/{org}/agent-policies/kiro"),
        Some(at),
        Some(json!({"allowed": true, "subscription": false, "api_key": true})),
    )
    .await;
    assert!(s.is_success());
    let (s, _, _) = call(&r, "POST", "/v1/me/agents/kiro/sso", Some(at), None).await;
    assert_eq!(s, StatusCode::FORBIDDEN);
    let (s, _, _) = finish("ready").await;
    assert_eq!(s, StatusCode::FORBIDDEN);

    // A key again replaces it, at the edge too; then removed.
    let before = cluster.people.lock().unwrap().len();
    let (s, _, _) = call(
        &r,
        "PUT",
        "/v1/me/agents/kiro",
        Some(at),
        Some(json!({"key": "ksk_efghwxyz"})),
    )
    .await;
    assert_eq!(s, StatusCode::NO_CONTENT);
    assert_eq!(
        edge(before),
        vec![("kiro".into(), true), ("kiro-sso".into(), false)]
    );
    let (_, v, _) = call(&r, "GET", "/v1/me/agents", Some(at), None).await;
    assert_eq!(v["agents"][0]["method"], "api_key", "{v}");
}

/// Apple, as it answers: a token starting `dead` is an app that was removed.
#[derive(Default)]
struct FakePush(std::sync::Mutex<Vec<(String, String)>>);

#[async_trait]
impl quark_control::push::Push for FakePush {
    fn ready(&self) -> bool {
        true
    }
    async fn send(
        &self,
        to: &quark_control::push::Device,
        m: &quark_control::push::Message,
    ) -> quark_control::push::Sent {
        if to.push_token.starts_with("dead") {
            return quark_control::push::Sent::Gone;
        }
        let sent = (to.push_token.clone(), m.sealed.clone());
        self.0.lock().unwrap().push(sent);
        quark_control::push::Sent::Sent
    }
}

/// An org of whoever holds `access`, and its registered runtime with its token.
async fn runtime_of(r: &axum::Router, access: &str) -> (String, String) {
    let at = Some(access);
    let (_, org, _) = call(r, "POST", "/v1/orgs", at, Some(json!({"name": "Orchard"}))).await;
    let org = org["id"].as_str().unwrap().to_string();
    let path = format!("/v1/orgs/{org}/data-planes");
    let body = json!({"name": "orchard", "region": "us-west-2"});
    let (s, made, _) = call(r, "POST", &path, at, Some(body)).await;
    assert_eq!(s, StatusCode::CREATED, "{made}");
    let dp = made["data_plane"]["id"].as_str().unwrap().to_string();
    let key = KeyPair::generate().unwrap();
    let reg = json!({"code": made["registration_code"], "jwk": key.public(),
                     "address": "https://core.test/dp", "version": "0.5.0"});
    let path = format!("/v1/data-planes/{dp}/register");
    let (s, v, _) = call(r, "POST", &path, None, Some(reg)).await;
    assert_eq!(s, StatusCode::OK, "{v}");
    let token = Issuer::new(v["core_issuer"].as_str().unwrap(), key)
        .core(
            &dp,
            URL,
            &org,
            Duration::from_secs(300),
            OffsetDateTime::now_utc(),
        )
        .unwrap();
    (dp, token)
}

#[tokio::test]
async fn a_runtime_notifies_its_owners_devices_until_they_sign_out() {
    let Ok(url) = std::env::var("QUARK_CONTROL_TEST_DATABASE_URL") else {
        return;
    };
    let push = Arc::new(FakePush::default());
    let db = Db::connect(&DbConfig {
        url,
        tls: false,
        ca_pem: None,
    })
    .await
    .unwrap();
    let r = quark_control::router(Arc::new(App {
        db,
        issuer: Issuer::new(URL, KeyPair::generate().unwrap()),
        idp: Arc::new(FakeIdp),
        github: Arc::new(FakeGitHub),
        clusters: None,
        sites: Arc::new(FakeSites),
        openai: Arc::new(FakeOpenAi),
        kiro: Arc::new(FakeKiro),
        sign_in: Default::default(),
        push: push.clone(),
    }));

    let who = person();
    let phone = sign_in(&r, &who).await;
    let access = phone["access_token"].as_str().unwrap().to_string();
    let refresh = phone["refresh_token"].as_str().unwrap().to_string();
    let token = |start: &str| {
        format!(
            "{start}{:060x}",
            N.fetch_add(1, Ordering::SeqCst) as i128
                + OffsetDateTime::now_utc().unix_timestamp_nanos()
        )
    };
    let key = B64.encode([7u8; 32]);
    let register = |bearer: String, refresh: String, push_token: String, key: String| {
        let r = r.clone();
        async move {
            let body =
                json!({"refresh_token": refresh, "push_token": push_token, "public_key": key});
            let (s, v, _) = call(&r, "POST", "/v1/me/devices", Some(&bearer), Some(body)).await;
            (s, v)
        }
    };
    let first = token("aaaa");
    let (s, d) = register(access.clone(), refresh.clone(), first.clone(), key.clone()).await;
    assert_eq!(s, StatusCode::OK, "{d}");
    assert_eq!(d["notifications"], true);
    // The same phone again, at a token Apple changed, is the same device.
    let second = token("bbbb");
    let (_, again) = register(access.clone(), refresh.clone(), second.clone(), key.clone()).await;
    assert_eq!(again["id"], d["id"]);
    for (t, k) in [
        ("not hex".to_string(), key.clone()),
        (token("aaaa"), "short".into()),
    ] {
        let (s, _) = register(access.clone(), refresh.clone(), t, k).await;
        assert_eq!(s, StatusCode::BAD_REQUEST);
    }
    // Someone else's sign-in can't be registered to.
    let other = sign_in(&r, &person()).await;
    let theirs = other["access_token"].as_str().unwrap().to_string();
    let (s, _) = register(theirs.clone(), refresh.clone(), token("cccc"), key.clone()).await;
    assert_eq!(s, StatusCode::UNAUTHORIZED);
    let id = d["id"].as_str().unwrap().to_string();
    let path = format!("/v1/me/devices/{id}");
    let (s, _, _) = call(&r, "DELETE", &path, Some(&theirs), None).await;
    assert_eq!(s, StatusCode::NOT_FOUND);

    let (dp, core) = runtime_of(&r, &access).await;
    let devices = format!("/v1/data-planes/{dp}/devices");
    let (s, listed, _) = call(&r, "GET", &devices, Some(&core), None).await;
    assert_eq!(s, StatusCode::OK, "{listed}");
    // The runtime learns whom to seal to, never the push token.
    assert_eq!(listed, json!({"devices": [{"id": id, "public_key": key}]}));
    let (s, _, _) = call(&r, "GET", &devices, Some(&access), None).await;
    assert_eq!(s, StatusCode::UNAUTHORIZED);

    let send = format!("/v1/data-planes/{dp}/push");
    let messages = json!({"messages": [
        {"device": id, "sealed": "c2VhbGVk", "collapse": "dec_1", "kind": "urgent"},
        {"device": "dev_unknown", "sealed": "c2VhbGVk"},
    ]});
    let (s, sent, _) = call(&r, "POST", &send, Some(&core), Some(messages.clone())).await;
    assert_eq!(s, StatusCode::OK, "{sent}");
    assert_eq!(sent["results"], json!(["sent", "gone"]));
    assert_eq!(*push.0.lock().unwrap(), [(second, "c2VhbGVk".to_string())]);
    let long = json!({"messages": [{"device": id, "sealed": "a".repeat(4000)}]});
    let (s, _, _) = call(&r, "POST", &send, Some(&core), Some(long)).await;
    assert_eq!(s, StatusCode::BAD_REQUEST);

    // A device whose app was removed is forgotten.
    let _ = register(access.clone(), refresh.clone(), token("dead"), key.clone()).await;
    let (_, sent, _) = call(&r, "POST", &send, Some(&core), Some(messages)).await;
    assert_eq!(sent["results"][0], "gone");
    let (_, listed, _) = call(&r, "GET", &devices, Some(&core), None).await;
    assert_eq!(listed["devices"], json!([]));

    // Signing the phone out ends its notifications.
    let _ = register(access.clone(), refresh.clone(), token("dddd"), key).await;
    let (_, listed, _) = call(&r, "GET", &devices, Some(&core), None).await;
    assert_eq!(listed["devices"].as_array().unwrap().len(), 1);
    let out = json!({"refresh_token": refresh});
    call(&r, "POST", "/v1/auth/logout", None, Some(out)).await;
    let (_, listed, _) = call(&r, "GET", &devices, Some(&core), None).await;
    assert_eq!(listed["devices"], json!([]));
}

// ---- deleting Clusters, confirmed by the Quark Cluster -------------------

/// A Quark Cluster whose delete answers per Cluster: "ok", "busy",
/// "failed" or "unreachable" (its default is "ok").
#[derive(Default)]
struct DeletingCluster {
    behaviour: std::sync::Mutex<std::collections::HashMap<String, String>>,
    deletes: std::sync::Mutex<Vec<String>>,
    acts: std::sync::Mutex<Vec<(String, String)>>,
    provisions: AtomicU64,
    provisioned: std::sync::Mutex<Vec<String>>,
    released: std::sync::Mutex<Vec<(String, Vec<String>)>>,
    /// A delete in "hang" waits here until the test lets it go.
    gate: tokio::sync::Notify,
    /// Deletes running now, and the most that ever ran at once.
    in_flight: AtomicU64,
    max_in_flight: AtomicU64,
}

impl DeletingCluster {
    fn set(&self, dp: &str, behaviour: &str) {
        self.behaviour
            .lock()
            .unwrap()
            .insert(dp.into(), behaviour.into());
    }
    async fn delete_inner(&self, data_plane: &str) -> anyhow::Result<()> {
        self.deletes.lock().unwrap().push(data_plane.into());
        let behaviour = self.behaviour.lock().unwrap().get(data_plane).cloned();
        match behaviour.as_deref() {
            Some("busy") => Err(anyhow::Error::new(
                quark_control::clusters::DeleteError::Busy,
            )),
            Some("failed") => Err(anyhow::Error::new(
                quark_control::clusters::DeleteError::Failed,
            )),
            Some("unreachable") => Err(anyhow::Error::new(
                quark_control::clusters::DeleteError::Unreachable,
            )),
            Some("hang") => {
                self.gate.notified().await;
                Ok(())
            }
            Some("slow") => {
                tokio::time::sleep(Duration::from_millis(300)).await;
                Ok(())
            }
            _ => Ok(()),
        }
    }
}

#[async_trait]
impl quark_control::clusters::Clusters for DeletingCluster {
    async fn provision(
        &self,
        data_plane: &str,
        _: &str,
        _: Option<&str>,
        _: &str,
    ) -> anyhow::Result<()> {
        self.provisions.fetch_add(1, Ordering::SeqCst);
        self.provisioned.lock().unwrap().push(data_plane.into());
        Ok(())
    }
    async fn release_runtimes(&self, user: &str, clusters: &[String]) -> anyhow::Result<()> {
        self.released
            .lock()
            .unwrap()
            .push((user.into(), clusters.to_vec()));
        Ok(())
    }
    async fn delete(&self, data_plane: &str) -> anyhow::Result<()> {
        let now = self.in_flight.fetch_add(1, Ordering::SeqCst) + 1;
        self.max_in_flight.fetch_max(now, Ordering::SeqCst);
        let result = self.delete_inner(data_plane).await;
        self.in_flight.fetch_sub(1, Ordering::SeqCst);
        result
    }
    async fn act(
        &self,
        data_plane: &str,
        action: quark_control::clusters::ClusterAction,
    ) -> anyhow::Result<()> {
        self.acts.lock().unwrap().push((
            data_plane.into(),
            match action {
                quark_control::clusters::ClusterAction::Suspend => "suspend",
                quark_control::clusters::ClusterAction::Upgrade => "upgrade",
                quark_control::clusters::ClusterAction::Wake => "wake",
            }
            .into(),
        ));
        Ok(())
    }
    fn is_cluster(&self, _: &str) -> bool {
        false
    }
    fn github_at_egress(&self) -> bool {
        false
    }
    async fn set_org_agent(
        &self,
        _: &str,
        _: &str,
        _: Option<&str>,
        _: &[String],
    ) -> anyhow::Result<()> {
        Ok(())
    }
}

/// An App on a Quark Cluster, with `admin` (a `subject:login` person, when
/// given) as the instance administrator.
async fn deleting_app(
    cluster: Arc<DeletingCluster>,
    admin: Option<&str>,
) -> Option<(Arc<App>, axum::Router)> {
    let url = std::env::var("QUARK_CONTROL_TEST_DATABASE_URL").ok()?;
    let db = Db::connect(&DbConfig {
        url,
        tls: false,
        ca_pem: None,
    })
    .await
    .unwrap();
    let admin_id = admin
        .and_then(|a| a.split_once(':').map(|(id, _)| id.to_string()))
        .unwrap_or_default();
    let app = Arc::new(App {
        db,
        issuer: Issuer::new(URL, KeyPair::generate().unwrap()),
        idp: Arc::new(FakeIdp),
        github: Arc::new(FakeGitHub),
        clusters: Some(cluster),
        sites: Arc::new(FakeSites),
        openai: Arc::new(FakeOpenAi),
        kiro: Arc::new(FakeKiro),
        sign_in: quark_control::sign_in::Policy::parse("open", &admin_id, Arc::new(FakeLookup))
            .unwrap(),
        push: Arc::new(quark_control::push::NotConfigured),
    });
    let r = quark_control::router(app.clone());
    Some((app, r))
}

async fn make_cluster(r: &axum::Router, at: &str, org: &str, name: &str) -> (String, String) {
    let (s, made, _) = call(
        r,
        "POST",
        &format!("/v1/orgs/{org}/data-planes"),
        Some(at),
        Some(json!({"name": name, "region": "cluster"})),
    )
    .await;
    assert_eq!(s, StatusCode::CREATED, "{made}");
    (
        made["data_plane"]["id"].as_str().unwrap().to_string(),
        made["data_plane"]["status"].as_str().unwrap().to_string(),
    )
}

async fn cluster_status(r: &axum::Router, at: &str, org: &str) -> Vec<(String, String, i64)> {
    let (_, list, _) = call(
        r,
        "GET",
        &format!("/v1/orgs/{org}/data-planes"),
        Some(at),
        None,
    )
    .await;
    // An org that is gone answers 404, which reads as no Clusters.
    list["data_planes"]
        .as_array()
        .map(|rows| {
            rows.iter()
                .map(|d| {
                    (
                        d["id"].as_str().unwrap().to_string(),
                        d["status"].as_str().unwrap().to_string(),
                        d["delete_attempts"].as_i64().unwrap_or(-1),
                    )
                })
                .collect()
        })
        .unwrap_or_default()
}

#[tokio::test]
async fn a_cluster_is_deleted_only_once_the_quark_cluster_confirms() {
    let cluster = Arc::new(DeletingCluster::default());
    let Some((_, r)) = deleting_app(cluster.clone(), None).await else {
        return;
    };
    let ada = sign_in(&r, &person()).await;
    let at = ada["access_token"].as_str().unwrap().to_string();
    let (_, o, _) = call(
        &r,
        "POST",
        "/v1/orgs",
        Some(&at),
        Some(json!({"name": "Confirms"})),
    )
    .await;
    let org = o["id"].as_str().unwrap().to_string();
    let (dp, status) = make_cluster(&r, &at, &org, "one").await;
    assert_eq!(status, "pending");

    // The gateway fails: not deleted, but `deleting`, with a try counted.
    cluster.set(&dp, "failed");
    let (s, v, _) = call(
        &r,
        "DELETE",
        &format!("/v1/orgs/{org}/data-planes/{dp}"),
        Some(&at),
        None,
    )
    .await;
    assert_eq!(
        (s, v["error"]["code"].as_str()),
        (StatusCode::BAD_GATEWAY, Some("delete_unfinished")),
        "{v}"
    );
    assert_eq!(
        cluster_status(&r, &at, &org).await,
        vec![(dp.clone(), "deleting".into(), 1)]
    );
    // Busy and no answer keep it `deleting`, each counted.
    cluster.set(&dp, "busy");
    assert_eq!(
        call(
            &r,
            "DELETE",
            &format!("/v1/orgs/{org}/data-planes/{dp}"),
            Some(&at),
            None
        )
        .await
        .0,
        StatusCode::BAD_GATEWAY
    );
    cluster.set(&dp, "unreachable");
    assert_eq!(
        call(
            &r,
            "DELETE",
            &format!("/v1/orgs/{org}/data-planes/{dp}"),
            Some(&at),
            None
        )
        .await
        .0,
        StatusCode::BAD_GATEWAY
    );
    // Busy stamped the try without counting it: two counted tries.
    assert_eq!(
        cluster_status(&r, &at, &org).await,
        vec![(dp.clone(), "deleting".into(), 2)]
    );
    // It confirms now: gone.
    cluster.set(&dp, "ok");
    assert_eq!(
        call(
            &r,
            "DELETE",
            &format!("/v1/orgs/{org}/data-planes/{dp}"),
            Some(&at),
            None
        )
        .await
        .0,
        StatusCode::NO_CONTENT
    );
    assert!(cluster_status(&r, &at, &org).await.is_empty());
    assert_eq!(cluster.deletes.lock().unwrap().len(), 4);
}

#[tokio::test]
async fn actions_are_refused_while_a_cluster_is_deleting_or_deleted() {
    let cluster = Arc::new(DeletingCluster::default());
    let Some((_, r)) = deleting_app(cluster.clone(), None).await else {
        return;
    };
    let ada = sign_in(&r, &person()).await;
    let at = ada["access_token"].as_str().unwrap().to_string();
    let (_, o, _) = call(
        &r,
        "POST",
        "/v1/orgs",
        Some(&at),
        Some(json!({"name": "Refuses"})),
    )
    .await;
    let org = o["id"].as_str().unwrap().to_string();
    let (dp, _) = make_cluster(&r, &at, &org, "one").await;
    cluster.set(&dp, "failed");
    assert_eq!(
        call(
            &r,
            "DELETE",
            &format!("/v1/orgs/{org}/data-planes/{dp}"),
            Some(&at),
            None
        )
        .await
        .0,
        StatusCode::BAD_GATEWAY
    );
    for action in ["wake", "suspend", "upgrade"] {
        let (s, v, _) = call(
            &r,
            "POST",
            &format!("/v1/orgs/{org}/data-planes/{dp}/{action}"),
            Some(&at),
            None,
        )
        .await;
        assert_eq!(
            (s, v["error"]["code"].as_str()),
            (StatusCode::CONFLICT, Some("deleting")),
            "{action}: {v}"
        );
    }
    assert!(cluster.acts.lock().unwrap().is_empty());
    cluster.set(&dp, "ok");
    assert_eq!(
        call(
            &r,
            "DELETE",
            &format!("/v1/orgs/{org}/data-planes/{dp}"),
            Some(&at),
            None
        )
        .await
        .0,
        StatusCode::NO_CONTENT
    );
    let (s, v, _) = call(
        &r,
        "POST",
        &format!("/v1/orgs/{org}/data-planes/{dp}/wake"),
        Some(&at),
        None,
    )
    .await;
    assert_eq!(
        (s, v["error"]["code"].as_str()),
        (StatusCode::CONFLICT, Some("deleted")),
        "{v}"
    );
}

#[tokio::test]
async fn a_cluster_region_without_a_gateway_is_not_silently_deleted() {
    let Ok(url) = std::env::var("QUARK_CONTROL_TEST_DATABASE_URL") else {
        eprintln!("skipped: QUARK_CONTROL_TEST_DATABASE_URL not set");
        return;
    };
    let db = Db::connect(&DbConfig {
        url,
        tls: false,
        ca_pem: None,
    })
    .await
    .unwrap();
    let r = quark_control::router(Arc::new(App {
        db: db.clone(),
        issuer: Issuer::new(URL, KeyPair::generate().unwrap()),
        idp: Arc::new(FakeIdp),
        github: Arc::new(FakeGitHub),
        clusters: None,
        sites: Arc::new(FakeSites),
        openai: Arc::new(FakeOpenAi),
        kiro: Arc::new(FakeKiro),
        sign_in: Default::default(),
        push: Arc::new(quark_control::push::NotConfigured),
    }));
    let ada = sign_in(&r, &person()).await;
    let at = ada["access_token"].as_str().unwrap().to_string();
    let (_, me, _) = call(&r, "GET", "/v1/me", Some(&at), None).await;
    let user_id = me["user"]["id"].as_str().unwrap().to_string();
    let (_, o, _) = call(
        &r,
        "POST",
        "/v1/orgs",
        Some(&at),
        Some(json!({"name": "NoGateway"})),
    )
    .await;
    let org = o["id"].as_str().unwrap().to_string();
    // A `cluster`-region Cluster with no gateway configured: the row is
    // made directly, as a deploy would have.
    let dp = match db
        .create_data_plane(&org, "one", "cluster", "hash", Some(&user_id))
        .await
        .unwrap()
    {
        quark_control::db::CreateDataPlane::Created(dp) => dp.id,
        _ => panic!("Cluster was not created"),
    };
    let (s, v, _) = call(
        &r,
        "DELETE",
        &format!("/v1/orgs/{org}/data-planes/{dp}"),
        Some(&at),
        None,
    )
    .await;
    assert_eq!(
        (s, v["error"]["code"].as_str()),
        (StatusCode::BAD_GATEWAY, Some("delete_unfinished")),
        "{v}"
    );
    assert_eq!(
        cluster_status(&r, &at, &org).await,
        vec![(dp, "deleting".into(), 1)]
    );
}

#[tokio::test]
async fn the_background_round_retries_deleting_clusters_after_its_wait() {
    let cluster = Arc::new(DeletingCluster::default());
    let Some((app, r)) = deleting_app(cluster.clone(), None).await else {
        return;
    };
    let _guard = ORG_DELETION.lock().await;
    let ada = sign_in(&r, &person()).await;
    let at = ada["access_token"].as_str().unwrap().to_string();
    let (_, o, _) = call(
        &r,
        "POST",
        "/v1/orgs",
        Some(&at),
        Some(json!({"name": "Rounds"})),
    )
    .await;
    let org = o["id"].as_str().unwrap().to_string();
    let (dp, _) = make_cluster(&r, &at, &org, "one").await;
    cluster.set(&dp, "failed");
    assert_eq!(
        call(
            &r,
            "DELETE",
            &format!("/v1/orgs/{org}/data-planes/{dp}"),
            Some(&at),
            None
        )
        .await
        .0,
        StatusCode::BAD_GATEWAY
    );
    let now = OffsetDateTime::now_utc();
    // The wait lives in the database, so a restarted process reads the
    // same: fetch the row fresh before each round, as the sweep does.
    let row = || async {
        app.db
            .data_plane(&dp)
            .await
            .unwrap()
            .expect("the Cluster is still there")
    };
    // One minute wait after the first try: at once and at 30 s, no ask.
    assert!(
        !quark_control::deletions::retry_if_due(&app, &row().await, now)
            .await
            .unwrap()
    );
    assert!(!quark_control::deletions::retry_if_due(
        &app,
        &row().await,
        now + time::Duration::seconds(30)
    )
    .await
    .unwrap());
    assert_eq!(cluster.deletes.lock().unwrap().len(), 1);
    // Past the wait (by the database's clock), it asks again.
    let url = std::env::var("QUARK_CONTROL_TEST_DATABASE_URL").unwrap();
    raw_sql(
        &url,
        "UPDATE data_planes SET last_delete_attempt_at = now() - interval '2 minutes' WHERE id = $1",
        &[&dp],
    )
    .await;
    assert!(
        quark_control::deletions::retry_if_due(&app, &row().await, OffsetDateTime::now_utc())
            .await
            .unwrap()
    );
    assert_eq!(
        cluster_status(&r, &at, &org).await,
        vec![(dp.clone(), "deleting".into(), 2)]
    );
    // Two minutes after the second try, the gateway confirms: gone.
    cluster.set(&dp, "ok");
    raw_sql(
        &url,
        "UPDATE data_planes SET last_delete_attempt_at = now() - interval '10 minutes' WHERE id = $1",
        &[&dp],
    )
    .await;
    assert!(
        quark_control::deletions::retry_if_due(&app, &row().await, OffsetDateTime::now_utc())
            .await
            .unwrap()
    );
    assert!(cluster_status(&r, &at, &org).await.is_empty());
}

async fn make_deleting_org(r: &axum::Router, at: &str, name: &str) -> String {
    let (_, o, _) = call(r, "POST", "/v1/orgs", Some(at), Some(json!({"name": name}))).await;
    o["id"].as_str().unwrap().to_string()
}

#[tokio::test]
async fn a_hanging_ask_does_not_hold_up_the_rest_of_the_round() {
    let cluster = Arc::new(DeletingCluster::default());
    let Some((app, r)) = deleting_app(cluster.clone(), None).await else {
        return;
    };
    let _guard = ORG_DELETION.lock().await;
    let ada = sign_in(&r, &person()).await;
    let at = ada["access_token"].as_str().unwrap().to_string();
    // One hanging Cluster, first so the old groups-of-four waited on it.
    let hang_org = make_deleting_org(&r, &at, "HangOrg").await;
    let (hang, _) = make_cluster(&r, &at, &hang_org, "hang").await;
    cluster.set(&hang, "hang");
    // More than four other Clusters, one per organisation (one
    // runtime per person per organisation).
    let mut others: Vec<(String, String)> = Vec::new();
    for i in 0..6 {
        let org = make_deleting_org(&r, &at, &format!("Other{i}Org")).await;
        let (id, _) = make_cluster(&r, &at, &org, &format!("other{i}")).await;
        others.push((org, id));
    }
    // An organisation whose last Cluster is among the round's others.
    let last_org = make_deleting_org(&r, &at, "LastOrg").await;
    let (last, _) = make_cluster(&r, &at, &last_org, "last").await;
    // An organisation with no Clusters, waiting to be deleted.
    let empty_org = make_deleting_org(&r, &at, "EmptyOrg").await;
    app.db.mark_org_deleting(&empty_org).await.unwrap();
    app.db.mark_org_deleting(&last_org).await.unwrap();
    for id in std::iter::once(&hang)
        .chain(others.iter().map(|(_, id)| id))
        .chain(std::iter::once(&last))
    {
        app.db.begin_deleting(id).await.unwrap();
    }
    let url = std::env::var("QUARK_CONTROL_TEST_DATABASE_URL").unwrap();
    for id in std::iter::once(&hang)
        .chain(others.iter().map(|(_, id)| id))
        .chain(std::iter::once(&last))
    {
        raw_sql(
            &url,
            "UPDATE data_planes SET last_delete_attempt_at = now() - interval '10 minutes' WHERE id = $1",
            &[id],
        )
        .await;
    }
    let sweep_app = app.clone();
    let sweep = tokio::spawn(async move {
        quark_control::deletions::sweep(&sweep_app, OffsetDateTime::now_utc()).await
    });
    // While the hanging ask still holds, every other Cluster is
    // deleted and both organisations are gone.
    let deadline = tokio::time::Instant::now() + Duration::from_secs(15);
    loop {
        let mut others_gone = true;
        for (org, _) in &others {
            others_gone &= cluster_status(&r, &at, org).await.is_empty();
        }
        let last_gone = call(
            &r,
            "GET",
            &format!("/v1/orgs/{last_org}/members"),
            Some(&at),
            None,
        )
        .await
        .0 == StatusCode::NOT_FOUND;
        let empty_gone = call(
            &r,
            "GET",
            &format!("/v1/orgs/{empty_org}/members"),
            Some(&at),
            None,
        )
        .await
        .0 == StatusCode::NOT_FOUND;
        if others_gone && last_gone && empty_gone {
            break;
        }
        assert!(
            !sweep.is_finished(),
            "the round ended while the hanging ask still held: others_gone={others_gone} last_gone={last_gone} empty_gone={empty_gone}"
        );
        assert!(
            tokio::time::Instant::now() < deadline,
            "the other Clusters and organisations were not finished while one ask hung"
        );
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    assert_eq!(cluster_status(&r, &at, &hang_org).await.len(), 1);
    cluster.gate.notify_one();
    sweep.await.unwrap().unwrap();
    assert!(cluster_status(&r, &at, &hang_org).await.is_empty());
}

#[tokio::test]
async fn a_hanging_cluster_marked_by_the_round_does_not_hold_up_a_due_cluster() {
    let cluster = Arc::new(DeletingCluster::default());
    let Some((app, r)) = deleting_app(cluster.clone(), None).await else {
        return;
    };
    let _guard = ORG_DELETION.lock().await;
    let ada = sign_in(&r, &person()).await;
    let at = ada["access_token"].as_str().unwrap().to_string();
    // First source: the round itself marks this live Cluster, in an
    // organisation being deleted, and asks it. It hangs.
    let hang_org = make_deleting_org(&r, &at, "MarkedHangOrg").await;
    let (hang, _) = make_cluster(&r, &at, &hang_org, "hang").await;
    cluster.set(&hang, "hang");
    app.db.mark_org_deleting(&hang_org).await.unwrap();
    // Second source: a `deleting` Cluster whose wait has passed.
    let other_org = make_deleting_org(&r, &at, "DueOtherOrg").await;
    let (other, _) = make_cluster(&r, &at, &other_org, "other").await;
    app.db.begin_deleting(&other).await.unwrap();
    let url = std::env::var("QUARK_CONTROL_TEST_DATABASE_URL").unwrap();
    raw_sql(
        &url,
        "UPDATE data_planes SET last_delete_attempt_at = now() - interval '10 minutes' WHERE id = $1",
        &[&other],
    )
    .await;
    let sweep_app = app.clone();
    let sweep = tokio::spawn(async move {
        quark_control::deletions::sweep(&sweep_app, OffsetDateTime::now_utc()).await
    });
    // The due Cluster is deleted while the first-source ask hangs,
    // and the hanging Cluster was asked exactly once this round.
    let deadline = tokio::time::Instant::now() + Duration::from_secs(15);
    loop {
        let other_gone = cluster_status(&r, &at, &other_org).await.is_empty();
        let hang_asked_once = cluster
            .deletes
            .lock()
            .unwrap()
            .iter()
            .filter(|id| *id == &hang)
            .count()
            == 1;
        if other_gone && hang_asked_once {
            break;
        }
        assert!(
            !sweep.is_finished(),
            "the round ended while the marked Cluster's ask still hung: other_gone={other_gone} hang_asked_once={hang_asked_once}"
        );
        assert!(
            tokio::time::Instant::now() < deadline,
            "the due Cluster was not deleted while a Cluster marked by the round hung"
        );
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    assert_eq!(cluster_status(&r, &at, &hang_org).await.len(), 1);
    cluster.gate.notify_one();
    sweep.await.unwrap().unwrap();
    assert_eq!(
        cluster
            .deletes
            .lock()
            .unwrap()
            .iter()
            .filter(|id| *id == &hang)
            .count(),
        1,
        "the hanging Cluster was asked more than once in the round"
    );
    assert!(cluster_status(&r, &at, &hang_org).await.is_empty());
}

#[tokio::test]
async fn a_round_never_asks_more_than_four_clusters_at_once() {
    let cluster = Arc::new(DeletingCluster::default());
    let Some((app, r)) = deleting_app(cluster.clone(), None).await else {
        return;
    };
    let _guard = ORG_DELETION.lock().await;
    let ada = sign_in(&r, &person()).await;
    let at = ada["access_token"].as_str().unwrap().to_string();
    let mut orgs = Vec::new();
    let mut ids = Vec::new();
    for i in 0..9 {
        let org = make_deleting_org(&r, &at, &format!("Cap{i}Org")).await;
        let (id, _) = make_cluster(&r, &at, &org, &format!("slow{i}")).await;
        cluster.set(&id, "slow");
        app.db.begin_deleting(&id).await.unwrap();
        orgs.push(org);
        ids.push(id);
    }
    let url = std::env::var("QUARK_CONTROL_TEST_DATABASE_URL").unwrap();
    for id in &ids {
        raw_sql(
            &url,
            "UPDATE data_planes SET last_delete_attempt_at = now() - interval '10 minutes' WHERE id = $1",
            &[id],
        )
        .await;
    }
    quark_control::deletions::sweep(&app, OffsetDateTime::now_utc())
        .await
        .unwrap();
    for org in &orgs {
        assert!(cluster_status(&r, &at, org).await.is_empty());
    }
    let max = cluster.max_in_flight.load(Ordering::SeqCst);
    assert!(max <= 4, "more than four asks ran at once: {max}");
    assert!(max > 1, "asks did not run together: {max}");
}

#[tokio::test]
async fn an_organisation_stays_until_its_last_cluster_is_gone() {
    let cluster = Arc::new(DeletingCluster::default());
    let Some((app, r)) = deleting_app(cluster.clone(), None).await else {
        return;
    };
    let _guard = ORG_DELETION.lock().await;
    let ada = sign_in(&r, &person()).await;
    let at = ada["access_token"].as_str().unwrap().to_string();
    let (_, o, _) = call(
        &r,
        "POST",
        "/v1/orgs",
        Some(&at),
        Some(json!({"name": "StuckOrg"})),
    )
    .await;
    let org = o["id"].as_str().unwrap().to_string();
    // The stuck Cluster comes first: the one after it must still be
    // asked, even though the first one fails.
    let (stuck, _) = make_cluster(&r, &at, &org, "stuck").await;
    cluster.set(&stuck, "failed");
    // One runtime per person: the second Cluster is a member's.
    let (_, inv, _) = call(
        &r,
        "POST",
        &format!("/v1/orgs/{org}/invitations"),
        Some(&at),
        Some(json!({"role": "member"})),
    )
    .await;
    let bob = sign_in(&r, &person()).await;
    let bt = bob["access_token"].as_str().unwrap().to_string();
    let (s, _, _) = call(
        &r,
        "POST",
        "/v1/invitations/accept",
        Some(&bt),
        Some(json!({"code": inv["code"]})),
    )
    .await;
    assert_eq!(s, StatusCode::OK);
    let (gone, _) = make_cluster(&r, &bt, &org, "gone").await;
    let (s, v, _) = call(
        &r,
        "DELETE",
        &format!("/v1/orgs/{org}"),
        Some(&at),
        Some(json!({"confirm_name": "StuckOrg"})),
    )
    .await;
    assert_eq!(
        (s, v["error"]["code"].as_str()),
        (StatusCode::BAD_GATEWAY, Some("delete_unfinished")),
        "{v}"
    );
    // The org stays, the gone Cluster is deleted, the stuck one deletes,
    // and its data planes say the org is being deleted.
    assert_eq!(
        call(
            &r,
            "GET",
            &format!("/v1/orgs/{org}/members"),
            Some(&at),
            None
        )
        .await
        .0,
        StatusCode::OK
    );
    assert_eq!(
        cluster_status(&r, &at, &org).await,
        vec![(stuck.clone(), "deleting".into(), 1)]
    );
    let (_, list, _) = call(
        &r,
        "GET",
        &format!("/v1/orgs/{org}/data-planes"),
        Some(&at),
        None,
    )
    .await;
    assert_eq!(list["data_planes"][0]["org_deleting"], true);
    // Nobody makes a new Cluster in an organisation being deleted.
    let (s, v, _) = call(
        &r,
        "POST",
        &format!("/v1/orgs/{org}/data-planes"),
        Some(&at),
        Some(json!({"name": "new", "region": "cluster"})),
    )
    .await;
    assert_eq!(
        (s, v["error"]["code"].as_str()),
        (StatusCode::CONFLICT, Some("org_deleting")),
        "{v}"
    );
    // The background round finishes the org once its last Cluster goes.
    cluster.set(&stuck, "ok");
    let url = std::env::var("QUARK_CONTROL_TEST_DATABASE_URL").unwrap();
    raw_sql(
        &url,
        "UPDATE data_planes SET last_delete_attempt_at = now() - interval '10 minutes' WHERE id = $1",
        &[&stuck],
    )
    .await;
    let stuck_row = app
        .db
        .data_plane(&stuck)
        .await
        .unwrap()
        .expect("still deleting");
    assert!(
        quark_control::deletions::retry_if_due(&app, &stuck_row, OffsetDateTime::now_utc())
            .await
            .unwrap()
    );
    quark_control::deletions::finish_deleting_orgs(&app)
        .await
        .unwrap();
    assert_eq!(
        call(
            &r,
            "GET",
            &format!("/v1/orgs/{org}/members"),
            Some(&at),
            None
        )
        .await
        .0,
        StatusCode::NOT_FOUND
    );
    let _ = gone;
}

#[tokio::test]
async fn start_again_starts_a_new_cluster_while_the_old_one_is_deleting() {
    let cluster = Arc::new(DeletingCluster::default());
    let Some((_, r)) = deleting_app(cluster.clone(), None).await else {
        return;
    };
    let who = person();
    let (session, _) = browser_sign_in(&r, &who, &[]).await;
    let cookies = [session];
    let (_, to) = browser_form(&r, "/orgs", &cookies, "name=AgainOrg").await;
    assert!(to.unwrap().starts_with("/?org="));
    let ada = sign_in(&r, &who).await;
    let at = ada["access_token"].as_str().unwrap().to_string();
    let (_, me, _) = call(&r, "GET", "/v1/me", Some(&at), None).await;
    let org = me["orgs"][0]["id"].as_str().unwrap().to_string();
    let (dp, _) = make_cluster(&r, &at, &org, "old").await;
    cluster.set(&dp, "failed");
    assert_eq!(
        call(
            &r,
            "DELETE",
            &format!("/v1/orgs/{org}/data-planes/{dp}"),
            Some(&at),
            None
        )
        .await
        .0,
        StatusCode::BAD_GATEWAY
    );
    let before = cluster.provisions.load(Ordering::SeqCst);
    let (s, to, _) = browser_post(&r, "/start-again", &cookies, Some(URL)).await;
    assert_eq!(s, StatusCode::SEE_OTHER);
    assert!(to.unwrap().starts_with("/?org="));
    // A new Cluster was started; the old one is still deleting.
    let mut started = false;
    for _ in 0..100 {
        if cluster.provisions.load(Ordering::SeqCst) > before {
            started = true;
            break;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    assert!(started, "start again started a new Cluster");
    let rows = cluster_status(&r, &at, &org).await;
    assert!(
        rows.iter()
            .any(|(id, status, _)| id == &dp && status == "deleting"),
        "the old Cluster is still deleting: {rows:?}"
    );
}

#[tokio::test]
async fn only_an_instance_admin_can_remove_a_cluster_from_quark_cloud_anyway() {
    let admin = person();
    let cluster = Arc::new(DeletingCluster::default());
    let Some((_, r)) = deleting_app(cluster.clone(), Some(&admin)).await else {
        return;
    };
    let _guard = ORG_DELETION.lock().await;
    // A second Db, to check the record outlives the org.
    let url = std::env::var("QUARK_CONTROL_TEST_DATABASE_URL").unwrap();
    let check = Db::connect(&DbConfig {
        url,
        tls: false,
        ca_pem: None,
    })
    .await
    .unwrap();
    let ada = sign_in(&r, &person()).await;
    let at = ada["access_token"].as_str().unwrap().to_string();
    let (_, o, _) = call(
        &r,
        "POST",
        "/v1/orgs",
        Some(&at),
        Some(json!({"name": "RemoveMe"})),
    )
    .await;
    let org = o["id"].as_str().unwrap().to_string();
    let (dp, _) = make_cluster(&r, &at, &org, "stuck").await;
    let remove = format!("/v1/orgs/{org}/data-planes/{dp}/remove");
    let a = sign_in(&r, &admin).await;
    let admin_at = a["access_token"].as_str().unwrap().to_string();
    // Not deleting yet: refused, even for the instance admin.
    assert_eq!(
        call(
            &r,
            "POST",
            &remove,
            Some(&admin_at),
            Some(json!({"confirm_id": dp}))
        )
        .await
        .0,
        StatusCode::CONFLICT
    );
    // Deleting, but no try has failed yet (marked by hand here, as a
    // crash between marking and asking would leave it): refused.
    check.begin_deleting(&dp).await.unwrap();
    let (s, v, _) = call(
        &r,
        "POST",
        &remove,
        Some(&admin_at),
        Some(json!({"confirm_id": dp})),
    )
    .await;
    assert_eq!(
        (s, v["error"]["code"].as_str()),
        (StatusCode::CONFLICT, Some("delete_not_attempted")),
        "{v}"
    );
    // One failed try, from a gateway that does not answer.
    cluster.set(&dp, "unreachable");
    // The real delete path asks again, and counts the failed try.
    assert_eq!(
        call(
            &r,
            "DELETE",
            &format!("/v1/orgs/{org}/data-planes/{dp}"),
            Some(&at),
            None
        )
        .await
        .0,
        StatusCode::BAD_GATEWAY
    );
    // The org's owner and a member of another org are not the way out.
    for who in [
        &at,
        &sign_in(&r, &person()).await["access_token"]
            .as_str()
            .unwrap()
            .to_string(),
    ] {
        assert_eq!(
            call(
                &r,
                "POST",
                &remove,
                Some(who),
                Some(json!({"confirm_id": dp}))
            )
            .await
            .0,
            StatusCode::FORBIDDEN
        );
    }
    // The instance admin still needs the Cluster's id typed.
    assert_eq!(
        call(
            &r,
            "POST",
            &remove,
            Some(&admin_at),
            Some(json!({"confirm_id": "dp_wrong"}))
        )
        .await
        .0,
        StatusCode::BAD_REQUEST
    );
    // Asking to delete the org marks it, and tries the Cluster again.
    assert_eq!(
        call(
            &r,
            "DELETE",
            &format!("/v1/orgs/{org}"),
            Some(&at),
            Some(json!({"confirm_name": "RemoveMe"}))
        )
        .await
        .0,
        StatusCode::BAD_GATEWAY
    );
    assert_eq!(
        call(
            &r,
            "POST",
            &remove,
            Some(&admin_at),
            Some(json!({"confirm_id": dp}))
        )
        .await
        .0,
        StatusCode::NO_CONTENT
    );
    assert!(cluster_status(&r, &at, &org).await.is_empty());
    // The record is there, with who and how many tries.
    let rec = check.removed_cluster(&dp).await.unwrap().expect("recorded");
    assert_eq!(rec.0, org);
    assert_eq!(rec.2, 2);
    // Removing its last Cluster frees the org at once, and the record
    // outlives it.
    assert_eq!(
        call(
            &r,
            "GET",
            &format!("/v1/orgs/{org}/members"),
            Some(&at),
            None
        )
        .await
        .0,
        StatusCode::NOT_FOUND
    );
    assert!(check.removed_cluster(&dp).await.unwrap().is_some());
}

#[tokio::test]
async fn start_again_starts_the_new_cluster_while_the_old_one_is_still_being_taken_away() {
    let cluster = Arc::new(DeletingCluster::default());
    let Some((app, r)) = deleting_app(cluster.clone(), None).await else {
        return;
    };
    let who = person();
    let (session, _) = browser_sign_in(&r, &who, &[]).await;
    let cookies = [session];
    let (_, to) = browser_form(&r, "/orgs", &cookies, "name=HangOrg").await;
    assert!(to.unwrap().starts_with("/?org="));
    let ada = sign_in(&r, &who).await;
    let at = ada["access_token"].as_str().unwrap().to_string();
    let (_, me, _) = call(&r, "GET", "/v1/me", Some(&at), None).await;
    let org = me["orgs"][0]["id"].as_str().unwrap().to_string();
    let (dp, _) = make_cluster(&r, &at, &org, "old").await;
    app.db.begin_deleting(&dp).await.unwrap();
    cluster.set(&dp, "hang");
    // The gateway never answers this delete; start again must not wait.
    let (s, to, _) = browser_post(&r, "/start-again", &cookies, Some(URL)).await;
    assert_eq!(s, StatusCode::SEE_OTHER);
    assert!(to.unwrap().starts_with("/?org="));
    let mut started = false;
    for _ in 0..100 {
        if cluster.provisions.load(Ordering::SeqCst) >= 2 {
            started = true;
            break;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    assert!(
        started,
        "the new Cluster started while the old one was still being taken away"
    );
    let rows = cluster_status(&r, &at, &org).await;
    assert!(
        rows.iter()
            .any(|(id, status, _)| id == &dp && status == "deleting"),
        "the old Cluster is still deleting: {rows:?}"
    );
    assert!(
        rows.iter().any(|(_, status, _)| status == "pending"),
        "the new Cluster is pending: {rows:?}"
    );
    // A second click makes nothing more.
    let (s, _, _) = browser_post(&r, "/start-again", &cookies, Some(URL)).await;
    assert_eq!(s, StatusCode::SEE_OTHER);
    tokio::time::sleep(Duration::from_millis(50)).await;
    assert_eq!(cluster.provisions.load(Ordering::SeqCst), 2);
    cluster.gate.notify_one();
}

#[tokio::test]
async fn the_round_marks_live_clusters_in_an_organisation_being_deleted() {
    let cluster = Arc::new(DeletingCluster::default());
    let Some((app, r)) = deleting_app(cluster.clone(), None).await else {
        return;
    };
    let _guard = ORG_DELETION.lock().await;
    let ada = sign_in(&r, &person()).await;
    let at = ada["access_token"].as_str().unwrap().to_string();
    let (_, o, _) = call(
        &r,
        "POST",
        "/v1/orgs",
        Some(&at),
        Some(json!({"name": "RecoverOrg"})),
    )
    .await;
    let org = o["id"].as_str().unwrap().to_string();
    let (dp, _) = make_cluster(&r, &at, &org, "live").await;
    // A stop between marking the org and marking its Clusters: the org
    // is marked, the Cluster is still live.
    app.db.mark_org_deleting(&org).await.unwrap();
    assert_eq!(
        cluster_status(&r, &at, &org).await,
        vec![(dp.clone(), "pending".into(), 0)]
    );
    // The round's phases, for this Cluster only: mark the live ones in
    // deleting organisations, ask, then finish the organisation.
    assert!(app
        .db
        .begin_deleting_in_deleting_orgs()
        .await
        .unwrap()
        .contains(&dp));
    let row = app.db.data_plane(&dp).await.unwrap().unwrap();
    assert_eq!(row.status, "deleting");
    let url = std::env::var("QUARK_CONTROL_TEST_DATABASE_URL").unwrap();
    raw_sql(
        &url,
        "UPDATE data_planes SET last_delete_attempt_at = now() - interval '10 minutes' WHERE id = $1",
        &[&dp],
    )
    .await;
    let row = app.db.data_plane(&dp).await.unwrap().unwrap();
    assert!(
        quark_control::deletions::retry_if_due(&app, &row, OffsetDateTime::now_utc())
            .await
            .unwrap()
    );
    quark_control::deletions::finish_deleting_orgs(&app)
        .await
        .unwrap();
    // The round marked it and asked: the gateway confirmed, so it is gone.
    assert!(cluster_status(&r, &at, &org).await.is_empty());
    assert_eq!(cluster.deletes.lock().unwrap().len(), 1);
    assert_eq!(
        call(
            &r,
            "GET",
            &format!("/v1/orgs/{org}/members"),
            Some(&at),
            None
        )
        .await
        .0,
        StatusCode::NOT_FOUND,
        "the round finished the org"
    );
}

#[tokio::test]
async fn an_outsider_gets_the_same_answer_when_an_organisation_is_being_deleted() {
    let cluster = Arc::new(DeletingCluster::default());
    let Some((_, r)) = deleting_app(cluster.clone(), None).await else {
        return;
    };
    let _guard = ORG_DELETION.lock().await;
    let ada = sign_in(&r, &person()).await;
    let at = ada["access_token"].as_str().unwrap().to_string();
    let (_, o, _) = call(
        &r,
        "POST",
        "/v1/orgs",
        Some(&at),
        Some(json!({"name": "OutsiderOrg"})),
    )
    .await;
    let org = o["id"].as_str().unwrap().to_string();
    let outsider = sign_in(&r, &person()).await;
    let ot = outsider["access_token"].as_str().unwrap().to_string();
    let before = call(
        &r,
        "POST",
        &format!("/v1/orgs/{org}/data-planes"),
        Some(&ot),
        Some(json!({"name": "x", "region": "cluster"})),
    )
    .await
    .0;
    assert_eq!(before, StatusCode::NOT_FOUND);
    let (dp, _) = make_cluster(&r, &at, &org, "stuck").await;
    cluster.set(&dp, "failed");
    assert_eq!(
        call(
            &r,
            "DELETE",
            &format!("/v1/orgs/{org}"),
            Some(&at),
            Some(json!({"confirm_name": "OutsiderOrg"}))
        )
        .await
        .0,
        StatusCode::BAD_GATEWAY
    );
    let after = call(
        &r,
        "POST",
        &format!("/v1/orgs/{org}/data-planes"),
        Some(&ot),
        Some(json!({"name": "x", "region": "cluster"})),
    )
    .await
    .0;
    assert_eq!(
        after, before,
        "an outsider cannot tell the org is being deleted"
    );
}

#[tokio::test]
async fn the_admin_removal_marks_and_records_in_one_step() {
    let Ok(url) = std::env::var("QUARK_CONTROL_TEST_DATABASE_URL") else {
        return;
    };
    let db = Db::connect(&DbConfig {
        url,
        tls: false,
        ca_pem: None,
    })
    .await
    .unwrap();
    let user = db
        .upsert_identity("github", "9001", Some("remover"), "Remover")
        .await
        .unwrap();
    let org = db.create_org("RemoveTx", &user.id).await.unwrap();
    let dp = match db
        .create_data_plane(&org.id, "one", "cluster", "hash", Some(&user.id))
        .await
        .unwrap()
    {
        quark_control::db::CreateDataPlane::Created(dp) => *dp,
        _ => panic!("Cluster was not created"),
    };
    // No try yet: nothing is marked, nothing is recorded.
    assert!(db.begin_deleting(&dp.id).await.unwrap());
    assert!(db
        .remove_deleting_cluster(&dp.id, &user.id)
        .await
        .unwrap()
        .is_none());
    assert_eq!(
        db.data_plane(&dp.id).await.unwrap().unwrap().status,
        "deleting"
    );
    assert!(db.removed_cluster(&dp.id).await.unwrap().is_none());
    // One failed try: marked and recorded together.
    assert!(db.record_delete_attempt(&dp.id).await.unwrap());
    let rec = db
        .remove_deleting_cluster(&dp.id, &user.id)
        .await
        .unwrap()
        .expect("removed");
    assert_eq!(rec, (org.id.clone(), 1));
    assert_eq!(
        db.data_plane(&dp.id).await.unwrap().unwrap().status,
        "deleted"
    );
    assert_eq!(
        db.removed_cluster(&dp.id).await.unwrap().unwrap().1,
        user.id
    );
    // A second removal does nothing.
    assert!(db
        .remove_deleting_cluster(&dp.id, &user.id)
        .await
        .unwrap()
        .is_none());
}

#[tokio::test]
async fn an_organisation_with_no_clusters_goes_at_once() {
    let Some(r) = app().await else {
        return;
    };
    let _guard = ORG_DELETION.lock().await;
    let ada = sign_in(&r, &person()).await;
    let at = ada["access_token"].as_str().unwrap().to_string();
    let (_, o, _) = call(
        &r,
        "POST",
        "/v1/orgs",
        Some(&at),
        Some(json!({"name": "EmptyOrg"})),
    )
    .await;
    let org = o["id"].as_str().unwrap().to_string();
    assert_eq!(
        call(
            &r,
            "DELETE",
            &format!("/v1/orgs/{org}"),
            Some(&at),
            Some(json!({"confirm_name": "EmptyOrg"}))
        )
        .await
        .0,
        StatusCode::NO_CONTENT
    );
    assert_eq!(
        call(
            &r,
            "GET",
            &format!("/v1/orgs/{org}/members"),
            Some(&at),
            None
        )
        .await
        .0,
        StatusCode::NOT_FOUND
    );
}

#[tokio::test]
async fn a_marked_organisation_with_no_clusters_left_is_finished_by_the_next_round() {
    let Ok(url) = std::env::var("QUARK_CONTROL_TEST_DATABASE_URL") else {
        return;
    };
    let _guard = ORG_DELETION.lock().await;
    let db = Db::connect(&DbConfig {
        url,
        tls: false,
        ca_pem: None,
    })
    .await
    .unwrap();
    let r = quark_control::router(Arc::new(App {
        db: db.clone(),
        issuer: Issuer::new(URL, KeyPair::generate().unwrap()),
        idp: Arc::new(FakeIdp),
        github: Arc::new(FakeGitHub),
        clusters: None,
        sites: Arc::new(FakeSites),
        openai: Arc::new(FakeOpenAi),
        kiro: Arc::new(FakeKiro),
        sign_in: Default::default(),
        push: Arc::new(quark_control::push::NotConfigured),
    }));
    let ada = sign_in(&r, &person()).await;
    let at = ada["access_token"].as_str().unwrap().to_string();
    let (_, o, _) = call(
        &r,
        "POST",
        "/v1/orgs",
        Some(&at),
        Some(json!({"name": "StrandedOrg"})),
    )
    .await;
    let org = o["id"].as_str().unwrap().to_string();
    let dp = match db
        .create_data_plane(&org, "one", "cluster", "hash", None)
        .await
        .unwrap()
    {
        quark_control::db::CreateDataPlane::Created(dp) => *dp,
        _ => panic!("Cluster was not created"),
    };
    // A stop after marking the org and its Cluster, before finishing.
    db.mark_org_deleting(&org).await.unwrap();
    assert!(db.begin_deleting(&dp.id).await.unwrap());
    assert!(db.finish_deleting(&dp.id).await.unwrap());
    // Until the round runs, the org still answers as a normal org.
    assert_eq!(
        call(
            &r,
            "GET",
            &format!("/v1/orgs/{org}/members"),
            Some(&at),
            None
        )
        .await
        .0,
        StatusCode::OK
    );
    let (_, me, _) = call(&r, "GET", "/v1/me", Some(&at), None).await;
    assert!(me["orgs"]
        .as_array()
        .unwrap()
        .iter()
        .any(|o| o["id"] == org));
    // The next round finishes it.
    let app = Arc::new(App {
        db,
        issuer: Issuer::new(URL, KeyPair::generate().unwrap()),
        idp: Arc::new(FakeIdp),
        github: Arc::new(FakeGitHub),
        clusters: None,
        sites: Arc::new(FakeSites),
        openai: Arc::new(FakeOpenAi),
        kiro: Arc::new(FakeKiro),
        sign_in: Default::default(),
        push: Arc::new(quark_control::push::NotConfigured),
    });
    quark_control::deletions::sweep(&app, OffsetDateTime::now_utc())
        .await
        .unwrap();
    assert_eq!(
        call(
            &r,
            "GET",
            &format!("/v1/orgs/{org}/members"),
            Some(&at),
            None
        )
        .await
        .0,
        StatusCode::NOT_FOUND
    );
}

#[tokio::test]
async fn the_instance_admin_sees_a_deleting_cluster_and_removes_it() {
    let admin = person();
    let cluster = Arc::new(DeletingCluster::default());
    let Some((_, r)) = deleting_app(cluster.clone(), Some(&admin)).await else {
        return;
    };
    let ada = sign_in(&r, &person()).await;
    let at = ada["access_token"].as_str().unwrap().to_string();
    let (_, o, _) = call(
        &r,
        "POST",
        "/v1/orgs",
        Some(&at),
        Some(json!({"name": "FleetRemove"})),
    )
    .await;
    let org = o["id"].as_str().unwrap().to_string();
    let (dp, _) = make_cluster(&r, &at, &org, "stuck").await;
    cluster.set(&dp, "unreachable");
    assert_eq!(
        call(
            &r,
            "DELETE",
            &format!("/v1/orgs/{org}/data-planes/{dp}"),
            Some(&at),
            None
        )
        .await
        .0,
        StatusCode::BAD_GATEWAY
    );
    // The instance admin is not a member of the org, and still sees it.
    let a = sign_in(&r, &admin).await;
    let admin_at = a["access_token"].as_str().unwrap().to_string();
    let (s, fleet, _) = call(&r, "GET", "/v1/instance/fleet", Some(&admin_at), None).await;
    assert_eq!(s, StatusCode::OK, "{fleet}");
    let row = fleet["orgs"]
        .as_array()
        .unwrap()
        .iter()
        .flat_map(|o| o["runtimes"].as_array().unwrap().iter())
        .find(|r| r["id"] == dp)
        .expect("the deleting Cluster is listed");
    assert_eq!(row["status"], "deleting");
    assert_eq!(row["delete_attempts"], 1);
    assert!(row["last_delete_attempt_at"].is_string());
    // And removes it.
    assert_eq!(
        call(
            &r,
            "POST",
            &format!("/v1/orgs/{org}/data-planes/{dp}/remove"),
            Some(&admin_at),
            Some(json!({"confirm_id": dp}))
        )
        .await
        .0,
        StatusCode::NO_CONTENT
    );
    assert!(cluster_status(&r, &at, &org).await.is_empty());
}

#[tokio::test]
async fn the_round_finishes_a_hand_deployed_cluster_in_a_deleting_organisation_without_asking() {
    let cluster = Arc::new(DeletingCluster::default());
    let Some((app, r)) = deleting_app(cluster.clone(), None).await else {
        return;
    };
    let _guard = ORG_DELETION.lock().await;
    let ada = sign_in(&r, &person()).await;
    let at = ada["access_token"].as_str().unwrap().to_string();
    let (_, o, _) = call(
        &r,
        "POST",
        "/v1/orgs",
        Some(&at),
        Some(json!({"name": "HandOrg"})),
    )
    .await;
    let org = o["id"].as_str().unwrap().to_string();
    let dp = match app
        .db
        .create_data_plane(&org, "hand", "us-west-2", "hash", None)
        .await
        .unwrap()
    {
        quark_control::db::CreateDataPlane::Created(dp) => *dp,
        _ => panic!("Cluster was not created"),
    };
    app.db.mark_org_deleting(&org).await.unwrap();
    quark_control::deletions::sweep(&app, OffsetDateTime::now_utc())
        .await
        .unwrap();
    // The round finished it (its row went with the org).
    assert!(app.db.data_plane(&dp.id).await.unwrap().is_none());
    // Other tests' Clusters may be asked in the same round; this one
    // must not be.
    assert!(
        !cluster.deletes.lock().unwrap().contains(&dp.id),
        "no gateway was asked for a Cluster deployed by hand"
    );
    assert_eq!(
        call(
            &r,
            "GET",
            &format!("/v1/orgs/{org}/members"),
            Some(&at),
            None
        )
        .await
        .0,
        StatusCode::NOT_FOUND,
        "the round finished the organisation"
    );
}

#[tokio::test]
async fn a_deleting_cluster_that_keeps_failing_alarms_the_instance_admin() {
    let admin = person();
    let cluster = Arc::new(DeletingCluster::default());
    let Some((app, r)) = deleting_app(cluster.clone(), Some(&admin)).await else {
        return;
    };
    let _guard = ORG_DELETION.lock().await;
    let a = sign_in(&r, &admin).await;
    let at = a["access_token"].as_str().unwrap().to_string();
    let (_, o, _) = call(
        &r,
        "POST",
        "/v1/orgs",
        Some(&at),
        Some(json!({"name": "DeletingAlarm"})),
    )
    .await;
    let org = o["id"].as_str().unwrap().to_string();
    let (dp, _) = make_cluster(&r, &at, &org, "stuck").await;
    cluster.set(&dp, "unreachable");
    assert_eq!(
        call(
            &r,
            "DELETE",
            &format!("/v1/orgs/{org}/data-planes/{dp}"),
            Some(&at),
            None
        )
        .await
        .0,
        StatusCode::BAD_GATEWAY
    );
    let url = std::env::var("QUARK_CONTROL_TEST_DATABASE_URL").unwrap();
    // An hour and five tries back: over both limits.
    raw_sql(
        &url,
        "UPDATE data_planes SET deleting_since = now() - interval '2 hours', \
         delete_attempts = 5, last_delete_attempt_at = now() - interval '2 hours' WHERE id = $1",
        &[&dp],
    )
    .await;
    let (s, fleet, _) = call(&r, "GET", "/v1/instance/fleet", Some(&at), None).await;
    assert_eq!(s, StatusCode::OK, "{fleet}");
    let alarm = fleet["alarms"]
        .as_array()
        .unwrap()
        .iter()
        .find(|a| a["id"] == format!("runtime-deleting:{dp}"))
        .cloned()
        .unwrap_or_else(|| panic!("no deleting alarm in {fleet}"));
    assert_eq!(alarm["state"], "needs");
    assert_eq!(alarm["title"], "A runtime can't be deleted");
    assert_eq!(alarm["org"], org);
    assert_eq!(alarm["runtime"], dp);
    assert!(alarm["place"].is_string() && !alarm["place"].as_str().unwrap().is_empty());
    assert!(alarm["told"].is_null());
    assert_eq!(
        alarm["note"],
        "Quark has tried 5 times and keeps trying. Check the gateway in the cluster. If that Quark Cluster is gone for good, choose \"Remove from Quark Cloud anyway\" on the Fleet page."
    );
    assert!(alarm["link"].is_null());
    assert!(!alarm["note"].as_str().unwrap().contains("no answer"));
    // The fleet row carries the same start.
    let row = fleet["orgs"]
        .as_array()
        .unwrap()
        .iter()
        .flat_map(|o| o["runtimes"].as_array().unwrap().iter())
        .find(|r| r["id"] == dp)
        .unwrap();
    assert_eq!(alarm["since"], row["deleting_since"]);
    // No other alarm for this runtime.
    assert_eq!(
        fleet["alarms"]
            .as_array()
            .unwrap()
            .iter()
            .filter(|a| a["runtime"] == dp)
            .count(),
        1
    );
    // Snoozing works for this id too.
    let (s, _, _) = call(
        &r,
        "PUT",
        &format!("/v1/instance/alarms/runtime-deleting:{dp}/snooze"),
        Some(&at),
        Some(json!({"hours": 1})),
    )
    .await;
    assert_eq!(s, StatusCode::NO_CONTENT);
    // A retry does not move `since`, though it counts another try.
    let dp_row = app.db.data_plane(&dp).await.unwrap().unwrap();
    assert!(
        quark_control::deletions::retry_if_due(&app, &dp_row, OffsetDateTime::now_utc())
            .await
            .unwrap()
    );
    let (_, fleet, _) = call(&r, "GET", "/v1/instance/fleet", Some(&at), None).await;
    let alarm = fleet["alarms"]
        .as_array()
        .unwrap()
        .iter()
        .find(|a| a["id"] == format!("runtime-deleting:{dp}"))
        .unwrap();
    assert_eq!(alarm["since"], row["deleting_since"]);
    assert!(alarm["note"]
        .as_str()
        .unwrap()
        .contains("Quark has tried 6 times"));
    // Once the gateway confirms, the alarm is gone.
    cluster.set(&dp, "ok");
    raw_sql(
        &url,
        "UPDATE data_planes SET last_delete_attempt_at = now() - interval '40 minutes' WHERE id = $1",
        &[&dp],
    )
    .await;
    let dp_row = app.db.data_plane(&dp).await.unwrap().unwrap();
    assert!(
        quark_control::deletions::retry_if_due(&app, &dp_row, OffsetDateTime::now_utc())
            .await
            .unwrap()
    );
    let (_, fleet, _) = call(&r, "GET", "/v1/instance/fleet", Some(&at), None).await;
    assert!(
        !fleet["alarms"]
            .as_array()
            .unwrap()
            .iter()
            .any(|a| a["id"] == format!("runtime-deleting:{dp}")),
        "{fleet}"
    );
}

#[tokio::test]
async fn the_deleting_since_migration_backfills_rows_already_deleting() {
    let cluster = Arc::new(DeletingCluster::default());
    let Some((app, r)) = deleting_app(cluster.clone(), None).await else {
        return;
    };
    let _guard = ORG_DELETION.lock().await;
    let ada = sign_in(&r, &person()).await;
    let at = ada["access_token"].as_str().unwrap().to_string();
    let (_, o, _) = call(
        &r,
        "POST",
        "/v1/orgs",
        Some(&at),
        Some(json!({"name": "Backfill"})),
    )
    .await;
    let org = o["id"].as_str().unwrap().to_string();
    let (dp, _) = make_cluster(&r, &at, &org, "stuck").await;
    cluster.set(&dp, "unreachable");
    assert_eq!(
        call(
            &r,
            "DELETE",
            &format!("/v1/orgs/{org}/data-planes/{dp}"),
            Some(&at),
            None
        )
        .await
        .0,
        StatusCode::BAD_GATEWAY
    );
    let url = std::env::var("QUARK_CONTROL_TEST_DATABASE_URL").unwrap();
    let (client, conn) = tokio_postgres::connect(&url, tokio_postgres::NoTls)
        .await
        .unwrap();
    tokio::spawn(async move {
        if let Err(e) = conn.await {
            eprintln!("raw connection error: {e}");
        }
    });
    macro_rules! deleting_since {
        () => {
            client
                .query_one(
                    "SELECT deleting_since FROM data_planes WHERE id = $1",
                    &[&dp],
                )
                .await
                .unwrap()
                .get::<_, Option<OffsetDateTime>>(0)
        };
    }
    // As a pre-migration row: no start, a last try three hours ago.
    client
        .execute(
            "UPDATE data_planes SET deleting_since = NULL, \
             last_delete_attempt_at = now() - interval '3 hours' WHERE id = $1",
            &[&dp],
        )
        .await
        .unwrap();
    client
        .batch_execute(include_str!("../migrations/034_deleting_since.sql"))
        .await
        .unwrap();
    let since = deleting_since!().expect("backfilled from the last try");
    let ago = OffsetDateTime::now_utc() - since;
    assert!(
        ago >= time::Duration::hours(2) && ago <= time::Duration::hours(4),
        "{ago:?}"
    );
    // With no last try either, it takes now().
    client
        .execute(
            "UPDATE data_planes SET deleting_since = NULL, last_delete_attempt_at = NULL WHERE id = $1",
            &[&dp],
        )
        .await
        .unwrap();
    client
        .batch_execute(include_str!("../migrations/034_deleting_since.sql"))
        .await
        .unwrap();
    let since = deleting_since!().expect("backfilled from now()");
    assert!(
        OffsetDateTime::now_utc() - since < time::Duration::minutes(1),
        "{since}"
    );
    // Leave nothing due behind for another test's round to ask.
    assert!(app.db.finish_deleting(&dp).await.unwrap());
}

#[tokio::test]
async fn a_deleting_row_without_a_start_gets_one_on_the_next_try() {
    let cluster = Arc::new(DeletingCluster::default());
    let Some((app, r)) = deleting_app(cluster.clone(), None).await else {
        return;
    };
    let _guard = ORG_DELETION.lock().await;
    let ada = sign_in(&r, &person()).await;
    let at = ada["access_token"].as_str().unwrap().to_string();
    let (_, o, _) = call(
        &r,
        "POST",
        "/v1/orgs",
        Some(&at),
        Some(json!({"name": "NoStart"})),
    )
    .await;
    let org = o["id"].as_str().unwrap().to_string();
    let (dp, _) = make_cluster(&r, &at, &org, "stuck").await;
    cluster.set(&dp, "unreachable");
    assert_eq!(
        call(
            &r,
            "DELETE",
            &format!("/v1/orgs/{org}/data-planes/{dp}"),
            Some(&at),
            None
        )
        .await
        .0,
        StatusCode::BAD_GATEWAY
    );
    let url = std::env::var("QUARK_CONTROL_TEST_DATABASE_URL").unwrap();
    let (client, conn) = tokio_postgres::connect(&url, tokio_postgres::NoTls)
        .await
        .unwrap();
    tokio::spawn(async move {
        if let Err(e) = conn.await {
            eprintln!("raw connection error: {e}");
        }
    });
    let since = || async {
        client
            .query_one(
                "SELECT deleting_since FROM data_planes WHERE id = $1",
                &[&dp],
            )
            .await
            .unwrap()
            .get::<_, Option<OffsetDateTime>>(0)
    };
    // As if an older Quark Cloud marked it deleting: no start recorded.
    client
        .execute(
            "UPDATE data_planes SET deleting_since = NULL WHERE id = $1",
            &[&dp],
        )
        .await
        .unwrap();
    assert!(since().await.is_none());
    // The next failed try fills it in, at about now.
    assert!(app.db.record_delete_attempt(&dp).await.unwrap());
    let filled = since().await.expect("filled by the failed try");
    assert!(
        OffsetDateTime::now_utc() - filled < time::Duration::minutes(1),
        "{filled}"
    );
    // A set start is never moved, by a busy answer or by another try.
    client
        .execute(
            "UPDATE data_planes SET deleting_since = now() - interval '3 hours' WHERE id = $1",
            &[&dp],
        )
        .await
        .unwrap();
    assert!(app.db.record_delete_busy(&dp).await.unwrap());
    let kept = since().await.unwrap();
    assert!(
        OffsetDateTime::now_utc() - kept >= time::Duration::hours(2)
            && OffsetDateTime::now_utc() - kept <= time::Duration::hours(4),
        "{kept}"
    );
    assert!(app.db.record_delete_attempt(&dp).await.unwrap());
    assert_eq!(since().await, Some(kept));
    // Leave nothing due behind.
    assert!(app.db.finish_deleting(&dp).await.unwrap());
}

/// A direct connection, for rows an older version would have written.
async fn raw_sql(url: &str, sql: &str, params: &[&(dyn tokio_postgres::types::ToSql + Sync)]) {
    let (client, conn) = tokio_postgres::connect(url, tokio_postgres::NoTls)
        .await
        .unwrap();
    tokio::spawn(async move {
        if let Err(e) = conn.await {
            eprintln!("raw connection error: {e}");
        }
    });
    client
        .execute(sql, params)
        .await
        .unwrap_or_else(|e| panic!("{sql}: {e}"));
}

#[tokio::test]
async fn two_starts_at_once_make_one_cluster_through_the_api() {
    let cluster = Arc::new(DeletingCluster::default());
    let Some((_, r)) = deleting_app(cluster.clone(), None).await else {
        return;
    };
    let ada = sign_in(&r, &person()).await;
    let at = ada["access_token"].as_str().unwrap().to_string();
    let (_, o, _) = call(
        &r,
        "POST",
        "/v1/orgs",
        Some(&at),
        Some(json!({"name": "RaceApi"})),
    )
    .await;
    let org = o["id"].as_str().unwrap().to_string();
    let path = format!("/v1/orgs/{org}/data-planes");
    let (a, b) = tokio::join!(
        call(
            &r,
            "POST",
            &path,
            Some(&at),
            Some(json!({"name": "one", "region": "cluster"}))
        ),
        call(
            &r,
            "POST",
            &path,
            Some(&at),
            Some(json!({"name": "two", "region": "cluster"}))
        ),
    );
    let mut codes: Vec<u16> = vec![a.0.as_u16(), b.0.as_u16()];
    codes.sort_unstable();
    assert_eq!(codes, vec![201, 409]);
    for _ in 0..200 {
        if cluster.provisions.load(Ordering::SeqCst) == 1 {
            break;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    assert_eq!(cluster.provisions.load(Ordering::SeqCst), 1);
    let rows = cluster_status(&r, &at, &org).await;
    assert_eq!(rows.len(), 1);
}

#[tokio::test]
async fn two_start_again_clicks_make_one_cluster() {
    let cluster = Arc::new(DeletingCluster::default());
    let Some((app, r)) = deleting_app(cluster.clone(), None).await else {
        return;
    };
    let who = person();
    let (session, _) = browser_sign_in(&r, &who, &[]).await;
    let cookies = [session];
    let (_, to) = browser_form(&r, "/orgs", &cookies, "name=RaceAgain").await;
    assert!(to.unwrap().starts_with("/?org="));
    let ada = sign_in(&r, &who).await;
    let at = ada["access_token"].as_str().unwrap().to_string();
    let (_, me, _) = call(&r, "GET", "/v1/me", Some(&at), None).await;
    let org = me["orgs"][0]["id"].as_str().unwrap().to_string();
    let (dp, _) = make_cluster(&r, &at, &org, "old").await;
    app.db.begin_deleting(&dp).await.unwrap();
    let (a, b) = tokio::join!(
        browser_post(&r, "/start-again", &cookies, Some(URL)),
        browser_post(&r, "/start-again", &cookies, Some(URL)),
    );
    assert_eq!(a.0, StatusCode::SEE_OTHER);
    assert_eq!(b.0, StatusCode::SEE_OTHER);
    let mut made = 0;
    for _ in 0..200 {
        if cluster.provisions.load(Ordering::SeqCst) >= 2 {
            made = 1;
            break;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    assert_eq!(made, 1, "exactly one new Cluster was made");
    tokio::time::sleep(Duration::from_millis(100)).await;
    assert_eq!(cluster.provisions.load(Ordering::SeqCst), 2);
}

#[tokio::test]
async fn creating_and_deleting_an_org_at_once_never_provisions_without_a_row() {
    let cluster = Arc::new(DeletingCluster::default());
    let Some((app, r)) = deleting_app(cluster.clone(), None).await else {
        return;
    };
    let _guard = ORG_DELETION.lock().await;
    let url = std::env::var("QUARK_CONTROL_TEST_DATABASE_URL").unwrap();
    for _ in 0..3 {
        let before = cluster.provisions.load(Ordering::SeqCst);
        let provisioned_before = cluster.provisioned.lock().unwrap().len();
        let ada = sign_in(&r, &person()).await;
        let at = ada["access_token"].as_str().unwrap().to_string();
        let (_, o, _) = call(
            &r,
            "POST",
            "/v1/orgs",
            Some(&at),
            Some(json!({"name": "RaceOrg"})),
        )
        .await;
        let org = o["id"].as_str().unwrap().to_string();
        // Hold the org row with FOR KEY SHARE from a second
        // connection: an insert's foreign key check passes while the
        // org's DELETE waits, which is exactly the gap that code
        // without the row lock leaves open.
        let (holder, conn) = tokio_postgres::connect(&url, tokio_postgres::NoTls)
            .await
            .unwrap();
        tokio::spawn(async move {
            if let Err(e) = conn.await {
                eprintln!("raw connection error: {e}");
            }
        });
        holder.batch_execute("BEGIN").await.unwrap();
        holder
            .query_opt(
                "SELECT deleting_since FROM orgs WHERE id = $1 FOR KEY SHARE",
                &[&org],
            )
            .await
            .unwrap();
        let holder_pid: i32 = holder
            .query_one("SELECT pg_backend_pid()", &[])
            .await
            .unwrap()
            .get(0);
        let app2 = app.clone();
        let org2 = org.clone();
        let deleting = tokio::spawn(async move { app2.db.delete_org(&org2).await });
        // Wait until a backend is blocked by the holder, within 5 s.
        let mut blocked = false;
        for _ in 0..250 {
            blocked = holder
                .query_opt(
                    "SELECT 1 FROM pg_stat_activity WHERE pid <> $1
                      AND $1 = ANY(pg_blocking_pids(pid))",
                    &[&holder_pid],
                )
                .await
                .unwrap()
                .is_some();
            if blocked {
                break;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        assert!(
            blocked,
            "delete_org was not blocked by the holder within 5 s"
        );
        let planes = format!("/v1/orgs/{org}/data-planes");
        let creating = tokio::spawn({
            let r = r.clone();
            let at = at.clone();
            let planes = planes.clone();
            async move {
                call(
                    &r,
                    "POST",
                    &planes,
                    Some(&at),
                    Some(json!({"name": "one", "region": "cluster"})),
                )
                .await
            }
        });
        // Give the create up to 1 s to finish while the delete waits.
        for _ in 0..50 {
            if creating.is_finished() {
                break;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        holder.batch_execute("COMMIT").await.unwrap();
        drop(holder);
        let created = creating.await.unwrap();
        let _deleted = deleting.await.unwrap().unwrap();
        // Wait for any provision the create started.
        for _ in 0..100 {
            if cluster.provisions.load(Ordering::SeqCst) > before {
                break;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        let made = cluster.provisions.load(Ordering::SeqCst) - before;
        if created.0 == StatusCode::CREATED {
            assert_eq!(made, 1, "a created Cluster is provisioned once");
        } else {
            assert_eq!(made, 0, "no provision without a row");
        }
        // Every provisioned Cluster either still has a row, or the
        // gateway was asked to delete it: never a provision with
        // neither.
        let provisioned: Vec<String> =
            cluster.provisioned.lock().unwrap()[provisioned_before..].to_vec();
        for id in &provisioned {
            assert!(
                app.db.data_plane(id).await.unwrap().is_some()
                    || cluster.deletes.lock().unwrap().contains(id),
                "provisioned {id} has no row and was never asked to be deleted"
            );
        }
    }
}

#[tokio::test]
async fn two_rounds_at_once_ask_the_gateway_once() {
    let cluster = Arc::new(DeletingCluster::default());
    let Some((app, r)) = deleting_app(cluster.clone(), None).await else {
        return;
    };
    let _guard = ORG_DELETION.lock().await;
    let ada = sign_in(&r, &person()).await;
    let at = ada["access_token"].as_str().unwrap().to_string();
    let (_, o, _) = call(
        &r,
        "POST",
        "/v1/orgs",
        Some(&at),
        Some(json!({"name": "ClaimOrg"})),
    )
    .await;
    let org = o["id"].as_str().unwrap().to_string();
    let (dp, _) = make_cluster(&r, &at, &org, "one").await;
    app.db.begin_deleting(&dp).await.unwrap();
    cluster.set(&dp, "hang");
    let url = std::env::var("QUARK_CONTROL_TEST_DATABASE_URL").unwrap();
    raw_sql(
        &url,
        "UPDATE data_planes SET last_delete_attempt_at = now() - interval '10 minutes' WHERE id = $1",
        &[&dp],
    )
    .await;
    let row = app.db.data_plane(&dp).await.unwrap().unwrap();
    let app2 = app.clone();
    let row2 = row.clone();
    let first = tokio::spawn(async move {
        quark_control::deletions::retry_if_due(&app2, &row2, OffsetDateTime::now_utc()).await
    });
    for _ in 0..100 {
        if !cluster.deletes.lock().unwrap().is_empty() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    assert_eq!(cluster.deletes.lock().unwrap().len(), 1);
    // The second finds the claim, and asks nothing.
    assert!(
        !quark_control::deletions::retry_if_due(&app, &row, OffsetDateTime::now_utc())
            .await
            .unwrap()
    );
    assert_eq!(cluster.deletes.lock().unwrap().len(), 1);
    cluster.gate.notify_one();
    assert!(first.await.unwrap().unwrap());
}

#[tokio::test]
async fn try_again_during_an_ask_does_not_count_as_a_try() {
    let admin = person();
    let cluster = Arc::new(DeletingCluster::default());
    let Some((app, r)) = deleting_app(cluster.clone(), Some(&admin)).await else {
        return;
    };
    let _guard = ORG_DELETION.lock().await;
    let ada = sign_in(&r, &person()).await;
    let at = ada["access_token"].as_str().unwrap().to_string();
    let (_, o, _) = call(
        &r,
        "POST",
        "/v1/orgs",
        Some(&at),
        Some(json!({"name": "ClaimTry"})),
    )
    .await;
    let org = o["id"].as_str().unwrap().to_string();
    let (dp, _) = make_cluster(&r, &at, &org, "one").await;
    app.db.begin_deleting(&dp).await.unwrap();
    cluster.set(&dp, "hang");
    let app2 = app.clone();
    let dp2 = dp.clone();
    let first =
        tokio::spawn(
            async move { quark_control::deletions::ask_gateway(&app2, &dp2, false).await },
        );
    for _ in 0..100 {
        if !cluster.deletes.lock().unwrap().is_empty() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    assert_eq!(cluster.deletes.lock().unwrap().len(), 1);
    // A person tries again while the first ask runs: unfinished, and
    // nothing was counted.
    let (s, v, _) = call(
        &r,
        "DELETE",
        &format!("/v1/orgs/{org}/data-planes/{dp}"),
        Some(&at),
        None,
    )
    .await;
    assert_eq!(
        (s, v["error"]["code"].as_str()),
        (StatusCode::BAD_GATEWAY, Some("delete_unfinished")),
        "{v}"
    );
    assert_eq!(
        app.db
            .data_plane(&dp)
            .await
            .unwrap()
            .unwrap()
            .delete_attempts,
        0
    );
    let a = sign_in(&r, &admin).await;
    let admin_at = a["access_token"].as_str().unwrap().to_string();
    let (s, v, _) = call(
        &r,
        "POST",
        &format!("/v1/orgs/{org}/data-planes/{dp}/remove"),
        Some(&admin_at),
        Some(json!({"confirm_id": dp})),
    )
    .await;
    assert_eq!(
        (s, v["error"]["code"].as_str()),
        (StatusCode::CONFLICT, Some("delete_not_attempted")),
        "{v}"
    );
    cluster.gate.notify_one();
    assert!(matches!(
        first.await.unwrap(),
        Ok(quark_control::deletions::AskOutcome::Gone)
    ));
}

#[tokio::test]
async fn busy_does_not_count_as_a_failed_try() {
    let cluster = Arc::new(DeletingCluster::default());
    let Some((app, r)) = deleting_app(cluster.clone(), None).await else {
        return;
    };
    let _guard = ORG_DELETION.lock().await;
    let ada = sign_in(&r, &person()).await;
    let at = ada["access_token"].as_str().unwrap().to_string();
    let (_, o, _) = call(
        &r,
        "POST",
        "/v1/orgs",
        Some(&at),
        Some(json!({"name": "BusyOrg"})),
    )
    .await;
    let org = o["id"].as_str().unwrap().to_string();
    let (dp, _) = make_cluster(&r, &at, &org, "one").await;
    cluster.set(&dp, "busy");
    assert_eq!(
        call(
            &r,
            "DELETE",
            &format!("/v1/orgs/{org}/data-planes/{dp}"),
            Some(&at),
            None
        )
        .await
        .0,
        StatusCode::BAD_GATEWAY
    );
    let row = app.db.data_plane(&dp).await.unwrap().unwrap();
    assert_eq!(row.delete_attempts, 0);
    assert!(row.last_delete_attempt_at.is_some());
    assert_eq!(row.status, "deleting");
    cluster.set(&dp, "ok");
    assert_eq!(
        call(
            &r,
            "DELETE",
            &format!("/v1/orgs/{org}/data-planes/{dp}"),
            Some(&at),
            None
        )
        .await
        .0,
        StatusCode::NO_CONTENT
    );
}

#[tokio::test]
async fn a_claim_that_has_passed_is_taken_over() {
    let Ok(url) = std::env::var("QUARK_CONTROL_TEST_DATABASE_URL") else {
        return;
    };
    let _guard = ORG_DELETION.lock().await;
    let cluster = Arc::new(DeletingCluster::default());
    let Some((app, r)) = deleting_app(cluster.clone(), None).await else {
        return;
    };
    let ada = sign_in(&r, &person()).await;
    let at = ada["access_token"].as_str().unwrap().to_string();
    let (_, o, _) = call(
        &r,
        "POST",
        "/v1/orgs",
        Some(&at),
        Some(json!({"name": "ClaimPast"})),
    )
    .await;
    let org = o["id"].as_str().unwrap().to_string();
    let (dp, _) = make_cluster(&r, &at, &org, "one").await;
    app.db.begin_deleting(&dp).await.unwrap();
    assert!(app.db.claim_delete(&dp, false).await.unwrap());
    assert!(!app.db.claim_delete(&dp, false).await.unwrap());
    // The claim has passed: it can be taken over.
    raw_sql(
        &url,
        "UPDATE data_planes SET delete_claimed_until = now() - interval '1 second' WHERE id = $1",
        &[&dp],
    )
    .await;
    assert!(app.db.claim_delete(&dp, false).await.unwrap());
}

#[tokio::test]
async fn a_cluster_made_after_the_mark_releases_the_organisation() {
    let Ok(url) = std::env::var("QUARK_CONTROL_TEST_DATABASE_URL") else {
        return;
    };
    let _guard = ORG_DELETION.lock().await;
    let cluster = Arc::new(DeletingCluster::default());
    let Some((app, r)) = deleting_app(cluster.clone(), None).await else {
        return;
    };
    let ada = sign_in(&r, &person()).await;
    let at = ada["access_token"].as_str().unwrap().to_string();
    let (_, o, _) = call(
        &r,
        "POST",
        "/v1/orgs",
        Some(&at),
        Some(json!({"name": "SupersededOrg"})),
    )
    .await;
    let org = o["id"].as_str().unwrap().to_string();
    let (dp, _) = make_cluster(&r, &at, &org, "one").await;
    app.db.mark_org_deleting(&org).await.unwrap();
    raw_sql(
        &url,
        "UPDATE orgs SET deleting_since = now() - interval '1 hour' WHERE id = $1",
        &[&org],
    )
    .await;
    // As an older version would: a newer Cluster, active, made after
    // the mark.
    raw_sql(
        &url,
        "INSERT INTO data_planes (id, org_id, name, region, status, created_at)
         VALUES ('dp_newer', $1, 'newer', 'cluster', 'active', now())",
        &[&org],
    )
    .await;
    // The round clears the mark, leaves the organisation and its
    // newer Cluster alone, and does not ask for the old one either:
    // it is still live, so nothing is finished yet.
    quark_control::deletions::finish_deleting_orgs(&app)
        .await
        .unwrap();
    assert!(!app.db.org_deleting(&org).await.unwrap());
    assert_eq!(
        call(
            &r,
            "GET",
            &format!("/v1/orgs/{org}/members"),
            Some(&at),
            None
        )
        .await
        .0,
        StatusCode::OK
    );
    let newer = app.db.data_plane("dp_newer").await.unwrap().unwrap();
    assert_eq!(newer.status, "active");
    let old = app.db.data_plane(&dp).await.unwrap().unwrap();
    assert_eq!(old.status, "pending");
    // A new confirmed deletion deletes it as usual.
    assert_eq!(
        call(
            &r,
            "DELETE",
            &format!("/v1/orgs/{org}"),
            Some(&at),
            Some(json!({"confirm_name": "SupersededOrg"}))
        )
        .await
        .0,
        StatusCode::NO_CONTENT
    );
    let _ = dp;
}

#[tokio::test]
async fn a_new_confirmed_deletion_remarks_an_org_marked_before_a_cluster() {
    let Ok(url) = std::env::var("QUARK_CONTROL_TEST_DATABASE_URL") else {
        return;
    };
    let _guard = ORG_DELETION.lock().await;
    let cluster = Arc::new(DeletingCluster::default());
    let Some((app, r)) = deleting_app(cluster.clone(), None).await else {
        return;
    };
    let ada = sign_in(&r, &person()).await;
    let at = ada["access_token"].as_str().unwrap().to_string();
    let (_, o, _) = call(
        &r,
        "POST",
        "/v1/orgs",
        Some(&at),
        Some(json!({"name": "RemarkedOrg"})),
    )
    .await;
    let org = o["id"].as_str().unwrap().to_string();
    let (dp, _) = make_cluster(&r, &at, &org, "one").await;
    // Marked long ago, then a Cluster made after that mark.
    app.db.mark_org_deleting(&org).await.unwrap();
    raw_sql(
        &url,
        "UPDATE orgs SET deleting_since = now() - interval '1 hour' WHERE id = $1",
        &[&org],
    )
    .await;
    let newer_id = format!("dp_remark_{}", N.fetch_add(1, Ordering::SeqCst));
    raw_sql(
        &url,
        "INSERT INTO data_planes (id, org_id, name, region, status, created_at)
          VALUES ($1, $2, 'newer', 'cluster', 'pending', now())",
        &[&newer_id, &org],
    )
    .await;
    // The new confirmed deletion writes the mark again, after the
    // Cluster: make it stop at the gateway, so the mark can be seen.
    cluster.set(&newer_id, "failed");
    assert_eq!(
        call(
            &r,
            "DELETE",
            &format!("/v1/orgs/{org}"),
            Some(&at),
            Some(json!({"confirm_name": "RemarkedOrg"}))
        )
        .await
        .0,
        StatusCode::BAD_GATEWAY
    );
    let (client, conn) = tokio_postgres::connect(&url, tokio_postgres::NoTls)
        .await
        .unwrap();
    tokio::spawn(async move {
        if let Err(e) = conn.await {
            eprintln!("raw connection error: {e}");
        }
    });
    let marked_after: OffsetDateTime = client
        .query_one(
            "SELECT o.deleting_since FROM orgs o JOIN data_planes d ON d.org_id = o.id
              WHERE o.id = $1 AND d.id = $2",
            &[&org, &newer_id],
        )
        .await
        .unwrap()
        .get(0);
    let newer_created: OffsetDateTime = client
        .query_one(
            "SELECT created_at FROM data_planes WHERE id = $1",
            &[&newer_id],
        )
        .await
        .unwrap()
        .get(0);
    assert!(
        marked_after > newer_created,
        "the mark was not written again: {marked_after} <= {newer_created}"
    );
    drop(client);
    // Now the gateway confirms: the organisation and both Clusters go.
    cluster.set(&newer_id, "ok");
    assert_eq!(
        call(
            &r,
            "DELETE",
            &format!("/v1/orgs/{org}"),
            Some(&at),
            Some(json!({"confirm_name": "RemarkedOrg"}))
        )
        .await
        .0,
        StatusCode::NO_CONTENT
    );
    assert!(!app.db.org_exists(&org).await.unwrap());
    assert!(app.db.data_plane(&dp).await.unwrap().is_none());
    assert!(app.db.data_plane(&newer_id).await.unwrap().is_none());
}

#[tokio::test]
async fn the_sweep_leaves_clusters_alone_when_a_newer_cluster_exists() {
    let Ok(url) = std::env::var("QUARK_CONTROL_TEST_DATABASE_URL") else {
        return;
    };
    let _guard = ORG_DELETION.lock().await;
    let cluster = Arc::new(DeletingCluster::default());
    let Some((app, r)) = deleting_app(cluster.clone(), None).await else {
        return;
    };
    let ada = sign_in(&r, &person()).await;
    let at = ada["access_token"].as_str().unwrap().to_string();
    let (_, o, _) = call(
        &r,
        "POST",
        "/v1/orgs",
        Some(&at),
        Some(json!({"name": "SweepNewerOrg"})),
    )
    .await;
    let org = o["id"].as_str().unwrap().to_string();
    let n = N.fetch_add(1, Ordering::SeqCst);
    let old_id = format!("dp_sweep_old_{n}");
    let new_id = format!("dp_sweep_new_{n}");
    raw_sql(
        &url,
        "INSERT INTO data_planes (id, org_id, name, region, status, created_at)
          VALUES ($1, $2, 'old', 'cluster', 'pending', now() - interval '1 hour')",
        &[&old_id, &org],
    )
    .await;
    raw_sql(
        &url,
        "INSERT INTO data_planes (id, org_id, name, region, status, created_at)
          VALUES ($1, $2, 'new', 'cluster', 'pending', now())",
        &[&new_id, &org],
    )
    .await;
    // The mark sits between the two Clusters.
    app.db.mark_org_deleting(&org).await.unwrap();
    raw_sql(
        &url,
        "UPDATE orgs SET deleting_since = now() - interval '30 minutes' WHERE id = $1",
        &[&org],
    )
    .await;
    quark_control::deletions::sweep(&app, OffsetDateTime::now_utc())
        .await
        .unwrap();
    assert_eq!(
        app.db.data_plane(&old_id).await.unwrap().unwrap().status,
        "pending",
        "the old Cluster must not become deleting"
    );
    assert_eq!(
        app.db.data_plane(&new_id).await.unwrap().unwrap().status,
        "pending",
        "the newer Cluster must not become deleting"
    );
}

#[tokio::test]
async fn delete_one_of_a_gone_cluster_answers_gone_and_the_org_deletes() {
    let Ok(url) = std::env::var("QUARK_CONTROL_TEST_DATABASE_URL") else {
        return;
    };
    let _guard = ORG_DELETION.lock().await;
    let cluster = Arc::new(DeletingCluster::default());
    let Some((app, r)) = deleting_app(cluster.clone(), None).await else {
        return;
    };
    let ada = sign_in(&r, &person()).await;
    let at = ada["access_token"].as_str().unwrap().to_string();
    let (_, o, _) = call(
        &r,
        "POST",
        "/v1/orgs",
        Some(&at),
        Some(json!({"name": "GoneRowOrg"})),
    )
    .await;
    let org = o["id"].as_str().unwrap().to_string();
    let (dp, _) = make_cluster(&r, &at, &org, "one").await;
    let row = app.db.data_plane(&dp).await.unwrap().unwrap();
    raw_sql(&url, "DELETE FROM data_planes WHERE id = $1", &[&dp]).await;
    assert!(matches!(
        quark_control::deletions::delete_one(&app, &row)
            .await
            .unwrap(),
        quark_control::deletions::AskOutcome::Gone
    ));
    assert_eq!(
        call(
            &r,
            "DELETE",
            &format!("/v1/orgs/{org}"),
            Some(&at),
            Some(json!({"confirm_name": "GoneRowOrg"}))
        )
        .await
        .0,
        StatusCode::NO_CONTENT
    );
    assert!(!app.db.org_exists(&org).await.unwrap());
}

#[tokio::test]
async fn deleting_an_org_the_round_already_finished_answers_204() {
    let cluster = Arc::new(DeletingCluster::default());
    let Some((app, r)) = deleting_app(cluster.clone(), None).await else {
        return;
    };
    let _guard = ORG_DELETION.lock().await;
    let ada = sign_in(&r, &person()).await;
    let at = ada["access_token"].as_str().unwrap().to_string();
    let (_, o, _) = call(
        &r,
        "POST",
        "/v1/orgs",
        Some(&at),
        Some(json!({"name": "AlreadyGone"})),
    )
    .await;
    let org = o["id"].as_str().unwrap().to_string();
    let (dp, _) = make_cluster(&r, &at, &org, "one").await;
    cluster.set(&dp, "failed");
    assert_eq!(
        call(
            &r,
            "DELETE",
            &format!("/v1/orgs/{org}"),
            Some(&at),
            Some(json!({"confirm_name": "AlreadyGone"}))
        )
        .await
        .0,
        StatusCode::BAD_GATEWAY
    );
    // The round finishes it first: the Cluster goes, then the org.
    cluster.set(&dp, "ok");
    assert_eq!(
        call(
            &r,
            "DELETE",
            &format!("/v1/orgs/{org}/data-planes/{dp}"),
            Some(&at),
            None
        )
        .await
        .0,
        StatusCode::NO_CONTENT
    );
    assert_eq!(
        app.db.delete_org(&org).await.unwrap(),
        quark_control::db::OrgUpdate::Done,
        "delete_org finishes it once the Cluster is gone"
    );
    assert_eq!(
        call(
            &r,
            "DELETE",
            &format!("/v1/orgs/{org}"),
            Some(&at),
            Some(json!({"confirm_name": "AlreadyGone"}))
        )
        .await
        .0,
        StatusCode::NO_CONTENT,
        "the deletion worked, so the owner hears 204, not 404"
    );
}

#[tokio::test]
async fn removing_a_member_releases_a_deleting_cluster_too() {
    let cluster = Arc::new(DeletingCluster::default());
    let Some((_, r)) = deleting_app(cluster.clone(), None).await else {
        return;
    };
    let _guard = ORG_DELETION.lock().await;
    let ada = sign_in(&r, &person()).await;
    let at = ada["access_token"].as_str().unwrap().to_string();
    let (_, o, _) = call(
        &r,
        "POST",
        "/v1/orgs",
        Some(&at),
        Some(json!({"name": "ReleaseOrg"})),
    )
    .await;
    let org = o["id"].as_str().unwrap().to_string();
    let (_, inv, _) = call(
        &r,
        "POST",
        &format!("/v1/orgs/{org}/invitations"),
        Some(&at),
        Some(json!({"role": "member"})),
    )
    .await;
    let bob = sign_in(&r, &person()).await;
    let bt = bob["access_token"].as_str().unwrap().to_string();
    let bob_id = call(&r, "GET", "/v1/me", Some(&bt), None).await.1["user"]["id"]
        .as_str()
        .unwrap()
        .to_string();
    assert_eq!(
        call(
            &r,
            "POST",
            "/v1/invitations/accept",
            Some(&bt),
            Some(json!({"code": inv["code"]}))
        )
        .await
        .0,
        StatusCode::OK
    );
    let (dp, _) = make_cluster(&r, &bt, &org, "one").await;
    cluster.set(&dp, "failed");
    assert_eq!(
        call(
            &r,
            "DELETE",
            &format!("/v1/orgs/{org}/data-planes/{dp}"),
            Some(&bt),
            None
        )
        .await
        .0,
        StatusCode::BAD_GATEWAY
    );
    assert_eq!(
        call(
            &r,
            "DELETE",
            &format!("/v1/orgs/{org}/members/{bob_id}"),
            Some(&at),
            None
        )
        .await
        .0,
        StatusCode::NO_CONTENT
    );
    assert!(
        cluster
            .released
            .lock()
            .unwrap()
            .iter()
            .any(|(user, ids)| user == &bob_id && ids.contains(&dp)),
        "the deleting Cluster's sign-ins were released"
    );
    assert!(
        cluster
            .acts
            .lock()
            .unwrap()
            .iter()
            .any(|(id, action)| id == &dp && action == "suspend"),
        "the deleting Cluster was stopped"
    );
}

#[tokio::test]
async fn the_sweep_keeps_orgs_with_a_deleted_cluster_made_after_the_mark() {
    let Ok(url) = std::env::var("QUARK_CONTROL_TEST_DATABASE_URL") else {
        return;
    };
    let _guard = ORG_DELETION.lock().await;
    let cluster = Arc::new(DeletingCluster::default());
    let Some((app, r)) = deleting_app(cluster.clone(), None).await else {
        return;
    };
    let ada = sign_in(&r, &person()).await;
    let at = ada["access_token"].as_str().unwrap().to_string();
    let n = N.fetch_add(1, Ordering::SeqCst);
    // (a) An older pending Cluster, and a deleted one made after the mark.
    let (_, o, _) = call(
        &r,
        "POST",
        "/v1/orgs",
        Some(&at),
        Some(json!({"name": "SweepDeletedNewerA"})),
    )
    .await;
    let org_a = o["id"].as_str().unwrap().to_string();
    let a_old = format!("dp_sweepdel_a_old_{n}");
    let a_new = format!("dp_sweepdel_a_new_{n}");
    raw_sql(
        &url,
        "INSERT INTO data_planes (id, org_id, name, region, status, created_at)
          VALUES ($1, $2, 'old', 'cluster', 'pending', now() - interval '1 hour')",
        &[&a_old, &org_a],
    )
    .await;
    raw_sql(
        &url,
        "INSERT INTO data_planes (id, org_id, name, region, status, created_at)
          VALUES ($1, $2, 'new', 'cluster', 'deleted', now())",
        &[&a_new, &org_a],
    )
    .await;
    app.db.mark_org_deleting(&org_a).await.unwrap();
    raw_sql(
        &url,
        "UPDATE orgs SET deleting_since = now() - interval '30 minutes' WHERE id = $1",
        &[&org_a],
    )
    .await;
    // (b) Both Clusters deleted, the newer one made after the mark.
    let (_, o, _) = call(
        &r,
        "POST",
        "/v1/orgs",
        Some(&at),
        Some(json!({"name": "SweepDeletedNewerB"})),
    )
    .await;
    let org_b = o["id"].as_str().unwrap().to_string();
    let b_old = format!("dp_sweepdel_b_old_{n}");
    let b_new = format!("dp_sweepdel_b_new_{n}");
    raw_sql(
        &url,
        "INSERT INTO data_planes (id, org_id, name, region, status, created_at)
          VALUES ($1, $2, 'old', 'cluster', 'deleted', now() - interval '1 hour')",
        &[&b_old, &org_b],
    )
    .await;
    raw_sql(
        &url,
        "INSERT INTO data_planes (id, org_id, name, region, status, created_at)
          VALUES ($1, $2, 'new', 'cluster', 'deleted', now())",
        &[&b_new, &org_b],
    )
    .await;
    app.db.mark_org_deleting(&org_b).await.unwrap();
    raw_sql(
        &url,
        "UPDATE orgs SET deleting_since = now() - interval '30 minutes' WHERE id = $1",
        &[&org_b],
    )
    .await;
    quark_control::deletions::sweep(&app, OffsetDateTime::now_utc())
        .await
        .unwrap();
    // (b) The organisation stays, and its mark is cleared.
    assert!(app.db.org_exists(&org_b).await.unwrap());
    assert!(!app.db.org_deleting(&org_b).await.unwrap());
    // (a) The older Cluster stays pending, the organisation stays,
    // and its mark is cleared.
    assert_eq!(
        app.db.data_plane(&a_old).await.unwrap().unwrap().status,
        "pending",
        "the older Cluster must not become deleting"
    );
    assert!(app.db.org_exists(&org_a).await.unwrap());
    assert!(!app.db.org_deleting(&org_a).await.unwrap());
}

#[tokio::test]
async fn a_failed_cluster_refuses_a_second_one_until_start_again() {
    let cluster = Arc::new(DeletingCluster::default());
    let Some((app, r)) = deleting_app(cluster.clone(), None).await else {
        return;
    };
    let _guard = ORG_DELETION.lock().await;
    let who = person();
    let (session, _) = browser_sign_in(&r, &who, &[]).await;
    let cookies = [session];
    let (_, to) = browser_form(&r, "/orgs", &cookies, "name=FailedRefuses").await;
    assert!(to.unwrap().starts_with("/?org="));
    let ada = sign_in(&r, &who).await;
    let at = ada["access_token"].as_str().unwrap().to_string();
    let (_, me, _) = call(&r, "GET", "/v1/me", Some(&at), None).await;
    let org = me["orgs"][0]["id"].as_str().unwrap().to_string();
    let (dp, _) = make_cluster(&r, &at, &org, "one").await;
    for _ in 0..200 {
        if cluster.provisions.load(Ordering::SeqCst) >= 1 {
            break;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    assert_eq!(cluster.provisions.load(Ordering::SeqCst), 1);
    assert!(app.db.fail_data_plane(&dp).await.unwrap());
    assert_eq!(
        app.db.data_plane(&dp).await.unwrap().unwrap().status,
        "failed"
    );
    // A direct POST is refused: no second row, no provision.
    let (s, v, _) = call(
        &r,
        "POST",
        &format!("/v1/orgs/{org}/data-planes"),
        Some(&at),
        Some(json!({"name": "two", "region": "cluster"})),
    )
    .await;
    assert_eq!(s, StatusCode::CONFLICT, "{v}");
    assert_eq!(v["error"]["code"], "has_runtime", "{v}");
    assert_eq!(cluster.provisions.load(Ordering::SeqCst), 1);
    assert_eq!(cluster_status(&r, &at, &org).await.len(), 1);
    // Start again marks the failed one deleting first, then makes
    // exactly one new Cluster.
    let (s, _, _) = browser_post(&r, "/start-again", &cookies, Some(URL)).await;
    assert_eq!(s, StatusCode::SEE_OTHER);
    for _ in 0..200 {
        if cluster.provisions.load(Ordering::SeqCst) >= 2 {
            break;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    tokio::time::sleep(Duration::from_millis(100)).await;
    assert_eq!(cluster.provisions.load(Ordering::SeqCst), 2);
}
