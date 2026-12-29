//! Quark Cloud from the desktop app: thin commands over `quark_client::Cloud`
//! (crates/quark-client), which QuarkBar's QuarkKit mirrors. Everything that
//! touches Quark Cloud runs here, not in the webview: sign-in needs a
//! loopback listener, Quark Cloud serves no CORS, and its refresh token
//! lives in the Keychain, shared with QuarkBar. The webview only ever holds
//! short-lived Cluster tokens.

use crate::connections::{emit_signin_changed, signin_changed};
use quark_client::{Cloud, DataPlaneEntry, DataPlaneToken};
use serde_json::Value;
use tauri::{AppHandle, WebviewWindow};

pub fn cloud() -> Cloud {
    let store = quark_client::Store::open_default();
    let secrets = quark_client::default_secrets(store.dir(), cfg!(debug_assertions));
    Cloud::new(store, secrets, true)
}

#[tauri::command]
pub async fn remote_sign_in(
    window: WebviewWindow,
    app: AppHandle,
    cloud: tauri::State<'_, Cloud>,
    control: String,
) -> Result<Value, String> {
    use tauri_plugin_opener::OpenerExt;
    let device = quark_client::cloud::device_name("Quark app");
    let me = cloud
        .sign_in(&control, &device, |url| {
            app.opener()
                .open_url(url, None::<&str>)
                .map_err(|e| e.to_string())
        })
        .await?;
    emit_signin_changed(
        &app,
        signin_changed("cloud", Some(&control), None, Some(window.label())),
    );
    Ok(me)
}

#[tauri::command]
pub async fn remote_me(cloud: tauri::State<'_, Cloud>, control: String) -> Result<Value, String> {
    cloud.me(&control).await
}

#[tauri::command]
pub async fn remote_data_planes(
    cloud: tauri::State<'_, Cloud>,
    control: String,
) -> Result<Vec<DataPlaneEntry>, String> {
    cloud.data_planes(&control).await
}

#[tauri::command]
pub async fn remote_token(
    cloud: tauri::State<'_, Cloud>,
    control: String,
    data_plane: String,
    fresh: bool,
) -> Result<DataPlaneToken, String> {
    cloud.token(&control, &data_plane, fresh).await
}

#[tauri::command]
pub async fn remote_org_github(
    cloud: tauri::State<'_, Cloud>,
    control: String,
    org: String,
) -> Result<Value, String> {
    cloud.org_github(&control, &org).await
}

/// The console's calls to Quark Cloud's org API, with this shell's sign-in.
#[tauri::command]
pub async fn remote_cloud(
    cloud: tauri::State<'_, Cloud>,
    control: String,
    method: String,
    path: String,
    body: Option<Value>,
) -> Result<Value, String> {
    cloud.org_request(&control, &method, &path, body).await
}

#[tauri::command]
pub async fn remote_link_github(
    cloud: tauri::State<'_, Cloud>,
    control: String,
    org: String,
    installation: i64,
) -> Result<Value, String> {
    cloud.link_github(&control, &org, installation).await
}

#[tauri::command]
pub async fn remote_sign_out(
    window: WebviewWindow,
    app: AppHandle,
    cloud: tauri::State<'_, Cloud>,
    control: String,
) -> Result<(), String> {
    cloud.sign_out(&control).await?;
    emit_signin_changed(
        &app,
        signin_changed("cloud", Some(&control), None, Some(window.label())),
    );
    Ok(())
}

#[tauri::command]
pub async fn remote_device_lookup(
    cloud: tauri::State<'_, Cloud>,
    control: String,
    user_code: String,
) -> Result<Value, String> {
    cloud.device_lookup(&control, &user_code).await
}

#[tauri::command]
pub async fn remote_device_approve(
    cloud: tauri::State<'_, Cloud>,
    control: String,
    user_code: String,
) -> Result<Value, String> {
    cloud.device_approve(&control, &user_code).await
}

/// Sign-ins to a person's own Quark at its address, kept as the Cloud ones are.
pub struct Pairings {
    store: quark_client::Store,
    secrets: Box<dyn quark_client::Secrets>,
}

