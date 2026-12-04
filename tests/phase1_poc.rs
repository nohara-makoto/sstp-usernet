//! Phase 1 integration test: user-mode NAT PoC without TUN/TAP.
//!
//! Exercises the real relay path (raw IPv4 <-> OS sockets) so a passing
//! `cargo test` demonstrates the Phase 1 capability, not just compilation.

#[test]
fn phase1_user_mode_nat_poc() {
    let report = sstp_usernet::poc_phase1::run();
    print!("{}", report.render());
    assert!(
        report.all_ok(),
        "one or more Phase 1 PoC checks failed:\n{}",
        report.render()
    );
}
