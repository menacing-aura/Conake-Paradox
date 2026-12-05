//! Pipes: the first IPC primitive (PDX-008). A bounded kernel byte buffer
//! with blocking reads and writes, reached only through process handles.

use alloc::collections::VecDeque;
use alloc::sync::Arc;
use core::sync::atomic::{AtomicUsize, Ordering};

use paradox_abi::{errno, limits};

use crate::sched::wait::WaitQueue;
use crate::sync::IrqLock;

pub(crate) struct Pipe {
    buffer: IrqLock<VecDeque<u8>>,
    readers: AtomicUsize,
    writers: AtomicUsize,
    readable: WaitQueue,
    writable: WaitQueue,
}

/// One end of a pipe. Cloning an end (handle inheritance, DUP) counts as
/// another reader or writer; dropping the last writer signals EOF.
pub(crate) struct PipeEnd {
    pipe: Arc<Pipe>,
    writer: bool,
}

/// Create a pipe and return its (read, write) ends.
pub(crate) fn create() -> Option<(PipeEnd, PipeEnd)> {
    let mut buffer = VecDeque::new();
    buffer.try_reserve_exact(limits::PIPE_CAPACITY).ok()?;
    let pipe = Arc::new(Pipe {
        buffer: IrqLock::new(buffer),
        readers: AtomicUsize::new(1),
        writers: AtomicUsize::new(1),
        readable: WaitQueue::new(),
        writable: WaitQueue::new(),
    });
    Some((
        PipeEnd {
            pipe: pipe.clone(),
            writer: false,
        },
        PipeEnd { pipe, writer: true },
    ))
}

impl PipeEnd {
    /// Block until data or EOF; returns 0 at EOF.
    pub(crate) fn read(&self, out: &mut [u8]) -> Result<usize, i64> {
        let pipe = &self.pipe;
        pipe.readable
            .wait_until(|| {
                !pipe.buffer.lock().is_empty() || pipe.writers.load(Ordering::Acquire) == 0
            })
            .map_err(|_| errno::EINTR)?;
        let count = {
            let mut buffer = pipe.buffer.lock();
            let count = out.len().min(buffer.len());
            for (slot, byte) in out.iter_mut().zip(buffer.drain(..count)) {
                *slot = byte;
            }
            count
        };
        pipe.writable.wake_all();
        Ok(count)
    }

    /// Block until there is room, then write as much as fits.
    pub(crate) fn write(&self, data: &[u8]) -> Result<usize, i64> {
        let pipe = &self.pipe;
        pipe.writable
            .wait_until(|| {
                pipe.buffer.lock().len() < limits::PIPE_CAPACITY
                    || pipe.readers.load(Ordering::Acquire) == 0
            })
            .map_err(|_| errno::EINTR)?;
        if pipe.readers.load(Ordering::Acquire) == 0 {
            return Err(errno::EPIPE);
        }
        let count = {
            let mut buffer = pipe.buffer.lock();
            let count = data.len().min(limits::PIPE_CAPACITY - buffer.len());
            buffer.extend(&data[..count]);
            count
        };
        pipe.readable.wake_all();
        Ok(count)
    }

    pub(crate) fn is_writer(&self) -> bool {
        self.writer
    }
}

impl Clone for PipeEnd {
    fn clone(&self) -> Self {
        let counter = if self.writer {
            &self.pipe.writers
        } else {
            &self.pipe.readers
        };
        counter.fetch_add(1, Ordering::AcqRel);
        Self {
            pipe: self.pipe.clone(),
            writer: self.writer,
        }
    }
}

impl Drop for PipeEnd {
    fn drop(&mut self) {
        if self.writer {
            if self.pipe.writers.fetch_sub(1, Ordering::AcqRel) == 1 {
                self.pipe.readable.wake_all();
            }
        } else if self.pipe.readers.fetch_sub(1, Ordering::AcqRel) == 1 {
            self.pipe.writable.wake_all();
        }
    }
}
