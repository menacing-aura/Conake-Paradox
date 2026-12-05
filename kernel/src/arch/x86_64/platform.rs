//! PDX-008H: what the kernel is running on. Used to keep QEMU-only device
//! pokes (the emulated PM1a power-off ports) away from real hardware, and
//! to print a platform line for the hardware checkpoint report.

use core::sync::atomic::{AtomicU8, Ordering};

use super::cpuid;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Platform {
    /// No CPUID hypervisor bit: assumed real hardware.
    BareMetal,
    /// QEMU TCG ("TCGTCGTCGTCG") or KVM ("KVMKVMKVM").
    Qemu,
    /// Some other hypervisor (VirtualBox, Hyper-V, VMware, ...).
    OtherHypervisor,
}

static DETECTED: AtomicU8 = AtomicU8::new(0);

pub fn detect() -> Platform {
    match DETECTED.load(Ordering::Relaxed) {
        1 => return Platform::BareMetal,
        2 => return Platform::Qemu,
        3 => return Platform::OtherHypervisor,
        _ => {}
    }
    let platform = match hypervisor_signature() {
        None => Platform::BareMetal,
        Some(sig) if &sig == b"TCGTCGTCGTCG" || sig.starts_with(b"KVMKVMKVM") => Platform::Qemu,
        Some(_) => Platform::OtherHypervisor,
    };
    let code = match platform {
        Platform::BareMetal => 1,
        Platform::Qemu => 2,
        Platform::OtherHypervisor => 3,
    };
    DETECTED.store(code, Ordering::Relaxed);
    platform
}

fn hypervisor_signature() -> Option<[u8; 12]> {
    if cpuid(1).2 & (1 << 31) == 0 {
        return None;
    }
    let (_, ebx, ecx, edx) = cpuid(0x4000_0000);
    let mut signature = [0u8; 12];
    signature[..4].copy_from_slice(&ebx.to_le_bytes());
    signature[4..8].copy_from_slice(&ecx.to_le_bytes());
    signature[8..].copy_from_slice(&edx.to_le_bytes());
    Some(signature)
}

/// Only the reference emulator opts into active device-register self-tests.
/// A generic KVM signature does not identify the emulated board.
pub fn is_qemu_tcg() -> bool {
    hypervisor_signature() == Some(*b"TCGTCGTCGTCG")
}

pub fn name() -> &'static str {
    match detect() {
        Platform::BareMetal => "bare metal (no hypervisor bit)",
        Platform::Qemu => "QEMU/KVM",
        Platform::OtherHypervisor => "other hypervisor",
    }
}

/// CPU brand string (CPUID 0x80000002..4), trimmed; writes into `buffer`.
pub fn cpu_brand(buffer: &mut [u8; 48]) -> &str {
    let (max, _, _, _) = cpuid(0x8000_0000);
    if max < 0x8000_0004 {
        return "unknown CPU";
    }
    for (index, leaf) in (0x8000_0002u32..=0x8000_0004).enumerate() {
        let (a, b, c, d) = cpuid(leaf);
        for (word, value) in [a, b, c, d].into_iter().enumerate() {
            let at = index * 16 + word * 4;
            buffer[at..at + 4].copy_from_slice(&value.to_le_bytes());
        }
    }
    let end = buffer.iter().position(|&byte| byte == 0).unwrap_or(48);
    core::str::from_utf8(&buffer[..end])
        .map(str::trim)
        .unwrap_or("unknown CPU")
}
