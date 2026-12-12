//! Extra TLS roots for issue trackers' HTTP clients.
//!
//! reqwest trusts its built-in roots only. In a Quark Cluster, a core's GitHub
//! requests go through the cluster's egress gateway, which adds the token and so
//! presents its own certificate; the core's image names the bundle that trusts
//! it in `SSL_CERT_FILE` (as git, gh and Node read it). Its certificates are
//! added to the built-in roots, never in their place.

use std::sync::OnceLock;

/// The certificates in `SSL_CERT_FILE`, read once; none when it is unset or unreadable.
fn extra_roots() -> &'static [reqwest::Certificate] {
    static ROOTS: OnceLock<Vec<reqwest::Certificate>> = OnceLock::new();
    ROOTS.get_or_init(|| {
        std::env::var_os("SSL_CERT_FILE")
            .and_then(|path| std::fs::read(path).ok())
            .map(|pem| roots_from_pem(&pem))
            .unwrap_or_default()
    })
}

fn roots_from_pem(pem: &[u8]) -> Vec<reqwest::Certificate> {
    reqwest::Certificate::from_pem_bundle(pem).unwrap_or_else(|e| {
        tracing::warn!(error = %e, "SSL_CERT_FILE: not a PEM bundle; using the built-in roots only");
        Vec::new()
    })
}

/// `builder` trusting `SSL_CERT_FILE`'s certificates too.
pub fn with_extra_roots(builder: reqwest::ClientBuilder) -> reqwest::ClientBuilder {
    extra_roots()
        .iter()
        .cloned()
        .fold(builder, reqwest::ClientBuilder::add_root_certificate)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_bad_bundle_adds_nothing() {
        assert!(roots_from_pem(b"not a certificate").is_empty());
        assert!(roots_from_pem(b"").is_empty());
    }

    #[test]
    fn a_client_builds_with_the_extra_roots() {
        with_extra_roots(reqwest::Client::builder())
            .build()
            .unwrap();
    }
}
