// The webview talks to quarkd directly over HTTP and WebSocket, so the Rust side only
// opens the window, the system folder dialog (for local paths on New project) and the save
// dialog for downloads (`save_download`). Two environment variables help automation and development:
// - QUARK_DAEMON points the app at a daemon other than http://127.0.0.1:7380.
// - QUARK_QUERY is appended to the page URL as-is (e.g. "renderer=webgl").
// - QUARK_GLASS=0 keeps the macOS window opaque.
// An installed app also opens its bundled QuarkBar (which runs quarkd) and offers updates
// (src/release.rs).
//
// `quark://open/<route>` links (from QuarkBar, notifications and widgets) bring the window
// forward on that route: <route> is the page's own hash route (src/nav.ts), e.g.
// `quark://open/t/<task id>`. macOS only delivers them to the bundled app, so the app also
// takes them, one per line, on the socket `link_socket` names: QuarkBar writes there first,
// which reaches a desktop app run with `npm run tauri dev` too.
//
// On macOS the window is translucent with a native blur behind it (an NSVisualEffectView
// through Tauri's window effects) and the title bar overlays the page; the page learns that
// from `glass=1&platform=macos` and paints its panels partly transparent. The approach is
// adapted from MonoCode (https://github.com/hardbeat920/monocode), MIT, Copyright (c) 2026 Nick.
use tauri::{AppHandle, Manager, WebviewUrl, WebviewWindowBuilder};

mod connections;
mod release;
mod remote;

/// Saves a file the page fetched (artifact and evidence downloads, issue 407). WKWebView
/// ignores `<a download>` and would show the bytes as text, so the page sends them here as
/// the raw request body with the suggested name in `x-quark-file-name` (percent-encoded), and
/// this asks where to save them with the system save dialog. The page names no path: only
/// the person's choice in the dialog decides where bytes land. False when cancelled.
#[tauri::command]
async fn save_download(app: AppHandle, request: tauri::ipc::Request<'_>) -> Result<bool, String> {
    use tauri_plugin_dialog::DialogExt;
    let tauri::ipc::InvokeBody::Raw(bytes) = request.body() else {
        return Err("expected the file's bytes".into());
    };
    let name = request
        .headers()
        .get("x-quark-file-name")
        .and_then(|v| v.to_str().ok())
        .map(file_name)
        .unwrap_or_else(|| "download".into());
    // Blocking is fine here: async commands run off the main thread.
    let Some(path) = app
        .dialog()
        .file()
        .set_file_name(&name)
        .blocking_save_file()
    else {
        return Ok(false);
    };
    let path = path.into_path().map_err(|e| e.to_string())?;
    std::fs::write(&path, bytes).map_err(|e| format!("Could not save {}: {e}", path.display()))?;
    Ok(true)
}

/// The suggested file name from its percent-encoded form: decoded, with anything that would
/// name a folder replaced, and never empty.
fn file_name(encoded: &str) -> String {
    let raw = encoded.as_bytes();
    let mut out = Vec::with_capacity(raw.len());
    let mut i = 0;
    while i < raw.len() {
        let hex = |b: u8| (b as char).to_digit(16);
        if raw[i] == b'%' && i + 2 < raw.len() {
            if let (Some(h), Some(l)) = (hex(raw[i + 1]), hex(raw[i + 2])) {
                out.push((h * 16 + l) as u8);
                i += 3;
                continue;
            }
        }
        out.push(raw[i]);
        i += 1;
    }
    let name: String = String::from_utf8_lossy(&out)
        .chars()
        .map(|c| {
            if matches!(c, '/' | '\\' | ':') || c.is_control() {
                '_'
            } else {
                c
            }
        })
        .collect();
    let name = name.trim();
    if name.is_empty() || name == "." || name == ".." {
        "download".into()
    } else {
        name.to_string()
    }
}

/// Query flags describing the window to the page.
fn shell_flags() -> Vec<String> {
    let mut flags = Vec::new();
    if cfg!(target_os = "macos") {
        flags.push("platform=macos".to_string());
        if glass_enabled() {
            flags.push("glass=1".to_string());
        }
    }
    flags
}

