//! Phase 0 integration test: proves the dependency set links and runs.
//!
//! This executes the same self-test as the `phase0-selftest` subcommand. It is
//! real, executed code (not dead-code-eliminated), so a passing `cargo test`
//! demonstrates the libraries are genuinely linked and functional.

#[test]
fn phase0_dependencies_link_and_run() {
    let report = sstp_usernet::phase0::run();
    print!("{}", report.render());
    assert!(
        report.all_ok(),
        "one or more Phase 0 checks failed:\n{}",
        report.render()
    );
}
