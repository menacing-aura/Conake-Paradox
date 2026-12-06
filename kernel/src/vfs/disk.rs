//! Fixed on-disk layout for the PDX-010 disposable volume.

use paradox_abi::fs;

pub(super) const SECTOR: usize = 512;
pub(super) const BLOCKS: u64 = 2048;
pub(super) const SUPER: u64 = 128;
pub(super) const FIRST_NODE: u64 = SUPER + 1;
pub(super) const DATA_START: u64 = 192;
pub(super) const EXTENT: u64 = (fs::MAX_FILE_SIZE / SECTOR) as u64;
pub(super) const END: u64 = DATA_START + EXTENT * fs::MAX_NODES as u64;
pub(super) const MODEL: &str = "PARADOX PDX010 TEST";
const IDENTITY: &[u8] = b"PDX010-DISPOSABLE";

#[derive(Clone, Copy)]
pub(super) struct Node {
    pub kind: u8,
    pub parent: u16,
    pub size: u32,
    pub name_len: u8,
    pub name: [u8; fs::MAX_NAME],
}

impl Node {
    pub const EMPTY: Self = Self {
        kind: 0,
        parent: 0,
        size: 0,
        name_len: 0,
        name: [0; fs::MAX_NAME],
    };

    pub(super) fn name(&self) -> &[u8] {
        &self.name[..usize::from(self.name_len)]
    }

    pub(super) fn directory(&self) -> bool {
        u64::from(self.kind) == fs::DIRECTORY
    }

    pub(super) fn encode(self, index: usize) -> [u8; SECTOR] {
        let mut sector = [0; SECTOR];
        if self.kind == 0 {
            return sector;
        }
        sector[0] = self.kind;
        sector[1] = self.name_len;
        sector[2..4].copy_from_slice(&self.parent.to_le_bytes());
        sector[4..8].copy_from_slice(&self.size.to_le_bytes());
        if !self.directory() {
            sector[8..12].copy_from_slice(&(extent_start(index) as u32).to_le_bytes());
        }
        sector[12..12 + fs::MAX_NAME].copy_from_slice(&self.name);
        seal(&mut sector);
        sector
    }

    pub(super) fn decode(sector: &[u8; SECTOR], index: usize) -> Option<Self> {
        if index != 0 && sector.iter().all(|&byte| byte == 0) {
            return Some(Self::EMPTY);
        }
        let mut node = Self {
            kind: sector[0],
            name_len: sector[1],
            parent: u16::from_le_bytes([sector[2], sector[3]]),
            size: u32::from_le_bytes([sector[4], sector[5], sector[6], sector[7]]),
            ..Self::EMPTY
        };
        let name_len = usize::from(node.name_len);
        if !matches!(u64::from(node.kind), fs::FILE | fs::DIRECTORY)
            || name_len > fs::MAX_NAME
            || usize::from(node.parent) >= fs::MAX_NODES
            || node.size as usize > fs::MAX_FILE_SIZE
            || (node.directory() && node.size != 0)
        {
            return None;
        }
        node.name[..name_len].copy_from_slice(&sector[12..12 + name_len]);
        if index == 0 {
            if !node.directory() || node.parent != 0 || name_len != 0 {
                return None;
            }
        } else if !valid_name(node.name()) {
            return None;
        }
        // Require the exact extent derived from the slot, canonical padding,
        // and a valid checksum. Never use an on-disk address to perform I/O.
        (node.encode(index) == *sector).then_some(node)
    }
}

pub(super) fn extent_start(index: usize) -> u64 {
    DATA_START + index as u64 * EXTENT
}

pub(super) fn valid_name(name: &[u8]) -> bool {
    !name.is_empty()
        && name.len() <= fs::MAX_NAME
        && !matches!(name, b"." | b"..")
        && name
            .iter()
            .all(|byte| byte.is_ascii_alphanumeric() || b"._-".contains(byte))
}

pub(super) fn fixture_identity(sector: &[u8; SECTOR]) -> bool {
    sector.starts_with(IDENTITY) && sector[IDENTITY.len()..].iter().all(|&byte| byte == 0)
}

pub(super) fn valid_super(sector: &[u8; SECTOR]) -> bool {
    let mut expected = [0; SECTOR];
    expected[..8].copy_from_slice(b"PARADOX1");
    for (field, value) in expected[8..24].as_chunks_mut::<4>().0.iter_mut().zip([
        1,
        fs::MAX_NODES as u32,
        DATA_START as u32,
        EXTENT as u32,
    ]) {
        field.copy_from_slice(&value.to_le_bytes());
    }
    seal(&mut expected);
    *sector == expected
}

fn seal(sector: &mut [u8; SECTOR]) {
    let mut crc = u32::MAX;
    for &byte in &sector[..SECTOR - 4] {
        crc ^= u32::from(byte);
        for _ in 0..8 {
            crc = (crc >> 1) ^ (0xedb8_8320 & (crc & 1).wrapping_neg());
        }
    }
    sector[SECTOR - 4..].copy_from_slice(&(!crc).to_le_bytes());
}
