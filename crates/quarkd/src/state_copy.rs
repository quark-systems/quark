//! A running copy of a core's state, kept outside its sandbox.
//!
//! A Quark Cluster's core keeps its home in memory: Substrate saves it only
//! by snapshot, and a core that crashes comes back as its last one, hours
//! old. So the Cluster's gateway asks the core every few seconds what
//! changed in its home ([`StateCopy::pack`]) and puts each answer in object
//! storage. The core needs no access to it. After a crash the gateway hands
//! the answers back, and [`restore`] makes the home what they say.
//!
//! # A copy
//!
//! A copy is a *generation*: a first part holding everything, then parts
//! with what changed since the one before. Parts are numbered from 0 and
//! applied in order. The core remembers the last two parts it packed, in a
//! file of its home that is not in the copy ([`DIR`]). It goes back with
//! the home, so a gateway that has a later part than the core remembers
//! knows that the core went back ([`Packed::Behind`]).
//!
//! # A part
//!
//! Gzipped: a [`Head`] as a line of JSON, then [`Record`]s, each a line of
//! JSON, a [`Record::Chunk`]'s followed by its bytes. [`Record::End`] is
//! last: a part without it was cut off.
//!
//! # What is consistent
//!
//! Files are read while the core works. A SQLite database and its log are
//! read under a read transaction, during which SQLite neither resets the log
//! nor moves later changes into the database: what is read is what a crash
//! at that moment would leave, which SQLite recovers from. This has to be a
//! process of its own (`quarkd state-copy`): opening and closing a database
//! file drops the locks the same process holds on it. Git repositories
//! and Dolt databases only add data and then move a pointer to it, so
//! pointers are read first, and their data is looked for after
//! ([`data_last`]). Anything else is as of some
//! moment during the read.

use std::collections::{BTreeMap, BTreeSet};
use std::fs::{self, File};
use std::io::{self, BufRead, BufReader, Read, Seek, SeekFrom, Write};
use std::os::unix::fs::{MetadataExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use anyhow::{bail, ensure, Context};
use flate2::read::MultiGzDecoder;
use flate2::write::GzEncoder;
use flate2::Compression;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

pub const FORMAT: &str = "quark.state.v1";
/// What the core remembers of the copy, in the Quark home.
pub const DIR: &str = "state-copy";
/// Where a restore is prepared, in [`DIR`].
const STAGED: &str = "restore.";
/// Files are compared and sent in pieces of this size.
const CHUNK: usize = 256 * 1024;
/// How often data that moves while it is read is looked for.
const DATA_LOOKS: usize = 3;
/// A file changed this shortly before it was read may change again without
/// its time showing it: it is read again next time.
const FRESH: Duration = Duration::from_secs(2);
/// Directories of the Quark home that are left out: logs, and what the core
/// makes or fetches again.
const HOME_SKIP: &[&str] = &[
    DIR,
    "backups",
    "logs",
    "relay",
    "run",
    "transfers",
    "updates",
];
/// Directories left out wherever they are: caches and installed packages.
const SKIP: &[&str] = &[".cache", ".npm", ".rustup", "__pycache__", "node_modules"];
/// A directory holding this file says it is a cache (<https://bford.info/cachedir/>),
/// as Cargo's `target` does.
const CACHE_TAG: &str = "CACHEDIR.TAG";

/// Which part of which generation, written `<generation>.<part>`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
pub struct At {
    pub generation: u64,
    pub part: u64,
}

impl std::fmt::Display for At {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}.{}", self.generation, self.part)
    }
}

impl std::str::FromStr for At {
    type Err = String;

    fn from_str(s: &str) -> Result<Self, String> {
        let (generation, part) = s.split_once('.').ok_or("a part is <generation>.<part>")?;
        let n = |v: &str| v.parse().map_err(|e| format!("{v:?}: {e}"));
        Ok(At {
            generation: n(generation)?,
            part: n(part)?,
        })
    }
}

/// The first line of a part.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Head {
    pub format: String,
    #[serde(flatten)]
    pub at: At,
    pub made_at_ms: u64,
}

/// One line of a part. Paths are relative to the home directory.
#[derive(Debug, Serialize, Deserialize)]
#[serde(tag = "k", rename_all = "snake_case")]
enum Record {
    /// Gone, with everything in it.
    Gone {
        path: String,
    },
    Dir {
        path: String,
        mode: u32,
    },
    Link {
        path: String,
        to: String,
    },
    /// What follows, until [`Record::Done`], is of this file. It keeps what
    /// it had elsewhere.
    File {
        path: String,
    },
    /// `len` bytes for byte `at` of the file, after this line.
    Chunk {
        at: u64,
        len: usize,
    },
    Done {
        size: u64,
        mode: u32,
        mtime_ms: u64,
    },
    End,
}

/// A path as it was when last packed.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
enum Entry {
    Dir {
        mode: u32,
    },
    Link {
        to: String,
    },
    File {
        size: u64,
        mode: u32,
        /// When it changed, in nanoseconds; `0` reads it again.
        mtime: i128,
        /// Of each [`CHUNK`].
        chunks: Vec<String>,
    },
}

type Entries = BTreeMap<String, Entry>;
type Paths = BTreeMap<String, Kind>;

#[derive(Debug, Serialize, Deserialize)]
struct Index {
    at: At,
    /// `None` after a restore: the next part starts a new generation.
    entries: Option<Entries>,
}

/// Which part [`StateCopy::pack`] is to make.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Next {
    /// What changed since the copy's last part.
    Changes,
    /// Everything, as a new generation.
    Whole,
    /// Everything, even from a home that is behind the copy: the copy was
    /// given up.
    WholeEvenBehind,
}

