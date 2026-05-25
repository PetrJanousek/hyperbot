//! Core error type shared across the contract.
//!
//! Fallible trait methods return [`Result<T>`], i.e. `core::result::Result<T,
//! Error>`. The variants are intentionally coarse-grained: implementors map
//! their own transport/SDK errors into these, and the app matches on them.
//! For ad-hoc context, [`Error::Other`] carries a free-form string (use
//! [`Error::other`] / [`Error::msg`]).

use thiserror::Error;

/// The crate-wide result alias used by every fallible contract method.
pub type Result<T> = core::result::Result<T, Error>;

/// Errors surfaced by [`MarketData`](crate::traits::MarketData) and
/// [`Execution`](crate::traits::Execution) implementations.
#[derive(Debug, Error)]
#[non_exhaustive]
pub enum Error {
    /// Network/transport failure talking to the venue or data source.
    #[error("network error: {0}")]
    Network(String),

    /// The venue rejected a request (e.g. bad order params, insufficient
    /// margin, symbol not tradable).
    #[error("venue rejected request: {0}")]
    VenueRejected(String),

    /// An order or query referenced something that does not exist
    /// (unknown order id, unknown symbol, etc.).
    #[error("not found: {0}")]
    NotFound(String),

    /// Authentication / signing failure (bad agent wallet, expired session).
    #[error("authentication error: {0}")]
    Auth(String),

    /// A response could not be parsed/deserialized into a domain type.
    #[error("deserialization error: {0}")]
    Deserialize(String),

    /// Configuration was missing or invalid.
    #[error("configuration error: {0}")]
    Config(String),

    /// Functionality is defined in the contract but not yet implemented by
    /// this particular backend. Stubs return this.
    #[error("not implemented: {0}")]
    NotImplemented(String),

    /// Escape hatch for anything not covered above.
    #[error("{0}")]
    Other(String),
}

impl Error {
    /// Construct an [`Error::Other`] from anything string-like.
    pub fn other(msg: impl Into<String>) -> Self {
        Error::Other(msg.into())
    }

    /// Alias for [`Error::other`], mirroring `anyhow::Error::msg` ergonomics.
    pub fn msg(msg: impl Into<String>) -> Self {
        Error::Other(msg.into())
    }
}
