# Vidocq

Rust foundation for the Windows desktop rebuild. The core defines the discovery engine contract and normalizes public profile matches with seed exclusion and engine provenance.

Run `cargo test --workspace --locked` to verify the core.

The first release still requires a native desktop workflow, the bundled Sherlock worker, local history, and evaluation against the owner's original authorized ground truth.