pub fn pairings() -> Pairings {
    let store = quark_client::Store::open_default();
    let secrets = quark_client::default_secrets(store.dir(), cfg!(debug_assertions));
    Pairings { store, secrets }
}

/// Trades a code from `quarkd pair` for this computer's sign-in to `address`.
#[tauri::command]
pub async fn pairing_pair(
    window: WebviewWindow,
    app: AppHandle,
    pairings: tauri::State<'_, Pairings>,
    address: String,
    code: String,
) -> Result<String, String> {
    let name = quark_client::cloud::device_name("Quark app");
    let token = quark_client::pairing::pair(
        &pairings.store,
        &*pairings.secrets,
        &address,
        &code,
        &name,
        "desktop",
    )
    .await?;
    emit_signin_changed(
        &app,
        signin_changed("pairing", None, Some(&address), Some(window.label())),
    );
    Ok(token)
}

/// This computer's token for `address`, or null when it hasn't signed in.
#[tauri::command]
pub async fn pairing_token(
    pairings: tauri::State<'_, Pairings>,
    address: String,
) -> Result<Option<String>, String> {
    quark_client::pairing::token(&*pairings.secrets, &address)
}

#[tauri::command]
pub async fn pairing_sign_out(
    window: WebviewWindow,
    app: AppHandle,
    pairings: tauri::State<'_, Pairings>,
    address: String,
) -> Result<(), String> {
    // Forget first, so every window hears at once; ending it at the Quark
    // can take as long as it takes to answer.
    let kept = quark_client::pairing::forget(&pairings.store, &*pairings.secrets, &address)?;
    emit_signin_changed(
        &app,
        signin_changed("pairing", None, Some(&address), Some(window.label())),
    );
    if let Some(token) = kept {
        quark_client::pairing::end_at_quark(&address, &token).await?;
    }
    Ok(())
}

/// `quark://device?control=…&code=…` (a device sign-in QR code): the script
/// that hands it to the page, which opens Quark Cloud's approve step. And
/// `quark://pair?address=…&code=…` (from `quarkd pair`), which opens Add
/// connection with both filled in; nothing is sent until the person says so.
pub fn device_link_script(url: &str) -> Option<String> {
    let u = url::Url::parse(url).ok()?;
    if u.scheme() != "quark" {
        return None;
    }
    let get = |k: &str| {
        u.query_pairs()
            .find(|(n, _)| n == k)
            .map(|(_, v)| v.into_owned())
    };
    let (event, detail) = match u.host_str()? {
        "device" => (
            "quark:device-code",
            serde_json::json!({"control": get("control")?, "code": get("code")?}),
        ),
        "pair" => (
            "quark:pair-code",
            serde_json::json!({"address": get("address")?, "code": get("code")?}),
        ),
        _ => return None,
    };
    // JSON is a JS literal, so the values cannot break out of it.
    Some(format!(
        "window.dispatchEvent(new CustomEvent('{event}', {{ detail: {detail} }}))"
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_device_link_becomes_a_page_event_with_escaped_values() {
        let s =
            device_link_script("quark://device?control=https%3A%2F%2Fcp.example&code=BCDF-GHJK")
                .unwrap();
        assert!(s.contains(r#""control":"https://cp.example""#), "{s}");
        assert!(s.contains(r#""code":"BCDF-GHJK""#));
        let evil = device_link_script("quark://device?control=x&code=%27%29%3Balert%281%29%2F%2F")
            .unwrap();
        assert!(evil.contains(r#""code":"');alert(1)//""#), "{evil}");
        let pair =
            device_link_script("quark://pair?address=https%3A%2F%2Fbox.example&code=BCDF-GHJK")
                .unwrap();
        assert!(pair.contains("quark:pair-code") && pair.contains("https://box.example"));
        assert!(device_link_script("quark://pair?code=x").is_none());
        assert!(device_link_script("quark://open/p/x").is_none());
        assert!(device_link_script("quark://device?code=x").is_none());
    }
}
