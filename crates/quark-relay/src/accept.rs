//! `quark-relay accept`: the relay on a Quark Cluster's worker host.
//!
//! Actors in a Quark Cluster can't open a connection out (Substrate's egress
//! takes only HTTP), so the worker host can't dial its core as a cloud node
//! does ([`crate::dial`]). The Cluster's gateway joins them instead: it
//! knocks on the core for the worker host, then connects to this listener
//! on the worker host's loopback (through its workspace-pairing bridge) and
//! copies bytes. Each connection is one link, served as on a carrier.
//!
//! A newer connection replaces the one being served: after the gateway
//! restarts or the core relinks, the old link's listen port must be freed
//! for the new one.

use std::net::SocketAddr;

use tokio::net::TcpListener;

/// Accept links on `listen` (loopback) for good, serving the newest.
pub async fn run(listen: SocketAddr, listen_port: u16) -> std::io::Result<()> {
    let listener = TcpListener::bind(listen).await?;
    tracing::info!(addr = %listener.local_addr()?, "waiting for the core's link");
    serve(listener, listen_port).await
}

/// [`run`] on a bound listener.
pub async fn serve(listener: TcpListener, listen_port: u16) -> std::io::Result<()> {
    let mut current: Option<(std::net::TcpStream, tokio::task::JoinHandle<()>)> = None;
    loop {
        let (stream, peer) = listener.accept().await?;
        if let Some((old, task)) = current.take() {
            // Ending its input ends the old link the way a closed carrier
            // does, which frees the workers' port for the new one.
            let _ = old.shutdown(std::net::Shutdown::Both);
            let _ = tokio::time::timeout(std::time::Duration::from_secs(5), task).await;
        }
        stream.set_nodelay(true)?;
        let std = stream.into_std()?;
        let handle = std.try_clone()?;
        let stream = tokio::net::TcpStream::from_std(std)?;
        tracing::info!(peer = %peer, "linked to the core");
        let task = tokio::spawn(async move {
            let (r, w) = stream.into_split();
            match crate::server::serve(r, w, listen_port).await {
                Ok(()) => tracing::info!("the link closed"),
                Err(e) => tracing::warn!("the link ended: {e}"),
            }
        });
        current = Some((handle, task));
    }
}
