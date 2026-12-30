//! Test-only helpers shared by the crate's unit tests.

use std::path::Path;

/// Write a stand-in script through a child process, so the
/// file is closed (and executable) before any test runs it:
/// writing it from this process and running it at once races
/// with another thread's child still holding it open
/// ("Text file busy").
#[cfg(unix)]
pub(crate) fn write_script(path: &Path, script: impl AsRef<str>) {
    use std::io::Write;
    let mut sh = std::process::Command::new("sh")
        .args(["-c", r#"cat > "$1" && chmod 755 "$1""#, "sh"])
        .arg(path)
        .stdin(std::process::Stdio::piped())
        .spawn()
        .unwrap();
    let mut stdin = sh.stdin.take().unwrap();
    stdin.write_all(script.as_ref().as_bytes()).unwrap();
    drop(stdin);
    assert!(sh.wait().unwrap().success(), "writing {}", path.display());
}
