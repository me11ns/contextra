//! # Modul: net
//!
//! **Zweck:** Annahmeschleife mit TLS, begrenzter Verbindungszahl und geordnetem Ende: Nach dem
//! Stoppsignal wird nichts mehr angenommen, laufende Anfragen werden innerhalb der Frist zu Ende
//! beantwortet.

use std::sync::Arc;
use std::time::Duration;

use axum::Router;
use hyper::server::conn::http1;
use hyper_util::rt::{TokioIo, TokioTimer};
use hyper_util::service::TowerToHyperService;
use tokio::io::{AsyncRead, AsyncWrite};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::{watch, Semaphore};
use tokio::task::JoinSet;
use tokio_rustls::TlsAcceptor;

use crate::config::Limits;

/// Pause nach einem Annahmefehler, etwa bei erschöpften Dateideskriptoren.
const ACCEPT_BACKOFF: Duration = Duration::from_millis(100);

pub(crate) async fn serve(
    listener: TcpListener,
    tls: Option<TlsAcceptor>,
    router: Router,
    limits: Limits,
    mut stop: watch::Receiver<bool>,
) {
    let slots = Arc::new(Semaphore::new(limits.max_connections));
    let mut connections = JoinSet::new();
    // Eigene Kopie für die Verbindungen; `stop` ist im `select!` geborgt.
    let watched = stop.clone();
    loop {
        let accepted = async {
            let slot = Arc::clone(&slots).acquire_owned().await;
            (slot, listener.accept().await)
        };
        tokio::select! {
            biased;
            () = stopped(&mut stop) => break,
            Some(_) = connections.join_next() => {}
            (slot, accepted) = accepted => {
                let Ok(slot) = slot else { break };
                match accepted {
                    Ok((stream, _)) => {
                        let connection = connection(
                            stream,
                            tls.clone(),
                            router.clone(),
                            limits.request_timeout(),
                            watched.clone(),
                        );
                        connections.spawn(async move {
                            let _slot = slot;
                            connection.await;
                        });
                    }
                    Err(e) => {
                        tracing::warn!(error = %e, "Verbindung nicht angenommen");
                        tokio::time::sleep(ACCEPT_BACKOFF).await;
                    }
                }
            }
        }
    }
    drop(listener);
    let drained = async { while connections.join_next().await.is_some() {} };
    if tokio::time::timeout(limits.shutdown_grace(), drained)
        .await
        .is_err()
    {
        tracing::warn!(
            open = connections.len(),
            "Frist zum Beenden abgelaufen; Verbindungen werden abgebrochen"
        );
        connections.shutdown().await;
    }
}

/// Wartet auf das Stoppsignal; ein verschwundener Sender gilt ebenso. Gibt den Lese-Guard des
/// Kanals sofort frei.
async fn stopped(stop: &mut watch::Receiver<bool>) {
    match stop.wait_for(|stop| *stop).await {
        Ok(_) | Err(_) => {}
    }
}

/// Eine Verbindung; `timeout` gilt für TLS-Aufbau, Kopfzeilen und Leerlauf.
async fn connection(
    stream: TcpStream,
    tls: Option<TlsAcceptor>,
    router: Router,
    timeout: Duration,
    mut stop: watch::Receiver<bool>,
) {
    match tls {
        None => http(stream, router, timeout, stop).await,
        Some(tls) => {
            let handshake = tokio::time::timeout(timeout, tls.accept(stream));
            let watched = stop.clone();
            tokio::select! {
                () = stopped(&mut stop) => {}
                accepted = handshake => match accepted {
                    Ok(Ok(stream)) => http(stream, router, timeout, watched).await,
                    Ok(Err(e)) => tracing::debug!(error = %e, "TLS-Aufbau gescheitert"),
                    Err(_) => tracing::debug!("TLS-Aufbau überschritt die Zeitgrenze"),
                }
            }
        }
    }
}

async fn http<S>(stream: S, router: Router, timeout: Duration, mut stop: watch::Receiver<bool>)
where
    S: AsyncRead + AsyncWrite + Unpin,
{
    let connection = http1::Builder::new()
        .timer(TokioTimer::new())
        .header_read_timeout(timeout)
        .serve_connection(TokioIo::new(stream), TowerToHyperService::new(router));
    let mut connection = std::pin::pin!(connection);
    let result = tokio::select! {
        result = connection.as_mut() => result,
        () = stopped(&mut stop) => {
            connection.as_mut().graceful_shutdown();
            connection.await
        }
    };
    if let Err(e) = result {
        tracing::debug!(error = %e, "Verbindung mit Fehler beendet");
    }
}