fn glass_enabled() -> bool {
    std::env::var("QUARK_GLASS").map_or(true, |v| v != "0")
}

fn page_path(shell: Vec<String>) -> String {
    let mut query: Vec<String> = shell;
    if let Ok(d) = std::env::var("QUARK_DAEMON") {
        if !d.is_empty() {
            query.push(format!("daemon={}", encode(&d)));
        }
    }
    if let Ok(q) = std::env::var("QUARK_QUERY") {
        if !q.is_empty() {
            query.push(q);
        }
    }
    if query.is_empty() {
        "index.html".to_string()
    } else {
        format!("index.html?{}", query.join("&"))
    }
}

/// Percent-encodes a query value.
fn encode(s: &str) -> String {
    s.bytes()
        .map(|b| match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'.' | b'_' | b'~' => {
                (b as char).to_string()
            }
            _ => format!("%{b:02X}"),
        })
        .collect()
}

/// The page hash a `quark://open/<route>` link names, e.g. `#/t/tsk_1`. Anything else, or
/// a route with characters a hash route never holds, names none.
fn link_hash(url: &str) -> Option<String> {
    let route = url.strip_prefix("quark://open")?;
    let route = route.strip_prefix('/').unwrap_or(route);
    let route = route.split(['?', '#']).next().unwrap_or("");
    let ok = route
        .bytes()
        .all(|b| b.is_ascii_alphanumeric() || b"/-_.~%".contains(&b));
    ok.then(|| format!("#/{route}"))
}

/// The connection a `quark://open/<route>?connection=<id>` link names (QuarkBar's
/// Quark Cloud items): it opens in a window of its own.
fn link_connection(url: &str) -> Option<String> {
    let u = url::Url::parse(url).ok()?;
    u.query_pairs()
        .find(|(k, _)| k == "connection")
        .map(|(_, v)| v.into_owned())
        .filter(|v| !v.is_empty())
}

/// Shows the main window on the route `url` names.
fn open_link(app: &AppHandle, url: &str) {
    let Some(window) = app.get_webview_window("main") else {
        return;
    };
    if let Some(script) = remote::device_link_script(url) {
        let _ = window.eval(script);
    } else if let (Some(id), Some(hash)) = (link_connection(url), link_hash(url)) {
        if let Err(e) = new_window(app, Some(&id), Some(&hash)) {
            eprintln!("could not open a link in its own window: {e}");
        }
        return;
    } else if let Some(hash) = link_hash(url) {
        // `link_hash` only lets through characters that need no escaping in a JS string.
        let _ = window.eval(format!("location.hash = '{hash}'"));
    } else {
        return;
    }
    let _ = window.unminimize();
    let _ = window.show();
    let _ = window.set_focus();
}

/// The socket QuarkBar sends links to: ~/Library/Application Support/Quark/desktop.sock,
/// as mac/Sources/QuarkMenuBar/Opener.swift expects.
#[cfg(unix)]
fn link_socket(home: &std::path::Path) -> std::path::PathBuf {
    home.join("Library/Application Support/Quark/desktop.sock")
}

/// Takes `quark://open/...` links, one per line, on `path` and hands each to `open`.
/// Replaces a socket left by an earlier run; gives up quietly when it cannot listen.
#[cfg(unix)]
fn serve_links(
    path: std::path::PathBuf,
    open: impl Fn(&str) + Send + 'static,
) -> std::io::Result<()> {
    use std::io::BufRead;
    use std::os::unix::net::UnixListener;
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir)?;
    }
    let _ = std::fs::remove_file(&path);
    let listener = UnixListener::bind(&path)?;
    std::thread::spawn(move || {
        for stream in listener.incoming().flatten() {
            for line in std::io::BufReader::new(stream)
                .lines()
                .map_while(Result::ok)
            {
                open(line.trim());
            }
        }
    });
    Ok(())
}

/// The menu item that opens Updates and checks: `#/updates/check`.
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
const CHECK_UPDATES: &str = "check-for-updates";

