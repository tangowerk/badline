//! Klaus Dormann's 6502 functional test (external test data, `cargo xtask fetch`).
//! Success = PC traps at $3469 (`jmp *`); any other trap is a failure.

use std::path::PathBuf;

use badline_core::machine::{BareMachine, StopReason};

#[test]
fn dormann_functional_test() {
    let path = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../../testdata/dormann/6502_functional_test.bin");
    let Ok(bin) = std::fs::read(&path) else {
        eprintln!(
            "SKIPPED: {} missing – run `cargo xtask fetch`",
            path.display()
        );
        return;
    };
    let mut m = BareMachine::new();
    m.load(0x0000, &bin);
    m.cpu.set_pc(0x0400);
    let stop = m.run(200_000_000);
    eprintln!("dormann: {stop:?} after {} cycles", m.cpu.cycles);
    assert_eq!(
        stop,
        StopReason::Trap(0x3469),
        "trapped at the wrong address"
    );
}