/// What [`StateCopy::pack`] did.
#[derive(Debug, PartialEq, Eq)]
pub enum Packed {
    /// Wrote this part.
    Part(At),
    /// Nothing changed; nothing was written.
    Nothing,
    /// The copy has a later part than this core remembers: its home went
    /// back to an earlier state. Nothing was written.
    Behind,
}

/// Packs what changed in the home directory `root`, whose Quark home is
/// `home`.
pub struct StateCopy {
    root: PathBuf,
    home: PathBuf,
}

fn epoch_ms(t: SystemTime) -> u64 {
    t.duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_millis() as u64)
}

fn mtime(m: &fs::Metadata) -> i128 {
    i128::from(m.mtime()) * 1_000_000_000 + i128::from(m.mtime_nsec())
}

fn hash(bytes: &[u8]) -> String {
    Sha256::digest(bytes)[..16]
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect()
}

impl StateCopy {
    pub fn new(root: PathBuf, home: PathBuf) -> Self {
        Self { root, home }
    }

    fn index(&self, name: &str) -> PathBuf {
        self.home.join(DIR).join(name)
    }

    fn read_index(&self, name: &str) -> Option<Index> {
        serde_json::from_slice(&fs::read(self.index(name)).ok()?).ok()
    }

    fn write_index(&self, name: &str, index: &Index) -> anyhow::Result<()> {
        write_index(&self.home, name, index)
    }

    /// Whether the copy, whose last part is `had`, has a later one than this
    /// core remembers.
    pub fn behind(&self, had: At) -> bool {
        self.read_index("last.json").is_none_or(|i| had > i.at)
    }

    /// Write to `out` what changed since part `had`, the last one of the
    /// copy (`None`: there is no copy), or everything, as `next` says. A part
    /// is preceded by a line saying which it is.
    pub fn pack(&self, had: Option<At>, next: Next, out: impl Write) -> anyhow::Result<Packed> {
        let _one = only_one(&self.home)?;
        // The last part packed, if the copy has it; else the one before.
        let (last, before) = (self.read_index("last.json"), self.read_index("before.json"));
        let newest = last.as_ref().map(|i| i.at);
        let since = match had {
            None => None,
            Some(had) if next != Next::WholeEvenBehind && newest.is_none_or(|n| had > n) => {
                return Ok(Packed::Behind)
            }
            Some(had) => [last, before].into_iter().flatten().find(|i| i.at == had),
        };
        let since = since.filter(|_| next == Next::Changes);
        let (at, was) = match since {
            Some(Index {
                at,
                entries: Some(entries),
            }) => (
                At {
                    part: at.part + 1,
                    ..at
                },
                Some(entries),
            ),
            _ => (
                At {
                    generation: had
                        .into_iter()
                        .chain(newest)
                        .map(|a| a.generation)
                        .max()
                        .unwrap_or(0)
                        + 1,
                    part: 0,
                },
                None,
            ),
        };

        let mut part = Part {
            out: Lazy {
                begin: Some((
                    Head {
                        format: FORMAT.into(),
                        at,
                        made_at_ms: epoch_ms(SystemTime::now()),
                    },
                    out,
                )),
                gz: None,
            },
            was: was.as_ref(),
            now: Entries::new(),
            with_database: BTreeSet::new(),
        };
        let gone = |paths: &Paths, data: bool| -> Vec<Record> {
            was.iter()
                .flatten()
                .filter(|(p, e)| data_last(p) == data && paths.get(*p) != Some(&Kind::of(e)))
                .map(|(p, _)| Record::Gone { path: p.clone() })
                .collect()
        };
        let mut paths = self.scan(vec![PathBuf::new()])?;
        paths.retain(|p, _| !data_last(p));
        for r in gone(&paths, false) {
            part.record(&r)?;
        }
        for (path, kind) in &paths {
            self.pack_path(&mut part, path, *kind)?;
        }
        // Only now, so that it has what the pointers just read point to. Data
        // moved while it is read (a repack) is looked for again.
        let stores: Vec<PathBuf> = paths
            .iter()
            .filter(|(p, k)| **k == Kind::Dir && holds_data(p))
            .map(|(p, _)| p.into())
            .collect();
        for look in 0..DATA_LOOKS {
            let data = self.scan(stores.clone())?;
            if look == 0 {
                for r in gone(&data, true) {
                    part.record(&r)?;
                }
            }
            for (path, kind) in &data {
                if data_last(path) && !part.now.contains_key(path) {
                    self.pack_path(&mut part, path, *kind)?;
                }
            }
            let moved = data
                .keys()
                .any(|p| data_last(p) && !part.now.contains_key(p));
            paths.extend(data);
            if !moved {
                break;
            }
        }
        // Gone since the scan. A log left behind would not fit its database.
        for path in was.iter().flat_map(|w| w.keys()) {
            if paths.contains_key(path) && !part.now.contains_key(path) {
                part.record(&Record::Gone { path: path.clone() })?;
            }
        }
        let Part { mut out, now, .. } = part;
        if out.begin.is_some() && was.is_some() {
            // Remember the times of files that were read again and hadn't changed.
            self.write_index(
                "last.json",
                &Index {
                    at: At {
                        part: at.part - 1,
                        ..at
                    },
                    entries: Some(now),
                },
            )?;
            return Ok(Packed::Nothing);
        }
        out.line(&Record::End)?;
        // Before the part's last bytes leave: whoever has the whole part has
        // one this core remembers.
        if let Some(entries) = was {
            self.write_index(
                "before.json",
                &Index {
                    at: At {
                        part: at.part - 1,
                        ..at
                    },
                    entries: Some(entries),
                },
            )?;
        }
        self.write_index(
            "last.json",
            &Index {
                at,
                entries: Some(now),
            },
        )?;
        let gz = out.gz.context("the part has ended")?;
        gz.finish()?.flush()?;
        Ok(Packed::Part(at))
    }

