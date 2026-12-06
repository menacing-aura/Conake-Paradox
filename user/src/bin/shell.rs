//! Paradox Shell 0.1: the interactive userspace shell.
//!
//! Reads raw keys from the console (blocking READ), with its own line editor
//! (insert, backspace, delete, left/right, home/end, history on up/down,
//! Ctrl+C to cancel a line, Ctrl+L to clear). Commands are tokenized with
//! quotes and escapes; builtins run in the shell, anything else is looked up
//! in the embedded program registry and run as a foreground child process.
//! `a | b` connects two programs through a kernel pipe.

#![no_std]
#![no_main]

extern crate alloc;

use alloc::collections::VecDeque;
use alloc::string::String;
use alloc::vec::Vec;

use libparadox::abi::{
    errno, exit_kind, fs, handle, name_str, power, proc_state, storage_flags, thread_state, tty,
    ProcInfo, ThreadInfo,
};
use libparadox::process::{self, Command};
use libparadox::time::Duration;
use libparadox::{eprintln, io, println, sys};

libparadox::entry!(main);

const VERSION: &str = "0.1";
const PROMPT: &str = "paradox> ";
const HISTORY: usize = 32;
const MAX_LINE: usize = 256;
const PROGRAMS: &[(&str, &str)] = &[
    ("hello", "greeting from a ring-3 process"),
    ("sysinfo", "system information"),
    ("meminfo", "memory statistics and a user-heap test"),
    ("uptime", "time since boot"),
    ("calc", "integer calculator (calc 2*(3+4))"),
    ("bench", "micro-benchmarks"),
    ("procdemo", "spawn, wait, exit status and pipe IPC"),
    ("wc", "count lines/words/bytes from stdin"),
    ("utest", "kernel/userspace test utility"),
];

struct Shell {
    history: VecDeque<String>,
    last_status: u64,
    running: bool,
}

fn main() -> i32 {
    let _ = sys::tty_mode(tty::RAW);
    println!();
    println!("Paradox Shell {VERSION}");
    println!("Type \"help\" for commands.");
    println!();
    let mut shell = Shell {
        history: VecDeque::new(),
        last_status: 0,
        running: true,
    };
    while shell.running {
        let Some(line) = shell.read_line() else { break };
        shell.execute(&line);
    }
    let _ = sys::tty_mode(tty::COOKED);
    0
}

fn write_raw(text: &str) {
    io::stdout(text.as_bytes());
}

fn read_byte() -> Option<u8> {
    let mut byte = [0u8; 1];
    match sys::read(handle::STDIN, &mut byte) {
        Ok(1) => Some(byte[0]),
        _ => None,
    }
}

impl Shell {
    /// Line editor over a raw console.
    fn read_line(&mut self) -> Option<String> {
        write_raw(PROMPT);
        let mut line: Vec<u8> = Vec::new();
        let mut cursor = 0usize;
        let mut browse = self.history.len();
        loop {
            let byte = read_byte()?;
            match byte {
                b'\r' | b'\n' => {
                    write_raw("\n");
                    let text = String::from_utf8(line).unwrap_or_default();
                    let trimmed = text.trim();
                    if !trimmed.is_empty()
                        && self.history.back().map(String::as_str) != Some(trimmed)
                    {
                        if self.history.len() == HISTORY {
                            self.history.pop_front();
                        }
                        self.history.push_back(String::from(trimmed));
                    }
                    return Some(text);
                }
                0x03 => {
                    write_raw("^C\n");
                    return Some(String::new());
                }
                0x0c => {
                    write_raw("\x1b[2J\x1b[H");
                    redraw(&line, cursor);
                }
                0x01 => cursor = move_to(&line, cursor, 0),
                0x05 => cursor = move_to(&line, cursor, line.len()),
                0x08 | 0x7f => {
                    if cursor > 0 {
                        cursor -= 1;
                        line.remove(cursor);
                        write_raw("\x08");
                        redraw_tail(&line, cursor);
                    }
                }
                0x1b => {
                    if read_byte() != Some(b'[') {
                        continue;
                    }
                    match read_byte() {
                        Some(b'A') if browse > 0 => {
                            browse -= 1;
                            cursor = self.recall(&mut line, cursor, browse);
                        }
                        Some(b'B') if browse < self.history.len() => {
                            browse += 1;
                            cursor = self.recall(&mut line, cursor, browse);
                        }
                        Some(b'C') if cursor < line.len() => {
                            cursor = move_to(&line, cursor, cursor + 1)
                        }
                        Some(b'D') if cursor > 0 => cursor = move_to(&line, cursor, cursor - 1),
                        Some(b'H') => cursor = move_to(&line, cursor, 0),
                        Some(b'F') => cursor = move_to(&line, cursor, line.len()),
                        Some(b'3') => {
                            let _ = read_byte(); // trailing '~'
                            if cursor < line.len() {
                                line.remove(cursor);
                                redraw_tail(&line, cursor);
                            }
                        }
                        _ => {}
                    }
                }
                b' '..=b'~' if line.len() < MAX_LINE => {
                    line.insert(cursor, byte);
                    cursor += 1;
                    let echo = [byte];
                    io::stdout(&echo);
                    if cursor < line.len() {
                        redraw_tail(&line, cursor);
                    }
                }
                _ => {}
            }
        }
    }

