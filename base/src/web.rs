use std::{io, net::SocketAddr, net::TcpListener, path::PathBuf};

use axum::Router;
use axum_server::{tls_rustls::RustlsConfig, Handle};
use serde::Deserialize;
use tokio_util::sync::CancellationToken;

#[derive(Clone, Debug, Deserialize)]
pub struct ServerTlsFiles {
    pub certificate_path: PathBuf,
    pub private_key_path: PathBuf,
}

impl ServerTlsFiles {
    pub async fn load(&self) -> io::Result<RustlsConfig> {
        if rustls::crypto::CryptoProvider::get_default().is_none() {
            let _ = rustls::crypto::ring::default_provider().install_default();
        }
        RustlsConfig::from_pem_file(&self.certificate_path, &self.private_key_path).await
    }
}

pub async fn serve(
    listener: TcpListener,
    router: Router,
    tls: Option<RustlsConfig>,
    cancel: CancellationToken,
) -> io::Result<()> {
    listener.set_nonblocking(true)?;
    let handle = Handle::new();
    let shutdown = handle.clone();
    let shutdown_task = tokio::spawn(async move {
        cancel.cancelled().await;
        shutdown.graceful_shutdown(None);
    });
    let router = router.into_make_service_with_connect_info::<SocketAddr>();
    let result = async {
        match tls {
            Some(tls) => {
                axum_server::from_tcp_rustls(listener, tls)?
                    .handle(handle)
                    .serve(router)
                    .await
            }
            None => {
                axum_server::from_tcp(listener)?
                    .handle(handle)
                    .serve(router)
                    .await
            }
        }
    }
    .await;
    shutdown_task.abort();
    result
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn plain_listener_serves_and_shuts_down() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let address = listener.local_addr().unwrap();
        let cancel = CancellationToken::new();
        let app = Router::new().route("/", axum::routing::get(|| async { "ready" }));
        let task = tokio::spawn(serve(listener, app, None, cancel.clone()));
        let response = reqwest::Client::new()
            .get(format!("http://{address}/"))
            .timeout(std::time::Duration::from_secs(5))
            .send()
            .await
            .unwrap();
        assert_eq!(response.text().await.unwrap(), "ready");
        cancel.cancel();
        task.await.unwrap().unwrap();
    }

    #[tokio::test]
    async fn configured_invalid_tls_is_rejected() {
        let invalid = PathBuf::from(concat!(env!("CARGO_MANIFEST_DIR"), "/Cargo.toml"));
        let tls = ServerTlsFiles {
            certificate_path: invalid.clone(),
            private_key_path: invalid,
        };
        assert!(tls.load().await.is_err());
    }
}
