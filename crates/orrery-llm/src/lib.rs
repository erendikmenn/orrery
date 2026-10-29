//! Outbound LLM calls of orrery
//! (`docs/adr/0013-an-orrery-side-llm-proxy-keeps-provider-keys-in-rust.md`).
//!
//! The LLM proxy of the `api` role decrypts a leased job's provider
//! credential and calls the provider through [`LlmClient`], so the key
//! never leaves the Rust process. This crate holds what makes that call
//! safe and bounded:
//!
//! - [`EgressPolicy`]: `https://` base URLs only (`http://` in local mode
//!   for an allowlisted host), and only public unicast addresses unless
//!   the operator allowlists a host or network;
//! - [`SafeConnector`]: resolves, checks every address, and connects to a
//!   checked one (so DNS cannot change between check and connection);
//! - [`LlmClient`]: one chat completion per call with connect and total
//!   timeouts and a response cap, redirects never followed, the key a
//!   sensitive header; [`reported_usage`] reads the provider's usage;
//! - [`check_extra_headers`]: what a credential's extra headers may be.

mod client;
mod connector;
mod headers;
mod policy;

pub use client::{
    CallError, ChatCall, LlmClient, LlmConfig, ProviderAnswer, Roots, TlsSetupError,
    parse_retry_after, reported_usage,
};
pub use connector::{ConnectError, Resolve, SafeConnector, StaticResolver, SystemResolver};
pub use headers::{
    InvalidHeaders, MAX_HEADERS, MAX_NAME_LEN, MAX_VALUE_LEN, check_extra_headers, forbidden_header,
};
pub use policy::{EgressError, EgressPolicy, InvalidAllowlist, MAX_BASE_URL_LEN, is_public};