    fn recall(&self, line: &mut Vec<u8>, cursor: usize, index: usize) -> usize {
        let _ = move_to(line, cursor, 0);
        line.clear();
        if let Some(entry) = self.history.get(index) {
            line.extend_from_slice(entry.as_bytes());
        }
        write_raw("\x1b[K");
        io::stdout(line);
        line.len()
    }

    fn execute(&mut self, line: &str) {
        let tokens = match tokenize(line, self.last_status) {
            Ok(tokens) => tokens,
            Err(error) => {
                eprintln!("paradox: {error}");
                self.last_status = 2;
                return;
            }
        };
        if tokens.is_empty() {
            return;
        }
        if let Some(split) = tokens.iter().position(|t| t == "|") {
            self.last_status = self.pipeline(&tokens[..split], &tokens[split + 1..]);
            return;
        }
        let args: Vec<&str> = tokens.iter().map(String::as_str).collect();
        self.last_status = self.builtin(&args);
    }

    fn builtin(&mut self, args: &[&str]) -> u64 {
        match args[0] {
            "help" => help(),
            "echo" => {
                println!("{}", args[1..].join(" "));
                0
            }
            "clear" => {
                write_raw("\x1b[2J\x1b[H");
                0
            }
            "version" => {
                let info = sys::sysinfo().unwrap_or_default();
                println!(
                    "Paradox Shell {VERSION}, {} (syscall ABI v{})",
                    name_str(&info.version),
                    info.abi_version
                );
                0
            }
            "uname" => {
                let info = sys::sysinfo().unwrap_or_default();
                if args.get(1) == Some(&"-a") {
                    println!(
                        "Paradox {} {} {}",
                        name_str(&info.version),
                        name_str(&info.build_id),
                        name_str(&info.arch)
                    );
                } else {
                    println!("Paradox");
                }
                0
            }
            "about" => {
                println!("Conake Paradox OS: a from-scratch x86_64 operating system in Rust.");
                println!("Not Linux. Kernel, scheduler, memory manager and this shell are Paradox's own.");
                0
            }
            "pid" => {
                println!("{}", sys::ids().0);
                0
            }
            "tid" => {
                println!("{}", sys::ids().1);
                0
            }
            "uptime" => {
                let (ms, ticks) = sys::uptime();
                println!("up {} ({ticks} ticks)", Duration(ms));
                0
            }
            "mem" => mem(),
            "diskinfo" => diskinfo(),
            "ls" | "cat" | "touch" | "mkdir" | "stat" | "writefile" => filesystem_command(args),
            "ps" => ps(),
            "threads" => threads(),
            "sleep" => sleep(args),
            "history" => {
                for (index, entry) in self.history.iter().enumerate() {
                    println!("{:>3}  {entry}", index + 1);
                }
                0
            }
            "programs" => {
                for (name, about) in PROGRAMS {
                    println!("  {name:<10} {about}");
                }
                0
            }
            "kill" => match args.get(1).and_then(|pid| pid.parse::<u64>().ok()) {
                Some(pid) => report(sys::kill(pid), "kill"),
                None => {
                    eprintln!("usage: kill PID");
                    2
                }
            },
            "shutdown" | "reboot" => {
                let kind = if args[0] == "reboot" {
                    power::REBOOT
                } else {
                    power::SHUTDOWN
                };
                println!("Requesting {}...", args[0]);
                if let Err(error) = sys::power(kind) {
                    eprintln!("{}: {}", args[0], errno::name(error));
                    return 1;
                }
                // init stops every process (including this shell) next.
                loop {
                    let _ = sys::sleep_ms(1000);
                }
            }
            "exit" => {
                self.running = false;
                args.get(1).and_then(|s| s.parse().ok()).unwrap_or(0)
            }
            "panic-test" if cfg!(debug_assertions) => self.run(&["utest", "panic"]),
            "crash-test" => self.run(&["utest", "crash"]),
            "run" => {
                if args.len() < 2 {
                    eprintln!("usage: run PROGRAM [ARGS...]");
                    return 2;
                }
                self.run(&args[1..])
            }
            _ => self.run(args),
        }
    }

