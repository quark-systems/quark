//! Read-only proof against the real GitHub: watches a pull request
//! for the merge cooldown through `&dyn Forge`, then reads it and
//! prints the reactions and thread resolution the cooldown uses.
//! Run with a pull request URL, e.g.
//! `cargo run -p quarkd --example cooldown_forge_read -- https://github.com/quark-systems/quark/pull/828`

use quarkd::forge::{Forge, GhForge};

#[tokio::main]
async fn main() {
    let url = std::env::args()
        .nth(1)
        .expect("usage: cooldown_forge_read <pull request URL>");
    let gh = GhForge::new("gh");
    let forge: &dyn Forge = &gh;
    forge.watch_cooldown(&url, true, true);
    let pr = forge
        .pull_request(&url)
        .await
        .expect("pull request read from GitHub");
    println!("url: {}", url);
    println!("state: {:?}", pr.state);
    println!("head_sha: {:?}", pr.head_sha);
    println!("reviews: {:?}", pr.reviews);
    println!("reactions: {:?}", pr.reactions);
    println!("thread_resolved: {:?}", pr.thread_resolved);
}
