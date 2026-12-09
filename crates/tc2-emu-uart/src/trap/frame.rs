//! The line framing tc2-hat-comms and spool-py use on the UART:
//! `<id|type|payload>checksum\n`, where the checksum is the sum of the bytes from `<`
//! to `>` inclusive, mod 256, in decimal. Leading NULs are ignored.

use serde::Serialize;

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Message {
    /// The request's id, which its response carries too. Messages the trap sends on
    /// its own have id 0.
    pub id: u32,
    #[serde(rename = "type")]
    pub kind: String,
    pub payload: String,
}

impl Message {
    pub fn new(id: u32, kind: &str, payload: impl Into<String>) -> Self {
        Message { id, kind: kind.into(), payload: payload.into() }
    }

    /// The line to send, with its checksum and newline.
    pub fn to_line(&self) -> String {
        let body = format!("<{}|{}|{}>", self.id, self.kind, self.payload);
        format!("{body}{}\n", checksum(body.as_bytes()))
    }
}

pub fn checksum(bytes: &[u8]) -> u32 {
    bytes.iter().map(|b| *b as u32).sum::<u32>() % 256
}

/// Parses a line without its newline. Lines with a bad checksum are rejected, and the
/// trap drops them.
pub fn parse(line: &[u8]) -> Result<Message, String> {
    let line = {
        let start = line.iter().position(|b| *b != 0).unwrap_or(line.len());
        &line[start..]
    };
    // A CR from a terminal, as spool-py strips whitespace too.
    let line = line.strip_suffix(b"\r").unwrap_or(line);
    let text = std::str::from_utf8(line).map_err(|_| "not UTF-8".to_string())?;
    let end = text.rfind('>').ok_or("no '>'")?;
    if !text.starts_with('<') {
        return Err("doesn't start with '<'".into());
    }
    let (body, sum) = text.split_at(end + 1);
    let sum: u32 = sum.parse().map_err(|_| format!("bad checksum {sum:?}"))?;
    if checksum(body.as_bytes()) != sum {
        return Err(format!("checksum {sum} should be {}", checksum(body.as_bytes())));
    }
    let mut parts = body[1..body.len() - 1].splitn(3, '|');
    let id = parts.next().unwrap_or_default();
    let id: u32 = id.parse().map_err(|_| format!("bad id {id:?}"))?;
    let kind = parts.next().ok_or("no type")?.to_string();
    let payload = parts.next().unwrap_or_default().to_string();
    Ok(Message { id, kind, payload })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn round_trip() {
        let message = Message::new(7, "WRITE", r#"config.json.ztmp,["abc|def"]"#);
        let line = message.to_line();
        assert!(line.ends_with('\n'));
        assert_eq!(parse(line.trim_end().as_bytes()), Ok(message));
    }

    #[test]
    fn matches_tc2_hat_comms() {
        // computeChecksum in trap-control.go over "<1|PING|>".
        let sum: u32 = "<1|PING|>".bytes().map(u32::from).sum::<u32>() % 256;
        assert_eq!(Message::new(1, "PING", "").to_line(), format!("<1|PING|>{sum}\n"));
    }

    #[test]
    fn leading_nuls_and_bad_checksums() {
        let line = Message::new(3, "ACK", "").to_line();
        let mut with_nuls = vec![0, 0];
        with_nuls.extend_from_slice(line.trim_end().as_bytes());
        assert_eq!(parse(&with_nuls).unwrap().kind, "ACK");
        assert!(parse(b"<3|ACK|>1").is_err());
        assert!(parse(b"garbage").is_err());
    }
}
