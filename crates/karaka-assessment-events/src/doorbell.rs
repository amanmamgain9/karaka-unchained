//! The doorbell: one connection that `LISTEN`s on `assessment_work`, and
//! wakes every worker at each notification. (Play This Life: `index.mjs`,
//! its `sql.listen("assessment_work", wake, onlisten)`.)
//!
//! Completions are saved elsewhere, so the worker hears of new work only
//! this way. The first `LISTEN` marks the doorbell listening; every one
//! after it, once the connection was lost and made again, wakes the
//! workers, since a notification sent meanwhile was lost. A refused
//! connection or `LISTEN` is retried every 10 s: during a hot swap the old
//! runtime still holds the role's connections, so the first can be
//! refused.

use std::sync::Arc;
use std::time::Duration;

use futures_util::StreamExt;
use karaka_session_postgres::Tls;
use karaka_session_postgres::connection::{AsyncMessage, connect};
use tokio::sync::mpsc;

use crate::{Log, Streams};

/// The channel the app notifies.
pub const CHANNEL: &str = "assessment_work";

/// How long a refused doorbell waits before trying again.
pub const RETRY: Duration = Duration::from_secs(10);

/// Keeps the doorbell ringing for the runtime's life.
pub fn ring(streams: Arc<Streams>, url: String, tls: Tls, log: Log) {
    tokio::spawn(async move {
        loop {
            match listen(&streams, &url, &tls).await {
                // The connection ended: make it again at once.
                Ok(()) => continue,
                Err(error) => {
                    log(&format!(
                        "Assessment doorbell is unavailable; retrying in 10 s. {error}"
                    ));
                    tokio::time::sleep(RETRY).await;
                }
            }
        }
    });
}

/// One connection: `LISTEN`, then a wake per notification until it ends.
async fn listen(streams: &Streams, url: &str, tls: &Tls) -> Result<(), String> {
    let (client, mut messages) = connect(url, tls, "karaka-assessment-events").await?;
    let (notified, mut notifications) = mpsc::unbounded_channel();
    let pump = tokio::spawn(async move {
        while let Some(message) = messages.next().await {
            match message {
                Ok(AsyncMessage::Notification(notification)) => {
                    let _ = notified.send(notification.channel().to_owned());
                }
                Ok(_) => {}
                Err(_) => break,
            }
        }
    });
    if let Err(error) = client.batch_execute(&format!("LISTEN {CHANNEL}")).await {
        pump.abort();
        return Err(karaka_session_postgres::connection::describe(&error));
    }
    // After the first, a doorbell may have been missed.
    if streams.listened() {
        streams.wake();
    }
    while let Some(channel) = notifications.recv().await {
        if channel == CHANNEL {
            streams.wake();
        }
    }
    drop(client);
    Ok(())
}