    /// Run a registry program in the foreground and wait for it.
    fn run(&mut self, args: &[&str]) -> u64 {
        let mut command = Command::new(args[0]);
        for arg in &args[1..] {
            if command.arg(arg).is_err() {
                eprintln!("paradox: argument list too long");
                return 2;
            }
        }
        let pid = match command.spawn() {
            Ok(pid) => pid,
            Err(errno::ENOENT) => {
                eprintln!("paradox: unknown command '{}' (try 'help')", args[0]);
                return 127;
            }
            Err(error) => {
                eprintln!("paradox: cannot run '{}': {}", args[0], errno::name(error));
                return 126;
            }
        };
        let _ = sys::set_foreground(pid);
        let result = process::wait(pid);
        let (me, _) = sys::ids();
        let _ = sys::set_foreground(me);
        match result {
            Ok(info) => {
                if info.kind != exit_kind::EXITED {
                    eprintln!("{}", process::describe(&info));
                    128 + info.vector.min(127)
                } else {
                    if info.status != 0 {
                        eprintln!("[{} exited with status {}]", args[0], info.status);
                    }
                    info.status
                }
            }
            Err(error) => {
                eprintln!("paradox: wait failed: {}", errno::name(error));
                1
            }
        }
    }

    fn pipeline(&mut self, left: &[String], right: &[String]) -> u64 {
        if left.is_empty() || right.is_empty() {
            eprintln!("paradox: syntax error near '|'");
            return 2;
        }
        let Ok((read_end, write_end)) = sys::pipe() else {
            eprintln!("paradox: pipe failed");
            return 1;
        };
        let mut first = Command::new(&left[0]);
        let mut second = Command::new(&right[0]);
        for arg in &left[1..] {
            let _ = first.arg(arg);
        }
        for arg in &right[1..] {
            let _ = second.arg(arg);
        }
        first.stdout = write_end as i64;
        second.stdin = read_end as i64;
        let pids = [first.spawn(), second.spawn()];
        let _ = sys::close(write_end);
        let _ = sys::close(read_end);
        let mut status = 0;
        for (pid, name) in pids.iter().zip([&left[0], &right[0]]) {
            match pid {
                Ok(pid) => {
                    if let Ok(info) = process::wait(*pid) {
                        if info.kind != exit_kind::EXITED {
                            eprintln!("{}", process::describe(&info));
                        }
                        status = info.status;
                    }
                }
                Err(error) => {
                    eprintln!("paradox: cannot run '{name}': {}", errno::name(*error));
                    status = 127;
                }
            }
        }
        status
    }
}

fn move_to(line: &[u8], cursor: usize, target: usize) -> usize {
    if target < cursor {
        for _ in target..cursor {
            write_raw("\x08");
        }
    } else if target > cursor {
        io::stdout(&line[cursor..target]);
    }
    target
}

/// Rewrite from the cursor to the end and put the cursor back.
fn redraw_tail(line: &[u8], cursor: usize) {
    io::stdout(&line[cursor..]);
    write_raw("\x1b[K");
    for _ in cursor..line.len() {
        write_raw("\x08");
    }
}

fn redraw(line: &[u8], cursor: usize) {
    write_raw(PROMPT);
    io::stdout(line);
    for _ in cursor..line.len() {
        write_raw("\x08");
    }
}

fn report(result: sys::Result<()>, what: &str) -> u64 {
    match result {
        Ok(()) => 0,
        Err(error) => {
            eprintln!("{what}: {}", errno::name(error));
            1
        }
    }
}

