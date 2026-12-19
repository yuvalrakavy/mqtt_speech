//! Every wait in the bridge names a row of `docs/wait-registry.md`.

#[test]
fn every_wait_is_registered() {
    wait_lint::assert_registered(env!("CARGO_MANIFEST_DIR"), &["src"], "docs/wait-registry.md");
}
