#[derive(Clone, PartialEq)]
pub struct Setup {
    pub outgoing: bool,
    pub opus: bool,
    pub call_id: String,
    pub own_lid: String,
    pub peer_lid: String,
    pub key: Vec<u8>,
    pub ssrc: u32,
    pub token: Vec<u8>,
    pub relay_ip: String,
    pub relay_port: u16,
    pub integrity: Vec<u8>,
    pub tag_length: usize,
}

#[derive(Debug, Clone, PartialEq)]
pub enum Order {
    Talk(String),
    Mute(bool),
}

#[derive(Debug, Clone, PartialEq)]
pub enum Report {
    Ready,
    Failed(String),
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|byte| format!("{byte:02x}")).collect()
}

fn unhex(text: &str) -> Option<Vec<u8>> {
    if text.len() % 2 != 0 || !text.is_ascii() {
        return None;
    }
    (0..text.len())
        .step_by(2)
        .map(|at| u8::from_str_radix(&text[at..at + 2], 16).ok())
        .collect()
}

impl Setup {
    pub fn line(&self) -> String {
        [
            if self.outgoing { "1" } else { "0" }.to_string(),
            if self.opus { "1" } else { "0" }.to_string(),
            hex(self.call_id.as_bytes()),
            hex(self.own_lid.as_bytes()),
            hex(self.peer_lid.as_bytes()),
            hex(&self.key),
            self.ssrc.to_string(),
            hex(&self.token),
            self.relay_ip.clone(),
            self.relay_port.to_string(),
            hex(&self.integrity),
            self.tag_length.to_string(),
        ]
        .join("\t")
    }

    pub fn parse(line: &str) -> Option<Self> {
        let mut fields = line.split('\t');
        let mut next = || fields.next();
        let text = |field: &str| String::from_utf8(unhex(field)?).ok();
        let setup = Setup {
            outgoing: next()? == "1",
            opus: next()? == "1",
            call_id: text(next()?)?,
            own_lid: text(next()?)?,
            peer_lid: text(next()?)?,
            key: unhex(next()?)?,
            ssrc: next()?.parse().ok()?,
            token: unhex(next()?)?,
            relay_ip: next()?.into(),
            relay_port: next()?.parse().ok()?,
            integrity: unhex(next()?)?,
            tag_length: next()?.parse().ok()?,
        };
        next().is_none().then_some(setup)
    }
}

impl Order {
    pub fn line(&self) -> String {
        match self {
            Order::Talk(lid) => format!("TALK\t{lid}"),
            Order::Mute(muted) => format!("MUTE\t{}", u8::from(*muted)),
        }
    }

    pub fn parse(line: &str) -> Option<Self> {
        match line.split_once('\t')? {
            ("TALK", lid) => Some(Order::Talk(lid.into())),
            ("MUTE", muted) => Some(Order::Mute(muted == "1")),
            _ => None,
        }
    }
}

impl Report {
    pub fn line(&self) -> String {
        match self {
            Report::Ready => "READY".into(),
            Report::Failed(reason) => {
                format!("FAILED\t{}", reason.replace(['\t', '\n', '\r'], " "))
            }
        }
    }

    pub fn parse(line: &str) -> Option<Self> {
        match line.split_once('\t') {
            None if line == "READY" => Some(Report::Ready),
            Some(("FAILED", reason)) => Some(Report::Failed(reason.into())),
            _ => None,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn everything_survives_the_pipe() {
        let setup = Setup {
            outgoing: true,
            opus: false,
            call_id: "00AB\tç".into(),
            own_lid: "1:7@lid".into(),
            peer_lid: "2@lid".into(),
            key: vec![0, 255, 9, 10],
            ssrc: u32::MAX,
            token: vec![9; 40],
            relay_ip: "10.0.0.1".into(),
            relay_port: 3480,
            integrity: b"a2V5".to_vec(),
            tag_length: 4,
        };
        let line = setup.line();
        assert!(!line.contains('\n'));
        assert!(Setup::parse(&line) == Some(setup));
        assert!(Setup::parse(&line[..line.len() - 2]).is_none());
        assert!(Setup::parse(&format!("{line}\t1")).is_none());
        for order in [Order::Talk("2:3@lid".into()), Order::Mute(true)] {
            assert_eq!(Order::parse(&order.line()), Some(order));
        }
        for report in [Report::Ready, Report::Failed("sem rede".into())] {
            assert_eq!(Report::parse(&report.line()), Some(report));
        }
        assert!(Order::parse("nada").is_none() && Report::parse("nada").is_none());
    }
}
