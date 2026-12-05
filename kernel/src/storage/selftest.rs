//! Destructive checks for the generated PDX-009 QEMU fixture only.

use super::{device, BlockDevice, BlockError};
use crate::{heap, memory, process, sched};

const BLOCK_SIZE: usize = 512;
const BLOCK_COUNT: u64 = 2048;
const FIXTURE_MODEL: &str = "PARADOX PDX009 TEST";
const SIGNATURE: &[u8] = b"PDX009-DISPOSABLE";
const WRITE_LBA: u64 = 64;
const MULTI_WRITE_LBA: u64 = 80;
const MULTI_BLOCKS: usize = 3;

pub(super) fn run() {
    let Some(disk) = device(0) else {
        report("skipped (no block device)");
        return;
    };
    let info = disk.info();
    if info.block_size != BLOCK_SIZE as u64
        || info.block_count != BLOCK_COUNT
        || info.model_name() != FIXTURE_MODEL
        || info.read_only
        || !info.supports_flush
    {
        report("skipped (unexpected fixture geometry or model)");
        return;
    }
    let mut first = [0; BLOCK_SIZE];
    if disk.read_blocks(0, &mut first).is_err() || first != pattern(0, 0) {
        report("skipped (fixture signature or pattern mismatch)");
        return;
    }

    let frames = memory::frame_stats().free;
    let heap_used = heap::stats().1;
    let processes = process::totals();
    let threads = sched::live_threads();

    let disk = disk.as_ref();
    verify_reads(disk);
    verify_bounds(disk);
    verify_writes(disk);
    exercise_io(disk);

    assert_eq!(memory::frame_stats().free, frames, "storage frame leak");
    assert_eq!(heap::stats().1, heap_used, "storage kernel heap leak");
    assert_eq!(process::totals(), processes, "storage process leak");
    assert_eq!(sched::live_threads(), threads, "storage thread leak");
    report("repeated I/O, timer progress, no leaks: PASS");
    report("PASS");
}

fn verify_reads(disk: &dyn BlockDevice) {
    for lba in [0, 7, BLOCK_COUNT - 1] {
        verify_block(disk, lba, 0);
    }
    let mut buffer = [0; BLOCK_SIZE * MULTI_BLOCKS];
    disk.read_blocks(35, &mut buffer).expect("multi-block read");
    for (index, bytes) in buffer.as_chunks::<BLOCK_SIZE>().0.iter().enumerate() {
        let lba = 35 + index as u64;
        assert!(*bytes == pattern(lba, 0), "read mismatch for LBA {lba}");
    }
    report("read patterns and last LBA: PASS");
}

fn verify_bounds(disk: &dyn BlockDevice) {
    let mut one = [0x57; BLOCK_SIZE];
    let mut two = [0x57; 2 * BLOCK_SIZE];
    for (lba, buffer) in [
        (BLOCK_COUNT, one.as_mut_slice()),
        (BLOCK_COUNT - 1, two.as_mut_slice()),
    ] {
        assert_eq!(disk.read_blocks(lba, buffer), Err(BlockError::OutOfRange));
        assert!(buffer.iter().all(|&byte| byte == 0x57));
        assert_eq!(disk.write_blocks(lba, buffer), Err(BlockError::OutOfRange));
    }
    assert_eq!(
        disk.read_blocks(u64::MAX, &mut one),
        Err(BlockError::Overflow)
    );
    assert_eq!(disk.write_blocks(u64::MAX, &one), Err(BlockError::Overflow));
    assert_eq!(
        disk.read_blocks(0, &mut one[..BLOCK_SIZE - 1]),
        Err(BlockError::InvalidBuffer)
    );
    assert_eq!(disk.write_blocks(0, &[]), Err(BlockError::InvalidBuffer));
    report("invalid requests and boundaries: PASS");
}

fn verify_writes(disk: &dyn BlockDevice) {
    verify_block(disk, WRITE_LBA, 0);
    for seed in [0x33, 0xa5] {
        disk.write_blocks(WRITE_LBA, &pattern(WRITE_LBA, seed))
            .expect("single-block write");
        disk.flush().expect("flush single-block write");
        verify_block(disk, WRITE_LBA, seed);
    }

    let mut buffer = [0; BLOCK_SIZE * MULTI_BLOCKS];
    for (index, bytes) in buffer
        .as_chunks_mut::<BLOCK_SIZE>()
        .0
        .iter_mut()
        .enumerate()
    {
        let lba = MULTI_WRITE_LBA + index as u64;
        verify_block(disk, lba, 0);
        *bytes = pattern(lba, 0x3c);
    }
    disk.write_blocks(MULTI_WRITE_LBA, &buffer)
        .expect("multi-block write");
    disk.flush().expect("flush multi-block write");
    for lba in MULTI_WRITE_LBA..MULTI_WRITE_LBA + MULTI_BLOCKS as u64 {
        verify_block(disk, lba, 0x3c);
    }
    verify_neighbors(disk);
    report("overwrite, flush and neighbors: PASS");
}

fn exercise_io(disk: &dyn BlockDevice) {
    let before = sched::ticks();
    for batch in 0..8 {
        for round in 0..8 {
            let seed = batch * 8 + round;
            disk.write_blocks(WRITE_LBA, &pattern(WRITE_LBA, seed))
                .expect("repeated write");
            verify_block(disk, WRITE_LBA, seed);
            verify_block(disk, 7 + u64::from(round), 0);
        }
        // Require a PIT wake between batches even if the emulated disk is
        // fast enough to complete several transfers within one timer tick.
        assert!(sched::sleep_ticks(1));
    }
    assert!(sched::ticks() - before >= 8, "PIT did not advance");
    disk.write_blocks(WRITE_LBA, &pattern(WRITE_LBA, 0xa5))
        .expect("restore final fixture pattern");
    disk.flush().expect("flush repeated writes");
    verify_block(disk, WRITE_LBA, 0xa5);
    verify_neighbors(disk);
}

fn verify_neighbors(disk: &dyn BlockDevice) {
    for lba in [
        WRITE_LBA - 1,
        WRITE_LBA + 1,
        MULTI_WRITE_LBA - 1,
        MULTI_WRITE_LBA + MULTI_BLOCKS as u64,
    ] {
        verify_block(disk, lba, 0);
    }
}

fn verify_block(disk: &dyn BlockDevice, lba: u64, seed: u8) {
    let mut actual = [0; BLOCK_SIZE];
    disk.read_blocks(lba, &mut actual).expect("fixture read");
    assert!(actual == pattern(lba, seed), "read mismatch for LBA {lba}");
}

fn pattern(lba: u64, seed: u8) -> [u8; BLOCK_SIZE] {
    let mut bytes = [0; BLOCK_SIZE];
    // The first eight bytes identify the LBA even when the rest repeats.
    for (byte, lba_byte) in bytes.iter_mut().zip(lba.to_le_bytes()) {
        *byte = lba_byte ^ seed;
    }
    for (index, byte) in bytes.iter_mut().enumerate().skip(8) {
        *byte = (lba * 17 + index as u64 * 29 + (index as u64 >> 8) * 5 + u64::from(seed)) as u8;
    }
    if lba == 0 {
        bytes[..SIGNATURE.len()].copy_from_slice(SIGNATURE);
    }
    bytes
}

fn report(message: &str) {
    sched::print_line(format_args!("[paradox] storage test: {message}"));
}
