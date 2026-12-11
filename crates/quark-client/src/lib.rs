//! What every Quark client shares (client connections design, step 3).
//!
//! - [`store`]: the connection list on disk. On a Mac the desktop app and
//!   QuarkBar read and write the same `connections.json`, with no secrets in
//!   it, a `connections.lock` beside it, and a change notification after each
//!   write. No app group, so builds run from source work the same.
//! - [`secrets`]: one secret per connection (or per Quark Cloud sign-in) in
//!   the login Keychain, or a 0600 file for development builds.
//! - [`cloud`]: Quark Cloud sign-in and tokens for its Clusters. Refreshing
//!   rotates the refresh token and a reused one revokes the sign-in, so a
//!   refresh holds the store's lock and re-reads the secret first: the other
//!   app may have just rotated it.
//!
//! QuarkKit (mac/Sources/QuarkKit) implements the same file, lock, Keychain
//! items and notification in Swift; `tests/vectors` holds what both check.

pub mod cloud;
pub mod secrets;
pub mod store;

pub use cloud::{Cloud, DataPlaneEntry, DataPlaneToken, DeviceCode};
pub use secrets::{default_secrets, FileSecrets, KeychainSecrets, Secrets};
pub use store::{Connection, ConnectionKind, Store};
