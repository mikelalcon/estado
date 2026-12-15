//! Bidirectional external tracker sync engine (Phase 4 / 80 & Phase 5 / 83).
//!
//! Provides:
//! - [`aead`]: AES-256-GCM secret encryption bound to contextual AAD
//! - [`store`]: SQLite WAL sync metadata, cursor, human-only quarantine, and webhook dedup store
//! - [`redactor`]: Mandatory outbound secret redactor & [`redactor::RedactingConnector`]
//! - [`managed_block`]: Byte-for-byte human prose-preserving managed block splicer (`<= 8 KiB`)
//! - [`trust`]: Strict inbound trust allowlist & human-only quarantine air-gap
//! - [`connector`] & [`engine`]: Async `SyncConnector`, push/poll workers, 3-way conflict resolution, Harness Safety Clamp
//! - [`github`]: GitHub Issues / GA Sub-issues / GraphQL `userContentEdits` / Draft PR connector + mock transport
//! - [`code_modes`]: `local_git` / `github` code modes, task branching, `checkpoint`, and zero-history `resume`

pub mod aead;
pub mod code_modes;
pub mod connector;
pub mod engine;
pub mod error;
pub mod github;
pub mod linear;
pub mod managed_block;
pub mod redactor;
pub mod store;
pub mod trust;
pub mod webhooks;
