//! Works out what this build is, from (first found):
//! 1. `QUARK_BUILD`: a `git describe --tags --long --abbrev=12 --dirty` string, set by image builds whose source
//!    copy has no `.git` (deploy/k8s/scripts) and by CI;
//! 2. `<workspace>/.quark-build`: the same string in a file, for source copies that carry it;
//! 3. `git describe` in the checkout.
//!
//! Nothing found: the build is just its Cargo version.

#[path = "src/describe.rs"]
#[allow(dead_code)]
mod describe;

use std::path::{Path, PathBuf};
use std::process::Command;

fn git(root: &Path, args: &[&str]) -> Option<String> {
    let out = Command::new("git")
        .arg("-C")
        .arg(root)
        .args(args)
        .output()
        .ok()?;
    out.status
        .success()
        .then(|| String::from_utf8_lossy(&out.stdout).trim().to_owned())
}

/// Rebuild when the checkout moves to another commit, gets a tag or changes what is staged.
fn watch_git(root: &Path) {
    let dir =
        |arg: &str| git(root, &["rev-parse", "--path-format=absolute", arg]).map(PathBuf::from);
    let mut files = vec![];
    if let Some(d) = dir("--git-dir") {
        files.extend([d.join("HEAD"), d.join("index")]);
        if let Some(head) = std::fs::read_to_string(d.join("HEAD"))
            .ok()
            .and_then(|h| h.strip_prefix("ref: ").map(|r| r.trim().to_owned()))
        {
            if let Some(c) = dir("--git-common-dir") {
                files.push(c.join(head));
            }
        }
    }
    if let Some(c) = dir("--git-common-dir") {
        files.extend([c.join("packed-refs"), c.join("refs/tags")]);
    }
    // A path that doesn't exist makes Cargo rerun this script on every build; only name real ones.
    for f in files.into_iter().filter(|f| f.exists()) {
        println!("cargo:rerun-if-changed={}", f.display());
    }
}

fn main() {
    let root = PathBuf::from(std::env::var("CARGO_MANIFEST_DIR").unwrap()).join("../..");
    let file = root.join(".quark-build");
    println!("cargo:rerun-if-env-changed=QUARK_BUILD");
    let raw = if let Some(v) = std::env::var("QUARK_BUILD")
        .ok()
        .filter(|v| !v.trim().is_empty())
    {
        v
    } else if file.exists() {
        println!("cargo:rerun-if-changed={}", file.display());
        std::fs::read_to_string(&file).unwrap_or_default()
    } else {
        watch_git(&root);
        git(
            &root,
            &[
                "describe",
                "--tags",
                "--match",
                "v[0-9]*",
                "--long",
                "--abbrev=12",
                "--dirty",
                "--always",
            ],
        )
        .unwrap_or_default()
    };
    let d = describe::Describe::parse(&raw);
    let cargo = std::env::var("CARGO_PKG_VERSION").unwrap();
    println!("cargo:rustc-env=QUARK_BUILD_VERSION={}", d.version(&cargo));
    println!(
        "cargo:rustc-env=QUARK_BUILD_COMMIT={}",
        d.commit.clone().unwrap_or_default()
    );
    println!(
        "cargo:rustc-env=QUARK_BUILD_COMMITS_AFTER={}",
        d.commits_after(&cargo)
            .map(|n| n.to_string())
            .unwrap_or_default()
    );
    println!("cargo:rustc-env=QUARK_BUILD_DIRTY={}", d.dirty);
}