/// The standard macOS menu with Check for Updates… after About Quark. quarkd does the
/// checking (crates/quarkd/src/update.rs); the Updates screen shows what it found. Built
/// on every platform so CI checks it, but only macOS gets it: elsewhere it would add a
/// menu bar to the window.
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
fn app_menu(app: &AppHandle) -> tauri::Result<tauri::menu::Menu<tauri::Wry>> {
    use tauri::menu::{Menu, MenuItem};
    let menu = Menu::default(app)?;
    let first = menu.items()?.into_iter().next();
    if let Some(app_menu) = first.as_ref().and_then(|m| m.as_submenu()) {
        let check =
            MenuItem::with_id(app, CHECK_UPDATES, "Check for Updates…", true, None::<&str>)?;
        app_menu.insert(&check, 1)?;
    }
    Ok(menu)
}

/// Checks whether `bin` exists as an executable on `PATH`.
fn has_on_path(bin: &str) -> bool {
    let Some(path) = std::env::var_os("PATH") else {
        return false;
    };
    std::env::split_paths(&path)
        .map(|d| d.join(bin))
        .any(|p| p.is_file())
}

#[cfg(target_os = "macos")]
fn has_macos_app(bundle_name: &str) -> bool {
    if std::path::Path::new("/Applications")
        .join(bundle_name)
        .is_dir()
    {
        return true;
    }
    if let Some(home) = std::env::var_os("HOME") {
        if std::path::PathBuf::from(home)
            .join("Applications")
            .join(bundle_name)
            .is_dir()
        {
            return true;
        }
    }
    false
}

/// Lists desktop apps available on this machine for "Open in ...", in the app's order.
/// Add targets here, in `open_workspace_in_app` and in `DESKTOP_TARGETS` (OpenInEditor.tsx).
#[tauri::command]
fn available_desktop_apps() -> Vec<String> {
    let mut apps = Vec::new();
    #[cfg(target_os = "macos")]
    {
        if has_macos_app("Visual Studio Code.app") || has_on_path("code") {
            apps.push("vscode".to_string());
        }
        if has_macos_app("Cursor.app") || has_on_path("cursor") {
            apps.push("cursor".to_string());
        }
        if has_macos_app("VSCodium.app") || has_on_path("codium") {
            apps.push("vscodium".to_string());
        }
    }
    #[cfg(not(target_os = "macos"))]
    {
        for (id, bin) in [
            ("vscode", "code"),
            ("cursor", "cursor"),
            ("vscodium", "codium"),
        ] {
            if has_on_path(bin) {
                apps.push(id.to_string());
            }
        }
    }
    apps.push("finder".to_string());
    apps
}

/// Opens a local project directory in the chosen desktop app (`vscode`, `cursor`, `vscodium`,
/// `finder`). The app is started and left running: an editor's CLI can stay in the foreground
/// for as long as its window is open, so Quark does not wait for it.
#[tauri::command]
fn open_workspace_in_app(path: String, app: String) -> Result<(), String> {
    let dir = std::path::Path::new(&path);
    if !dir.is_dir() {
        eprintln!("open in {app} failed: folder does not exist: {path}");
        return Err(format!("project folder does not exist: {path}"));
    }
    #[cfg(target_os = "macos")]
    let mut cmd = {
        let bundle = match app.as_str() {
            "finder" => None,
            "vscode" => Some("Visual Studio Code"),
            "cursor" => Some("Cursor"),
            "vscodium" => Some("VSCodium"),
            other => return Err(format!("unsupported desktop app: {other}")),
        };
        let mut c = std::process::Command::new("open");
        if let Some(b) = bundle {
            c.args(["-a", b]);
        }
        c.arg("--").arg(dir);
        c
    };
    #[cfg(not(target_os = "macos"))]
    let mut cmd = {
        let bin = match app.as_str() {
            "finder" => "xdg-open",
            "vscode" => "code",
            "cursor" => "cursor",
            "vscodium" => "codium",
            other => return Err(format!("unsupported desktop app: {other}")),
        };
        let mut c = std::process::Command::new(bin);
        c.arg(dir);
        c
    };
    // Started from an Electron app's shell (an editor's terminal or agent), Quark can inherit
    // ELECTRON_RUN_AS_NODE; an editor launched with it runs as plain Node and quits at once.
    cmd.env_remove("ELECTRON_RUN_AS_NODE");
    cmd.stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null());
    match cmd.spawn() {
        Ok(mut child) => {
            // Reap it in the background so a quick exit leaves no zombie.
            std::thread::spawn(move || {
                let _ = child.wait();
            });
            Ok(())
        }
        Err(e) => {
            let msg = format!("could not launch {app}: {e}");
            eprintln!("open in {app} failed: {msg}");
            Err(msg)
        }
    }
}

