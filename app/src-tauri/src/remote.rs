//! Quark Cloud from the desktop app: thin commands over `quark_client::Cloud`
//! (crates/quark-client), which QuarkBar's QuarkKit mirrors. Everything that
//! touches Quark Cloud runs here, not in the webview: sign-in needs a
//! loopback listener, Quark Cloud serves no CORS, and its refresh token
//! lives in the Keychain, shared with QuarkBar. The webview only ever holds
//! short-lived Cluster tokens.

use quark_client::{Cloud, DataPlaneEntry, DataPlaneToken};
use serde_json::Value;
use tauri::AppHandle;

pub fn cloud() -> Cloud {
    let store = quark_client::Store::open_default();
    let secrets = quark_client::default_secrets(store.dir(), cfg!(debug_assertions));
    Cloud::new(store, secrets, true)
}

#[tauri::command]
pub async fn remote_sign_in(
    app: AppHandle,
    cloud: tauri::State<'_, Cloud>,
    control: String,
) -> Result<Value, String> {
    use tauri_plugin_opener::OpenerExt;
    let device = quark_client::cloud::device_name("Quark app");
    cloud
        .sign_in(&control, &device, |url| {
            app.opener()
                .open_url(url, None::<&str>)
                .map_err(|e| e.to_string())
        })
        .await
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
    cloud: tauri::State<'_, Cloud>,
    control: String,
) -> Result<(), String> {
    cloud.sign_out(&control).await
}
