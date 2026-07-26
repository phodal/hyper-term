use base64::{Engine as _, engine::general_purpose::STANDARD};
use hyper_term_protocol::{
    Actor, HumanShellCommandId, HumanShellCommandReceipt, ORCHESTRATION_SCHEMA_VERSION,
    ShellEvidenceTrust, TaskId, TerminalId, TranscriptRange,
};
use sha2::{Digest, Sha256};

const PREFIX: &[u8] = b"\x1b]633;HT;";
const MAX_MARKER_BYTES: usize = 16 * 1024;
const MAX_COMMAND_BYTES: usize = 64 * 1024;

pub(crate) struct ShellRecorder {
    task_id: TaskId,
    terminal_id: TerminalId,
    token: String,
    scan: Vec<u8>,
    scan_offset: u64,
    active: Option<ActiveCommand>,
    last_completed_sequence: u64,
}

struct ActiveCommand {
    sequence: u64,
    command: String,
    cwd: std::path::PathBuf,
    started_at_ms: u64,
    transcript_start: u64,
    digest: Sha256,
}

impl ShellRecorder {
    pub(crate) fn new(task_id: TaskId, terminal_id: TerminalId, token: String) -> Self {
        Self {
            task_id,
            terminal_id,
            token,
            scan: Vec::new(),
            scan_offset: 0,
            active: None,
            last_completed_sequence: 0,
        }
    }

    pub(crate) fn observe(&mut self, bytes: &[u8]) -> Vec<HumanShellCommandReceipt> {
        self.scan.extend_from_slice(bytes);
        let mut receipts = Vec::new();
        loop {
            let Some(prefix_index) = find_subslice(&self.scan, PREFIX) else {
                let keep = PREFIX.len().saturating_sub(1);
                if self.scan.len() > keep {
                    let flush = self.scan.len() - keep;
                    let prefix = self.scan[..flush].to_vec();
                    self.hash_active(&prefix);
                    self.scan.drain(..flush);
                    self.scan_offset += flush as u64;
                }
                break;
            };
            if prefix_index > 0 {
                let prefix = self.scan[..prefix_index].to_vec();
                self.hash_active(&prefix);
                self.scan.drain(..prefix_index);
                self.scan_offset += prefix_index as u64;
            }
            let Some(end_index) = self.scan.iter().position(|byte| *byte == 0x07) else {
                if self.scan.len() > MAX_MARKER_BYTES {
                    let first = self.scan[..1].to_vec();
                    self.hash_active(&first);
                    self.scan.drain(..1);
                    self.scan_offset += 1;
                }
                break;
            };
            let marker_start = self.scan_offset;
            let marker = self.scan[PREFIX.len()..end_index].to_vec();
            let consumed = end_index + 1;
            self.scan.drain(..consumed);
            self.scan_offset += consumed as u64;
            if let Some(receipt) = self.parse_marker(&marker, marker_start, self.scan_offset) {
                receipts.push(receipt);
            }
        }
        receipts
    }

