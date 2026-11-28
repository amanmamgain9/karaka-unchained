//! A connection of its own, under the store's URL and TLS rules, for a
//! plugin that needs Postgres beside the store, such as Play This Life's
//! assessment doorbell, which `LISTEN`s.

use std::pin::Pin;

use futures_util::Stream;
pub use tokio_postgres::{AsyncMessage, Client, Notification};
use tokio_postgres::{Config, NoTls};

use crate::Tls;
use crate::address::{self, Address};
pub use crate::store::describe;
use crate::tls::{MakeRustls, client_config};

/// What a connection says unasked, notifications among it, until it ends;
/// polling it is what runs the connection.
pub type Messages = Pin<Box<dyn Stream<Item = Result<AsyncMessage, tokio_postgres::Error>> + Send>>;

/// Refuses a URL the store would refuse, in its words: not Postgres, TLS
/// off outside loopback, or Supabase's transaction pooler.
///
/// # Errors
///
/// The store's messages.
pub fn check_url(url: &str, tls: &Tls) -> Result<(), String> {
    let address = Address::parse(url)?;
    // The identifiers are the store's; a lone connection has none.
    address::check(&address, *tls != Tls::Off, ["a", "a", "a"])
}

/// Connects to `url` with `tls`, named `application_name`. The client and
/// the connection's messages, which must be polled for the client to work.
///
/// # Errors
///
/// [`check_url`]'s refusals, a CA that doesn't read, or the connection's
/// failure.
pub async fn connect(
    url: &str,
    tls: &Tls,
    application_name: &str,
) -> Result<(Client, Messages), String> {
    check_url(url, tls)?;
    let mut config: Config = url
        .parse()
        .map_err(|error: tokio_postgres::Error| describe(&error))?;
    config.application_name(application_name);
    match tls {
        Tls::Off => {
            config.ssl_mode(tokio_postgres::config::SslMode::Disable);
            let (client, mut connection) = config
                .connect(NoTls)
                .await
                .map_err(|error| describe(&error))?;
            let messages = futures_util::stream::poll_fn(move |cx| connection.poll_message(cx));
            Ok((client, Box::pin(messages)))
        }
        Tls::Verified { ca } => {
            config.ssl_mode(tokio_postgres::config::SslMode::Require);
            let rustls = client_config(ca.as_deref())?;
            let (client, mut connection) = config
                .connect(MakeRustls::new(rustls))
                .await
                .map_err(|error| describe(&error))?;
            let messages = futures_util::stream::poll_fn(move |cx| connection.poll_message(cx));
            Ok((client, Box::pin(messages)))
        }
    }
}
