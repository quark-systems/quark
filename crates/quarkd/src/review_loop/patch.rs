//! What a diff changes, whatever base it was made on.

use sha2::{Digest, Sha256};

/// Equal for two diffs that make the same change on whatever lines: only line
/// numbers and blob ids are left out. Whitespace counts, unlike in
/// `git patch-id`: it can be what a program means. So does the blob of a
/// binary file, whose diff shows nothing else.
pub fn id(diff: &str) -> String {
    let mut h = Sha256::new();
    let mut blobs = "";
    for line in diff.split('\n') {
        if line.starts_with("index ") {
            blobs = line;
            continue;
        }
        if line.starts_with("Binary files ") {
            h.update(blobs.as_bytes());
        }
        h.update(if line.starts_with("@@ ") { "@@" } else { line }.as_bytes());
        h.update(b"\n");
    }
    format!("{:x}", h.finalize())
}

#[cfg(test)]
mod tests {
    use super::*;

    const DIFF: &str = "diff --git a/a.rs b/a.rs\nindex 111..222 100644\n--- a/a.rs\n+++ b/a.rs\n\
                        @@ -1,3 +1,3 @@ fn a()\n x\n-old\n+new\n y\n";

    #[test]
    fn a_clean_rebase_keeps_the_id_and_a_changed_line_does_not() {
        let moved = DIFF
            .replace("111..222", "333..444")
            .replace("-1,3 +1,3 @@ fn a()", "-41,3 +41,3 @@ fn b()");
        assert_eq!(id(DIFF), id(&moved));
        assert_ne!(id(DIFF), id(&DIFF.replace("+new", "+newer")));
        assert_ne!(id(DIFF), id(&DIFF.replace("\n x\n", "\n z\n")));
    }

    #[test]
    fn whitespace_and_binary_files_count() {
        for (from, to) in [("+new", "+ new"), ("+new\n", "+new\r\n"), ("+new", "+n ew")] {
            assert_ne!(id(DIFF), id(&DIFF.replace(from, to)), "{to:?}");
        }
        let binary = "diff --git a/a.png b/a.png\nindex 111..222 100644\n\
                      Binary files a/a.png and b/a.png differ\n";
        assert_ne!(id(binary), id(&binary.replace("222", "333")));
    }
}
