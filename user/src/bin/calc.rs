//! calc: integer calculator. `calc 2 * (3 + 4)` evaluates its arguments;
//! with no arguments it reads expressions line by line until `q`.

#![no_std]
#![no_main]

extern crate alloc;

use alloc::string::String;

use libparadox::{io, println};

libparadox::entry!(main);

struct Parser<'a> {
    bytes: &'a [u8],
    at: usize,
}

impl Parser<'_> {
    fn peek(&mut self) -> Option<u8> {
        while self
            .bytes
            .get(self.at)
            .is_some_and(|b| b.is_ascii_whitespace())
        {
            self.at += 1;
        }
        self.bytes.get(self.at).copied()
    }

    fn expr(&mut self) -> Result<i64, &'static str> {
        let mut value = self.term()?;
        while let Some(op @ (b'+' | b'-')) = self.peek() {
            self.at += 1;
            let rhs = self.term()?;
            value = if op == b'+' {
                value.checked_add(rhs)
            } else {
                value.checked_sub(rhs)
            }
            .ok_or("overflow")?;
        }
        Ok(value)
    }

    fn term(&mut self) -> Result<i64, &'static str> {
        let mut value = self.factor()?;
        while let Some(op @ (b'*' | b'/' | b'%')) = self.peek() {
            self.at += 1;
            let rhs = self.factor()?;
            value = match op {
                b'*' => value.checked_mul(rhs).ok_or("overflow")?,
                _ if rhs == 0 => return Err("division by zero"),
                b'/' => value.checked_div(rhs).ok_or("overflow")?,
                _ => value.checked_rem(rhs).ok_or("overflow")?,
            };
        }
        Ok(value)
    }

    fn factor(&mut self) -> Result<i64, &'static str> {
        match self.peek() {
            Some(b'-') => {
                self.at += 1;
                self.factor()?.checked_neg().ok_or("overflow")
            }
            Some(b'(') => {
                self.at += 1;
                let value = self.expr()?;
                if self.peek() != Some(b')') {
                    return Err("expected ')'");
                }
                self.at += 1;
                Ok(value)
            }
            Some(b'0'..=b'9') => {
                let mut value: i64 = 0;
                while let Some(digit @ b'0'..=b'9') = self.bytes.get(self.at).copied() {
                    value = value
                        .checked_mul(10)
                        .and_then(|v| v.checked_add(i64::from(digit - b'0')))
                        .ok_or("number too large")?;
                    self.at += 1;
                }
                Ok(value)
            }
            _ => Err("expected a number"),
        }
    }
}

fn evaluate(text: &str) -> Result<i64, &'static str> {
    let mut parser = Parser {
        bytes: text.as_bytes(),
        at: 0,
    };
    let value = parser.expr()?;
    if parser.peek().is_some() {
        return Err("unexpected trailing input");
    }
    Ok(value)
}

fn report(text: &str) -> bool {
    match evaluate(text) {
        Ok(value) => {
            println!("{text} = {value}");
            true
        }
        Err(error) => {
            println!("calc: {error}");
            false
        }
    }
}

fn main() -> i32 {
    let mut expression = String::new();
    for arg in libparadox::args().skip(1) {
        expression.push_str(arg);
        expression.push(' ');
    }
    if !expression.is_empty() {
        return if report(expression.trim()) { 0 } else { 1 };
    }
    println!("calc: enter expressions, 'q' to quit");
    let mut buffer = [0u8; 128];
    loop {
        libparadox::print!("calc> ");
        let Ok(line) = io::read_line(&mut buffer) else {
            return 1;
        };
        let line = line.trim();
        if line == "q" || line == "quit" {
            return 0;
        }
        if !line.is_empty() {
            report(line);
        }
    }
}
