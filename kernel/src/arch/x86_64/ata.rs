//! Polled legacy ATA PIO for the primary master on the QEMU PC machine.

use core::arch::asm;
use core::cell::Cell;
use core::hint::spin_loop;
use core::sync::atomic::{AtomicU8, Ordering};

use crate::storage::{transfer_blocks, BlockDevice, BlockError, DeviceInfo};

use super::port::{inb, outb, outw};

const DATA: u16 = 0x1f0;
const COUNT: u16 = 0x1f2;
const LBA_LOW: u16 = 0x1f3;
const LBA_MID: u16 = 0x1f4;
const LBA_HIGH: u16 = 0x1f5;
const DEVICE_HEAD: u16 = 0x1f6;
const COMMAND: u16 = 0x1f7;
const ALT_STATUS_CONTROL: u16 = 0x3f6;

const DEVICE_BUSY: u8 = 1 << 7;
const DEVICE_READY: u8 = 1 << 6;
const DEVICE_FAULT: u8 = 1 << 5;
const DATA_REQUEST: u8 = 1 << 3;
const COMMAND_ERROR: u8 = 1;

const DISABLE_IRQ: u8 = 1 << 1;
const PRIMARY_MASTER: u8 = 0xa0;
const LBA_MODE: u8 = 1 << 6;

const READ_SECTORS: u8 = 0x20;
const WRITE_SECTORS: u8 = 0x30;
const FLUSH_CACHE: u8 = 0xe7;
const IDENTIFY_DEVICE: u8 = 0xec;

const SECTOR_BYTES: usize = 512;
const LBA28_BLOCKS: u64 = 1 << 28;
const POLL_LIMIT: usize = 100_000;
const IDLE: u8 = 0;
const CLAIMED: u8 = 1;
const TIMED_OUT: u8 = 2;

// The whole command sequence owns the primary channel. This is a try-lock:
// preemption stays enabled and contenders return Busy instead of waiting for
// the owner, which may be suspended on another kernel thread.
static CHANNEL_STATE: AtomicU8 = AtomicU8::new(IDLE);

pub(crate) struct AtaPio {
    info: DeviceInfo,
}

impl AtaPio {
    pub(crate) fn discover() -> Result<Option<Self>, BlockError> {
        let channel = PrimaryChannel::claim()?;
        let identify = match channel.identify() {
            Ok(identify) => identify,
            Err(BlockError::NoDevice) => return Ok(None),
            Err(error) => return Err(error),
        };

        let block_count =
            (u64::from(identify[60]) | (u64::from(identify[61]) << 16)).min(LBA28_BLOCKS);
        let lba_supported = identify[49] & (1 << 9) != 0;
        let sector_size_valid = identify[106] & 0xc000 == 0x4000;
        let large_logical_sector = identify[106] & (1 << 12) != 0;
        let sector_words = u32::from(identify[117]) | (u32::from(identify[118]) << 16);
        if !lba_supported
            || block_count == 0
            || (sector_size_valid && large_logical_sector && sector_words != 256)
        {
            return Err(BlockError::Unsupported);
        }

        let mut model = [b' '; 40];
        for (bytes, word) in model
            .as_chunks_mut::<2>()
            .0
            .iter_mut()
            .zip(&identify[27..47])
        {
            for (dest, byte) in bytes.iter_mut().zip(word.to_be_bytes()) {
                *dest = match byte {
                    0 => b' ',
                    b' '..=b'~' => byte,
                    _ => b'?',
                };
            }
        }

        let command_set_valid = identify[83] & 0xc000 == 0x4000;
        let supports_flush = command_set_valid && identify[83] & (1 << 12) != 0;
        Ok(Some(Self {
            info: DeviceInfo {
                block_count,
                block_size: SECTOR_BYTES as u64,
                model,
                // Only accept writes on devices with a known flush command.
                read_only: !supports_flush,
                supports_flush,
            },
        }))
    }
}

impl BlockDevice for AtaPio {
    fn info(&self) -> DeviceInfo {
        self.info
    }

    fn read_blocks(&self, lba: u64, buf: &mut [u8]) -> Result<(), BlockError> {
        let blocks = transfer_blocks(self.info, lba, buf.len())?;
        let channel = PrimaryChannel::claim()?;
        for (sector, bytes) in (lba..lba + blocks).zip(buf.as_chunks_mut::<SECTOR_BYTES>().0) {
            // Geometry bounds the requested sector to the 28-bit task file.
            channel.begin_sector(sector as u32, READ_SECTORS)?;
            for pair in bytes.as_chunks_mut::<2>().0 {
                *pair = channel.read_word().to_le_bytes();
            }
            channel.finish()?;
        }
        Ok(())
    }

    fn write_blocks(&self, lba: u64, buf: &[u8]) -> Result<(), BlockError> {
        let blocks = transfer_blocks(self.info, lba, buf.len())?;
        if self.info.read_only {
            return Err(BlockError::ReadOnly);
        }
        let channel = PrimaryChannel::claim()?;
        for (sector, bytes) in (lba..lba + blocks).zip(buf.as_chunks::<SECTOR_BYTES>().0) {
            channel.begin_sector(sector as u32, WRITE_SECTORS)?;
            for pair in bytes.as_chunks::<2>().0 {
                channel.write_word(u16::from_le_bytes(*pair));
            }
            channel.finish()?;
        }
        Ok(())
    }

