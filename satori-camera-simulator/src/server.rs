use crate::cli::StreamFormat;
use miette::{IntoDiagnostic, Result, WrapErr};
use std::{net::SocketAddr, sync::Arc};
use tokio::{net::TcpListener, sync::watch, task::JoinHandle};
use tracing::{error, info};
use xiu_core::hub::Hub;

/// Number of GOPs a newly attached RTMP player starts from. `1` starts at
/// the most recent keyframe, which minimizes start-up latency for a live
/// simulator stream.
const RTMP_GOP_NUM: usize = 1;

/// A running RTSP or RTMP server that serves the streams published to a
/// [`Hub`].
pub struct StreamingServer {
    /// URL clients can connect to, including the configured stream path.
    pub url: String,
    shutdown_tx: watch::Sender<bool>,
    task: JoinHandle<()>,
}

impl StreamingServer {
    /// Spawns the server task for `format` on the already-bound `listener`.
    ///
    /// # Errors
    ///
    /// Returns an error if the listener has no local address.
    pub fn start(
        format: StreamFormat,
        listener: TcpListener,
        hub: Arc<Hub>,
        stream_path: &str,
    ) -> Result<Self> {
        let local_addr = listener
            .local_addr()
            .into_diagnostic()
            .wrap_err("failed to determine listening address")?;
        let (shutdown_tx, shutdown_rx) = watch::channel(false);
        let (scheme, task) = match format {
            StreamFormat::Rtsp => (
                "rtsp",
                tokio::spawn(async move {
                    if let Err(e) = xrtsp::rtsp::RtspServer::serve_listener_with_shutdown(
                        listener,
                        hub,
                        None,
                        shutdown_rx,
                    )
                    .await
                    {
                        error!("RTSP server error: {e}");
                    }
                    info!("RTSP server stopped");
                }),
            ),
            StreamFormat::Rtmp => (
                "rtmp",
                tokio::spawn(async move {
                    if let Err(e) = rtmp::rtmp::RtmpServer::serve_listener(
                        listener,
                        hub,
                        RTMP_GOP_NUM,
                        None,
                        None,
                        shutdown_rx,
                    )
                    .await
                    {
                        error!("RTMP server error: {e}");
                    }
                    info!("RTMP server stopped");
                }),
            ),
        };
        Ok(Self {
            url: format!("{scheme}://{local_addr}/{stream_path}"),
            shutdown_tx,
            task,
        })
    }

    /// Stops accepting new connections and waits for the accept loop to exit.
    pub async fn shutdown(self) {
        let _ = self.shutdown_tx.send(true);
        let _ = self.task.await;
    }
}

/// Binds a TCP listener for the streaming server.
///
/// # Errors
///
/// Returns an error if the address cannot be bound.
pub async fn bind_listener(address: SocketAddr) -> Result<TcpListener> {
    TcpListener::bind(address)
        .await
        .into_diagnostic()
        .wrap_err_with(|| format!("failed to bind {address}"))
}
