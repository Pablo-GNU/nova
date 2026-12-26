use std::io::{self, BufRead, IsTerminal, Write};

use rustix::termios::{self, LocalModes, OptionalActions, Termios};

struct TerminalGuard(Termios);

impl Drop for TerminalGuard {
    fn drop(&mut self) {
        let _ = termios::tcsetattr(io::stdin(), OptionalActions::Now, &self.0);
    }
}

fn line(reader: &mut impl BufRead, interactive: bool) -> Result<String, Box<dyn std::error::Error>> {
    let mut bytes = Vec::new();
    loop {
        let available = reader.fill_buf()?;
        if available.is_empty() {
            break;
        }
        let byte = available[0];
        reader.consume(1);
        if interactive && byte == 3 {
            return Err("Cancelado. No se ha cambiado nada.".into());
        }
        if byte == b'\n' {
            break;
        }
        if interactive {
            match byte {
                127 | 8 => {
                    while let Some(last) = bytes.pop() {
                        if last & 0xc0 != 0x80 {
                            break;
                        }
                    }
                }
                21 => bytes.clear(),
                4 if bytes.is_empty() => {
                    return Err("Cancelado. No se ha cambiado nada.".into());
                }
                0..=31 => (),
                _ => bytes.push(byte),
            }
        } else {
            bytes.push(byte);
        }
    }
    if bytes.last() == Some(&b'\r') {
        bytes.pop();
    }
    if bytes.is_empty() {
        return Err("La contraseña no puede estar vacía.".into());
    }
    Ok(String::from_utf8(bytes)?)
}

fn confirmed(mut reader: impl BufRead) -> Result<String, Box<dyn std::error::Error>> {
    let mut stderr = io::stderr().lock();
    write!(stderr, "Contraseña nueva: ")?;
    stderr.flush()?;
    let first = line(&mut reader, true)?;
    writeln!(stderr)?;
    write!(stderr, "Repítela: ")?;
    stderr.flush()?;
    let second = line(&mut reader, true)?;
    writeln!(stderr)?;
    if first != second {
        return Err("Las contraseñas no coinciden. No se ha cambiado nada.".into());
    }
    Ok(first)
}

pub fn read_new() -> Result<String, Box<dyn std::error::Error>> {
    let stdin = io::stdin();
    if !stdin.is_terminal() {
        return line(&mut stdin.lock(), false);
    }
    let original = termios::tcgetattr(&stdin)?;
    let mut changed = original.clone();
    changed.local_modes.remove(LocalModes::ECHO | LocalModes::ISIG | LocalModes::ICANON);
    termios::tcsetattr(&stdin, OptionalActions::Now, &changed)?;
    let _guard = TerminalGuard(original);
    confirmed(stdin.lock())
}

#[cfg(test)]
mod tests {
    use super::{confirmed, line};

    #[test]
    fn interactive_editing_handles_utf8_and_control_keys() {
        assert_eq!(line(&mut &"aé\u{7f}b\n".as_bytes()[..], true).unwrap(), "ab");
        assert_eq!(line(&mut &"🙂\u{8}x\n".as_bytes()[..], true).unwrap(), "x");
        assert_eq!(line(&mut &b"abc\x15new\n"[..], true).unwrap(), "new");
        assert_eq!(line(&mut &b"a\x04\x01\x1fb\n"[..], true).unwrap(), "ab");
        assert_eq!(line(&mut &b"\x04"[..], true).unwrap_err().to_string(),
            "Cancelado. No se ha cambiado nada.");
        assert_eq!(line(&mut &b"a\x15\x04"[..], true).unwrap_err().to_string(),
            "Cancelado. No se ha cambiado nada.");
    }

    #[test]
    fn piped_input_remains_literal() {
        assert_eq!(line(&mut &b"abc\x15def\r\n"[..], false).unwrap(), "abc\x15def");
    }

    #[test]
    fn match_passwords() {
        assert_eq!(confirmed(&b"secret\nsecret\n"[..]).unwrap(), "secret");
    }

    #[test]
    fn mismatch_passwords() {
        assert_eq!(confirmed(&b"secret\nother\n"[..]).unwrap_err().to_string(),
            "Las contraseñas no coinciden. No se ha cambiado nada.");
    }

    #[test]
    fn cancel_passwords() {
        assert_eq!(confirmed(&b"secret\n\x03"[..]).unwrap_err().to_string(),
            "Cancelado. No se ha cambiado nada.");
    }
}