    fn flush(&self) -> Result<(), BlockError> {
        if !self.info.supports_flush {
            return Err(BlockError::Unsupported);
        }
        let channel = PrimaryChannel::claim()?;
        channel.select(PRIMARY_MASTER | LBA_MODE)?;
        channel.write(COMMAND, FLUSH_CACHE);
        channel.finish()
    }
}

struct PrimaryChannel {
    timed_out: Cell<bool>,
}

impl PrimaryChannel {
    fn claim() -> Result<Self, BlockError> {
        match CHANNEL_STATE.compare_exchange(IDLE, CLAIMED, Ordering::Acquire, Ordering::Relaxed) {
            Ok(_) => Ok(Self {
                timed_out: Cell::new(false),
            }),
            Err(TIMED_OUT) => Err(BlockError::Timeout),
            Err(_) => Err(BlockError::Busy),
        }
    }

    fn identify(&self) -> Result<[u16; SECTOR_BYTES / 2], BlockError> {
        match self.read(ALT_STATUS_CONTROL) {
            0xff => return Err(BlockError::NoDevice),
            // The BIOS may have left the absent slave selected.
            0 => (),
            _ => self.wait(0, DATA_REQUEST, false)?,
        }
        self.write(DEVICE_HEAD, PRIMARY_MASTER);
        self.delay();
        self.write(ALT_STATUS_CONTROL, DISABLE_IRQ);
        self.wait(0, DATA_REQUEST, false)?;

        self.write(COUNT, 0);
        self.write(LBA_LOW, 0);
        self.write(LBA_MID, 0);
        self.write(LBA_HIGH, 0);
        self.write(COMMAND, IDENTIFY_DEVICE);
        self.delay();
        match self.wait(DATA_REQUEST, 0, true) {
            Err(BlockError::DeviceError) if self.read(LBA_MID) != 0 || self.read(LBA_HIGH) != 0 => {
                // Packet devices report a signature after rejecting IDENTIFY.
                return Err(BlockError::Unsupported);
            }
            result => result?,
        }

        let mut words = [0; SECTOR_BYTES / 2];
        for word in &mut words {
            *word = self.read_word();
        }
        self.finish()?;
        Ok(words)
    }

    fn select(&self, selector: u8) -> Result<(), BlockError> {
        // Change the task file only from a ready state with no pending data.
        self.wait(DEVICE_READY, DATA_REQUEST, false)?;
        self.write(DEVICE_HEAD, selector);
        self.delay();
        self.wait(DEVICE_READY, DATA_REQUEST, false)
    }

    fn begin_sector(&self, lba: u32, command: u8) -> Result<(), BlockError> {
        self.select(PRIMARY_MASTER | LBA_MODE | ((lba >> 24) as u8))?;
        self.write(COUNT, 1);
        self.write(LBA_LOW, lba as u8);
        self.write(LBA_MID, (lba >> 8) as u8);
        self.write(LBA_HIGH, (lba >> 16) as u8);
        self.write(COMMAND, command);
        self.delay();
        self.wait(DATA_REQUEST, 0, true)
    }

    fn finish(&self) -> Result<(), BlockError> {
        self.delay();
        self.wait(0, DATA_REQUEST, true)
    }

    fn delay(&self) {
        // Alternate status reads give the task file its selection/command
        // settling interval (at least 400 ns on legacy hardware).
        for _ in 0..16 {
            self.read(ALT_STATUS_CONTROL);
        }
    }

    fn wait(
        &self,
        required: u8,
        forbidden: u8,
        check_command_error: bool,
    ) -> Result<(), BlockError> {
        for _ in 0..POLL_LIMIT {
            let status = self.read(ALT_STATUS_CONTROL);
            if status == 0 || status == 0xff {
                return Err(BlockError::NoDevice);
            }
            if status & DEVICE_BUSY == 0 {
                if status & DEVICE_FAULT != 0 {
                    return Err(BlockError::DeviceFault);
                }
                // ERR can describe a previous command during selection.
                if check_command_error && status & COMMAND_ERROR != 0 {
                    return Err(BlockError::DeviceError);
                }
                if status & required == required && status & forbidden == 0 {
                    return Ok(());
                }
            }
            spin_loop();
        }
        // A lost handshake leaves the controller's transfer state uncertain.
        // Future callers stop here instead of sending another command.
        self.timed_out.set(true);
        Err(BlockError::Timeout)
    }

    fn read(&self, port: u16) -> u8 {
        // SAFETY: callers pass only task-file ports owned by this channel.
        unsafe { inb(port) }
    }

    fn write(&self, port: u16, value: u8) {
        // SAFETY: callers pass only task-file ports owned by this channel.
        unsafe { outb(port, value) };
    }

    fn read_word(&self) -> u16 {
        let value: u16;
        // SAFETY: this channel owns the ATA data port and confirmed DRQ.
        unsafe {
            asm!("in ax, dx", in("dx") DATA, out("ax") value, options(nomem, nostack, preserves_flags))
        };
        value
    }

    fn write_word(&self, value: u16) {
        // SAFETY: this channel owns the ATA data port and confirmed DRQ.
        unsafe { outw(DATA, value) };
    }
}

impl Drop for PrimaryChannel {
    fn drop(&mut self) {
        let state = if self.timed_out.get() {
            TIMED_OUT
        } else {
            IDLE
        };
        CHANNEL_STATE.store(state, Ordering::Release);
    }
}