    /// Every path in `dirs`, relative to the root, that belongs in the copy.
    fn scan(&self, dirs: Vec<PathBuf>) -> anyhow::Result<Paths> {
        let mut found = Paths::new();
        for (path, kind) in walk(&self.root, &self.home, dirs)? {
            match path.to_str() {
                Some(p) => {
                    found.insert(p.to_string(), kind);
                }
                None => {
                    tracing::warn!(path = %path.display(), "left out of the state copy: its name is not UTF-8")
                }
            }
        }
        Ok(found)
    }

    fn pack_path(&self, part: &mut Part<impl Write>, path: &str, kind: Kind) -> anyhow::Result<()> {
        let at = self.root.join(path);
        match kind {
            Kind::Dir => {
                let Ok(m) = fs::symlink_metadata(&at) else {
                    return Ok(());
                };
                let mode = m.mode() & 0o7777;
                part.keep(path, Entry::Dir { mode }, || Record::Dir {
                    path: path.into(),
                    mode,
                })
            }
            Kind::Link => {
                let Some(to) = fs::read_link(&at)
                    .ok()
                    .and_then(|t| t.to_str().map(String::from))
                else {
                    return Ok(());
                };
                part.keep(path, Entry::Link { to: to.clone() }, || Record::Link {
                    path: path.into(),
                    to,
                })
            }
            Kind::File => {
                if part.with_database.contains(path) {
                    return Ok(());
                }
                let wal = format!("{path}-wal");
                if part.unchanged(&self.root, path) && part.unchanged(&self.root, &wal) {
                    part.carry(path);
                    part.carry(&wal);
                    return Ok(());
                }
                // Gone since it was seen, or not for this user.
                let Ok(mut f) = File::open(&at) else {
                    return Ok(());
                };
                if !has_sqlite_magic(&mut f) {
                    return part.file(&mut f, path);
                }
                part.with_database.insert(wal.clone());
                // Open until the transaction ends: closing any handle of a file drops
                // every lock this process has on it, SQLite's own too.
                let reading = reading(&at)
                    .inspect_err(|e| {
                        tracing::warn!(path, error = %e, "copying a database that could not be read")
                    })
                    .ok();
                // After the transaction began, whose moment the copy is of.
                let copied = (|| {
                    part.file(&mut f, path)?;
                    match File::open(self.root.join(&wal)) {
                        Ok(mut f) => part.file(&mut f, &wal),
                        Err(_) => Ok(()),
                    }
                })();
                drop(reading);
                drop(f);
                copied
            }
        }
    }
}

/// How long one that starts waits for one that ends.
const LOCK_WAIT: Duration = Duration::from_secs(5);

/// Held while a part is packed or the copy is restored: one process at a time.
fn only_one(home: &Path) -> anyhow::Result<File> {
    let dir = home.join(DIR);
    fs::create_dir_all(&dir)?;
    let lock = File::create(dir.join("lock"))?;
    let until = Instant::now() + LOCK_WAIT;
    loop {
        match rustix::fs::flock(&lock, rustix::fs::FlockOperation::NonBlockingLockExclusive) {
            Err(rustix::io::Errno::WOULDBLOCK) if Instant::now() < until => {
                std::thread::sleep(Duration::from_millis(20));
            }
            held => {
                held.context("another process is copying or restoring the state")?;
                return Ok(lock);
            }
        }
    }
}

