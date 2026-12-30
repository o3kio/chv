//! Focused unit/integration coverage for the #1204 B4.3 QP-2 measured guest
//! memory block-size validator. These tests exercise pure validation only;
//! they do not run a guest, VMM, or host-mutating qualification command.

use chv_agent_runtime_ch::live_compute_granularity::{
    validate_live_memory_alignment, MeasuredMemoryBlockSize,
    LIVE_COMPUTE_UPDATE_MEMORY_GRANULARITY_UNALIGNED,
};
use chv_errors::ChvError;

fn refusal_code(error: &ChvError) -> &str {
    match error {
        ChvError::Precondition { code, .. } => code,
        _ => "",
    }
}

#[test]
fn qp2_parses_sysfs_block_size_and_accepts_aligned_target() {
    let block = MeasuredMemoryBlockSize::parse_sysfs_bytes("8000000\n")
        .expect("128 MiB sysfs hex measurement is valid");
    assert_eq!(block.bytes(), 128 * 1024 * 1024);
    validate_live_memory_alignment(2 * block.bytes(), block)
        .expect("aligned target is accepted without rounding");
}

#[test]
fn qp2_unaligned_target_is_rejected_not_rounded() {
    let block = MeasuredMemoryBlockSize::new(128 * 1024 * 1024).unwrap();
    let unaligned = 2 * block.bytes() + 4096;
    let error = validate_live_memory_alignment(unaligned, block)
        .expect_err("unaligned target must be rejected");
    assert_eq!(
        refusal_code(&error),
        LIVE_COMPUTE_UPDATE_MEMORY_GRANULARITY_UNALIGNED
    );
    let reason = match error {
        ChvError::Precondition { reason, .. } => reason,
        _ => String::new(),
    };
    assert!(reason.contains(&unaligned.to_string()));
    assert!(reason.contains("refusing to round"));
}

#[test]
fn qp2_missing_zero_and_invalid_measurements_fail_closed_unproven() {
    let unproven = cellhv_core_types::LIVE_COMPUTE_UPDATE_GRANULARITY_UNPROVEN;
    for raw in ["", " \n", "not-hex", "0", "0x0", "7"] {
        let error = MeasuredMemoryBlockSize::parse_sysfs_bytes(raw)
            .expect_err("missing/invalid/zero/non-power-of-two measurement must refuse");
        assert_eq!(refusal_code(&error), unproven, "raw={raw:?}");
    }
    for value in [0, 3, u64::MAX] {
        let error =
            MeasuredMemoryBlockSize::new(value).expect_err("zero/invalid block size must refuse");
        assert_eq!(refusal_code(&error), unproven, "value={value}");
    }
}
