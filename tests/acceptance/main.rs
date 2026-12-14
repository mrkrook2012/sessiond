//! Acceptance tests: one module per requirement of the MoSCoW list, named after its id
//! (`m01_...` to `m15_...`, `s01_...` to `s07_...`), so one requirement can be run with,
//! for example, `cargo test --test acceptance m09`.
//!
//! The tests drive the real `sessiond` binary against a daemon of their own. What only the
//! TUI offers is driven through the RPC client the TUI uses; the TUI itself (M7, S5) is not
//! tested.
//!
//! Tests that need a user systemd instance or fish skip themselves (printing `SKIPPED`)
//! when it is missing. Slow tests are `#[ignore]`d with the reason; run them with
//! `cargo test --test acceptance -- --ignored`.

mod support;

mod must_haves;
mod should_haves;