    fn parse_marker(
        &mut self,
        marker: &[u8],
        marker_start: u64,
        marker_end: u64,
    ) -> Option<HumanShellCommandReceipt> {
        let marker = std::str::from_utf8(marker).ok()?;
        let (signature, payload) = marker.split_once(';')?;
        let expected_signature = hmac_sha256_hex(self.token.as_bytes(), payload.as_bytes());
        if !constant_time_eq(signature.as_bytes(), expected_signature.as_bytes()) {
            return None;
        }
        let mut fields = payload.split(';');
        match fields.next()? {
            "start" => {
                let sequence: u64 = fields.next()?.parse().ok()?;
                if sequence <= self.last_completed_sequence
                    || self
                        .active
                        .as_ref()
                        .is_some_and(|active| sequence <= active.sequence)
                {
                    return None;
                }
                let started_at_ms: u64 = fields.next()?.parse().ok()?;
                let cwd = decode_text(fields.next()?, 4096)?;
                let command = decode_text(fields.next()?, MAX_COMMAND_BYTES)?;
                if fields.next().is_some() {
                    return None;
                }
                self.active = Some(ActiveCommand {
                    sequence,
                    command,
                    cwd: cwd.into(),
                    started_at_ms,
                    transcript_start: marker_end,
                    digest: Sha256::new(),
                });
                None
            }
            "end" => {
                let sequence: u64 = fields.next()?.parse().ok()?;
                let finished_at_ms: u64 = fields.next()?.parse().ok()?;
                let exit_code: i32 = fields.next()?.parse().ok()?;
                if fields.next().is_some() {
                    return None;
                }
                let active = self.active.take()?;
                if active.sequence != sequence || finished_at_ms < active.started_at_ms {
                    return None;
                }
                self.last_completed_sequence = sequence;
                let digest = active
                    .digest
                    .finalize()
                    .iter()
                    .map(|byte| format!("{byte:02x}"))
                    .collect();
                let command_digest = Sha256::digest(active.command.as_bytes())
                    .iter()
                    .map(|byte| format!("{byte:02x}"))
                    .collect();
                Some(HumanShellCommandReceipt {
                    schema_version: ORCHESTRATION_SCHEMA_VERSION,
                    command_id: HumanShellCommandId::new(),
                    task_id: self.task_id,
                    actor: Actor::User,
                    terminal_id: self.terminal_id,
                    command_digest,
                    command: redact_command(&active.command),
                    cwd: active.cwd,
                    exit_code: Some(exit_code),
                    signal: None,
                    started_at_ms: active.started_at_ms,
                    finished_at_ms,
                    transcript: TranscriptRange {
                        terminal_id: self.terminal_id,
                        start_byte: active.transcript_start,
                        end_byte: marker_start,
                        content_digest: digest,
                        retained: false,
                    },
                    evidence_trust: ShellEvidenceTrust::AuthenticatedIntegration,
                    sandbox_enforced: false,
                })
            }
            _ => None,
        }
    }

    fn hash_active(&mut self, bytes: &[u8]) {
        if let Some(active) = &mut self.active {
            active.digest.update(bytes);
        }
    }
}

fn redact_command(command: &str) -> String {
    const SECRET_NAMES: &[&str] = &[
        "api_key",
        "apikey",
        "authorization",
        "cookie",
        "credential",
        "password",
        "passwd",
        "secret",
        "token",
    ];

    let words = command.split_whitespace().collect::<Vec<_>>();
    let mut redacted = Vec::with_capacity(words.len());
    let mut index = 0;
    while index < words.len() {
        let word = words[index];
        let lowercase = word.to_ascii_lowercase();
        let sensitive_assignment = lowercase
            .split_once('=')
            .is_some_and(|(name, _)| SECRET_NAMES.iter().any(|secret| name.contains(secret)));
        let sensitive_flag = lowercase.starts_with('-')
            && !lowercase.contains('=')
            && SECRET_NAMES.iter().any(|secret| lowercase.contains(secret));
        if sensitive_assignment {
            let name = word.split_once('=').map_or(word, |(name, _)| name);
            redacted.push(format!("{name}=[REDACTED]"));
        } else if sensitive_flag {
            redacted.push(word.to_owned());
            if index + 1 < words.len() {
                redacted.push("[REDACTED]".to_owned());
                index += 1;
            }
        } else if lowercase == "bearer" {
            redacted.push("Bearer".to_owned());
            if index + 1 < words.len() {
                redacted.push("[REDACTED]".to_owned());
                index += 1;
            }
        } else {
            redacted.push(word.to_owned());
        }
        index += 1;
    }
    redacted.join(" ")
}

fn decode_text(value: &str, maximum: usize) -> Option<String> {
    let bytes = STANDARD.decode(value).ok()?;
    if bytes.len() > maximum {
        return None;
    }
    String::from_utf8(bytes).ok()
}

fn find_subslice(haystack: &[u8], needle: &[u8]) -> Option<usize> {
    haystack
        .windows(needle.len())
        .position(|window| window == needle)
}