/// Split a command line: whitespace separates words; "double" and 'single'
/// quotes group; backslash escapes the next character (except in single
/// quotes); `$?` expands to the last exit status; `|` is its own token.
fn tokenize(line: &str, last_status: u64) -> Result<Vec<String>, &'static str> {
    let mut tokens = Vec::new();
    let mut current = String::new();
    let mut in_word = false;
    let mut chars = line.chars().peekable();
    while let Some(c) = chars.next() {
        match c {
            ' ' | '\t' => {
                if in_word {
                    tokens.push(core::mem::take(&mut current));
                    in_word = false;
                }
            }
            '|' => {
                if in_word {
                    tokens.push(core::mem::take(&mut current));
                    in_word = false;
                }
                tokens.push(String::from("|"));
            }
            '\'' => {
                in_word = true;
                loop {
                    match chars.next() {
                        Some('\'') => break,
                        Some(inner) => current.push(inner),
                        None => return Err("unterminated single quote"),
                    }
                }
            }
            '"' => {
                in_word = true;
                loop {
                    match chars.next() {
                        Some('"') => break,
                        Some('\\') => match chars.next() {
                            Some(escaped) => current.push(escaped),
                            None => return Err("unterminated double quote"),
                        },
                        Some('$') if chars.peek() == Some(&'?') => {
                            chars.next();
                            push_number(&mut current, last_status);
                        }
                        Some(inner) => current.push(inner),
                        None => return Err("unterminated double quote"),
                    }
                }
            }
            '\\' => match chars.next() {
                Some(escaped) => {
                    current.push(escaped);
                    in_word = true;
                }
                None => return Err("trailing backslash"),
            },
            '$' if chars.peek() == Some(&'?') => {
                chars.next();
                push_number(&mut current, last_status);
                in_word = true;
            }
            other => {
                current.push(other);
                in_word = true;
            }
        }
    }
    if in_word {
        tokens.push(current);
    }
    Ok(tokens)
}

fn push_number(text: &mut String, value: u64) {
    use core::fmt::Write;
    let _ = write!(text, "{value}");
}

fn help() -> u64 {
    println!("Builtins:");
    println!("  help echo clear version uname [-a] about pid tid uptime");
    println!("  mem diskinfo ps threads sleep N[ms|s] history programs kill PID");
    println!("  ls [PATH]  cat PATH  touch PATH  mkdir PATH  stat PATH  writefile PATH TEXT");
    println!("  run PROGRAM [ARGS]  exit [N]  shutdown  reboot  crash-test");
    if cfg!(debug_assertions) {
        println!("  panic-test (debug builds)");
    }
    println!("Programs (type the name or 'run NAME'; 'a | b' pipes):");
    for (name, about) in PROGRAMS {
        println!("  {name:<10} {about}");
    }
    println!("Keys: arrows edit/history, Ctrl+C cancel/terminate, Ctrl+L clear. $? = last status.");
    0
}

fn mem() -> u64 {
    match sys::meminfo() {
        Ok(info) => {
            println!(
                "usable {} KiB, free {} KiB ({} of {} frames), kernel heap {}/{} bytes, user pages {}",
                info.usable_bytes / 1024,
                info.free_frames * 4,
                info.free_frames,
                info.total_frames,
                info.kernel_heap_used,
                info.kernel_heap_size,
                info.process_pages
            );
            println!(
                "RAM discovered {} MiB, managed {} MiB, highest managed {} MiB, MAXPHYADDR {} bits",
                info.discovered_ram_bytes >> 20,
                info.managed_bytes >> 20,
                info.highest_managed_mib,
                info.phys_bits
            );
            println!(
                "free by zone: DMA {} KiB, DMA32 {} MiB, Normal {} MiB",
                info.dma_free_frames * 4,
                (info.dma32_free_frames * 4) >> 10,
                (info.normal_free_frames * 4) >> 10
            );
            0
        }
        Err(error) => {
            eprintln!("mem: {}", errno::name(error));
            1
        }
    }
}

fn diskinfo() -> u64 {
    // The boot-time registry assigns consecutive indices. ENODEV marks its end.
    let mut index = 0;
    loop {
        let info = match sys::storage_info(index) {
            Ok(info) => info,
            Err(errno::ENODEV) => {
                if index == 0 {
                    println!("No block devices detected.");
                }
                return 0;
            }
            Err(error) => {
                eprintln!("diskinfo: {}", errno::name(error));
                return 1;
            }
        };
        let model = match name_str(&info.model) {
            "" => "unknown model",
            name => name,
        };
        let access = if info.flags & storage_flags::READ_ONLY == 0 {
            "read-write"
        } else {
            "read-only"
        };
        let flush = if info.flags & storage_flags::FLUSH != 0 {
            "flush supported"
        } else {
            "flush unavailable"
        };
        println!(
            "Disk {index} ({model}), {} blocks x {} bytes, {access}, {flush}",
            info.block_count, info.block_size
        );
        index += 1;
    }
}