/// A Quark window. `connection` opens it on that connection (`?connection=<id>`),
/// kept for that window only; without it the window follows the app's last one.
fn build_window(
    app: &AppHandle,
    label: &str,
    connection: Option<&str>,
    hash: Option<&str>,
) -> tauri::Result<()> {
    let mut flags = shell_flags();
    if let Some(id) = connection {
        flags.push(format!("connection={}", encode(id)));
    }
    // `hash` comes from `link_hash`, which lets through only route characters.
    let page = format!("{}{}", page_path(flags), hash.unwrap_or(""));
    let builder = WebviewWindowBuilder::new(app, label, WebviewUrl::App(page.into()))
        .title("Quark")
        .inner_size(1440.0, 900.0)
        .min_inner_size(960.0, 600.0)
        // Files dropped on the window reach the page as HTML drop events,
        // so a prompt box can take them as attachments.
        .disable_drag_drop_handler();
    #[cfg(target_os = "macos")]
    let builder = {
        use tauri::window::{Effect, EffectState, EffectsBuilder};
        let builder = builder
            .title_bar_style(tauri::TitleBarStyle::Overlay)
            .hidden_title(true);
        if glass_enabled() {
            builder.transparent(true).effects(
                EffectsBuilder::new()
                    .effect(Effect::UnderWindowBackground)
                    .state(EffectState::Active)
                    .build(),
            )
        } else {
            builder
        }
    };
    builder.build()?;
    Ok(())
}

fn new_window(app: &AppHandle, connection: Option<&str>, hash: Option<&str>) -> tauri::Result<()> {
    static NEXT: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(1);
    let n = NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    build_window(app, &format!("window-{n}"), connection, hash)
}

/// Opens another window, on `connection` when given (one connection per window).
#[tauri::command]
fn open_window(app: AppHandle, connection: Option<String>) -> Result<(), String> {
    new_window(&app, connection.as_deref(), None).map_err(|e| e.to_string())
}

#[cfg_attr(mobile, tauri::mobile_entry_point)]
pub fn run() {
    tauri::Builder::default()
        .plugin(tauri_plugin_dialog::init())
        .plugin(tauri_plugin_opener::init())
        .plugin(tauri_plugin_deep_link::init())
        .manage(remote::cloud())
        .manage(remote::pairings())
        .manage(quark_client::Store::open_default())
        .invoke_handler(tauri::generate_handler![
            available_desktop_apps,
            open_window,
            open_workspace_in_app,
            save_download,
            remote::remote_sign_in,
            remote::remote_me,
            remote::remote_data_planes,
            remote::remote_token,
            remote::remote_org_github,
            remote::remote_cloud,
            remote::remote_link_github,
            remote::remote_sign_out,
            remote::remote_device_lookup,
            remote::remote_device_approve,
            remote::pairing_pair,
            remote::pairing_token,
            remote::pairing_sign_out,
            connections::connections_list,
            connections::connections_upsert,
            connections::connections_set_state,
            connections::connections_remove,
        ])
        .setup(|app| {
            use tauri_plugin_deep_link::DeepLinkExt;
            release::start_quarkbar(app.handle());
            connections::watch(app.handle());
            #[cfg(target_os = "macos")]
            {
                app.set_menu(app_menu(app.handle())?)?;
                app.on_menu_event(|app, event| {
                    if event.id() == CHECK_UPDATES {
                        open_link(app, "quark://open/updates/check");
                    }
                });
            }
            let handle = app.handle().clone();
            app.deep_link().on_open_url(move |event| {
                for url in event.urls() {
                    open_link(&handle, url.as_str());
                }
            });
            #[cfg(unix)]
            if let Ok(home) = app.path().home_dir() {
                let handle = app.handle().clone();
                let _ = serve_links(link_socket(&home), move |url| open_link(&handle, url));
            }
            build_window(app.handle(), "main", None, None)?;
            // Launched by a link: open its route once the window exists.
            if let Ok(Some(urls)) = app.deep_link().get_current() {
                for url in urls {
                    open_link(app.handle(), url.as_str());
                }
            }
            Ok(())
        })
        .run(tauri::generate_context!())
        .expect("error while running the Quark desktop app");
}

