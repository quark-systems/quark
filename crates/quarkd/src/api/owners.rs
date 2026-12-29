//! A Project's accountable owner: the person its agents' commits are
//! authored and committed as. On a data plane, whoever creates a Project
//! owns it; anyone with the right may take it over. Off one there are no
//! owners, and commits carry the person's own git config.

use axum::extract::{Path, State};
use axum::http::StatusCode;
use axum::{Extension, Json};
use quark_auth::Claims;
use quark_systems::ErrorBody;

use super::{db, ApiError, AppState};
use crate::store::ProjectOwner;

/// The owner a signed-in caller would be: `None` without a token
/// that stands for a person (a node or core token never becomes an
/// owner). A Quark Cloud caller keeps the Quark Cloud owner, which
/// runs the work. A person proven by OIDC or by the gateway's note
/// (the `Person` the hosted gates put in) becomes an accountable-only
/// owner through [`ProjectOwner::from_person`]: no sign-in, commit
/// author, tracker line or permission follows from it. A declared
/// person, or no proven person at all, makes no owner.
pub(super) fn caller_as_owner(
    claims: Option<&Claims>,
    person: Option<&crate::person::Person>,
) -> Option<ProjectOwner> {
    if let Some(c) = claims {
        let cloud = crate::person::Person::from_claims(c)?;
        let Some((id, login)) = c.github_account() else {
            return Some(ProjectOwner::without_github(
                &cloud.issuer,
                &cloud.subject,
                cloud.name.as_deref().unwrap_or(&cloud.subject),
            ));
        };
        return Some(ProjectOwner::from_github(
            &cloud.issuer,
            &cloud.subject,
            cloud.name.as_deref(),
            id,
            login,
        ));
    }
    match person {
        Some(p)
            if matches!(
                p.proof,
                crate::person::Proof::Oidc | crate::person::Proof::Gateway
            ) =>
        {
            Some(ProjectOwner::from_person(p))
        }
        _ => None,
    }
}

/// The Project's owner; 404 when it has none. An owner who was
/// proven by OIDC, by the gateway's note or as a declared person is
/// handed out with the opaque person id and a cleaned name instead
/// of their `user_id` and `issuer`, which stay in the store: with
/// some providers the stored subject is an email address.
#[utoipa::path(
    get,
    path = "/v1/projects/{id}/owner",
    tag = "projects",
    params(("id" = String, Path)),
    responses((status = 200, body = ProjectOwner), (status = 404, body = ErrorBody))
)]
pub async fn get(
    State(state): State<AppState>,
    Path(id): Path<String>,
) -> Result<Json<ProjectOwner>, ApiError> {
    let owner = db(&state, move |s| {
        s.get_project(&id)?;
        s.public_project_owner(&id)
    })
    .await?;
    owner.map(Json).ok_or_else(ApiError::not_found)
}

/// Make the caller the Project's owner. Its coordinator and workers pick
/// the new identity up when they next start.
#[utoipa::path(
    put,
    path = "/v1/projects/{id}/owner",
    tag = "projects",
    params(("id" = String, Path)),
    responses(
        (status = 200, body = ProjectOwner),
        (status = 409, body = ErrorBody)
    )
)]
pub async fn put(
    State(state): State<AppState>,
    Path(id): Path<String>,
    claims: Option<Extension<Claims>>,
) -> Result<Json<ProjectOwner>, ApiError> {
    let Some(owner) = caller_as_owner(claims.as_deref(), None) else {
        return Err(ApiError::new(
            StatusCode::CONFLICT,
            "not_signed_in",
            "owning a Project takes a Quark Cloud sign-in",
        ));
    };
    let o = owner.clone();
    let changed_by = claims
        .as_deref()
        .and_then(crate::person::Person::from_claims);
    db(&state, move |s| {
        s.get_project(&id)?;
        s.set_project_owner_by(&id, &o, changed_by.as_ref())
    })
    .await?;
    Ok(Json(owner))
}

pub(super) fn router() -> axum::Router<AppState> {
    axum::Router::new().route("/v1/projects/{id}/owner", axum::routing::get(get).put(put))
}

#[derive(utoipa::OpenApi)]
#[openapi(paths(get, put))]
pub(super) struct Api;

#[cfg(test)]
mod tests {
    use super::*;

    fn claims(github: Option<&str>, name: Option<&str>) -> Claims {
        claims_of_kind("user", github, name)
    }

    fn claims_of_kind(kind: &str, github: Option<&str>, name: Option<&str>) -> Claims {
        serde_json::from_value(serde_json::json!({
            "iss": "cp", "sub": "usr_1", "aud": "dp", "iat": 0, "nbf": 0, "exp": 1,
            "jti": "j", "kind": kind, "org": "org_1", "role": "admin",
            "name": name, "github": github,
        }))
        .unwrap()
    }

    #[test]
    fn a_github_sign_in_owns_as_its_noreply_address() {
        let o = caller_as_owner(Some(&claims(Some("42:ada"), Some("Ada L"))), None).unwrap();
        assert_eq!(o.name, "Ada L");
        assert_eq!(o.email, "42+ada@users.noreply.github.com");
        assert_eq!(o.github, "ada");
        // No display name: the login.
        let o = caller_as_owner(Some(&claims(Some("42:ada"), None)), None).unwrap();
        assert_eq!(o.name, "ada");
        // No GitHub account (a test person): an owner with no commit identity.
        let o = caller_as_owner(Some(&claims(None, Some("Ada"))), None).unwrap();
        assert_eq!((o.user_id.as_str(), o.email.as_str()), ("usr_1", ""));
        // No token (a Mac): no owner.
        assert!(caller_as_owner(None, None).is_none());
    }

    #[test]
    fn node_and_core_tokens_never_become_an_owner() {
        for kind in ["node", "core"] {
            let c = claims_of_kind(kind, Some("42:ada"), Some("Ada L"));
            assert!(caller_as_owner(Some(&c), None).is_none(), "{kind} token");
        }
        // A user token still does, as before.
        assert!(caller_as_owner(Some(&claims(Some("42:ada"), Some("Ada L"))), None).is_some());
    }

    #[test]
    fn an_oidc_or_gateway_person_owns_accountably_only() {
        let oidc = crate::person::Person::from_oidc(
            "https://id.example".into(),
            "ada@example.com".into(),
            Some("Ada".into()),
            Some("ada@example.com".into()),
        )
        .unwrap();
        let o = caller_as_owner(None, Some(&oidc)).unwrap();
        assert_eq!(o.user_id, "ada@example.com");
        assert_eq!((o.proof.as_str(), o.runs_work), ("oidc", false));
        assert_eq!((o.email.as_str(), o.github.as_str()), ("", ""));
        assert_eq!(o.contact_email, "ada@example.com");
        let mut gc = claims_of_kind("gateway", None, Some("Ada"));
        gc.iss = "https://id.example/".into();
        gc.sub = "sub_9".into();
        let gateway = crate::person::Person::from_gateway(&gc).unwrap();
        let o = caller_as_owner(None, Some(&gateway)).unwrap();
        assert_eq!((o.proof.as_str(), o.runs_work), ("gateway", false));
        // A declared person is not proven: no owner.
        let declared =
            crate::person::Person::declared("urn:quark:instance:x".into(), "rand_1".into());
        assert!(caller_as_owner(None, Some(&declared)).is_none());
        // A Quark Cloud person in the Person slot alone (no claims) is
        // not turned into an accountable-only owner.
        let cloud = crate::person::Person::from_claims(&claims(None, Some("Ada"))).unwrap();
        assert!(caller_as_owner(None, Some(&cloud)).is_none());
    }
}
