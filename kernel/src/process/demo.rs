//! PDX-007 deterministic ring-3 process demonstration.

use alloc::vec;
use alloc::vec::Vec;

use super::{Process, CODE_BASE, DATA_BASE, GUARD_BASE, STACK_BASE, STACK_TOP};
use crate::memory::vm::{PageFlags, Translation};
use crate::sched;

fn mov_rax_32(code: &mut Vec<u8>, value: u32) {
    code.push(0xb8);
    code.extend_from_slice(&value.to_le_bytes());
}

fn mov_rdi(code: &mut Vec<u8>, value: u64) {
    code.extend_from_slice(&[0x48, 0xbf]);
    code.extend_from_slice(&value.to_le_bytes());
}

fn mov_rsi(code: &mut Vec<u8>, value: u64) {
    code.extend_from_slice(&[0x48, 0xbe]);
    code.extend_from_slice(&value.to_le_bytes());
}

fn syscall(code: &mut Vec<u8>) {
    code.extend_from_slice(&[0xcd, 0x80]);
}

fn emit_write(code: &mut Vec<u8>, address: u64, length: usize) {
    mov_rax_32(code, 1);
    mov_rdi(code, address);
    mov_rsi(code, length as u64);
    syscall(code);
}

fn normal_code(name: u8) -> Vec<u8> {
    let mut code = Vec::new();
    let entered = DATA_BASE;
    let resumed = DATA_BASE + 64;
    let rejected = DATA_BASE + 128;

    emit_write(&mut code, entered, 14);
    mov_rax_32(&mut code, 2);
    syscall(&mut code);
    emit_write(&mut code, resumed, 28);

    mov_rax_32(&mut code, 1);
    mov_rdi(&mut code, 0);
    mov_rsi(&mut code, 1);
    syscall(&mut code);
    emit_write(&mut code, rejected, 28);

    mov_rax_32(&mut code, 4);
    syscall(&mut code);
    mov_rax_32(&mut code, 3);
    mov_rdi(&mut code, 0);
    syscall(&mut code);
    code.extend_from_slice(&[0x0f, 0x0b]);
    let _ = name;
    code
}

fn normal_data(name: u8) -> Vec<u8> {
    let mut data = vec![0; 256];
    let letter = name;
    let entered = [
        letter, b' ', b'e', b'n', b't', b'e', b'r', b'e', b'd', b' ', b'C', b'P', b'L', b'3',
    ];
    let resumed = [
        letter, b' ', b'r', b'e', b's', b'u', b'm', b'e', b'd', b' ', b'w', b'i', b't', b'h', b' ',
        b's', b't', b'a', b'c', b'k', b' ', b'a', b'n', b'd', b' ', b'I', b'D', b's',
    ];
    let rejected = [
        letter, b' ', b'i', b'n', b'v', b'a', b'l', b'i', b'd', b' ', b'a', b'r', b'g', b'u', b'm',
        b'e', b'n', b't', b's', b' ', b'r', b'e', b'j', b'e', b'c', b't', b'e', b'd',
    ];
    data[..entered.len()].copy_from_slice(&entered);
    data[64..64 + resumed.len()].copy_from_slice(&resumed);
    data[128..128 + rejected.len()].copy_from_slice(&rejected);
    data
}

fn create_and_spawn(
    name: &'static str,
    letter: u8,
) -> Result<(alloc::sync::Arc<Process>, u64), super::CreateError> {
    let process = Process::create(&normal_code(letter), &normal_data(letter))?;
    let pid = process.id();
    let tid = sched::spawn_user(name, process.clone(), CODE_BASE, STACK_TOP - 16)
        .unwrap_or_else(|error| panic!("process test failed: spawn {name}: {error:?}"));
    sched::print_line(format_args!(
        "[paradox] process created: name={name} pid={pid} tid={tid} cr3={:#x} data_phys={:#x}",
        process.root(),
        process.data_phys().unwrap_or(0)
    ));
    Ok((process, tid))
}

