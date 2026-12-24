//! What a diff changes, whatever base it was made on.

use sha2::{Digest, Sha256};

/// Equal for two diffs that make the same change, as `git patch-id` is: line
/// numbers, blob ids and whitespace are left out, context lines are not.
pub fn id(diff: &str) -> String {
    let mut h = Sha256::new();
    for line in diff.lines() {
        if line.starts_with("index ") {
            continue;
        }
        if line.starts_with("@@ ") {
            h.update(b"@@");
        } else {
            for word in line.split_whitespace() {
                h.update(word.as_bytes());
            }
        }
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
}