fn filesystem_command(args: &[&str]) -> u64 {
    let command = args[0];
    let (path, text) = match args {
        ["ls"] => ("/", ""),
        ["ls" | "cat" | "touch" | "mkdir" | "stat", path] => (*path, ""),
        ["writefile", path, text] => (*path, *text),
        _ => {
            let usage = match command {
                "ls" => "[PATH]",
                "writefile" => "PATH TEXT",
                _ => "PATH",
            };
            eprintln!("usage: {command} {usage}");
            return 2;
        }
    };
    let absolute;
    let path = if path.starts_with('/') || path.is_empty() {
        path
    } else {
        absolute = alloc::format!("/{path}");
        &absolute
    };
    let result = match command {
        "ls" => with_file(path, fs::READ, |fd| {
            while let Some(entry) = sys::readdir(fd)? {
                let suffix = if entry.stat.kind == fs::DIRECTORY {
                    "/"
                } else {
                    ""
                };
                println!("{}{suffix}", name_str(&entry.name));
            }
            Ok(())
        }),
        "cat" => with_file(path, fs::READ, |fd| {
            let mut buffer = [0; 512];
            loop {
                let count = sys::read(fd, &mut buffer)?;
                if count == 0 {
                    return Ok(());
                }
                io::write_all(handle::STDOUT, &buffer[..count])?;
            }
        }),
        "touch" => with_file(path, fs::WRITE | fs::CREATE, |_| Ok(())),
        "mkdir" => sys::mkdir(path),
        "stat" => sys::stat(path).map(|stat| {
            let kind = if stat.kind == fs::DIRECTORY {
                "directory"
            } else {
                "file"
            };
            println!("{kind} {} bytes", stat.size);
        }),
        "writefile" => with_file(path, fs::WRITE | fs::CREATE | fs::TRUNCATE, |fd| {
            io::write_all(fd, text.as_bytes())
        }),
        _ => unreachable!("filesystem command"),
    };
    if result == Err(errno::ENOENT) {
        eprintln!("{command}: no such file or directory");
        return 1;
    }
    report(result, command)
}

fn with_file(
    path: &str,
    flags: u64,
    action: impl FnOnce(u64) -> sys::Result<()>,
) -> sys::Result<()> {
    let fd = sys::open(path, flags)?;
    let result = action(fd);
    result.and(sys::close(fd))
}

fn ps() -> u64 {
    let mut list = [ProcInfo::default(); 32];
    let Ok(count) = sys::proc_list(&mut list) else {
        eprintln!("ps: PROC_LIST failed");
        return 1;
    };
    println!("  PID  PPID STATE    THR PAGES  TICKS NAME");
    for info in &list[..count] {
        let state = if info.state == proc_state::ZOMBIE {
            "zombie"
        } else {
            "running"
        };
        println!(
            "{:>5} {:>5} {:<8} {:>3} {:>5} {:>6} {}",
            info.pid,
            info.parent,
            state,
            info.threads,
            info.pages,
            info.cpu_ticks,
            name_str(&info.name)
        );
    }
    0
}

fn threads() -> u64 {
    let mut list = [ThreadInfo::default(); 32];
    let Ok(count) = sys::thread_list(&mut list) else {
        eprintln!("threads: THREAD_LIST failed");
        return 1;
    };
    println!("  TID   PID STATE     SWITCHES  TICKS NAME");
    for info in &list[..count] {
        let state = match info.state {
            thread_state::READY => "ready",
            thread_state::RUNNING => "running",
            thread_state::SLEEPING => "sleeping",
            thread_state::BLOCKED => "blocked",
            _ => "exited",
        };
        let pid = if info.pid == 0 {
            String::from("-")
        } else {
            alloc::format!("{}", info.pid)
        };
        println!(
            "{:>5} {:>5} {:<9} {:>8} {:>6} {}",
            info.tid,
            pid,
            state,
            info.switch_ins,
            info.cpu_ticks,
            name_str(&info.name)
        );
    }
    0
}

fn sleep(args: &[&str]) -> u64 {
    let Some(arg) = args.get(1) else {
        eprintln!("usage: sleep N[ms|s]");
        return 2;
    };
    let (number, scale) = if let Some(ms) = arg.strip_suffix("ms") {
        (ms, 1)
    } else if let Some(s) = arg.strip_suffix('s') {
        (s, 1000)
    } else {
        (*arg, 1000)
    };
    match number.parse::<u64>() {
        Ok(value) if value.saturating_mul(scale) <= 600_000 => {
            let _ = sys::sleep_ms(value * scale);
            0
        }
        _ => {
            eprintln!("sleep: invalid duration '{arg}' (max 600s)");
            2
        }
    }
}