fn hmac_sha256_hex(key: &[u8], payload: &[u8]) -> String {
    const BLOCK_BYTES: usize = 64;
    let mut normalized = [0_u8; BLOCK_BYTES];
    if key.len() > BLOCK_BYTES {
        normalized[..32].copy_from_slice(&Sha256::digest(key));
    } else {
        normalized[..key.len()].copy_from_slice(key);
    }
    let mut inner_pad = [0x36_u8; BLOCK_BYTES];
    let mut outer_pad = [0x5c_u8; BLOCK_BYTES];
    for index in 0..BLOCK_BYTES {
        inner_pad[index] ^= normalized[index];
        outer_pad[index] ^= normalized[index];
    }
    let mut inner = Sha256::new();
    inner.update(inner_pad);
    inner.update(payload);
    let inner = inner.finalize();
    let mut outer = Sha256::new();
    outer.update(outer_pad);
    outer.update(inner);
    outer
        .finalize()
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect()
}

fn constant_time_eq(left: &[u8], right: &[u8]) -> bool {
    if left.len() != right.len() {
        return false;
    }
    left.iter()
        .zip(right)
        .fold(0_u8, |difference, (left, right)| {
            difference | (left ^ right)
        })
        == 0
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn standard_osc_and_wrong_tokens_cannot_create_receipts() {
        let mut recorder = ShellRecorder::new(TaskId::new(), TerminalId::new(), "secret".into());
        assert!(
            recorder
                .observe(b"\x1b]133;C\x07\x1b]633;HT;deadbeef;start;1;1;L3RtcA==;ZWNobyBoaQ==\x07")
                .is_empty()
        );
    }

    #[test]
    fn authenticated_markers_survive_chunk_boundaries_and_digest_output() {
        let terminal_id = TerminalId::new();
        let mut recorder = ShellRecorder::new(TaskId::new(), terminal_id, "secret".into());
        let start = "start;7;10;L3RtcA==;ZWNobyBoaQ==";
        let end = "end;7;15;0";
        let start_frame = format!(
            "\x1b]633;HT;{};{}\x07hel",
            hmac_sha256_hex(b"secret", start.as_bytes()),
            start
        );
        assert!(recorder.observe(start_frame.as_bytes()).is_empty());
        let end_frame = format!(
            "lo\n\x1b]633;HT;{};{}\x07",
            hmac_sha256_hex(b"secret", end.as_bytes()),
            end
        );
        let receipts = recorder.observe(end_frame.as_bytes());
        assert_eq!(receipts.len(), 1);
        assert_eq!(receipts[0].command, "echo hi");
        assert_eq!(receipts[0].command_digest.len(), 64);
        assert_eq!(receipts[0].cwd, std::path::PathBuf::from("/tmp"));
        assert_eq!(receipts[0].exit_code, Some(0));
        assert_eq!(receipts[0].transcript.terminal_id, terminal_id);
        let expected = Sha256::digest(b"hello\n")
            .iter()
            .map(|byte| format!("{byte:02x}"))
            .collect::<String>();
        assert_eq!(receipts[0].transcript.content_digest, expected);
    }

    #[test]
    fn authenticated_command_secrets_are_redacted_before_journaling() {
        let terminal_id = TerminalId::new();
        let mut recorder = ShellRecorder::new(TaskId::new(), terminal_id, "secret".into());
        let command = "curl --token=visible API_KEY=also-visible https://example.test";
        let encoded = STANDARD.encode(command);
        let start = format!("start;1;10;L3RtcA==;{encoded}");
        let end = "end;1;15;0";
        let frame = format!(
            "\x1b]633;HT;{};{}\x07\x1b]633;HT;{};{}\x07",
            hmac_sha256_hex(b"secret", start.as_bytes()),
            start,
            hmac_sha256_hex(b"secret", end.as_bytes()),
            end,
        );
        let receipts = recorder.observe(frame.as_bytes());
        assert_eq!(receipts.len(), 1);
        assert_eq!(
            receipts[0].command,
            "curl --token=[REDACTED] API_KEY=[REDACTED] https://example.test"
        );
        assert!(!receipts[0].command.contains("visible"));
        assert_eq!(
            receipts[0].command_digest,
            Sha256::digest(command.as_bytes())
                .iter()
                .map(|byte| format!("{byte:02x}"))
                .collect::<String>()
        );
    }
}
