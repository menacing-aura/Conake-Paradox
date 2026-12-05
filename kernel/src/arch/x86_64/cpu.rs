//! PDX-008M: CPU capabilities the memory system depends on, read once from
//! CPUID at boot. Nothing here assumes a fixed physical-address width.

use core::sync::atomic::{AtomicBool, AtomicU64, Ordering};

use super::cpuid;

/// Raw CPUID words the capability decision is made from. Kept separate so the
/// decoder can be tested with synthetic (including impossible) values.
#[derive(Clone, Copy, Debug)]
pub struct CpuidWords {
    /// CPUID 0x80000000.EAX: highest extended leaf.
    pub max_extended: u32,
    /// CPUID 1.EDX.
    pub leaf1_edx: u32,
    /// CPUID 7.0.ECX (0 when leaf 7 is absent).
    pub leaf7_ecx: u32,
    /// CPUID 0x80000001.EDX (0 when absent).
    pub ext1_edx: u32,
    /// CPUID 0x80000008.EAX (0 when absent).
    pub ext8_eax: u32,
}

/// Memory-relevant CPU capabilities.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct CpuCaps {
    /// MAXPHYADDR: physical-address width in bits.
    pub phys_bits: u8,
    /// Linear-address width in bits (48 for 4-level paging, 57 with LA57).
    pub linear_bits: u8,
    /// CPUID 0x80000008 was present (otherwise `phys_bits` is the
    /// architectural default of 36).
    pub phys_bits_reported: bool,
    pub nx: bool,
    pub page_1g: bool,
    pub pat: bool,
    pub pge: bool,
    pub pse: bool,
    /// 5-level paging is supported by the CPU. Recorded only: Paradox stays
    /// on 4-level paging (CR4.LA57 is never set).
    pub la57: bool,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum CpuCapsError {
    /// MAXPHYADDR outside 32..=52 (architecturally impossible on x86_64).
    PhysBits(u8),
    /// Linear width other than 48 or 57.
    LinearBits(u8),
    /// No long-mode-capable CPUID extended leaves.
    NoExtendedLeaves,
}

/// Physical-address width used when CPUID 0x80000008 is absent (SDM: 36).
pub const DEFAULT_PHYS_BITS: u8 = 36;

impl CpuCaps {
    /// Decode capabilities from raw CPUID words, rejecting impossible values.
    pub fn decode(words: CpuidWords) -> Result<Self, CpuCapsError> {
        if words.max_extended < 0x8000_0001 {
            return Err(CpuCapsError::NoExtendedLeaves);
        }
        let reported = words.max_extended >= 0x8000_0008;
        let (phys_bits, linear_bits) = if reported {
            (
                (words.ext8_eax & 0xff) as u8,
                ((words.ext8_eax >> 8) & 0xff) as u8,
            )
        } else {
            (DEFAULT_PHYS_BITS, 48)
        };
        if !(32..=52).contains(&phys_bits) {
            return Err(CpuCapsError::PhysBits(phys_bits));
        }
        if linear_bits != 48 && linear_bits != 57 {
            return Err(CpuCapsError::LinearBits(linear_bits));
        }
        let ext1 = if words.max_extended >= 0x8000_0001 {
            words.ext1_edx
        } else {
            0
        };
        Ok(Self {
            phys_bits,
            linear_bits,
            phys_bits_reported: reported,
            nx: ext1 & (1 << 20) != 0,
            page_1g: ext1 & (1 << 26) != 0,
            pat: words.leaf1_edx & (1 << 16) != 0,
            pge: words.leaf1_edx & (1 << 13) != 0,
            pse: words.leaf1_edx & (1 << 3) != 0,
            la57: words.leaf7_ecx & (1 << 16) != 0,
        })
    }

    /// First physical address the CPU cannot address: `1 << phys_bits`.
    pub const fn phys_limit(&self) -> u64 {
        1 << self.phys_bits
    }

    /// Page-table entry address mask for this MAXPHYADDR: bits
    /// `phys_bits-1 .. 12`.
    pub const fn entry_address_mask(&self) -> u64 {
        (self.phys_limit() - 1) & !0xfff
    }
}

/// Read the raw words on this CPU.
pub fn read_cpuid() -> CpuidWords {
    let max_basic = cpuid(0).0;
    let max_extended = cpuid(0x8000_0000).0;
    CpuidWords {
        max_extended,
        leaf1_edx: cpuid(1).3,
        leaf7_ecx: if max_basic >= 7 { cpuid(7).2 } else { 0 },
        ext1_edx: if max_extended >= 0x8000_0001 {
            cpuid(0x8000_0001).3
        } else {
            0
        },
        ext8_eax: if max_extended >= 0x8000_0008 {
            cpuid(0x8000_0008).0
        } else {
            0
        },
    }
}

static DETECTED: AtomicBool = AtomicBool::new(false);
static PACKED: AtomicU64 = AtomicU64::new(0);

fn pack(caps: CpuCaps) -> u64 {
    u64::from(caps.phys_bits)
        | u64::from(caps.linear_bits) << 8
        | u64::from(caps.phys_bits_reported) << 16
        | u64::from(caps.nx) << 17
        | u64::from(caps.page_1g) << 18
        | u64::from(caps.pat) << 19
        | u64::from(caps.pge) << 20
        | u64::from(caps.pse) << 21
        | u64::from(caps.la57) << 22
}

fn unpack(bits: u64) -> CpuCaps {
    let flag = |bit: u32| bits & (1 << bit) != 0;
    CpuCaps {
        phys_bits: bits as u8,
        linear_bits: (bits >> 8) as u8,
        phys_bits_reported: flag(16),
        nx: flag(17),
        page_1g: flag(18),
        pat: flag(19),
        pge: flag(20),
        pse: flag(21),
        la57: flag(22),
    }
}

/// Detect once (bootstrap CPU, before memory init). Later calls return the
/// recorded value.
pub fn detect() -> Result<CpuCaps, CpuCapsError> {
    if DETECTED.load(Ordering::Acquire) {
        return Ok(unpack(PACKED.load(Ordering::Relaxed)));
    }
    let caps = CpuCaps::decode(read_cpuid())?;
    PACKED.store(pack(caps), Ordering::Relaxed);
    DETECTED.store(true, Ordering::Release);
    Ok(caps)
}

/// The detected capabilities. Panics if called before [`detect`].
pub fn caps() -> CpuCaps {
    assert!(
        DETECTED.load(Ordering::Acquire),
        "CPU capabilities not detected"
    );
    unpack(PACKED.load(Ordering::Relaxed))
}
