//! PDX-010 single-volume VFS and open-file descriptions.

mod disk;

use alloc::sync::Arc;
use core::cmp::min;

use paradox_abi::{errno, fs, DirEntry, FileStat};

use crate::storage::{self, BlockDevice, BlockError};
use crate::sync::IrqLock;

use disk::{Node, SECTOR};

static VOLUME: IrqLock<Option<Volume>> = IrqLock::new(None);

struct Volume {
    device: Arc<dyn BlockDevice>,
    nodes: [Node; fs::MAX_NODES],
    healthy: bool,
}

/// Attempt a read-only mount after the PDX-009 probe. Provisioning is a
/// host-side test action. An absent, unmatched, or invalid volume stays offline.
pub(crate) fn init() {
    let Some(device) = storage::device(0) else {
        return;
    };
    let info = device.info();
    if info.model_name() != disk::MODEL
        || info.block_size != SECTOR as u64
        || info.block_count != disk::BLOCKS
        || !info.supports_flush
        || info.read_only
    {
        return;
    }

    match Volume::mount(device) {
        Ok(Some(volume)) => {
            *VOLUME.lock() = Some(volume);
            crate::sched::print_line(format_args!("[paradox] vfs: mounted PDX-010 fixture"));
        }
        Ok(None) => {
            crate::sched::print_line(format_args!("[paradox] vfs: fixture identity mismatch"));
        }
        Err(error) => crate::sched::print_line(format_args!(
            "[paradox] vfs: rejected invalid PDX-010 filesystem ({error})"
        )),
    }
}

impl Volume {
    fn mount(device: Arc<dyn BlockDevice>) -> Result<Option<Self>, i64> {
        let mut sector = [0; SECTOR];
        device.read_blocks(0, &mut sector).map_err(|_| errno::EIO)?;
        if !disk::fixture_identity(&sector) {
            return Ok(None);
        }
        device
            .read_blocks(disk::SUPER, &mut sector)
            .map_err(|_| errno::EIO)?;
        if !disk::valid_super(&sector) {
            return Err(errno::EINVAL);
        }

        let mut nodes = [Node::EMPTY; fs::MAX_NODES];
        for (index, node) in nodes.iter_mut().enumerate() {
            device
                .read_blocks(disk::FIRST_NODE + index as u64, &mut sector)
                .map_err(|_| errno::EIO)?;
            *node = Node::decode(&sector, index).ok_or(errno::EINVAL)?;
        }
        for (index, node) in nodes.iter().enumerate().skip(1) {
            if node.kind == 0 {
                continue;
            }
            if nodes[1..index].iter().any(|other| {
                other.kind != 0 && other.parent == node.parent && other.name() == node.name()
            }) {
                return Err(errno::EINVAL);
            }
            let mut parent = usize::from(node.parent);
            for _ in 0..fs::MAX_NODES {
                if !nodes[parent].directory() {
                    return Err(errno::EINVAL);
                }
                if parent == 0 {
                    break;
                }
                parent = usize::from(nodes[parent].parent);
            }
            if parent != 0 {
                return Err(errno::EINVAL);
            }
        }

        Ok(Some(Self {
            device,
            nodes,
            healthy: true,
        }))
    }

    fn child(&self, parent: usize, name: &[u8]) -> Result<Option<usize>, i64> {
        if !self.nodes[parent].directory() {
            return Err(errno::ENOTDIR);
        }
        Ok(self
            .nodes
            .iter()
            .enumerate()
            .skip(1)
            .find_map(|(index, node)| {
                (node.kind != 0 && usize::from(node.parent) == parent && node.name() == name)
                    .then_some(index)
            }))
    }

    fn lookup(&self, path: &str) -> Result<usize, i64> {
        if path == "/" {
            return Ok(0);
        }
        let mut parent = 0;
        for name in path[1..].split('/') {
            parent = self.child(parent, name.as_bytes())?.ok_or(errno::ENOENT)?;
        }
        Ok(parent)
    }

