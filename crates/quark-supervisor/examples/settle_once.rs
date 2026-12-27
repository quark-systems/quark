//! Run the real [`quark_supervisor::opencode_settle::settle`] once,
//! for a proof in an isolated OpenCode home:
//! `settle_once <opencode.db> <session> <deadline_ms|->`.

use std::sync::atomic::AtomicBool;
use std::time::SystemTime;

#[tokio::main]
async fn main() {
    let mut args = std::env::args().skip(1);
    let db = std::path::PathBuf::from(args.next().expect("db path"));
    let session = args.next().expect("session id");
    let deadline = match args.next().as_deref() {
        Some("-") | None => None,
        Some(ms) => {
            Some(SystemTime::UNIX_EPOCH + std::time::Duration::from_millis(ms.parse().unwrap()))
        }
    };
    let outcome =
        quark_supervisor::opencode_settle::settle(&db, &session, deadline, &AtomicBool::new(false))
            .await;
    println!("{outcome:?}");
}
