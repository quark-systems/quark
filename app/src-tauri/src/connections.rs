//! The connection list shared with QuarkBar (crates/quark-client `Store`):
//! `connections.json` in Application Support, no secrets in it. The webview
//! reads and writes it through these commands and hears `connections-changed`
//! when any app on this computer changes it.

use quark_client::store::ConnectionState;
use quark_client::{Connection, Store};
use tauri::{AppHandle, Emitter, Manager};

pub const CHANGED: &str = "connections-changed";

pub const SIGNIN_CHANGED: &str = "signin-changed";

/// A sign-in or pairing began, ended or was replaced. Carries only which
/// connection or Quark Cloud address it concerns, never a token or a name.
#[derive(serde::Serialize, Clone, PartialEq, Eq, Debug)]
pub struct SigninChanged {
    pub kind: String,
    pub control: Option<String>,
    pub address: Option<String>,
    /// The window that did the change, so it does not start again for its own event.
    pub source: Option<String>,
}

pub fn signin_changed(
    kind: &str,
    control: Option<&str>,
    address: Option<&str>,
    source: Option<&str>,
) -> SigninChanged {
    let norm = |v: Option<&str>| {
        v.map(str::trim)
            .filter(|s| !s.is_empty())
            .map(|s| s.trim_end_matches('/').to_string())
    };
    SigninChanged {
        kind: kind.to_string(),
        control: norm(control),
        address: norm(address),
        source: norm(source),
    }
}

pub fn emit_signin_changed(app: &AppHandle, payload: SigninChanged) {
    let _ = app.emit(SIGNIN_CHANGED, payload);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_signin_change_names_only_the_connection_it_concerns() {
        let p = signin_changed("cloud", Some("https://cloud.example/"), None, Some("main"));
        assert_eq!(
            p,
            SigninChanged {
                kind: "cloud".into(),
                control: Some("https://cloud.example".into()),
                address: None,
                source: Some("main".into()),
            }
        );
        let p = signin_changed("pairing", None, Some("https://box.example/"), None);
        assert_eq!(p.control, None);
        assert_eq!(p.address.as_deref(), Some("https://box.example"));
        let json =
            serde_json::to_value(signin_changed("cloud", Some("https://c"), None, None)).unwrap();
        assert_eq!(
            json.as_object().unwrap().keys().collect::<Vec<_>>(),
            vec!["address", "control", "kind", "source"]
        );
    }
}

/// Keeps the folder watcher alive for the app's lifetime.
pub struct Watch(#[allow(dead_code)] Option<notify::RecommendedWatcher>);

/// Watches the store's folder and tells every window when the list changes.
pub fn watch(app: &AppHandle) {
    use notify::{RecursiveMode, Watcher};
    let store = app.state::<Store>();
    let dir = store.dir().to_path_buf();
    let _ = std::fs::create_dir_all(&dir);
    let handle = app.clone();
    let watcher = notify::recommended_watcher(move |res: notify::Result<notify::Event>| {
        let Ok(ev) = res else { return };
        if ev.paths.iter().any(|p| {
            p.file_name()
                .is_some_and(|n| n == quark_client::store::FILE)
        }) {
            let _ = handle.emit(CHANGED, ());
        }
    })
    .and_then(|mut w| w.watch(&dir, RecursiveMode::NonRecursive).map(|_| w));
    if let Err(e) = &watcher {
        eprintln!("connections: not watching {}: {e}", dir.display());
    }
    app.manage(Watch(watcher.ok()));
}

#[tauri::command]
pub fn connections_list(store: tauri::State<'_, Store>) -> Result<Vec<Connection>, String> {
    store.list().map_err(|e| e.to_string())
}

#[tauri::command]
pub fn connections_upsert(
    store: tauri::State<'_, Store>,
    connection: Connection,
) -> Result<(), String> {
    store.upsert(connection).map_err(|e| e.to_string())
}

#[tauri::command]
pub fn connections_set_state(
    store: tauri::State<'_, Store>,
    id: String,
    state: ConnectionState,
) -> Result<bool, String> {
    store.set_state(&id, state).map_err(|e| e.to_string())
}

#[tauri::command]
pub fn connections_remove(store: tauri::State<'_, Store>, id: String) -> Result<bool, String> {
    store.remove(&id).map_err(|e| e.to_string())
}
