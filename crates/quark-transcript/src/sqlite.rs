//! Reading another program's SQLite database without disturbing it.

use std::path::Path;
use std::time::Duration;

use rusqlite::{Connection, OpenFlags};

/// `query` run on `db` opened read-only, waiting at most `busy` for a lock,
/// never writing beside it. The error is the query's (`Ok`), or why the
/// database changed under the read.
pub fn read_only<T>(
    db: &Path,
    busy: Duration,
    query: impl Fn(&rusqlite::Connection) -> Result<T, rusqlite::Error>,
) -> Result<T, Result<rusqlite::Error, String>> {
    let run = |immutable: bool| -> Result<T, rusqlite::Error> {
        let flags = OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_URI;
        let uri = format!(
            "file:{}?{}",
            percent_path(db),
            if immutable { "immutable=1" } else { "mode=ro" }
        );
        let con = Connection::open_with_flags(uri, flags)?;
        con.busy_timeout(busy)?;
        query(&con)
    };
    let wal = db.with_file_name(format!(
        "{}-wal",
        db.file_name().unwrap_or_default().to_string_lossy()
    ));
    // A WAL database nobody has open has no -wal file, and opening it even
    // with mode=ro makes one, and a -shm. Every committed page is then in the
    // main file, so an immutable read is exact, unless someone opened it
    // meanwhile.
    let stamp = || {
        let m = std::fs::metadata(db).ok()?;
        Some((m.len(), m.modified().ok()?))
    };
    let before = stamp();
    if !wal.exists() && is_wal(db) {
        let read = run(true);
        if !wal.exists() && stamp() == before {
            return read.map_err(Ok);
        }
        return run(false).map_err(|e| Err(format!("database changed during the read: {e}")));
    }
    run(false).map_err(Ok)
}

fn is_wal(db: &Path) -> bool {
    use std::io::Read;
    let mut header = [0u8; 20];
    std::fs::File::open(db)
        .and_then(|mut f| f.read_exact(&mut header))
        .is_ok()
        && &header[..16] == b"SQLite format 3\0"
        && header[18] == 2
        && header[19] == 2
}

fn percent_path(p: &Path) -> String {
    let abs = std::path::absolute(p).unwrap_or_else(|_| p.to_path_buf());
    abs.to_string_lossy()
        .bytes()
        .map(|b| match b {
            b'?' | b'#' | b'%' | 0x80.. => format!("%{b:02X}"),
            b => (b as char).to_string(),
        })
        .collect()
}