fn write_index(home: &Path, name: &str, index: &Index) -> anyhow::Result<()> {
    let dir = home.join(DIR);
    fs::create_dir_all(&dir)?;
    let mut new = tempfile::NamedTempFile::new_in(&dir)?;
    new.write_all(&serde_json::to_vec(index)?)?;
    new.persist(dir.join(name))?;
    Ok(())
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Kind {
    Dir,
    Link,
    File,
}

impl Kind {
    fn of(e: &Entry) -> Kind {
        match e {
            Entry::Dir { .. } => Kind::Dir,
            Entry::Link { .. } => Kind::Link,
            Entry::File { .. } => Kind::File,
        }
    }
}

/// Every path in `dirs` of `root` that belongs in the copy, relative to
/// `root`, a directory before what it holds.
fn walk(root: &Path, home: &Path, mut dirs: Vec<PathBuf>) -> anyhow::Result<Vec<(PathBuf, Kind)>> {
    let mut found = Vec::new();
    while let Some(dir) = dirs.pop() {
        let full = root.join(&dir);
        let entries = match fs::read_dir(&full) {
            Ok(entries) => entries,
            // Gone since, or not for this user: nothing of Quark's.
            Err(e) if !dir.as_os_str().is_empty() => {
                tracing::debug!(path = %full.display(), error = %e, "left out of the state copy");
                continue;
            }
            Err(e) => return Err(e).with_context(|| format!("reading {}", full.display())),
        };
        for entry in entries.flatten() {
            let Ok(t) = entry.file_type() else {
                continue;
            };
            let name = entry.file_name();
            let name = name.to_string_lossy();
            let path = dir.join(entry.file_name());
            if t.is_dir() {
                let skip = SKIP.contains(&name.as_ref())
                    || (full == home && HOME_SKIP.contains(&name.as_ref()))
                    || entry.path().join(CACHE_TAG).is_file();
                if !skip {
                    found.push((path.clone(), Kind::Dir));
                    dirs.push(path);
                }
            } else if t.is_symlink() {
                found.push((path, Kind::Link));
            } else if t.is_file() && !name.ends_with("-shm") {
                found.push((path, Kind::File));
            }
        }
    }
    Ok(found)
}

/// Whether `path` is data that something else points to, read after it: git
/// objects, and a Dolt database's tables.
fn data_last(path: &str) -> bool {
    let mut parts = path.split('/').rev();
    let name = parts.next().unwrap_or_default();
    parts.any(|p| p == "objects" || (p == "noms" && name != "manifest"))
}

/// Whether the directory at `path` holds such data.
fn holds_data(path: &str) -> bool {
    matches!(path.rsplit('/').next(), Some("objects" | "noms"))
}

fn has_sqlite_magic(f: &mut File) -> bool {
    let mut magic = [0u8; 16];
    let read = f.read_exact(&mut magic).is_ok();
    f.rewind().is_ok() && read && &magic == b"SQLite format 3\0"
}

/// A read transaction on the database at `path`, until dropped.
fn reading(path: &Path) -> rusqlite::Result<rusqlite::Connection> {
    use rusqlite::OpenFlags;
    let conn = rusqlite::Connection::open_with_flags(
        path,
        OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX,
    )?;
    conn.busy_timeout(Duration::from_secs(5))?;
    conn.execute_batch("BEGIN")?;
    conn.query_row("SELECT count(*) FROM sqlite_schema", [], |_| Ok(()))?;
    Ok(conn)
}

/// A part's gzip, begun with its first record: a part with nothing in it
/// writes nothing.
struct Lazy<W: Write> {
    begin: Option<(Head, W)>,
    gz: Option<GzEncoder<W>>,
}

impl<W: Write> Lazy<W> {
    fn gz(&mut self) -> anyhow::Result<&mut GzEncoder<W>> {
        if let Some((head, mut out)) = self.begin.take() {
            writeln!(out, "{}", head.at)?;
            let gz = self.gz.insert(GzEncoder::new(out, Compression::fast()));
            serde_json::to_writer(&mut *gz, &head)?;
            gz.write_all(b"\n")?;
        }
        self.gz.as_mut().context("the part has ended")
    }

    fn line(&mut self, r: &Record) -> anyhow::Result<()> {
        let gz = self.gz()?;
        serde_json::to_writer(&mut *gz, r)?;
        gz.write_all(b"\n")?;
        Ok(())
    }
}

struct Part<'a, W: Write> {
    out: Lazy<W>,
    was: Option<&'a Entries>,
    now: Entries,
    /// Logs of databases, copied with them.
    with_database: BTreeSet<String>,
}

impl<W: Write> Part<'_, W> {
    fn record(&mut self, r: &Record) -> anyhow::Result<()> {
        self.out.line(r)
    }

    fn was(&self, path: &str) -> Option<&Entry> {
        self.was?.get(path)
    }

    /// Keep `entry`, recorded when it is not what it was.
    fn keep(
        &mut self,
        path: &str,
        entry: Entry,
        record: impl FnOnce() -> Record,
    ) -> anyhow::Result<()> {
        if self.was(path) != Some(&entry) {
            self.out.line(&record())?;
        }
        self.now.insert(path.into(), entry);
        Ok(())
    }

    fn carry(&mut self, path: &str) {
        if let Some(e) = self.was(path).cloned() {
            self.now.insert(path.into(), e);
        }
    }

    /// Whether the file at `path` is as it was, or is missing as it was.
    fn unchanged(&self, root: &Path, path: &str) -> bool {
        match (fs::symlink_metadata(root.join(path)), self.was(path)) {
            (
                Ok(m),
                Some(Entry::File {
                    size,
                    mode,
                    mtime: t,
                    ..
                }),
            ) => m.is_file() && m.len() == *size && m.mode() & 0o7777 == *mode && mtime(&m) == *t,
            (Err(_), None) => true,
            _ => false,
        }
    }

    /// Write the chunks of `f`, the file at `path`, that are not what they were.
    fn file(&mut self, f: &mut File, path: &str) -> anyhow::Result<()> {
        let m = f.metadata()?;
        let (mode, changed) = (m.mode() & 0o7777, mtime(&m));
        let (was_size, was_mode, was_chunks) = match self.was(path) {
            Some(Entry::File {
                size, mode, chunks, ..
            }) => (Some(*size), Some(*mode), chunks.clone()),
            _ => (None, None, Vec::new()),
        };
        let mut started = false;
        let mut chunks = Vec::new();
        let mut size = 0u64;
        let mut buf = vec![0u8; CHUNK];
        // No further than it was when opened: a log can grow as fast as it is read.
        while size < m.len() {
            let want = CHUNK.min((m.len() - size) as usize);
            let n = read_full(f, &mut buf[..want]).with_context(|| format!("reading {path}"))?;
            if n == 0 {
                break;
            }
            let h = hash(&buf[..n]);
            if was_chunks.get(chunks.len()) != Some(&h) {
                if !started {
                    self.record(&Record::File { path: path.into() })?;
                    started = true;
                }
                self.record(&Record::Chunk { at: size, len: n })?;
                self.out.gz()?.write_all(&buf[..n])?;
            }
            chunks.push(h);
            size += n as u64;
        }
        if started || was_size != Some(size) || was_mode != Some(mode) {
            if !started {
                self.record(&Record::File { path: path.into() })?;
            }
            self.record(&Record::Done {
                size,
                mode,
                mtime_ms: (changed / 1_000_000).max(0) as u64,
            })?;
        }
        let settled = SystemTime::now()
            .checked_sub(FRESH)
            .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
            .is_some_and(|t| changed < t.as_nanos() as i128);
        self.now.insert(
            path.into(),
            Entry::File {
                size,
                mode,
                mtime: if settled { changed } else { 0 },
                chunks,
            },
        );
        Ok(())
    }
}

