// Shared by build.rs and the library (included with #[path]), so it uses std only.

/// What `git describe --tags --long --abbrev=12 [--dirty]` (or `--always`) said about a checkout.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Describe {
    /// The nearest release tag, e.g. `v0.5.0-beta.2`; `None` when no tag is reachable.
    pub tag: Option<String>,
    /// Commits after `tag`.
    pub commits: Option<u32>,
    /// Abbreviated commit hash.
    pub commit: Option<String>,
    /// Built with uncommitted changes.
    pub dirty: bool,
}

fn is_hex(s: &str) -> bool {
    !s.is_empty() && s.bytes().all(|b| b.is_ascii_hexdigit())
}

impl Describe {
    /// Parses `v0.5.0-beta.2-51-gdefcd16d17d2[-dirty]`, or a bare hash from `--always`. Anything else is empty.
    pub fn parse(s: &str) -> Describe {
        let s = s.trim();
        let (s, dirty) = match s.strip_suffix("-dirty") {
            Some(rest) => (rest, true),
            None => (s, false),
        };
        if is_hex(s) {
            return Describe {
                commit: Some(s.to_owned()),
                dirty,
                ..Default::default()
            };
        }
        let mut parts = s.rsplitn(3, '-');
        let (Some(g), Some(n), Some(tag)) = (parts.next(), parts.next(), parts.next()) else {
            return Describe::default();
        };
        match (g.strip_prefix('g').filter(|h| is_hex(h)), n.parse::<u32>()) {
            (Some(hash), Ok(n)) if !tag.is_empty() => Describe {
                tag: Some(tag.to_owned()),
                commits: Some(n),
                commit: Some(hash.to_owned()),
                dirty,
            },
            _ => Describe::default(),
        }
    }

    /// The build's full version, SemVer with build metadata:
    /// - `0.5.0` for a clean build of the `v0.5.0` tag (a release looks as it always has),
    /// - `0.5.0+51.gdefcd16d17d2` for 51 commits after it, `.dirty` added for uncommitted changes,
    /// - `0.5.1+gdefcd16d17d2` when the nearest tag isn't this version's (a bump merged, not tagged yet),
    /// - `0.5.0` when nothing is known (no git, nothing passed in).
    pub fn version(&self, cargo: &str) -> String {
        let dirty = if self.dirty { ".dirty" } else { "" };
        let ours = self.tag.as_deref().and_then(|t| t.strip_prefix('v')) == Some(cargo);
        match (&self.commit, self.commits) {
            (Some(_), Some(0)) if ours && !self.dirty => cargo.to_owned(),
            (Some(c), Some(n)) if ours => format!("{cargo}+{n}.g{c}{dirty}"),
            (Some(c), _) => format!("{cargo}+g{c}{dirty}"),
            (None, _) if self.dirty => format!("{cargo}+dirty"),
            (None, _) => cargo.to_owned(),
        }
    }

    /// Commits after this version's own tag; `None` when the nearest tag is another version's.
    pub fn commits_after(&self, cargo: &str) -> Option<u32> {
        let ours = self.tag.as_deref().and_then(|t| t.strip_prefix('v')) == Some(cargo);
        self.commits.filter(|_| ours)
    }
}