    fn parent<'a>(&self, path: &'a str) -> Result<(usize, &'a [u8]), i64> {
        let (parent, name) = path.rsplit_once('/').expect("validated absolute path");
        if name.is_empty() {
            return Err(errno::EEXIST);
        }
        let index = self.lookup(if parent.is_empty() { "/" } else { parent })?;
        // Keep the returned name tied to the caller's path, not the volume.
        Ok((index, name.as_bytes()))
    }

    fn create(&mut self, parent: usize, name: &[u8], kind: u64) -> Result<usize, i64> {
        let index = self
            .nodes
            .iter()
            .position(|node| node.kind == 0)
            .ok_or(errno::ENOSPC)?;
        let mut node = Node {
            kind: kind as u8,
            parent: parent as u16,
            name_len: name.len() as u8,
            ..Node::EMPTY
        };
        node.name[..name.len()].copy_from_slice(name);
        self.store_node(index, node)?;
        Ok(index)
    }

    fn store_node(&mut self, index: usize, node: Node) -> Result<(), i64> {
        self.write_sector(disk::FIRST_NODE + index as u64, &node.encode(index))?;
        let result = self.device.flush();
        self.io_result(result)?;
        self.nodes[index] = node;
        Ok(())
    }

    fn write_sector(&mut self, lba: u64, sector: &[u8; SECTOR]) -> Result<(), i64> {
        let metadata = disk::FIRST_NODE..disk::FIRST_NODE + fs::MAX_NODES as u64;
        if !metadata.contains(&lba) && !(disk::DATA_START..disk::END).contains(&lba) {
            return Err(errno::EIO);
        }
        let result = self.device.write_blocks(lba, sector);
        self.io_result(result)
    }

    fn io_result(&mut self, result: Result<(), BlockError>) -> Result<(), i64> {
        result.map_err(|_| {
            // A timeout or interrupted transfer can leave the media partially
            // updated. Discard the mounted view until the next validated boot.
            self.healthy = false;
            errno::EIO
        })
    }

    fn read_file(&mut self, index: usize, offset: usize, output: &mut [u8]) -> Result<usize, i64> {
        let size = self.nodes[index].size as usize;
        let len = min(output.len(), size.saturating_sub(offset));
        let mut sector = [0; SECTOR];
        let mut copied = 0;
        while copied < len {
            let position = offset + copied;
            let within = position % SECTOR;
            let count = min(SECTOR - within, len - copied);
            let lba = disk::extent_start(index) + (position / SECTOR) as u64;
            let result = self.device.read_blocks(lba, &mut sector);
            self.io_result(result)?;
            output[copied..copied + count].copy_from_slice(&sector[within..within + count]);
            copied += count;
        }
        Ok(len)
    }

    fn write_file(&mut self, index: usize, offset: usize, data: &[u8]) -> Result<usize, i64> {
        let mut node = self.nodes[index];
        let size = node.size as usize;
        if offset > size {
            return Err(errno::EINVAL);
        }
        let end = offset.checked_add(data.len()).ok_or(errno::EFBIG)?;
        if end > fs::MAX_FILE_SIZE {
            return Err(errno::EFBIG);
        }
        let mut written = 0;
        while written < data.len() {
            let position = offset + written;
            let within = position % SECTOR;
            let count = min(SECTOR - within, data.len() - written);
            let lba = disk::extent_start(index) + (position / SECTOR) as u64;
            let sector_start = position - within;
            let existing = min(size.saturating_sub(sector_start), SECTOR);
            let mut sector = [0; SECTOR];
            if existing > 0 && (within != 0 || count < existing) {
                let result = self.device.read_blocks(lba, &mut sector);
                self.io_result(result)?;
                sector[existing..].fill(0);
            }
            sector[within..within + count].copy_from_slice(&data[written..written + count]);
            self.write_sector(lba, &sector)?;
            written += count;
        }
        let result = self.device.flush();
        self.io_result(result)?;
        if end > size {
            node.size = end as u32;
            self.store_node(index, node)?;
        }
        Ok(data.len())
    }
}

fn with_volume<T>(op: impl FnOnce(&mut Volume) -> Result<T, i64>) -> Result<T, i64> {
    let mut guard = VOLUME.lock();
    let volume = guard.as_mut().ok_or(errno::ENODEV)?;
    if !volume.healthy {
        return Err(errno::EIO);
    }
    op(volume)
}

fn validate_path(path: &str) -> Result<(), i64> {
    if path.len() > fs::MAX_PATH {
        return Err(errno::ENAMETOOLONG);
    }
    let rest = path.strip_prefix('/').ok_or(errno::EINVAL)?;
    if rest.is_empty() {
        return Ok(());
    }
    for name in rest.split('/') {
        if name.len() > fs::MAX_NAME {
            return Err(errno::ENAMETOOLONG);
        }
        if !disk::valid_name(name.as_bytes()) {
            return Err(errno::EINVAL);
        }
    }
    Ok(())
}

