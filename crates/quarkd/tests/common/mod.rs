//! Shared test setup.

use std::path::Path;

/// A host with Claude Code installed and signed in, under `dir`: a Project
/// can only be created where at least one agent is set up.
#[allow(dead_code)]
pub fn agent_host(dir: &Path) -> quarkd::harness::HostEnv {
    use std::os::unix::fs::PermissionsExt;
    let (bin, home) = (dir.join("agent-bin"), dir.join("agent-home"));
    std::fs::create_dir_all(&bin).unwrap();
    let claude = bin.join("claude");
    std::fs::write(&claude, "#!/bin/sh\necho '2.1.200 (Claude Code)'\n").unwrap();
    std::fs::set_permissions(&claude, std::fs::Permissions::from_mode(0o755)).unwrap();
    std::fs::create_dir_all(home.join(".claude")).unwrap();
    std::fs::write(home.join(".claude/.credentials.json"), "{}").unwrap();
    quarkd::harness::HostEnv {
        path: Some(bin.into_os_string()),
        home: Some(home),
        vars: Default::default(),
        ..Default::default()
    }
}
