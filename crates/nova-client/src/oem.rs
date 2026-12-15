//! Incremental Windows console output decoding, independent for each stream.
//!
//! UTF-8 is preserved until invalid bytes appear, then supported OEM codepages
//! are decoded for the remainder of that stream. Unknown codepages pass through.

const CP437: &str = "ÇüéâäàåçêëèïîìÄÅÉæÆôöòûùÿÖÜ¢£¥₧ƒáíóúñÑªº¿⌐¬½¼¡«»░▒▓│┤╡╢╖╕╣║╗╝╜╛┐└┴┬├─┼╞╟╚╔╩╦╠═╬╧╨╤╥╙╘╒╓╫╪┘┌█▄▌▐▀αßΓπΣσµτΦΘΩδ∞φε∩≡±≥≤⌠⌡÷≈°∙·√ⁿ²■\u{a0}";
const CP850: &str = "ÇüéâäàåçêëèïîìÄÅÉæÆôöòûùÿÖÜø£Ø×ƒáíóúñÑªº¿®¬½¼¡«»░▒▓│┤ÁÂÀ©╣║╗╝¢¥┐└┴┬├─┼ãÃ╚╔╩╦╠═╬¤ðÐÊËÈıÍÎÏ┘┌█▄¦Ì▀ÓßÔÒõÕµþÞÚÛÙýÝ¯´\u{ad}±‗¾¶§÷¸°¨·¹³²■\u{a0}";
const CP852: &str = "ÇüéâäůćçłëŐőîŹÄĆÉĹĺôöĽľŚśÖÜŤťŁ×čáíóúĄąŽžĘę¬źČş«»░▒▓│┤ÁÂĚŞ╣║╗╝Żż┐└┴┬├─┼Ăă╚╔╩╦╠═╬¤đĐĎËďŇÍÎě┘┌█▄ŢŮ▀ÓßÔŃńňŠšŔÚŕŰýÝţ´\u{ad}˝˛ˇ˘§÷¸°¨˙űŘř■\u{a0}";
const CP858: &str = "ÇüéâäàåçêëèïîìÄÅÉæÆôöòûùÿÖÜø£Ø×ƒáíóúñÑªº¿®¬½¼¡«»░▒▓│┤ÁÂÀ©╣║╗╝¢¥┐└┴┬├─┼ãÃ╚╔╩╦╠═╬¤ðÐÊËÈ€ÍÎÏ┘┌█▄¦Ì▀ÓßÔÒõÕµþÞÚÛÙýÝ¯´\u{ad}±‗¾¶§÷¸°¨·¹³²■\u{a0}";

/// Stateful decoder for one process output stream.
pub struct Decoder {
    table: Option<Vec<char>>,
    pending: Vec<u8>,
    oem: bool,
}

impl Decoder {
    /// Select a Windows OEM codepage; unsupported pages preserve bytes unchanged.
    pub fn new(codepage: u32) -> Self {
        let table = match codepage {
            437 => Some(CP437),
            850 => Some(CP850),
            852 => Some(CP852),
            858 => Some(CP858),
            _ => None,
        }
        .map(|s| s.chars().collect());
        Self {
            table,
            pending: Vec::new(),
            oem: false,
        }
    }

    /// Decode a chunk, retaining an incomplete UTF-8 suffix for the next chunk.
    pub fn decode(&mut self, input: &[u8]) -> Vec<u8> {
        if self.table.is_none() {
            return input.to_vec();
        }
        let mut bytes = std::mem::take(&mut self.pending);
        bytes.extend_from_slice(input);
        if !self.oem {
            match std::str::from_utf8(&bytes) {
                Ok(_) => return bytes,
                Err(e) if e.error_len().is_none() => {
                    self.pending = bytes.split_off(e.valid_up_to());
                    return bytes;
                }
                Err(_) => self.oem = true,
            }
        }
        self.transcode(&bytes)
    }

    /// Flush an incomplete final sequence as OEM bytes instead of dropping it.
    pub fn finish(&mut self) -> Vec<u8> {
        let pending = std::mem::take(&mut self.pending);
        self.transcode(&pending)
    }

    fn transcode(&self, bytes: &[u8]) -> Vec<u8> {
        let Some(table) = &self.table else {
            return bytes.to_vec();
        };
        let mut output = String::new();
        for &byte in bytes {
            output.push(if byte < 128 {
                char::from(byte)
            } else {
                table[usize::from(byte - 128)]
            });
        }
        output.into_bytes()
    }
}

#[cfg(windows)]
pub(crate) fn system_codepage() -> u32 {
    static CODEPAGE: std::sync::OnceLock<u32> = std::sync::OnceLock::new();
    *CODEPAGE.get_or_init(|| {
        std::process::Command::new("reg.exe")
            .args([
                "query",
                r"HKLM\SYSTEM\CurrentControlSet\Control\Nls\CodePage",
                "/v",
                "OEMCP",
            ])
            .output()
            .ok()
            .filter(|o| o.status.success())
            .and_then(|o| String::from_utf8(o.stdout).ok())
            .and_then(|s| {
                s.lines().find_map(|line| {
                    let mut fields = line.split_whitespace();
                    (fields.next()? == "OEMCP" && fields.next()? == "REG_SZ")
                        .then(|| fields.next()?.parse().ok())
                        .flatten()
                })
            })
            .unwrap_or(437)
    })
}