fn mapping_checks() {
    let process = match Process::create(&[0xc3], &[]) {
        Ok(process) => process,
        Err(error) => panic!("process test failed: process mapping: {error:?}"),
    };
    let protected = [crate::arch::x86_64::paging::kernel_root_phys(), 0];
    let _ = protected;
    match process.translate(CODE_BASE) {
        Translation::Mapped { flags, .. } => {
            if !flags.contains(PageFlags::USER)
                || !flags.contains(PageFlags::EXECUTABLE)
                || flags.contains(PageFlags::WRITABLE)
            {
                panic!("process test failed: code mapping permissions");
            }
        }
        _ => panic!("process test failed: code unmapped"),
    }
    match process.translate(STACK_BASE) {
        Translation::Mapped { flags, .. } => {
            if !flags.contains(PageFlags::USER)
                || !flags.contains(PageFlags::WRITABLE)
                || flags.contains(PageFlags::EXECUTABLE)
            {
                panic!("process test failed: stack mapping permissions");
            }
        }
        _ => panic!("process test failed: stack unmapped"),
    }
    if matches!(process.translate(GUARD_BASE), Translation::Mapped { .. }) {
        panic!("process test failed: guard page mapped");
    }
    for address in [
        0x100000,
        0xb8000,
        crate::arch::x86_64::KERNEL_VMA + 0x100000,
    ] {
        if let Translation::Mapped { flags, .. } = process.translate(address) {
            if flags.contains(PageFlags::USER) {
                panic!("process test failed: supervisor/legacy mapping exposed");
            }
        }
    }
    sched::print_line(format_args!(
        "[paradox] process test: user/kernel mappings: PASS"
    ));
}

#[cfg(feature = "test-user-fault")]
fn fault_code(kind: u8) -> Vec<u8> {
    let mut code = Vec::new();
    match kind {
        b'S' => {
            // mov rax, [0xffffffff80100000] (disp32 0x80100000, sign-extended):
            // the higher-half kernel image, present but supervisor-only.
            code.extend_from_slice(&[0x48, 0x8b, 0x04, 0x25, 0x00, 0x00, 0x10, 0x80]);
        }
        b'L' => {
            code.extend_from_slice(&[0x48, 0x8b, 0x04, 0x25, 0x00, 0x80, 0x0b, 0x00]);
        }
        b'X' => {
            code.extend_from_slice(&[0x48, 0xb8]);
            code.extend_from_slice(&0x0080_0000_1000_u64.to_le_bytes());
            code.extend_from_slice(&[0xff, 0xe0]);
        }
        b'W' => {
            mov_rax_32(&mut code, 1);
            code.extend_from_slice(&[0x48, 0xa3]);
            code.extend_from_slice(&0x0080_0000_0000_u64.to_le_bytes());
        }
        b'U' => code.extend_from_slice(&[0x0f, 0x0b]),
        b'F' => code.push(0xf4),
        _ => code.extend_from_slice(&[0xf4]),
    }
    code.extend_from_slice(&[0xcd, 0x80]);
    code
}

#[cfg(feature = "test-user-fault")]
fn fault_process(name: &'static str, kind: u8) {
    let process = Process::create(&fault_code(kind), &[])
        .unwrap_or_else(|error| panic!("process fault test failed: create {name}: {error:?}"));
    let pid = process.id();
    let tid = sched::spawn_user(name, process.clone(), CODE_BASE, STACK_TOP - 16)
        .unwrap_or_else(|error| panic!("process fault test failed: spawn {name}: {error:?}"));
    sched::print_line(format_args!(
        "[paradox] process created: name={name} pid={pid} tid={tid} cr3={:#x} data_phys={:#x}",
        process.root(),
        process.data_phys().unwrap_or(0)
    ));
    sched::join(tid);
}

pub fn run() {
    mapping_checks();
    let (a, a_tid) = create_and_spawn("A", b'A').expect("process A creation");
    let (b, b_tid) = create_and_spawn("B", b'B').expect("process B creation");
    sched::join(a_tid);
    sched::join(b_tid);
    drop(a);
    drop(b);

    #[cfg(feature = "test-user-fault")]
    for kind in *b"SLXWUF" {
        let name = match kind {
            b'S' => "S",
            b'L' => "L",
            b'X' => "X",
            b'W' => "W",
            b'U' => "U",
            b'F' => "F",
            _ => unreachable!(),
        };
        fault_process(name, kind);
    }

    #[cfg(feature = "test-user-fault")]
    {
        let (c, c_tid) = create_and_spawn("C", b'C').expect("process C creation");
        drop(c);
        sched::join(c_tid);
    }
    sched::reap();
    sched::print_line(format_args!("[paradox] process test: PASS"));
}
