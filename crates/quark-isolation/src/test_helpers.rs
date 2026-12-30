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

#[cfg(test)]
mod tests {
    use std::path::{Path, PathBuf};

    #[test]
    fn executable_files_are_written_through_write_script() {
        fn rs_files(dir: &Path, out: &mut Vec<PathBuf>) {
            for entry in std::fs::read_dir(dir).unwrap().flatten() {
                let path = entry.path();
                if path.is_dir() {
                    rs_files(&path, out);
                } else if path.extension().is_some_and(|e| e == "rs") {
                    out.push(path);
                }
            }
        }
        let root = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
        let mut files = Vec::new();
        for sub in ["src", "tests"] {
            rs_files(&root.join(sub), &mut files);
        }
        let mut bad = Vec::new();
        for file in &files {
            // The helper itself makes the file executable.
            if file.file_name().is_some_and(|n| n == "test_helpers.rs") {
                continue;
            }
            for (i, line) in std::fs::read_to_string(file).unwrap().lines().enumerate() {
                if let Some(at) = line.find("from_mode(0o") {
                    let digits: String = line[at + "from_mode(0o".len()..]
                        .chars()
                        .take_while(|c| ('0'..='7').contains(c))
                        .collect();
                    if u32::from_str_radix(&digits, 8).is_ok_and(|mode| mode & 0o111 != 0) {
                        bad.push(format!("{}:{}", file.display(), i + 1));
                    }
                }
            }
        }
        assert!(
            bad.is_empty(),
            "files are made executable outside write_script: {}",
            bad.join(", ")
        );
    }
}