#[cfg(test)]
mod tests {
    use super::{encode, file_name, link_connection, link_hash, page_path};

    #[test]
    fn a_link_may_name_the_connection_to_open_in_a_window_of_its_own() {
        let url = "quark://open/p/prj_1?connection=cloud%3Ahttps%3A%2F%2Fcp%7Cdp1";
        assert_eq!(
            link_connection(url).as_deref(),
            Some("cloud:https://cp|dp1")
        );
        assert_eq!(link_hash(url).as_deref(), Some("#/p/prj_1"));
        assert_eq!(link_connection("quark://open/p/prj_1"), None);
    }

    #[cfg(unix)]
    #[test]
    fn takes_links_on_the_socket() {
        use std::io::Write;
        use std::sync::mpsc;
        let dir = std::env::temp_dir().join(format!("quark-links-{}", std::process::id()));
        let path = super::link_socket(&dir);
        let (tx, rx) = mpsc::channel();
        let tx = std::sync::Mutex::new(tx);
        super::serve_links(path.clone(), move |url| {
            let _ = tx.lock().unwrap().send(url.to_string());
        })
        .unwrap();
        let mut s = std::os::unix::net::UnixStream::connect(&path).unwrap();
        s.write_all(b"quark://open/t/tsk_1\nquark://open/hosts\n")
            .unwrap();
        drop(s);
        let wait = std::time::Duration::from_secs(5);
        assert_eq!(rx.recv_timeout(wait).unwrap(), "quark://open/t/tsk_1");
        assert_eq!(rx.recv_timeout(wait).unwrap(), "quark://open/hosts");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn links_name_hash_routes() {
        assert_eq!(
            link_hash("quark://open/t/tsk_1").as_deref(),
            Some("#/t/tsk_1")
        );
        assert_eq!(
            link_hash("quark://open/p/prj_1/work").as_deref(),
            Some("#/p/prj_1/work")
        );
        assert_eq!(link_hash("quark://open/").as_deref(), Some("#/"));
        assert_eq!(link_hash("quark://open").as_deref(), Some("#/"));
        assert_eq!(
            link_hash("quark://open/inbox/a%2Fb?x=1").as_deref(),
            Some("#/inbox/a%2Fb")
        );
        assert_eq!(link_hash("quark://open/t/x';alert(1)//"), None);
        assert_eq!(link_hash("https://example.com"), None);
    }

    #[test]
    fn decodes_download_names() {
        assert_eq!(file_name("plan.html"), "plan.html");
        assert_eq!(file_name("rollout%20plan%20%C3%A9.md"), "rollout plan é.md");
        assert_eq!(file_name("..%2F..%2Fetc%2Fpasswd"), ".._.._etc_passwd");
        assert_eq!(file_name("a%5Cb%3Ac"), "a_b_c");
        assert_eq!(file_name("100%"), "100%");
        assert_eq!(file_name("%zz"), "%zz");
        assert_eq!(file_name(""), "download");
        assert_eq!(file_name(".."), "download");
    }

    #[test]
    fn encodes_daemon_urls() {
        assert_eq!(
            encode("http://127.0.0.1:7380"),
            "http%3A%2F%2F127.0.0.1%3A7380"
        );
    }

    #[test]
    fn passes_shell_flags_to_the_page() {
        let p = page_path(vec!["platform=macos".into(), "glass=1".into()]);
        assert!(p.starts_with("index.html?platform=macos&glass=1"), "{p}");
    }
}