fn read_full(f: &mut File, buf: &mut [u8]) -> io::Result<usize> {
    let mut n = 0;
    while n < buf.len() {
        match f.read(&mut buf[n..]) {
            Ok(0) => break,
            Ok(k) => n += k,
            Err(e) if e.kind() == io::ErrorKind::Interrupted => {}
            Err(e) => return Err(e),
        }
    }
    Ok(n)
}

/// `path` as a part names it, under `root`: never outside it.
fn inside(root: &Path, path: &str) -> anyhow::Result<PathBuf> {
    let ok = !path.is_empty()
        && Path::new(path)
            .components()
            .all(|c| matches!(c, std::path::Component::Normal(_)));
    ensure!(ok, "the state copy names a path outside the home: {path:?}");
    Ok(root.join(path))
}

fn remove(path: &Path) -> io::Result<()> {
    match fs::symlink_metadata(path) {
        Ok(m) if m.is_dir() => fs::remove_dir_all(path),
        Ok(_) => fs::remove_file(path),
        // Its directory may be a file by now.
        Err(e)
            if matches!(
                e.kind(),
                io::ErrorKind::NotFound | io::ErrorKind::NotADirectory
            ) =>
        {
            Ok(())
        }
        Err(e) => Err(e),
    }
}

/// Apply the part `r` is at to the tree at `root`; `None` at the end of `r`.
/// `next` is the part it must be.
fn apply(r: &mut impl BufRead, root: &Path, next: Option<At>) -> anyhow::Result<Option<At>> {
    let mut line = String::new();
    if r.read_line(&mut line)? == 0 {
        return Ok(None);
    }
    let head: Head = serde_json::from_str(&line).context("not a part of a state copy")?;
    ensure!(
        head.format == FORMAT,
        "a state copy of another format: {}",
        head.format
    );
    match next {
        Some(next) => ensure!(
            head.at == next,
            "expected part {next} of the state copy, found {}",
            head.at
        ),
        None => ensure!(head.at.part == 0, "the state copy's first part is missing"),
    }
    let mut open: Option<(PathBuf, File)> = None;
    loop {
        line.clear();
        ensure!(r.read_line(&mut line)? > 0, "the part was cut off");
        match serde_json::from_str(&line).context("an unreadable part")? {
            Record::Gone { path } => remove(&inside(root, &path)?)?,
            Record::Dir { path, mode } => {
                let path = inside(root, &path)?;
                fs::create_dir_all(&path)?;
                // Writable while it is filled; `move_in` sets the rest.
                fs::set_permissions(&path, fs::Permissions::from_mode(mode | 0o700))?;
            }
            Record::Link { path, to } => {
                let path = inside(root, &path)?;
                parents(&path)?;
                remove(&path)?;
                std::os::unix::fs::symlink(to, path)?;
            }
            Record::File { path } => {
                let path = inside(root, &path)?;
                parents(&path)?;
                let f = File::options()
                    .create(true)
                    .truncate(false)
                    .write(true)
                    .open(&path)?;
                open = Some((path, f));
            }
            Record::Chunk { at, len } => {
                let (_, f) = open.as_mut().context("an unreadable part")?;
                f.seek(SeekFrom::Start(at))?;
                let copied = io::copy(&mut Read::take(&mut *r, len as u64), f)?;
                ensure!(copied == len as u64, "the part was cut off");
            }
            Record::Done {
                size,
                mode,
                mtime_ms,
            } => {
                let (path, f) = open.take().context("an unreadable part")?;
                f.set_len(size)?;
                f.set_modified(UNIX_EPOCH + Duration::from_millis(mtime_ms))?;
                fs::set_permissions(path, fs::Permissions::from_mode(mode | 0o600))?;
            }
            Record::End => return Ok(Some(head.at)),
        }
    }
}

fn parents(path: &Path) -> io::Result<()> {
    path.parent().map_or(Ok(()), fs::create_dir_all)
}

/// Make the home directory `root`, whose Quark home is `home`, what `parts`
/// say: one generation's, in order and one after the other, up to `to`.
/// Nothing in it may be running. What the copy leaves out (caches, logs)
/// stays. Nothing changes unless every part can be read.
pub fn restore(root: &Path, home: &Path, parts: impl Read, to: At) -> anyhow::Result<()> {
    let _one = only_one(home)?;
    // Beside the home, to be moved in.
    let keep = home.join(DIR);
    for left in fs::read_dir(&keep)?.flatten() {
        if left.file_name().to_string_lossy().starts_with(STAGED) {
            remove(&left.path())?; // of a restore that was stopped
        }
    }
    let staged = tempfile::Builder::new().prefix(STAGED).tempdir_in(&keep)?;
    let mut parts = BufReader::new(MultiGzDecoder::new(BufReader::new(parts)));
    let mut at: Option<At> = None;
    loop {
        let next = at.map(|a| At {
            part: a.part + 1,
            ..a
        });
        match apply(&mut parts, staged.path(), next)? {
            Some(applied) => at = Some(applied),
            None => break,
        }
    }
    match at {
        Some(at) => ensure!(at == to, "the parts end at {at}, not at {to}"),
        None => bail!("no parts to restore"),
    }
    let new: BTreeMap<PathBuf, Kind> = walk_all(staged.path())?;
    let old = walk(root, home, vec![PathBuf::new()])?;
    // Deepest first, so directories are empty when their turn comes.
    let mut gone: BTreeSet<&PathBuf> = old
        .iter()
        .filter(|(p, k)| new.get(p) != Some(k))
        .map(|(p, _)| p)
        .collect();
    while let Some(path) = gone.pop_last() {
        let full = root.join(path);
        let removed = match fs::symlink_metadata(&full) {
            // One that holds something left out of the copy stays.
            Ok(m) if m.is_dir() => match fs::remove_dir(&full) {
                Err(_) if !new.contains_key(path) => Ok(()),
                r => r,
            },
            _ => remove(&full),
        };
        removed.with_context(|| format!("removing {}", full.display()))?;
    }
    for (path, kind) in &new {
        let (from, to) = (staged.path().join(path), root.join(path));
        match kind {
            Kind::Dir => {
                fs::create_dir_all(&to)?;
                fs::set_permissions(&to, fs::metadata(&from)?.permissions())?;
            }
            _ => {
                fs::rename(&from, &to).with_context(|| format!("restoring {}", to.display()))?;
            }
        }
        // SQLite makes it again; one from before would not fit the database.
        if let Some(db) = to.to_str().filter(|_| *kind == Kind::File) {
            remove(Path::new(&format!("{db}-shm")))?;
        }
    }
    let _ = fs::remove_file(keep.join("before.json"));
    write_index(
        home,
        "last.json",
        &Index {
            at: to,
            entries: None,
        },
    )
}

