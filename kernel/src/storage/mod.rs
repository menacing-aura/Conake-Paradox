//! Kernel-owned block devices and their controller-independent registry.

mod selftest;

use alloc::sync::Arc;

use crate::arch::x86_64::ata::AtaPio;
use crate::{sched, sync::IrqLock};

const MAX_DEVICES: usize = 4;
const MAX_TRANSFER_BLOCKS: u64 = 128;

#[derive(Clone, Copy)]
pub(crate) struct DeviceInfo {
    pub block_count: u64,
    pub block_size: u64,
    pub model: [u8; 40],
    pub read_only: bool,
    pub supports_flush: bool,
}

impl DeviceInfo {
    pub(crate) fn model_name(&self) -> &str {
        let model = core::str::from_utf8(&self.model)
            .unwrap_or("")
            .trim_matches([' ', '\0']);
        if model.is_empty() {
            "unknown"
        } else {
            model
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum BlockError {
    InvalidBuffer,
    Overflow,
    OutOfRange,
    ReadOnly,
    Busy,
    Timeout,
    DeviceFault,
    DeviceError,
    Unsupported,
    NoDevice,
}

/// Synchronous controller interface for kernel threads. Buffer lengths are
/// exact, nonempty multiples of the logical block size. A failed transfer
/// may have completed earlier blocks. Flush is a separate operation.
pub(crate) trait BlockDevice: Send + Sync {
    fn info(&self) -> DeviceInfo;
    fn read_blocks(&self, lba: u64, buffer: &mut [u8]) -> Result<(), BlockError>;
    fn write_blocks(&self, lba: u64, buffer: &[u8]) -> Result<(), BlockError>;
    fn flush(&self) -> Result<(), BlockError>;
}

/// Validate geometry and the full request before the driver touches hardware.
pub(crate) fn transfer_blocks(info: DeviceInfo, lba: u64, bytes: usize) -> Result<u64, BlockError> {
    let block_size = usize::try_from(info.block_size).map_err(|_| BlockError::InvalidBuffer)?;
    if block_size == 0 || bytes == 0 || !bytes.is_multiple_of(block_size) {
        return Err(BlockError::InvalidBuffer);
    }
    let blocks = (bytes / block_size) as u64;
    if blocks > MAX_TRANSFER_BLOCKS {
        return Err(BlockError::InvalidBuffer);
    }
    let end = lba.checked_add(blocks).ok_or(BlockError::Overflow)?;
    if end > info.block_count {
        return Err(BlockError::OutOfRange);
    }
    Ok(blocks)
}

static DEVICES: IrqLock<[Option<Arc<dyn BlockDevice>>; MAX_DEVICES]> =
    IrqLock::new([const { None }; MAX_DEVICES]);

/// Clone a registry reference without holding the registry lock during I/O.
pub(crate) fn device(index: usize) -> Option<Arc<dyn BlockDevice>> {
    DEVICES.lock().get(index)?.clone()
}

pub(crate) fn info(index: usize) -> Option<DeviceInfo> {
    Some(device(index)?.info())
}

fn register(device: Arc<dyn BlockDevice>) -> Option<usize> {
    let mut devices = DEVICES.lock();
    let index = devices.iter().position(Option::is_none)?;
    devices[index] = Some(device);
    Some(index)
}

/// Probe the reference PC controller once after paging and scheduling are live.
pub(crate) fn init() {
    if !crate::arch::x86_64::platform::is_qemu_tcg() {
        sched::print_line(format_args!(
            "[paradox] storage: ATA probe skipped outside QEMU TCG"
        ));
        return;
    }

    match AtaPio::discover() {
        Ok(Some(disk)) => {
            let info = disk.info();
            if let Some(index) = register(Arc::new(disk)) {
                sched::print_line(format_args!(
                    "[paradox] storage: ata-pio primary-master device={index} model=\"{}\" blocks={} block_size={} read_only={} flush={}",
                    info.model_name(), info.block_count, info.block_size, info.read_only, info.supports_flush,
                ));
            } else {
                sched::print_line(format_args!("[paradox] storage: registry full"));
            }
        }
        Ok(None) => sched::print_line(format_args!(
            "[paradox] storage: no ATA primary-master disk"
        )),
        Err(error) => {
            sched::print_line(format_args!(
                "[paradox] storage: ATA probe failed: {error:?}"
            ));
        }
    }

    if cfg!(feature = "test-storage") {
        selftest::run();
    }
}