fn metadata(node: Node) -> FileStat {
    FileStat {
        kind: u64::from(node.kind),
        size: u64::from(node.size),
    }
}

pub(crate) fn stat(path: &str) -> Result<FileStat, i64> {
    validate_path(path)?;
    with_volume(|volume| Ok(metadata(volume.nodes[volume.lookup(path)?])))
}

pub(crate) fn mkdir(path: &str) -> Result<(), i64> {
    validate_path(path)?;
    with_volume(|volume| {
        let (parent, name) = volume.parent(path)?;
        if volume.child(parent, name)?.is_some() {
            return Err(errno::EEXIST);
        }
        volume.create(parent, name, fs::DIRECTORY)?;
        Ok(())
    })
}

/// Shared cursor for DUP and explicit child stdio inheritance. Separate OPENs
/// allocate separate descriptions. The slot is stable for this mount.
pub(crate) struct OpenFile {
    index: usize,
    cursor: IrqLock<usize>,
    flags: u64,
    directory: bool,
}

pub(crate) fn open(path: &str, flags: u64) -> Result<OpenFile, i64> {
    validate_path(path)?;
    if flags & !(fs::READ | fs::WRITE | fs::CREATE | fs::EXCLUSIVE | fs::TRUNCATE) != 0
        || flags & (fs::READ | fs::WRITE) == 0
        || (flags & (fs::CREATE | fs::TRUNCATE) != 0 && flags & fs::WRITE == 0)
        || (flags & fs::EXCLUSIVE != 0 && flags & fs::CREATE == 0)
    {
        return Err(errno::EINVAL);
    }

    with_volume(|volume| {
        let index = match volume.lookup(path) {
            Ok(index) => {
                if flags & fs::EXCLUSIVE != 0 {
                    return Err(errno::EEXIST);
                }
                index
            }
            Err(errno::ENOENT) if flags & fs::CREATE != 0 => {
                let (parent, name) = volume.parent(path)?;
                if !volume.nodes[parent].directory() {
                    return Err(errno::ENOTDIR);
                }
                volume.create(parent, name, fs::FILE)?
            }
            Err(error) => return Err(error),
        };
        let mut node = volume.nodes[index];
        if node.directory() && flags != fs::READ {
            return Err(errno::EISDIR);
        }
        if flags & fs::TRUNCATE != 0 && node.size != 0 {
            node.size = 0;
            volume.store_node(index, node)?;
        }
        Ok(OpenFile {
            index,
            cursor: IrqLock::new(0),
            flags,
            directory: node.directory(),
        })
    })
}

impl OpenFile {
    pub(crate) fn read(&self, output: &mut [u8]) -> Result<usize, i64> {
        if self.directory {
            return Err(errno::EISDIR);
        }
        if self.flags & fs::READ == 0 {
            return Err(errno::EBADF);
        }
        let mut cursor = self.cursor.lock();
        let count = with_volume(|volume| volume.read_file(self.index, *cursor, output))?;
        *cursor += count;
        Ok(count)
    }

    pub(crate) fn write(&self, data: &[u8]) -> Result<usize, i64> {
        if self.directory {
            return Err(errno::EISDIR);
        }
        if self.flags & fs::WRITE == 0 {
            return Err(errno::EBADF);
        }
        let mut cursor = self.cursor.lock();
        let count = with_volume(|volume| volume.write_file(self.index, *cursor, data))?;
        *cursor += count;
        Ok(count)
    }

    pub(crate) fn readdir(
        &self,
        output: impl FnOnce(DirEntry) -> Result<(), i64>,
    ) -> Result<u64, i64> {
        if !self.directory {
            return Err(errno::ENOTDIR);
        }
        let mut cursor = self.cursor.lock();
        let next = with_volume(|volume| {
            Ok(volume
                .nodes
                .iter()
                .copied()
                .enumerate()
                .skip((*cursor).max(1))
                .find(|(_, node)| node.kind != 0 && usize::from(node.parent) == self.index))
        })?;
        let Some((index, node)) = next else {
            return Ok(0);
        };
        output(DirEntry {
            stat: metadata(node),
            name: node.name,
        })?;
        *cursor = index + 1;
        Ok(1)
    }
}