/// Every path under `root`, relative to it.
fn walk_all(root: &Path) -> anyhow::Result<BTreeMap<PathBuf, Kind>> {
    let mut found = BTreeMap::new();
    let mut dirs = vec![PathBuf::new()];
    while let Some(dir) = dirs.pop() {
        for entry in fs::read_dir(root.join(&dir))? {
            let entry = entry?;
            let (path, t) = (dir.join(entry.file_name()), entry.file_type()?);
            let kind = match (t.is_dir(), t.is_symlink()) {
                (true, _) => Kind::Dir,
                (_, true) => Kind::Link,
                _ => Kind::File,
            };
            if kind == Kind::Dir {
                dirs.push(path.clone());
            }
            found.insert(path, kind);
        }
    }
    Ok(found)
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Env {
        dir: tempfile::TempDir,
        parts: Vec<Vec<u8>>,
        had: Option<At>,
    }

    impl Env {
        fn new() -> Self {
            let dir = tempfile::tempdir().unwrap();
            fs::create_dir_all(dir.path().join("core/.quark")).unwrap();
            Self {
                dir,
                parts: Vec::new(),
                had: None,
            }
        }

        fn root(&self) -> PathBuf {
            self.dir.path().join("core")
        }

        fn copy(&self) -> StateCopy {
            StateCopy::new(self.root(), self.root().join(".quark"))
        }

        fn write(&self, path: &str, text: impl AsRef<[u8]>) {
            let path = self.root().join(path);
            parents(&path).unwrap();
            fs::write(path, text).unwrap();
        }

        /// What the gateway does: ask, and keep the answer.
        fn save(&mut self) -> Packed {
            let mut out = Vec::new();
            let packed = self.copy().pack(self.had, Next::Changes, &mut out).unwrap();
            if let Packed::Part(at) = packed {
                if at.part == 0 {
                    self.parts.clear();
                }
                self.parts.push(part_of(&out, at));
                self.had = Some(at);
            } else {
                assert!(out.is_empty());
            }
            packed
        }

        fn restore_from(&self, parts: &[Vec<u8>], to: At) -> anyhow::Result<()> {
            let home = self.root().join(".quark");
            restore(&self.root(), &home, parts.concat().as_slice(), to)
        }

        fn restore(&self) {
            self.restore_from(&self.parts, self.had.unwrap()).unwrap()
        }

        fn read(&self, path: &str) -> String {
            fs::read_to_string(self.root().join(path)).unwrap_or_else(|e| format!("{path}: {e}"))
        }
    }

    /// The part itself, after the line that says which it is.
    fn part_of(out: &[u8], at: At) -> Vec<u8> {
        let line = format!("{at}\n");
        assert_eq!(at.to_string().parse(), Ok(at));
        out.strip_prefix(line.as_bytes()).unwrap().to_vec()
    }

    fn at(generation: u64, part: u64) -> At {
        At { generation, part }
    }

    #[test]
    fn a_home_comes_back_as_it_was_last_copied() {
        let mut e = Env::new();
        let big: Vec<u8> = (0..3 * CHUNK + 5).map(|i| (i % 251) as u8).collect();
        e.write("big", &big);
        e.write(".quark/a/one", "1");
        e.write("gone/deep/file", "x");
        e.write("was-file", "x");
        e.write("shrinks", "a long line");
        std::os::unix::fs::symlink("big", e.root().join("link")).unwrap();
        fs::set_permissions(
            e.root().join(".quark/a/one"),
            fs::Permissions::from_mode(0o600),
        )
        .unwrap();
        assert_eq!(e.save(), Packed::Part(at(1, 0)));
        assert_eq!(e.save(), Packed::Nothing);

        let mut bigger = big.clone();
        bigger[CHUNK + 1] ^= 0xff;
        bigger.extend(b"more");
        e.write("big", &bigger);
        e.write("shrinks", "a");
        e.write("new/file", "n");
        fs::remove_dir_all(e.root().join("gone")).unwrap();
        fs::remove_file(e.root().join("was-file")).unwrap();
        e.write("was-file/now-a-dir", "y");
        assert_eq!(e.save(), Packed::Part(at(1, 1)));
        let len = |i: usize| e.parts[i].len();
        assert!(len(1) < len(0), "only what changed");

        // What happens after the last copy is lost, whatever it was.
        fs::remove_dir_all(e.root().join("new")).unwrap();
        e.write("big", "short");
        e.write("later/file", "z");
        fs::remove_file(e.root().join("link")).unwrap();
        e.write("link/dir", "z");
        assert_eq!(e.had, Some(at(1, 1)));
        e.restore();
        assert_eq!(fs::read(e.root().join("big")).unwrap(), bigger);
        assert_eq!(e.read("shrinks"), "a");
        assert_eq!(e.read("new/file"), "n");
        assert_eq!(e.read("was-file/now-a-dir"), "y");
        assert_eq!(
            fs::read_link(e.root().join("link")).unwrap(),
            Path::new("big")
        );
        assert!(!e.root().join("gone").exists());
        assert!(!e.root().join("later").exists());
        let mode = fs::metadata(e.root().join(".quark/a/one")).unwrap().mode();
        assert_eq!(mode & 0o777, 0o600);

        // The copy goes on from there, whole again first.
        assert_eq!(e.save(), Packed::Part(at(2, 0)));
        assert_eq!(e.save(), Packed::Nothing);
    }

    #[test]
    fn a_core_that_went_back_says_so() {
        let mut e = Env::new();
        e.write("f", "1");
        e.save();
        let keep = |name: &str| e.root().join(".quark").join(DIR).join(name);
        let snapshot = fs::read(keep("last.json")).unwrap();
        e.write("f", "22");
        let mut out = Vec::new();
        assert_eq!(
            e.copy().pack(e.had, Next::Changes, &mut out).unwrap(),
            Packed::Part(at(1, 1))
        );
        // That part never reached the copy: the same is asked for again.
        assert_eq!(
            e.copy()
                .pack(e.had, Next::Changes, &mut Vec::new())
                .unwrap(),
            Packed::Part(at(1, 1))
        );
        assert!(!e.copy().behind(at(1, 1)));
        fs::write(keep("last.json"), snapshot).unwrap();
        assert!(e.copy().behind(at(1, 1)) && !e.copy().behind(at(1, 0)));
        fs::remove_file(keep("before.json")).unwrap();
        let ask = |had, next| e.copy().pack(had, next, &mut Vec::new()).unwrap();
        assert_eq!(ask(Some(at(1, 1)), Next::Changes), Packed::Behind);
        assert_eq!(ask(Some(at(1, 1)), Next::Whole), Packed::Behind);
        // A home that lost everything is behind any copy.
        fs::remove_dir_all(e.root().join(".quark").join(DIR)).unwrap();
        assert_eq!(ask(Some(at(1, 0)), Next::Changes), Packed::Behind);
        // With no copy at all there is nothing to be behind.
        assert_eq!(ask(None, Next::Changes), Packed::Part(at(1, 0)));
        // The gateway gave the copy up: later than any of its generations.
        assert_eq!(
            ask(Some(at(4, 7)), Next::WholeEvenBehind),
            Packed::Part(at(5, 0))
        );
    }

    #[test]
    fn caches_logs_and_locks_are_left_out_and_left_alone() {
        let mut e = Env::new();
        for path in [
            ".quark/logs/quarkd.log",
            ".quark/backups/pre-1/quark.db",
            "ws/node_modules/x/index.js",
            ".cache/x",
            "ws/target/debug/x",
        ] {
            e.write(path, "x");
        }
        e.write(&format!("ws/target/{CACHE_TAG}"), "");
        e.write("ws/logs/kept", "x");
        e.save();
        let copy = Env::new();
        copy.restore_from(&e.parts, e.had.unwrap()).unwrap();
        assert_eq!(copy.read("ws/logs/kept"), "x");
        for left_out in [
            ".quark/logs",
            ".quark/backups",
            "ws/node_modules",
            ".cache",
            "ws/target",
        ] {
            assert!(!copy.root().join(left_out).exists(), "{left_out}");
        }
        e.restore();
        assert_eq!(e.read("ws/node_modules/x/index.js"), "x");
        assert_eq!(e.read(".quark/logs/quarkd.log"), "x");
    }

    /// Stops a thread of a scope also when an assertion fails, or the scope
    /// never ends.
    struct Stop<'a>(&'a std::sync::atomic::AtomicBool);

    impl Drop for Stop<'_> {
        fn drop(&mut self) {
            self.0.store(true, std::sync::atomic::Ordering::Relaxed);
        }
    }

    #[test]
    fn a_database_copied_while_it_is_written_opens_whole() {
        let mut e = Env::new();
        let path = e.root().join(".quark/quark.db");
        let db = rusqlite::Connection::open(&path).unwrap();
        db.execute_batch(
            "PRAGMA journal_mode = WAL; PRAGMA wal_autocheckpoint = 20;
             CREATE TABLE t (n INTEGER, pad BLOB); CREATE TABLE total (n INTEGER);
             INSERT INTO total VALUES (0);",
        )
        .unwrap();
        let stop = std::sync::atomic::AtomicBool::new(false);
        let writes = std::sync::atomic::AtomicI64::new(0);
        let (stop, writes) = (&stop, &writes);
        std::thread::scope(|s| {
            s.spawn(move || {
                use std::sync::atomic::Ordering::Relaxed;
                while !stop.load(Relaxed) {
                    db.execute_batch(
                        "BEGIN; INSERT INTO t VALUES (1, randomblob(3000));
                         UPDATE total SET n = n + 1; COMMIT;",
                    )
                    .unwrap();
                    writes.fetch_add(1, Relaxed);
                    std::thread::sleep(Duration::from_millis(2));
                }
            });
            let _stop = Stop(stop);
            // A save with nothing committed since the last one is right to
            // say `Packed::Nothing`. The counter lags the writer: it commits
            // before it counts, so when `seen` is read after a save, at most
            // one commit may be in the database but not yet counted, and that
            // one may already be packed. Wait for two more counts than
            // `seen`, so at least one counted commit is known to be after
            // the last save. One deadline for all rounds.
            let deadline = Instant::now() + Duration::from_secs(30);
            let mut seen = writes.load(std::sync::atomic::Ordering::Relaxed);
            for round in 0..8 {
                while writes.load(std::sync::atomic::Ordering::Relaxed) < seen + 2 {
                    assert!(
                        Instant::now() < deadline,
                        "round {round}: no new commit in 30s (last seen {seen})"
                    );
                    std::thread::sleep(Duration::from_millis(2));
                }
                let before = writes.load(std::sync::atomic::Ordering::Relaxed);
                assert!(
                    matches!(e.save(), Packed::Part(_)),
                    "round {round}: a commit since the last save ({seen} -> {before}) was not packed"
                );
                seen = writes.load(std::sync::atomic::Ordering::Relaxed);
                let copy = Env::new();
                copy.restore_from(&e.parts, e.had.unwrap()).unwrap();
                let c = rusqlite::Connection::open(copy.root().join(".quark/quark.db")).unwrap();
                let ok: String = c
                    .query_row("PRAGMA integrity_check", [], |r| r.get(0))
                    .unwrap();
                assert_eq!(ok, "ok", "round {round}");
                let (rows, total): (i64, i64) = c
                    .query_row(
                        "SELECT (SELECT count(*) FROM t), (SELECT n FROM total)",
                        [],
                        |r| Ok((r.get(0)?, r.get(1)?)),
                    )
                    .unwrap();
                assert_eq!(rows, total, "round {round}: whole transactions");
                assert!(
                    rows >= before,
                    "round {round}: nothing committed is missing"
                );
            }
        });
    }

    #[test]
    fn nothing_changes_when_a_part_is_missing_or_cut_off() {
        let mut e = Env::new();
        for n in 0..3 {
            e.write("f", format!("{n}"));
            e.save();
        }
        e.write("f", "now");
        let gap = [e.parts[0].clone(), e.parts[2].clone()];
        assert!(e.restore_from(&gap, at(1, 2)).is_err());
        assert!(e.restore_from(&e.parts[1..], at(1, 2)).is_err());
        assert!(e.restore_from(&e.parts[..2], at(1, 2)).is_err());
        assert!(e.restore_from(&[], at(1, 2)).is_err());
        let last = &e.parts[2];
        let cut = last[..last.len() - 12].to_vec();
        let parts = [e.parts[0].clone(), e.parts[1].clone(), cut];
        assert!(e.restore_from(&parts, at(1, 2)).is_err());
        assert_eq!(e.read("f"), "now");
    }

    #[test]
    fn a_part_never_reaches_outside_the_home() {
        for bad in ["", "/etc/passwd", "../x", "a/../../x", "."] {
            assert!(inside(Path::new("/h"), bad).is_err(), "{bad:?}");
        }
        assert!(inside(Path::new("/h"), "a/b").is_ok());
    }

    #[test]
    fn a_repository_copied_while_it_is_committed_to_is_whole() {
        let mut e = Env::new();
        let repo = e.root().join("ws");
        let git = |dir: &Path, args: &[&str]| {
            let out = std::process::Command::new("git")
                .args(["-c", "user.name=t", "-c", "user.email=t@t", "-C"])
                .arg(dir)
                .args(args)
                .output()
                .unwrap();
            assert!(
                out.status.success(),
                "{args:?}: {}",
                String::from_utf8_lossy(&out.stderr)
            );
            out
        };
        fs::create_dir_all(&repo).unwrap();
        git(&repo, &["init", "-q"]);
        git(&repo, &["commit", "-q", "--allow-empty", "-m", "0"]);
        let stop = std::sync::atomic::AtomicBool::new(false);
        std::thread::scope(|s| {
            s.spawn(|| {
                for n in 1.. {
                    if stop.load(std::sync::atomic::Ordering::Relaxed) {
                        break;
                    }
                    fs::write(repo.join("f"), n.to_string()).unwrap();
                    git(&repo, &["add", "f"]);
                    git(&repo, &["commit", "-q", "-m", "n"]);
                }
            });
            let _stop = Stop(&stop);
            // As with the database above: a save with no new commit since
            // the last one may say `Packed::Nothing` and add no part, so
            // wait for a new head before each save after the first (the
            // first packs the initial commit whole, whatever the writer
            // has done). One deadline for all saves.
            let head = || {
                String::from_utf8_lossy(&git(&repo, &["rev-parse", "HEAD"]).stdout)
                    .trim()
                    .to_string()
            };
            let deadline = Instant::now() + Duration::from_secs(30);
            let mut seen = head();
            let copies: Vec<_> = (0..6)
                .map(|round| {
                    if round > 0 {
                        while head() == seen {
                            assert!(
                                Instant::now() < deadline,
                                "no new commit in 30s (head still {seen})"
                            );
                            std::thread::sleep(Duration::from_millis(10));
                        }
                    }
                    assert!(
                        matches!(e.save(), Packed::Part(_)),
                        "round {round}: a commit since the last save was not packed"
                    );
                    seen = head();
                    (e.parts.clone(), e.had.unwrap())
                })
                .collect();
            stop.store(true, std::sync::atomic::Ordering::Relaxed);
            for (parts, to) in copies {
                let copy = Env::new();
                copy.restore_from(&parts, to).unwrap();
                git(
                    &copy.root().join("ws"),
                    &["rev-list", "--objects", "--all", "--quiet"],
                );
            }
        });
    }

    #[test]
    fn pointers_are_read_before_what_they_point_to() {
        assert!(data_last("ws/.git/objects/ab/cdef"));
        assert!(data_last("beads/p/.dolt/noms/vvvv"));
        assert!(!data_last("beads/p/.dolt/noms/manifest"));
        assert!(!data_last("ws/.git/refs/heads/main"));
        assert!(holds_data("ws/.git/objects") && !data_last("ws/.git/objects"));
    }
}
