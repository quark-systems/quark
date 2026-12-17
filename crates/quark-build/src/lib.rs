//! What a Quark build is. Every binary reports [`VERSION`] wherever people read a version (status bar, `--version`,
//! health, Quark Cloud's runtime list), so a build of main or a Quark Cloud deploy says which commit it is instead of
//! repeating the last release's number. Compatibility checks keep using `CARGO_PKG_VERSION`.
//!
//! The values come from build.rs: `QUARK_BUILD` (a `git describe` string), `<workspace>/.quark-build`, or git.

#[path = "describe.rs"]
mod describe;
pub use describe::Describe;

/// The full version: `0.5.0` for a release, `0.5.0+51.gdefcd16d17d2` for a build 51 commits after it,
/// `.dirty` added when built with uncommitted changes.
pub const VERSION: &str = env!("QUARK_BUILD_VERSION");
/// The release version this build carries in Cargo.toml.
pub const RELEASE: &str = env!("CARGO_PKG_VERSION");
const COMMIT: &str = env!("QUARK_BUILD_COMMIT");
const COMMITS_AFTER: &str = env!("QUARK_BUILD_COMMITS_AFTER");
const DIRTY: &str = env!("QUARK_BUILD_DIRTY");

/// The build, as APIs report it.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct Build {
    /// [`VERSION`].
    pub version: String,
    /// [`RELEASE`].
    pub release: String,
    /// Abbreviated commit hash; absent when the build couldn't tell.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub commit: Option<String>,
    /// Commits after the release's tag; absent when unknown or the tag isn't this release's.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub commits_after: Option<u32>,
    /// Built with uncommitted changes.
    #[serde(default)]
    pub dirty: bool,
}

/// This binary's build.
pub fn build() -> Build {
    Build {
        version: VERSION.to_owned(),
        release: RELEASE.to_owned(),
        commit: Some(COMMIT).filter(|c| !c.is_empty()).map(str::to_owned),
        commits_after: COMMITS_AFTER.parse().ok(),
        dirty: DIRTY == "true",
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_describe_strings() {
        let d = Describe::parse("v0.5.0-beta.2-51-gdefcd16d17d2-dirty\n");
        assert_eq!(d.tag.as_deref(), Some("v0.5.0-beta.2"));
        assert_eq!(d.commits, Some(51));
        assert_eq!(d.commit.as_deref(), Some("defcd16d17d2"));
        assert!(d.dirty);
        assert_eq!(
            Describe::parse("defcd16d17d2").commit.as_deref(),
            Some("defcd16d17d2")
        );
        assert_eq!(Describe::parse(""), Describe::default());
        assert_eq!(Describe::parse("not a describe"), Describe::default());
    }

    #[test]
    fn formats_versions() {
        let v = |s: &str| Describe::parse(s).version("0.5.0-beta.2");
        assert_eq!(v("v0.5.0-beta.2-0-gdefcd16d17d2"), "0.5.0-beta.2");
        assert_eq!(
            v("v0.5.0-beta.2-0-gdefcd16d17d2-dirty"),
            "0.5.0-beta.2+0.gdefcd16d17d2.dirty"
        );
        assert_eq!(
            v("v0.5.0-beta.2-51-gdefcd16d17d2"),
            "0.5.0-beta.2+51.gdefcd16d17d2"
        );
        assert_eq!(
            v("v0.5.0-beta.1-9-gdefcd16d17d2"),
            "0.5.0-beta.2+gdefcd16d17d2"
        );
        assert_eq!(v("defcd16d17d2-dirty"), "0.5.0-beta.2+gdefcd16d17d2.dirty");
        assert_eq!(v(""), "0.5.0-beta.2");
        assert_eq!(
            Describe::parse("v0.5.0-beta.1-9-gabc").commits_after("0.5.0-beta.2"),
            None
        );
    }

    #[test]
    fn build_serializes() {
        let b = build();
        assert!(b.version.starts_with(RELEASE));
        let j = serde_json::to_value(&b).unwrap();
        assert_eq!(j["release"], RELEASE);
    }
}
